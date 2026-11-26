//! macOS setup inspection; no agent model requests or credential reads.
use super::{Connection, directory, executable, request};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tauri::State;

async fn output(path: &str, args: &[&str]) -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new(path)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout[..out.stdout.len().min(32768)])
        .trim()
        .to_owned();
    Some(if s.is_empty() { "installed".into() } else { s })
}

fn agent_configured(id: &str, exe: Option<&Path>) -> bool {
    if let Ok(override_val) = std::env::var("FABRIC_TEST_AGENT_CONFIGURED") {
        return matches!(override_val.as_str(), "1" | "true" | "yes");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match id {
        "codex" => {
            if std::env::var("OPENAI_API_KEY").is_ok_and(|v| !v.trim().is_empty()) {
                return true;
            }
            let codex_home = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|h| h.join(".codex")));
            if let Some(ch) = codex_home
                && (ch.join("auth.json").is_file()
                    || ch.join("config.toml").is_file()
                    || ch.join("config.json").is_file())
            {
                return true;
            }
        }
        "claude" => {
            if std::env::var("ANTHROPIC_API_KEY").is_ok_and(|v| !v.trim().is_empty()) {
                return true;
            }
            if let Some(h) = &home
                && (h.join(".claude.json").is_file() || h.join(".claude").is_dir())
            {
                return true;
            }
        }
        "opencode" => {
            if std::env::var_os("OPENCODE_CONFIG").is_some_and(|p| PathBuf::from(p).is_file()) {
                return true;
            }
            for key in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"] {
                if std::env::var(key).is_ok_and(|v| !v.trim().is_empty()) {
                    return true;
                }
            }
            if let Some(h) = &home {
                let cfg_root = std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| h.join(".config"))
                    .join("opencode");
                let data_root = std::env::var_os("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| h.join(".local/share"))
                    .join("opencode");
                if cfg_root.join("opencode.json").is_file()
                    || cfg_root.join("opencode.jsonc").is_file()
                    || data_root.join("auth.json").is_file()
                {
                    return true;
                }
            }
        }
        "cursor" => {
            if let Some(h) = &home
                && (h.join(".cursor").is_dir() || Path::new("/Applications/Cursor.app").exists())
            {
                return true;
            }
        }
        "gemini" => {
            if std::env::var("GEMINI_API_KEY").is_ok_and(|v| !v.trim().is_empty()) {
                return true;
            }
            if let Some(h) = &home
                && h.join(".gemini").is_dir()
            {
                return true;
            }
        }
        "windsurf" => {
            if let Some(h) = &home
                && (h.join(".codeium").is_dir() || Path::new("/Applications/Windsurf.app").exists())
            {
                return true;
            }
        }
        _ => {
            if exe.is_some() {
                return true;
            }
        }
    }
    if let Some(p) = exe
        && let Ok(bytes) = std::fs::read(p)
        && bytes.len() < 65536
        && bytes.starts_with(b"#!")
    {
        return true;
    }
    false
}

pub fn select_free_port(preferred: u16) -> u16 {
    if preferred > 0
        && let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", preferred))
        && let Ok(addr) = listener.local_addr()
    {
        return addr.port();
    }
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(7800)
}

