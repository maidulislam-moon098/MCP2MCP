//! Filesystem work is isolated from the networking event loop.
use crate::{artifacts::Artifacts, config::Config, engine::field, model::id, store::Store};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(out.stdout)
}
pub fn launch(s: &Store, dir: &Path, c: &Config) -> Result<()> {
    let all = s.objects("jobs")?;
    let mut capacity =
        2usize.saturating_sub(all.iter().filter(|j| j["state"] == "running").count());
    for mut job in all {
        if capacity == 0 {
            break;
        }
        if job["state"] != "queued" {
            continue;
        }
        capacity -= 1;
        job["state"] = json!("running");
        let jid = field(&job, "id")?.to_owned();
        s.put("jobs", &jid, &job)?;
        let dir = dir.to_owned();
        let config = c.clone();
        tokio::task::spawn_blocking(move || {
            let result = (|| -> Result<()> {
                let store = Store::open(&dir.join("fabric.db"))?;
                let result = run(&store, &dir, &config, &job);
                job["state"] = json!(if result.is_ok() {
                    "succeeded"
                } else {
                    "failed"
                });
                match result {
                    Ok(v) => job["result"] = v,
                    Err(e) => job["error"] = json!(format!("{e:#}")),
                };
                store.put("jobs", &jid, &job)?;
                Ok(())
            })();
            if let Err(e) = result {
                tracing::error!(%e,"artifact job persistence failed");
            }
        });
    }
    Ok(())
}
pub fn recover(s: &Store) -> Result<()> {
    for mut j in s.objects("jobs")? {
        if j["state"] == "running" {
            j["state"] = json!(if j["action"] == "artifact_verify" {
                "queued"
            } else {
                "recovery_required"
            });
            j["error"] = json!("Interrupted file operation; inspect destination before retrying");
            s.put("jobs", field(&j, "id")?, &j)?;
        }
    }
    Ok(())
}
fn run(s: &Store, dir: &Path, c: &Config, j: &Value) -> Result<Value> {
    let a = &j["args"];
    let action = field(j, "action")?;
    let cas = Artifacts::new(dir)?;
    if action == "artifact_verify" {
        let tid = field(a, "transfer_id")?;
        let mut transfer = s.object("transfers", tid)?.context("transfer missing")?;
        let manifest: crate::artifacts::Manifest =
            serde_json::from_value(transfer["manifest"].clone())?;
        match cas.verify(&manifest) {
            Ok(()) => {
                transfer["state"] = json!("ready");
                let reference = json!({"task_id":a["task_id"],"digest":manifest.digest,"name":manifest.name,"size":manifest.size});
                s.put(
                    "artifact_refs",
                    &format!("{}:{}", field(a, "task_id")?, manifest.digest),
                    &reference,
                )?;
            }
            Err(e) => {
                transfer["state"] = json!("failed");
                transfer["error"] = json!(e.to_string());
            }
        }
        s.put("transfers", tid, &transfer)?;
        return Ok(transfer);
    }
    let task = s.task(field(a, "task_id")?)?;
    if action == "artifact_export" {
        let path = PathBuf::from(field(a, "path")?);
        cas.export(field(a, "digest")?, &path)?;
        return Ok(json!({"path":path}));
    }
    if action == "artifact_import" {
        let manifest = cas.import(Path::new(field(a, "path")?))?;
        let v = json!({"task_id":task.id,"digest":manifest.digest,"name":manifest.name,"size":manifest.size});
        s.put(
            "artifact_refs",
            &format!("{}:{}", task.id, manifest.digest),
            &v,
        )?;
        return Ok(v);
    }
    let project = c
        .projects
        .get(&task.project)
        .context("local project missing")?;
    if action == "patch_apply" || action == "bundle_inspect" {
        let base = field(a, "base_revision")?;
        ensure!(
            base.len() == 40 || base.len() == 64,
            "exact Git object ID required"
        );
        ensure!(
            base.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid base object ID"
        );
        let integrations = dir.join("integrations");
        std::fs::create_dir_all(&integrations)?;
        let work = integrations.join(field(j, "id")?);
        git(
            &project.path,
            &[
                "worktree",
                "add",
                "--detach",
                work.to_str().context("non UTF8 path")?,
                base,
            ],
        )?;
        let payload = dir.join(format!("artifact-{}.tmp", id()));
        cas.export(field(a, "digest")?, &payload)?;
        let result = if action == "patch_apply" {
            git(&work, &["apply", "--check", payload.to_str().unwrap()])
                .and_then(|_| git(&work, &["apply", "--index", payload.to_str().unwrap()]))
        } else {
            git(&work, &["bundle", "verify", payload.to_str().unwrap()]).and_then(|_| {
                git(
                    &work,
                    &[
                        "fetch",
                        payload.to_str().unwrap(),
                        "refs/fabric/*:refs/fabric-import/*",
                    ],
                )
            })
        };
        let _ = std::fs::remove_file(payload);
        result?;
        return Ok(
            json!({"worktree":work,"base_revision":base,"branch":if action=="bundle_inspect"{Some("refs/fabric-import/*")}else{None},"instruction":"Inspect and test this integration worktree before merging into your project."}),
        );
    }
    ensure!(
        task.direction == "inbound",
        "patches must be created on the executing device"
    );
    let root = task
        .workspace
        .as_ref()
        .map(PathBuf::from)
        .context("task has no isolated Git worktree")?;
    let base = task.base_revision.context("task has no base revision")?;
    let payload = dir.join(format!("artifact-{}.tmp", id()));
    let result = (|| -> Result<Value> {
        if action == "patch_create" {
            // A separate index includes tracked and untracked changes without modifying
            // the worker's staging area. Ignored files remain excluded by Git.
            let index = dir.join(format!("index-{}.tmp", id()));
            let run = |args: &[&str]| -> Result<Vec<u8>> {
                let out = Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .env("GIT_INDEX_FILE", &index)
                    .args(args)
                    .output()?;
                ensure!(
                    out.status.success(),
                    "git snapshot failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                Ok(out.stdout)
            };
            let result = (|| -> Result<Vec<u8>> {
                run(&["read-tree", &base])?;
                run(&["add", "-A", "--", "."])?;
                run(&["diff", "--cached", "--binary", "--full-index", &base, "--"])
            })();
            let _ = std::fs::remove_file(index);
            std::fs::write(&payload, result?)?;
        } else {
            ensure!(
                git(&root, &["status", "--porcelain"])?.is_empty(),
                "commit worktree changes before creating a bundle, or use patch_create"
            );
            let head = String::from_utf8(git(&root, &["rev-parse", "HEAD"])?)?
                .trim()
                .to_owned();
            let reference = format!("refs/fabric/{}", id());
            git(&root, &["update-ref", &reference, &head])?;
            let bundle = git(
                &root,
                &[
                    "bundle",
                    "create",
                    payload.to_str().unwrap(),
                    &reference,
                    &format!("^{base}"),
                ],
            );
            let _ = git(&root, &["update-ref", "-d", &reference]);
            bundle?;
            // Manifest contains the actual exported ref for explicit inspection/fetch.
        }
        let manifest = cas.import(&payload)?;
        let v = json!({"task_id":task.id,"digest":manifest.digest,"name":if action=="patch_create"{"changes.patch"}else{"changes.bundle"},"size":manifest.size,"base_revision":base,"kind":action});
        s.put(
            "artifact_refs",
            &format!("{}:{}", task.id, manifest.digest),
            &v,
        )?;
        Ok(v)
    })();
    let _ = std::fs::remove_file(payload);
    result
}
