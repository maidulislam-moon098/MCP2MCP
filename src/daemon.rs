use crate::{
    config,
    model::{Ack, Command},
    runtime::{self, RuntimeEvent},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use libp2p_identity::PeerId;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

enum A2aTarget {
    Message(String),
    Artifact(String, usize),
    Terminal(oneshot::Sender<std::result::Result<Value, String>>, String),
    Reconcile(
        Option<oneshot::Sender<std::result::Result<Value, String>>>,
        String,
    ),
    Probe,
}
struct A2aCompletion {
    peer: String,
    target: A2aTarget,
    result: Result<Ack>,
}
fn a2a_send(
    client: crate::a2a::Client,
    peer: String,
    channel: &str,
    message: crate::model::Envelope,
    target: A2aTarget,
    tx: mpsc::Sender<A2aCompletion>,
) {
    let channel = channel.to_owned();
    tokio::spawn(async move {
        let result = client.send(&channel, &message).await;
        let _ = tx
            .send(A2aCompletion {
                peer,
                target,
                result,
            })
            .await;
    });
}
fn receive_message(
    store: &mut Store,
    engine: &mut crate::engine::Engine,
    config: &config::Config,
    local: &str,
    peer: &str,
    request: &crate::model::Envelope,
) -> Result<()> {
    let grant = config
        .peers
        .iter()
        .find(|p| p.id == peer)
        .context("peer not paired")?;
    crate::engine::authorize_peer(grant, &request.kind, &request.task_id)?;
    if request.kind_enum()? == crate::model::MessageKind::CollaborationEnd {
        return crate::collaboration::receive_end(store, peer, request);
    }
    if request.kind_enum()? == crate::model::MessageKind::CollaborationLease {
        return crate::collaboration::receive_lease(store, peer, request);
    }
    crate::collaboration::validate_incoming(store, peer, local, request)?;
    if request.kind_enum().is_ok_and(|k| k.is_fabric_protocol()) {
        return engine.receive(store, config, peer, request);
    }
    engine.validate_task(store, peer, request)?;
    let project = if request.kind == "submit" {
        Some(request.project.clone())
    } else {
        store
            .task(&request.task_id)
            .ok()
            .filter(|t| t.direction == "inbound")
            .map(|t| t.project)
    };
    if let Some(project) = project {
        ensure!(
            grant.allow_projects.contains(&project) && config.projects.contains_key(&project),
            "peer is not authorized for this project"
        );
    }
    store.receive(peer, request)
}
pub struct Request {
    pub(crate) token: String,
    pub(crate) command: Command,
    pub(crate) reply: oneshot::Sender<std::result::Result<Value, String>>,
}
async fn http(
    State(tx): State<mpsc::Sender<Request>>,
    headers: HeaderMap,
    Json(command): Json<Command>,
) -> (StatusCode, Json<Value>) {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned();
    let (reply, rx) = oneshot::channel();
    if tx
        .send(Request {
            token,
            command,
            reply,
        })
        .await
        .is_err()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"daemon unavailable"})),
        );
    }
    match rx.await {
        Ok(Ok(value)) => (StatusCode::OK, Json(json!({"ok":value}))),
        Ok(Err(error)) => (StatusCode::BAD_REQUEST, Json(json!({"error":error}))),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"daemon stopped"})),
        ),
    }
}

pub async fn call(dir: &Path, token: Option<&str>, command: &Command) -> Result<Value> {
    let endpoint: Value = serde_json::from_slice(
        &std::fs::read(dir.join("daemon.json"))
            .context("daemon is not running; start fabric serve")?,
    )?;
    let url = endpoint["url"]
        .as_str()
        .context("invalid daemon endpoint")?;
    let parsed = reqwest::Url::parse(url)?;
    ensure!(
        parsed.scheme() == "http" && parsed.host_str() == Some("127.0.0.1"),
        "invalid local endpoint"
    );
    let secret = if let Some(token) = token {
        token.to_owned()
    } else {
        std::fs::read_to_string(dir.join("local.token"))?
    };
    let value: Value = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()?
        .post(format!("{url}/rpc"))
        .bearer_auth(secret)
        .json(command)
        .send()
        .await?
        .json()
        .await?;
    if let Some(error) = value.get("error") {
        anyhow::bail!("{}", error.as_str().unwrap_or("daemon request failed"));
    }
    Ok(value["ok"].clone())
}

