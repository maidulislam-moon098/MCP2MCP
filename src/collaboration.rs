//! Local human consent, scoped to one collaboration and one peer/project.
//! The daemon enforces this independently of model/tool instructions.
use crate::{
    config::Config,
    engine::field,
    model::{Command, Direction, Envelope, id, now},
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
const NS: &str = "collaborations";
fn get(s: &Store, key: &str) -> Result<Value> {
    s.object(NS, key)?.context("Unknown collaboration")
}
fn active(v: &Value, new_work: bool) -> Result<()> {
    ensure!(
        v["expires_at"].as_i64().unwrap_or(0) > now(),
        "Collaboration expired; request permission again"
    );
    if let Some(lease_exp) = v["lease_expires_at"].as_i64() {
        ensure!(
            lease_exp > now(),
            "Collaboration lease expired; renew or reconnect before continuing"
        );
    }
    ensure!(
        v["state"] == "approved" || !new_work && v["state"] == "paused",
        "Collaboration access is not active"
    );
    Ok(())
}
fn owned(v: &Value, scope: Option<&str>) -> Result<()> {
    ensure!(
        v["owner_task"].as_str() == scope,
        "Collaboration belongs to another agent session"
    );
    Ok(())
}
pub fn refresh_grant_status(s: &Store, v: &mut Value) -> Result<()> {
    let Some(key) = v["id"].as_str().map(str::to_owned) else {
        return Ok(());
    };
    v["tasks"] = json!(s.count_collab_tasks(&key, None)?);
    if v.get("stop_status") == Some(&json!("stop_requested")) {
        let still_stopping = s.tasks()?.into_iter().any(|t| {
            t.direction == Direction::Outbound
                && !t.state.is_terminal()
                && s.object("task_meta", &t.id)
                    .ok()
                    .flatten()
                    .is_some_and(|m| m["collaboration"]["id"] == key)
        });
        v["stop_status"] = json!(if still_stopping {
            "stop_requested"
        } else {
            "stopped"
        });
    }
    Ok(())
}
pub fn activity_stream(s: &Store, c: &Config) -> Result<Vec<Value>> {
    let grants = s.objects(NS)?;
    let tasks = s.tasks()?;
    let mut q = s.conn.prepare(
        "SELECT task_id,kind,text,created_at FROM events ORDER BY cursor DESC LIMIT 100",
    )?;
    let rows = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut items = Vec::with_capacity(rows.len());
    for (task_id, kind, text, created_at) in rows {
        let peer_name = tasks
            .iter()
            .find(|t| t.id == task_id)
            .and_then(|t| {
                c.peers
                    .iter()
                    .find(|p| p.id == t.peer)
                    .map(|p| p.name.clone())
                    .or_else(|| Some(t.peer.clone()))
            })
            .or_else(|| {
                grants
                    .iter()
                    .find(|g| g["id"].as_str() == Some(task_id.as_str()))
                    .and_then(|g| g["peer_name"].as_str().map(str::to_owned))
            })
            .unwrap_or_else(|| c.name.clone());
        let first_line = text.lines().next().unwrap_or(&text);
        let (mapped_kind, summary) = match kind.as_str() {
            "permission_needed" | "collaboration_requested" => (
                "permission_needed",
                if first_line.is_empty() {
                    format!("Permission needed for {peer_name}")
                } else {
                    first_line.to_owned()
                },
            ),
            "collaboration_decided" => ("permission_decided", first_line.to_owned()),
            "queued" | "sending" | "collaboration_contacting" => {
                ("sending", format!("Sending task to {peer_name}"))
            }
            "accepted" => ("accepted", format!("{peer_name} accepted the task")),
            "starting_agent" => ("starting_agent", "Starting agent session".to_owned()),
            "session_started" | "running" | "working" => {
                ("session_started", "Agent session started".to_owned())
            }
            "command_executed" | "command_started" => (
                "command",
                format!("Running {}", first_line.trim_start_matches("$ ")),
            ),
            "test_result" => ("test_result", format!("Test result: {first_line}")),
            "file_change" | "workspace_ready" => {
                ("file_change", format!("Workspace update: {first_line}"))
            }
            "question" | "waiting_for_input" => (
                "question",
                if first_line.starts_with("Question:") {
                    first_line.to_owned()
                } else {
                    format!("Question: {first_line}")
                },
            ),
            "runtime_progress" => ("progress", first_line.to_owned()),
            "succeeded" | "finished" => (
                "finished",
                if first_line.is_empty() {
                    "Proposed fix ready for review".to_owned()
                } else {
                    format!("Proposed fix ready for review: {first_line}")
                },
            ),
            "cancellation_requested" | "stop_requested" => {
                ("stop_requested", format!("Stop requested for {peer_name}"))
            }
            "cancelled" | "stopped" => ("stopped", format!("Stopped on {peer_name}")),
            "status_unknown" => (
                "status_unknown",
                format!("Connection lost to {peer_name}; status unknown"),
            ),
            "reconciled" => ("reconciled", first_line.to_owned()),
            other => (
                other,
                if first_line.is_empty() {
                    other.to_owned()
                } else {
                    first_line.to_owned()
                },
            ),
        };
        items.push(json!({
            "timestamp": created_at,
            "peer": peer_name,
            "kind": mapped_kind,
            "summary": summary,
            "task_id": task_id,
        }));
    }
    Ok(items)
}
pub fn task_access(s: &Store, task: &str) -> Result<()> {
    if let Some(meta) = s.object("task_meta", task)? {
        let grant = &meta["collaboration"];
        if let Some(key) = grant["id"].as_str() {
            if let Some(v) = s.object(NS, key)? {
                active(&v, false)?;
            } else {
                let origin = field(grant, "origin")?;
                let lease_record = s.object("collaboration_leases", &format!("{origin}:{key}"))?;
                let expires_at = lease_record
                    .as_ref()
                    .and_then(|r| r["expires_at"].as_i64())
                    .or_else(|| grant["expires_at"].as_i64())
                    .unwrap_or(0);
                ensure!(expires_at > now(), "Collaboration expired");
                let lease_expires_at = lease_record
                    .as_ref()
                    .and_then(|r| r["lease_expires_at"].as_i64())
                    .or_else(|| grant["lease_expires_at"].as_i64());
                if let Some(lease_exp) = lease_expires_at {
                    ensure!(lease_exp > now(), "Collaboration lease expired");
                }
                ensure!(
                    s.object("collaboration_revoked", &format!("{origin}:{key}"))?
                        .is_none(),
                    "Collaboration access ended"
                );
            }
        }
    }
    Ok(())
}
pub fn guard(s: &Store, cmd: &Command, human: bool, scope: Option<&str>) -> Result<()> {
    if human {
        return Ok(());
    }
    match cmd {
        Command::Delegate { .. } => bail!(
            "Request task permission with collaboration_request, then use collaboration_delegate"
        ),
        Command::Message { task_id, .. } => {
            if scope.is_none() {
                ensure!(
                    s.object("task_meta", task_id)?
                        .is_some_and(|m| m["collaboration"]["id"].is_string()),
                    "This task has no collaboration grant; request permission first"
                );
            }
            task_access(s, task_id)
        }
        Command::Fabric { action, args } => {
            ensure!(
                ![
                    "terminal_open",
                    "child_delegate",
                    "graph_create",
                    "offer_accept",
                    "negotiate",
                    "handoff"
                ]
                .contains(&action.as_str()),
                "Use collaboration_request and collaboration_delegate for agent-initiated remote work"
            );
            if ["question", "answer", "capsule_put", "artifact_offer"].contains(&action.as_str()) {
                let task = if action == "answer" {
                    s.object("questions", field(args, "question_id")?)?
                        .context("Unknown question")?["task_id"]
                        .as_str()
                        .context("Missing question task")?
                        .to_owned()
                } else {
                    field(args, "task_id")?.to_owned()
                };
                if scope.is_none() {
                    ensure!(
                        s.object("task_meta", &task)?
                            .is_some_and(|m| m["collaboration"]["id"].is_string()),
                        "Task has no collaboration grant"
                    );
                }
                task_access(s, &task)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
pub fn command(
    s: &mut Store,
    c: &Config,
    local: &str,
    action: &str,
    a: Value,
    human: bool,
    scope: Option<&str>,
) -> Result<Value> {
    if action == "collaboration_list" {
        ensure!(human, "Activity history requires the human interface");
        let mut grants = s.objects(NS)?;
        for g in &mut grants {
            refresh_grant_status(s, g)?;
        }
        let mut q = s.conn.prepare(
            "SELECT task_id,kind,text,created_at FROM events ORDER BY cursor DESC LIMIT 24",
        )?;
        let events=q.query_map([],|r|Ok(json!({"task_id":r.get::<_,String>(0)?,"kind":r.get::<_,String>(1)?,"text":r.get::<_,String>(2)?,"created_at":r.get::<_,i64>(3)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
        let activity = activity_stream(s, c)?;
        return Ok(
            json!({"collaborations":grants,"events":events,"activity":activity,"approvals":s.objects("approvals")?}),
        );
    }
    if action == "collaboration_request" {
        if let Some(task) = scope {
            let t = s.task(task)?;
            if t.peer != local {
                let allow_delegation = s
                    .object("task_meta", task)?
                    .and_then(|m| m["collaboration"]["allow_delegation"].as_bool())
                    .unwrap_or(false);
                ensure!(
                    allow_delegation,
                    "Ask the initiating coordinator for extra help through question; remote workers cannot expand collaboration"
                );
            }
        }
        let key = a["request_id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(id);
        uuid::Uuid::parse_str(&key)?;
        let peer = c
            .peers
            .iter()
            .find(|p| a["peer"] == p.id || a["peer"] == p.name)
            .context("Pair this computer first")?;
        crate::engine::authorize_peer(peer, "submit", "")?;
        let project = field(&a, "project")?;
        ensure!(
            !project.is_empty() && project.len() <= 128,
            "Invalid project"
        );
        let purpose = field(&a, "purpose")?;
        ensure!(
            !purpose.trim().is_empty() && purpose.len() <= 4000,
            "Describe the task in 1–4000 bytes"
        );
        if let Some(old) = s.object(NS, &key)? {
            owned(&old, scope)?;
            ensure!(
                old["peer"] == peer.id && old["project"] == project && old["purpose"] == purpose,
                "Request ID belongs to another request"
            );
            return Ok(old);
        }
        ensure!(s.objects(NS)?.iter().filter(|v|v["state"]=="pending"&&v["expires_at"].as_i64().unwrap_or(0)>now()).count()<16,"Too many pending permission requests");
        let allowed_operations = a["allowed_operations"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![json!("inspect"), json!("test"), json!("propose_changes")]);
        ensure!(
            !allowed_operations.is_empty()
                && allowed_operations.len() <= 16
                && allowed_operations.iter().all(Value::is_string),
            "Invalid allowed_operations"
        );
        let allow_delegation = a["allow_delegation"].as_bool().unwrap_or(false);
        let max_tasks = a["max_tasks"].as_u64().unwrap_or(64).clamp(1, 256);
        let lease_seconds = a["lease_seconds"].as_i64().unwrap_or(900).clamp(1, 86400);
        let duration_seconds = a["duration_seconds"]
            .as_i64()
            .unwrap_or(12 * 3600)
            .clamp(1, 7 * 86400);
        let expiry_policy = a["expiry_policy"].as_str().unwrap_or("interrupt");
        ensure!(
            ["interrupt", "finish_turn"].contains(&expiry_policy),
            "Invalid expiry_policy"
        );
        let mut v = json!({
            "id": key,
            "origin": local,
            "peer": peer.id,
            "peer_name": peer.name,
            "project": project,
            "purpose": purpose,
            "owner_task": scope,
            "allowed_operations": allowed_operations,
            "allow_delegation": allow_delegation,
            "max_tasks": max_tasks,
            "lease_seconds": lease_seconds,
            "duration_seconds": duration_seconds,
            "expiry_policy": expiry_policy,
            "state": "pending",
            "created_at": now(),
            "expires_at": now() + 600,
            "revision": 0
        });
        v["digest"] = json!(blake3::hash(v.to_string().as_bytes()).to_hex().to_string());
        s.put(NS, &key, &v)?;
        s.audit(
            &key,
            "collaboration_requested",
            "Waiting for human permission; no remote work sent",
        )?;
        s.audit(
            scope.unwrap_or(&key),
            "permission_needed",
            &format!(
                "Permission needed for {} ({}): {}",
                peer.name, project, purpose
            ),
        )?;
        return Ok(v);
    }
    let key = field(&a, "collaboration_id")?;
    let mut v = get(s, key)?;
    if !human {
        owned(&v, scope)?;
    }
    match action {
        "collaboration_status" => {
            refresh_grant_status(s, &mut v)?;
            let tasks = s
                .tasks()?
                .into_iter()
                .filter(|t| {
                    s.object("task_meta", &t.id)
                        .ok()
                        .flatten()
                        .is_some_and(|m| m["collaboration"]["id"] == key)
                })
                .collect::<Vec<_>>();
            Ok(
                json!({"grant":v,"tasks":tasks,"instruction":"Wait for approved before delegating. Finish independent local work while permission is pending. Call collaboration_finish when this overall task is complete."}),
            )
        }
        "collaboration_decide" => {
            ensure!(human, "Only the human interface can approve collaboration");
            ensure!(
                v["state"] == "pending" && v["expires_at"].as_i64().unwrap_or(0) > now(),
                "Permission request expired or already decided"
            );
            ensure!(
                a["digest"] == v["digest"],
                "Permission details changed; review again"
            );
            let allow = a["decision"] == "approve";
            ensure!(allow || a["decision"] == "deny", "Invalid decision");
            let duration = a["duration_seconds"]
                .as_i64()
                .or_else(|| v["duration_seconds"].as_i64())
                .unwrap_or(12 * 3600)
                .clamp(1, 7 * 86400);
            let lease_secs = a["lease_seconds"]
                .as_i64()
                .or_else(|| v["lease_seconds"].as_i64())
                .unwrap_or(900)
                .clamp(1, 86400);
            if let Some(max_tasks) = a["max_tasks"].as_u64() {
                v["max_tasks"] = json!(max_tasks.clamp(1, 256));
            }
            if let Some(allow_del) = a["allow_delegation"].as_bool() {
                v["allow_delegation"] = json!(allow_del);
            }
            if let Some(ops) = a["allowed_operations"].as_array() {
                v["allowed_operations"] = json!(ops);
            }
            let expires_at = now() + duration;
            v["state"] = json!(if allow { "approved" } else { "denied" });
            v["expires_at"] = json!(expires_at);
            v["lease_seconds"] = json!(lease_secs);
            if allow {
                v["lease_expires_at"] = json!((now() + lease_secs).min(expires_at));
            }
            s.put(NS, key, &v)?;
            s.audit(
                key,
                "collaboration_decided",
                if allow {
                    "Human approved this task for up to 12 hours"
                } else {
                    "Human declined collaboration"
                },
            )?;
            Ok(v)
        }
        "collaboration_delegate" => {
            active(&v, true)?;
            let peer = field(&v, "peer")?;
            let project = field(&v, "project")?;
            let card = s.object("cards", peer)?.context(
                "Waiting for the remote capability card; ensure both computers run the updated app",
            )?;
            ensure!(
                card["collaboration_protocol"] == 1
                    && card["expires_at"].as_i64().unwrap_or(0) > now(),
                "Update both computers before starting task-scoped collaboration"
            );
            let grant = c
                .peers
                .iter()
                .find(|p| p.id == peer)
                .context("Pairing removed")?;
            crate::engine::authorize_peer(grant, "submit", "")?;
            if let Some(op) = a["operation"].as_str() {
                ensure!(
                    v["allowed_operations"]
                        .as_array()
                        .is_none_or(|ops| ops.iter().any(|x| x.as_str() == Some(op))),
                    "Operation {op} is not allowed by this collaboration grant"
                );
            }
            let tid = field(&a, "request_id")?;
            uuid::Uuid::parse_str(tid)?;
            if let Ok(old) = s.task(tid) {
                ensure!(
                    s.object("task_meta", tid)?
                        .is_some_and(|m| m["collaboration"]["id"] == key)
                        && old.objective == a["objective"],
                    "Task request ID already used"
                );
                return Ok(json!(old));
            }
            let max_tasks = v["max_tasks"].as_u64().unwrap_or(64) as usize;
            let count = s.count_collab_tasks(key, None)? as usize;
            ensure!(
                count < max_tasks,
                "Task delegation limit reached ({max_tasks}); finish this collaboration first"
            );
            let mut depth = 1u64;
            if let Some(parent) = scope {
                let pt = s.task(parent)?;
                ensure!(pt.state == "running", "Parent task is no longer running");
                if pt.peer != local {
                    let allow_del = s
                        .object("task_meta", parent)?
                        .and_then(|m| m["collaboration"]["allow_delegation"].as_bool())
                        .unwrap_or(false);
                    ensure!(
                        allow_del,
                        "Ask the initiating coordinator for extra help through question; remote workers cannot expand collaboration"
                    );
                }
                let parent_depth = s
                    .object("task_meta", parent)?
                    .and_then(|m| m["depth"].as_u64())
                    .unwrap_or(0);
                depth = parent_depth + 1;
            }
            let binding = json!({
                "id": key,
                "origin": local,
                "peer": peer,
                "project": project,
                "expires_at": v["expires_at"],
                "lease_expires_at": v["lease_expires_at"],
                "lease_seconds": v["lease_seconds"],
                "allowed_operations": v["allowed_operations"],
                "allow_delegation": v["allow_delegation"],
                "max_tasks": v["max_tasks"],
                "expiry_policy": v["expiry_policy"]
            });
            let mut meta = json!({"depth":depth,"collaboration":binding});
            if let Some(parent) = scope {
                meta["parent"] = json!(parent);
            }
            let task = s.delegate_meta(
                peer,
                project,
                field(&a, "objective")?,
                Some(tid.into()),
                &meta,
            )?;
            s.audit(
                key,
                "collaboration_contacting",
                &format!("Queued work for {}: {}", v["peer_name"], task.objective),
            )?;
            Ok(json!(task))
        }
        "collaboration_control" | "collaboration_finish" => {
            let mode = if action == "collaboration_finish" {
                "finish"
            } else {
                ensure!(human, "Only the human interface can change access");
                field(&a, "mode")?
            };
            match mode {
                "pause" => {
                    active(&v, true)?;
                    v["state"] = json!("paused");
                }
                "resume" => {
                    ensure!(v["state"] == "paused", "Collaboration is not paused");
                    active(&v, false)?;
                    v["state"] = json!("approved");
                }
                "renew" => {
                    ensure!(
                        ["approved", "paused"].contains(&v["state"].as_str().unwrap_or(""))
                            && v["expires_at"].as_i64().unwrap_or(0) > now(),
                        "Collaboration cannot be renewed"
                    );
                    let lease_secs = a["lease_seconds"]
                        .as_i64()
                        .or_else(|| v["lease_seconds"].as_i64())
                        .unwrap_or(900)
                        .clamp(1, 86400);
                    let exp = v["expires_at"].as_i64().unwrap_or(0);
                    v["lease_seconds"] = json!(lease_secs);
                    v["lease_expires_at"] = json!((now() + lease_secs).min(exp));
                    notify_lease(s, &v)?;
                }
                "end" | "finish" => {
                    ensure!(
                        ["approved", "paused"].contains(&v["state"].as_str().unwrap_or("")),
                        "Collaboration is not active"
                    );
                    v["state"] = json!(if mode == "finish" {
                        "finished"
                    } else {
                        "revoked"
                    });
                    v["stop_status"] = json!(if mode == "finish" {
                        "finished"
                    } else {
                        "ended"
                    });
                }
                "stop" => {
                    let mut awaiting_remote = false;
                    for t in s.tasks()? {
                        if t.direction == Direction::Outbound
                            && s.object("task_meta", &t.id)?
                                .is_some_and(|m| m["collaboration"]["id"] == key)
                            && !t.state.is_terminal()
                        {
                            s.cancel(&t.id)?;
                            awaiting_remote = true;
                        }
                    }
                    v["state"] = json!("revoked");
                    v["stop_status"] = json!(if awaiting_remote {
                        "stop_requested"
                    } else {
                        "stopped"
                    });
                }
                _ => bail!("Unknown collaboration control"),
            }
            s.put(NS, key, &v)?;
            if ["revoked", "finished"].contains(&v["state"].as_str().unwrap_or("")) {
                notify_end(s, &v)?;
            }
            s.audit(key, "collaboration_control", mode)?;
            Ok(v)
        }
        _ => bail!("Unknown collaboration action"),
    }
}
fn notify_end(s: &Store, v: &Value) -> Result<()> {
    let mut m = Envelope::new("", "fabric/collaboration_end", "");
    m.data = serde_json::to_vec(&json!({"id":v["id"],"origin":v["origin"]}))?;
    s.send(field(v, "peer")?, &m)
}
pub fn notify_lease(s: &Store, v: &Value) -> Result<()> {
    let mut m = Envelope::new("", "fabric/collaboration_lease", "");
    m.data = serde_json::to_vec(&json!({
        "id": v["id"],
        "origin": v["origin"],
        "lease_expires_at": v["lease_expires_at"],
        "expires_at": v["expires_at"]
    }))?;
    s.send(field(v, "peer")?, &m)
}
pub fn receive_end(s: &Store, peer: &str, m: &Envelope) -> Result<()> {
    ensure!(m.version == 1 && m.data.len() < 4096, "Invalid revocation");
    let v: Value = serde_json::from_slice(&m.data)?;
    let key = field(&v, "id")?;
    uuid::Uuid::parse_str(key)?;
    ensure!(v["origin"] == peer, "Invalid collaboration origin");
    // The origin is part of the key to prevent another peer revoking an unrelated grant.
    s.put("collaboration_revoked", &format!("{peer}:{key}"), &v)?;
    Ok(())
}
pub fn receive_lease(s: &Store, peer: &str, m: &Envelope) -> Result<()> {
    ensure!(
        m.version == 1 && m.data.len() < 4096,
        "Invalid lease renewal"
    );
    let v: Value = serde_json::from_slice(&m.data)?;
    let key = field(&v, "id")?;
    uuid::Uuid::parse_str(key)?;
    ensure!(v["origin"] == peer, "Invalid collaboration origin");
    s.put("collaboration_leases", &format!("{peer}:{key}"), &v)?;
    Ok(())
}
pub fn renew_peer_leases(s: &Store, peer: &str) -> Result<()> {
    for mut v in s.objects(NS)? {
        if v["peer"] == peer && ["approved", "paused"].contains(&v["state"].as_str().unwrap_or(""))
        {
            let exp = v["expires_at"].as_i64().unwrap_or(0);
            let lease_exp = v["lease_expires_at"].as_i64().unwrap_or(exp);
            let lease_secs = v["lease_seconds"].as_i64().unwrap_or(900);
            let current = now();
            if exp > current
                && lease_exp > current
                && lease_exp - current <= (lease_secs * 2 / 3).max(2)
            {
                let next_lease = (current + lease_secs).min(exp);
                if next_lease > lease_exp {
                    v["lease_expires_at"] = json!(next_lease);
                    s.put(NS, field(&v, "id")?, &v)?;
                    notify_lease(s, &v)?;
                }
            }
        }
    }
    Ok(())
}
pub fn network_allowed(s: &Store, m: &Envelope) -> Result<()> {
    if [
        "cancel",
        "update",
        "result",
        "status",
        "fabric/status",
        "fabric/collaboration_end",
        "fabric/collaboration_lease",
    ]
    .contains(&m.kind.as_str())
    {
        return Ok(());
    }
    if !m.task_id.is_empty() {
        task_access(s, &m.task_id)?;
    }
    Ok(())
}
pub fn tick(s: &Store) -> Result<()> {
    for mut v in s.objects(NS)? {
        let state = v["state"].as_str().unwrap_or("");
        if ["pending", "approved", "paused"].contains(&state) {
            let expired = v["expires_at"].as_i64().unwrap_or(0) <= now();
            let complete = v["owner_task"]
                .as_str()
                .and_then(|id| s.task(id).ok())
                .is_some_and(|t| t.state.is_terminal());
            if expired || complete {
                v["state"] = json!(if expired { "expired" } else { "finished" });
                s.put(NS, field(&v, "id")?, &v)?;
                notify_end(s, &v)?;
            }
        }
    }
    Ok(())
}
pub fn validate_incoming(s: &Store, peer: &str, local: &str, m: &Envelope) -> Result<()> {
    if m.kind == "submit" && !m.data.is_empty() {
        let meta: Value = serde_json::from_slice(&m.data)?;
        let v = &meta["collaboration"];
        if let Some(key) = v["id"].as_str() {
            uuid::Uuid::parse_str(key)?;
            ensure!(
                v["origin"] == peer && v["peer"] == local && v["project"] == m.project,
                "Invalid collaboration scope"
            );
            ensure!(
                v["expires_at"].as_i64().unwrap_or(0) > now(),
                "Collaboration expired"
            );
            if let Some(lease_exp) = v["lease_expires_at"].as_i64() {
                ensure!(lease_exp > now(), "Collaboration lease expired");
            }
            ensure!(
                s.object("collaboration_revoked", &format!("{peer}:{key}"))?
                    .is_none(),
                "Collaboration access ended"
            );
            if let Some(max_tasks) = v["max_tasks"].as_u64() {
                let count = s.count_collab_tasks(key, Some(peer))? as u64;
                ensure!(count < max_tasks, "Collaboration task limit reached");
            }
            if meta["depth"].as_u64().unwrap_or(0) > 1 {
                ensure!(
                    v["allow_delegation"].as_bool().unwrap_or(false),
                    "Onward delegation is not permitted by this collaboration grant"
                );
            }
        }
    }
    network_allowed(s, m)
}
pub fn publish_progress(s: &Store, local: &str, task: &str, text: &str) -> Result<()> {
    let end = if text.len() > 16384 {
        let mut n = 16384;
        while !text.is_char_boundary(n) {
            n -= 1;
        }
        n
    } else {
        text.len()
    };
    let text = &text[..end];
    s.audit(task, "runtime_progress", text)?;
    if text.starts_with("$ ") {
        let first = text.lines().next().unwrap_or(text);
        s.audit(task, "command_executed", first)?;
        let lower = text.to_ascii_lowercase();
        if lower.contains("test") || lower.contains("pass") || lower.contains("fail") {
            s.audit(task, "test_result", first)?;
        }
    } else if text.starts_with("File changes:") {
        s.audit(task, "file_change", text)?;
    }
    let t = s.task(task)?;
    if t.peer == local || task_access(s, task).is_err() {
        return Ok(());
    }
    let count: i64 =
        s.conn
            .query_row("SELECT count(*) FROM outbox WHERE peer=?", [&t.peer], |r| {
                r.get(0)
            })?;
    // Progress is best-effort; final results remain durable. Do not grow an offline outbox indefinitely.
    if count < 32 {
        let mut m = Envelope::new(task, "fabric/progress", "");
        m.data = serde_json::to_vec(&json!({"task_id":task,"text":text}))?;
        s.send(&t.peer, &m)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_are_bound_to_owner_and_fail_closed() -> Result<()> {
        let v = json!({"state":"approved","expires_at":now()+60,"owner_task":"root-task"});
        assert!(owned(&v, Some("root-task")).is_ok());
        assert!(owned(&v, Some("other-task")).is_err());
        assert!(owned(&v, None).is_err());
        let mut paused = v.clone();
        paused["state"] = json!("paused");
        assert!(active(&paused, false).is_ok());
        assert!(active(&paused, true).is_err());
        paused["expires_at"] = json!(0);
        assert!(active(&paused, false).is_err());
        Ok(())
    }
    #[test]
    fn revocation_is_scoped_to_authenticated_origin() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = Store::open(&dir.path().join("test.db"))?;
        let key = id();
        let task = id();
        let meta = json!({"collaboration":{"id":key,"origin":"alice","expires_at":now()+100}});
        s.put("task_meta", &task, &meta)?;
        let mut m = Envelope::new("", "fabric/collaboration_end", "");
        m.data = serde_json::to_vec(&json!({"id":key,"origin":"alice"}))?;
        assert!(receive_end(&s, "mallory", &m).is_err());
        m.data = serde_json::to_vec(&json!({"id":key,"origin":"mallory"}))?;
        receive_end(&s, "mallory", &m)?;
        assert!(task_access(&s, &task).is_ok());
        m.data = serde_json::to_vec(&json!({"id":key,"origin":"alice"}))?;
        receive_end(&s, "alice", &m)?;
        assert!(task_access(&s, &task).is_err());
        let report = Envelope::new(&task, "update", "done");
        assert!(network_allowed(&s, &report).is_ok());
        let message = Envelope::new(&task, "message", "new instruction");
        assert!(network_allowed(&s, &message).is_err());
        Ok(())
    }
    #[test]
    fn lease_expiry_blocks_work_and_renewal_restores_access() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let s = Store::open(&dir.path().join("test.db"))?;
        let key = id();
        let task = id();
        let meta = json!({
            "depth": 1,
            "collaboration": {
                "id": key,
                "origin": "alice",
                "peer": "bob",
                "project": "demo",
                "expires_at": now() + 3600,
                "lease_expires_at": now() - 5,
                "allow_delegation": false,
                "max_tasks": 2
            }
        });
        s.put("task_meta", &task, &meta)?;
        assert!(task_access(&s, &task).is_err());
        let mut lease_msg = Envelope::new("", "fabric/collaboration_lease", "");
        lease_msg.data = serde_json::to_vec(&json!({
            "id": key,
            "origin": "alice",
            "expires_at": now() + 3600,
            "lease_expires_at": now() + 600
        }))?;
        assert!(receive_lease(&s, "mallory", &lease_msg).is_err());
        receive_lease(&s, "alice", &lease_msg)?;
        assert!(task_access(&s, &task).is_ok());

        // Onward delegation depth > 1 rejected when allow_delegation is false
        let mut onward = Envelope::new(&id(), "submit", "nested work");
        onward.project = "demo".into();
        onward.data = serde_json::to_vec(&json!({
            "depth": 2,
            "collaboration": {
                "id": key,
                "origin": "alice",
                "peer": "bob",
                "project": "demo",
                "expires_at": now() + 3600,
                "lease_expires_at": now() + 600,
                "allow_delegation": false
            }
        }))?;
        assert!(validate_incoming(&s, "alice", "bob", &onward).is_err());
        Ok(())
    }
}
