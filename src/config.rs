use anyhow::{Context, Result, ensure};
use libp2p_identity::{Keypair, PeerId};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub auto_network: bool,
    /// Optional explicit interface restriction; empty selects detected private interfaces.
    #[serde(default)]
    pub network_addresses: Vec<std::net::IpAddr>,
    #[serde(default)]
    pub transport: crate::model::Transport,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_addresses: Vec<String>,
    #[serde(default)]
    pub serve_relay: bool,
    #[serde(default)]
    pub gateway: Option<String>,
    pub name: String,
    pub listen: Vec<String>,
    #[serde(default)]
    pub mdns: bool,
    #[serde(default = "default_concurrency")]
    pub max_concurrent: usize,
    #[serde(default = "default_timeout")]
    pub task_timeout_seconds: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Peer>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, Project>,
}
fn default_concurrency() -> usize {
    2
}
fn default_timeout() -> u64 {
    900
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a2a: Option<crate::a2a::PeerEndpoint>,
    #[serde(default = "default_operations")]
    pub allow_operations: Vec<String>,
    #[serde(default)]
    pub task_scope: Vec<String>,
    #[serde(default)]
    pub allow_approvals: bool,
    #[serde(default)]
    pub expires_at: Option<i64>,
    pub name: String,
    pub id: String,
    pub addresses: Vec<String>,
    /// Local project aliases this peer is allowed to execute in.
    #[serde(default)]
    pub allow_projects: Vec<String>,
}

fn default_operations() -> Vec<String> {
    [
        "tasks",
        "messages",
        "artifacts",
        "questions",
        "graphs",
        "handoff",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    /// Explicit local opt-in to human-controlled interactive agent terminals.
    #[serde(default)]
    pub terminal_enabled: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub approvals: bool,
    pub path: PathBuf,
    pub runtime: Runtime,
    /// Executable path or command name, selected locally, never by a remote peer.
    pub executable: Option<String>,
    /// Optional runtime-specific model ID; absent preserves the user's default.
    pub model: Option<String>,
    #[serde(default)]
    pub writable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Codex,
    Opencode,
    Claude,
    Cursor,
    Gemini,
    Aider,
    Goose,
    Windsurf,
    Copilot,
}

impl Runtime {
    pub fn as_str(&self) -> &'static str {
        match self {
            Runtime::Codex => "codex",
            Runtime::Opencode => "opencode",
            Runtime::Claude => "claude",
            Runtime::Cursor => "cursor",
            Runtime::Gemini => "gemini",
            Runtime::Aider => "aider",
            Runtime::Goose => "goose",
            Runtime::Windsurf => "windsurf",
            Runtime::Copilot => "copilot",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "opencode" => Runtime::Opencode,
            "claude" | "claude-code" => Runtime::Claude,
            "cursor" | "cursor-agent" => Runtime::Cursor,
            "gemini" | "gemini-cli" => Runtime::Gemini,
            "aider" => Runtime::Aider,
            "goose" => Runtime::Goose,
            "windsurf" => Runtime::Windsurf,
            "copilot" | "gh-copilot" => Runtime::Copilot,
            _ => Runtime::Codex,
        }
    }

    pub fn default_binary(&self) -> &'static str {
        match self {
            Runtime::Codex => "codex",
            Runtime::Opencode => "opencode",
            Runtime::Claude => "claude",
            Runtime::Cursor => "cursor",
            Runtime::Gemini => "gemini",
            Runtime::Aider => "aider",
            Runtime::Goose => "goose",
            Runtime::Windsurf => "windsurf",
            Runtime::Copilot => "gh",
        }
    }
}

pub fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub fn init(dir: &Path, name: String, port: u16) -> Result<String> {
    ensure!(port > 0, "port must be between 1 and 65535");
    ensure!(!dir.join("config.toml").exists(), "already initialized");
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    let key = Keypair::generate_ed25519();
    private_write(&dir.join("identity.key"), &key.to_protobuf_encoding()?)?;
    private_write(
        &dir.join("local.token"),
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
        .as_bytes(),
    )?;
    let config = Config {
        transport: crate::model::Transport::A2a,
        auto_network: false,
        network_addresses: vec![],
        relays: vec![],
        external_addresses: vec![],
        serve_relay: false,
        gateway: None,
        name,
        listen: vec![format!("/ip4/127.0.0.1/tcp/{port}")],
        mdns: false,
        max_concurrent: 2,
        task_timeout_seconds: 900,
        peers: vec![],
        projects: BTreeMap::new(),
    };
    private_write(
        &dir.join("config.toml"),
        toml::to_string_pretty(&config)?.as_bytes(),
    )?;
    Ok(key.public().to_peer_id().to_string())
}

