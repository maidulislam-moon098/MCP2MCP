//! A2A 0.3 JSON-RPC gateway. A distinct bearer identity owns its own tasks.
//! Bind to loopback; external deployments terminate TLS at a reverse proxy.
use crate::{
    config::Config,
    daemon::Request,
    model::{Command, id},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Semaphore, mpsc, oneshot};
#[derive(Clone)]
struct Gateway {
    tx: mpsc::Sender<Request>,
    admin: String,
    token: String,
    dir: PathBuf,
    card: Value,
    streams: Arc<Semaphore>,
    downloads: Arc<Semaphore>,
    submissions: Arc<tokio::sync::Mutex<()>>,
}
impl Gateway {
    async fn call(&self, command: Command) -> Result<Value> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Request {
                token: self.admin.clone(),
                command,
                reply,
            })
            .await?;
        rx.await?.map_err(anyhow::Error::msg)
    }
    fn ownership(&self, task: &str) -> Result<Value> {
        Store::open(&self.dir.join("fabric.db"))?
            .object("a2a", task)?
            .context("task not found")
    }
    async fn task(&self, tid: &str) -> Result<Value> {
        let store = Store::open(&self.dir.join("fabric.db"))?;
        let owner = store.object("a2a", tid)?.context("task not found")?;
        let t = self
            .call(Command::Task {
                task_id: tid.into(),
            })
            .await?;
        let mut state = match t["state"].as_str().unwrap_or("") {
            "queued" | "accepted" => "submitted",
            "running" | "cancellation_requested" => "working",
            "waiting" => "input-required",
            "succeeded" => "completed",
            "cancelled" => "canceled",
            _ => "failed",
        };
        if store
            .objects("approvals")?
            .iter()
            .any(|a| a["task_id"] == tid && a["state"] == "pending")
        {
            state = "input-required";
        }
        let artifacts:Vec<Value>=store.objects("artifact_refs")?.into_iter().filter(|a|a["task_id"]==tid).map(|a|json!({"artifactId":a["digest"],"name":a["name"],"parts":[{"kind":"file","file":{"name":a["name"],"mimeType":"application/octet-stream","uri":format!("{}artifacts/{}/{}",self.card["url"].as_str().unwrap(),tid,a["digest"].as_str().unwrap())}}],"metadata":{"blake3":a["digest"],"size":a["size"]}})).collect();
        let message = json!({"kind":"message","role":"agent","messageId":format!("{tid}-{state}"),"taskId":tid,"contextId":owner["context"],"parts":[{"kind":"text","text":t["result"]}]});
        Ok(
            json!({"kind":"task","id":tid,"contextId":owner["context"],"status":{"state":state,"message":message},"metadata":{"fabricState":t["state"]},"artifacts":artifacts}),
        )
    }
    async fn submit(&self, p: &Value) -> Result<String> {
        let _guard = self.submissions.lock().await;
        let m = &p["message"];
        ensure!(
            m["kind"] == "message" && m["role"] == "user",
            "expected a user message"
        );
        let mid = m["messageId"].as_str().context("messageId required")?;
        ensure!(mid.len() <= 256, "message ID too long");
        let parts = m["parts"].as_array().context("parts required")?;
        ensure!(
            parts.iter().all(|p| p["kind"] == "text"),
            "this agent accepts text parts"
        );
        let text = parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let store = Store::open(&self.dir.join("fabric.db"))?;
        let fingerprint = blake3::hash(p.to_string().as_bytes()).to_hex().to_string();
        let previous = store.object("a2a_messages", mid)?;
        if let Some(previous) = &previous {
            ensure!(
                previous["fingerprint"] == fingerprint,
                "messageId reused with different content"
            );
            if previous["state"] == "submitted" {
                return Ok(previous["task_id"].as_str().unwrap().into());
            }
        }
        let tid = previous
            .as_ref()
            .and_then(|v| v["task_id"].as_str())
            .or_else(|| m["taskId"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(id);
        let receipt = previous
            .as_ref()
            .and_then(|v| v["receipt"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(id);
        store.put(
            "a2a_messages",
            mid,
            &json!({"task_id":tid,"fingerprint":fingerprint,"receipt":receipt,"state":"pending"}),
        )?;
        if m["taskId"].is_string() {
            self.ownership(&tid)?;
            self.call(Command::Message {
                task_id: tid.clone(),
                text,
                request_id: Some(receipt.clone()),
            })
            .await?;
        } else {
            let peer = p["metadata"]["peer"]
                .as_str()
                .context("metadata.peer required")?;
            let project = p["metadata"]["project"]
                .as_str()
                .context("metadata.project required")?;
            if store.object("a2a", &tid)?.is_none() {
                store.put("a2a",&tid,&json!({"context":m["contextId"].as_str().map(str::to_owned).unwrap_or_else(id)}))?;
            }
            let mut end = text.len().min(4000);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let consent=self.call(Command::Fabric{action:"collaboration_request".into(),args:json!({"peer":peer,"project":project,"purpose":&text[..end],"request_id":tid})}).await?;
            ensure!(
                consent["state"] == "approved",
                "Local human permission required. Review collaboration {} in mcp2mcp, then retry the same messageId.",
                tid
            );
            self.call(Command::Fabric {
                action: "collaboration_delegate".into(),
                args: json!({"collaboration_id":tid,"objective":text,"request_id":tid}),
            })
            .await?;
        }
        store.put(
            "a2a_messages",
            mid,
            &json!({"task_id":tid,"fingerprint":fingerprint,"receipt":receipt,"state":"submitted"}),
        )?;
        Ok(tid)
    }
}
async fn agent_card(State(g): State<Gateway>) -> Json<Value> {
    Json(g.card)
}
fn error(id: Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}
async fn rpc(State(g): State<Gateway>, headers: HeaderMap, Json(v): Json<Value>) -> Response {
    if headers.get("authorization").and_then(|h| h.to_str().ok())
        != Some(&format!("Bearer {}", g.token))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let reqid = v["id"].clone();
    if v["jsonrpc"] != "2.0" || v["method"].as_str().is_none() {
        return error(reqid, -32600, "Invalid request");
    }
    let method = v["method"].as_str().unwrap();
    let p = &v["params"];
    let result: Result<Value> = async {
        match method {
            "message/send" | "message/stream" => {
                let tid = g.submit(p).await?;
                g.task(&tid).await
            }
            "tasks/get" | "tasks/resubscribe" => {
                g.task(p["id"].as_str().context("id required")?).await
            }
            "tasks/cancel" => {
                let tid = p["id"].as_str().context("id required")?;
                g.ownership(tid)?;
                g.call(Command::Cancel {
                    task_id: tid.into(),
                })
                .await?;
                g.task(tid).await
            }
            "agent/getAuthenticatedExtendedCard" => Ok(g.card.clone()),
            _ => anyhow::bail!("Method not supported"),
        }
    }
    .await;
    let value = match result {
        Ok(v) => v,
        Err(e) => {
            return error(
                reqid,
                if method.starts_with("tasks/pushNotification") {
                    -32003
                } else if ![
                    "message/send",
                    "message/stream",
                    "tasks/get",
                    "tasks/resubscribe",
                    "tasks/cancel",
                    "agent/getAuthenticatedExtendedCard",
                ]
                .contains(&method)
                {
                    -32601
                } else {
                    -32602
                },
                &e.to_string(),
            );
        }
    };
    if !["message/stream", "tasks/resubscribe"].contains(&method) {
        return Json(json!({"jsonrpc":"2.0","id":reqid,"result":value})).into_response();
    }
    let permit = match g.streams.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => return StatusCode::TOO_MANY_REQUESTS.into_response(),
    };
    let stream = async_stream::stream! {let _permit=permit;let tid=value["id"].as_str().unwrap().to_owned();yield Ok::<_,Infallible>(Event::default().data(json!({"jsonrpc":"2.0","id":reqid,"result":value}).to_string()));let mut previous=Value::Null;let mut finished=false;
         for _ in 0..3600{match g.task(&tid).await{Ok(task)=>{let state=task["status"]["state"].as_str().unwrap_or("failed");let done=["completed","failed","canceled","rejected"].contains(&state);if task!=previous{if task["artifacts"]!=previous["artifacts"]{for artifact in task["artifacts"].as_array().into_iter().flatten(){let event=json!({"kind":"artifact-update","taskId":tid,"contextId":task["contextId"],"artifact":artifact,"append":false,"lastChunk":true});yield Ok(Event::default().data(json!({"jsonrpc":"2.0","id":reqid,"result":event}).to_string()));}}let event=json!({"kind":"status-update","taskId":tid,"contextId":task["contextId"],"status":task["status"],"final":done});yield Ok(Event::default().data(json!({"jsonrpc":"2.0","id":reqid,"result":event}).to_string()));previous=task;}
    if done{finished=true;break;}},Err(e)=>{yield Ok(Event::default().data(json!({"jsonrpc":"2.0","id":reqid,"error":{"code":-32603,"message":e.to_string()}}).to_string()));break;}}tokio::time::sleep(Duration::from_secs(1)).await;}
        if !finished&& let Ok(task)=g.task(&tid).await{yield Ok(Event::default().data(json!({"jsonrpc":"2.0","id":reqid,"result":{"kind":"status-update","taskId":tid,"contextId":task["contextId"],"status":task["status"],"final":false}}).to_string()));}
        };
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}
pub async fn start(
    dir: &Path,
    c: &Config,
    tx: mpsc::Sender<Request>,
    admin: String,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    let Some(address) = &c.gateway else {
        return Ok(None);
    };
    let addr: std::net::SocketAddr = address.parse()?;
    ensure!(
        addr.ip().is_loopback(),
        "A2A must bind loopback; put a TLS reverse proxy in front for remote access"
    );
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let token = crate::config::ensure_token(dir, "a2a.token")?;
    let url = format!("http://{}/", listener.local_addr()?);
    let card = json!({"protocolVersion":"0.3.0","name":c.name,"description":"Delegate coding work through paired mcp2mcp devices. Set metadata.peer and metadata.project when submitting.","url":url,"version":env!("CARGO_PKG_VERSION"),"preferredTransport":"JSONRPC","capabilities":{"streaming":true,"pushNotifications":false},"defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],"securitySchemes":{"bearer":{"type":"http","scheme":"bearer"}},"security":[{"bearer":[]}],"skills":[{"id":"delegate","name":"Distributed coding","description":"Execute work on paired coding agents","tags":["coding","collaboration"]}]});
    let g = Gateway {
        tx,
        admin,
        token,
        dir: dir.into(),
        card,
        streams: Arc::new(Semaphore::new(32)),
        downloads: Arc::new(Semaphore::new(32)),
        submissions: Arc::new(tokio::sync::Mutex::new(())),
    };
    let app = Router::new()
        .route("/.well-known/agent-card.json", get(agent_card))
        .route("/", post(rpc))
        .route("/artifacts/{task}/{digest}", get(download))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .with_state(g);
    Ok(Some(tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!(%e,"A2A gateway stopped");
        }
    })))
}

async fn download(
    State(g): State<Gateway>,
    headers: HeaderMap,
    axum::extract::Path((task, digest)): axum::extract::Path<(String, String)>,
) -> Response {
    if headers.get("authorization").and_then(|h| h.to_str().ok())
        != Some(&format!("Bearer {}", g.token))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let result = (|| -> Result<_> {
        g.ownership(&task)?;
        let store = Store::open(&g.dir.join("fabric.db"))?;
        ensure!(
            store
                .object("artifact_refs", &format!("{task}:{digest}"))?
                .is_some(),
            "artifact not found"
        );
        let cas = crate::artifacts::Artifacts::new(&g.dir)?;
        let manifest = cas.manifest(&digest)?;
        Ok((cas, manifest))
    })();
    let (cas, manifest) = match result {
        Ok(v) => v,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let permit = match g.downloads.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => return StatusCode::TOO_MANY_REQUESTS.into_response(),
    };
    let stream = async_stream::try_stream! {let _permit=permit;for chunk in manifest.chunks{let cas=cas.clone();let bytes=tokio::task::spawn_blocking(move||cas.chunk(&chunk.digest)).await.map_err(std::io::Error::other)?.map_err(std::io::Error::other)?;yield axum::body::Bytes::from(bytes);}};
    let stream: std::pin::Pin<
        Box<
            dyn futures::Stream<Item = std::result::Result<axum::body::Bytes, std::io::Error>>
                + Send,
        >,
    > = Box::pin(stream);
    let body = axum::body::Body::from_stream(stream);
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/octet-stream"),
            (axum::http::header::CONTENT_DISPOSITION, "attachment"),
        ],
        body,
    )
        .into_response()
}
