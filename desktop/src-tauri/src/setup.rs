//! Desktop onboarding. No global agent settings change until register_agent is invoked.
use super::{Connection, directory, executable, request, start};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{Manager, State};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or("Home directory unavailable".into())
}
pub(crate) const SUPPORTED_AGENTS: &[(&str, &str, &str)] = &[
    ("codex", "Codex", "codex"),
    ("claude", "Claude Code", "claude"),
    ("opencode", "OpenCode", "opencode"),
    ("cursor", "Cursor", "cursor"),
    ("gemini", "Gemini CLI", "gemini"),
    ("aider", "Aider", "aider"),
    ("goose", "Goose", "goose"),
    ("windsurf", "Windsurf", "windsurf"),
    ("copilot", "GitHub Copilot", "gh"),
];

pub(crate) fn runtime_executable(runtime: &str) -> Result<PathBuf, String> {
    let bin = SUPPORTED_AGENTS
        .iter()
        .find(|(id, _, _)| *id == runtime)
        .map(|(_, _, b)| *b)
        .ok_or_else(|| format!("Unsupported coding agent: {runtime}"))?;
    let file = if cfg!(windows) {
        format!("{bin}.exe")
    } else {
        bin.into()
    };
    let mut paths: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|p| p.join(&file))
            .collect();
    if let Ok(h) = home() {
        for p in [
            ".local/bin",
            ".opencode/bin",
            ".npm-global/bin",
            ".claude/local",
            ".cursor/bin",
            ".codeium/windsurf/bin",
            "bin",
        ] {
            paths.push(h.join(p).join(&file));
        }
    }
    for p in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        paths.push(PathBuf::from(p).join(&file));
    }
    match runtime {
        "codex" => {
            for p in [
                "/Applications/Codex.app/Contents/Resources/codex",
                "/Applications/ChatGPT.app/Contents/Resources/codex",
            ] {
                paths.push(p.into());
            }
        }
        "cursor" => {
            paths.push("/Applications/Cursor.app/Contents/Resources/app/bin/cursor".into());
        }
        "windsurf" => {
            paths.push("/Applications/Windsurf.app/Contents/Resources/app/bin/windsurf".into());
        }
        _ => {}
    }
    paths.into_iter().find(|p| p.is_file()).ok_or(format!(
        "{runtime} was not found. Install and sign into it, then reopen mcp2mcp."
    ))
}
#[tauri::command]
pub async fn setup_defaults(app: tauri::AppHandle) -> Result<Value, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("device");
    let mut value = crate::environment::inspect().await;
    let exists = dir.join("config.toml").is_file();
    value["path"] = json!(dir);
    value["exists"] = json!(exists);
    value["previous_setup_found"] = json!(exists);
    value["login_start"] = json!(
        home()?
            .join("Library/LaunchAgents/dev.agentfabric.service.plist")
            .exists()
    );
    Ok(value)
}
#[tauri::command]
pub async fn choose_project() -> Result<Option<String>, String> {
    Ok(rfd::AsyncFileDialog::new()
        .set_title("Choose the project this computer can work on")
        .pick_folder()
        .await
        .map(|p| p.path().to_string_lossy().into_owned()))
}

#[derive(Deserialize)]
pub struct SetupInput {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub binary: String,
    pub name: String,
    #[serde(default)]
    pub project: String,
    pub runtime: String,
    #[serde(default)]
    pub edits: bool,
}

#[derive(Deserialize)]
pub struct AddProjectInput {
    pub path: String,
    pub runtime: String,
    #[serde(default)]
    pub edits: bool,
}