fn authorize_command(command: &Command, human: bool, scope: Option<&str>) -> Result<()> {
    if let Command::Fabric { action, args } = command {
        let policy = crate::model::action_policy(action)?;
        if policy.human_only {
            ensure!(human, "human control required");
        }
        if let Some(scope) = scope {
            ensure!(
                policy.worker_allowed,
                "operation unavailable to a managed worker; use the local CLI or coordinator MCP"
            );
            if policy.route == crate::model::ActionRoute::Engine {
                ensure!(args["task_id"] == scope, "worker scope mismatch");
            }
        }
        return Ok(());
    }
    if let Some(scope) = scope {
        match command {
            Command::Task { task_id } | Command::Message { task_id, .. } => {
                ensure!(task_id == scope, "session may access only its own task")
            }
            Command::Events {
                task_id: Some(id), ..
            } => ensure!(id == scope, "session may access only its own events"),
            _ => anyhow::bail!(
                "operation unavailable to a managed worker; use the local CLI or coordinator MCP"
            ),
        }
    }
    Ok(())
}

pub async fn serve(dir: PathBuf) -> Result<()> {
    let dir = std::fs::canonicalize(dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("daemon.lock"))?;
    lock.try_lock()
        .context("another daemon is using this data directory")?;
    let (mut config, key) = config::load(&dir)?;
    let local_id = key.public().to_peer_id();
    let admin_token = std::fs::read_to_string(dir.join("local.token"))?;
    let mut store = Store::open(&dir.join("fabric.db"))?;
    store.recover()?;
    let human_token = config::ensure_token(&dir, "human.token")?;
    let mut engine = crate::engine::Engine::new(&dir, local_id.to_string())?;
    crate::jobs::recover(&store)?;
    for mut approval in store.objects("approvals")? {
        if approval["origin"] == local_id.to_string() && approval["state"] == "pending" {
            approval["state"] = json!("expired");
            store.put(
                "approvals",
                crate::engine::field(&approval, "id")?,
                &approval,
            )?;
        }
    }
    let mut peers: HashMap<PeerId, config::Peer> = config
        .peers
        .iter()
        .map(|p| Ok((p.id.parse()?, p.clone())))
        .collect::<Result<_>>()?;
    let (a2a_in_tx, mut a2a_in) = mpsc::channel(64);
    let mut a2a_service = crate::a2a::start(&dir, &config, a2a_in_tx.clone()).await?;
    let mut pairing = crate::pairing::Pairing::start(&dir, &config).await?;
    let mut network_tick = Instant::now();
    let mut bound_addresses = crate::a2a::listen_addresses(&config).unwrap_or_default();
    let mut reload_network = false;
    let (a2a_done_tx, mut a2a_done) = mpsc::channel::<A2aCompletion>(128);
    let mut a2a_flights: HashMap<String, String> = HashMap::new();
    let mut a2a_chunks: HashMap<(String, usize), String> = HashMap::new();
    let mut a2a_probes = HashSet::new();
    let mut a2a_errors: HashMap<String, String> = HashMap::new();
    let mut a2a_terminals: usize = 0;
    let mut probe_at = Instant::now() - Duration::from_secs(10);
    let (tx, mut requests) = mpsc::channel::<Request>(64);
    let (runtime_tx, mut runtime_rx) = mpsc::channel(64);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let gateway_task =
        crate::gateway::start(&dir, &config, tx.clone(), admin_token.clone()).await?;
    let app = Router::new()
        .route("/rpc", post(http))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .with_state(tx);
    let http_task = tokio::spawn(async move { axum::serve(listener, app).await });
    let endpoint = dir.join("daemon.json");
    let temp = dir.join(format!("daemon-{}.tmp", crate::model::id()));
    config::private_write(
        &temp,
        serde_json::to_string(
            &json!({"url":url,"peer_id":local_id.to_string(),"pid":std::process::id()}),
        )?
        .as_bytes(),
    )?;
    std::fs::rename(temp, &endpoint)?;
    tracing::info!(peer=%local_id,name=%config.name,"daemon ready");
    let mut connected = HashSet::new();
    let mut routes: HashMap<String, String> = HashMap::new();
    let mut listeners: Vec<String> = crate::a2a::listen_addresses(&config)?
        .iter()
        .map(|a| {
            format!(
                "/ip{}/{}/tcp/{}/p2p/{local_id}",
                if a.is_ipv4() { 4 } else { 6 },
                a.ip(),
                a.port()
            )
        })
        .collect();
    let mut retry: HashMap<String, (Instant, u32)> = HashMap::new();
    let mut running: HashMap<String, (CancellationToken, String, String)> = HashMap::new();
    let mut session_tokens: HashMap<String, String> = HashMap::new();
    let mut chunk_retry: HashMap<String, Instant> = HashMap::new();
    let mut approvals: HashMap<String, oneshot::Sender<Value>> = HashMap::new();
    let mut terminals = crate::terminal::Terminals::new(&store, &dir, local_id.to_string())?;
    let mut stop_requested = false;
    let mut engine_tick = Instant::now() - Duration::from_secs(2);
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    let outcome:Result<()>=async {loop {tokio::select! {
        _=&mut shutdown=>break,
        Some(request)=requests.recv()=> {
            let human = request.token == human_token;
            if let Command::Fabric{action,args}=&request.command {
                let route = match crate::model::action_policy(action) {
                    Ok(policy) => policy.route,
                    Err(e) => {
                        let _ = request.reply.send(Err(format!("{e:#}")));
                        continue;
                    }
                };
                match route {
                    crate::model::ActionRoute::Pairing => {
                        let result=(||->Result<Value>{
                            authorize_command(&request.command, human, None)?;
                            pairing.as_mut().context("Automatic connection is off. Enable it in Devices first.")?.command(&config,action,args)
                        })();
                        let _=request.reply.send(result.map_err(|e|format!("{e:#}")));
                        continue;
                    }
                    crate::model::ActionRoute::Collaboration => {
                        let result=(|| -> Result<Value> {
                            let scope=if request.token==admin_token||human {None}else{Some(session_tokens.get(&request.token).context("unauthorized")?.as_str())};
                            authorize_command(&request.command, human, scope)?;
                            let v=crate::collaboration::command(&mut store,&config,&local_id.to_string(),action,args.clone(),human,scope)?;
                            if action=="collaboration_decide" && let Some(parent)=v["owner_task"].as_str() {
                                engine.resume(&store,parent,&format!("Collaboration permission is {}. Use collaboration_status with collaboration_id {} before continuing.",v["state"],v["id"]),&format!("consent:{}",v["id"]))?;
                            }
                            Ok(v)
                        })();
                        let _=request.reply.send(result.map_err(|e|format!("{e:#}")));
                        continue;
                    }
                    crate::model::ActionRoute::Terminal => {
                        let result=(||->Result<crate::terminal::Route>{
                            let scope=if request.token==admin_token||human {None}else{Some(session_tokens.get(&request.token).context("unauthorized")?.as_str())};
                            authorize_command(&request.command, human, scope)?;
                            crate::collaboration::guard(&store,&request.command,human,scope)?;
                            ensure!(a2a_terminals<64,"Too many pending terminal requests");
                            terminals.route(&store,&config,action,args.clone(),human)
                        })();
                        match result {
                            Ok(crate::terminal::Route::Local(value))=>{let _=request.reply.send(Ok(value));}
                            Ok(crate::terminal::Route::Remote{peer,message,session})=>{
                                if let Some(client)=a2a_service.as_ref().and_then(|s|s.clients.get(&peer)) {
                                    a2a_terminals += 1;
                                    a2a_send(client.clone(),peer,"terminals",*message,A2aTarget::Terminal(request.reply,session),a2a_done_tx.clone());
                                } else {
                                    let _=request.reply.send(Err("Exchange new A2A pairing codes on both computers".into()));
                                }
                            }
                            Err(e)=>{let _=request.reply.send(Err(format!("{e:#}")));}
                        }
                        continue;
                    }
                    crate::model::ActionRoute::Daemon | crate::model::ActionRoute::Engine => {
                        if action == "task_reconcile" {
                            let prep = (|| -> Result<(String, crate::model::Task)> {
                                let scope = if request.token == admin_token || human {
                                    None
                                } else {
                                    Some(
                                        session_tokens
                                            .get(&request.token)
                                            .context("unauthorized")?
                                            .as_str(),
                                    )
                                };
                                authorize_command(&request.command, human, scope)?;
                                let task_id = crate::engine::field(args, "task_id")?.to_owned();
                                let task = store.task(&task_id)?;
                                ensure!(
                                    task.direction == crate::model::Direction::Outbound,
                                    "only outbound tasks can be reconciled"
                                );
                                Ok((task_id, task))
                            })();
                            match prep {
                                Ok((task_id, task)) => {
                                    if let Some(client) = a2a_service
                                        .as_ref()
                                        .and_then(|s| s.clients.get(&task.peer))
                                        .cloned()
                                    {
                                        let msg = crate::model::Envelope::new(
                                            &task_id,
                                            "fabric/status",
                                            "",
                                        );
                                        a2a_send(
                                            client,
                                            task.peer,
                                            "messages",
                                            msg,
                                            A2aTarget::Reconcile(Some(request.reply), task_id),
                                            a2a_done_tx.clone(),
                                        );
                                    } else {
                                        let _ = store.mark_status_unknown(&task_id);
                                        let _ = request.reply.send(Ok(json!({
                                            "task_id": task_id,
                                            "state": task.state,
                                            "reconciliation_status": "status_unknown",
                                            "reachable": false
                                        })));
                                    }
                                }
                                Err(e) => {
                                    let _ = request.reply.send(Err(format!("{e:#}")));
                                }
                            }
                            continue;
                        }
                    }
                }
            }
            let result=(|| -> Result<Value> {
                let scope=if request.token==admin_token || human {None}else{Some(session_tokens.get(&request.token).context("unauthorized")?.as_str())};
                authorize_command(&request.command,human,scope)?;
                crate::collaboration::guard(&store,&request.command,human,scope)?;
                match request.command {
                    Command::Fabric{action,..} if action=="daemon_stop"=>{stop_requested=true;Ok(json!({"stopping":true}))},
                    Command::Fabric{action,args}=>engine.command(&mut store,&config,&action,args,human,scope),
                    Command::Status=>Ok(json!({"name":config.name,"peer_id":local_id.to_string(),"listen":listeners,"running":running.len(),"version":env!("CARGO_PKG_VERSION"),"transport":config.transport,"a2a":a2a_service.as_ref().map(|s|&s.endpoint),"automatic":config.auto_network,"pairing_available":pairing.is_some(),"interfaces":crate::discovery::interfaces(),"terminals_running":store.objects("terminal_sessions")?.iter().filter(|t|t["host"]==local_id.to_string()&&["starting","running"].contains(&t["state"].as_str().unwrap_or(""))).count()})),
                    Command::Peers=>Ok(json!(config.peers.iter().map(|p|{
                        let route_table = a2a_service
                            .as_ref()
                            .and_then(|s| s.clients.get(&p.id))
                            .map(|c| c.route_table())
                            .unwrap_or_default();
                        json!({"name":p.name,"id":p.id,"connected":connected.contains(&p.id) && crate::engine::active(p),"route":routes.get(&p.id),"routes":route_table,"transport":config.transport,"connection_error":a2a_errors.get(&p.id),"needs_pairing":p.a2a.is_none(),"expired":!crate::engine::active(p),"allow_projects":p.allow_projects})
                    }).collect::<Vec<_>>())),
                    Command::Tasks=>Ok(serde_json::to_value(store.tasks()?)?),
                    Command::Task{task_id}=>{
                        let task=store.task(&task_id)?;
                        if scope.is_some(){store.audit(&task_id,"worker_status_read","Managed worker read its task through the scoped API")?;}
                        let mut v = serde_json::to_value(&task)?;
                        if let Some(rec) = store.object("reconciliation", &task_id)? {
                            v["reconciliation_status"] = rec["reconciliation_status"].clone();
                        }
                        if task.direction == crate::model::Direction::Outbound && task.state.is_cancelled() {
                            v["stop_status"] = json!(if matches!(task.state, crate::model::TaskState::Cancelled | crate::model::TaskState::Stopped) {
                                "stopped"
                            } else {
                                "stop_requested"
                            });
                        }
                        Ok(v)
                    },
                    Command::Events{after,task_id}=>Ok(serde_json::to_value(store.events(after.unwrap_or(0),task_id.as_deref())?)?),
                    Command::Delegate{peer,project,objective,request_id}=> {
                        let peer=config.peers.iter().find(|p|p.name==peer||p.id==peer).context("unknown peer; pair it in config.toml")?;
                        ensure!(!project.is_empty() && project.len()<=128,"invalid project alias");
                        Ok(serde_json::to_value(store.delegate(&peer.id,&project,&objective,request_id)?)?)
                    }
                    Command::Message{task_id,text,request_id}=>Ok(json!({"message_id":store.message(&task_id,&text,request_id)?})),
                    Command::Cancel{task_id}=>{store.cancel(&task_id)?;Ok(json!({"requested":true}))},
                }
            })().map_err(|e|format!("{e:#}"));
            let _=request.reply.send(result);
        }
        Some(incoming)=a2a_in.recv()=>{
            let crate::a2a::Incoming{peer,channel,message:request,reply}=incoming;
            let result=(||->Result<Vec<u8>>{
                let grant=config.peers.iter().find(|p|p.id==peer && crate::engine::active(p)).context("peer access revoked or expired")?;
                match channel.as_str(){
                    "get"=>{
                        crate::engine::authorize_peer(grant,"get",&request.task_id)?;
                        let t=store.task(&request.task_id)?;
                        ensure!(t.direction!="inbound" || grant.allow_projects.contains(&t.project),"project grant revoked");
                        Ok(serde_json::to_vec(&crate::a2a::task(&store,&peer,&request.task_id)?)?)
                    },
                    "terminals"=>Ok(serde_json::to_vec(&terminals.receive(&store,&config,&peer,&request)?)?),
                    "artifacts"=>{
                        crate::engine::authorize_peer(grant,&request.kind,&request.task_id)?;
                        let task=store.task(&request.task_id)?;
                        ensure!(task.direction!="inbound" || grant.allow_projects.contains(&task.project),"project grant revoked");
                        engine.chunk(&store,&peer,&request)
                    },
                    _=>{
                        if request.kind_enum().ok() == Some(crate::model::MessageKind::Status) {
                            crate::engine::authorize_peer(grant, "get", &request.task_id)?;
                            let t = store.task(&request.task_id)?;
                            ensure!(t.peer == peer, "task not found");
                            ensure!(
                                t.direction != "inbound" || grant.allow_projects.contains(&t.project),
                                "project grant revoked"
                            );
                            return Ok(serde_json::to_vec(&t)?);
                        }
                        let receipt=format!("{peer}:{}",request.id);
                        let fingerprint=blake3::hash(&serde_json::to_vec(&request)?).to_hex().to_string();
                        if let Some(old)=store.object("a2a_receipts",&receipt)? {
                            ensure!(old["fingerprint"]==fingerprint,"messageId reused with different content");
                        }
                        receive_message(&mut store,&mut engine,&config,&local_id.to_string(),&peer,&request)?;
                        store.put("a2a_receipts",&receipt,&json!({"fingerprint":fingerprint}))?;
                        if ["submit","message","cancel"].contains(&request.kind.as_str()) {Ok(serde_json::to_vec(&crate::a2a::task(&store,&peer,&request.task_id)?)?)}else{Ok(vec![])}
                    }
                }
            })();
            let ack=match result{Ok(data)=>Ack{accepted:true,error:String::new(),data},Err(e)=>Ack{accepted:false,error:format!("{e:#}"),data:vec![]}};
            let _=reply.send(ack);
        },
        Some(done)=a2a_done.recv()=>{
            match &done.result {
                Ok(_)=>{
                    connected.insert(done.peer.clone());
                    a2a_errors.remove(&done.peer);
                    let route_label = a2a_service
                        .as_ref()
                        .and_then(|s| s.clients.get(&done.peer))
                        .and_then(|c| c.last_route())
                        .map(|r| r.label)
                        .unwrap_or_else(|| "A2A · mutual TLS".into());
                    routes.insert(done.peer.clone(), route_label);
                },
                Err(e)=>{
                    connected.remove(&done.peer);
                    routes.remove(&done.peer);
                    a2a_errors.insert(done.peer.clone(),format!("{e:#}"));
                    if let Ok(tasks) = store.tasks() {
                        for t in tasks {
                            if t.peer == done.peer
                                && t.direction == crate::model::Direction::Outbound
                                && t.state.is_active()
                            {
                                let _ = store.mark_status_unknown(&t.id);
                            }
                        }
                    }
                }
            }
            match done.target {
                A2aTarget::Probe=>{
                    a2a_probes.remove(&done.peer);
                    if done.result.is_ok() {
                        let _ = crate::collaboration::renew_peer_leases(&store, &done.peer);
                        if let Some(client) = a2a_service
                            .as_ref()
                            .and_then(|s| s.clients.get(&done.peer))
                            .cloned()
                        {
                            let pending_submits: HashSet<String> = store
                                .pending()
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|(_, m)| m.kind == "submit")
                                .map(|(_, m)| m.task_id)
                                .collect();
                            for t in store.tasks().unwrap_or_default() {
                                if t.peer == done.peer
                                    && t.direction == crate::model::Direction::Outbound
                                    && t.state.is_active()
                                    && !pending_submits.contains(&t.id)
                                {
                                    let msg = crate::model::Envelope::new(
                                        &t.id,
                                        "fabric/status",
                                        "",
                                    );
                                    a2a_send(
                                        client.clone(),
                                        done.peer.clone(),
                                        "messages",
                                        msg,
                                        A2aTarget::Reconcile(None, t.id),
                                        a2a_done_tx.clone(),
                                    );
                                }
                            }
                        }
                    }
                },
                A2aTarget::Reconcile(reply, task_id) => {
                    match done.result {
                        Ok(ack) if ack.accepted => {
                            let res = (|| -> Result<Value> {
                                let remote: Value = serde_json::from_slice(&ack.data)?;
                                let updated = store.reconcile(&task_id, &remote)?;
                                Ok(json!({
                                    "task_id": task_id,
                                    "state": updated.state,
                                    "result": updated.result,
                                    "reconciliation_status": "reconciled",
                                    "reachable": true
                                }))
                            })();
                            if let Some(reply) = reply {
                                let _ = reply.send(res.map_err(|e| format!("{e:#}")));
                            }
                        }
                        _ => {
                            let _ = store.mark_status_unknown(&task_id);
                            if let Some(reply) = reply {
                                let res = store.task(&task_id).map(|t| {
                                    json!({
                                        "task_id": task_id,
                                        "state": t.state,
                                        "reconciliation_status": "status_unknown",
                                        "reachable": false
                                    })
                                });
                                let _ = reply.send(res.map_err(|e| format!("{e:#}")));
                            }
                        }
                    }
                }
                A2aTarget::Message(id)=>{
                    a2a_flights.remove(&id);
                    if let Ok(ack)=done.result{store.ack(&id,if ack.accepted{None}else{Some(&ack.error)})?;retry.remove(&id);}
                    else{let tries=retry.get(&id).map_or(1,|(_,n)|n.saturating_add(1));retry.insert(id,(Instant::now()+Duration::from_secs(2u64.pow(tries.min(5))),tries));}
                },
                A2aTarget::Artifact(transfer,index)=>{
                    a2a_chunks.remove(&(transfer.clone(),index));
                    match done.result{Ok(ack) if ack.accepted=>{if let Err(e)=engine.receive_chunk(&store,&transfer,index,&ack.data){store.audit("","artifact_integrity_error",&e.to_string())?;chunk_retry.insert(transfer,Instant::now()+Duration::from_secs(30));}},_=>{chunk_retry.insert(transfer,Instant::now()+Duration::from_secs(5));}}
                },
                A2aTarget::Terminal(reply,session)=>{
                    a2a_terminals = a2a_terminals.saturating_sub(1);
                    let result=done.result.and_then(|ack|{ensure!(ack.accepted,"{}",ack.error);Ok(serde_json::from_slice::<Value>(&ack.data)?)});
                    if let Ok(v)=&result{terminals.update_remote(&store,&session,v)?;}
                    let _=reply.send(result.map_err(|e|format!("{e:#}")));
                }
            }
        },
        Some(event)=runtime_rx.recv()=>match event {
            RuntimeEvent::Approval{task,id,request,reply}=>{engine.approval(&store,&config,&task,&id,request)?;approvals.insert(id,reply);},
            RuntimeEvent::Progress{task,text}=>crate::collaboration::publish_progress(&store,&local_id.to_string(),&task,&text)?,
            RuntimeEvent::Workspace{task,path,base}=>store.workspace(&task,&path,&base)?,
            RuntimeEvent::Session{task,session}=>{
                store.session(&task,&session)?;
                let _ = crate::collaboration::publish_progress(&store, &local_id.to_string(), &task, "Agent session started");
            },
            RuntimeEvent::Finished{task,state,text}=> {
                let yielded=store.object("yield",&task)?.is_some()&&state=="succeeded";
                store.finish(&task,if yielded{"waiting"}else{&state},&text)?;
                if yielded{store.delete("yield",&task)?;}
                if let Some((_,_,token))=running.remove(&task){session_tokens.remove(&token);}
                tracing::info!(task,state,"agent turn finished");
            }
        },
        _=tick.tick()=> {
            if let Err(e)=terminals.tick(&store,&config){tracing::error!(%e,"terminal service error");}
            if stop_requested{break;}
            if let Some(p)=&mut pairing {match p.tick(&dir,&mut config){Ok(changed)=>reload_network|=changed,Err(e)=>tracing::warn!(%e,"pairing update failed")}}
            if reload_network || network_tick.elapsed()>=Duration::from_secs(5) {
                match crate::a2a::listen_addresses(&config) {
                    Err(e) => tracing::error!(%e,"listen addresses unavailable; retrying"),
                    Ok(addresses) => {
                    let address_changed=addresses!=bound_addresses;
                    if reload_network || address_changed || a2a_service.is_none() {
                        // A pairing updates network trust without restarting running agent work.
                        drop(a2a_service.take());tokio::task::yield_now().await;
                        match crate::a2a::start(&dir,&config,a2a_in_tx.clone()).await {
                            Ok(s)=>{a2a_service=s;bound_addresses=addresses;reload_network=false;engine.connections_changed();peers=config.peers.iter().filter_map(|p|match p.id.parse::<PeerId>(){Ok(peer)=>Some((peer,p.clone())),Err(e)=>{tracing::warn!(peer=%p.id,%e,"dropping peer with invalid id");None}}).collect();},
                            Err(e)=>{reload_network=true;tracing::warn!(%e,"connection listener will retry");}
                        }
                        if address_changed {
                            drop(pairing.take());tokio::task::yield_now().await;
                            match crate::pairing::Pairing::start(&dir,&config).await {
                                Ok(p)=>pairing=p,
                                Err(e)=>tracing::error!(%e,"pairing listener restart failed"),
                            }
                        }
                        listeners=bound_addresses.iter().map(|a|format!("/ip{}/{}/tcp/{}/p2p/{local_id}",if a.is_ipv4(){4}else{6},a.ip(),a.port())).collect();
                    }
                    }
                }
                network_tick=Instant::now();
            }
            if probe_at.elapsed()>=Duration::from_secs(5) {
                if let Some(service)=&a2a_service {for (peer,client) in &service.clients {
                    if !a2a_probes.insert(peer.clone()){continue;}
                    let (peer,client,tx)=(peer.clone(),client.clone(),a2a_done_tx.clone());
                    tokio::spawn(async move{let result=client.probe().await.map(|_|Ack{accepted:true,error:String::new(),data:vec![]});let _=tx.send(A2aCompletion{peer,target:A2aTarget::Probe,result}).await;});
                }}
                probe_at=Instant::now();
            }
            if engine_tick.elapsed()>=Duration::from_secs(1){
                for (tid,(cancel,_,_)) in &running {
                    let Ok(task)=store.task(tid) else {tracing::warn!(task=%tid,"running task row missing; cancelling");cancel.cancel();continue;};
                    if task.peer!=local_id.to_string() {
                        let peer_ok = config.peers.iter().any(|p|p.id==task.peer&&crate::engine::active(p)&&p.allow_projects.contains(&task.project));
                        let access_ok = crate::collaboration::task_access(&store,tid).is_ok();
                        if !peer_ok || !access_ok {
                            let finish_turn = store
                                .object("task_meta", tid)
                                .ok()
                                .flatten()
                                .and_then(|m| {
                                    m["collaboration"]["expiry_policy"]
                                        .as_str()
                                        .map(|s| s == "finish_turn")
                                })
                                .unwrap_or(false);
                            if !peer_ok || !finish_turn {
                                cancel.cancel();
                            }
                        }
                    }
                }
                if let Err(e)=crate::collaboration::tick(&store){tracing::error!(%e,"consent expiry error");}
                if let Err(e)=engine.tick(&mut store,&config){tracing::error!(%e,"collaboration scheduler error");}
                if let Err(e)=crate::jobs::launch(&store,&dir,&config){tracing::error!(%e,"job scheduler error");}
                let transfers = match engine.transfer_requests(&store) { Ok(t)=>t, Err(e)=>{tracing::error!(%e,"artifact transfer scheduling error"); vec![]} };
                for (peer,transfer,index,msg) in transfers {
                    if chunk_retry.get(&transfer).is_some_and(|t|*t>Instant::now())
                        || a2a_chunks.contains_key(&(transfer.clone(),index))
                        || a2a_chunks.values().filter(|p|**p==peer).count()>=2
                    {
                        continue;
                    }
                    if let Some(client)=a2a_service.as_ref().and_then(|s|s.clients.get(&peer)) {
                        a2a_chunks.insert((transfer.clone(),index),peer.clone());
                        a2a_send(client.clone(),peer,"artifacts",msg,A2aTarget::Artifact(transfer,index),a2a_done_tx.clone());
                    }
                }
                let mut done=vec![];
                for aid in approvals.keys(){if let Some(mut a)=store.object("approvals",aid)? && (a["state"]=="decided"||a["state"]=="expired") {done.push((aid.clone(),a.clone()));a["state"]=json!("consumed");store.put("approvals",aid,&a)?;}}
                for (aid,a) in done{if let Some(reply)=approvals.remove(&aid){let _=reply.send(a);}}
                engine_tick=Instant::now();
            }

            // One in-flight message per peer preserves its durable outbox order.
            let mut busy:HashSet<String>=a2a_flights.values().cloned().collect();
            for (peer,msg) in store.pending()? {
                if let Err(e)=crate::collaboration::network_allowed(&store,&msg){let _=store.ack(&msg.id,Some(&e.to_string()));continue;}
                if !busy.insert(peer.clone()){continue;}
                if retry.get(&msg.id).is_some_and(|(when,_)|*when>Instant::now()){continue;}
                let Ok(peer_id)=peer.parse::<PeerId>() else {let _=store.ack(&msg.id,Some("invalid peer id in outbox"));continue;};
                if peer_id==local_id {store.ack(&msg.id,None)?;continue;}
                if !peers.get(&peer_id).is_some_and(crate::engine::active){store.ack(&msg.id,Some("peer grant revoked or expired"))?;continue;}
                if let Some(client)=a2a_service.as_ref().and_then(|s|s.clients.get(&peer)) {
                    a2a_flights.insert(msg.id.clone(),peer.clone());
                    let id=msg.id.clone();
                    a2a_send(client.clone(),peer,"messages",msg,A2aTarget::Message(id),a2a_done_tx.clone());
                } else {
                    a2a_errors.insert(peer,"Exchange new A2A pairing codes on both computers".into());
                }
            }
            for task in store.next_work()? {
                if task.state=="cancellation_requested" {
                    if let Some((token,_,_))=running.get(&task.id){token.cancel();}
                    else{let _=store.finish(&task.id,"cancelled","Cancelled before execution");}
                    continue;
                }
                if running.contains_key(&task.id)||running.len()>=config.max_concurrent{continue;}
                match store.object("task_meta",&task.id) {
                    Err(e)=>{tracing::warn!(task=%task.id,%e,"task meta unreadable; retrying next tick");continue;}
                    Ok(Some(meta))=>{let mut ready=true;for digest in meta["required_artifacts"].as_array().into_iter().flatten().filter_map(Value::as_str){match store.object("artifact_refs",&format!("{}:{digest}",task.id)){Ok(Some(_))=>{},_=>{ready=false;}}}if !ready{continue;}}
                    Ok(None)=>{}
                }
                // One runtime per project prevents concurrent mutations in this first slice.
                if running.values().any(|(_,project,_)|project==&task.project){continue;}
                let Some(project)=config.projects.get(&task.project).cloned() else {let _=store.finish(&task.id,"failed","Project is no longer configured");continue;};
                let authorized=task.peer==local_id.to_string()||config.peers.iter().any(|p|p.id==task.peer&&crate::engine::active(p)&&p.allow_projects.contains(&task.project));
                if !authorized{let _=store.finish(&task.id,"failed","Project grant revoked before execution");continue;}
                if let Err(e)=crate::collaboration::task_access(&store,&task.id){let _=store.finish(&task.id,"failed",&format!("Access ended before this turn: {e}"));continue;}
                let (task,mut prompt)=match store.begin(&task.id) { Ok(t)=>t, Err(e)=>{tracing::warn!(task=%task.id,%e,"task begin failed; retrying next tick");continue;} };
                if let Ok(Some(meta))=store.object("task_meta",&task.id) && !meta["capsule"].is_null(){prompt.push_str(&format!("\nPeer context capsule: {}",meta["capsule"]));}
                if let Ok(Some(capsule))=store.object("capsules",&task.id){prompt.push_str(&format!("\nSaved task context: {capsule}"));}
                let cancel=CancellationToken::new(); let token=crate::model::id();
                session_tokens.insert(token.clone(),task.id.clone());
                running.insert(task.id.clone(),(cancel.clone(),task.project.clone(),token.clone()));
                tokio::spawn(runtime::execute(runtime::Run{task,project,prompt,data_dir:dir.clone(),token,timeout:config.task_timeout_seconds,cancel,events:runtime_tx.clone()}));
            }
        }
    }} Ok(())}.await;
    terminals.close_all();
    let terminal_deadline = Instant::now() + Duration::from_secs(5);
    while terminals.closing() && Instant::now() < terminal_deadline {
        let _ = terminals.tick(&store, &config);
        terminals.close_all();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for (cancel, _, _) in running.values() {
        cancel.cancel();
    }
    // Mark unfinished work conservatively; restart must never blindly rerun it.
    for task in running.keys() {
        let _ = store.finish(
            task,
            "recovery_required",
            "Daemon shutdown during execution; inspect before retrying",
        );
    }
    http_task.abort();
    if let Some(task) = gateway_task {
        task.abort();
    }
    let _ = std::fs::remove_file(endpoint);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_scope_cannot_access_other_tasks_or_delegate() {
        assert!(
            authorize_command(
                &Command::Task {
                    task_id: "own".into()
                },
                false,
                Some("own")
            )
            .is_ok()
        );
        assert!(
            authorize_command(
                &Command::Message {
                    task_id: "other".into(),
                    text: "hi".into(),
                    request_id: None
                },
                false,
                Some("own")
            )
            .is_err()
        );
        assert!(
            authorize_command(
                &Command::Events {
                    after: None,
                    task_id: None
                },
                false,
                Some("own")
            )
            .is_err()
        );
        assert!(
            authorize_command(
                &Command::Delegate {
                    peer: "peer".into(),
                    project: "project".into(),
                    objective: "work".into(),
                    request_id: None
                },
                false,
                Some("own")
            )
            .is_err()
        );
        // Unknown actions rejected
        assert!(
            authorize_command(
                &Command::Fabric {
                    action: "unknown_action".into(),
                    args: json!({})
                },
                true,
                None
            )
            .is_err()
        );
        // Human-only actions rejected for admin (human=false) and workers
        for action in [
            "daemon_stop",
            "pairing_list",
            "pairing_connect",
            "collaboration_decide",
            "collaboration_control",
            "terminal_input",
            "config_set",
            "approval_decide",
            "patch_apply",
        ] {
            assert!(
                authorize_command(
                    &Command::Fabric {
                        action: action.into(),
                        args: json!({"task_id": "own"})
                    },
                    false,
                    None
                )
                .is_err(),
                "{action} must require human"
            );
            assert!(
                authorize_command(
                    &Command::Fabric {
                        action: action.into(),
                        args: json!({"task_id": "own"})
                    },
                    false,
                    Some("own")
                )
                .is_err(),
                "{action} must reject worker"
            );
            assert!(
                authorize_command(
                    &Command::Fabric {
                        action: action.into(),
                        args: json!({"task_id": "own"})
                    },
                    true,
                    None
                )
                .is_ok(),
                "{action} must allow human"
            );
        }
        // Worker-allowed Engine actions require matching task_id
        for action in [
            "child_delegate",
            "children",
            "task_yield",
            "capsule_put",
            "capsule_get",
            "artifact_import",
            "artifact_offer",
            "artifacts",
            "question",
            "answer",
            "jobs",
            "patch_create",
            "bundle_create",
        ] {
            assert!(
                authorize_command(
                    &Command::Fabric {
                        action: action.into(),
                        args: json!({"task_id": "own"})
                    },
                    false,
                    Some("own")
                )
                .is_ok()
            );
            assert!(
                authorize_command(
                    &Command::Fabric {
                        action: action.into(),
                        args: json!({"task_id": "other"})
                    },
                    false,
                    Some("own")
                )
                .is_err()
            );
        }
    }
}