pub async fn inspect() -> Value {
    let name = if cfg!(target_os = "macos") {
        output("/usr/sbin/scutil", &["--get", "ComputerName"]).await
    } else {
        std::env::var("HOSTNAME").ok()
    }
    .unwrap_or_else(|| "My computer".into());
    let mut runtimes = Vec::new();
    for &(id, label, _) in crate::setup::SUPPORTED_AGENTS {
        let path = crate::setup::runtime_executable(id).ok();
        let installed = path.is_some();
        let version = if let Some(p) = &path {
            output(&p.to_string_lossy(), &["--version"]).await
        } else {
            None
        };
        let configured = installed && agent_configured(id, path.as_deref());
        let ready = installed && (version.is_some() || configured);
        let status = if ready {
            "ready"
        } else if installed && !configured {
            "sign_in_required"
        } else if installed {
            "detected"
        } else {
            "unavailable"
        };
        let account_status = if configured {
            "configured"
        } else if installed {
            "sign_in_required"
        } else {
            "not_checked"
        };
        runtimes.push(json!({
            "id": id,
            "name": label,
            "available": installed,
            "installed": installed,
            "configured": configured,
            "ready": ready,
            "executable": path,
            "version": version,
            "status": status,
            "account_status": account_status,
        }));
    }
    let mut tailscale = json!({"installed":false,"connected":false});
    for binary in [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "tailscale",
    ] {
        if let Some(s) = output(binary, &["status", "--json"]).await
            && let Ok(v) = serde_json::from_str::<Value>(&s)
        {
            tailscale = json!({"installed":true,"connected":v["BackendState"]=="Running","addresses":v["TailscaleIPs"]});
            break;
        }
    }
    json!({"name":name,"runtimes":runtimes,"tailscale":tailscale,"free_port":select_free_port(7800)})
}
#[tauri::command]
pub async fn connection_check(state: State<'_, Connection>) -> Result<Value, String> {
    let dir = directory(&state)?;
    let status = request(dir.clone(), json!({"op":"status"})).await?;
    let peers = request(dir.clone(), json!({"op":"peers"})).await?;
    let c = request(
        dir.clone(),
        json!({"op":"fabric","action":"config_get","args":{}}),
    )
    .await?;
    let pairing = request(
        dir.clone(),
        json!({"op":"fabric","action":"pairing_list","args":{}}),
    )
    .await
    .ok();
    let local = inspect().await;
    Ok(
        json!({"service":true,"version":status["version"],"identity":status["peer_id"],"automatic":status["automatic"],"interfaces":status["interfaces"],"previous_setup_found":dir.join("config.toml").is_file(),"projects":c["projects"].as_object().map(|p|p.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),"agents":local["runtimes"],"tailscale":local["tailscale"],"peers":peers,"readiness":pairing.as_ref().and_then(|p|p.get("readiness")).cloned(),"note":"Agent accounts and model execution are checked when work starts."}),
    )
}
#[tauri::command]
pub async fn automatic_connection(
    binary: String,
    state: State<'_, Connection>,
) -> Result<Value, String> {
    let dir = directory(&state)?;
    let status = request(dir.clone(), json!({"op":"status"})).await?;
    if status["running"] != 0 || status["terminals_running"] != 0 {
        return Err("Finish active work before changing the connection.".into());
    }
    let mut c = request(
        dir.clone(),
        json!({"op":"fabric","action":"config_get","args":{}}),
    )
    .await?;
    c["transport"] = json!("a2a");
    c["auto_network"] = json!(true);
    c["relays"] = json!([]);
    c["serve_relay"] = json!(false);
    c["mdns"] = json!(false);
    // Select one service port once; the daemon discovers concrete interfaces.
    let port = select_free_port(7800);
    c["listen"] = json!([format!("/ip4/127.0.0.1/tcp/{port}")]);
    request(dir, json!({"op":"fabric","action":"config_set","args":c})).await?;
    crate::setup::restart_device(binary, state).await
}
#[tauri::command]
pub async fn login_start(
    enabled: bool,
    binary: String,
    state: State<'_, Connection>,
) -> Result<Value, String> {
    if !cfg!(target_os = "macos") {
        return Err("Login startup is currently available on macOS.".into());
    }
    let dir = directory(&state)?;
    let exe = executable(binary)?;
    if exe.to_string_lossy().starts_with("/Volumes/") {
        return Err("Move mcp2mcp into Applications before enabling login startup.".into());
    }
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("Home directory unavailable")?);
    let root = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let path = root.join("dev.agentfabric.service.plist");
    if !enabled {
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        return Ok(json!({"enabled":false}));
    }
    let xml = |v: &str| {
        v.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    };
    let content = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\"><plist version=\"1.0\"><dict><key>Label</key><string>dev.agentfabric.service</string><key>ProgramArguments</key><array><string>{}</string><string>--data-dir</string><string>{}</string><string>serve</string></array><key>RunAtLoad</key><true/><key>ProcessType</key><string>Background</string><key>StandardOutPath</key><string>{}</string><key>StandardErrorPath</key><string>{}</string></dict></plist>",
        xml(&exe.to_string_lossy()),
        xml(&dir.to_string_lossy()),
        xml(&dir.join("service.log").to_string_lossy()),
        xml(&dir.join("service.log").to_string_lossy())
    );
    std::fs::write(&path, content).map_err(|e| e.to_string())?;
    Ok(json!({"enabled":true,"takes_effect":"next_login"}))
}
