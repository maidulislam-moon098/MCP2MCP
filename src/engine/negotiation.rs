use super::{Engine, active, field, obj, send};
use crate::{
    config::{Config, Peer},
    model::{id, now},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

impl Engine {
    pub(super) fn offer(&self, s: &Store, c: &Config, a: Value) -> Result<Value> {
        let project = field(&a, "project")?;
        let objective = field(&a, "objective")?;
        ensure!(
            !objective.is_empty() && objective.len() <= 65536,
            "invalid objective"
        );
        let peers: Vec<String> = if let Some(ps) = a["peers"].as_array() {
            ps.iter()
                .map(|p| {
                    Ok(self
                        .resolve(c, p.as_str().context("invalid peer")?)?
                        .id
                        .clone())
                })
                .collect::<Result<_>>()?
        } else {
            c.peers
                .iter()
                .filter(|p| active(p))
                .map(|p| p.id.clone())
                .collect()
        };
        ensure!(!peers.is_empty(), "no candidate peers");
        let offer = json!({"id":id(),"origin":self.local,"project":project,"objective":objective,"capabilities":a["capabilities"].as_array().cloned().unwrap_or_default(),"expires_at":now()+60,"peers":peers,"bids":[],"state":"open","task_id":id()});
        s.put("offers", field(&offer, "id")?, &offer)?;
        for p in peers {
            send(s, &p, "offer", &offer)?;
        }
        Ok(offer)
    }

    pub(super) fn offer_accept(&self, s: &mut Store, a: Value) -> Result<Value> {
        let oid = field(&a, "offer_id")?;
        let mut offer = obj(s, "offers", oid)?;
        ensure!(
            offer["origin"] == self.local
                && offer["state"] == "open"
                && offer["expires_at"].as_i64().unwrap_or(0) > now(),
            "offer closed or expired"
        );
        let peer = field(&a, "peer")?;
        ensure!(
            offer["bids"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|b| b["peer"] == peer && b["accepted"] == true),
            "peer has not bid"
        );
        let task = s.delegate(
            peer,
            field(&offer, "project")?,
            field(&offer, "objective")?,
            Some(field(&offer, "task_id")?.into()),
        )?;
        offer["state"] = json!("assigned");
        offer["selected"] = json!(peer);
        s.put("offers", oid, &offer)?;
        Ok(json!(task))
    }

    pub(super) fn receive_card(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        ensure!(v["id"] == peer, "card identity mismatch");
        s.put("cards", peer, v)
    }

    pub(super) fn receive_offer(&self, s: &Store, c: &Config, p: &Peer, v: &Value) -> Result<()> {
        let peer = &p.id;
        ensure!(
            v["origin"] == *peer && v["expires_at"].as_i64().unwrap_or(0) > now(),
            "invalid offer"
        );
        let project = field(v, "project")?;
        let accepted = p.allow_projects.contains(&project.to_owned())
            && c.projects.get(project).is_some_and(|pr| {
                v["capabilities"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|cap| {
                        cap.as_str()
                            .is_some_and(|cap| pr.capabilities.iter().any(|x| x == cap))
                    })
            });
        let card = self.card(c, Some(p), s)?;
        send(
            s,
            peer,
            "bid",
            &json!({"id":v["id"],"peer":self.local,"accepted":accepted,"load":card["load"],"expires_at":v["expires_at"]}),
        )
    }

    pub(super) fn receive_bid(&self, s: &Store, peer: &str, v: Value) -> Result<()> {
        let mut offer = obj(s, "offers", field(&v, "id")?)?;
        ensure!(
            offer["origin"] == self.local
                && v["peer"] == peer
                && offer["peers"].as_array().unwrap().contains(&json!(peer)),
            "unsolicited bid"
        );
        let bids = offer["bids"].as_array_mut().unwrap();
        bids.retain(|b| b["peer"] != peer);
        bids.push(v);
        s.put("offers", field(&offer, "id")?, &offer)
    }
}
