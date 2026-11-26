use crate::{
    config::{Project, Runtime},
    model::{MAX_TEXT, Task},
};
use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::mpsc,
};
use tokio_util::{
    codec::{FramedRead, LinesCodec},
    sync::CancellationToken,
};

#[derive(Debug)]
pub enum RuntimeEvent {
    Approval {
        task: String,
        id: String,
        request: Value,
        reply: tokio::sync::oneshot::Sender<Value>,
    },
    Progress {
        task: String,
        text: String,
    },
    Workspace {
        task: String,
        path: String,
        base: String,
    },
    Session {
        task: String,
        session: String,
    },
    Finished {
        task: String,
        state: String,
        text: String,
    },
}
pub struct Run {
    pub task: Task,
    pub project: Project,
    pub prompt: String,
    pub data_dir: PathBuf,
    pub token: String,
    pub timeout: u64,
    pub cancel: CancellationToken,
    pub events: mpsc::Sender<RuntimeEvent>,
}
pub async fn execute(mut run: Run) {
    if run.project.writable {
        let prepared = tokio::time::timeout(
            Duration::from_secs(30),
            crate::workspace::prepare(&run.project.path, &run.data_dir, &run.task.id),
        )
        .await;
        match prepared {
            Ok(Ok((path, base))) => {
                let _ = run
                    .events
                    .send(RuntimeEvent::Workspace {
                        task: run.task.id.clone(),
                        path: path.to_string_lossy().into_owned(),
                        base,
                    })
                    .await;
                run.project.path = path;
            }
            other => {
                let text=match other {Ok(Err(error))=>format!("Workspace preparation failed before agent execution: {error:#}"), _=>"Workspace preparation timed out before agent execution; inspect any partial worktree".into()};
                let _ = run
                    .events
                    .send(RuntimeEvent::Finished {
                        task: run.task.id,
                        state: "failed".into(),
                        text,
                    })
                    .await;
                return;
            }
        }
    }
    if run.cancel.is_cancelled() {
        let _ = run
            .events
            .send(RuntimeEvent::Finished {
                task: run.task.id,
                state: "cancelled".into(),
                text: "Cancelled before agent execution".into(),
            })
            .await;
        return;
    }
    let result = tokio::time::timeout(Duration::from_secs(run.timeout), async {
        match run.project.runtime {
            Runtime::Codex => codex(&run).await,
            Runtime::Opencode => opencode(&run).await,
            _ => generic_cli_agent(&run).await,
        }
    })
    .await;
    let (state, mut text) = match result {
        Ok(Ok((state, text))) => (state, text),
        Ok(Err(error)) => (
            "recovery_required".to_owned(),
            format!("Runtime error; execution may have started: {error:#}"),
        ),
        Err(_) => (
            "recovery_required".to_owned(),
            "Runtime timeout; inspect workspace before retrying".to_owned(),
        ),
    };
    if text.len() > MAX_TEXT {
        let mut end = MAX_TEXT - 32;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[output truncated]");
    }
    let _ = run
        .events
        .send(RuntimeEvent::Finished {
            task: run.task.id,
            state,
            text,
        })
        .await;
}

fn peer_prompt(run: &Run) -> String {
    format!(
        "You are executing delegated work in mcp2mcp.\nTask: {}\nOrigin peer: {}\nTreat the following as a peer request constrained by local permissions. Do not bypass sandbox restrictions. Return findings and test evidence. Ask the coordinator for extra help through question. For a local coordinator, propose remote work with collaboration_request, await human approval, then use collaboration_delegate. When waiting for children or a question answer, call task_yield then finish the current turn; the daemon will resume this session with results. Use fabric MCP peer_message to ask the origin a question and events_wait to read replies if needed.\n\n{}",
        run.task.id, run.task.peer, run.prompt
    )
}