fn resolve_project_entry(
    raw_path: &str,
    runtime_id: &str,
    edits: bool,
    resolved_dir: Option<&Path>,
) -> Result<(String, Value), String> {
    let project =
        std::fs::canonicalize(raw_path).map_err(|_| "Choose an existing project folder.")?;
    if !project.is_dir() {
        return Err("Choose a folder, not a file.".into());
    }
    if let Some(dir) = resolved_dir
        && (dir.starts_with(&project) || project.starts_with(dir))
    {
        return Err("Choose a project outside mcp2mcp's private application folder.".into());
    }
    let runtime = runtime_executable(runtime_id).unwrap_or_else(|_| {
        let bin = SUPPORTED_AGENTS
            .iter()
            .find(|(id, _, _)| *id == runtime_id)
            .map(|(_, _, b)| *b)
            .unwrap_or(runtime_id);
        PathBuf::from(bin)
    });
    if edits {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(|_| "Install Git to enable project editing.")?;
        if !out.status.success() {
            return Err(
                "Editing needs a Git repository. Choose one, or switch off editing.".into(),
            );
        }
        let root = std::fs::canonicalize(String::from_utf8_lossy(&out.stdout).trim())
            .map_err(|e| e.to_string())?;
        if root != project {
            return Err("For editing, choose the root folder of the Git repository.".into());
        }
    }
    let alias = project
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "project".into());
    let cfg = json!({
        "path": project,
        "runtime": runtime_id,
        "executable": runtime,
        "model": null,
        "writable": edits,
        "terminal_enabled": true,
        "approvals": true,
        "capabilities": []
    });
    Ok((alias, cfg))
}

#[tauri::command]
pub async fn add_project(input: AddProjectInput) -> Result<Value, String> {
    let (alias, config) = resolve_project_entry(&input.path, &input.runtime, input.edits, None)?;
    Ok(json!({ "alias": alias, "config": config }))
}

