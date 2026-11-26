use super::{Engine, bump, excerpt, field, finish_tx, hash, obj, peers_for, send};
use crate::{
    artifacts::Manifest,
    config::Config,
    model::{Direction, Envelope, id, now},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::HashSet;

impl Engine {
    pub(super) fn handoff(&self, s: &Store, c: &Config, a: Value) -> Result<Value> {
        let mut g = obj(s, "graphs", field(&a, "graph_id")?)?;
        ensure!(
            g["coordinator"] == self.local && g["state"] == "running",
            "graph must be running here"
        );
        let target = self.resolve(c, field(&a, "peer")?)?.id.clone();
        let mut participants = peers_for(&g);
        participants.insert(target.clone());
        g["participants"] = json!(participants);
        g["state"] = json!("handoff");
        bump(&mut g);
        let ids: HashSet<&str> = g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["task_id"].as_str())
            .collect();
        let capsules: Vec<Value> = s
            .objects("capsules")?
            .into_iter()
            .filter(|v| v["task_id"].as_str().is_some_and(|id| ids.contains(id)))
            .collect();
        let artifacts: Vec<Value> = s
            .objects("artifact_refs")?
            .into_iter()
            .filter(|v| v["task_id"].as_str().is_some_and(|id| ids.contains(id)))
            .map(|v| {
                Ok(
                    json!({"task_id":v["task_id"],"manifest":self.cas.manifest(field(&v,"digest")?)?}),
                )
            })
            .collect::<Result<_>>()?;
        let h = json!({"id":id(),"graph":g,"from":self.local,"to":target,"epoch":g["epoch"].as_u64().unwrap()+1,"phase":"preparing","acks":[],"created_at":now(),"capsules":capsules,"artifacts":artifacts});
        s.conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| {
            s.put("graphs", field(&g, "id")?, &g)?;
            s.put("handoffs", field(&h, "id")?, &h)?;
            for artifact in h["artifacts"].as_array().unwrap() {
                let digest = field(&artifact["manifest"], "digest")?;
                s.put(
                    "artifact_grants",
                    &format!("{target}:{digest}"),
                    &json!({"task_id":artifact["task_id"],"digest":digest,"peer":target,"handoff_id":h["id"]}),
                )?;
            }
            send(s, &target, "handoff_prepare", &h)
        })();
        finish_tx(s, result)?;
        Ok(h)
    }

    pub(super) fn handoff_abort(&self, s: &Store, a: Value) -> Result<Value> {
        let mut h = obj(s, "handoffs", field(&a, "handoff_id")?)?;
        ensure!(
            h["from"] == self.local && h["phase"] == "preparing",
            "handoff can only be aborted before barriers begin"
        );
        let mut g = h["graph"].clone();
        g["state"] = json!("running");
        bump(&mut g);
        h["phase"] = json!("aborted");
        s.put("handoffs", field(&h, "id")?, &h)?;
        s.put("graphs", field(&g, "id")?, &g)?;
        self.broadcast(s, &g)?;
        Ok(h)
    }

    pub(super) fn receive_handoff_prepare(
        &self,
        s: &Store,
        c: &Config,
        peer: &str,
        mut v: Value,
    ) -> Result<()> {
        ensure!(
            v["from"] == peer && v["to"] == self.local && v["graph"]["coordinator"] == peer,
            "invalid handoff origin"
        );
        let old = obj(s, "graphs", field(&v["graph"], "id")?)
            .or_else(|_| Ok::<Value, anyhow::Error>(v["graph"].clone()))?;
        ensure!(
            old["coordinator"] == peer
                && old["epoch"].as_u64().unwrap_or(0) + 1 == v["epoch"].as_u64().unwrap_or(0),
            "invalid handoff epoch"
        );
        for participant in peers_for(&v["graph"]) {
            ensure!(
                participant == self.local || self.resolve(c, &participant).is_ok(),
                "successor must pair every participant"
            );
        }
        if let Some(old) = s.object("handoffs", field(&v, "id")?)? {
            if old["phase"] == "prepared" {
                send(s, peer, "handoff_ready", &old)?;
            }
            return Ok(());
        }
        v["phase"] = json!("receiving_context");
        for artifact in v["artifacts"].as_array().into_iter().flatten() {
            let manifest: Manifest = serde_json::from_value(artifact["manifest"].clone())?;
            self.cas.save_manifest(&manifest)?;
            ensure!(
                self.cas.usage()? + manifest.size <= 5 * 1024 * 1024 * 1024,
                "artifact quota exceeded"
            );
            let transfer = id();
            s.put(
                "transfers",
                &transfer,
                &json!({"id":transfer,"task_id":artifact["task_id"],"peer":peer,"manifest":manifest,"state":"receiving","received":[]}),
            )?;
        }
        s.put("handoffs", field(&v, "id")?, &v)
    }

    pub(super) fn receive_handoff_ready(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        let mut h = obj(s, "handoffs", field(v, "id")?)?;
        ensure!(
            h["from"] == self.local && h["to"] == peer && h["epoch"] == v["epoch"],
            "invalid ready"
        );
        if h["phase"] == "preparing" {
            h["phase"] = json!("barrier");
            for target in peers_for(&h["graph"]) {
                if target != self.local {
                    send(s, &target, "handoff_barrier", &h)?;
                }
            }
            s.put("handoffs", field(&h, "id")?, &h)?;
        }
        Ok(())
    }

    pub(super) fn receive_handoff_barrier(
        &self,
        s: &Store,
        c: &Config,
        peer: &str,
        v: &Value,
    ) -> Result<()> {
        ensure!(
            v["from"] == peer && v["graph"]["coordinator"] == peer,
            "invalid barrier"
        );
        let gid = field(&v["graph"], "id")?;
        let old = s.object("graphs", gid)?.unwrap_or(v["graph"].clone());
        ensure!(
            old["coordinator"] == peer && old["epoch"] == v["graph"]["epoch"],
            "stale barrier"
        );
        if v["to"] != self.local {
            self.resolve(c, field(v, "to")?)?;
        }
        s.put("fences", gid, v)?;
        send(s, peer, "handoff_ack", v)
    }

    pub(super) fn receive_handoff_ack(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        let mut h = obj(s, "handoffs", field(v, "id")?)?;
        ensure!(
            h["from"] == self.local
                && h["epoch"] == v["epoch"]
                && peers_for(&h["graph"]).contains(peer),
            "invalid barrier acknowledgement"
        );
        let acks = h["acks"].as_array_mut().unwrap();
        if !acks.contains(&json!(peer)) {
            acks.push(json!(peer));
        }
        s.put("handoffs", field(&h, "id")?, &h)
    }

    pub(super) fn receive_handoff_installed(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        let h = obj(s, "handoffs", field(v, "id")?)?;
        ensure!(
            h["from"] == self.local
                && h["epoch"] == v["epoch"]
                && peers_for(&h["graph"]).contains(peer),
            "invalid installation receipt"
        );
        let mut receipts = s
            .object("handoff_receipts", field(v, "id")?)?
            .unwrap_or(json!([]));
        if !receipts.as_array().unwrap().contains(&json!(peer)) {
            receipts.as_array_mut().unwrap().push(json!(peer));
        }
        s.put("handoff_receipts", field(v, "id")?, &receipts)
    }

    pub(super) fn receive_handoff_commit(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        use base64::Engine as _;
        let certificate = v["certificate"].clone();
        let mut payload = v.clone();
        payload
            .as_object_mut()
            .context("invalid handoff")?
            .remove("certificate");
        let digest = hash(&payload);
        ensure!(
            certificate["digest"] == digest,
            "handoff certificate hash mismatch"
        );
        let public = libp2p_identity::PublicKey::try_decode_protobuf(
            &base64::engine::general_purpose::STANDARD
                .decode(field(&certificate, "public_key")?)?,
        )?;
        let signature =
            base64::engine::general_purpose::STANDARD.decode(field(&certificate, "signature")?)?;
        ensure!(
            public.to_peer_id().to_string() == peer
                && public.verify(format!("fabric-handoff-v1:{digest}").as_bytes(), &signature),
            "invalid handoff certificate signature"
        );
        let hid = field(v, "id")?;
        if s.object("handoffs", hid)?.is_some_and(|old| &old == v) {
            send(
                s,
                peer,
                "handoff_installed",
                &json!({"id":hid,"epoch":v["epoch"]}),
            )?;
            return Ok(());
        }
        let fence = obj(s, "fences", field(&v["graph"], "id")?)?;
        ensure!(
            fence["id"] == hid
                && fence["from"] == peer
                && fence["to"] == v["to"]
                && fence["epoch"] == v["epoch"],
            "commit does not match durable barrier"
        );
        self.install_handoff(s, v)?;
        s.delete("fences", field(&v["graph"], "id")?)?;
        s.put("handoffs", hid, v)?;
        send(
            s,
            peer,
            "handoff_installed",
            &json!({"id":hid,"epoch":v["epoch"]}),
        )
    }

    pub(super) fn install_handoff(&self, s: &Store, h: &Value) -> Result<()> {
        let mut g = h["graph"].clone();
        g["coordinator"] = h["to"].clone();
        g["epoch"] = h["epoch"].clone();
        g["state"] = json!("running");
        bump(&mut g);
        for n in g["nodes"].as_array().unwrap() {
            let tid = field(n, "task_id")?;
            if let Ok(t) = s.task(tid) {
                if t.direction == Direction::Inbound {
                    s.conn.execute(
                        "UPDATE tasks SET peer=? WHERE id=?",
                        rusqlite::params![field(h, "to")?, tid],
                    )?;
                    let mut update = Envelope::new(tid, "update", &t.result);
                    update.state = t.state.to_string();
                    s.send(field(h, "to")?, &update)?;
                } else if self.local != field(h, "to")? {
                    s.put("retired_tasks", tid, &json!({"coordinator":h["to"]}))?;
                }
            }
            if h["to"] == self.local
                && let Some(task) = h["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|t| t["id"] == tid)
            {
                s.conn.execute(
                    "INSERT INTO tasks(id,peer,direction,project,objective,state,result,created_at,workspace,base_revision) VALUES (?,?,'outbound',?,?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING",
                    rusqlite::params![
                        tid,
                        field(task, "peer")?,
                        field(task, "project")?,
                        field(task, "objective")?,
                        field(task, "state")?,
                        field(task, "result")?,
                        task["created_at"].as_i64().unwrap_or(now()),
                        task["workspace"].as_str(),
                        task["base_revision"].as_str()
                    ],
                )?;
            }
            let meta = json!({"graph_id":g["id"],"epoch":g["epoch"]});
            s.put("task_meta", tid, &meta)?;
        }
        if h["to"] == self.local {
            for capsule in h["capsules"].as_array().into_iter().flatten() {
                s.put("capsules", field(capsule, "task_id")?, capsule)?;
            }
        }
        s.put("graphs", field(&g, "id")?, &g)?;
        Ok(())
    }

    pub(super) fn tick_handoffs(&self, s: &Store) -> Result<()> {
        for mut h in s.objects("handoffs")? {
            if h["to"] == self.local && h["phase"] == "receiving_context" {
                let mut ready = true;
                for artifact in h["artifacts"].as_array().into_iter().flatten() {
                    let key = format!(
                        "{}:{}",
                        field(artifact, "task_id")?,
                        field(&artifact["manifest"], "digest")?
                    );
                    if s.object("artifact_refs", &key)?.is_none() {
                        ready = false;
                    }
                }
                if ready {
                    h["phase"] = json!("prepared");
                    s.put("handoffs", field(&h, "id")?, &h)?;
                    send(s, field(&h, "from")?, "handoff_ready", &h)?;
                }
            }
            if h["from"] == self.local && now() % 10 == 0 {
                let phase = field(&h, "phase")?;
                let receipts = s
                    .object("handoff_receipts", field(&h, "id")?)?
                    .unwrap_or(json!([]));
                let targets: Vec<String> = if phase == "preparing" {
                    vec![field(&h, "to")?.into()]
                } else {
                    peers_for(&h["graph"])
                        .into_iter()
                        .filter(|p| {
                            *p != self.local
                                && if phase == "committed" {
                                    !receipts.as_array().unwrap().contains(&json!(p))
                                } else {
                                    !h["acks"].as_array().unwrap().contains(&json!(p))
                                }
                        })
                        .collect()
                };
                let kind = match phase {
                    "preparing" => Some("handoff_prepare"),
                    "barrier" => Some("handoff_barrier"),
                    "committed" => Some("handoff_commit"),
                    _ => None,
                };
                if let Some(kind) = kind {
                    let pending = s.pending()?;
                    for target in targets {
                        if !pending
                            .iter()
                            .any(|(p, m)| p == &target && m.kind == format!("fabric/{kind}"))
                        {
                            send(s, &target, kind, &h)?;
                        }
                    }
                }
            }
            if h["from"] == self.local
                && h["phase"] == "barrier"
                && peers_for(&h["graph"])
                    .iter()
                    .filter(|p| **p != self.local)
                    .all(|p| h["acks"].as_array().unwrap().contains(&json!(p)))
            {
                let tasks: Vec<_> = h["graph"]["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|n| s.task(n["task_id"].as_str().unwrap()).ok())
                    .map(|mut t| {
                        t.result = excerpt(&t.result);
                        t
                    })
                    .collect();
                h["tasks"] = json!(tasks);
                h["phase"] = json!("committed");
                use base64::Engine as _;
                let digest = hash(&h);
                let signature = self
                    .key
                    .sign(format!("fabric-handoff-v1:{digest}").as_bytes())?;
                h["certificate"] = json!({"digest":digest,"public_key":base64::engine::general_purpose::STANDARD.encode(self.key.public().encode_protobuf()),"signature":base64::engine::general_purpose::STANDARD.encode(signature)});
                s.conn.execute_batch("BEGIN IMMEDIATE")?;
                let result = (|| {
                    self.install_handoff(s, &h)?;
                    for p in peers_for(&h["graph"]) {
                        if p != self.local {
                            send(s, &p, "handoff_commit", &h)?;
                        }
                    }
                    s.put("handoffs", field(&h, "id")?, &h)
                })();
                finish_tx(s, result)?;
            }
        }
        Ok(())
    }
}