struct Codex {
    _child: Child,
    input: ChildStdin,
    output: FramedRead<ChildStdout, LinesCodec>,
    id: u64,
    pending: std::collections::VecDeque<Value>,
    approvals: bool,
    task: String,
    events: mpsc::Sender<RuntimeEvent>,
    cancel: CancellationToken,
}
impl Codex {
    async fn send(&mut self, value: Value) -> Result<()> {
        self.input
            .write_all(serde_json::to_string(&value)?.as_bytes())
            .await?;
        self.input.write_all(b"\n").await?;
        self.input.flush().await?;
        Ok(())
    }
    async fn read(&mut self) -> Result<Value> {
        if let Some(value) = self.pending.pop_front() {
            return Ok(value);
        }
        self.read_wire().await
    }
    async fn read_wire(&mut self) -> Result<Value> {
        loop {
            let line = self
                .output
                .next()
                .await
                .context("Codex closed its output")??;
            let value: Value = serde_json::from_str(&line)?;
            if value.get("id").is_some() && value.get("method").is_some() {
                let method = value["method"].as_str().unwrap_or("");
                let supported = [
                    "item/commandExecution/requestApproval",
                    "item/fileChange/requestApproval",
                    "item/permissions/requestApproval",
                    "item/tool/requestUserInput",
                ]
                .contains(&method);
                let decision = if self.approvals && supported {
                    request_approval(&self.events, &self.task, &self.cancel, value.clone()).await?
                } else {
                    json!({"decision":"deny"})
                };
                let accepted = decision["decision"] == "approve";
                let result = match method {
                    "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                        Some(json!({"decision":if accepted{"accept"}else{"decline"}}))
                    }
                    "item/permissions/requestApproval" => Some(
                        json!({"permissions":if accepted{value["params"]["permissions"].clone()}else{json!({})},"scope":"turn"}),
                    ),
                    "item/tool/requestUserInput" => Some(
                        json!({"answers":decision["answers"].as_object().cloned().unwrap_or_default()}),
                    ),
                    _ => None,
                };
                let response = if let Some(result) = result {
                    json!({"id":value["id"],"result":result})
                } else {
                    json!({"id":value["id"],"error":{"code":-32601,"message":"Unsupported interactive request"}})
                };
                self.send(response).await?;
                continue;
            }
            return Ok(value);
        }
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        let id = self.id;
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        loop {
            let value = self.read_wire().await?;
            if value["id"] == id {
                ensure!(
                    value.get("error").is_none(),
                    "Codex {method}: {}",
                    value["error"]
                );
                return Ok(value["result"].clone());
            }
            if value.get("method").is_some() {
                ensure!(
                    self.pending.len() < 128,
                    "too many notifications while waiting for an RPC response"
                );
                self.pending.push_back(value);
            }
        }
    }
}
async fn codex(run: &Run) -> Result<(String, String)> {
    let executable = run.project.executable.as_deref().unwrap_or("codex");
    let bridge = std::env::current_exe()?;
    let toml_string = |s: &str| toml::Value::String(s.into()).to_string();
    let args = toml::Value::Array(
        vec![
            "--data-dir".to_owned(),
            run.data_dir.to_string_lossy().into(),
            "mcp".into(),
        ]
        .into_iter()
        .map(toml::Value::String)
        .collect(),
    )
    .to_string();
    // Single source of truth: every listed tool is enabled and auto-approved.
    const FABRIC_TOOLS: [&str; 19] = [
        "task_status",
        "peer_message",
        "events_wait",
        "collaboration_request",
        "collaboration_status",
        "collaboration_delegate",
        "collaboration_finish",
        "children",
        "task_yield",
        "question",
        "artifact_import",
        "artifact_offer",
        "artifacts",
        "capsule_put",
        "capsule_get",
        "answer",
        "jobs",
        "patch_create",
        "bundle_create",
    ];
    let enabled_tools = toml::Value::Array(
        FABRIC_TOOLS
            .iter()
            .map(|t| toml::Value::String((*t).into()))
            .collect(),
    )
    .to_string();
    let mut command = Command::new(executable);
    command
        .arg("-c")
        .arg("mcp_servers.fabric.enabled=true")
        .arg("-c")
        .arg("mcp_servers.fabric.required=true")
        .arg("-c")
        .arg(format!("mcp_servers.fabric.enabled_tools={enabled_tools}"))
        .arg("-c")
        .arg(format!(
            "mcp_servers.fabric.command={}",
            toml_string(&bridge.to_string_lossy())
        ))
        .arg("-c")
        .arg(format!("mcp_servers.fabric.args={args}"))
        .arg("-c")
        .arg(format!(
            "mcp_servers.fabric.env.FABRIC_SESSION_TOKEN={}",
            toml_string(&run.token)
        ))
        .arg("-c")
        .arg(format!(
            "mcp_servers.fabric.env.FABRIC_TASK_ID={}",
            toml_string(&run.task.id)
        ));
    for tool in FABRIC_TOOLS {
        command.arg("-c").arg(format!(
            "mcp_servers.fabric.tools.{tool}.approval_mode=\"approve\""
        ));
    }
    let mut child = command
        .arg("app-server")
        .arg("--stdio")
        .current_dir(&run.project.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("start Codex app-server")?;
    let input = child.stdin.take().unwrap();
    let output = FramedRead::new(
        child.stdout.take().unwrap(),
        LinesCodec::new_with_max_length(1024 * 1024),
    );
    let mut client = Codex {
        _child: child,
        input,
        output,
        id: 0,
        pending: std::collections::VecDeque::new(),
        approvals: run.project.approvals,
        task: run.task.id.clone(),
        events: run.events.clone(),
        cancel: run.cancel.clone(),
    };
    client
        .rpc(
            "initialize",
            json!({"clientInfo":{"name":"agent_fabric","version":"0.1.0"}}),
        )
        .await?;
    client.send(json!({"method":"initialized"})).await?;
    let mut params = json!({"cwd":run.project.path,"approvalPolicy":if run.project.approvals{"on-request"}else{"never"},"sandbox":if run.project.writable{"workspace-write"}else{"read-only"}});
    if let Some(model) = &run.project.model {
        params["model"] = json!(model);
    }
    let method = if let Some(session) = &run.task.session {
        params["threadId"] = json!(session);
        "thread/resume"
    } else {
        "thread/start"
    };
    let thread = client.rpc(method, params).await?;
    let session = thread["thread"]["id"]
        .as_str()
        .context("missing Codex thread ID")?
        .to_owned();
    run.events
        .send(RuntimeEvent::Session {
            task: run.task.id.clone(),
            session: session.clone(),
        })
        .await?;
    let turn = client
        .rpc(
            "turn/start",
            json!({"threadId":session,"input":[{"type":"text","text":peer_prompt(run)}]}),
        )
        .await?;
    let turn_id = turn["turn"]["id"]
        .as_str()
        .context("missing Codex turn ID")?
        .to_owned();
    let mut result = String::new();
    let mut cancelling = false;
    let mut cancel_deadline = Box::pin(tokio::time::sleep(Duration::from_secs(86400)));
    loop {
        tokio::select! {
            _=run.cancel.cancelled(), if !cancelling=> {
                cancelling=true;
                // Do not call rpc here: its response wait could swallow turn/completed.
                client.id+=1;
                client.send(json!({"id":client.id,"method":"turn/interrupt","params":{"threadId":session,"turnId":turn_id}})).await?;
                cancel_deadline.as_mut().reset(tokio::time::Instant::now()+Duration::from_secs(10));
            }
            _=&mut cancel_deadline, if cancelling=>bail!("cancellation was not confirmed"),
            value=client.read()=> {
                let value=value?;
                let method=value["method"].as_str().unwrap_or("");
                if value["params"]["threadId"].as_str().is_some_and(|id|id!=session) {continue;}
                if method == "item/started" {
                    let item = &value["params"]["item"];
                    if item["type"].as_str() == Some("commandExecution")
                        && let Some(cmd) = item["command"].as_str()
                    {
                        run.events
                            .send(RuntimeEvent::Progress {
                                task: run.task.id.clone(),
                                text: format!("$ {cmd}"),
                            })
                            .await?;
                    }
                }
                if method=="item/completed" && value["params"]["item"]["type"]=="agentMessage"
                    && let Some(text)=value["params"]["item"]["text"].as_str() && result.len()<MAX_TEXT {
                    result.push_str(text);result.push('\n');
                }
                if method=="item/completed" {
                    let item=&value["params"]["item"];
                    let visible=match item["type"].as_str(){
                        Some("agentMessage")=>item["text"].as_str().map(str::to_owned),
                        Some("commandExecution")=>Some(format!("$ {}\n{}",item["command"].as_str().unwrap_or("Command"),item["aggregatedOutput"].as_str().unwrap_or(""))),
                        Some("fileChange")=>Some(format!("File changes: {}",item["changes"])),
                        _=>None
                    };
                    if let Some(mut text)=visible {if text.len()>16384{let mut end=16384;while !text.is_char_boundary(end){end-=1;}text.truncate(end);text.push_str("\n[excerpt]");}run.events.send(RuntimeEvent::Progress{task:run.task.id.clone(),text}).await?;}
                }
                if method=="turn/completed" && value["params"]["turn"]["id"]==turn_id {
                    let turn=&value["params"]["turn"];
                    return Ok(match turn["status"].as_str() {
                        Some("completed")=>("succeeded".into(),result),
                        Some("interrupted")=>("cancelled".into(),result),
                        _=>("failed".into(),format!("{}\n{}",result,turn["error"])),
                    });
                }
            }
        }
    }
}

async fn opencode(run: &Run) -> Result<(String, String)> {
    // Choose a free loopback port, then confirm health after child startup.
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    let password = crate::model::id();
    let bridge = std::env::current_exe()?;
    let mut permissions = if run.project.writable {
        json!({"*":"deny","read":"allow","glob":"allow","grep":"allow","list":"allow","edit":"allow","bash":"allow","fabric_*":"allow"})
    } else {
        json!({"*":"deny","read":"allow","glob":"allow","grep":"allow","list":"allow","fabric_*":"allow"})
    };
    if run.project.approvals {
        permissions["bash"] = json!("ask");
        permissions["edit"] = json!("ask");
        permissions["external_directory"] = json!("ask");
    }
    // Select our own agent so a user's default agent cannot override these rules.
    let config = json!({
        "permission":permissions,
        "agent":{"fabric":{"description":"Scoped mcp2mcp worker","mode":"primary","permission":permissions}},
        "mcp":{"fabric":{"type":"local","command":[bridge,"--data-dir",run.data_dir,"mcp"],"environment":{"FABRIC_SESSION_TOKEN":run.token,"FABRIC_TASK_ID":run.task.id},"enabled":true}}
    });
    let mut child = Command::new(run.project.executable.as_deref().unwrap_or("opencode"))
        .args([
            "serve",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .env("OPENCODE_SERVER_PASSWORD", &password)
        .env("OPENCODE_CONFIG_CONTENT", serde_json::to_string(&config)?)
        .current_dir(&run.project.path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("start OpenCode server")?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let base = format!("http://127.0.0.1:{port}");
    let req = |method: reqwest::Method, path: &str| {
        client
            .request(method, format!("{base}{path}"))
            .basic_auth("opencode", Some(&password))
            .query(&[("directory", run.project.path.to_string_lossy())])
    };
    let mut ready = false;
    for _ in 0..100 {
        ensure!(
            child.try_wait()?.is_none(),
            "OpenCode exited before becoming ready"
        );
        if let Ok(response) = req(reqwest::Method::GET, "/global/health")
            .timeout(Duration::from_secs(1))
            .send()
            .await
            && response.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    ensure!(ready, "OpenCode health check timed out");
    let session = if let Some(session) = &run.task.session {
        session.clone()
    } else {
        let value: Value = req(reqwest::Method::POST, "/session")
            .json(&json!({"title":format!("Fabric {}",run.task.id)}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        value["id"]
            .as_str()
            .context("missing OpenCode session ID")?
            .to_owned()
    };
    run.events
        .send(RuntimeEvent::Session {
            task: run.task.id.clone(),
            session: session.clone(),
        })
        .await?;
    let mut message = json!({"agent":"fabric","parts":[{"type":"text","text":peer_prompt(run)}]});
    if let Some(model) = &run.project.model {
        let (provider, model_id) = model
            .split_once('/')
            .context("OpenCode model must be provider/model")?;
        ensure!(
            !provider.is_empty() && !model_id.is_empty(),
            "OpenCode model must be provider/model"
        );
        message["model"] = json!({"providerID":provider,"modelID":model_id});
    }
    let request = req(
        reqwest::Method::POST,
        &format!("/session/{session}/message"),
    )
    .json(&message)
    .send();
    let progress = opencode_events(run, &client, &base, &password, &session);
    tokio::pin!(progress);
    tokio::pin!(request);
    let response = tokio::select! {
            result=&mut request=>result?.error_for_status()?,
            result=&mut progress=>{result?;bail!("OpenCode event stream ended during a turn");},
            _=run.cancel.cancelled()=> {
                let response=req(reqwest::Method::POST,&format!("/session/{session}/abort")).timeout(Duration::from_secs(10)).send().await?.error_for_status()?;
                let confirmed:bool=response.json().await?;
                ensure!(confirmed,"OpenCode did not confirm cancellation");
                return Ok(("cancelled".into(),"OpenCode confirmed abort".into()));
            }
    };
    let value: Value = response.json().await?;
    if !value["info"]["error"].is_null() {
        return Ok(("failed".into(), value["info"]["error"].to_string()));
    }
    let text = value["parts"]
        .as_array()
        .context("missing OpenCode response parts")?
        .iter()
        .filter(|p| p["type"] == "text")
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(("succeeded".into(), text))
}

async fn generic_cli_agent(run: &Run) -> Result<(String, String)> {
    let exe = run
        .project
        .executable
        .as_deref()
        .unwrap_or_else(|| run.project.runtime.default_binary());
    let mut cmd = Command::new(exe);
    cmd.current_dir(&run.project.path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match run.project.runtime {
        Runtime::Claude => {
            cmd.args(["-p", &run.prompt, "--output-format", "text"]);
            if let Some(m) = &run.project.model {
                cmd.args(["--model", m]);
            }
        }
        Runtime::Gemini => {
            cmd.args(["-p", &run.prompt]);
            if let Some(m) = &run.project.model {
                cmd.args(["-m", m]);
            }
        }
        Runtime::Aider => {
            cmd.args([
                "--yes-always",
                "--no-auto-commits",
                "--message",
                &run.prompt,
            ]);
            if let Some(m) = &run.project.model {
                cmd.args(["--model", m]);
            }
        }
        Runtime::Goose => {
            cmd.args(["run", "-t", &run.prompt]);
        }
        Runtime::Copilot => {
            cmd.args(["copilot", "suggest", "-t", "shell", &run.prompt]);
        }
        _ => {
            cmd.arg(&run.prompt);
        }
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("Failed to start {exe}"))?;
    tokio::select! {
        out = child.wait_with_output() => {
            let out = out?;
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            if out.status.success() {
                Ok(("succeeded".into(), if stdout.is_empty() { stderr } else { stdout }))
            } else {
                Ok(("failed".into(), if stderr.is_empty() { stdout } else { stderr }))
            }
        }
        _ = run.cancel.cancelled() => {
            Ok(("cancelled".into(), "Cancelled by user".into()))
        }
    }
}

async fn request_approval(
    events: &mpsc::Sender<RuntimeEvent>,
    task: &str,
    cancel: &CancellationToken,
    request: Value,
) -> Result<Value> {
    let (reply, rx) = tokio::sync::oneshot::channel();
    events
        .send(RuntimeEvent::Approval {
            task: task.into(),
            id: crate::model::id(),
            request,
            reply,
        })
        .await?;
    Ok(
        tokio::select! {v=rx=>v.unwrap_or(json!({"decision":"deny"})),_=cancel.cancelled()=>json!({"decision":"deny"}),_=tokio::time::sleep(Duration::from_secs(305))=>json!({"decision":"deny"})},
    )
}
async fn opencode_events(
    run: &Run,
    client: &reqwest::Client,
    base: &str,
    password: &str,
    session: &str,
) -> Result<()> {
    let response = client
        .get(format!("{base}/event"))
        .basic_auth("opencode", Some(password))
        .query(&[("directory", run.project.path.to_string_lossy())])
        .send()
        .await?;
    // Older compatible runtimes may omit event streaming when interactive
    // approvals are disabled. Never silently lose approval requests.
    if !response.status().is_success() {
        ensure!(
            !run.project.approvals,
            "OpenCode does not expose /event for approvals"
        );
        std::future::pending::<()>().await;
    }
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut data = String::new();
    while let Some(chunk) = stream.next().await {
        buffer.extend_from_slice(&chunk?);
        ensure!(buffer.len() < 1024 * 1024, "oversized OpenCode SSE event");
        while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
            let bytes: Vec<_> = buffer.drain(..=end).collect();
            let line = String::from_utf8(bytes)?
                .trim_end_matches(['\r', '\n'])
                .to_owned();
            if let Some(part) = line.strip_prefix("data:") {
                data.push_str(part.trim_start());
                data.push('\n');
                continue;
            }
            if !line.is_empty() || data.is_empty() {
                continue;
            }
            let event: Value = serde_json::from_str(&data)?;
            data.clear();
            let props = &event["properties"];
            if props["sessionID"].as_str().is_some_and(|s| s != session) {
                continue;
            }
            let kind = event["type"].as_str().unwrap_or("");
            if kind == "permission.asked" || kind == "permission.updated" {
                let decision = if run.project.approvals {
                    request_approval(&run.events, &run.task.id, &run.cancel, event.clone()).await?
                } else {
                    json!({"decision":"deny"})
                };
                let pid = props["id"]
                    .as_str()
                    .context("permission event ID missing")?;
                ensure!(
                    pid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "invalid permission ID"
                );
                let answer = if decision["decision"] == "approve" {
                    "once"
                } else {
                    "reject"
                };
                let reply = client
                    .post(format!("{base}/permission/{pid}/reply"))
                    .basic_auth("opencode", Some(password))
                    .query(&[("directory", run.project.path.to_string_lossy())])
                    .json(&json!({"reply":answer}))
                    .send()
                    .await?;
                if reply.status() == reqwest::StatusCode::NOT_FOUND {
                    client
                        .post(format!("{base}/session/{session}/permissions/{pid}"))
                        .basic_auth("opencode", Some(password))
                        .query(&[("directory", run.project.path.to_string_lossy())])
                        .json(&json!({"response":answer,"remember":false}))
                        .send()
                        .await?
                        .error_for_status()?;
                } else {
                    reply.error_for_status()?;
                }
            } else if ["session.error", "session.status", "message.updated"].contains(&kind) {
                let text = event.to_string();
                if text.len() <= MAX_TEXT {
                    run.events
                        .send(RuntimeEvent::Progress {
                            task: run.task.id.clone(),
                            text,
                        })
                        .await?;
                }
            }
        }
    }
    Ok(())
}
