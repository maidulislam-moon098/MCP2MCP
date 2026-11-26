//! Optional terminal-only onboarding and environment inspection.
//! Explicit prompts before configuration changes; no paid model calls.
use crate::{
    config, daemon,
    model::{Command, now},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub const SAMPLE_TASK_OBJECTIVE: &str =
    "Report your operating system and the name of the allowed project.";

pub fn default_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/dev.agentfabric.desktop")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or(home.join(".local/share"))
            .join("dev.agentfabric.desktop")
    };
    if base.join("config.toml").exists() {
        base
    } else {
        base.join("device")
    }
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

fn ask(label: &str, default: &str) -> Result<String> {
    print!("{label} [{}]: ", default);
    io::stdout().flush()?;
    let mut s = String::new();
    ensure!(io::stdin().read_line(&mut s)? > 0, "Setup cancelled");
    let s = s.trim();
    Ok(if s.is_empty() {
        default.into()
    } else {
        s.into()
    })
}

pub fn find(name: &str) -> Option<PathBuf> {
    let mut paths =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        paths.extend([
            home.join(".local/bin"),
            home.join(".opencode/bin"),
            home.join(".npm-global/bin"),
        ]);
    }
    paths.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/Applications/Codex.app/Contents/Resources"),
        PathBuf::from("/Applications/ChatGPT.app/Contents/Resources"),
    ]);
    paths
        .into_iter()
        .map(|p| p.join(name))
        .find(|p| p.is_file())
}

fn check_version(exe: &Path) -> Option<String> {
    let out = std::process::Command::new(exe)
        .arg("--version")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout[..out.stdout.len().min(4096)])
        .trim()
        .to_owned();
    Some(if s.is_empty() { "installed".into() } else { s })
}

