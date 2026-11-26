//! Durable collaboration protocols. All peer mutations run on the daemon's
//! single writer; receipts and responses commit in the same SQLite transaction.
mod approvals;
mod artifacts;
mod graphs;
mod handoff;
mod negotiation;
mod questions;
mod tasks;

use crate::{
    artifacts::Artifacts,
    config::{Config, Peer},
    model::{Envelope, MessageKind, TaskState, now},
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    str::FromStr,
};

pub struct Engine {
    pub local: String,
    pub dir: PathBuf,
    pub cas: Artifacts,
    last_card: i64,
    key: libp2p_identity::Keypair,
}

pub fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().with_context(|| format!("missing string {k}"))
}

pub(super) fn excerpt(s: &str) -> String {
    if s.len() <= 2048 {
        return s.into();
    }
    let mut end = 2048;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[excerpt; full result is available from task_status]",
        &s[..end]
    )
}

pub(super) fn terminal(s: &str) -> bool {
    TaskState::from_str(s).is_ok_and(|st| st.is_terminal())
}

pub fn authorize_peer(p: &Peer, kind: &str, task: &str) -> Result<()> {
    ensure!(active(p), "peer grant expired");
    let op = MessageKind::from_str(kind)
        .ok()
        .and_then(|k| k.operation_grant())
        .or_else(|| {
            if kind.starts_with("fabric/handoff_") {
                Some("handoff")
            } else {
                None
            }
        });
    if let Some(op) = op {
        ensure!(
            p.allow_operations.iter().any(|o| o == op),
            "peer lacks {op} operation grant"
        );
    }
    if !task.is_empty() && !p.task_scope.is_empty() {
        ensure!(
            p.task_scope.iter().any(|id| id == task),
            "task outside peer grant scope"
        );
    }
    Ok(())
}

pub fn active(p: &Peer) -> bool {
    p.expires_at.is_none_or(|t| t > now())
}

pub(super) fn send(s: &Store, peer: &str, kind: &str, v: &Value) -> Result<()> {
    let mut m = Envelope::new(
        v["task_id"].as_str().unwrap_or(""),
        &format!("fabric/{kind}"),
        "",
    );
    m.data = serde_json::to_vec(v)?;
    ensure!(m.data.len() <= 1024 * 1024, "control payload exceeds 1 MiB");
    s.send(peer, &m)
}

pub(super) fn obj(s: &Store, ns: &str, key: &str) -> Result<Value> {
    s.object(ns, key)?
        .with_context(|| format!("unknown {ns} {key}"))
}

