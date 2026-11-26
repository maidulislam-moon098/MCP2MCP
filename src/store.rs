use crate::model::{Direction, Envelope, Event, MAX_TEXT, MessageKind, Task, TaskState, id, now};
use anyhow::{Result, bail, ensure};
use prost::Message;
use rusqlite::{Connection, OptionalExtension, params};
use std::{path::Path, str::FromStr};

pub const CURRENT_SCHEMA_VERSION: i64 = 3;

pub struct Store {
    pub(crate) conn: Connection,
}
impl Store {
    pub fn audit(&self, task: &str, kind: &str, text: &str) -> Result<()> {
        Self::event(&self.conn, task, kind, text)
    }
    pub fn open(path: &Path) -> Result<Self> {
        let mut conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Self::migrate(&mut conn)?;
        let store = Self { conn };
        ensure!(
            store.schema_version()? == CURRENT_SCHEMA_VERSION,
            "database schema version mismatch"
        );
        Ok(store)
    }
    pub fn schema_version(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_version",
            [],
            |r| r.get(0),
        )?)
    }
    fn migrate(conn: &mut Connection) -> Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_version (
                version INTEGER PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );",
        )?;
        let current: i64 = conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_version",
            [],
            |r| r.get(0),
        )?;
        for version in (current + 1)..=CURRENT_SCHEMA_VERSION {
            let tx = conn.transaction()?;
            match version {
                1 => {
                    tx.execute_batch(
                        "CREATE TABLE IF NOT EXISTS objects (
                            namespace TEXT NOT NULL,
                            id TEXT NOT NULL,
                            value TEXT NOT NULL,
                            PRIMARY KEY(namespace, id)
                        );
                        CREATE TABLE IF NOT EXISTS tasks (
                            id TEXT PRIMARY KEY,
                            peer TEXT NOT NULL,
                            direction TEXT NOT NULL,
                            project TEXT NOT NULL,
                            objective TEXT NOT NULL,
                            state TEXT NOT NULL,
                            result TEXT NOT NULL DEFAULT '',
                            session TEXT,
                            created_at INTEGER NOT NULL
                        );
                        CREATE TABLE IF NOT EXISTS inbox (
                            peer TEXT NOT NULL,
                            id TEXT NOT NULL,
                            PRIMARY KEY(peer, id)
                        );
                        CREATE TABLE IF NOT EXISTS outbox (
                            id TEXT PRIMARY KEY,
                            peer TEXT NOT NULL,
                            payload BLOB NOT NULL
                        );
                        CREATE TABLE IF NOT EXISTS events (
                            cursor INTEGER PRIMARY KEY AUTOINCREMENT,
                            task_id TEXT NOT NULL,
                            kind TEXT NOT NULL,
                            text TEXT NOT NULL,
                            created_at INTEGER NOT NULL
                        );
                        CREATE TABLE IF NOT EXISTS followups (
                            id TEXT PRIMARY KEY,
                            task_id TEXT NOT NULL,
                            text TEXT NOT NULL,
                            consumed INTEGER NOT NULL DEFAULT 0
                        );
                        CREATE TABLE IF NOT EXISTS local_receipts (
                            id TEXT PRIMARY KEY,
                            task_id TEXT NOT NULL,
                            text TEXT NOT NULL
                        );",
                    )?;
                }
                2 => {
                    let columns = tx
                        .prepare("PRAGMA table_info(tasks)")?
                        .query_map([], |row| row.get::<_, String>(1))?
                        .collect::<Result<Vec<_>, _>>()?;
                    for column in ["workspace", "base_revision"] {
                        if !columns.iter().any(|name| name == column) {
                            tx.execute_batch(&format!(
                                "ALTER TABLE tasks ADD COLUMN {column} TEXT"
                            ))?;
                        }
                    }
                }
                3 => {
                    tx.execute_batch(
                        "CREATE TABLE IF NOT EXISTS terminal_output (
                            session TEXT NOT NULL,
                            start INTEGER NOT NULL,
                            data BLOB NOT NULL,
                            PRIMARY KEY(session, start)
                        );",
                    )?;
                }
                _ => bail!("unknown schema migration version {version}"),
            }
            tx.execute(
                "INSERT INTO schema_version(version, applied_at) VALUES (?, ?)",
                params![version, now()],
            )?;
            tx.pragma_update(None, "user_version", version)?;
            tx.commit()?;
        }
        Ok(())
    }
    fn event(conn: &Connection, task: &str, kind: &str, text: &str) -> Result<()> {
        conn.execute(
            "INSERT INTO events(task_id,kind,text,created_at) VALUES (?,?,?,?)",
            params![task, kind, text, now()],
        )?;
        Ok(())
    }
    fn enqueue(conn: &Connection, peer: &str, message: &Envelope) -> Result<()> {
        conn.execute(
            "INSERT INTO outbox(id,peer,payload) VALUES (?,?,?)",
            params![message.id, peer, message.encode_to_vec()],
        )?;
        Ok(())
    }
    fn task_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
        Ok(Task {
            id: r.get(0)?,
            peer: r.get(1)?,
            direction: r.get(2)?,
            project: r.get(3)?,
            objective: r.get(4)?,
            state: r.get(5)?,
            result: r.get(6)?,
            session: r.get(7)?,
            created_at: r.get(8)?,
            workspace: r.get(9)?,
            base_revision: r.get(10)?,
        })
    }
    pub fn task(&self, id: &str) -> Result<Task> {
        Ok(self.conn.query_row("SELECT id,peer,direction,project,objective,state,result,session,created_at,workspace,base_revision FROM tasks WHERE id=?", [id], Self::task_row)?)
    }
    pub fn tasks(&self) -> Result<Vec<Task>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,peer,direction,project,objective,state,result,session,created_at,workspace,base_revision FROM tasks ORDER BY created_at DESC,id LIMIT 200",
        )?;
        let rows = stmt.query_map([], Self::task_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
    pub fn delegate(
        &mut self,
        peer: &str,
        project: &str,
        objective: &str,
        request_id: Option<String>,
    ) -> Result<Task> {
        self.delegate_meta(
            peer,
            project,
            objective,
            request_id,
            &serde_json::Value::Null,
        )
    }
    pub fn delegate_meta(
        &mut self,
        peer: &str,
        project: &str,
        objective: &str,
        request_id: Option<String>,
        meta: &serde_json::Value,
    ) -> Result<Task> {
        ensure!(
            !objective.trim().is_empty() && objective.len() <= MAX_TEXT,
            "objective must contain 1..65536 bytes"
        );
        let task_id = request_id.unwrap_or_else(id);
        uuid::Uuid::parse_str(&task_id)?;
        if let Ok(existing) = self.task(&task_id) {
            ensure!(
                existing.peer == peer
                    && existing.project == project
                    && existing.objective == objective
                    && existing.direction == Direction::Outbound,
                "request_id already belongs to a different request"
            );
            return Ok(existing);
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO tasks(id,peer,direction,project,objective,state,created_at) VALUES (?,?,?,?,?,?,?)",
            params![
                task_id,
                peer,
                Direction::Outbound,
                project,
                objective,
                TaskState::Queued,
                now()
            ],
        )?;
        let mut msg = Envelope::new(&task_id, MessageKind::Submit.as_str(), objective);
        msg.project = project.into();
        if !meta.is_null() {
            msg.data = serde_json::to_vec(meta)?;
            tx.execute(
                "INSERT INTO objects(namespace,id,value) VALUES ('task_meta',?,?)",
                params![task_id, meta.to_string()],
            )?;
            if let Some(parent) = meta["parent"].as_str() {
                let child = serde_json::json!({"id":task_id,"parent":parent,"notified":false});
                tx.execute(
                    "INSERT INTO objects(namespace,id,value) VALUES ('children',?,?)",
                    params![task_id, child.to_string()],
                )?;
            }
        }
        Self::enqueue(&tx, peer, &msg)?;
        Self::event(
            &tx,
            &task_id,
            "queued",
            "Task persisted locally; delivery pending",
        )?;
        Self::event(&tx, &task_id, "sending", "Sending task to peer")?;
        tx.commit()?;
        self.task(&task_id)
    }
    pub fn receive(&mut self, peer: &str, msg: &Envelope) -> Result<()> {
        ensure!(msg.version == 1, "unsupported protocol version");
        uuid::Uuid::parse_str(&msg.id)?;
        uuid::Uuid::parse_str(&msg.task_id)?;
        ensure!(
            msg.text.len() <= MAX_TEXT && msg.project.len() <= 128,
            "message too large"
        );
        if self
            .conn
            .query_row(
                "SELECT 1 FROM inbox WHERE peer=? AND id=?",
                params![peer, msg.id],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        {
            return Ok(());
        }
        let task = self.task(&msg.task_id).ok();
        let kind = msg.kind_enum()?;
        if kind != MessageKind::Submit {
            ensure!(
                task.as_ref().is_some_and(|t| t.peer == peer),
                "task does not belong to this peer"
            );
        }
        let tx = self.conn.transaction()?;
        match kind {
            MessageKind::Submit => {
                ensure!(!msg.text.trim().is_empty(), "empty objective");
                if let Some(t) = task {
                    ensure!(
                        t.direction == Direction::Inbound
                            && t.peer == peer
                            && t.project == msg.project
                            && t.objective == msg.text,
                        "conflicting task identity"
                    );
                } else {
                    let active: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM tasks WHERE peer=? AND direction='inbound' AND state IN ('accepted','running','cancellation_requested')",
                        [peer],
                        |r| r.get(0),
                    )?;
                    ensure!(active < 64, "peer has reached the 64 active-task limit");
                    tx.execute(
                        "INSERT INTO tasks(id,peer,direction,project,objective,state,created_at) VALUES (?,?,?,?,?,?,?)",
                        params![
                            msg.task_id,
                            peer,
                            Direction::Inbound,
                            msg.project,
                            msg.text,
                            TaskState::Accepted,
                            now()
                        ],
                    )?;
                    Self::event(
                        &tx,
                        &msg.task_id,
                        TaskState::Accepted.as_str(),
                        "Remote task durably accepted",
                    )?;
                    let mut update = Envelope::new(&msg.task_id, MessageKind::Update.as_str(), "");
                    update.state = TaskState::Accepted.to_string();
                    Self::enqueue(&tx, peer, &update)?;
                }
            }
            MessageKind::Update => {
                let t = task.as_ref().unwrap();
                ensure!(
                    t.direction == Direction::Outbound,
                    "only executor may update this task"
                );
                let state = msg.state_enum()?;
                ensure!(state.is_valid_executor_update(), "invalid state");
                // The outbox is sent in peer order. Terminal cancellation is never reopened.
                if t.state != TaskState::Cancelled {
                    let allow_state_change = if t.state.is_cancelled() {
                        state.is_terminal() && state != TaskState::RecoveryRequired
                    } else {
                        true
                    };
                    if allow_state_change {
                        tx.execute(
                            "UPDATE tasks SET state=?,result=? WHERE id=?",
                            params![state, msg.text, msg.task_id],
                        )?;
                    }
                    Self::event(&tx, &msg.task_id, state.as_str(), &msg.text)?;
                    if !msg.workspace.is_empty() {
                        ensure!(
                            msg.workspace.len() <= 4096 && msg.base_revision.len() <= 128,
                            "invalid workspace metadata"
                        );
                        tx.execute(
                            "UPDATE tasks SET workspace=?,base_revision=? WHERE id=?",
                            params![msg.workspace, msg.base_revision, msg.task_id],
                        )?;
                    }
                }
            }
            MessageKind::Message => {
                let t = task.as_ref().unwrap();
                Self::event(&tx, &msg.task_id, "peer_message", &msg.text)?;
                if t.direction == Direction::Inbound {
                    ensure!(
                        t.state.can_accept_followup(),
                        "task cannot accept follow-up work"
                    );
                    if !t.state.is_running() {
                        tx.execute(
                            "INSERT INTO followups(id,task_id,text) VALUES (?,?,?)",
                            params![msg.id, msg.task_id, msg.text],
                        )?;
                        tx.execute(
                            "UPDATE tasks SET state=? WHERE id=?",
                            params![TaskState::Accepted, msg.task_id],
                        )?;
                    }
                }
            }
            MessageKind::Cancel => {
                ensure!(
                    task.as_ref().unwrap().direction == Direction::Inbound,
                    "only task origin may cancel execution"
                );
                tx.execute(
                    "UPDATE tasks SET state='cancellation_requested' WHERE id=? AND state NOT IN ('succeeded','failed','cancelled','stopped','interrupted')",
                    [&msg.task_id],
                )?;
                Self::event(
                    &tx,
                    &msg.task_id,
                    TaskState::CancellationRequested.as_str(),
                    "",
                )?;
            }
            _ => bail!("unknown message kind"),
        }
        if kind == MessageKind::Submit && !msg.data.is_empty() {
            let meta: serde_json::Value = serde_json::from_slice(&msg.data)?;
            tx.execute("INSERT INTO objects(namespace,id,value) VALUES ('task_meta',?,?) ON CONFLICT(namespace,id) DO NOTHING",params![msg.task_id,meta.to_string()])?;
        }
        tx.execute(
            "INSERT INTO inbox(peer,id) VALUES (?,?)",
            params![peer, msg.id],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn object(&self, namespace: &str, id: &str) -> Result<Option<serde_json::Value>> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM objects WHERE namespace=? AND id=?",
                params![namespace, id],
                |r| r.get(0),
            )
            .optional()?;
        value
            .map(|v| serde_json::from_str(&v).map_err(Into::into))
            .transpose()
    }
    pub fn objects(&self, namespace: &str) -> Result<Vec<serde_json::Value>> {
        let values = self
            .conn
            .prepare("SELECT value FROM objects WHERE namespace=? ORDER BY rowid")?
            .query_map([namespace], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        values
            .into_iter()
            .map(|v| Ok(serde_json::from_str(&v)?))
            .collect()
    }
    /// Count task_meta rows bound to one collaboration without parsing every row.
    pub fn count_collab_tasks(&self, key: &str, origin: Option<&str>) -> Result<i64> {
        let sql = if origin.is_some() {
            "SELECT COUNT(*) FROM objects WHERE namespace='task_meta' AND json_extract(value,'$.collaboration.id')=? AND json_extract(value,'$.collaboration.origin')=?"
        } else {
            "SELECT COUNT(*) FROM objects WHERE namespace='task_meta' AND json_extract(value,'$.collaboration.id')=?"
        };
        let mut stmt = self.conn.prepare(sql)?;
        match origin {
            Some(o) => Ok(stmt.query_row(params![key, o], |r| r.get(0))?),
            None => Ok(stmt.query_row([key], |r| r.get(0))?),
        }
    }
    pub fn put(&self, namespace: &str, id: &str, value: &serde_json::Value) -> Result<()> {
        self.conn.execute("INSERT INTO objects(namespace,id,value) VALUES (?,?,?) ON CONFLICT(namespace,id) DO UPDATE SET value=excluded.value",params![namespace,id,value.to_string()])?;
        Ok(())
    }
    pub fn delete(&self, namespace: &str, id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM objects WHERE namespace=? AND id=?",
            params![namespace, id],
        )?;
        Ok(())
    }
    pub fn send(&self, peer: &str, msg: &Envelope) -> Result<()> {
        Self::enqueue(&self.conn, peer, msg)
    }
    pub fn seen(&self, peer: &str, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM inbox WHERE peer=? AND id=?",
                params![peer, id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
    pub fn receipt(&self, peer: &str, id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO inbox(peer,id) VALUES (?,?)",
            params![peer, id],
        )?;
        Ok(())
    }
    pub fn message(
        &mut self,
        task_id: &str,
        text: &str,
        request_id: Option<String>,
    ) -> Result<String> {
        ensure!(
            !text.trim().is_empty() && text.len() <= MAX_TEXT,
            "message must contain 1..65536 bytes"
        );
        let task = self.task(task_id)?;
        let mut msg = Envelope::new(task_id, "message", text);
        if let Some(id) = request_id {
            uuid::Uuid::parse_str(&id)?;
            msg.id = id;
        }
        // A permanent local receipt makes retries idempotent even after delivery.
        if let Some((previous_task, previous_text)) = self
            .conn
            .query_row(
                "SELECT task_id,text FROM local_receipts WHERE id=?",
                [&msg.id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            ensure!(
                previous_task == task_id && previous_text == text,
                "request_id already belongs to a different message"
            );
            return Ok(msg.id);
        }
        let tx = self.conn.transaction()?;
        Self::enqueue(&tx, &task.peer, &msg)?;
        Self::event(&tx, task_id, "message_sent", text)?;
        tx.execute(
            "INSERT INTO local_receipts(id,task_id,text) VALUES (?,?,?)",
            params![msg.id, task_id, text],
        )?;
        tx.commit()?;
        Ok(msg.id)
    }
    pub fn cancel(&mut self, task_id: &str) -> Result<()> {
        let t = self.task(task_id)?;

        if t.state.is_terminal() || t.state.is_cancelled() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        if t.direction == Direction::Outbound {
            Self::enqueue(
                &tx,
                &t.peer,
                &Envelope::new(task_id, MessageKind::Cancel.as_str(), ""),
            )?;
        }
        tx.execute(
            "UPDATE tasks SET state=? WHERE id=?",
            params![TaskState::CancellationRequested, task_id],
        )?;
        Self::event(&tx, task_id, TaskState::CancellationRequested.as_str(), "")?;
        tx.commit()?;
        Ok(())
    }
    pub fn next_work(&self) -> Result<Vec<Task>> {
        let ids=self.conn.prepare("SELECT id FROM tasks WHERE direction='inbound' AND state IN ('accepted','cancellation_requested') ORDER BY created_at,id")?.query_map([],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?;
        ids.iter().map(|id| self.task(id)).collect()
    }
    pub fn begin(&mut self, task_id: &str) -> Result<(Task, String)> {
        let t = self.task(task_id)?;
        ensure!(t.state == TaskState::Accepted, "task not ready");
        let tx = self.conn.transaction()?;
        let follow:Option<(String,String)>=tx.query_row("SELECT id,text FROM followups WHERE task_id=? AND consumed=0 ORDER BY rowid LIMIT 1",[task_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let prompt = if let Some((id, text)) = follow {
            tx.execute("UPDATE followups SET consumed=1 WHERE id=?", [id])?;
            text
        } else {
            t.objective.clone()
        };
        tx.execute(
            "UPDATE tasks SET state=?,result='' WHERE id=?",
            params![TaskState::Running, task_id],
        )?;
        Self::event(
            &tx,
            task_id,
            TaskState::StartingAgent.as_str(),
            "Starting agent session",
        )?;
        Self::event(
            &tx,
            task_id,
            TaskState::Running.as_str(),
            "Execution intent persisted",
        )?;
        let mut msg = Envelope::new(task_id, MessageKind::Update.as_str(), "");
        msg.state = TaskState::Running.to_string();
        Self::enqueue(&tx, &t.peer, &msg)?;
        tx.commit()?;
        Ok((t, prompt))
    }
    pub fn session(&self, task_id: &str, session: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE tasks SET session=? WHERE id=?",
            params![session, task_id],
        )?;
        Self::event(
            &self.conn,
            task_id,
            "session_started",
            "Agent session started",
        )?;
        Self::event(
            &self.conn,
            task_id,
            TaskState::Working.as_str(),
            "Agent session started",
        )?;
        Ok(())
    }
    pub fn workspace(&self, task_id: &str, path: &str, base: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE tasks SET workspace=?,base_revision=? WHERE id=?",
            params![path, base, task_id],
        )?;
        Self::event(
            &self.conn,
            task_id,
            "workspace_ready",
            &format!("{path} at base {base}"),
        )
    }
    pub fn finish(&mut self, task_id: &str, state: &str, text: &str) -> Result<()> {
        let state = TaskState::from_str(state)?;
        let t = self.task(task_id)?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE tasks SET state=?,result=? WHERE id=?",
            params![state, text, task_id],
        )?;
        Self::event(&tx, task_id, state.as_str(), text)?;
        let mut msg = Envelope::new(task_id, MessageKind::Update.as_str(), text);
        msg.state = state.to_string();
        msg.workspace = t.workspace.unwrap_or_default();
        msg.base_revision = t.base_revision.unwrap_or_default();
        Self::enqueue(&tx, &t.peer, &msg)?;
        if matches!(
            state,
            TaskState::Succeeded
                | TaskState::Finished
                | TaskState::Waiting
                | TaskState::WaitingForInput
        ) {
            tx.execute("UPDATE tasks SET state='accepted' WHERE id=? AND EXISTS(SELECT 1 FROM followups WHERE task_id=? AND consumed=0)",params![task_id,task_id])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn recover(&mut self) -> Result<()> {
        let ids=self.conn.prepare("SELECT id FROM tasks WHERE direction='inbound' AND state IN ('running','cancellation_requested')")?.query_map([],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?;
        for id in ids {
            self.finish(&id,"recovery_required","Daemon stopped during execution; inspect runtime and workspace before submitting new work")?;
        }
        Ok(())
    }
    pub fn pending(&self) -> Result<Vec<(String, Envelope)>> {
        let rows = self
            .conn
            .prepare("SELECT peer,payload FROM outbox ORDER BY rowid")?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(peer, data)| Ok((peer, Envelope::decode(data.as_slice())?)))
            .collect()
    }
    pub fn ack(&mut self, id: &str, error: Option<&str>) -> Result<()> {
        let data: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT payload FROM outbox WHERE id=?", [id], |r| r.get(0))
            .optional()?;
        let tx = self.conn.transaction()?;
        if let (Some(data), Some(error)) = (data, error) {
            let msg = Envelope::decode(data.as_slice())?;
            Self::event(&tx, &msg.task_id, "delivery_rejected", error)?;
            if msg.kind == "submit" {
                tx.execute(
                    "UPDATE tasks SET state='failed',result=? WHERE id=?",
                    params![error, msg.task_id],
                )?;
            }
        }
        tx.execute("DELETE FROM outbox WHERE id=?", [id])?;
        tx.commit()?;
        Ok(())
    }
    pub fn events(&self, after: i64, task: Option<&str>) -> Result<Vec<Event>> {
        Ok(self.conn.prepare("SELECT cursor,task_id,kind,text,created_at FROM events WHERE cursor>? AND (? IS NULL OR task_id=?) ORDER BY cursor LIMIT 100")?.query_map(params![after,task,task],|r|Ok(Event{cursor:r.get(0)?,task_id:r.get(1)?,kind:r.get(2)?,text:r.get(3)?,created_at:r.get(4)?}))?.collect::<Result<Vec<_>,_>>()?)
    }
    pub fn mark_status_unknown(&self, task_id: &str) -> Result<()> {
        let already = self
            .object("reconciliation", task_id)?
            .is_some_and(|v| v["reconciliation_status"] == "status_unknown");
        if !already {
            self.put(
                "reconciliation",
                task_id,
                &serde_json::json!({
                    "task_id": task_id,
                    "reconciliation_status": "status_unknown",
                    "updated_at": now(),
                }),
            )?;
            Self::event(
                &self.conn,
                task_id,
                TaskState::StatusUnknown.as_str(),
                "Lost contact with remote peer; status unknown until reconciled",
            )?;
        }
        Ok(())
    }
    pub fn reconcile(&mut self, task_id: &str, remote: &serde_json::Value) -> Result<Task> {
        let t = self.task(task_id)?;
        ensure!(
            t.direction == Direction::Outbound,
            "only outbound tasks can be reconciled"
        );
        let state_str = remote["state"]
            .as_str()
            .or_else(|| remote["metadata"]["fabricState"].as_str())
            .unwrap_or(t.state.as_str());
        let remote_state = TaskState::from_str(state_str)?;
        let remote_result = remote["result"]
            .as_str()
            .or_else(|| {
                remote["status"]["message"]["parts"]
                    .as_array()
                    .and_then(|p| p.first())
                    .and_then(|p| p["text"].as_str())
            })
            .unwrap_or(&t.result);
        let tx = self.conn.transaction()?;
        if t.state != TaskState::Cancelled {
            let allow_transition = if t.state.is_cancelled() {
                remote_state.is_terminal() && remote_state != TaskState::RecoveryRequired
            } else {
                true
            };
            if allow_transition && (t.state != remote_state || t.result != remote_result) {
                tx.execute(
                    "UPDATE tasks SET state=?,result=? WHERE id=?",
                    params![remote_state, remote_result, task_id],
                )?;
                Self::event(&tx, task_id, remote_state.as_str(), remote_result)?;
            }
            if let Some(ws) = remote["workspace"].as_str()
                && !ws.is_empty()
            {
                let base = remote["base_revision"].as_str().unwrap_or("");
                tx.execute(
                    "UPDATE tasks SET workspace=?,base_revision=? WHERE id=?",
                    params![ws, base, task_id],
                )?;
            }
        }
        let rec = serde_json::json!({
            "task_id": task_id,
            "reconciliation_status": "reconciled",
            "remote_state": remote_state,
            "updated_at": now(),
        });
        tx.execute(
            "INSERT INTO objects(namespace,id,value) VALUES ('reconciliation',?,?) ON CONFLICT(namespace,id) DO UPDATE SET value=excluded.value",
            params![task_id, rec.to_string()],
        )?;
        Self::event(
            &tx,
            task_id,
            "reconciled",
            &format!("Reconciled with remote peer: {}", remote_state),
        )?;
        tx.commit()?;
        self.task(task_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_dedup_and_recovery() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let mut store = Store::open(&path)?;
        let task = id();
        let mut msg = Envelope::new(&task, "submit", "hello");
        msg.project = "demo".into();
        store.receive("peer", &msg)?;
        store.receive("peer", &msg)?;
        assert_eq!(store.tasks()?.len(), 1);
        assert_eq!(store.pending()?.len(), 1);
        store.begin(&task)?;
        drop(store);
        let mut store = Store::open(&path)?;
        store.recover()?;
        assert_eq!(store.task(&task)?.state, "recovery_required");
        store.receive("peer", &msg)?;
        assert_eq!(store.task(&task)?.state, "recovery_required");
        Ok(())
    }
    #[test]
    fn cannot_forge_another_peers_result() -> Result<()> {
        let mut store = Store::open(Path::new(":memory:"))?;
        let task = store.delegate("bob", "demo", "hello", None)?;
        let mut update = Envelope::new(&task.id, "update", "forged");
        update.state = "succeeded".into();
        assert!(store.receive("mallory", &update).is_err());
        assert_eq!(store.task(&task.id)?.state, "queued");
        Ok(())
    }
    #[test]
    fn delegate_retries_require_identical_request() -> Result<()> {
        let mut store = Store::open(Path::new(":memory:"))?;
        let id = id();
        store.delegate("bob", "demo", "hello", Some(id.clone()))?;
        store.delegate("bob", "demo", "hello", Some(id.clone()))?;
        assert_eq!(store.pending()?.len(), 1);
        assert!(
            store
                .delegate("bob", "demo", "different", Some(id))
                .is_err()
        );
        Ok(())
    }
    #[test]
    fn message_retry_after_delivery_does_not_duplicate_or_change_payload() -> Result<()> {
        let mut store = Store::open(Path::new(":memory:"))?;
        let task = store.delegate("peer", "project", "hello", None)?;
        let message = id();
        store.message(&task.id, "question", Some(message.clone()))?;
        store.ack(&message, None)?;
        store.message(&task.id, "question", Some(message.clone()))?;
        assert_eq!(store.pending()?.len(), 1); // Only the original task submission.
        assert!(store.message(&task.id, "different", Some(message)).is_err());
        Ok(())
    }
    #[test]
    fn running_reply_is_inbox_only_and_cancel_recovery_is_conservative() -> Result<()> {
        let mut store = Store::open(Path::new(":memory:"))?;
        let task = id();
        let mut submission = Envelope::new(&task, "submit", "hello");
        submission.project = "project".into();
        store.receive("peer", &submission)?;
        store.begin(&task)?;
        store.receive("peer", &Envelope::new(&task, "message", "answer"))?;
        store.finish(&task, "succeeded", "done")?;
        assert!(store.next_work()?.is_empty());
        assert!(
            store
                .events(0, Some(&task))?
                .iter()
                .any(|event| event.text == "answer")
        );
        store.receive("peer", &Envelope::new(&task, "message", "follow up"))?;
        store.begin(&task)?;
        store.receive("peer", &Envelope::new(&task, "cancel", ""))?;
        store.recover()?;
        assert_eq!(store.task(&task)?.state, "recovery_required");
        Ok(())
    }
    #[test]
    fn legacy_database_migrates_cleanly_and_preserves_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("legacy.db");
        let task_id = id();
        {
            let conn = Connection::open(&path)?;
            conn.execute_batch(
                "CREATE TABLE tasks (
                    id TEXT PRIMARY KEY,
                    peer TEXT NOT NULL,
                    direction TEXT NOT NULL,
                    project TEXT NOT NULL,
                    objective TEXT NOT NULL,
                    state TEXT NOT NULL,
                    result TEXT NOT NULL DEFAULT '',
                    session TEXT,
                    created_at INTEGER NOT NULL
                );",
            )?;
            conn.execute(
                "INSERT INTO tasks(id,peer,direction,project,objective,state,created_at) VALUES (?,?,?,?,?,?,?)",
                params![task_id, "alice", "inbound", "demo", "legacy task", "canceled", 42],
            )?;
        }
        let store = Store::open(&path)?;
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        let task = store.task(&task_id)?;
        assert_eq!(task.state, TaskState::Cancelled);
        assert_eq!(task.workspace, None);
        assert_eq!(task.base_revision, None);
        drop(store);
        let reopened = Store::open(&path)?;
        assert_eq!(reopened.schema_version()?, CURRENT_SCHEMA_VERSION);
        assert_eq!(reopened.task(&task_id)?.objective, "legacy task");
        Ok(())
    }
    #[test]
    fn reconciliation_and_truthful_stopping_preserve_invariants() -> Result<()> {
        let mut store = Store::open(Path::new(":memory:"))?;
        let task = store.delegate("bob", "demo", "run checks", None)?;
        store.mark_status_unknown(&task.id)?;
        let rec = store.object("reconciliation", &task.id)?.unwrap();
        assert_eq!(rec["reconciliation_status"], "status_unknown");
        assert!(
            store
                .events(0, Some(&task.id))?
                .iter()
                .any(|e| e.kind == "status_unknown")
        );

        // Reconcile while remote is still running
        let updated = store.reconcile(
            &task.id,
            &serde_json::json!({"state": "running", "result": ""}),
        )?;
        assert_eq!(updated.state, TaskState::Running);
        assert_eq!(
            store.object("reconciliation", &task.id)?.unwrap()["reconciliation_status"],
            "reconciled"
        );

        // Request cancellation locally -> state is CancellationRequested, not Cancelled
        store.cancel(&task.id)?;
        assert_eq!(
            store.task(&task.id)?.state,
            TaskState::CancellationRequested
        );

        // Non-terminal or recovery_required updates do not clear CancellationRequested
        let mut stale = Envelope::new(&task.id, "update", "");
        stale.state = "recovery_required".into();
        store.receive("bob", &stale)?;
        assert_eq!(
            store.task(&task.id)?.state,
            TaskState::CancellationRequested
        );

        // Reconciling with remote confirmed cancellation transitions to Cancelled
        let final_task = store.reconcile(
            &task.id,
            &serde_json::json!({"state": "cancelled", "result": "Stopped by request"}),
        )?;
        assert_eq!(final_task.state, TaskState::Cancelled);
        assert_eq!(final_task.result, "Stopped by request");
        Ok(())
    }
}
