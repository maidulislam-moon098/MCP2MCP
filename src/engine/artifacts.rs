use super::{Engine, field, obj, send};
use crate::{
    artifacts::Manifest,
    config::Config,
    model::{Direction, Envelope, id, now},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf};

impl Engine {
    pub(super) fn transfer_toggle(&self, s: &Store, action: &str, a: Value) -> Result<Value> {
        let mut t = obj(s, "transfers", field(&a, "transfer_id")?)?;
        ensure!(
            ["receiving", "paused", "failed"].contains(&field(&t, "state")?),
            "transfer not active"
        );
        if t["state"] == "failed" {
            t["received"] = json!([]);
            t["received_chunks"] = json!(0);
        }
        t["state"] = json!(if action == "transfer_pause" {
            "paused"
        } else {
            "receiving"
        });
        s.put("transfers", field(&t, "id")?, &t)?;
        Ok(t)
    }

    pub(super) fn artifact_release(&self, s: &Store, a: Value) -> Result<Value> {
        let task = field(&a, "task_id")?;
        ensure!(
            s.task(task)?.state.is_terminal(),
            "active task artifacts remain pinned"
        );
        let digest = field(&a, "digest")?;
        ensure!(
            !s.objects("transfers")?
                .iter()
                .any(|t| t["manifest"]["digest"] == digest
                    && ["receiving", "paused"].contains(&t["state"].as_str().unwrap_or(""))),
            "active transfer pins artifact"
        );
        s.delete("artifact_refs", &format!("{task}:{digest}"))?;
        for t in s.objects("transfers")? {
            if t["manifest"]["digest"] == digest && t["task_id"] == task {
                s.delete("transfers", field(&t, "id")?)?;
            }
        }
        Ok(json!({"released":true}))
    }

    pub(super) fn artifact_job(
        &self,
        s: &Store,
        c: &Config,
        action: &str,
        a: Value,
        human: bool,
    ) -> Result<Value> {
        let task = s.task(field(&a, "task_id")?)?;
        if action == "artifact_import" {
            let path = std::fs::canonicalize(field(&a, "path")?)?;
            ensure!(path.is_file(), "source must be a regular file");
            if !human {
                let root = task.workspace.as_ref().map(PathBuf::from).unwrap_or(
                    c.projects
                        .get(&task.project)
                        .context("project missing")?
                        .path
                        .clone(),
                );
                ensure!(
                    task.direction == Direction::Inbound
                        && path.starts_with(std::fs::canonicalize(root)?),
                    "artifact source outside task workspace"
                );
            }
        }
        if action == "artifact_export" || action == "patch_apply" || action == "bundle_inspect" {
            let key = format!("{}:{}", task.id, field(&a, "digest")?);
            obj(s, "artifact_refs", &key)?;
        }
        let jid = id();
        let job = json!({"id":jid,"action":action,"args":a,"state":"queued","created_at":now()});
        s.put("jobs", &jid, &job)?;
        Ok(job)
    }

    pub(super) fn artifact_offer(&self, s: &Store, a: Value) -> Result<Value> {
        let task = s.task(field(&a, "task_id")?)?;
        let digest = field(&a, "digest")?;
        obj(s, "artifact_refs", &format!("{}:{digest}", task.id))?;
        let mut manifest = self.cas.manifest(digest)?;
        if let Some(name) =
            obj(s, "artifact_refs", &format!("{}:{digest}", task.id))?["name"].as_str()
        {
            manifest.name = name.to_owned();
        }
        let offer = json!({"id":id(),"task_id":task.id,"manifest":manifest,"peer":self.local});
        send(s, &task.peer, "artifact_offer", &offer)?;
        s.put(
            "artifact_grants",
            &format!("{}:{digest}", task.peer),
            &json!({"task_id":task.id,"digest":digest,"peer":task.peer}),
        )?;
        Ok(offer)
    }

    pub(super) fn artifact_gc(&self, s: &Store) -> Result<Value> {
        ensure!(
            !s.objects("jobs")?.iter().any(|j| j["state"] == "running"),
            "wait for artifact jobs"
        );
        let mut pinned: HashSet<String> = s
            .objects("artifact_refs")?
            .iter()
            .filter_map(|v| v["digest"].as_str().map(str::to_owned))
            .collect();
        for t in s.objects("transfers")? {
            if let Some(d) = t["manifest"]["digest"].as_str() {
                pinned.insert(d.into());
            }
        }
        Ok(json!({"removed":self.cas.gc(&pinned)?,"bytes":self.cas.usage()?}))
    }

