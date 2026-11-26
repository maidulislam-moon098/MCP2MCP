//! Human-confirmed certificate enrollment. The bootstrap listener serves only
//! public pairing metadata; it cannot execute tasks or approve a pairing.
use crate::{
    a2a::{self, PeerEndpoint},
    config::{self, Config, Peer},
    model::{id, now},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::StatusCode,
    routing::{get, post},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use libp2p_identity::{Keypair, PublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spake2::{Ed25519Group, Identity as SpakeIdentity, Password, Spake2};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc};

const WORDS: [&str; 256] = [
    "ACORN", "AGATE", "ALDER", "ALPHA", "AMBER", "ANCHOR", "ANVIL", "APEX", "APPLE", "APRIL",
    "ARBOR", "ARCH", "ARGON", "ARROW", "ASPEN", "ASTER", "ATLAS", "ATOM", "AUGUST", "AURORA",
    "AUTUMN", "AVENUE", "AZURE", "BADGE", "BAKER", "BALSA", "BAMBOO", "BANJO", "BARLEY", "BASALT",
    "BASIN", "BEACON", "BERYL", "BIRCH", "BISON", "BLADE", "BLAZE", "BLOOM", "BOARD", "BONFIRE",
    "BREEZE", "BRICK", "BRIDGE", "BROOK", "BRONZE", "BRUSH", "BUCKLE", "SUMMIT", "CABIN", "CABLE",
    "CACTUS", "CAMEO", "CANAL", "CANDLE", "CANOE", "CANYON", "CARBON", "CARGO", "CARPET", "CASTLE",
    "CEDAR", "CELLO", "CHALK", "CHARM", "CHART", "CHERRY", "CHESS", "CHIME", "CHROME", "CIDER",
    "CIRCLE", "CITRUS", "CLIFF", "CLOCK", "CLOUD", "CLOVER", "COBALT", "COMET", "COMPASS",
    "COPPER", "CORAL", "COTTON", "CRANE", "CRATER", "CREEK", "CREST", "CRICKET", "CROWN",
    "CRYSTAL", "CYPRESS", "DAGGER", "DAHLIA", "DAISY", "DANCER", "DAWN", "DELTA", "DESERT", "DIAL",
    "DIAMOND", "DOLPHIN", "DOME", "DRAGON", "DRIFT", "DRUM", "DUNE", "EAGLE", "EARTH", "EBONY",
    "ECHO", "ECLIPSE", "ELDER", "ELM", "EMBER", "EMERALD", "ENGINE", "EPOCH", "FALCON", "FEATHER",
    "FENNEL", "FERN", "FIELD", "FINCH", "FJORD", "FLAME", "FLINT", "FLORA", "FLUTE", "FOAM",
    "FOREST", "FORGE", "FOSSIL", "FOUNTAIN", "FROST", "GALAXY", "GARDEN", "GARNET", "GATE",
    "GAZELLE", "GEYSER", "GLACIER", "GLADE", "GLASS", "GLOBE", "GRANITE", "GROVE", "GUITAR",
    "HAMMER", "HARBOR", "HARVEST", "HAWK", "HAZEL", "HEARTH", "HEATHER", "HELM", "HERON", "HILL",
    "HOLLY", "HONEY", "HORIZON", "INDIGO", "INLET", "IRIS", "IRON", "ISLAND", "IVORY", "JADE",
    "JASPER", "JET", "JUNIPER", "KAYAK", "KESTREL", "KERNEL", "KETTLE", "KEY", "LAGOON", "LAKE",
    "LANTERN", "LARCH", "LARK", "LASER", "LAUREL", "LAVA", "LEAF", "LEDGE", "LEMON", "LILAC",
    "LILY", "LIME", "LINEN", "LION", "LOTUS", "LUNAR", "LYRE", "MAGNET", "MANGO", "MAPLE",
    "MARBLE", "MARCH", "MARINE", "MEADOW", "MELODY", "MERCURY", "MESA", "METEOR", "MINT", "MIRROR",
    "MIST", "MONARCH", "MOON", "MOSS", "MOUNTAIN", "MYRTLE", "NEBULA", "NECTAR", "NICKEL", "NORTH",
    "NUTMEG", "OAK", "OASIS", "OCEAN", "OLIVE", "ONYX", "OPAL", "ORANGE", "ORBIT", "ORCHID",
    "OSPREY", "OTTER", "OWL", "PALM", "PANDA", "PANTHER", "PAPER", "PEACH", "PEARL", "PEBBLE",
    "PELICAN", "PEPPER", "PHOENIX", "PIANO", "PRISM", "PULSE", "QUARTZ", "RAVEN", "REEF", "RIDGE",
    "RIVER", "ROBIN", "ROCKET", "ROSE", "RUBY", "SAFFRON", "SAGE", "SAIL", "SALMON", "SEVEN",
];

/// Deterministically derive a 3-word uppercase verification phrase
/// (e.g. `MAPLE · RIVER · SEVEN`) from the authenticated pairing fingerprint.
pub fn verification_phrase(fingerprint: &str) -> String {
    let hash = blake3::hash(fingerprint.as_bytes());
    let b = hash.as_bytes();
    format!(
        "{} · {} · {}",
        WORDS[b[0] as usize], WORDS[b[1] as usize], WORDS[b[2] as usize]
    )
}

pub fn normalize_short_code(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_uppercase)
        .collect()
}

fn generate_short_code() -> String {
    const ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    let raw = uuid::Uuid::new_v4();
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(9);
    for (i, b) in bytes.iter().take(8).enumerate() {
        if i == 4 {
            out.push('-');
        }
        out.push(ALPHABET[(*b as usize) % ALPHABET.len()] as char);
    }
    out
}