fn is_agent_configured(id: &str, exe: Option<&Path>, dir: Option<&Path>) -> bool {
    if let Ok(override_val) = std::env::var("FABRIC_TEST_AGENT_CONFIGURED") {
        return matches!(override_val.as_str(), "1" | "true" | "yes");
    }
    if let Some(d) = dir
        && let Ok((c, _)) = config::load(d)
        && c.projects.values().any(|p| p.runtime.as_str() == id)
    {
        return true;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if id == "codex" {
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
    } else if id == "opencode" {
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
    if let Some(p) = exe
        && let Ok(bytes) = std::fs::read(p)
        && bytes.len() < 65536
        && bytes.starts_with(b"#!")
    {
        return true;
    }
    false
}

pub fn inspect_agent(id: &str, dir: Option<&Path>) -> Value {
    let path = find(id);
    let installed = path.is_some();
    let version = path.as_deref().and_then(check_version);
    let configured = installed && is_agent_configured(id, path.as_deref(), dir);
    let ready = installed && version.is_some() && configured;
    let status = if ready {
        "ready"
    } else if installed && version.is_some() && !configured {
        "sign_in_required"
    } else if installed {
        "needs_attention"
    } else {
        "unavailable"
    };
    let account_status = if configured {
        "configured"
    } else if installed {
        "sign_in_required"
    } else {
        "not_installed"
    };
    json!({
        "id": id,
        "available": installed,
        "installed": installed,
        "configured": configured,
        "ready": ready,
        "executable": path,
        "version": version,
        "status": status,
        "account_status": account_status,
    })
}

pub fn inspect_environment(dir: Option<&Path>) -> Value {
    let previous_setup_found = dir.is_some_and(|d| d.join("config.toml").is_file());
    let runtimes = vec![inspect_agent("codex", dir), inspect_agent("opencode", dir)];
    let ts_peers = crate::discovery::tailscale_peers();
    let interfaces = crate::discovery::interfaces();
    let tailscale_ip = interfaces
        .iter()
        .find(|i| i.kind == "tailscale")
        .map(|i| i.ip.to_string());
    let tailscale = json!({
        "installed": tailscale_ip.is_some() || !ts_peers.is_empty(),
        "connected": tailscale_ip.is_some() || !ts_peers.is_empty(),
        "peers_online": ts_peers.len(),
    });
    json!({
        "previous_setup_found": previous_setup_found,
        "free_port": select_free_port(7800),
        "runtimes": runtimes,
        "interfaces": interfaces,
        "tailscale": tailscale,
    })
}

pub fn readiness_checklist(dir: Option<&Path>, c: &config::Config) -> Value {
    let device_identity_verified = c
        .peers
        .iter()
        .any(|p| p.a2a.as_ref().is_some_and(|ep| ep.validate().is_ok()));
    let encrypted_connection_established =
        c.transport == crate::model::Transport::A2a && device_identity_verified;
    let env = inspect_environment(dir);
    let remote_agent_detected = !c.projects.is_empty()
        || env["runtimes"]
            .as_array()
            .is_some_and(|rs| rs.iter().any(|r| r["installed"] == true));
    let selected_project_available =
        !c.projects.is_empty() && c.projects.values().all(|p| p.path.is_dir());
    let required_permissions_configured = !c.projects.is_empty() && !c.peers.is_empty();
    let ready_to_collaborate = device_identity_verified
        && encrypted_connection_established
        && remote_agent_detected
        && selected_project_available
        && required_permissions_configured;
    json!({
        "device_identity_verified": device_identity_verified,
        "encrypted_connection_established": encrypted_connection_established,
        "remote_agent_detected": remote_agent_detected,
        "selected_project_available": selected_project_available,
        "required_permissions_configured": required_permissions_configured,
        "ready_to_collaborate": ready_to_collaborate,
        "sample_task_objective": SAMPLE_TASK_OBJECTIVE,
    })
}

async fn human(dir: &Path, action: &str, args: Value) -> Result<Value> {
    let token = config::ensure_token(dir, "human.token")?;
    daemon::call(
        dir,
        Some(&token),
        &Command::Fabric {
            action: action.into(),
            args,
        },
    )
    .await
}
async fn start(dir: &Path) -> Result<Value> {
    if let Ok(v) = daemon::call(dir, None, &Command::Status).await {
        if v["version"] == env!("CARGO_PKG_VERSION") {
            return Ok(v);
        }
        ensure!(
            v["running"] == 0 && v["terminals_running"].as_u64().unwrap_or(0) == 0,
            "Finish active work before updating the connection service"
        );
        human(dir, "daemon_stop", json!({})).await?;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if daemon::call(dir, None, &Command::Status).await.is_err() {
                break;
            }
        }
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("service.log"))?;
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .arg("--data-dir")
        .arg(dir)
        .arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        ensure!(
            child.try_wait()?.is_none(),
            "Connection service failed; inspect service.log"
        );
        if let Ok(v) = daemon::call(dir, None, &Command::Status).await {
            return Ok(v);
        }
    }
    bail!("Connection service did not become ready")
}
async fn restart(dir: &Path) -> Result<Value> {
    let v = daemon::call(dir, None, &Command::Status).await?;
    ensure!(
        v["running"].as_u64().unwrap_or(1) == 0
            && v["terminals_running"].as_u64().unwrap_or(0) == 0,
        "Finish active sessions before changing setup"
    );
    human(dir, "daemon_stop", json!({})).await?;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if daemon::call(dir, None, &Command::Status).await.is_err() {
            break;
        }
    }
    start(dir).await
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invite {
    version: u8,
    name: String,
    id: String,
    addresses: Vec<String>,
    expires: i64,
    #[serde(default)]
    a2a: Option<crate::a2a::PeerEndpoint>,
}
fn decode(code: &str) -> Result<Invite> {
    ensure!(code.len() <= 16384, "Pairing code too large");
    let v: Invite = serde_json::from_slice(
        &URL_SAFE_NO_PAD.decode(
            code.trim()
                .strip_prefix("FABRIC2-")
                .or_else(|| code.trim().strip_prefix("FABRIC1-"))
                .context("Paste the complete FABRIC2- code")?,
        )?,
    )?;
    ensure!(
        [1, 2].contains(&v.version) && v.expires > now(),
        "Pairing code expired"
    );
    ensure!(
        !v.name.trim().is_empty()
            && v.name.len() <= 80
            && !v.addresses.is_empty()
            && v.addresses.len() <= 64,
        "Invalid device details"
    );
    if v.version == 2 {
        v.a2a.as_ref().context("Missing A2A identity")?.validate()?;
    }
    let _: libp2p_identity::PeerId = v.id.parse()?;
    for a in &v.addresses {
        config::validate_multiaddr(a)?;
    }
    Ok(v)
}
pub async fn pair(dir: &Path) -> Result<()> {
    let state = start(dir).await?;
    if state["pairing_available"] == true
        && let Ok(inv) = human(dir, "pairing_invite", json!({})).await
    {
        if let Some(short) = inv["short_code"].as_str() {
            println!(
                "\nShort pairing code (valid 10 minutes): {short}\nFull invitation: {}\n",
                inv["code"].as_str().unwrap_or("")
            );
        }
        let code = ask(
            "Paste the other computer’s code or peer ID (Enter to do this later)",
            "",
        )?;
        if code.is_empty() {
            return Ok(());
        }
        if code.starts_with("FABRIC3-") || code.contains('#') || code.len() <= 16 {
            let args = if code.starts_with("FABRIC3-") {
                json!({"code": code})
            } else {
                json!({"short_code": code})
            };
            let connected = human(dir, "pairing_connect", args).await?;
            println!(
                "Pairing request {} started. Confirm the 3-word verification phrase on both computers.",
                connected["id"].as_str().unwrap_or("")
            );
            return Ok(());
        }
    }
    let addresses: Vec<_> = state["listen"]
        .as_array()
        .context("Missing listener addresses")?
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| {
            !s.starts_with("/ip4/127.")
                && !s.starts_with("/ip6/::1/")
                && !s.starts_with("/ip6/fe80:")
        })
        .map(str::to_owned)
        .collect();
    ensure!(
        !addresses.is_empty(),
        "No network listener is ready. Set a Wi-Fi or Tailscale address during setup, or in Settings."
    );
    let invite = Invite {
        version: if state["transport"] == "a2a" { 2 } else { 1 },
        a2a: serde_json::from_value(state["a2a"].clone()).ok(),
        name: state["name"].as_str().context("Missing name")?.into(),
        id: state["peer_id"]
            .as_str()
            .context("Missing identity")?
            .into(),
        addresses,
        expires: now() + 86400,
    };
    println!(
        "\nCopy this public code to the other computer:\n\nFABRIC{}-{}\n",
        invite.version,
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&invite)?)
    );
    let code = ask(
        "Paste the other computer’s code (Enter to do this later)",
        "",
    )?;
    if code.is_empty() {
        return Ok(());
    }
    let peer = decode(&code)?;
    ensure!(
        peer.version == invite.version,
        "Both computers must use A2A; run fabric upgrade-a2a on the older device"
    );
    ensure!(peer.id != invite.id, "This is your own code");
    let mut c = human(dir, "config_get", json!({})).await?;
    let aliases = c["projects"]
        .as_object()
        .context("No configured projects")?
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    println!(
        "Device: {}\nIdentity: {}\nLocal projects: {}",
        peer.name,
        peer.id,
        aliases.join(", ")
    );
    let selected = ask(
        "Local project to grant",
        aliases.first().map(String::as_str).unwrap_or("project"),
    )?;
    ensure!(aliases.contains(&selected), "Unknown project");
    if ask(
        "Pair this device and allow agent work in that project? y/N",
        "n",
    )?
    .to_lowercase()
        != "y"
    {
        println!("Pairing cancelled.");
        return Ok(());
    }
    if c["peers"].is_null() {
        c["peers"] = json!([]);
    }
    let peers = c["peers"].as_array_mut().context("Invalid peers")?;
    ensure!(
        !peers
            .iter()
            .any(|p| p["name"] == peer.name && p["id"] != peer.id),
        "Another computer already uses this name"
    );
    if let Some(old) = peers.iter_mut().find(|p| p["id"] == peer.id) {
        old["addresses"] = json!(peer.addresses);
        old["a2a"] = json!(peer.a2a);
        old["name"] = json!(peer.name);
        old["allow_projects"] = json!([selected]);
    } else {
        peers.push(json!({"name":peer.name,"id":peer.id,"a2a":peer.a2a,"addresses":peer.addresses,"allow_projects":[selected],"allow_approvals":false}));
    }
    let status = daemon::call(dir, None, &Command::Status).await?;
    ensure!(
        status["running"] == 0 && status["terminals_running"] == 0,
        "Finish active sessions before pairing"
    );
    human(dir, "config_set", c).await?;
    restart(dir).await?;
    println!(
        "Paired here. Repeat on the other computer. Run fabric peers to check the connection."
    );
    Ok(())
}
pub async fn setup(dir: &Path) -> Result<()> {
    if dir.join("config.toml").exists() {
        start(dir).await?;
        println!("This computer is already configured. Existing identity and projects preserved.");
        return pair(dir).await;
    }
    println!("mcp2mcp · terminal setup\nYour accounts stay on this computer.\n");
    let name = ask(
        "Computer name",
        if cfg!(target_os = "macos") {
            "My Mac"
        } else {
            "My Linux PC"
        },
    )?;
    ensure!(!name.is_empty() && name.len() <= 80, "Use 1–80 characters");
    let path = ask(
        "Project folder",
        &std::env::current_dir()?.to_string_lossy(),
    )?;
    let path = std::fs::canonicalize(path)?;
    ensure!(path.is_dir(), "Choose a project folder");
    let runtime = ask(
        "Agent (codex / opencode)",
        if find("codex").is_some() {
            "codex"
        } else {
            "opencode"
        },
    )?;
    ensure!(
        ["codex", "opencode"].contains(&runtime.as_str()),
        "Choose codex or opencode"
    );
    let exe = find(&runtime).context("Install and sign into the selected agent first")?;
    let bind = ask(
        "This computer’s Wi-Fi or Tailscale IPv4 address (or 'auto')",
        "auto",
    )?;
    let (auto_network, ip) = if bind.eq_ignore_ascii_case("auto") {
        (true, std::net::Ipv4Addr::LOCALHOST)
    } else {
        let parsed: std::net::Ipv4Addr = bind.parse()?;
        ensure!(
            !parsed.is_unspecified() && !parsed.is_multicast(),
            "Use one specific interface address"
        );
        (false, parsed)
    };
    let writable = ask("Allow edits in isolated Git worktrees? y/N", "n")?.to_lowercase() == "y";
    if writable {
        let git = std::process::Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["rev-parse", "--show-toplevel"])
            .output()?;
        ensure!(
            git.status.success()
                && std::fs::canonicalize(String::from_utf8_lossy(&git.stdout).trim())? == path,
            "Editing requires the root of a Git repository"
        );
    }
    std::fs::create_dir_all(dir)?;
    let dir = std::fs::canonicalize(dir)?;
    ensure!(
        !dir.starts_with(&path) && !path.starts_with(&dir),
        "The project must be outside private Fabric state"
    );
    let chosen_port = select_free_port(7800);
    config::init(&dir, name, chosen_port)?;
    let (mut c, _) = config::load(&dir)?;
    c.auto_network = auto_network;
    c.listen = vec![format!("/ip4/{ip}/tcp/{chosen_port}")];
    c.mdns = false;
    c.projects.insert(
        "project".into(),
        config::Project {
            path,
            runtime: config::Runtime::from_id(&runtime),
            executable: Some(exe.to_string_lossy().into()),
            model: None,
            writable,
            approvals: true,
            capabilities: vec![],
            terminal_enabled: false,
        },
    );
    config::save(&dir, &c)?;
    start(&dir).await?;
    if ask("Connect Fabric to this agent’s MCP settings? y/N", "y")?.to_lowercase() == "y" {
        register(&dir, &runtime, &exe).await?;
    }
    println!(
        "\nReady. Restart your agent to load the connection. The service keeps running after this setup closes."
    );
    if ip.is_loopback() && !auto_network {
        println!("Local-only mode. Configure a network address before pairing.");
        return Ok(());
    }
    pair(&dir).await
}
async fn register(dir: &Path, runtime: &str, exe: &Path) -> Result<()> {
    let bridge = std::env::current_exe()?;
    if runtime == "codex" {
        let existing = tokio::process::Command::new(exe)
            .args(["mcp", "get", "agent-fabric", "--json"])
            .output()
            .await?;
        if existing.status.success() {
            let v: Value = serde_json::from_slice(&existing.stdout)?;
            ensure!(
                v["transport"]["command"] == json!(bridge)
                    && v["transport"]["args"] == json!(["--data-dir", dir, "mcp"]),
                "A different agent-fabric MCP connection already exists; it was preserved"
            );
            return Ok(());
        }
        let r = tokio::process::Command::new(exe)
            .args(["mcp", "add", "agent-fabric", "--"])
            .arg(bridge)
            .arg("--data-dir")
            .arg(dir)
            .arg("mcp")
            .output()
            .await?;
        ensure!(
            r.status.success(),
            "Agent registration failed: {}",
            String::from_utf8_lossy(&r.stderr)
        );
    } else {
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME unavailable")?);
        let root = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or(home.join(".config"))
            .join("opencode");
        let path = std::env::var_os("OPENCODE_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if root.join("opencode.jsonc").exists() {
                    root.join("opencode.jsonc")
                } else {
                    root.join("opencode.json")
                }
            });
        let old = if path.exists() {
            Some(std::fs::read_to_string(&path)?)
        } else {
            None
        };
        let mut v: Value = if let Some(s) = &old {
            json5::from_str(s)?
        } else {
            json!({})
        };
        ensure!(v.is_object(), "OpenCode settings must be an object");
        if v["mcp"].is_null() {
            v["mcp"] = json!({});
        }
        ensure!(v["mcp"].is_object(), "Invalid MCP settings");
        let entry =
            json!({"type":"local","command":[bridge,"--data-dir",dir,"mcp"],"enabled":true});
        ensure!(
            v["mcp"]["agent-fabric"].is_null() || v["mcp"]["agent-fabric"] == entry,
            "A different agent-fabric connection exists; it was preserved"
        );
        v["mcp"]["agent-fabric"] = entry;
        std::fs::create_dir_all(path.parent().context("Invalid settings path")?)?;
        if let Some(s) = old {
            config::private_write(
                &path.with_extension(format!("fabric-backup-{}", now())),
                s.as_bytes(),
            )?;
            ensure!(
                std::fs::read_to_string(&path)? == s,
                "Settings changed during setup; try again"
            );
        }
        let temp = path.with_extension(format!("fabric-{}.tmp", crate::model::id()));
        config::private_write(&temp, serde_json::to_string_pretty(&v)?.as_bytes())?;
        std::fs::rename(temp, path)?;
    }
    Ok(())
}

