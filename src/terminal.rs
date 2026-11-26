//! Interactive agent PTYs. One initiating device owns keyboard control.
//! Output is byte-preserving, bounded, and durable; input is never replayed after a restart.
use crate::{
    config::{Config, Runtime},
    engine::field,
    model::{Envelope, id, now},
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

const RETAIN: u64 = 2 * 1024 * 1024;
const ACTIVE_LIMIT: usize = 8;
const NS: &str = "terminal_sessions";
pub enum Route {
    Local(Value),
    Remote {
        peer: String,
        message: Box<Envelope>,
        session: String,
    },
}
enum Control {
    Input(Vec<u8>),
    Resize(u16, u16),
    Close,
}
enum Event {
    Ready(String, PathBuf),
    Bytes(String, Vec<u8>),
    Exit(String, String, String),
}
struct Worker {
    tx: mpsc::SyncSender<Control>,
    inputs: VecDeque<String>,
}
pub struct Terminals {
    local: String,
    dir: PathBuf,
    workers: HashMap<String, Worker>,
    tx: mpsc::SyncSender<Event>,
    rx: mpsc::Receiver<Event>,
}
fn live(v: &Value) -> bool {
    matches!(v["state"].as_str(), Some("starting" | "running"))
}
fn get(s: &Store, session: &str) -> Result<Value> {
    s.object(NS, session)?.context("Unknown terminal session")
}
/// Append accumulated PTY bytes for each session as one contiguous row.
fn flush_output(s: &Store, batch: &mut HashMap<String, Vec<Vec<u8>>>) {
    for (session, chunks) in batch.drain() {
        let data = chunks.concat();
        if data.is_empty() {
            continue;
        }
        if let Err(e) = write_output(s, &session, data) {
            tracing::warn!(session=%session,%e,"terminal output write failed");
        }
    }
}
fn write_output(s: &Store, session: &str, data: Vec<u8>) -> Result<()> {
    let mut v = get(s, session)?;
    let start = v["cursor"].as_u64().unwrap_or(0);
    let end = start + data.len() as u64;
    s.conn.execute(
        "INSERT INTO terminal_output(session,start,data) VALUES(?,?,?)",
        params![session, start, data],
    )?;
    s.conn.execute(
        "DELETE FROM terminal_output WHERE session=? AND start+length(data)<?",
        params![session, end.saturating_sub(RETAIN)],
    )?;
    v["cursor"] = json!(end);
    s.put(NS, session, &v)?;
    Ok(())
}
fn dimensions(a: &Value) -> Result<(u16, u16)> {
    let cols = a["cols"].as_u64().unwrap_or(80);
    let rows = a["rows"].as_u64().unwrap_or(24);
    ensure!(
        (20..=400).contains(&cols) && (5..=200).contains(&rows),
        "Terminal size outside supported range"
    );
    Ok((cols as u16, rows as u16))
}
impl Terminals {
    pub fn new(s: &Store, dir: &Path, local: String) -> Result<Self> {
        for mut v in s.objects(NS)? {
            if v["host"] == local && live(&v) {
                v["state"] = json!("interrupted");
                v["error"] = json!(
                    "Connection service restarted. Open a new session; previous output is available."
                );
                s.put(NS, field(&v, "id")?, &v)?;
            }
        }
        let (tx, rx) = mpsc::sync_channel(64);
        Ok(Self {
            local,
            dir: dir.into(),
            workers: HashMap::new(),
            tx,
            rx,
        })
    }
    pub fn route(
        &mut self,
        s: &Store,
        c: &Config,
        action: &str,
        mut a: Value,
        human: bool,
    ) -> Result<Route> {
        if action == "terminal_list" {
            return Ok(Route::Local(json!(s.objects(NS)?)));
        }
        ensure!(
            [
                "terminal_open",
                "terminal_read",
                "terminal_input",
                "terminal_resize",
                "terminal_close"
            ]
            .contains(&action),
            "Unknown terminal operation"
        );
        if ["terminal_input", "terminal_resize", "terminal_close"].contains(&action) {
            ensure!(
                human,
                "Keyboard control requires the human desktop connection"
            );
        }
        let (session, host) = if action == "terminal_open" {
            if a["session_id"].is_null() {
                a["session_id"] = json!(id());
            }
            let session = field(&a, "session_id")?.to_owned();
            uuid::Uuid::parse_str(&session)?;
            let target = a["peer"].as_str().unwrap_or("local");
            let host = if target == "local" || target == self.local {
                self.local.clone()
            } else {
                c.peers
                    .iter()
                    .find(|p| p.id == target || p.name == target)
                    .context("Pair this computer first")?
                    .id
                    .clone()
            };
            (session, host)
        } else {
            let session = field(&a, "session_id")?.to_owned();
            let v = get(s, &session)?;
            (session, field(&v, "host")?.to_owned())
        };
        if host == self.local {
            let owner = self.local.clone();
            return Ok(Route::Local(self.execute(s, c, &owner, action, a)?));
        }
        let p = c
            .peers
            .iter()
            .find(|p| p.id == host)
            .context("Device is no longer paired")?;
        crate::engine::authorize_peer(p, "submit", &session)?;
        if action == "terminal_open" {
            let project = field(&a, "project")?;
            ensure!(project.len() <= 128, "Invalid project");
            dimensions(&a)?;
            ensure!(
                a["objective"].as_str().unwrap_or("").len() <= 16384,
                "Prompt too long"
            );
            if let Some(old) = s.object(NS, &session)? {
                ensure!(
                    old["host"] == host
                        && old["project"] == project
                        && old["objective"] == a["objective"],
                    "Session ID already belongs to another request"
                );
            } else {
                s.put(NS,&session,&json!({"id":session,"host":host,"owner":self.local,"project":project,"objective":a["objective"],"state":"connecting","created_at":now(),"cols":a["cols"],"rows":a["rows"],"cursor":0}))?;
            }
        }
        let mut message = Envelope::new(&session, action, "");
        message.data = serde_json::to_vec(&a)?;
        ensure!(message.data.len() <= 32768, "Terminal request too large");
        Ok(Route::Remote {
            peer: host,
            message: Box::new(message),
            session,
        })
    }
    pub fn receive(&mut self, s: &Store, c: &Config, peer: &str, m: &Envelope) -> Result<Value> {
        ensure!(
            m.version == 1 && m.data.len() <= 32768,
            "Invalid terminal frame"
        );
        let grant = c
            .peers
            .iter()
            .find(|p| p.id == peer)
            .context("Unpaired device")?;
        crate::engine::authorize_peer(grant, "submit", &m.task_id)?;
        let a: Value = serde_json::from_slice(&m.data)?;
        ensure!(a["session_id"] == m.task_id, "Session mismatch");
        self.execute(s, c, peer, &m.kind, a)
    }
    fn execute(
        &mut self,
        s: &Store,
        c: &Config,
        owner: &str,
        action: &str,
        a: Value,
    ) -> Result<Value> {
        let session = field(&a, "session_id")?;
        uuid::Uuid::parse_str(session)?;
        if action == "terminal_open" {
            let alias = field(&a, "project")?;
            let project = c.projects.get(alias).context("Unknown project")?;
            ensure!(
                project.terminal_enabled,
                "Interactive terminals are disabled for this project. Enable them in Settings on the executing computer."
            );
            if owner != self.local {
                let p = c
                    .peers
                    .iter()
                    .find(|p| p.id == owner)
                    .context("Unpaired device")?;
                ensure!(
                    p.allow_projects.iter().any(|x| x == alias),
                    "Project is not granted to this device"
                );
            }
            if let Some(old) = s.object(NS, session)? {
                ensure!(
                    old["owner"] == owner
                        && old["host"] == self.local
                        && old["project"] == alias
                        && old["objective"] == a["objective"],
                    "Session ID already belongs to another request"
                );
                return Ok(old);
            }
            ensure!(
                self.workers.len() < ACTIVE_LIMIT,
                "Eight terminals are already open; close one first"
            );
            ensure!(
                s.objects(NS)?.len() < 256,
                "Terminal history limit reached (256 sessions)"
            );
            let (cols, rows) = dimensions(&a)?;
            let objective = a["objective"].as_str().unwrap_or("");
            ensure!(objective.len() <= 16384, "Prompt too long");
            let v = json!({"id":session,"host":self.local,"owner":owner,"project":alias,"objective":a["objective"],"state":"starting","created_at":now(),"cols":cols,"rows":rows,"cursor":0,"runtime":project.runtime});
            s.put(NS, session, &v)?;
            let (tx, rx) = mpsc::sync_channel(128);
            self.workers.insert(
                session.into(),
                Worker {
                    tx,
                    inputs: VecDeque::new(),
                },
            );
            let out = self.tx.clone();
            let name = session.to_owned();
            let project = project.clone();
            let dir = self.dir.clone();
            let objective = objective.to_owned();
            std::thread::spawn(move || {
                if let Err(e) = run_pty(&name, &dir, &project, &objective, (cols, rows), rx, &out) {
                    let _ = out.send(Event::Exit(name, "failed".into(), format!("{e:#}")));
                }
            });
            return Ok(v);
        }
        let mut v = get(s, session)?;
        ensure!(v["host"] == self.local, "Terminal is hosted elsewhere");
        // The executor can inspect or stop its own process. Only the initiating device types.
        ensure!(
            v["owner"] == owner
                || owner == self.local && ["terminal_read", "terminal_close"].contains(&action),
            "This device does not own keyboard control"
        );
        let project = c
            .projects
            .get(field(&v, "project")?)
            .context("Project removed")?;
        if owner != self.local {
            let p = c
                .peers
                .iter()
                .find(|p| p.id == owner)
                .context("Pairing revoked")?;
            ensure!(
                project.terminal_enabled && p.allow_projects.iter().any(|x| v["project"] == *x),
                "Terminal access revoked"
            );
        }
        match action {
            "terminal_read" => {
                let after = a["after"].as_u64().unwrap_or(0);
                let end = v["cursor"].as_u64().unwrap_or(0);
                ensure!(after <= i64::MAX as u64, "Invalid terminal cursor");
                let oldest: Option<u64> = s.conn.query_row(
                    "SELECT min(start) FROM terminal_output WHERE session=?",
                    [session],
                    |r| r.get(0),
                )?;
                let start = oldest.unwrap_or(end);
                let cursor = after.max(start).min(end);
                let mut bytes = Vec::new();
                let mut q=s.conn.prepare("SELECT start,data FROM terminal_output WHERE session=? AND start+length(data)>? ORDER BY start LIMIT 16")?;
                for row in q.query_map(params![session, cursor], |r| {
                    Ok((r.get::<_, u64>(0)?, r.get::<_, Vec<u8>>(1)?))
                })? {
                    let (offset, data) = row?;
                    let skip = cursor.saturating_sub(offset) as usize;
                    // Batched rows can be large; keep responses within the RPC body limit.
                    const MAX_READ: usize = 64 * 1024;
                    let chunk = &data[skip.min(data.len())..];
                    let take = chunk.len().min(MAX_READ - bytes.len());
                    bytes.extend_from_slice(&chunk[..take]);
                    if bytes.len() >= MAX_READ {
                        break;
                    }
                }
                Ok(
                    json!({"session":v,"start":cursor,"cursor":cursor+bytes.len() as u64,"truncated":after<start||after>end,"data":STANDARD.encode(bytes)}),
                )
            }
            "terminal_input" => {
                ensure!(live(&v), "Terminal has ended");
                let key = field(&a, "input_id")?;
                uuid::Uuid::parse_str(key)?;
                let bytes = STANDARD.decode(field(&a, "data")?)?;
                ensure!(bytes.len() <= 8192, "Input exceeds 8 KiB");
                let worker = self
                    .workers
                    .get_mut(session)
                    .context("Terminal is not running")?;
                if !worker.inputs.iter().any(|k| k == key) {
                    worker
                        .tx
                        .try_send(Control::Input(bytes))
                        .context("Terminal input is busy; try again")?;
                    worker.inputs.push_back(key.into());
                    if worker.inputs.len() > 256 {
                        worker.inputs.pop_front();
                    }
                }
                Ok(json!({"accepted":true}))
            }
            "terminal_resize" => {
                let (cols, rows) = dimensions(&a)?;
                let worker = self
                    .workers
                    .get(session)
                    .context("Terminal is not running")?;
                worker
                    .tx
                    .try_send(Control::Resize(cols, rows))
                    .context("Terminal is busy")?;
                v["cols"] = json!(cols);
                v["rows"] = json!(rows);
                s.put(NS, session, &v)?;
                Ok(v)
            }
            "terminal_close" => {
                if let Some(worker) = self.workers.get(session) {
                    worker
                        .tx
                        .try_send(Control::Close)
                        .context("Terminal is busy")?;
                } else {
                    v["state"] = json!("closed");
                    s.put(NS, session, &v)?;
                }
                Ok(json!({"closing":true}))
            }
            _ => bail!("Unknown terminal operation"),
        }
    }
    pub fn update_remote(&self, s: &Store, session: &str, value: &Value) -> Result<()> {
        if let Some(old) = s.object(NS, session)? {
            let new = if value["session"].is_object() {
                &value["session"]
            } else {
                value
            };
            if new["id"] == session && new["host"] == old["host"] && new["owner"] == self.local {
                s.put(NS, session, new)?;
            }
        }
        Ok(())
    }
    pub fn closing(&self) -> bool {
        !self.workers.is_empty()
    }
    pub fn close_all(&self) {
        for worker in self.workers.values() {
            let _ = worker.tx.try_send(Control::Close);
        }
    }
    pub fn tick(&mut self, s: &Store, c: &Config) -> Result<()> {
        // Batch PTY output per drain: one insert/delete/put per session per tick
        // instead of one per 4 KiB chunk.
        let mut batch: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
        for _ in 0..128 {
            let event = match self.rx.try_recv() {
                Ok(e) => e,
                Err(_) => break,
            };
            match event {
                Event::Bytes(id, data) => {
                    batch.entry(id).or_default().push(data);
                }
                Event::Ready(id, path) => {
                    flush_output(s, &mut batch);
                    let mut v = get(s, &id)?;
                    v["state"] = json!("running");
                    v["workspace"] = json!(path);
                    s.put(NS, &id, &v)?;
                }
                Event::Exit(id, state, error) => {
                    flush_output(s, &mut batch);
                    let mut v = get(s, &id)?;
                    v["state"] = json!(state);
                    v["error"] = json!(error);
                    s.put(NS, &id, &v)?;
                    self.workers.remove(&id);
                }
            }
        }
        flush_output(s, &mut batch);
        for (id, worker) in &self.workers {
            let v = get(s, id)?;
            let allowed = c
                .projects
                .get(field(&v, "project")?)
                .is_some_and(|p| p.terminal_enabled)
                && (v["owner"] == self.local
                    || c.peers.iter().any(|p| {
                        v["owner"] == p.id
                            && crate::engine::active(p)
                            && p.allow_operations.iter().any(|x| x == "tasks")
                            && p.allow_projects.iter().any(|x| v["project"] == *x)
                    }));
            if !allowed {
                let _ = worker.tx.try_send(Control::Close);
            }
        }
        Ok(())
    }
}
fn run_pty(
    session: &str,
    dir: &Path,
    project: &crate::config::Project,
    objective: &str,
    size: (u16, u16),
    rx: mpsc::Receiver<Control>,
    out: &mpsc::SyncSender<Event>,
) -> Result<()> {
    let (cols, rows) = size;
    let path = if project.writable {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(crate::workspace::prepare(&project.path, dir, session))?
            .0
    } else {
        project.path.clone()
    };
    let pair = native_pty_system().openpty(PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let mut command = CommandBuilder::new(
        project
            .executable
            .as_deref()
            .unwrap_or_else(|| project.runtime.default_binary()),
    );
    command.cwd(&path);
    command.env_remove("FABRIC_SESSION_TOKEN");
    command.env_remove("FABRIC_TASK_ID");
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    match project.runtime {
        Runtime::Codex => {
            command.args([
                "--sandbox",
                if project.writable {
                    "workspace-write"
                } else {
                    "read-only"
                },
                "--ask-for-approval",
                "on-request",
            ]);
            if let Some(model) = &project.model {
                command.args(["--model", model]);
            }
            if !objective.is_empty() {
                command.arg("--");
                command.arg(objective);
            }
        }
        Runtime::Opencode => {
            let permissions = if project.writable {
                json!({"*":"ask","read":"allow","glob":"allow","grep":"allow","list":"allow"})
            } else {
                json!({"*":"deny","read":"allow","glob":"allow","grep":"allow","list":"allow"})
            };
            command.env("OPENCODE_CONFIG_CONTENT",json!({"permission":permissions,"agent":{"fabric-terminal":{"description":"Interactive Fabric session","mode":"primary","permission":permissions}}}).to_string());
            command.args(["--agent", "fabric-terminal"]);
            if let Some(model) = &project.model {
                command.args(["--model", model]);
            }
            if !objective.is_empty() {
                command.args(["--prompt", objective]);
            }
        }
        Runtime::Claude | Runtime::Gemini => {
            if let Some(model) = &project.model {
                command.args(["--model", model]);
            }
            if !objective.is_empty() {
                command.arg(objective);
            }
        }
        Runtime::Aider => {
            if !project.writable {
                command.arg("--chat-mode");
                command.arg("ask");
            }
            if let Some(model) = &project.model {
                command.args(["--model", model]);
            }
            if !objective.is_empty() {
                command.args(["--message", objective]);
            }
        }
        Runtime::Goose => {
            command.arg("session");
        }
        Runtime::Copilot => {
            command.arg("copilot");
        }
        Runtime::Cursor | Runtime::Windsurf => {
            command.arg(&path);
        }
    }
    let mut child = pair.slave.spawn_command(command)?;
    let child_pid = child.process_id();
    drop(pair.slave);
    let mut writer = pair.master.take_writer()?;
    let mut reader = pair.master.try_clone_reader()?;
    out.send(Event::Ready(session.into(), path))?;
    let sender = out.clone();
    let name = session.to_owned();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if sender
                        .send(Event::Bytes(name.clone(), buf[..n].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    let mut closed = false;
    let result = (|| -> Result<String> {
        loop {
            if let Some(exit) = child.try_wait()? {
                return Ok(if exit.success() {
                    String::new()
                } else {
                    format!("Agent exited: {exit}")
                });
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Control::Input(bytes)) => {
                    writer.write_all(&bytes)?;
                    writer.flush()?;
                }
                Ok(Control::Resize(cols, rows)) => pair.master.resize(PtySize {
                    cols,
                    rows,
                    pixel_width: 0,
                    pixel_height: 0,
                })?,
                Ok(Control::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    closed = true;
                    child.kill()?;
                    let _ = child.wait();
                    return Ok(String::new());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // portable-pty creates a new session/process group; stop descendants too.
    #[cfg(unix)]
    if let Some(pid) = child_pid {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    drop(writer);
    drop(pair.master);
    // The reader publishes final bytes before exit; do not lose the final screen.
    let _ = reader.join();
    let error = result?;
    out.send(Event::Exit(
        session.into(),
        if closed {
            "closed"
        } else if error.is_empty() {
            "exited"
        } else {
            "failed"
        }
        .into(),
        error,
    ))?;
    Ok(())
}
