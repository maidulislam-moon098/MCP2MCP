use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use tokio::process::Command;

async fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .context("run git for isolated workspace")?;
    ensure!(
        output.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Writable tasks use a deterministic detached worktree and retain it across
/// turns/restarts. Never clean/reset/remove existing user data or merge changes.
pub async fn prepare(source: &Path, data_dir: &Path, task_id: &str) -> Result<(PathBuf, String)> {
    uuid::Uuid::parse_str(task_id)?;
    let source = source.canonicalize()?;
    let top =
        PathBuf::from(git(&source, &["rev-parse", "--show-toplevel"]).await?).canonicalize()?;
    ensure!(
        source == top,
        "writable project path must be the Git repository root"
    );
    let directory = data_dir.join("workspaces");
    std::fs::create_dir_all(&directory)?;
    let directory = directory.canonicalize()?;
    ensure!(
        !directory.starts_with(&source),
        "Fabric state must be outside the writable project"
    );
    let path = directory.join(task_id);
    if path.exists() {
        ensure!(
            !path.symlink_metadata()?.file_type().is_symlink(),
            "workspace path must not be a symlink"
        );
        let list = git(&source, &["worktree", "list", "--porcelain"]).await?;
        ensure!(
            list.lines().any(
                |line| line.strip_prefix("worktree ").is_some_and(|p| Path::new(p)
                    .canonicalize()
                    .ok()
                    .as_ref()
                    == Some(&path))
            ),
            "existing workspace does not belong to this repository"
        );
    } else {
        ensure!(
            git(&source, &["status", "--porcelain"]).await?.is_empty(),
            "source checkout has uncommitted changes; commit or use a clean dedicated checkout before delegating writable work"
        );
        let revision = git(&source, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
        git(
            &source,
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().context("non-UTF-8 workspace path")?,
                &revision,
            ],
        )
        .await?;
        // Preserve the original base even if the worker later makes commits.
        std::fs::write(directory.join(format!("{task_id}.base")), &revision)?;
    }
    let revision = std::fs::read_to_string(directory.join(format!("{task_id}.base")))
        .context("workspace exists without its base record; inspect before recovery")?;
    Ok((path, revision))
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn repository(path: &Path) -> Result<()> {
        std::fs::create_dir_all(path)?;
        git(path, &["init"]).await?;
        git(path, &["config", "user.name", "Fabric Tests"]).await?;
        git(
            path,
            &["config", "user.email", "fabric-tests@example.invalid"],
        )
        .await?;
        std::fs::write(path.join("file.txt"), "original")?;
        git(path, &["add", "file.txt"]).await?;
        git(path, &["commit", "-m", "test base"]).await?;
        Ok(())
    }
    #[tokio::test]
    async fn isolates_changes_and_preserves_workspace_on_resume() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("repo");
        repository(&source).await?;
        let state = temp.path().join("state");
        let id = crate::model::id();
        let (path, base) = prepare(&source, &state, &id).await?;
        std::fs::write(path.join("file.txt"), "worker changes")?;
        assert_eq!(
            std::fs::read_to_string(source.join("file.txt"))?,
            "original"
        );
        assert_eq!(prepare(&source, &state, &id).await?, (path.clone(), base));
        assert_eq!(
            std::fs::read_to_string(path.join("file.txt"))?,
            "worker changes"
        );
        Ok(())
    }
    #[tokio::test]
    async fn refuses_to_silently_omit_uncommitted_source() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("repo");
        repository(&source).await?;
        std::fs::write(source.join("file.txt"), "user changes")?;
        assert!(
            prepare(&source, &temp.path().join("state"), &crate::model::id())
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(source.join("file.txt"))?,
            "user changes"
        );
        Ok(())
    }
}