fn pake_mac(shared_key: &[u8], role: &str, client: &Offer, server: &Offer) -> Result<String> {
    let mut key = [0u8; 32];
    let derived = blake3::hash(shared_key);
    key.copy_from_slice(derived.as_bytes());
    let transcript = serde_json::to_vec(&json!({
        "domain": "fabric/pake-mac/v1",
        "role": role,
        "client_id": client.id,
        "client_key": client.public_key,
        "client_cert": client.endpoint.certificate,
        "server_id": server.id,
        "server_key": server.public_key,
        "server_cert": server.endpoint.certificate,
    }))?;
    Ok(blake3::keyed_hash(&key, &transcript).to_hex().to_string())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub name: String,
    pub id: String,
    pub public_key: String,
    pub endpoint: PeerEndpoint,
    pub pairing: PeerEndpoint,
}
impl Offer {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty()
                && self.name.len() <= 80
                && !self.name.chars().any(char::is_control),
            "invalid computer name"
        );
        let public = PublicKey::try_decode_protobuf(&STANDARD.decode(&self.public_key)?)?;
        ensure!(
            public.to_peer_id().to_string() == self.id,
            "device key does not match identity"
        );
        self.endpoint.validate()?;
        self.pairing.validate()?;
        ensure!(
            self.endpoint.certificate == self.pairing.certificate
                && self.endpoint.server_name == self.pairing.server_name,
            "pairing identity mismatch"
        );
        for url in self.endpoint.urls.iter().chain(&self.pairing.urls) {
            let url = reqwest::Url::parse(url)?;
            let ip: IpAddr = url.host_str().context("missing host")?.parse()?;
            ensure!(
                crate::discovery::permitted(ip),
                "pairing requires a local network or Tailscale address"
            );
        }
        Ok(())
    }
    pub fn code(&self) -> Result<String> {
        Ok(format!(
            "FABRIC3-{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(
                &json!({"offer":self,"expires_at":now()+600})
            )?)
        ))
    }
    pub fn from_code(code: &str) -> Result<Self> {
        ensure!(code.len() < 16384, "invitation too large");
        let value: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD.decode(
                code.trim()
                    .strip_prefix("FABRIC3-")
                    .context("paste a FABRIC3 invitation")?,
            )?,
        )?;
        ensure!(
            value["expires_at"]
                .as_i64()
                .is_some_and(|t| t > now() && t <= now() + 600),
            "Invitation expired. Copy a fresh invitation from the other computer."
        );
        let offer: Self = serde_json::from_value(value["offer"].clone())?;
        offer.validate()?;
        Ok(offer)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertificateRenewal {
    pub peer_id: String,
    pub name: String,
    pub public_key: String,
    pub new_certificate: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
    pub timestamp: i64,
    pub signature: String,
}

impl CertificateRenewal {
    fn body(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&json!({
            "domain": "fabric/cert-renewal/v1",
            "peer_id": self.peer_id,
            "name": self.name,
            "public_key": self.public_key,
            "new_certificate": self.new_certificate,
            "urls": self.urls,
            "timestamp": self.timestamp,
        }))?)
    }

    pub fn sign(
        key: &Keypair,
        name: &str,
        new_certificate: &str,
        urls: Vec<String>,
    ) -> Result<Self> {
        let peer_id = key.public().to_peer_id().to_string();
        let public_key = STANDARD.encode(key.public().encode_protobuf());
        let mut renewal = Self {
            peer_id,
            name: name.to_owned(),
            public_key,
            new_certificate: new_certificate.to_owned(),
            urls,
            timestamp: now(),
            signature: String::new(),
        };
        renewal.signature = STANDARD.encode(key.sign(&renewal.body()?)?);
        Ok(renewal)
    }

    pub fn verify(&self, c: &Config) -> Result<()> {
        let public = PublicKey::try_decode_protobuf(&STANDARD.decode(&self.public_key)?)?;
        ensure!(
            public.to_peer_id().to_string() == self.peer_id,
            "renewal public key does not match peer identity"
        );
        ensure!(
            (now() - 600..=now() + 600).contains(&self.timestamp),
            "certificate renewal expired"
        );
        ensure!(self.new_certificate.len() < 16384, "certificate too large");
        reqwest::Certificate::from_der(&STANDARD.decode(&self.new_certificate)?)?;
        ensure!(
            public.verify(&self.body()?, &STANDARD.decode(&self.signature)?),
            "invalid certificate renewal signature"
        );
        if c.peers
            .iter()
            .any(|p| p.name == self.name && p.id != self.peer_id)
        {
            anyhow::bail!(
                "replacement identity for '{}' requires explicit human re-confirmation",
                self.name
            );
        }
        ensure!(
            c.peers.iter().any(|p| p.id == self.peer_id),
            "peer is not paired; explicit human pairing required"
        );
        Ok(())
    }
}

pub fn apply_certificate_renewal(c: &mut Config, renewal: &CertificateRenewal) -> Result<()> {
    renewal.verify(c)?;
    let peer = c
        .peers
        .iter_mut()
        .find(|p| p.id == renewal.peer_id)
        .context("peer not found")?;
    let ep = peer.a2a.as_mut().context("peer has no A2A endpoint")?;
    ep.certificate = renewal.new_certificate.clone();
    if !renewal.urls.is_empty() {
        ep.urls = renewal.urls.clone();
    }
    ep.validate()?;
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    id: String,
    from: Offer,
    to: String,
    to_certificate: String,
    expires_at: i64,
    signature: String,
}
impl Proposal {
    fn body(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(
            &json!({"domain":"fabric/pair/v1","id":self.id,"from":self.from,"to":self.to,"certificate":self.to_certificate,"expires":self.expires_at}),
        )?)
    }
    fn fingerprint(&self) -> Result<String> {
        Ok(blake3::hash(&self.body()?).to_hex().to_string())
    }
    fn verify(&self, own: &Offer) -> Result<()> {
        uuid::Uuid::parse_str(&self.id)?;
        self.from.validate()?;
        ensure!(
            self.from.id != own.id
                && self.to == own.id
                && self.to_certificate == own.endpoint.certificate,
            "wrong pairing recipient"
        );
        ensure!(
            self.expires_at > now() && self.expires_at <= now() + 600,
            "pairing expired"
        );
        let key = PublicKey::try_decode_protobuf(&STANDARD.decode(&self.from.public_key)?)?;
        ensure!(
            key.verify(&self.body()?, &STANDARD.decode(&self.signature)?),
            "invalid pairing signature"
        );
        Ok(())
    }
}
fn approval_body(p: &Proposal) -> Result<Vec<u8>> {
    Ok(format!("fabric/pair/approval/v1:{}", p.fingerprint()?).into_bytes())
}
#[derive(Clone)]
struct Record {
    proposal: Proposal,
    remote: Offer,
    inbound: bool,
    approved: bool,
    projects: Vec<String>,
    remote_approval: Option<String>,
    delivered: bool,
    complete: bool,
    denied: bool,
    error: Option<String>,
    next: Instant,
    inflight: bool,
}
impl Record {
    fn view(&self) -> Value {
        let fingerprint = self.proposal.fingerprint().unwrap_or_default();
        let verification = verification_phrase(&fingerprint);
        let state = if self.complete {
            "paired"
        } else if self.denied {
            "declined"
        } else if self.proposal.expires_at <= now() {
            "expired"
        } else if !self.delivered {
            "contacting"
        } else if self.approved {
            "waiting_for_confirmation"
        } else {
            "needs_confirmation"
        };
        json!({
            "id": self.proposal.id,
            "peer_id": self.remote.id,
            "name": self.remote.name,
            "inbound": self.inbound,
            "verification": verification,
            "verification_phrase": verification,
            "digest": fingerprint,
            "state": state,
            "approved_here": self.approved,
            "approved_there": self.remote_approval.is_some(),
            "expires_at": self.proposal.expires_at,
            "error": self.error
        })
    }
}

