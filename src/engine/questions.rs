use super::{Engine, field, obj, send};
use crate::{
    model::{id, now},
    store::Store,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

impl Engine {
    pub(super) fn question(&self, s: &Store, a: Value) -> Result<Value> {
        let task = s.task(field(&a, "task_id")?)?;
        ensure!(field(&a, "text")?.len() <= 65536, "question too long");
        let q = json!({"id":id(),"task_id":task.id,"text":field(&a,"text")?,"state":"open","origin":self.local,"peer":task.peer,"created_at":now(),"expires_at":now()+300});
        s.put("questions", field(&q, "id")?, &q)?;
        s.audit(
            &task.id,
            "waiting_for_input",
            &format!("Question: {}", field(&a, "text")?),
        )?;
        send(s, &task.peer, "question", &q)?;
        Ok(q)
    }

    pub(super) fn answer(&self, s: &Store, a: Value, scope: Option<&str>) -> Result<Value> {
        let mut q = obj(s, "questions", field(&a, "question_id")?)?;
        ensure!(
            q["state"] == "open" && q["origin"] != self.local,
            "question is closed or addressed to the other participant"
        );
        if let Some(parent) = scope {
            let child = obj(s, "children", field(&q, "task_id")?)?;
            ensure!(
                child["parent"] == parent,
                "question outside worker child scope"
            );
        }
        q["answer"] = json!(field(&a, "text")?);
        q["state"] = json!("answered");
        s.put("questions", field(&q, "id")?, &q)?;
        send(s, field(&q, "origin")?, "answer", &q)?;
        Ok(q)
    }

    pub(super) fn receive_question(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        let task = s.task(field(v, "task_id")?)?;
        ensure!(
            task.peer == peer && v["origin"] == peer,
            "question ownership mismatch"
        );
        s.put("questions", field(v, "id")?, v)?;
        s.audit(&task.id, "question", field(v, "text")?)?;
        s.audit(
            &task.id,
            "waiting_for_input",
            &format!("Question: {}", field(v, "text")?),
        )?;
        if let Some(child) = s.object("children", &task.id)? {
            self.resume(
                s,
                field(&child, "parent")?,
                &format!(
                    "Child {} asks: {}. Reply using answer with question_id {} and your own task_id.",
                    task.id,
                    field(v, "text")?,
                    field(v, "id")?
                ),
                &format!("question:{}", field(v, "id")?),
            )?;
        }
        Ok(())
    }

    pub(super) fn receive_answer(&self, s: &Store, peer: &str, v: &Value) -> Result<()> {
        let q = obj(s, "questions", field(v, "id")?)?;
        ensure!(
            q["peer"] == peer && q["state"] == "open" && q["task_id"] == v["task_id"],
            "answer ownership mismatch"
        );
        s.put("questions", field(v, "id")?, v)?;
        let task = s.task(field(&q, "task_id")?)?;
        let text = format!("Answer to your question {}: {}", q["text"], v["answer"]);
        self.resume(s, &task.id, &text, field(v, "id")?)
    }

    pub(super) fn tick_questions(&self, s: &Store) -> Result<()> {
        for mut q in s.objects("questions")? {
            if q["state"] == "open" && q["expires_at"].as_i64().unwrap_or(0) <= now() {
                q["state"] = json!("expired");
                s.put("questions", field(&q, "id")?, &q)?;
                if q["origin"] == self.local {
                    self.resume(
                        s,
                        field(&q, "task_id")?,
                        "Your pending question expired without an answer; report the blocker or continue only with justified assumptions.",
                        &format!("expired:{}", field(&q, "id")?),
                    )?;
                }
            }
        }
        Ok(())
    }
}
