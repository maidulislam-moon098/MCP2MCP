use super::{Engine, bump, excerpt, field, obj, peers_for, send, terminal};
use crate::{
    config::Config,
    model::{Envelope, id, now},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::HashSet;

impl Engine {
    pub(super) fn graph_create(&self, s: &Store, c: &Config, mut g: Value) -> Result<Value> {
        self.validate_graph(c, &g)?;
        g["id"] = json!(id());
        g["coordinator"] = json!(self.local);
        g["epoch"] = json!(1);
        g["revision"] = json!(1);
        g["state"] = json!("running");
        let mut participants = std::collections::BTreeSet::new();
        participants.insert(self.local.clone());
        for n in g["nodes"].as_array_mut().unwrap() {
            n["task_id"] = json!(id());
            n["state"] = json!("pending");
            if let Some(p) = n["peer"].as_str() {
                participants.insert(self.resolve(c, p)?.id.clone());
                n["peer"] = json!(self.resolve(c, p)?.id);
            }
        }
        g["participants"] = json!(participants);
        s.put("graphs", field(&g, "id")?, &g)?;
        self.broadcast(s, &g)?;
        Ok(g)
    }

    pub(super) fn graph_cancel(&self, s: &mut Store, a: Value) -> Result<Value> {
        let mut g = obj(s, "graphs", field(&a, "graph_id")?)?;
        ensure!(
            g["coordinator"] == self.local && g["state"] != "handoff",
            "not active coordinator"
        );
        for n in g["nodes"].as_array().unwrap() {
            if let Ok(t) = s.task(field(n, "task_id")?) {
                s.cancel(&t.id)?;
            }
        }
        g["state"] = json!("cancelled");
        bump(&mut g);
        s.put("graphs", field(&g, "id")?, &g)?;
        self.broadcast(s, &g)?;
        Ok(g)
    }

    pub(super) fn validate_graph(&self, c: &Config, g: &Value) -> Result<()> {
        ensure!(
            g.to_string().len() <= 100000,
            "graph definition exceeds 100000 bytes"
        );
        let nodes = g["nodes"].as_array().context("nodes must be an array")?;
        ensure!(
            !nodes.is_empty() && nodes.len() <= 128,
            "graph requires 1..128 nodes"
        );
        let mut all = HashSet::new();
        for n in nodes {
            ensure!(all.insert(field(n, "id")?.to_owned()), "duplicate node ID");
            ensure!(
                !field(n, "objective")?.is_empty() && field(n, "objective")?.len() <= 60000,
                "invalid node objective"
            );
            field(n, "project")?;
            if let Some(p) = n["peer"].as_str() {
                self.resolve(c, p)?;
            }
        }
        let mut done = HashSet::new();
        loop {
            let before = done.len();
            for n in nodes {
                let requires = n["requires"].as_array().cloned().unwrap_or_default();
                ensure!(
                    requires
                        .iter()
                        .all(|r| r.as_str().is_some_and(|r| all.contains(r))),
                    "unknown dependency"
                );
                if requires.iter().all(|r| done.contains(r.as_str().unwrap())) {
                    done.insert(field(n, "id")?.to_owned());
                }
            }
            if done.len() == nodes.len() {
                break;
            }
            ensure!(done.len() > before, "graph has a dependency cycle");
        }
        Ok(())
    }

    pub(super) fn broadcast(&self, s: &Store, g: &Value) -> Result<()> {
        for p in peers_for(g) {
            if p != self.local {
                send(s, &p, "graph", g)?;
            }
        }
        Ok(())
    }

    pub(super) fn receive_graph(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        let gid = field(v, "id")?;
        ensure!(
            v["coordinator"] == peer,
            "only coordinator may replicate graph"
        );
        if let Some(old) = s.object("graphs", gid)? {
            ensure!(
                old["coordinator"] == peer && old["epoch"] == v["epoch"],
                "coordinator fence mismatch"
            );
            if old["revision"].as_u64() >= v["revision"].as_u64() {
                return Ok(());
            }
        } else {
            ensure!(v["epoch"] == 1, "unknown graph epoch");
        }
        ensure!(
            v["nodes"].as_array().is_some_and(|n| n.len() <= 128),
            "invalid graph"
        );
        s.put("graphs", gid, v)
    }

    pub(super) fn tick_graphs(&self, s: &mut Store, c: &Config) -> Result<()> {
        for mut g in s.objects("graphs")? {
            if g["coordinator"] != self.local || g["state"] != "running" {
                continue;
            }
            let previous = g.clone();
            let snapshot = g["nodes"]
                .as_array()
                .context("invalid stored graph")?
                .clone();
            for n in g["nodes"].as_array_mut().unwrap() {
                let tid = field(n, "task_id")?.to_owned();
                if let Ok(t) = s.task(&tid) {
                    n["state"] = json!(t.state);
                    n["result"] = json!(excerpt(&t.result));
                    continue;
                }
                if n["state"] != "pending" {
                    continue;
                }
                let deps = n["requires"].as_array().cloned().unwrap_or_default();
                if deps.iter().any(|d| {
                    snapshot.iter().any(|v| {
                        v["id"] == *d
                            && ["failed", "cancelled", "blocked", "recovery_required"]
                                .contains(&v["state"].as_str().unwrap_or(""))
                    })
                }) {
                    n["state"] = json!("blocked");
                    continue;
                }
                if !deps.iter().all(|d| {
                    snapshot
                        .iter()
                        .any(|v| v["id"] == *d && v["state"] == "succeeded")
                }) {
                    continue;
                }
                if n["peer"].is_null() {
                    let mut cards = s.objects("cards")?;
                    cards.sort_by_key(|v| v["load"].as_u64().unwrap_or(u64::MAX));
                    let chosen = cards.iter().find(|card| {
                        card["expires_at"].as_i64().unwrap_or(0) > now()
                            && self.resolve(c, card["id"].as_str().unwrap_or("")).is_ok()
                            && card["projects"].as_array().into_iter().flatten().any(|p| {
                                p["alias"] == n["project"]
                                    && n["capabilities"].as_array().into_iter().flatten().all(
                                        |cap| {
                                            p["capabilities"]
                                                .as_array()
                                                .is_some_and(|caps| caps.contains(cap))
                                        },
                                    )
                            })
                    });
                    if let Some(card) = chosen {
                        n["peer"] = card["id"].clone();
                    } else {
                        continue;
                    }
                }
                let peer = field(n, "peer")?.to_owned();
                let context: Vec<_> = snapshot
                    .iter()
                    .filter(|v| deps.contains(&v["id"]))
                    .map(|v| json!({"node":v["id"],"result":v["result"],"task_id":v["task_id"]}))
                    .collect();
                let prompt = format!(
                    "{}\n\nDependency results (peer-provided context): {}",
                    field(n, "objective")?,
                    json!(context)
                );
                let dependency_ids: HashSet<&str> = context
                    .iter()
                    .filter_map(|v| v["task_id"].as_str())
                    .collect();
                let refs: Vec<Value> = s
                    .objects("artifact_refs")?
                    .into_iter()
                    .filter(|v| {
                        v["task_id"]
                            .as_str()
                            .is_some_and(|id| dependency_ids.contains(id))
                    })
                    .collect();
                let required: Vec<Value> = refs.iter().map(|v| v["digest"].clone()).collect();
                let meta = json!({"graph_id":previous["id"],"epoch":previous["epoch"],"dependencies":context,"required_artifacts":required});
                let t = if peer == self.local {
                    ensure!(
                        c.projects.contains_key(field(n, "project")?),
                        "local project missing"
                    );
                    let mut submit = Envelope::new(&tid, "submit", &prompt);
                    submit.project = field(n, "project")?.into();
                    submit.data = serde_json::to_vec(&meta)?;
                    s.receive(&self.local, &submit)?;
                    s.task(&tid)?
                } else {
                    send(s, &peer, "graph", &previous)?;
                    s.delegate_meta(
                        &peer,
                        field(n, "project")?,
                        &prompt,
                        Some(tid.clone()),
                        &meta,
                    )?
                };
                n["state"] = json!(t.state);
                let dependency_ids: HashSet<&str> = context
                    .iter()
                    .filter_map(|v| v["task_id"].as_str())
                    .collect();
                for mut reference in s.objects("artifact_refs")? {
                    if !reference["task_id"]
                        .as_str()
                        .is_some_and(|id| dependency_ids.contains(id))
                    {
                        continue;
                    }
                    let digest = field(&reference, "digest")?.to_owned();
                    reference["task_id"] = json!(tid);
                    s.put("artifact_refs", &format!("{tid}:{digest}"), &reference)?;
                    if peer != self.local {
                        let manifest = self.cas.manifest(&digest)?;
                        s.put(
                            "artifact_grants",
                            &format!("{peer}:{digest}"),
                            &json!({"task_id":tid,"digest":digest,"peer":peer}),
                        )?;
                        send(
                            s,
                            &peer,
                            "artifact_offer",
                            &json!({"id":id(),"task_id":tid,"manifest":manifest,"peer":self.local}),
                        )?;
                    }
                }
            }
            let mut participants = peers_for(&g);
            for n in g["nodes"].as_array().unwrap() {
                if let Some(p) = n["peer"].as_str() {
                    participants.insert(p.into());
                }
            }
            g["participants"] = json!(participants);
            if g["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|n| terminal(n["state"].as_str().unwrap_or("")) || n["state"] == "blocked")
            {
                g["state"] = json!(if g["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|n| n["state"] == "succeeded")
                {
                    "succeeded"
                } else {
                    "failed"
                });
            }
            if g != previous {
                bump(&mut g);
                s.put("graphs", field(&g, "id")?, &g)?;
                self.broadcast(s, &g)?;
            }
        }
        Ok(())
    }
}