/// Explicit migration preserves project grants and task history, but requires
/// exchanging public certificates before the old paired devices can communicate.
pub async fn upgrade_a2a(dir: &Path) -> Result<()> {
    if let Ok(status) = daemon::call(dir, None, &Command::Status).await {
        ensure!(
            status["running"] == 0 && status["terminals_running"] == 0,
            "Finish active sessions before switching transport"
        );
        let mut value = human(dir, "config_get", json!({})).await?;
        value["transport"] = json!("a2a");
        value["mdns"] = json!(false);
        value["relays"] = json!([]);
        value["serve_relay"] = json!(false);
        if let Some(peers) = value["peers"].as_array_mut() {
            for peer in peers {
                if let Some(obj) = peer.as_object_mut() {
                    obj.remove("a2a");
                }
            }
        }
        let c: config::Config = serde_json::from_value(value.clone())?;
        crate::a2a::listen_addresses(&c)?;
        let backup = dir.join(format!("config-before-a2a-{}.toml", now()));
        config::private_write(&backup, &std::fs::read(dir.join("config.toml"))?)?;
        human(dir, "config_set", value).await?;
        restart(dir).await?;
    } else {
        let raw =
            std::fs::read_to_string(dir.join("config.toml")).context("run fabric init first")?;
        let mut c: config::Config = toml::from_str(&raw)?;
        c.transport = crate::model::Transport::A2a;
        c.mdns = false;
        c.relays.clear();
        c.serve_relay = false;
        for peer in &mut c.peers {
            peer.a2a = None;
        }
        crate::a2a::listen_addresses(&c)?;
        let backup = dir.join(format!("config-before-a2a-{}.toml", now()));
        config::private_write(&backup, raw.as_bytes())?;
        config::save(dir, &c)?;
        start(dir).await?;
    }
    println!(
        "A2A enabled. Run fabric pair on both computers and exchange new codes. Existing task history and project grants are preserved."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pairing_codes_validate_identity_expiry_and_addresses() -> Result<()> {
        let key = libp2p_identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id();
        let mut invite = Invite {
            version: 1,
            a2a: None,
            name: "Linux".into(),
            id: key.to_string(),
            addresses: vec!["/ip4/192.168.1.2/tcp/7800".into()],
            expires: now() + 60,
        };
        let encode = |v: &Invite| {
            format!(
                "FABRIC1-{}",
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap())
            )
        };
        assert!(decode(&encode(&invite)).is_ok());
        invite.expires = 0;
        assert!(decode(&encode(&invite)).is_err());
        invite.expires = now() + 60;
        invite.id = "invalid".into();
        assert!(decode(&encode(&invite)).is_err());
        assert!(decode("FABRIC1-truncated").is_err());
        Ok(())
    }

    #[test]
    fn select_free_port_detects_occupied_port_and_falls_back() -> Result<()> {
        let occupied = std::net::TcpListener::bind("127.0.0.1:0")?;
        let occupied_port = occupied.local_addr()?.port();
        let selected = select_free_port(occupied_port);
        assert_ne!(selected, occupied_port);
        assert!(selected > 0);
        Ok(())
    }

    #[test]
    fn environment_inspection_reports_previous_setup_and_readiness() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let before = inspect_environment(Some(dir.path()));
        assert_eq!(before["previous_setup_found"], false);
        config::init(dir.path(), "Test Mac".into(), 17890)?;
        let after = inspect_environment(Some(dir.path()));
        assert_eq!(after["previous_setup_found"], true);
        let (c, _) = config::load(dir.path())?;
        let checklist = readiness_checklist(Some(dir.path()), &c);
        assert_eq!(checklist["device_identity_verified"], false);
        assert_eq!(checklist["ready_to_collaborate"], false);
        assert_eq!(checklist["sample_task_objective"], SAMPLE_TASK_OBJECTIVE);
        Ok(())
    }
}
