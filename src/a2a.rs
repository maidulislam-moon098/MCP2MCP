//! A2A 0.3 JSON-RPC over mutually authenticated HTTPS.
//! Standard task methods carry work; the advertised Fabric extension carries
//! durable peer events, consent revocation, artifact chunks and interactive PTYs.
use crate::{
    config::{self, Config},
    model::{Ack, Envelope, id, now},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc, oneshot};

pub const EXTENSION: &str = "urn:agent-fabric:a2a:collaboration:1";
const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteStatus {
    pub url: String,
    pub kind: String,
    pub label: String,
    pub healthy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_response_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
}

pub fn classify_route_url(url: &str) -> (String, String) {
    let ip = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_owned()))
        .and_then(|h| h.parse::<IpAddr>().ok());
    match ip {
        Some(IpAddr::V4(v4)) if v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]) => {
            ("tailscale".into(), "Connected through Tailscale".into())
        }
        Some(IpAddr::V4(v4)) if v4.is_private() => {
            ("local_network".into(), "Connected on local network".into())
        }
        Some(ip) if ip.is_loopback() => ("local".into(), "Connected locally".into()),
        _ => ("manual".into(), "Connected via manual address".into()),
    }
}

fn route_priority(kind: &str) -> u8 {
    match kind {
        "local_network" => 0,
        "local" => 1,
        "tailscale" => 2,
        _ => 3,
    }
}

