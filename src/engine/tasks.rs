use super::{Engine, field, send};
use crate::{
    config::Config,
    model::{Direction, Envelope, TaskState, id},
    store::Store,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

impl Engine {
    pub(super) fn task_start(&self, s: &mut Store, c: &Config, a: Value) -> Result<Value> {
        let project = field(&a, "project")?;
        ensure!(c.projects.contains_key(project), "unknown local project");
        let tid = a["request_id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(id);
        let mut m = Envelope::new(&tid, "submit", field(&a, "objective")?);
        m.project = project.into();
        m.data = serde_json::to_vec(&json!({"depth":0,"managed_coordinator":true}))?;
        s.receive(&self.local, &m)?;
        Ok(json!(s.task(&tid)?))
    }

    pub(super) fn config_set(&self, c: &Config, a: Value) -> Result<Value> {
        let next: Config = serde_json::from_value(a)?;
        let old = std::fs::read(self.dir.join("config.toml"))?;
        if next.transport != c.transport {
            crate::config::private_write(
                &self.dir.join(format!(
                    "config-before-transport-{}.toml",
                    crate::model::id()
                )),
                &old,
            )?;
        }
        crate::config::save(&self.dir, &next)?;
        if let Err(e) = crate::config::load(&self.dir) {
            std::fs::write(self.dir.join("config.toml"), old)?;
            return Err(e);
        }
        Ok(json!({"saved":true,"restart_required":true}))
    }

    pub(super) fn capsule_put(&self, s: &Store, mut a: Value) -> Result<Value> {
        a["version"] = json!(1);
        let task = field(&a, "task_id")?;
        s.task(task)?;
        ensure!(a.to_string().len() < 65536, "capsule too large");
        s.put("capsules", task, &a)?;
        let participant = s.task(task)?;
        send(s, &participant.peer, "capsule", &a)?;
        Ok(a)
    }

    pub(super) fn child_delegate(&self, s: &mut Store, c: &Config, a: Value) -> Result<Value> {
        let parent = s.task(field(&a, "task_id")?)?;
        ensure!(
            parent.direction == Direction::Inbound && parent.state == TaskState::Running,
            "parent is not executing"
        );
        let meta = s
            .object("task_meta", &parent.id)?
            .unwrap_or(json!({"depth":0}));
        if parent.peer != self.local {
            let allow_delegation = meta["collaboration"]["allow_delegation"]
                .as_bool()
                .unwrap_or(false);
            ensure!(
                allow_delegation,
                "remote worker cannot delegate onward unless allow_delegation is granted"
            );
        }
        let depth = meta["depth"].as_u64().unwrap_or(0);
        ensure!(depth < 3, "maximum delegation depth reached");
        let children = s.objects("children")?;
        ensure!(
            children.iter().filter(|v| v["parent"] == parent.id).count() < 8,
            "child budget exhausted"
        );
        let peer = self.resolve(c, field(&a, "peer")?)?;
        let tid = a["request_id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(id);
        let meta =
            json!({"depth":depth+1,"parent":parent.id,"capsule":s.object("capsules",&parent.id)?});
        let child = s.delegate_meta(
            &peer.id,
            field(&a, "project")?,
            field(&a, "objective")?,
            Some(tid),
            &meta,
        )?;
        Ok(json!(child))
    }

    pub(super) fn children(&self, s: &Store, a: &Value) -> Result<Value> {
        Ok(json!(
            s.objects("children")?
                .into_iter()
                .filter(|v| v["parent"] == a["task_id"])
                .map(|v| s.task(v["id"].as_str().unwrap()).ok())
                .collect::<Vec<_>>()
        ))
    }

    pub(super) fn task_yield(&self, s: &Store, a: Value) -> Result<Value> {
        let task = field(&a, "task_id")?;
        ensure!(
            s.task(task)?.state == TaskState::Running,
            "task not running"
        );
        s.put("yield", task, &json!({"task_id":task,"reason":a["reason"]}))?;
        Ok(
            json!({"yield_on_turn_end":true,"instruction":"Finish this turn. The daemon resumes your session after child results arrive."}),
        )
    }

    pub(super) fn task_recover(&self, s: &Store, a: Value) -> Result<Value> {
        let task = s.task(field(&a, "task_id")?)?;
        ensure!(
            task.direction == Direction::Inbound && task.state == TaskState::RecoveryRequired,
            "task not recoverable here"
        );
        s.conn
            .execute("UPDATE tasks SET state='accepted' WHERE id=?", [&task.id])?;
        s.audit(
            &task.id,
            "human_recovery",
            "Human requested resumption after inspection",
        )?;
        Ok(json!({"resumed":true}))
    }

    pub(super) fn receive_progress(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        let task = s.task(field(v, "task_id")?)?;
        ensure!(
            task.peer == peer && task.direction == Direction::Outbound,
            "Progress sender does not own this task"
        );
        let text = field(v, "text")?;
        ensure!(text.len() <= 16384, "Progress too large");
        s.audit(&task.id, "runtime_progress", text)?;
        if text == "Agent session started" {
            s.audit(&task.id, "session_started", text)?;
        } else if text.starts_with("$ ") {
            let first = text.lines().next().unwrap_or(text);
            s.audit(&task.id, "command_executed", first)?;
            let lower = text.to_ascii_lowercase();
            if lower.contains("test") || lower.contains("pass") || lower.contains("fail") {
                s.audit(&task.id, "test_result", first)?;
            }
        } else if text.starts_with("File changes:") {
            s.audit(&task.id, "file_change", text)?;
        }
        Ok(())
    }

    pub(super) fn receive_capsule(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        let task = s.task(field(v, "task_id")?)?;
        ensure!(
            task.peer == peer && v.to_string().len() <= 65536,
            "invalid context capsule"
        );
        s.put("capsules", &task.id, v)
    }

    pub fn validate_task(&self, s: &Store, peer: &str, m: &Envelope) -> Result<()> {
        ensure!(
            s.object("retired_tasks", &m.task_id)?.is_none(),
            "task coordinator handed off"
        );
        let meta = if m.kind == "submit" && !m.data.is_empty() {
            serde_json::from_slice(&m.data)?
        } else {
            s.object("task_meta", &m.task_id)?.unwrap_or(Value::Null)
        };
        if let Some(gid) = meta["graph_id"].as_str() {
            ensure!(
                s.object("fences", gid)?.is_none(),
                "graph paused at handoff barrier"
            );
            let g = super::obj(s, "graphs", gid)?;
            if m.kind != "update" {
                ensure!(
                    g["coordinator"] == peer && g["epoch"] == meta["epoch"],
                    "stale coordinator epoch"
                );
            }
        }
        ensure!(
            meta["depth"].as_u64().unwrap_or(0) <= 3,
            "delegation depth exceeded"
        );
        Ok(())
    }

    pub fn resume(&self, s: &Store, task: &str, text: &str, receipt: &str) -> Result<()> {
        let t = s.task(task)?;
        if t.direction == Direction::Inbound && t.state.can_accept_followup() {
            let inserted = s.conn.execute(
                "INSERT OR IGNORE INTO followups(id,task_id,text) VALUES(?,?,?)",
                rusqlite::params![receipt, task, text],
            )?;
            if inserted > 0 && !t.state.is_running() {
                s.conn
                    .execute("UPDATE tasks SET state='accepted' WHERE id=?", [task])?;
            }
        }
        s.audit(task, "collaboration_result", text)?;
        Ok(())
    }

    pub(super) fn tick_children(&self, s: &Store) -> Result<()> {
        for mut child in s.objects("children")? {
            if child["notified"] != true {
                let t = s.task(field(&child, "id")?)?;
                if t.state.is_terminal() {
                    let parent = field(&child, "parent")?;
                    self.resume(
                        s,
                        parent,
                        &format!("Child task {} finished ({}):\n{}", t.id, t.state, t.result),
                        &format!("child:{}", t.id),
                    )?;
                    child["notified"] = json!(true);
                    s.put("children", &t.id, &child)?;
                }
            }
        }
        Ok(())
    }
}
