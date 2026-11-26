use super::{Engine, active, field, hash, obj, send};
use crate::{
    config::{Config, Peer},
    model::now,
    store::Store,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

impl Engine {
    pub(super) fn approval_decide(&self, s: &Store, a: Value) -> Result<Value> {
        let mut p = obj(s, "approvals", field(&a, "approval_id")?)?;
        ensure!(
            p["state"] == "pending" && p["expires_at"].as_i64().unwrap_or(0) > now(),
            "approval no longer pending"
        );
        ensure!(a["digest"] == p["digest"], "approval digest changed");
        let decision = field(&a, "decision")?;
        ensure!(["approve", "deny"].contains(&decision), "invalid decision");
        p["decision"] = json!(decision);
        p["answers"] = a["answers"].clone();
        if p["origin"] == self.local {
            p["state"] = json!("decided");
        } else {
            send(s, field(&p, "origin")?, "approval_decision", &p)?;
            p["state"] = json!("decision_sent");
        }
        s.put("approvals", field(&p, "id")?, &p)?;
        Ok(p)
    }

    pub fn approval(
        &self,
        s: &Store,
        c: &Config,
        task: &str,
        aid: &str,
        request: Value,
    ) -> Result<()> {
        let p = json!({"id":aid,"task_id":task,"origin":self.local,"request":request,"digest":hash(&request),"state":"pending","expires_at":now()+300});
        s.put("approvals", aid, &p)?;
        s.audit(task, "approval_requested", &p.to_string())?;
        for peer in c.peers.iter().filter(|p| p.allow_approvals && active(p)) {
            send(s, &peer.id, "approval_request", &p)?;
        }
        Ok(())
    }

    pub(super) fn receive_approval_request(&self, s: &Store, p: &Peer, mut v: Value) -> Result<()> {
        let peer = &p.id;
        ensure!(
            p.allow_approvals && v["origin"] == *peer,
            "peer not authorized for remote approvals"
        );
        ensure!(
            v["digest"] == hash(&v["request"]),
            "approval digest mismatch"
        );
        v["state"] = json!("pending");
        s.put("approvals", field(&v, "id")?, &v)
    }

    pub(super) fn receive_approval_decision(&self, s: &Store, p: &Peer, v: &Value) -> Result<()> {
        let peer = &p.id;
        let mut old = obj(s, "approvals", field(v, "id")?)?;
        ensure!(
            p.allow_approvals
                && old["origin"] == self.local
                && old["state"] == "pending"
                && old["digest"] == v["digest"]
                && old["expires_at"].as_i64().unwrap_or(0) > now(),
            "invalid or expired approval decision"
        );
        ensure!(
            ["approve", "deny"].contains(&field(v, "decision")?),
            "invalid approval decision"
        );
        old["decision"] = v["decision"].clone();
        old["answers"] = v["answers"].clone();
        old["state"] = json!("decided");
        old["decided_by"] = json!(peer);
        s.put("approvals", field(v, "id")?, &old)
    }

    pub(super) fn tick_approvals(&self, s: &Store) -> Result<()> {
        for mut p in s.objects("approvals")? {
            if p["state"] == "pending" && p["expires_at"].as_i64().unwrap_or(0) <= now() {
                p["state"] = json!("expired");
                s.put("approvals", field(&p, "id")?, &p)?;
            }
        }
        Ok(())
    }
}