#[derive(Clone, Debug)]
pub struct Invitation {
    pub display_code: String,
    pub secret: String,
    pub expires_at: i64,
    pub attempts: u32,
    pub consumed: bool,
}

#[derive(Clone)]
struct PakeSession {
    from: Offer,
    shared_key: Vec<u8>,
    expires_at: i64,
}

struct Shared {
    own: Offer,
    key: Keypair,
    records: HashMap<String, Record>,
    invitation: Option<Invitation>,
    pake_sessions: HashMap<String, PakeSession>,
    pending_renewals: Vec<CertificateRenewal>,
}

impl Shared {
    fn issue_invitation(&mut self) -> Invitation {
        let display_code = generate_short_code();
        let inv = Invitation {
            secret: normalize_short_code(&display_code),
            display_code,
            expires_at: now() + 600,
            attempts: 0,
            consumed: false,
        };
        self.invitation = Some(inv.clone());
        self.pake_sessions.clear();
        inv
    }

    fn pake_init(&mut self, from: Offer, msg_a: &[u8]) -> Result<(String, Vec<u8>, Offer)> {
        from.validate()?;
        ensure!(from.id != self.own.id, "cannot pair with this computer");
        let invite = self
            .invitation
            .as_mut()
            .context("no active invitation on this computer")?;
        ensure!(invite.expires_at > now(), "invitation expired");
        ensure!(!invite.consumed, "invitation already used");
        ensure!(
            invite.attempts < 5,
            "invitation locked after too many failed attempts"
        );
        self.pake_sessions.retain(|_, s| s.expires_at > now());
        ensure!(self.pake_sessions.len() < 16, "too many PAKE sessions");
        let (spake_b, msg_b) = Spake2::<Ed25519Group>::start_b(
            &Password::new(invite.secret.as_bytes()),
            &SpakeIdentity::new(from.id.as_bytes()),
            &SpakeIdentity::new(self.own.id.as_bytes()),
        );
        let shared_key = spake_b
            .finish(msg_a)
            .map_err(|_| anyhow::anyhow!("invalid PAKE message"))?;
        let sid = id();
        self.pake_sessions.insert(
            sid.clone(),
            PakeSession {
                from,
                shared_key,
                expires_at: now() + 60,
            },
        );
        Ok((sid, msg_b, self.own.clone()))
    }

    fn pake_confirm(
        &mut self,
        session_id: &str,
        client_mac: &str,
        proposal: Proposal,
    ) -> Result<String> {
        let session = self
            .pake_sessions
            .remove(session_id)
            .context("PAKE session not found or expired")?;
        ensure!(session.expires_at > now(), "PAKE session expired");
        let invite = self
            .invitation
            .as_mut()
            .context("no active invitation on this computer")?;
        ensure!(invite.expires_at > now(), "invitation expired");
        ensure!(!invite.consumed, "invitation already used");
        ensure!(
            invite.attempts < 5,
            "invitation locked after too many failed attempts"
        );
        let expected_client = pake_mac(&session.shared_key, "client", &session.from, &self.own)?;
        if client_mac != expected_client {
            invite.attempts = invite.attempts.saturating_add(1);
            if invite.attempts >= 5 {
                anyhow::bail!("invitation locked after too many failed attempts");
            }
            anyhow::bail!("invalid invitation code");
        }
        proposal.verify(&self.own)?;
        ensure!(
            proposal.from.id == session.from.id
                && proposal.from.public_key == session.from.public_key,
            "PAKE identity mismatch"
        );
        self.records.retain(|_, r| r.proposal.expires_at > now());
        ensure!(self.records.len() < 8, "too many requests; retry later");
        invite.consumed = true;
        let server_mac = pake_mac(&session.shared_key, "server", &session.from, &self.own)?;
        let record = Record {
            remote: proposal.from.clone(),
            proposal,
            inbound: true,
            approved: false,
            projects: vec![],
            remote_approval: None,
            delivered: true,
            complete: false,
            denied: false,
            error: None,
            next: Instant::now(),
            inflight: false,
        };
        self.records.insert(record.proposal.id.clone(), record);
        Ok(server_mac)
    }
}