pub fn peer_route_summary(endpoint: &PeerEndpoint) -> Vec<RouteStatus> {
    let mut list: Vec<RouteStatus> = endpoint
        .urls
        .iter()
        .map(|u| {
            let (kind, label) = classify_route_url(u);
            RouteStatus {
                url: u.clone(),
                kind,
                label,
                healthy: true,
                last_response_at: None,
                latency_ms: None,
            }
        })
        .collect();
    list.sort_by_key(|r| route_priority(&r.kind));
    list
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerEndpoint {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    /// Base64 DER public certificate. Never a private key or bearer token.
    pub certificate: String,
}
impl PeerEndpoint {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.urls.is_empty() && self.urls.len() <= 8,
            "A2A needs 1–8 HTTPS addresses"
        );
        ensure!(self.certificate.len() < 16384, "certificate too large");
        reqwest::Certificate::from_der(&STANDARD.decode(&self.certificate)?)?;
        if let Some(name) = &self.server_name {
            ensure!(
                name.is_ascii()
                    && name.starts_with("fabric-")
                    && name.ends_with(".local")
                    && name.len() == 45
                    && name[7..39]
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "invalid stable device name"
            );
        }
        for s in &self.urls {
            let u = reqwest::Url::parse(s)?;
            ensure!(
                u.scheme() == "https"
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
                    && u.path() == "/",
                "expected a plain HTTPS device URL"
            );
            let ip: IpAddr = u
                .host_str()
                .context("missing host")?
                .trim_matches(['[', ']'])
                .parse()
                .context("use a Wi-Fi or Tailscale IP address")?;
            ensure!(
                !ip.is_unspecified() && !ip.is_multicast(),
                "use a concrete device address"
            );
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Identity {
    pub(crate) certificate: String,
    pub(crate) key: String,
    addresses: Vec<String>,
    #[serde(default)]
    server_name: Option<String>,
}
pub(crate) fn pem(label: &str, data: &str) -> String {
    let lines = data
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    format!("-----BEGIN {label}-----\n{lines}\n-----END {label}-----\n")
}
pub fn listen_addresses(c: &Config) -> Result<Vec<SocketAddr>> {
    let mut result = Vec::new();
    for s in &c.listen {
        let addr = config::parse_tcp_multiaddr(s)?;
        if !result.contains(&addr) {
            result.push(addr);
        }
    }
    if c.auto_network {
        let port = result.first().context("missing service port")?.port();
        if c.network_addresses.is_empty() {
            result = crate::discovery::interfaces()
                .iter()
                .map(|a| SocketAddr::new(a.ip, port))
                .take(8)
                .collect();
        } else {
            ensure!(
                c.network_addresses.len() <= 8
                    && c.network_addresses
                        .iter()
                        .all(|ip| crate::discovery::permitted(*ip)),
                "Only local or Tailscale interfaces may be selected"
            );
            result = c
                .network_addresses
                .iter()
                .map(|ip| SocketAddr::new(*ip, port))
                .collect();
            result.sort();
            result.dedup();
        }
    }
    ensure!(
        !result.is_empty() && result.len() <= 8,
        "A2A needs 1–8 TCP listeners"
    );
    Ok(result)
}
pub fn permanent_server_name(dir: &Path) -> Result<String> {
    let key = std::fs::read(dir.join("identity.key"))?;
    Ok(format!(
        "fabric-{}.local",
        &blake3::hash(&key).to_hex()[..32]
    ))
}
pub(crate) fn identity(dir: &Path, c: &Config) -> Result<Identity> {
    let mut addresses: Vec<_> = listen_addresses(c)?
        .iter()
        .map(|a| a.ip().to_string())
        .collect();
    let server_name = if c.auto_network {
        Some(permanent_server_name(dir)?)
    } else {
        None
    };
    if let Some(name) = &server_name {
        addresses = vec![name.clone()];
    }
    addresses.sort();
    addresses.dedup();
    let path = dir.join("a2a-identity.json");
    if path.exists() {
        let old: Identity = serde_json::from_slice(&std::fs::read(&path)?)?;
        // Reusing the same certificate across port changes is safe. Changing its
        // SAN addresses requires re-pairing; keep the old key in a private backup.
        if old.addresses == addresses {
            return Ok(old);
        }
        let backup = dir.join(format!("a2a-identity-{}.backup", id()));
        config::private_write(&backup, &std::fs::read(&path)?)?;
    }
    let cert = rcgen::generate_simple_self_signed(addresses.clone())?;
    let v = Identity {
        certificate: STANDARD.encode(cert.cert.der()),
        key: STANDARD.encode(cert.key_pair.serialize_der()),
        addresses,
        server_name,
    };
    let temp = dir.join(format!("a2a-identity-{}.tmp", id()));
    config::private_write(&temp, &serde_json::to_vec(&v)?)?;
    std::fs::rename(temp, path)?;
    Ok(v)
}

/// Rotate the local TLS certificate while preserving the permanent Ed25519
/// device identity (`fabric-<hash>.local`). Returns the new Base64 DER cert.
pub fn rotate_certificate(dir: &Path, c: &Config) -> Result<String> {
    let mut addresses: Vec<_> = listen_addresses(c)?
        .iter()
        .map(|a| a.ip().to_string())
        .collect();
    let server_name = if c.auto_network {
        Some(permanent_server_name(dir)?)
    } else {
        None
    };
    if let Some(name) = &server_name {
        addresses = vec![name.clone()];
    }
    addresses.sort();
    addresses.dedup();
    let path = dir.join("a2a-identity.json");
    if path.exists() {
        let backup = dir.join(format!("a2a-identity-{}.backup", id()));
        config::private_write(&backup, &std::fs::read(&path)?)?;
    }
    let cert = rcgen::generate_simple_self_signed(addresses.clone())?;
    let v = Identity {
        certificate: STANDARD.encode(cert.cert.der()),
        key: STANDARD.encode(cert.key_pair.serialize_der()),
        addresses,
        server_name,
    };
    let new_cert = v.certificate.clone();
    let temp = dir.join(format!("a2a-identity-{}.tmp", id()));
    config::private_write(&temp, &serde_json::to_vec(&v)?)?;
    std::fs::rename(temp, path)?;
    Ok(new_cert)
}

pub fn endpoint(dir: &Path, c: &Config) -> Result<PeerEndpoint> {
    let v = identity(dir, c)?;
    Ok(PeerEndpoint {
        urls: listen_addresses(c)?
            .iter()
            .map(|a| format!("https://{a}/"))
            .collect(),
        certificate: v.certificate,
        server_name: v.server_name,
    })
}
pub struct Incoming {
    pub peer: String,
    pub channel: String,
    pub message: Envelope,
    pub reply: oneshot::Sender<Ack>,
}
#[derive(Clone)]
struct Server {
    tx: mpsc::Sender<Incoming>,
    card: Value,
    requests: Arc<Semaphore>,
}
async fn card(State(s): State<Server>) -> Json<Value> {
    Json(s.card)
}
fn wire_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn stable_id(peer: &str, mid: &str) -> String {
    let digest = blake3::hash(format!("{peer}\0{mid}").as_bytes());
    uuid::Uuid::from_bytes(digest.as_bytes()[..16].try_into().unwrap()).to_string()
}
fn decode(v: &Value, peer: &str) -> Result<(String, Envelope)> {
    let p = &v["params"];
    let method = v["method"].as_str().context("method required")?;
    if method == "tasks/get" || method == "tasks/cancel" {
        let tid = p["id"].as_str().context("id required")?;
        uuid::Uuid::parse_str(tid)?;
        let mut e = Envelope::new(
            tid,
            if method == "tasks/get" {
                "get"
            } else {
                "cancel"
            },
            "",
        );
        // Stable client request IDs make retries safe.
        if let Some(mid) = p["metadata"]["messageId"].as_str() {
            e.id = stable_id(peer, mid);
        }
        return Ok((
            if method == "tasks/get" {
                "get"
            } else {
                "messages"
            }
            .into(),
            e,
        ));
    }
    if method == "message/send" {
        let m = &p["message"];
        ensure!(
            m["kind"] == "message" && m["role"] == "user",
            "expected a user message"
        );
        let mid = m["messageId"].as_str().context("messageId required")?;
        ensure!(!mid.is_empty() && mid.len() <= 256, "invalid messageId");
        let parts = m["parts"].as_array().context("parts required")?;
        ensure!(
            !parts.is_empty()
                && parts
                    .iter()
                    .all(|p| p["kind"] == "text" && p["text"].is_string()),
            "only text input is supported"
        );
        let text = parts
            .iter()
            .map(|p| p["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        ensure!(text.len() <= crate::model::MAX_TEXT, "message too long");
        let existing = m["taskId"].as_str();
        let requested = p["metadata"][EXTENSION]["taskId"].as_str();
        let tid = existing
            .or(requested)
            .map(str::to_owned)
            .unwrap_or_else(|| stable_id(peer, mid));
        uuid::Uuid::parse_str(&tid)?;
        let mut e = Envelope::new(
            &tid,
            if existing.is_some() {
                "message"
            } else {
                "submit"
            },
            &text,
        );
        // Envelope IDs are UUIDs internally; bind arbitrary A2A IDs via receipt keys.
        e.id = stable_id(peer, mid);
        e.project = p["metadata"]["project"].as_str().unwrap_or("").into();
        if let Some(data) = p["metadata"][EXTENSION]["data"].as_str() {
            e.data = STANDARD.decode(data)?;
        }
        return Ok(("messages".into(), e));
    }
    let channel = match method {
        "fabric/event" => "messages",
        "fabric/terminal" => "terminals",
        "fabric/artifact" => "artifacts",
        _ => anyhow::bail!("unsupported method"),
    };
    let e: Envelope = serde_json::from_value(p["event"].clone())?;
    ensure!(e.version == 1, "unsupported event version");
    ensure!(
        method != "fabric/event"
            || (e.kind.starts_with("fabric/") || ["update"].contains(&e.kind.as_str())),
        "use standard A2A task methods"
    );
    Ok((channel.into(), e))
}
async fn rpc(
    State(s): State<Server>,
    Extension(peer): Extension<String>,
    Json(v): Json<Value>,
) -> impl IntoResponse {
    let reqid = v["id"].clone();
    if v["jsonrpc"] != "2.0" || !(reqid.is_string() || reqid.is_number()) {
        return (
            StatusCode::OK,
            Json(wire_error(reqid, -32600, "Invalid request")),
        );
    }
    let _permit = match s.requests.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(wire_error(reqid, -32000, "Busy; retry later")),
            );
        }
    };
    let (channel, message) = match decode(&v, &peer) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::OK,
                Json(wire_error(
                    reqid,
                    if e.to_string() == "unsupported method" {
                        -32601
                    } else {
                        -32602
                    },
                    &e.to_string(),
                )),
            );
        }
    };
    let method = v["method"].as_str().unwrap_or("");
    let (reply, rx) = oneshot::channel();
    if s.tx
        .try_send(Incoming {
            peer,
            channel,
            message,
            reply,
        })
        .is_err()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(wire_error(reqid, -32000, "Service busy")),
        );
    }
    match tokio::time::timeout(Duration::from_secs(10), rx).await {
        Ok(Ok(ack)) if ack.accepted => {
            let result = if ["message/send", "tasks/get", "tasks/cancel"].contains(&method) {
                serde_json::from_slice(&ack.data).unwrap_or(Value::Null)
            } else {
                json!({"accepted":true,"data":STANDARD.encode(&ack.data)})
            };
            (
                StatusCode::OK,
                Json(json!({"jsonrpc":"2.0","id":reqid,"result":result})),
            )
        }
        Ok(Ok(ack)) => (
            StatusCode::OK,
            Json(wire_error(
                reqid,
                if method.starts_with("tasks/") {
                    -32001
                } else {
                    -32602
                },
                &ack.error,
            )),
        ),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(wire_error(reqid, -32000, "Service unavailable")),
        ),
    }
}
pub struct Service {
    pub endpoint: PeerEndpoint,
    pub clients: HashMap<String, Client>,
    handles: Vec<tokio::task::JoinHandle<()>>,
}
impl Drop for Service {
    fn drop(&mut self) {
        for h in &self.handles {
            h.abort();
        }
    }
}
#[derive(Clone)]
pub(crate) struct RouteHandle {
    pub(crate) http: reqwest::Client,
    pub(crate) url: String,
    pub(crate) raw_url: String,
    pub(crate) kind: String,
    pub(crate) label: String,
}
#[derive(Clone)]
pub struct Client {
    routes: Vec<RouteHandle>,
    pub last_route: Arc<Mutex<Option<RouteStatus>>>,
    pub route_states: Arc<Mutex<Vec<RouteStatus>>>,
}
impl Client {
    pub(crate) fn new(routes: Vec<RouteHandle>) -> Self {
        let states = routes
            .iter()
            .map(|r| RouteStatus {
                url: r.raw_url.clone(),
                kind: r.kind.clone(),
                label: r.label.clone(),
                healthy: true,
                last_response_at: None,
                latency_ms: None,
            })
            .collect();
        Self {
            routes,
            last_route: Arc::new(Mutex::new(None)),
            route_states: Arc::new(Mutex::new(states)),
        }
    }
    pub fn last_route(&self) -> Option<RouteStatus> {
        self.last_route.lock().ok().and_then(|g| g.clone())
    }
    pub fn route_table(&self) -> Vec<RouteStatus> {
        self.route_states
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
    fn ordered_indices(&self) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..self.routes.len()).collect();
        let states = self.route_table();
        let last_url = self.last_route().map(|r| r.url);
        if states.len() == self.routes.len() {
            indices.sort_by_key(|&i| {
                let s = &states[i];
                let unhealthy = u8::from(!s.healthy);
                let not_last = u8::from(last_url.as_deref() != Some(s.url.as_str()));
                let prio = route_priority(&s.kind);
                let latency = s.latency_ms.unwrap_or(u64::MAX / 2);
                (unhealthy, prio, not_last, latency)
            });
        }
        indices
    }
    async fn json(&self, method: &str, body: Option<&Value>) -> Result<Value> {
        let mut last = anyhow::anyhow!("no A2A endpoint");
        for idx in self.ordered_indices() {
            let route = &self.routes[idx];
            let started = Instant::now();
            let r = async {
                let request = if let Some(body) = body {
                    route.http.post(&route.url).json(body)
                } else {
                    route
                        .http
                        .get(format!("{}.well-known/agent-card.json", route.url))
                };
                let mut response = request.send().await?.error_for_status()?;
                let mut bytes = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    ensure!(bytes.len() + chunk.len() <= LIMIT, "A2A response too large");
                    bytes.extend_from_slice(&chunk);
                }
                let value: Value = serde_json::from_slice(&bytes)?;
                if method == "card" {
                    ensure!(
                        value["protocolVersion"] == "0.3.0",
                        "unsupported A2A version"
                    );
                } else {
                    ensure!(
                        value["jsonrpc"] == "2.0" && value["id"] == body.unwrap()["id"],
                        "mismatched A2A response"
                    );
                }
                Ok(value)
            }
            .await;
            match r {
                Ok(v) => {
                    let latency = started.elapsed().as_millis() as u64;
                    let ts = now();
                    let status = RouteStatus {
                        url: route.raw_url.clone(),
                        kind: route.kind.clone(),
                        label: route.label.clone(),
                        healthy: true,
                        last_response_at: Some(ts),
                        latency_ms: Some(latency),
                    };
                    if let Ok(mut states) = self.route_states.lock()
                        && idx < states.len()
                    {
                        states[idx] = status.clone();
                    }
                    if let Ok(mut last_route) = self.last_route.lock() {
                        *last_route = Some(status);
                    }
                    return Ok(v);
                }
                Err(e) => {
                    if let Ok(mut states) = self.route_states.lock()
                        && idx < states.len()
                    {
                        states[idx].healthy = false;
                    }
                    last = e;
                }
            }
        }
        Err(last)
    }
    pub async fn probe(&self) -> Result<()> {
        self.json("card", None).await?;
        Ok(())
    }
    pub async fn send(&self, channel: &str, e: &Envelope) -> Result<Ack> {
        let (method, params) = if channel == "messages"
            && ["submit", "message"].contains(&e.kind.as_str())
        {
            let mut message = json!({"kind":"message","role":"user","messageId":e.id,"parts":[{"kind":"text","text":e.text}]});
            if e.kind == "message" {
                message["taskId"] = json!(e.task_id);
            }
            (
                "message/send",
                json!({"message":message,"metadata":{"project":e.project,EXTENSION:{"taskId":e.task_id,"data":STANDARD.encode(&e.data)}}}),
            )
        } else if channel == "messages" && e.kind == "cancel" {
            (
                "tasks/cancel",
                json!({"id":e.task_id,"metadata":{"messageId":e.id}}),
            )
        } else {
            (
                match channel {
                    "terminals" => "fabric/terminal",
                    "artifacts" => "fabric/artifact",
                    _ => "fabric/event",
                },
                json!({"event":e}),
            )
        };
        let body = json!({"jsonrpc":"2.0","id":e.id,"method":method,"params":params});
        let v = self.json(method, Some(&body)).await?;
        if let Some(error) = v.get("error") {
            return Ok(Ack {
                accepted: false,
                error: error["message"]
                    .as_str()
                    .unwrap_or("A2A rejected request")
                    .into(),
                data: vec![],
            });
        }
        let data = if method.starts_with("fabric/") {
            STANDARD.decode(
                v["result"]["data"]
                    .as_str()
                    .context("missing acknowledgement")?,
            )?
        } else {
            vec![]
        };
        Ok(Ack {
            accepted: true,
            error: String::new(),
            data,
        })
    }
}