pub(super) fn peers_for(g: &Value) -> std::collections::BTreeSet<String> {
    g["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

pub(super) fn bump(g: &mut Value) {
    g["revision"] = json!(g["revision"].as_u64().unwrap_or(0) + 1);
}

pub(super) fn hash(v: &Value) -> String {
    blake3::hash(v.to_string().as_bytes()).to_hex().to_string()
}

pub(super) fn finish_tx<T>(s: &Store, result: Result<T>) -> Result<T> {
    match result {
        Ok(value) => {
            s.conn.execute_batch("COMMIT")?;
            Ok(value)
        }
        Err(e) => {
            let _ = s.conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

impl Engine {
    pub fn new(dir: &Path, local: String) -> Result<Self> {
        Ok(Self {
            local,
            dir: dir.into(),
            cas: Artifacts::new(dir)?,
            last_card: 0,
            key: crate::config::load(dir)?.1,
        })
    }

    pub fn connections_changed(&mut self) {
        self.last_card = 0;
    }

    pub fn card(&self, c: &Config, recipient: Option<&Peer>, s: &Store) -> Result<Value> {
        let projects: Vec<_> = c
            .projects
            .iter()
            .filter(|(n, _)| recipient.is_none_or(|p| p.allow_projects.contains(n)))
            .map(|(n, p)| {
                json!({"alias":n,"runtime":p.runtime,"capabilities":p.capabilities,"writable":p.writable,"approvals":p.approvals,"terminal_enabled":p.terminal_enabled})
            })
            .collect();
        let load: i64 = s.conn.query_row(
            "SELECT count(*) FROM tasks WHERE direction='inbound' AND state IN ('accepted','running')",
            [],
            |r| r.get(0),
        )?;
        Ok(
            json!({"id":self.local,"name":c.name,"protocol":1,"collaboration_protocol":1,"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"projects":projects,"load":load,"capacity":c.max_concurrent,"expires_at":now()+90}),
        )
    }

    pub(super) fn resolve<'a>(&self, c: &'a Config, name: &str) -> Result<&'a Peer> {
        c.peers
            .iter()
            .find(|p| (p.id == name || p.name == name) && active(p))
            .context("unknown or expired peer")
    }

    pub fn command(
        &mut self,
        s: &mut Store,
        c: &Config,
        action: &str,
        a: Value,
        human: bool,
        scope: Option<&str>,
    ) -> Result<Value> {
        let policy = crate::model::action_policy(action)?;
        ensure!(
            policy.route == crate::model::ActionRoute::Engine,
            "unknown fabric action {action}"
        );
        if policy.human_only {
            ensure!(human, "human control required");
        }
        if let Some(task) = scope {
            ensure!(policy.worker_allowed, "operation outside worker scope");
            ensure!(
                a["task_id"] == task,
                "operation must name the worker's task"
            );
        }
        if policy.transaction {
            s.conn.execute_batch("BEGIN IMMEDIATE")?;
        }
        let result = self.command_inner(s, c, action, a, human, scope);
        if policy.transaction {
            finish_tx(s, result)
        } else {
            result
        }
    }

    fn command_inner(
        &mut self,
        s: &mut Store,
        c: &Config,
        action: &str,
        a: Value,
        human: bool,
        scope: Option<&str>,
    ) -> Result<Value> {
        match action {
            "overview" => {
                let mut collaborations = s.objects("collaborations")?;
                for g in &mut collaborations {
                    crate::collaboration::refresh_grant_status(s, g)?;
                }
                let activity = crate::collaboration::activity_stream(s, c)?;
                Ok(
                    json!({"collaborations":collaborations,"activity":activity,"card":self.card(c,None,s)?,"cards":s.objects("cards")?,"graphs":s.objects("graphs")?,"offers":s.objects("offers")?,"approvals":s.objects("approvals")?,"transfers":s.objects("transfers")?,"jobs":s.objects("jobs")?,"questions":s.objects("questions")?,"artifacts":s.objects("artifact_refs")?,"handoffs":s.objects("handoffs")?}),
                )
            }
            "task_start" => self.task_start(s, c, a),
            "cards" => Ok(json!(s.objects("cards")?)),
            "config_get" => Ok(serde_json::to_value(c)?),
            "config_set" => self.config_set(c, a),
            "negotiate" => self.offer(s, c, a),
            "offers" => Ok(json!(s.objects("offers")?)),
            "offer_accept" => self.offer_accept(s, a),
            "graph_create" => self.graph_create(s, c, a),
            "graphs" => Ok(json!(s.objects("graphs")?)),
            "graph_get" => obj(s, "graphs", field(&a, "graph_id")?),
            "graph_cancel" => self.graph_cancel(s, a),
            "handoff" => self.handoff(s, c, a),
            "handoff_abort" => self.handoff_abort(s, a),
            "capsule_put" => self.capsule_put(s, a),
            "capsule_get" => Ok(s
                .object("capsules", field(&a, "task_id")?)?
                .unwrap_or(Value::Null)),
            "child_delegate" => self.child_delegate(s, c, a),
            "children" => self.children(s, &a),
            "task_yield" => self.task_yield(s, a),
            "question" => self.question(s, a),
            "answer" => self.answer(s, a, scope),
            "approvals" => Ok(json!(s.objects("approvals")?)),
            "approval_decide" => self.approval_decide(s, a),
            "artifacts" => Ok(json!(
                s.objects("artifact_refs")?
                    .into_iter()
                    .filter(|r| a["task_id"].is_null() || r["task_id"] == a["task_id"])
                    .collect::<Vec<_>>()
            )),
            "transfers" => Ok(json!(s.objects("transfers")?)),
            "transfer_pause" | "transfer_resume" => self.transfer_toggle(s, action, a),
            "artifact_release" => self.artifact_release(s, a),
            "artifact_import" | "artifact_export" | "patch_create" | "bundle_create"
            | "patch_apply" | "bundle_inspect" => self.artifact_job(s, c, action, a, human),
            "artifact_offer" => self.artifact_offer(s, a),
            "artifact_gc" => self.artifact_gc(s),
            "jobs" => Ok(json!(
                s.objects("jobs")?
                    .into_iter()
                    .filter(|j| scope.is_none() || j["args"]["task_id"] == a["task_id"])
                    .collect::<Vec<_>>()
            )),
            "task_recover" => self.task_recover(s, a),
            _ => bail!("unknown fabric action {action}"),
        }
    }

    pub fn receive(&self, s: &mut Store, c: &Config, peer: &str, m: &Envelope) -> Result<()> {
        ensure!(
            m.version == 1 && m.data.len() <= 1024 * 1024,
            "invalid protocol payload"
        );
        uuid::Uuid::parse_str(&m.id)?;
        let grant = self.resolve(c, peer)?;
        if s.seen(peer, &m.id)? {
            return Ok(());
        }
        let v: Value = serde_json::from_slice(&m.data)?;
        s.conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> Result<()> {
            self.receive_inner(s, c, grant, m.kind.trim_start_matches("fabric/"), v)?;
            s.receipt(peer, &m.id)
        })();
        finish_tx(s, result)
    }

    fn receive_inner(&self, s: &Store, c: &Config, p: &Peer, kind: &str, v: Value) -> Result<()> {
        let peer = &p.id;
        match kind {
            "progress" => self.receive_progress(s, peer, &v)?,
            "capsule" => self.receive_capsule(s, peer, &v)?,
            "card" => self.receive_card(s, peer, &v)?,
            "offer" => self.receive_offer(s, c, p, &v)?,
            "bid" => self.receive_bid(s, peer, v)?,
            "graph" => self.receive_graph(s, peer, &v)?,
            "question" => self.receive_question(s, peer, &v)?,
            "answer" => self.receive_answer(s, peer, &v)?,
            "approval_request" => self.receive_approval_request(s, p, v)?,
            "approval_decision" => self.receive_approval_decision(s, p, &v)?,
            "artifact_offer" => self.receive_artifact_offer(s, peer, v)?,
            "handoff_prepare" => self.receive_handoff_prepare(s, c, peer, v)?,
            "handoff_ready" => self.receive_handoff_ready(s, peer, &v)?,
            "handoff_barrier" => self.receive_handoff_barrier(s, c, peer, &v)?,
            "handoff_ack" => self.receive_handoff_ack(s, peer, &v)?,
            "handoff_installed" => self.receive_handoff_installed(s, peer, &v)?,
            "handoff_commit" => self.receive_handoff_commit(s, peer, &v)?,
            _ => bail!("unknown collaboration protocol {kind}"),
        }
        Ok(())
    }

    pub fn tick(&mut self, s: &mut Store, c: &Config) -> Result<()> {
        if now() - self.last_card >= 30 {
            for p in c.peers.iter().filter(|p| active(p)) {
                send(s, &p.id, "card", &self.card(c, Some(p), s)?)?;
            }
            self.last_card = now();
        }
        self.tick_questions(s)?;
        self.tick_approvals(s)?;
        self.tick_handoffs(s)?;
        self.tick_children(s)?;
        self.tick_graphs(s, c)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::id;
    #[test]
    fn scopes_expiry_and_graph_cycles_are_rejected() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let local = crate::config::init(dir.path(), "test".into(), 17800)?;
        let (mut c, _) = crate::config::load(dir.path())?;
        let mut p: Peer = serde_json::from_value(
            json!({"name":"peer","id":libp2p_identity::Keypair::generate_ed25519().public().to_peer_id().to_string(),"addresses":[],"allow_projects":[]}),
        )?;
        p.task_scope = vec!["allowed".into()];
        assert!(authorize_peer(&p, "submit", "other").is_err());
        p.allow_operations = vec!["messages".into()];
        assert!(authorize_peer(&p, "submit", "allowed").is_err());
        p.expires_at = Some(now() - 1);
        assert!(authorize_peer(&p, "message", "allowed").is_err());
        p.expires_at = None;
        c.peers.push(p);
        let engine = Engine::new(dir.path(), local)?;
        assert!(
            engine
                .validate_graph(
                    &c,
                    &json!({"nodes":[{"id":"a","project":"demo","objective":"x","requires":["a"]}]})
                )
                .is_err()
        );
        assert!(
            engine
                .validate_graph(
                    &c,
                    &json!({"nodes":[{"id":"a","project":"demo","objective":"x","requires":["missing"]}]})
                )
                .is_err()
        );
        Ok(())
    }
    #[test]
    fn agent_cannot_decide_approval_and_digest_is_binding() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let local = crate::config::init(dir.path(), "test".into(), 17800)?;
        let (c, _) = crate::config::load(dir.path())?;
        let mut s = Store::open(&dir.path().join("test.db"))?;
        let mut e = Engine::new(dir.path(), local)?;
        let aid = id();
        e.approval(&s, &c, "task", &aid, json!({"command":"echo test"}))?;
        let mut args = json!({"approval_id":aid,"digest":"wrong","decision":"approve"});
        assert!(
            e.command(&mut s, &c, "approval_decide", args.clone(), true, None)
                .is_err()
        );
        args["digest"] = obj(&s, "approvals", &aid)?["digest"].clone();
        assert!(
            e.command(&mut s, &c, "approval_decide", args.clone(), false, None)
                .is_err()
        );
        e.command(&mut s, &c, "approval_decide", args.clone(), true, None)?;
        assert!(
            e.command(&mut s, &c, "approval_decide", args, true, None)
                .is_err()
        );
        Ok(())
    }
}