#[derive(Clone)]
struct Api {
    shared: Arc<Mutex<Shared>>,
}
async fn offer(State(s): State<Api>) -> Json<Offer> {
    Json(s.shared.lock().unwrap().own.clone())
}
async fn submit(State(s): State<Api>, Json(p): Json<Proposal>) -> (StatusCode, Json<Value>) {
    let result = (|| -> Result<Value> {
        let mut state = s
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("pairing service unavailable"))?;
        p.verify(&state.own)?;
        if let Some(old) = state.records.get(&p.id) {
            ensure!(
                old.proposal.fingerprint()? == p.fingerprint()?,
                "pairing request changed"
            );
            ensure!(!old.denied, "pairing declined");
            return Ok(json!({"accepted":true}));
        }
        state.records.retain(|_, r| r.proposal.expires_at > now());
        ensure!(state.records.len() < 8, "too many requests; retry later");
        let record = Record {
            remote: p.from.clone(),
            proposal: p,
            inbound: true,
            approved: false,
            projects: vec![],
            remote_approval: None,
            delivered: true,
            complete: false,
            denied: false,
            error: None,
            next: Instant::now(),
            inflight: false,
        };
        state.records.insert(record.proposal.id.clone(), record);
        Ok(json!({"accepted":true}))
    })();
    match result {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        ),
    }
}
async fn pake(State(s): State<Api>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let result = (|| -> Result<Value> {
        let mut state = s
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("pairing service unavailable"))?;
        match body["step"].as_str() {
            Some("init") => {
                let from: Offer = serde_json::from_value(body["from"].clone())?;
                let msg_a = STANDARD.decode(body["msg"].as_str().context("missing msg")?)?;
                let (sid, msg_b, own) = state.pake_init(from, &msg_a)?;
                Ok(json!({
                    "session_id": sid,
                    "msg": STANDARD.encode(msg_b),
                    "offer": own,
                }))
            }
            Some("confirm") => {
                let sid = body["session_id"].as_str().context("missing session_id")?;
                let client_mac = body["client_mac"].as_str().context("missing client_mac")?;
                let proposal: Proposal = serde_json::from_value(body["proposal"].clone())?;
                let server_mac = state.pake_confirm(sid, client_mac, proposal)?;
                Ok(json!({
                    "accepted": true,
                    "server_mac": server_mac,
                }))
            }
            _ => anyhow::bail!("invalid PAKE step"),
        }
    })();
    match result {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        ),
    }
}
async fn renew(
    State(s): State<Api>,
    Json(renewal): Json<CertificateRenewal>,
) -> (StatusCode, Json<Value>) {
    let result = (|| -> Result<Value> {
        let mut state = s
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("pairing service unavailable"))?;
        ensure!(state.pending_renewals.len() < 16, "too many renewals");
        state.pending_renewals.push(renewal);
        Ok(json!({"queued": true}))
    })();
    match result {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        ),
    }
}
async fn status(
    State(s): State<Api>,
    RoutePath(id): RoutePath<String>,
) -> (StatusCode, Json<Value>) {
    let result = (|| -> Result<Value> {
        let state = s
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("pairing unavailable"))?;
        let record = state.records.get(&id).context("request not found")?;
        ensure!(record.proposal.expires_at > now(), "pairing expired");
        let signature = if record.approved && !record.denied {
            Some(STANDARD.encode(state.key.sign(&approval_body(&record.proposal)?)?))
        } else {
            None
        };
        Ok(json!({"approval":signature,"declined":record.denied}))
    })();
    match result {
        Ok(v) => (StatusCode::OK, Json(v)),
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({"error":e.to_string()}))),
    }
}
struct Update {
    id: String,
    result: Result<Option<String>>,
}
pub struct Pairing {
    dir: PathBuf,
    shared: Arc<Mutex<Shared>>,
    handles: Vec<tokio::task::JoinHandle<()>>,
    tx: mpsc::Sender<Update>,
    rx: mpsc::Receiver<Update>,
    jobs: tokio::task::JoinSet<()>,
    pub discovery: Option<crate::discovery::Discovery>,
    pub discovery_error: Option<String>,
}
impl Drop for Pairing {
    fn drop(&mut self) {
        for h in &self.handles {
            h.abort();
        }
    }
}
async fn exchange(endpoint: &PeerEndpoint, path: &str, body: Option<&Value>) -> Result<Value> {
    let mut last = anyhow::anyhow!("no route to computer");
    for (http, url) in a2a::http_routes(endpoint, None)? {
        let result = async {
            let req = if let Some(body) = body {
                http.post(format!("{url}{path}")).json(body)
            } else {
                http.get(format!("{url}{path}"))
            };
            let response = req.send().await?;
            let status = response.status();
            let mut bytes = Vec::new();
            let mut response = response;
            while let Some(c) = response.chunk().await? {
                ensure!(bytes.len() + c.len() <= 32768, "pairing response too large");
                bytes.extend_from_slice(&c);
            }
            let val: Value = serde_json::from_slice(&bytes)?;
            if !status.is_success() {
                if let Some(err) = val["error"].as_str() {
                    anyhow::bail!("{err}");
                }
                anyhow::bail!("HTTP {status}");
            }
            Ok(val)
        }
        .await;
        match result {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// One shared runtime for blocking HTTP calls, built once instead of per request.
pub(crate) fn blocking_runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("shared blocking runtime")
    })
}

fn exchange_blocking(endpoint: PeerEndpoint, path: String, body: Option<Value>) -> Result<Value> {
    std::thread::spawn(move || {
        blocking_runtime().block_on(exchange(&endpoint, &path, body.as_ref()))
    })
    .join()
    .map_err(|_| anyhow::anyhow!("pairing exchange thread panicked"))?
}

fn normalize_pairing_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") {
        let u = reqwest::Url::parse(trimmed)?;
        Ok(format!(
            "https://{}:{}/",
            u.host_str().context("missing host")?,
            u.port_or_known_default().unwrap_or(7801)
        ))
    } else {
        let u = reqwest::Url::parse(&format!("https://{trimmed}/"))?;
        Ok(format!(
            "https://{}:{}/",
            u.host_str().context("missing host")?,
            u.port_or_known_default().unwrap_or(7801)
        ))
    }
}

fn parse_short_code_and_urls(
    raw_code: &str,
    explicit_addr: Option<&str>,
    discovery: Option<&crate::discovery::Discovery>,
) -> Result<(String, Vec<String>)> {
    let trimmed = raw_code.trim();
    if let Some((addr_part, code_part)) = trimmed.rsplit_once('#') {
        let url = normalize_pairing_url(addr_part)?;
        return Ok((normalize_short_code(code_part), vec![url]));
    }
    let secret = normalize_short_code(trimmed);
    ensure!(
        secret.len() >= 6 && secret.len() <= 32,
        "invalid short invitation code"
    );
    if let Some(addr) = explicit_addr {
        return Ok((secret, vec![normalize_pairing_url(addr)?]));
    }
    if let Some(d) = discovery {
        let urls: Vec<String> = d.candidates().into_iter().flat_map(|c| c.urls).collect();
        if !urls.is_empty() {
            return Ok((secret, urls));
        }
    }
    anyhow::bail!("Provide the other computer's address or use the compact invitation code")
}