#[tauri::command]
pub async fn quick_setup(input: SetupInput, state: State<'_, Connection>) -> Result<Value, String> {
    let name = input.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err("Give this computer a name (1–80 characters).".into());
    }
    let dir_str = if input.path.trim().is_empty() {
        let default_dir = if cfg!(target_os = "macos") {
            home()?.join("Library/Application Support/dev.agentfabric.desktop/device")
        } else {
            home()?.join(".local/share/dev.agentfabric.desktop/device")
        };
        default_dir.to_string_lossy().into_owned()
    } else {
        input.path.clone()
    };
    let dir = PathBuf::from(&dir_str);
    // Keep private state outside the code a remote worker can edit.
    let resolved_dir = if dir.exists() {
        std::fs::canonicalize(&dir).map_err(|e| e.to_string())?
    } else {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::canonicalize(&dir).map_err(|e| e.to_string())?
    };
    let project_entry = if !input.project.trim().is_empty() {
        let (_, cfg) = resolve_project_entry(
            &input.project,
            &input.runtime,
            input.edits,
            Some(&resolved_dir),
        )?;
        Some(cfg)
    } else {
        None
    };
    if !dir.join("config.toml").exists() {
        super::initialize(
            dir_str.clone(),
            name.into(),
            7800,
            input.binary.clone(),
            state.clone(),
        )
        .await?;
    }
    start(dir_str.clone(), input.binary.clone(), state.clone()).await?;
    let mut config = request(
        dir.clone(),
        json!({"op":"fabric","action":"config_get","args":{}}),
    )
    .await?;
    config["name"] = json!(name);
    config["auto_network"] = json!(true);
    config["transport"] = json!("a2a");
    config["mdns"] = json!(false);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    drop(listener);
    config["listen"] = json!([format!("/ip4/127.0.0.1/tcp/{port}")]);
    config["mdns"] = json!(config["transport"] != "a2a");
    if let Some(proj_cfg) = project_entry {
        config["projects"] = json!({"project": proj_cfg});
    } else if !config["projects"].is_object() {
        config["projects"] = json!({});
    }
    request(
        dir,
        json!({"op":"fabric","action":"config_set","args":config}),
    )
    .await?;
    let status = restart_device(input.binary, state).await?;
    Ok(json!({
        "path": dir_str,
        "status": status,
        "name": status["name"],
        "peer_id": status["peer_id"],
    }))
}
#[tauri::command]
pub async fn restart_device(binary: String, state: State<'_, Connection>) -> Result<Value, String> {
    let dir = directory(&state)?;
    request(
        dir.clone(),
        json!({"op":"fabric","action":"daemon_stop","args":{}}),
    )
    .await?;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if request(dir.clone(), json!({"op":"status"})).await.is_err() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            return start(dir.to_string_lossy().into_owned(), binary, state).await;
        }
    }
    Err("The connection service is still stopping. Try opening the app again.".into())
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Invite {
    version: u8,
    name: String,
    id: String,
    addresses: Vec<String>,
    expires: u64,
    #[serde(default)]
    a2a: Option<Value>,
}
fn decode(code: &str) -> Result<Invite, String> {
    let code = code.trim();
    if code.len() > 16384 {
        return Err("Connection code is too long.".into());
    }
    let raw = URL_SAFE_NO_PAD
        .decode(
            code.strip_prefix("FABRIC2-")
                .or_else(|| code.strip_prefix("FABRIC1-"))
                .ok_or("Paste the full code starting with FABRIC2-.")?,
        )
        .map_err(|_| "Connection code is incomplete.")?;
    let invite: Invite = serde_json::from_slice(&raw).map_err(|_| "Connection code is invalid.")?;
    if ![1, 2].contains(&invite.version) || invite.expires <= now() {
        return Err("This code has expired. Copy a new code from the other computer.".into());
    }
    if invite.name.trim().is_empty()
        || invite.name.len() > 80
        || invite.id.len() > 128
        || invite.addresses.is_empty()
        || invite.addresses.len() > 64
    {
        return Err("Connection code has invalid device details.".into());
    }
    if invite
        .addresses
        .iter()
        .any(|a| a.len() > 512 || !a.starts_with("/ip4/") && !a.starts_with("/ip6/"))
    {
        return Err("Connection code has an unsupported address.".into());
    }
    if invite.version == 2
        && !invite
            .a2a
            .as_ref()
            .is_some_and(|a| a["certificate"].is_string() && a["urls"].is_array())
    {
        return Err("Missing A2A certificate or address.".into());
    }
    Ok(invite)
}
fn pairing_addresses(status: &Value) -> Result<Vec<String>, String> {
    let addresses: Vec<String> = status["listen"]
        .as_array()
        .ok_or("No network addresses yet. Try again in a moment.")?
        .iter()
        .filter_map(Value::as_str)
        .filter(|a| {
            (a.starts_with("/ip4/") || a.starts_with("/ip6/"))
                && !a.starts_with("/ip4/127.")
                && !a.starts_with("/ip4/0.")
                && !a.starts_with("/ip6/::/")
                && !a.starts_with("/ip6/::1/")
                && !a.starts_with("/ip6/fe80:")
        })
        .take(64)
        .map(str::to_owned)
        .collect();
    if addresses.is_empty() {
        let local_only = status["listen"].as_array().is_some_and(|listeners| {
            !listeners.is_empty()
                && listeners.iter().all(|a| {
                    a.as_str()
                        .is_some_and(|a| a.starts_with("/ip4/127.") || a.starts_with("/ip6/::1/"))
                })
        });
        return Err(if local_only {
            "This device is using a local-only connection. Its listen addresses must be changed to a Wi-Fi or Tailscale address in Settings before it can pair."
        } else {
            "No Wi-Fi or Tailscale listener is ready. Check your network connection, then click New code."
        }.into());
    }
    Ok(addresses)
}
#[tauri::command]
pub async fn pairing_code(state: State<'_, Connection>) -> Result<String, String> {
    let status = request(directory(&state)?, json!({"op":"status"})).await?;
    let addresses = pairing_addresses(&status)?;
    let invite = Invite {
        version: if status["transport"] == "a2a" { 2 } else { 1 },
        a2a: status.get("a2a").filter(|v| !v.is_null()).cloned(),
        name: status["name"].as_str().unwrap_or("Computer").into(),
        id: status["peer_id"]
            .as_str()
            .ok_or("Missing device identity")?
            .into(),
        addresses,
        expires: now() + 86400,
    };
    Ok(format!(
        "FABRIC{}-{}",
        invite.version,
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&invite).map_err(|e| e.to_string())?)
    ))
}
#[tauri::command]
pub fn pairing_preview(code: String) -> Result<Value, String> {
    serde_json::to_value(decode(&code)?).map_err(|e| e.to_string())
}
#[tauri::command]
pub async fn pairing_accept(
    code: String,
    projects: Vec<String>,
    binary: String,
    state: State<'_, Connection>,
) -> Result<Value, String> {
    let invite = decode(&code)?;
    let dir = directory(&state)?;
    let mut config = request(
        dir.clone(),
        json!({"op":"fabric","action":"config_get","args":{}}),
    )
    .await?;
    if (config["transport"] == "a2a") != (invite.version == 2) {
        return Err("Switch both computers to A2A in Settings, then exchange new codes.".into());
    }
    for p in &projects {
        if config["projects"].get(p).is_none() {
            return Err("That project is no longer available.".into());
        }
    }
    if config["peers"].is_null() {
        config["peers"] = json!([]);
    }
    let peers = config["peers"]
        .as_array_mut()
        .ok_or("Invalid saved device list")?;
    if peers
        .iter()
        .any(|p| p["name"] == invite.name && p["id"] != invite.id)
    {
        return Err("Another device has this name. Rename it before pairing.".into());
    }
    if let Some(peer) = peers.iter_mut().find(|p| p["id"] == invite.id) {
        // Refresh addresses without silently replacing existing grants.
        peer["addresses"] = json!(invite.addresses);
        peer["a2a"] = json!(invite.a2a);
        peer["name"] = json!(invite.name);
        peer["allow_projects"] = json!(projects);
    } else {
        peers.push(json!({"name":invite.name,"id":invite.id,"a2a":invite.a2a,"addresses":invite.addresses,"allow_projects":projects,"allow_approvals":false}));
    }
    request(
        dir,
        json!({"op":"fabric","action":"config_set","args":config}),
    )
    .await?;
    restart_device(binary, state).await
}