    pub(super) fn receive_artifact_offer(&self, s: &Store, peer: &str, mut v: Value) -> Result<()> {
        let task = s.task(field(&v, "task_id")?)?;
        ensure!(task.peer == peer, "artifact sender does not own task");
        let manifest: Manifest = serde_json::from_value(v["manifest"].clone())?;
        let reserved: u64 = s
            .objects("transfers")?
            .iter()
            .filter(|t| {
                ["receiving", "paused", "verifying"].contains(&t["state"].as_str().unwrap_or(""))
            })
            .map(|t| t["manifest"]["size"].as_u64().unwrap_or(0))
            .sum();
        ensure!(
            self.cas.usage()? + reserved + manifest.size <= 5 * 1024 * 1024 * 1024,
            "5 GiB artifact quota exceeded"
        );
        self.cas.save_manifest(&manifest)?;
        v["peer"] = json!(peer);
        v["state"] = json!("receiving");
        v["received"] = json!([]);
        s.put("transfers", field(&v, "id")?, &v)
    }

    pub fn chunk(&self, s: &Store, peer: &str, m: &Envelope) -> Result<Vec<u8>> {
        ensure!(m.kind == "chunk", "unknown artifact request");
        let v: Value = serde_json::from_slice(&m.data)?;
        let digest = field(&v, "digest")?;
        let grant = obj(s, "artifact_grants", &format!("{peer}:{digest}"))?;
        ensure!(grant["task_id"] == m.task_id, "artifact task mismatch");
        if let Some(hid) = grant["handoff_id"].as_str() {
            let h = obj(s, "handoffs", hid)?;
            ensure!(
                h["from"] == self.local && h["to"] == peer && h["phase"] != "aborted",
                "handoff artifact grant revoked"
            );
        } else {
            ensure!(
                s.task(&m.task_id)?.peer == peer,
                "artifact task participant changed"
            );
        }
        obj(s, "artifact_refs", &format!("{}:{digest}", m.task_id))?;
        let manifest = self.cas.manifest(digest)?;
        let index = v["index"].as_u64().context("chunk index missing")? as usize;
        self.cas.chunk(
            &manifest
                .chunks
                .get(index)
                .context("chunk index out of range")?
                .digest,
        )
    }

    pub fn transfer_requests(&self, s: &Store) -> Result<Vec<(String, String, usize, Envelope)>> {
        let mut result = Vec::new();
        for mut transfer in s.objects("transfers")? {
            if transfer["state"] != "receiving" {
                continue;
            }
            let manifest: Manifest = serde_json::from_value(transfer["manifest"].clone())?;
            let received = transfer["received"].as_array().cloned().unwrap_or_default();
            let missing: Vec<usize> = (0..manifest.chunks.len())
                .filter(|i| !received.contains(&json!(i)))
                .collect();
            if missing.is_empty() {
                transfer["state"] = json!("verifying");
                s.put("transfers", field(&transfer, "id")?, &transfer)?;
                let jid = id();
                s.put(
                    "jobs",
                    &jid,
                    &json!({"id":jid,"action":"artifact_verify","args":{"task_id":transfer["task_id"],"transfer_id":transfer["id"]},"state":"queued"}),
                )?;
                continue;
            }
            transfer["received_chunks"] = json!(manifest.chunks.len() - missing.len());
            s.put("transfers", field(&transfer, "id")?, &transfer)?;
            for index in missing.into_iter().take(2) {
                let mut m = Envelope::new(field(&transfer, "task_id")?, "chunk", "");
                m.data = serde_json::to_vec(&json!({"digest":manifest.digest,"index":index}))?;
                result.push((
                    field(&transfer, "peer")?.into(),
                    field(&transfer, "id")?.into(),
                    index,
                    m,
                ));
            }
        }
        Ok(result)
    }

    pub fn receive_chunk(
        &self,
        s: &Store,
        transfer: &str,
        index: usize,
        bytes: &[u8],
    ) -> Result<()> {
        let mut v = obj(s, "transfers", transfer)?;
        let m: Manifest = serde_json::from_value(v["manifest"].clone())?;
        self.cas
            .put_chunk(m.chunks.get(index).context("chunk index")?, bytes)?;
        if v["received"].is_null() {
            v["received"] = json!([]);
        }
        let received = v["received"].as_array_mut().unwrap();
        if !received.contains(&json!(index)) {
            received.push(json!(index));
        }
        v["received_chunks"] = json!(received.len());
        s.put("transfers", transfer, &v)
    }
}