pub(crate) fn build_routes(
    endpoint: &PeerEndpoint,
    identity: Option<&Identity>,
) -> Result<Vec<RouteHandle>> {
    endpoint.validate()?;
    let mut routes = Vec::new();
    for route in &endpoint.urls {
        let (kind, label) = classify_route_url(route);
        let mut url = reqwest::Url::parse(route)?;
        let mut builder = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_der(
                &STANDARD.decode(&endpoint.certificate)?,
            )?)
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(8));
        if let Some(identity) = identity {
            builder = builder.identity(reqwest::Identity::from_pem(
                format!(
                    "{}{}",
                    pem("CERTIFICATE", &identity.certificate),
                    pem("PRIVATE KEY", &identity.key)
                )
                .as_bytes(),
            )?);
        }
        if let Some(name) = &endpoint.server_name {
            let ip: IpAddr = url
                .host_str()
                .context("missing host")?
                .trim_matches(['[', ']'])
                .parse()?;
            let port = url.port_or_known_default().context("missing port")?;
            builder = builder.resolve(name, SocketAddr::new(ip, port));
            url.set_host(Some(name))?;
        }
        routes.push(RouteHandle {
            http: builder.build()?,
            url: url.to_string(),
            raw_url: route.clone(),
            kind,
            label,
        });
    }
    routes.sort_by_key(|r| route_priority(&r.kind));
    Ok(routes)
}