fn opencode_config() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("OPENCODE_CONFIG") {
        return Ok(PathBuf::from(p));
    }
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or(home()?.join(".config"))
        .join("opencode");
    let jsonc = root.join("opencode.jsonc");
    Ok(if jsonc.exists() {
        jsonc
    } else {
        root.join("opencode.json")
    })
}
fn merge_opencode(original: &str, entry: &Value) -> Result<String, String> {
    let mut config: Value = if original.trim().is_empty() {
        json!({})
    } else {
        json5::from_str(original).map_err(|e| format!("Cannot read OpenCode settings: {e}"))?
    };
    if !config.is_object() {
        return Err("OpenCode settings must be a JSON object.".into());
    }
    if config.get("mcp").is_none() {
        config["mcp"] = json!({});
    }
    let mcp = config["mcp"]
        .as_object_mut()
        .ok_or("OpenCode mcp settings must be an object.")?;
    if let Some(existing) = mcp.get("agent-fabric")
        && existing != entry
    {
        return Err("An agent-fabric connection already exists with different settings. Remove or rename it in your agent first.".into());
    }
    mcp.insert("agent-fabric".into(), entry.clone());
    serde_json::to_string_pretty(&config).map_err(|e| e.to_string())
}
fn private_replace(path: &Path, original: Option<&str>, content: &str) -> Result<(), String> {
    use std::io::Write;
    let parent = path.parent().ok_or("Invalid settings path")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(format!(".fabric-{suffix}.tmp"));
    let write = |p: &Path, text: &str| -> Result<(), String> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(p).map_err(|e| e.to_string())?;
        f.write_all(text.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| e.to_string())
    };
    if let Some(old) = original {
        write(&path.with_extension(format!("fabric-backup-{suffix}")), old)?;
        if std::fs::read_to_string(path).map_err(|e| e.to_string())? != old {
            return Err("Settings changed while connecting. Please try again.".into());
        }
    } else if path.exists() {
        return Err("Settings were created while connecting. Please try again.".into());
    }
    write(&temp, content)?;
    std::fs::rename(&temp, path).map_err(|e| e.to_string())
}
fn merge_mcp_servers(original: &str, entry: &Value) -> Result<String, String> {
    let mut config: Value = if original.trim().is_empty() {
        json!({})
    } else {
        json5::from_str(original).map_err(|e| format!("Cannot read agent settings: {e}"))?
    };
    if !config.is_object() {
        return Err("Agent settings must be a JSON object.".into());
    }
    if config.get("mcpServers").is_none() {
        config["mcpServers"] = json!({});
    }
    let servers = config["mcpServers"]
        .as_object_mut()
        .ok_or("mcpServers must be an object.")?;
    servers.insert("agent-fabric".into(), entry.clone());
    serde_json::to_string_pretty(&config).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn register_agent(
    runtime: String,
    binary: String,
    state: State<'_, Connection>,
) -> Result<Value, String> {
    let dir = directory(&state)?;
    let exe = executable(binary)?;
    let runtime_exe = runtime_executable(&runtime).ok();
    match runtime.as_str() {
        "codex" => {
            let runtime_exe = runtime_exe.ok_or("Codex executable not found.")?;
            let current = tokio::process::Command::new(&runtime_exe)
                .args(["mcp", "get", "agent-fabric", "--json"])
                .output()
                .await
                .map_err(|e| e.to_string())?;
            if current.status.success() {
                let old: Value =
                    serde_json::from_slice(&current.stdout).map_err(|e| e.to_string())?;
                if old["transport"]["command"] == json!(exe)
                    && old["transport"]["args"] == json!(["--data-dir", dir, "mcp"])
                    && old["enabled"] != false
                {
                    return Ok(json!({"connected":true}));
                }
                return Err("An agent-fabric connection already exists with different settings. Remove or rename it in Codex first.".into());
            }
            let out = tokio::process::Command::new(runtime_exe)
                .args(["mcp", "add", "agent-fabric", "--"])
                .arg(exe)
                .arg("--data-dir")
                .arg(dir)
                .arg("mcp")
                .output()
                .await
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).into_owned());
            }
        }
        "opencode" => {
            let path = opencode_config()?;
            let original = match std::fs::read_to_string(&path) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.to_string()),
            };
            let merged = merge_opencode(
                original.as_deref().unwrap_or(""),
                &json!({"type":"local","command":[exe,"--data-dir",dir,"mcp"],"enabled":true}),
            )?;
            private_replace(&path, original.as_deref(), &merged)?;
        }
        "claude" | "cursor" | "gemini" | "windsurf" => {
            let h = home()?;
            let path = match runtime.as_str() {
                "claude" => h.join(".claude.json"),
                "cursor" => h.join(".cursor/mcp.json"),
                "gemini" => h.join(".gemini/settings.json"),
                _ => h.join(".codeium/windsurf/mcp_config.json"),
            };
            let original = match std::fs::read_to_string(&path) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.to_string()),
            };
            let merged = merge_mcp_servers(
                original.as_deref().unwrap_or(""),
                &json!({"command":exe,"args":["--data-dir",dir,"mcp"]}),
            )?;
            private_replace(&path, original.as_deref(), &merged)?;
        }
        _ => {}
    }
    Ok(json!({"connected":true}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pairing_distinguishes_local_only_from_missing_network() {
        let error = pairing_addresses(
            &json!({"listen":["/ip4/127.0.0.1/tcp/62256/p2p/test", "/ip6/::1/udp/1234/quic-v1"]}),
        )
        .unwrap_err();
        assert!(error.contains("local-only"));
        assert!(
            !pairing_addresses(&json!({"listen":[]}))
                .unwrap_err()
                .contains("local-only")
        );
        let addresses = pairing_addresses(&json!({"listen":["/ip4/127.0.0.1/tcp/7800", "/ip4/192.168.68.107/tcp/7800", "/ip4/100.64.1.2/tcp/7800"]})).unwrap();
        assert_eq!(addresses.len(), 2);
        assert!(addresses.iter().all(|a| !a.contains("127.0.0.1")));
    }
    #[test]
    fn invites_reject_truncation_expiry_and_unknown_fields() {
        let mut v = json!({"version":1,"name":"Linux","id":"peer","addresses":["/ip4/100.100.1.2/tcp/7800"],"expires":now()+100});
        let code = |v: &Value| {
            format!(
                "FABRIC1-{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap())
            )
        };
        assert_eq!(decode(&code(&v)).unwrap().name, "Linux");
        assert!(decode("FABRIC1-invalid").is_err());
        v["expires"] = json!(0);
        assert!(decode(&code(&v)).is_err());
        v["expires"] = json!(now() + 100);
        v["command"] = json!("bad");
        assert!(decode(&code(&v)).is_err());
    }
    #[test]
    fn settings_preserve_values_and_reject_conflicts() {
        let entry = json!({"type":"local","command":["/app/fabric","mcp"],"enabled":true});
        let old =
            "{ // user's comment\n model: 'provider/model', mcp: {existing: {enabled: true}}, }";
        let merged = merge_opencode(old, &entry).unwrap();
        let v: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(v["model"], "provider/model");
        assert_eq!(v["mcp"]["existing"]["enabled"], true);
        assert!(merge_opencode(&merged, &entry).is_ok());
        assert!(merge_opencode(&merged, &json!({"enabled":false})).is_err());
        assert!(merge_opencode("[]", &entry).is_err());
    }
    #[tokio::test]
    #[ignore = "starts real daemons; requires FABRIC_TEST_BINARY and an installed Codex"]
    async fn onboarding_pairs_real_daemons_and_reconnects() {
        let binary = std::env::var("FABRIC_TEST_BINARY").expect("set FABRIC_TEST_BINARY");
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let apps = [tauri::test::mock_app(), tauri::test::mock_app()];
        let dirs = [root.path().join("a"), root.path().join("b")];
        struct Stop(Vec<PathBuf>, String);
        impl Drop for Stop {
            fn drop(&mut self) {
                for dir in &self.0 {
                    let _ = std::process::Command::new(&self.1)
                        .arg("--data-dir")
                        .arg(dir)
                        .args(["fabric", "daemon_stop", "{}", "--human"])
                        .output();
                }
            }
        }
        let _stop = Stop(dirs.to_vec(), binary.clone());
        for (i, app) in apps.iter().enumerate() {
            app.manage(Connection::default());
            let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = socket.local_addr().unwrap().port();
            drop(socket);
            super::super::initialize(
                dirs[i].to_string_lossy().into(),
                format!("PC-{i}"),
                port,
                binary.clone(),
                app.state(),
            )
            .await
            .unwrap();
            quick_setup(
                SetupInput {
                    path: dirs[i].to_string_lossy().into(),
                    binary: binary.clone(),
                    name: format!("PC-{i}"),
                    project: project.to_string_lossy().into(),
                    runtime: "codex".into(),
                    edits: false,
                },
                app.state(),
            )
            .await
            .unwrap();
        }
        let a = pairing_code(apps[0].state()).await.unwrap();
        let b = pairing_code(apps[1].state()).await.unwrap();
        assert!(!decode(&a).unwrap().addresses.is_empty());
        // One-sided approval never grants the opposite peer silently.
        pairing_accept(b, vec!["project".into()], binary.clone(), apps[0].state())
            .await
            .unwrap();
        assert!(
            request(dirs[1].clone(), json!({"op":"peers"}))
                .await
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty()
        );
        pairing_accept(a, vec!["project".into()], binary.clone(), apps[1].state())
            .await
            .unwrap();
        let mut connected = false;
        for _ in 0..120 {
            let peers = request(dirs[0].clone(), json!({"op":"peers"}))
                .await
                .unwrap();
            if peers[0]["connected"] == true {
                connected = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert!(connected, "paired devices must connect");
        let before = request(dirs[0].clone(), json!({"op":"status"}))
            .await
            .unwrap();
        restart_device(binary.clone(), apps[0].state())
            .await
            .unwrap();
        let after = start(dirs[0].to_string_lossy().into(), binary, apps[0].state())
            .await
            .unwrap();
        assert_eq!(before["peer_id"], after["peer_id"]);
        let config = request(
            dirs[0].clone(),
            json!({"op":"fabric","action":"config_get","args":{}}),
        )
        .await
        .unwrap();
        assert_eq!(config["projects"]["project"]["writable"], false);
        assert_eq!(config["peers"][0]["allow_approvals"], false);
    }
}