impl Pairing {
    pub async fn start(dir: &Path, c: &Config) -> Result<Option<Self>> {
        if c.transport != "a2a" || !c.auto_network {
            return Ok(None);
        }
        let _ = rustls::crypto::ring::default_provider().install_default();
        let (_, key) = config::load(dir)?;
        let identity = a2a::identity(dir, c)?;
        let endpoint = a2a::endpoint(dir, c)?;
        let addresses = a2a::listen_addresses(c)?;
        let preferred = addresses[0].port().checked_add(1).unwrap_or(0);
        let first =
            match tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, preferred)).await {
                Ok(l) => l,
                Err(_) => tokio::net::TcpListener::bind("127.0.0.1:0").await?,
            };
        let port = first.local_addr()?.port();
        let mut bound = vec![first];
        for addr in &addresses {
            if addr.ip().is_loopback() {
                continue;
            }
            bound.push(tokio::net::TcpListener::bind(SocketAddr::new(addr.ip(), port)).await?);
        }
        let pairing = PeerEndpoint {
            urls: bound
                .iter()
                .map(|l| Ok(format!("https://{}/", l.local_addr()?)))
                .collect::<Result<_>>()?,
            ..endpoint.clone()
        };
        let own = Offer {
            name: c.name.clone(),
            id: key.public().to_peer_id().to_string(),
            public_key: STANDARD.encode(key.public().encode_protobuf()),
            endpoint,
            pairing,
        };
        own.validate()?;
        let shared = Arc::new(Mutex::new(Shared {
            own: own.clone(),
            key,
            records: HashMap::new(),
            invitation: None,
            pake_sessions: HashMap::new(),
            pending_renewals: Vec::new(),
        }));
        let tls = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![rustls::pki_types::CertificateDer::from(
                    STANDARD.decode(&identity.certificate)?,
                )],
                rustls::pki_types::PrivatePkcs8KeyDer::from(STANDARD.decode(&identity.key)?).into(),
            )?;
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let app = Router::new()
            .route("/pair/offer", get(offer))
            .route("/pair/request", post(submit))
            .route("/pair/pake", post(pake))
            .route("/pair/renew", post(renew))
            .route("/pair/status/{id}", get(status))
            .layer(DefaultBodyLimit::max(16384))
            .with_state(Api {
                shared: shared.clone(),
            });
        let limit = Arc::new(Semaphore::new(16));
        let mut handles = Vec::new();
        for listener in bound {
            let (acceptor, app, limit) = (acceptor.clone(), app.clone(), limit.clone());
            handles.push(tokio::spawn(async move{let mut jobs=tokio::task::JoinSet::new();loop {tokio::select! {
                Some(_)=jobs.join_next(),if !jobs.is_empty()=>{},
                connection=listener.accept()=>{let Ok((socket,_))=connection else{break};let Ok(permit)=limit.clone().try_acquire_owned() else{continue};let (acceptor,app)=(acceptor.clone(),app.clone());jobs.spawn(async move{let _permit=permit;let Ok(Ok(tls))=tokio::time::timeout(Duration::from_secs(3),acceptor.accept(socket)).await else{return};let builder=hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());let _=tokio::time::timeout(Duration::from_secs(10),builder.serve_connection(hyper_util::rt::TokioIo::new(tls),hyper_util::service::TowerToHyperService::new(app))).await;});}
            }}}));
        }
        let (tx, rx) = mpsc::channel(32);
        let mut discovery = crate::discovery::Discovery::new().ok();
        let mut discovery_error = if own.pairing.urls.iter().all(|u| {
            reqwest::Url::parse(u)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .is_some_and(|h| h == "127.0.0.1")
        }) {
            Some(
                "No local network IPv4 address is available. Connect Wi-Fi, Ethernet or Tailscale."
                    .to_owned(),
            )
        } else {
            None
        };
        if let Some(d) = &mut discovery {
            if let Err(e) = d.advertise(&own) {
                discovery_error = Some(e.to_string());
            }
        } else {
            discovery_error =
                Some("Nearby discovery could not start. Use an invitation instead.".into());
        }
        Ok(Some(Self {
            dir: dir.to_path_buf(),
            shared,
            handles,
            tx,
            rx,
            jobs: tokio::task::JoinSet::new(),
            discovery,
            discovery_error,
        }))
    }
    pub fn command(&mut self, c: &Config, action: &str, args: &Value) -> Result<Value> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("pairing unavailable"))?;
        match action {
            "pairing_list" => {
                if let Some(d) = &mut self.discovery {
                    d.poll(&state.own.id);
                }
                let routes: HashMap<String, Vec<a2a::RouteStatus>> = c
                    .peers
                    .iter()
                    .filter_map(|p| {
                        p.a2a
                            .as_ref()
                            .map(|ep| (p.id.clone(), a2a::peer_route_summary(ep)))
                    })
                    .collect();
                Ok(json!({
                    "requests": state.records.values().map(Record::view).collect::<Vec<_>>(),
                    "nearby": self.discovery.as_ref().map(|d| d.candidates()).unwrap_or_default(),
                    "discovery_error": self.discovery_error,
                    "routes": routes,
                    "readiness": crate::onboarding::readiness_checklist(Some(&self.dir), c),
                    "environment": crate::onboarding::inspect_environment(Some(&self.dir)),
                }))
            }
            "pairing_invite" => {
                if args["renew"] == true {
                    let new_cert = a2a::rotate_certificate(&self.dir, c)?;
                    state.own.endpoint.certificate = new_cert.clone();
                    state.own.pairing.certificate = new_cert.clone();
                    let renewal = CertificateRenewal::sign(
                        &state.key,
                        &state.own.name,
                        &new_cert,
                        state.own.endpoint.urls.clone(),
                    )?;
                    return Ok(json!({
                        "renewed": true,
                        "certificate": new_cert,
                        "renewal": renewal,
                    }));
                }
                let inv = state.issue_invitation();
                let primary_url = state
                    .own
                    .pairing
                    .urls
                    .iter()
                    .find(|u| !u.contains("127.0.0.1"))
                    .or_else(|| state.own.pairing.urls.first())
                    .cloned()
                    .unwrap_or_default();
                let host_port = reqwest::Url::parse(&primary_url)
                    .ok()
                    .and_then(|u| {
                        Some(format!(
                            "{}:{}",
                            u.host_str()?,
                            u.port_or_known_default().unwrap_or(7801)
                        ))
                    })
                    .unwrap_or_default();
                let compact_code = if host_port.is_empty() {
                    inv.display_code.clone()
                } else {
                    format!("{host_port}#{}", inv.display_code)
                };
                Ok(json!({
                    "code": state.own.code()?,
                    "short_code": inv.display_code,
                    "compact_code": compact_code,
                    "address": primary_url,
                    "expires_at": inv.expires_at,
                }))
            }
            "pairing_connect" => {
                if let Some(refresh_peer) = args["refresh_peer"].as_str() {
                    let addr = args["address"]
                        .as_str()
                        .context("address required for route refresh")?;
                    let url = normalize_pairing_url(addr)?;
                    let fetched =
                        crate::discovery::fetch_offer_blocking(&[url], Duration::from_secs(3))?;
                    ensure!(
                        fetched.id == refresh_peer,
                        "refreshed endpoint belongs to a different peer"
                    );
                    let mut next = c.clone();
                    let peer = next
                        .peers
                        .iter_mut()
                        .find(|p| p.id == refresh_peer)
                        .context("peer is not paired")?;
                    let ep = peer.a2a.as_mut().context("peer has no A2A endpoint")?;
                    ensure!(
                        ep.certificate == fetched.endpoint.certificate
                            && ep.server_name == fetched.endpoint.server_name,
                        "peer certificate changed; signed renewal required"
                    );
                    let mut merged = fetched.endpoint.urls.clone();
                    for old_url in &ep.urls {
                        if merged.len() < 8 && !merged.contains(old_url) {
                            merged.push(old_url.clone());
                        }
                    }
                    ep.urls = merged;
                    let urls = ep.urls.clone();
                    let routes = a2a::peer_route_summary(ep);
                    config::save(&self.dir, &next)?;
                    return Ok(json!({
                        "refreshed": true,
                        "peer_id": refresh_peer,
                        "urls": urls,
                        "routes": routes,
                    }));
                }

                state.records.retain(|_, r| r.proposal.expires_at > now());
                ensure!(
                    state.records.len() < 8,
                    "Finish or dismiss existing requests first"
                );
                let short_arg = args["short_code"]
                    .as_str()
                    .or_else(|| args["code"].as_str().filter(|s| !s.starts_with("FABRIC3-")));
                if let Some(raw_short) = short_arg {
                    let (secret, urls) = parse_short_code_and_urls(
                        raw_short,
                        args["address"].as_str(),
                        self.discovery.as_ref(),
                    )?;
                    let remote =
                        crate::discovery::fetch_offer_blocking(&urls, Duration::from_secs(3))?;
                    ensure!(remote.id != state.own.id, "cannot pair with this computer");
                    ensure!(
                        !state
                            .records
                            .values()
                            .any(|r| r.remote.id == remote.id && !r.complete && !r.denied),
                        "A request with this computer is already open"
                    );
                    let (spake_a, msg_a) = Spake2::<Ed25519Group>::start_a(
                        &Password::new(secret.as_bytes()),
                        &SpakeIdentity::new(state.own.id.as_bytes()),
                        &SpakeIdentity::new(remote.id.as_bytes()),
                    );
                    let init_resp = exchange_blocking(
                        remote.pairing.clone(),
                        "pair/pake".into(),
                        Some(json!({
                            "step": "init",
                            "from": state.own,
                            "msg": STANDARD.encode(&msg_a),
                        })),
                    )?;
                    let sid = init_resp["session_id"]
                        .as_str()
                        .context("missing session_id")?
                        .to_owned();
                    let msg_b = STANDARD
                        .decode(init_resp["msg"].as_str().context("missing PAKE response")?)?;
                    let shared_key = spake_a
                        .finish(&msg_b)
                        .map_err(|_| anyhow::anyhow!("PAKE key agreement failed"))?;
                    let client_mac = pake_mac(&shared_key, "client", &state.own, &remote)?;
                    let mut p = Proposal {
                        id: id(),
                        from: state.own.clone(),
                        to: remote.id.clone(),
                        to_certificate: remote.endpoint.certificate.clone(),
                        expires_at: now() + 600,
                        signature: String::new(),
                    };
                    p.signature = STANDARD.encode(state.key.sign(&p.body()?)?);
                    let confirm_resp = exchange_blocking(
                        remote.pairing.clone(),
                        "pair/pake".into(),
                        Some(json!({
                            "step": "confirm",
                            "session_id": sid,
                            "client_mac": client_mac,
                            "proposal": p,
                        })),
                    )?;
                    let expected_server = pake_mac(&shared_key, "server", &state.own, &remote)?;
                    ensure!(
                        confirm_resp["server_mac"].as_str() == Some(expected_server.as_str()),
                        "PAKE server verification failed"
                    );
                    let tid = p.id.clone();
                    state.records.insert(
                        tid.clone(),
                        Record {
                            proposal: p,
                            remote,
                            inbound: false,
                            approved: false,
                            projects: vec![],
                            remote_approval: None,
                            delivered: true,
                            complete: false,
                            denied: false,
                            error: None,
                            next: Instant::now(),
                            inflight: false,
                        },
                    );
                    return Ok(json!({"id": tid}));
                }

                let remote = if let Some(code) = args["code"].as_str() {
                    Offer::from_code(code)?
                } else {
                    let peer = args["peer_id"].as_str().context("computer required")?;
                    let candidate = self
                        .discovery
                        .as_ref()
                        .context("discovery unavailable")?
                        .candidates()
                        .into_iter()
                        .find(|d| d.id == peer)
                        .context("computer no longer available")?;
                    if let Some(offer) = candidate.offer {
                        offer
                    } else {
                        let fetched = crate::discovery::fetch_offer_blocking(
                            &candidate.urls,
                            Duration::from_secs(3),
                        )?;
                        ensure!(fetched.id == peer, "discovered computer identity mismatch");
                        fetched
                    }
                };
                remote.validate()?;
                ensure!(remote.id != state.own.id, "cannot pair with this computer");
                ensure!(
                    !state
                        .records
                        .values()
                        .any(|r| r.remote.id == remote.id && !r.complete && !r.denied),
                    "A request with this computer is already open"
                );
                let mut p = Proposal {
                    id: id(),
                    from: state.own.clone(),
                    to: remote.id.clone(),
                    to_certificate: remote.endpoint.certificate.clone(),
                    expires_at: now() + 600,
                    signature: String::new(),
                };
                p.signature = STANDARD.encode(state.key.sign(&p.body()?)?);
                let tid = p.id.clone();
                state.records.insert(
                    tid.clone(),
                    Record {
                        proposal: p,
                        remote,
                        inbound: false,
                        approved: false,
                        projects: vec![],
                        remote_approval: None,
                        delivered: false,
                        complete: false,
                        denied: false,
                        error: None,
                        next: Instant::now(),
                        inflight: false,
                    },
                );
                Ok(json!({"id":tid}))
            }
            "pairing_decide" => {
                let record = state
                    .records
                    .get_mut(args["id"].as_str().context("id required")?)
                    .context("pairing not found")?;
                ensure!(
                    record.proposal.expires_at > now() && !record.complete && !record.denied,
                    "pairing closed"
                );
                ensure!(
                    args["digest"] == record.proposal.fingerprint()?,
                    "pairing changed; review again"
                );
                match args["decision"].as_str() {
                    Some("approve") => {
                        ensure!(
                            args["verified"] == true,
                            "Confirm that the verification code matches on both computers"
                        );
                        let projects: Vec<String> =
                            serde_json::from_value(args["projects"].clone())?;
                        ensure!(
                            projects.iter().all(|p| c.projects.contains_key(p)),
                            "unknown project"
                        );
                        record.projects = projects;
                        record.approved = true;
                    }
                    Some("deny") => {
                        ensure!(
                            !record.approved,
                            "Already confirmed; revoke the device after pairing to end access"
                        );
                        record.denied = true
                    }
                    _ => anyhow::bail!("invalid decision"),
                };
                Ok(record.view())
            }
            _ => anyhow::bail!("unknown pairing action"),
        }
    }
    pub fn tick(&mut self, dir: &Path, c: &mut Config) -> Result<bool> {
        while let Some(result) = self.jobs.try_join_next() {
            let _ = result;
        }
        let mut state = self
            .shared
            .lock()
            .map_err(|_| anyhow::anyhow!("pairing unavailable"))?;
        if let Some(discovery) = &mut self.discovery {
            discovery.poll(&state.own.id);
        }
        while let Ok(update) = self.rx.try_recv() {
            if let Some(r) = state.records.get_mut(&update.id) {
                r.inflight = false;
                r.next = Instant::now() + Duration::from_secs(2);
                match update.result {
                    Ok(proof) => {
                        r.delivered = true;
                        r.error = None;
                        if let Some(proof) = proof {
                            let key = PublicKey::try_decode_protobuf(
                                &STANDARD.decode(&r.remote.public_key)?,
                            )?;
                            ensure!(
                                key.verify(&approval_body(&r.proposal)?, &STANDARD.decode(&proof)?),
                                "invalid remote confirmation"
                            );
                            r.remote_approval = Some(proof);
                        }
                    }
                    Err(e) => r.error = Some(format!("{e:#}")),
                }
            }
        }
        // A pending settings save belongs to the UI; never overwrite it with
        // a route or pairing update from the older running configuration.
        let disk = config::load(dir)?.0;
        if serde_json::to_value(&disk)? != serde_json::to_value(&*c)? {
            *c = disk;
            return Ok(true);
        }
        let mut changed = false;
        let renewals = std::mem::take(&mut state.pending_renewals);
        for renewal in renewals {
            if apply_certificate_renewal(c, &renewal).is_ok() {
                changed = true;
            }
        }
        if let Some(discovery) = &self.discovery {
            for candidate in discovery.candidates() {
                let Some(offer) = candidate.offer else {
                    continue;
                };
                if let Some(peer) = c.peers.iter_mut().find(|p| p.id == candidate.id)
                    && let Some(ep) = &mut peer.a2a
                    && ep.certificate == offer.endpoint.certificate
                    && ep.server_name == offer.endpoint.server_name
                    && ep.urls != offer.endpoint.urls
                {
                    let mut merged = offer.endpoint.urls.clone();
                    for u in &ep.urls {
                        if merged.len() < 8 && !merged.contains(u) {
                            merged.push(u.clone());
                        }
                    }
                    if ep.urls != merged {
                        ep.urls = merged;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            config::save(dir, c)?;
        }
        for r in state.records.values_mut() {
            if r.proposal.expires_at <= now() || r.denied || r.complete {
                continue;
            }
            if r.approved && r.remote_approval.is_some() {
                ensure!(
                    r.projects.iter().all(|p| c.projects.contains_key(p)),
                    "project grant changed"
                );
                let old = c.peers.iter().find(|p| p.id == r.remote.id);
                let mut peer = if let Some(old) = old {
                    old.clone()
                } else {
                    serde_json::from_value::<Peer>(
                        json!({"id":r.remote.id,"name":r.remote.name,"addresses":[],"allow_projects":[]}),
                    )?
                };
                peer.a2a = Some(r.remote.endpoint.clone());
                peer.allow_projects = r.projects.clone();
                peer.expires_at = None;
                if c.peers
                    .iter()
                    .any(|p| p.id != peer.id && p.name == peer.name)
                {
                    peer.name = format!("{} · {}", peer.name, &peer.id[peer.id.len() - 6..]);
                }
                let mut next = c.clone();
                next.peers.retain(|p| p.id != peer.id);
                next.peers.push(peer);
                config::save(dir, &next)?;
                *c = next;
                r.complete = true;
                changed = true;
                continue;
            }
            if r.inflight || r.next > Instant::now() {
                continue;
            }
            let (p, remote, inbound, tx) = (
                r.proposal.clone(),
                r.remote.clone(),
                r.inbound,
                self.tx.clone(),
            );
            r.inflight = true;
            self.jobs.spawn(async move {
                let tid = p.id.clone();
                let result = tokio::time::timeout(Duration::from_secs(10), async {
                    if !inbound {
                        exchange(
                            &remote.pairing,
                            "pair/request",
                            Some(&serde_json::to_value(&p)?),
                        )
                        .await?;
                    }
                    let value =
                        exchange(&remote.pairing, &format!("pair/status/{}", p.id), None).await?;
                    ensure!(
                        value["declined"] != true,
                        "The other computer declined this request"
                    );
                    Ok(value["approval"].as_str().map(str::to_owned))
                })
                .await
                .unwrap_or_else(|_| {
                    Err(anyhow::anyhow!(
                        "Computer did not respond. Check its connection."
                    ))
                });
                let _ = tx.send(Update { id: tid, result }).await;
            });
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn device(name: &str) -> Result<(tempfile::TempDir, Keypair, Offer)> {
        let dir = tempfile::tempdir()?;
        config::init(dir.path(), name.into(), 17800)?;
        let (c, key) = config::load(dir.path())?;
        let endpoint = a2a::endpoint(dir.path(), &c)?;
        let offer = Offer {
            name: name.into(),
            id: key.public().to_peer_id().to_string(),
            public_key: STANDARD.encode(key.public().encode_protobuf()),
            pairing: endpoint.clone(),
            endpoint,
        };
        Ok((dir, key, offer))
    }
    #[test]
    fn proposals_bind_identity_certificate_recipient_and_expiry() -> Result<()> {
        let (_a, key, a) = device("Mac A")?;
        let (_b, _, b) = device("Mac B")?;
        let mut proposal = Proposal {
            id: id(),
            from: a,
            to: b.id.clone(),
            to_certificate: b.endpoint.certificate.clone(),
            expires_at: now() + 60,
            signature: String::new(),
        };
        proposal.signature = STANDARD.encode(key.sign(&proposal.body()?)?);
        proposal.verify(&b)?;
        let digest = proposal.fingerprint()?;
        let phrase = verification_phrase(&digest);
        assert_eq!(phrase.split(" · ").count(), 3);
        let mut changed = proposal.clone();
        changed.from.name = "Impersonated".into();
        assert!(changed.verify(&b).is_err());
        assert_ne!(changed.fingerprint()?, digest);
        assert_ne!(verification_phrase(&changed.fingerprint()?), phrase);
        let mut changed = proposal.clone();
        changed.to_certificate = "different".into();
        assert!(changed.verify(&b).is_err());
        let mut changed = proposal.clone();
        changed.expires_at = now() - 1;
        assert!(changed.verify(&b).is_err());
        let mut changed = proposal;
        changed.from.public_key = b.public_key.clone();
        assert!(changed.verify(&b).is_err());
        Ok(())
    }
    #[test]
    fn invitations_expire_and_metadata_cannot_replace_a_device_key() -> Result<()> {
        let (_a, _, offer) = device("Mac A")?;
        let decoded = Offer::from_code(&offer.code()?)?;
        assert_eq!(decoded.id, offer.id);
        let expired = format!(
            "FABRIC3-{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(
                &json!({"offer":offer,"expires_at":now()-1})
            )?)
        );
        assert!(Offer::from_code(&expired).is_err());
        let mut changed = offer;
        changed.id = "unverified".into();
        assert!(changed.validate().is_err());
        Ok(())
    }

    #[test]
    fn spake2_short_code_enforces_attempts_expiry_and_single_use() -> Result<()> {
        let (_dir_a, key_a, offer_a) = device("Alice Mac")?;
        let (_dir_b, key_b, offer_b) = device("Bob Linux")?;
        let mut bob = Shared {
            own: offer_b.clone(),
            key: key_b,
            records: HashMap::new(),
            invitation: None,
            pake_sessions: HashMap::new(),
            pending_renewals: Vec::new(),
        };
        let inv = bob.issue_invitation();

        let make_proposal = |from: &Offer, to: &Offer, key: &Keypair| -> Result<Proposal> {
            let mut p = Proposal {
                id: id(),
                from: from.clone(),
                to: to.id.clone(),
                to_certificate: to.endpoint.certificate.clone(),
                expires_at: now() + 600,
                signature: String::new(),
            };
            p.signature = STANDARD.encode(key.sign(&p.body()?)?);
            Ok(p)
        };

        // 5 wrong attempts lock the invitation.
        for attempt in 1..=5 {
            let (spake_wrong, msg_a) = Spake2::<Ed25519Group>::start_a(
                &Password::new(b"WRONGCODE"),
                &SpakeIdentity::new(offer_a.id.as_bytes()),
                &SpakeIdentity::new(offer_b.id.as_bytes()),
            );
            let (sid, msg_b, _) = bob.pake_init(offer_a.clone(), &msg_a)?;
            let shared_wrong = spake_wrong.finish(&msg_b).unwrap();
            let wrong_mac = pake_mac(&shared_wrong, "client", &offer_a, &offer_b)?;
            let prop = make_proposal(&offer_a, &offer_b, &key_a)?;
            let err = bob.pake_confirm(&sid, &wrong_mac, prop).unwrap_err();
            if attempt < 5 {
                assert!(err.to_string().contains("invalid invitation code"));
            } else {
                assert!(err.to_string().contains("locked"));
            }
        }
        // Even with the right code, a locked invitation rejects new attempts.
        let (_, msg_a) = Spake2::<Ed25519Group>::start_a(
            &Password::new(inv.secret.as_bytes()),
            &SpakeIdentity::new(offer_a.id.as_bytes()),
            &SpakeIdentity::new(offer_b.id.as_bytes()),
        );
        assert!(bob.pake_init(offer_a.clone(), &msg_a).is_err());

        // Fresh invitation succeeds once and cannot be reused.
        let inv2 = bob.issue_invitation();
        let (spake_ok, msg_a) = Spake2::<Ed25519Group>::start_a(
            &Password::new(inv2.secret.as_bytes()),
            &SpakeIdentity::new(offer_a.id.as_bytes()),
            &SpakeIdentity::new(offer_b.id.as_bytes()),
        );
        let (sid, msg_b, _) = bob.pake_init(offer_a.clone(), &msg_a)?;
        let shared_ok = spake_ok.finish(&msg_b).unwrap();
        let ok_mac = pake_mac(&shared_ok, "client", &offer_a, &offer_b)?;
        let prop = make_proposal(&offer_a, &offer_b, &key_a)?;
        let server_mac = bob.pake_confirm(&sid, &ok_mac, prop)?;
        assert_eq!(
            server_mac,
            pake_mac(&shared_ok, "server", &offer_a, &offer_b)?
        );
        // Single-use check
        assert!(bob.pake_init(offer_a.clone(), &msg_a).is_err());

        // Expiry check
        let _ = bob.issue_invitation();
        bob.invitation.as_mut().unwrap().expires_at = now() - 1;
        assert!(bob.pake_init(offer_a, &msg_a).is_err());
        Ok(())
    }

    #[test]
    fn signed_certificate_renewal_rotates_same_identity_and_rejects_replacement() -> Result<()> {
        let (dir_a, key_a, offer_a) = device("Workstation A")?;
        let (dir_b, _, _) = device("Workstation B")?;
        let (_, key_impostor, _) = device("Workstation A")?;
        let (mut cfg_b, _) = config::load(dir_b.path())?;
        cfg_b.peers.push(Peer {
            a2a: Some(offer_a.endpoint.clone()),
            allow_operations: vec!["tasks".into()],
            task_scope: vec![],
            allow_approvals: false,
            expires_at: None,
            name: offer_a.name.clone(),
            id: offer_a.id.clone(),
            addresses: vec![],
            allow_projects: vec![],
        });

        let (cfg_a, _) = config::load(dir_a.path())?;
        let new_cert = a2a::rotate_certificate(dir_a.path(), &cfg_a)?;
        assert_ne!(new_cert, offer_a.endpoint.certificate);

        // Replacement identity with the same computer name is rejected.
        let impostor_renewal = CertificateRenewal::sign(
            &key_impostor,
            &offer_a.name,
            &new_cert,
            offer_a.endpoint.urls.clone(),
        )?;
        let err = apply_certificate_renewal(&mut cfg_b, &impostor_renewal)
            .unwrap_err()
            .to_string();
        assert!(err.contains("replacement identity"), "unexpected: {err}");

        // Valid renewal signed by the pinned Ed25519 identity key succeeds.
        let valid_renewal = CertificateRenewal::sign(
            &key_a,
            &offer_a.name,
            &new_cert,
            vec!["https://127.0.0.1:17999/".into()],
        )?;
        apply_certificate_renewal(&mut cfg_b, &valid_renewal)?;
        let updated = cfg_b.peers[0].a2a.as_ref().unwrap();
        assert_eq!(updated.certificate, new_cert);
        assert_eq!(updated.urls, vec!["https://127.0.0.1:17999/"]);
        Ok(())
    }
}