/// Validate TLS against a stable DNS identity while routing to discovered IPs.
/// Old IP-bound invitations retain ordinary IP hostname verification.
pub(crate) fn http_routes(
    endpoint: &PeerEndpoint,
    identity: Option<&Identity>,
) -> Result<Vec<(reqwest::Client, String)>> {
    Ok(build_routes(endpoint, identity)?
        .into_iter()
        .map(|r| (r.http, r.url))
        .collect())
}
pub async fn start(dir: &Path, c: &Config, tx: mpsc::Sender<Incoming>) -> Result<Option<Service>> {
    if c.transport != "a2a" {
        return Ok(None);
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let identity = identity(dir, c)?;
    let certificate = CertificateDer::from(STANDARD.decode(&identity.certificate)?);
    let key = PrivatePkcs8KeyDer::from(STANDARD.decode(&identity.key)?);
    let endpoint = endpoint(dir, c)?;
    let mut roots = rustls::RootCertStore::empty();
    // Keeps the verifier constructible before pairing. Self connections are not
    // in the identity map and are rejected after the TLS handshake.
    roots.add(certificate.clone())?;
    let mut identities = HashMap::new();
    let mut clients = HashMap::new();
    for p in &c.peers {
        if !crate::engine::active(p) {
            continue;
        }
        if let Some(ep) = &p.a2a {
            ep.validate()?;
            let cert = STANDARD.decode(&ep.certificate)?;
            ensure!(
                identities.insert(cert.clone(), p.id.clone()).is_none(),
                "two peers share the same certificate"
            );
            roots.add(CertificateDer::from(cert.clone()))?;
            clients.insert(
                p.id.clone(),
                Client::new(build_routes(ep, Some(&identity))?),
            );
        }
    }
    let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots)).build()?;
    let tls = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![certificate], key.into())?;
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let identities = Arc::new(identities);
    let mut public_url = reqwest::Url::parse(&endpoint.urls[0])?;
    if let Some(name) = &endpoint.server_name {
        public_url.set_host(Some(name))?;
    }
    let card = json!({"protocolVersion":"0.3.0","name":c.name,"description":"Paired coding agent; metadata.project selects an explicitly granted local project.","url":public_url.to_string(),"version":env!("CARGO_PKG_VERSION"),"preferredTransport":"JSONRPC","capabilities":{"streaming":false,"pushNotifications":false,"extensions":[{"uri":EXTENSION,"description":"Durable collaboration events, task IDs, revocation, artifacts and terminal control","required":false}]},"securitySchemes":{"device":{"type":"mutualTLS"}},"security":[{"device":[]}],"defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],"skills":[{"id":"coding","name":"Project work","description":"Run the locally configured coding agent in a granted project","tags":["coding"]}]});
    let app = Router::new()
        .route("/.well-known/agent-card.json", get(card_handler))
        .route("/", post(rpc))
        .layer(DefaultBodyLimit::max(LIMIT))
        .with_state(Server {
            tx,
            card,
            requests: Arc::new(Semaphore::new(64)),
        });
    let connections = Arc::new(Semaphore::new(64));
    let mut handles = Vec::new();
    for address in listen_addresses(c)? {
        let listener = tokio::net::TcpListener::bind(address).await?;
        let (acceptor, identities, app, connections) = (
            acceptor.clone(),
            identities.clone(),
            app.clone(),
            connections.clone(),
        );
        handles.push(tokio::spawn(async move {
            let mut children=tokio::task::JoinSet::new();
            loop { tokio::select! {
                Some(_)=children.join_next(), if !children.is_empty()=>{},
                accepted=listener.accept()=>{
                    let Ok((socket,_))=accepted else{break};
                    let Ok(permit)=connections.clone().try_acquire_owned() else{continue};
                    let (acceptor,identities,app)=(acceptor.clone(),identities.clone(),app.clone());
                    children.spawn(async move {
                        let _permit=permit;
                        let Ok(Ok(tls))=tokio::time::timeout(Duration::from_secs(5),acceptor.accept(socket)).await else{return};
                        let Some(cert)=tls.get_ref().1.peer_certificates().and_then(|v|v.first()) else{return};
                        let Some(peer)=identities.get(cert.as_ref()) else{return};
                        let svc=hyper_util::service::TowerToHyperService::new(app.layer(Extension(peer.clone())));
                        let builder=hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
                        let _=tokio::time::timeout(Duration::from_secs(60),builder.serve_connection(hyper_util::rt::TokioIo::new(tls),svc)).await;
                    });
                }
            }}
        }));
    }
    Ok(Some(Service {
        endpoint,
        clients,
        handles,
    }))
}
async fn card_handler(state: State<Server>) -> Json<Value> {
    card(state).await
}
/// Does not expose a task to a different paired identity, even if its ID is known.
pub fn task(store: &Store, peer: &str, tid: &str) -> Result<Value> {
    use crate::model::TaskState;
    let task = store.task(tid)?;
    ensure!(task.peer == peer, "task not found");
    let state = match task.state {
        TaskState::PermissionNeeded
        | TaskState::Queued
        | TaskState::Sending
        | TaskState::Accepted => "submitted",
        s if s.is_active() => "working",
        TaskState::Waiting | TaskState::WaitingForInput => "input-required",
        TaskState::Succeeded | TaskState::Finished => "completed",
        TaskState::Cancelled | TaskState::Stopped => "canceled",
        _ => "failed",
    };
    Ok(
        json!({"kind":"task","id":task.id,"contextId":task.id,"status":{"state":state,"message":{"kind":"message","role":"agent","messageId":format!("{}-{state}",task.id),"taskId":task.id,"parts":[{"kind":"text","text":task.result}]}},"metadata":{"fabricState":task.state}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_classification_prioritizes_lan_then_tailscale() -> Result<()> {
        let (k1, l1) = classify_route_url("https://192.168.1.42:7800/");
        assert_eq!(k1, "local_network");
        assert_eq!(l1, "Connected on local network");

        let (k2, l2) = classify_route_url("https://100.88.1.9:7800/");
        assert_eq!(k2, "tailscale");
        assert_eq!(l2, "Connected through Tailscale");

        let (k3, l3) = classify_route_url("https://127.0.0.1:7800/");
        assert_eq!(k3, "local");
        assert_eq!(l3, "Connected locally");

        let dir = tempfile::tempdir()?;
        config::init(dir.path(), "Route Mac".into(), 17820)?;
        let (mut c, _) = config::load(dir.path())?;
        c.auto_network = true;
        c.network_addresses = vec!["127.0.0.1".parse()?];
        let mut ep = endpoint(dir.path(), &c)?;
        ep.urls = vec![
            "https://100.88.1.9:17820/".into(),
            "https://192.168.1.42:17820/".into(),
        ];
        let summary = peer_route_summary(&ep);
        assert_eq!(summary[0].kind, "local_network");
        assert_eq!(summary[1].kind, "tailscale");

        let client = Client::new(build_routes(&ep, None)?);
        assert!(client.last_route().is_none());
        let table = client.route_table();
        assert_eq!(table.len(), 2);
        assert_eq!(table[0].kind, "local_network");
        assert_eq!(table[1].kind, "tailscale");
        Ok(())
    }

    #[test]
    fn rotate_certificate_preserves_permanent_server_name() -> Result<()> {
        let dir = tempfile::tempdir()?;
        config::init(dir.path(), "Rotate Mac".into(), 17825)?;
        let (mut c, _) = config::load(dir.path())?;
        c.auto_network = true;
        c.network_addresses = vec!["127.0.0.1".parse()?];
        let before = endpoint(dir.path(), &c)?;
        let rotated = rotate_certificate(dir.path(), &c)?;
        let after = endpoint(dir.path(), &c)?;
        assert_ne!(before.certificate, rotated);
        assert_eq!(after.certificate, rotated);
        assert_eq!(before.server_name, after.server_name);
        after.validate()?;
        Ok(())
    }
}