pub fn parse_tcp_multiaddr(s: &str) -> Result<SocketAddr> {
    let parts: Vec<&str> = s.split('/').collect();
    ensure!(
        parts.len() == 5 && parts[0].is_empty() && parts[3] == "tcp",
        "A2A needs a concrete Wi-Fi/Tailscale IP and TCP port"
    );
    let ip: IpAddr = match parts[1] {
        "ip4" => IpAddr::V4(parts[2].parse()?),
        "ip6" => IpAddr::V6(parts[2].parse()?),
        _ => anyhow::bail!("A2A listeners need an explicit IP address"),
    };
    let port: u16 = parts[4].parse()?;
    ensure!(
        !ip.is_unspecified() && !ip.is_multicast() && port != 0,
        "A2A needs a concrete Wi-Fi/Tailscale IP and TCP port"
    );
    Ok(SocketAddr::new(ip, port))
}

pub fn validate_multiaddr(s: &str) -> Result<()> {
    ensure!(
        s.len() <= 512 && (s.starts_with("/ip4/") || s.starts_with("/ip6/")),
        "Invalid connection address"
    );
    let parts: Vec<&str> = s.split('/').collect();
    ensure!(
        (parts.len() == 5 || (parts.len() == 7 && parts[5] == "p2p"))
            && parts[0].is_empty()
            && parts[3] == "tcp",
        "Invalid connection address"
    );
    let ip: IpAddr = match parts[1] {
        "ip4" => IpAddr::V4(parts[2].parse()?),
        "ip6" => IpAddr::V6(parts[2].parse()?),
        _ => anyhow::bail!("Invalid connection address"),
    };
    let port: u16 = parts[4].parse()?;
    ensure!(
        !ip.is_unspecified() && !ip.is_multicast() && port != 0,
        "Invalid connection address"
    );
    if parts.len() == 7 {
        let _: PeerId = parts[6].parse()?;
    }
    Ok(())
}

pub fn load(dir: &Path) -> Result<(Config, Keypair)> {
    let config: Config = toml::from_str(
        &fs::read_to_string(dir.join("config.toml")).context("run fabric init first")?,
    )?;
    ensure!(
        (1..=32).contains(&config.max_concurrent),
        "max_concurrent must be 1..32"
    );
    ensure!(
        (1..=86400).contains(&config.task_timeout_seconds),
        "task timeout must be 1..86400 seconds"
    );
    ensure!(
        config.transport == crate::model::Transport::A2a,
        "legacy libp2p transport is no longer supported; run 'fabric upgrade-a2a' and re-pair your devices"
    );
    crate::a2a::listen_addresses(&config)?;
    ensure!(
        config.relays.is_empty() && !config.serve_relay,
        "A2A uses direct HTTPS; use Tailscale for separate networks"
    );
    let key = Keypair::from_protobuf_encoding(&fs::read(dir.join("identity.key"))?)?;
    let mut names = std::collections::HashSet::new();
    let mut ids = std::collections::HashSet::new();
    for peer in &config.peers {
        let id: PeerId = peer.id.parse()?;
        ensure!(
            id != key.public().to_peer_id(),
            "cannot pair this device with itself"
        );
        ensure!(
            names.insert(&peer.name) && ids.insert(&peer.id),
            "duplicate peer name or identity"
        );
        if let Some(endpoint) = &peer.a2a {
            endpoint.validate()?;
        }
        for address in &peer.addresses {
            validate_multiaddr(address)?;
        }
        ensure!(
            peer.allow_operations
                .iter()
                .all(|op| default_operations().contains(op)),
            "unknown peer operation grant"
        );
        for task in &peer.task_scope {
            uuid::Uuid::parse_str(task)?;
        }
        for project in &peer.allow_projects {
            ensure!(
                config.projects.contains_key(project),
                "unknown granted project {project}"
            );
        }
    }
    for project in config.projects.values() {
        ensure!(
            project.path.is_absolute() && project.path.is_dir(),
            "project path must be an existing absolute directory: {}",
            project.path.display()
        );
    }
    Ok((config, key))
}

pub fn save(dir: &Path, config: &Config) -> Result<()> {
    let temp = dir.join(format!("config-{}.tmp", crate::model::id()));
    private_write(&temp, toml::to_string_pretty(config)?.as_bytes())?;
    fs::rename(temp, dir.join("config.toml"))?;
    Ok(())
}
pub fn ensure_token(dir: &Path, name: &str) -> Result<String> {
    let path = dir.join(name);
    if !path.exists() {
        private_write(
            &path,
            format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )
            .as_bytes(),
        )?;
    }
    Ok(fs::read_to_string(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_to_a2a_preserves_identity_and_rejects_legacy_transport() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let peer_id = init(dir.path(), "test".into(), 17810)?;
        let (cfg, key) = load(dir.path())?;
        assert_eq!(cfg.transport, crate::model::Transport::A2a);
        assert_eq!(key.public().to_peer_id().to_string(), peer_id);

        let raw = fs::read_to_string(dir.path().join("config.toml"))?
            .replace("transport = \"a2a\"", "transport = \"legacy\"");
        fs::write(dir.path().join("config.toml"), raw)?;
        let err = load(dir.path()).unwrap_err().to_string();
        assert!(err.contains("upgrade-a2a"), "unexpected error: {err}");
        Ok(())
    }
}
