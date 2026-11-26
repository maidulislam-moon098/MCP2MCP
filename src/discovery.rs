//! Discovery is a source of untrusted routes, never authority to run work.
use crate::pairing::Offer;
use anyhow::{Context, Result, ensure};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const SERVICE: &str = "_fabric-pair._tcp.local.";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Interface {
    pub name: String,
    pub ip: IpAddr,
    pub kind: String,
}

pub fn permitted(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]))
        }
        _ => false,
    }
}

pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
}

pub fn interfaces() -> Vec<Interface> {
    let mut list = vec![Interface {
        name: "Local computer".into(),
        ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        kind: "local".into(),
    }];
    if let Ok(found) = if_addrs::get_if_addrs() {
        for a in found {
            let ip = a.ip();
            if !permitted(ip) || ip.is_loopback() {
                continue;
            }
            let kind = if a.name.contains("tailscale") || is_tailscale_ip(ip) {
                "tailscale"
            } else {
                "local_network"
            };
            if !list.iter().any(|i| i.ip == ip) {
                list.push(Interface {
                    name: a.name,
                    ip,
                    kind: kind.into(),
                });
            }
        }
    }
    list.sort_by_key(|a| format!("{}:{}", a.kind, a.ip));
    list.truncate(8);
    list
}

/// Minimal mDNS TXT properties: reveals only protocol version, device ID,
/// display label, pairing availability, and task port. Never broadcasts
/// public keys or certificates over unauthenticated multicast DNS.
pub fn advertise_properties(offer: &Offer) -> Result<HashMap<String, String>> {
    let task_port = reqwest::Url::parse(
        offer
            .endpoint
            .urls
            .first()
            .context("missing endpoint URL")?,
    )?
    .port_or_known_default()
    .context("missing port")?
    .to_string();
    Ok(HashMap::from([
        ("v".to_owned(), "4".to_owned()),
        ("id".into(), offer.id.clone()),
        ("label".into(), offer.name.clone()),
        ("pair".into(), "1".into()),
        ("task".into(), task_port),
    ]))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscalePeer {
    pub id: String,
    pub name: String,
    pub ips: Vec<Ipv4Addr>,
    pub pair_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Offer>,
}

pub fn parse_tailscale_status(raw: &str) -> Result<Vec<TailscalePeer>> {
    let value: Value = serde_json::from_str(raw).context("invalid tailscale status JSON")?;
    let Some(peers) = value["Peer"].as_object() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (key, peer) in peers {
        if peer["Online"].as_bool() != Some(true) {
            continue;
        }
        let name = peer["HostName"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                peer["DNSName"]
                    .as_str()
                    .map(|s| s.trim_end_matches('.'))
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("Tailscale computer")
            .to_owned();
        let mut ips: Vec<Ipv4Addr> = peer["TailscaleIPs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|s| s.parse::<Ipv4Addr>().ok())
            .filter(|ip| permitted(IpAddr::V4(*ip)))
            .collect();
        ips.sort();
        ips.dedup();
        if ips.is_empty() {
            continue;
        }
        let pair_port = peer["PairPort"]
            .as_u64()
            .or_else(|| peer["Port"].as_u64())
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(7801);
        let offer = peer
            .get("Offer")
            .and_then(|v| serde_json::from_value::<Offer>(v.clone()).ok())
            .filter(|o| o.validate().is_ok());
        let id = offer
            .as_ref()
            .map(|o| o.id.clone())
            .or_else(|| peer["FabricId"].as_str().map(str::to_owned))
            .or_else(|| peer["ID"].as_str().map(str::to_owned))
            .unwrap_or_else(|| key.clone());
        out.push(TailscalePeer {
            id,
            name,
            ips,
            pair_port,
            offer,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

pub fn tailscale_peers() -> Vec<TailscalePeer> {
    if let Ok(test_raw) = std::env::var("FABRIC_TEST_TAILSCALE_JSON") {
        let trimmed = test_raw.trim();
        if !trimmed.is_empty() {
            let content = if trimmed.starts_with('{') {
                Some(trimmed.to_owned())
            } else {
                std::fs::read_to_string(trimmed).ok()
            };
            if let Some(raw) = content
                && let Ok(peers) = parse_tailscale_status(&raw)
            {
                return peers;
            }
        }
    }
    for binary in [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "tailscale",
    ] {
        let Ok(out) = std::process::Command::new(binary)
            .args(["status", "--json"])
            .output()
        else {
            continue;
        };
        if out.status.success()
            && let Ok(raw) = String::from_utf8(out.stdout)
            && let Ok(peers) = parse_tailscale_status(&raw)
        {
            return peers;
        }
    }
    Vec::new()
}

/// Fetch a public pairing Offer over the bootstrap TLS listener, then validate
/// its Ed25519 identity signature and certificate structure.
pub async fn fetch_offer(urls: &[String], timeout: Duration) -> Result<Offer> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .danger_accept_invalid_certs(true)
        .connect_timeout(timeout)
        .timeout(timeout)
        .build()?;
    let mut last = anyhow::anyhow!("no pairing route available");
    for base in urls {
        let url = format!("{}/pair/offer", base.trim_end_matches('/'));
        match async {
            let mut resp = client.get(&url).send().await?.error_for_status()?;
            let mut bytes = Vec::new();
            while let Some(chunk) = resp.chunk().await? {
                ensure!(bytes.len() + chunk.len() <= 32768, "offer too large");
                bytes.extend_from_slice(&chunk);
            }
            let offer: Offer = serde_json::from_slice(&bytes)?;
            offer.validate()?;
            Ok::<Offer, anyhow::Error>(offer)
        }
        .await
        {
            Ok(offer) => return Ok(offer),
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub fn fetch_offer_blocking(urls: &[String], timeout: Duration) -> Result<Offer> {
    let urls = urls.to_vec();
    std::thread::spawn(move || {
        crate::pairing::blocking_runtime().block_on(fetch_offer(&urls, timeout))
    })
    .join()
    .map_err(|_| anyhow::anyhow!("offer probe thread panicked"))?
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub name: String,
    pub id: String,
    pub source: String,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub task_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Offer>,
}

struct Entry {
    value: Candidate,
    seen: Instant,
    fullname: String,
}

pub struct Discovery {
    daemon: ServiceDaemon,
    cache: Arc<Mutex<HashMap<String, Entry>>>,
    receiver: mdns_sd::Receiver<ServiceEvent>,
    name: Option<String>,
    last_tailscale_poll: Option<Instant>,
}

impl Discovery {
    pub fn new() -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        daemon.disable_interface(mdns_sd::IfKind::All)?;
        for interface in interfaces().into_iter().filter(|i| !i.ip.is_loopback()) {
            daemon.enable_interface(interface.ip)?;
        }
        let receiver = daemon.browse(SERVICE)?;
        Ok(Self {
            daemon,
            receiver,
            cache: Arc::default(),
            name: None,
            last_tailscale_poll: None,
        })
    }

    pub fn advertise(&mut self, offer: &Offer) -> Result<()> {
        if let Some(name) = self.name.take() {
            let _ = self.daemon.unregister(&name);
        }
        let u = reqwest::Url::parse(&offer.pairing.urls[0])?;
        let props = advertise_properties(offer)?;
        let ips: Vec<IpAddr> = offer
            .pairing
            .urls
            .iter()
            .filter_map(|u| {
                reqwest::Url::parse(u)
                    .ok()?
                    .host_str()?
                    .parse::<IpAddr>()
                    .ok()
            })
            .filter(|ip| !ip.is_loopback())
            .collect();
        if ips.is_empty() {
            return Ok(());
        }
        let instance = format!(
            "fabric-{}",
            &blake3::hash(offer.id.as_bytes()).to_hex()[..12]
        );
        let info = ServiceInfo::new(
            SERVICE,
            &instance,
            &format!(
                "{}.",
                offer
                    .endpoint
                    .server_name
                    .as_deref()
                    .context("stable device identity missing")?
            ),
            ips.as_slice(),
            u.port_or_known_default().unwrap_or(7801),
            props,
        )?;
        self.name = Some(info.get_fullname().into());
        self.daemon.register(info)?;
        Ok(())
    }

    pub fn poll(&mut self, own: &str) {
        while let Ok(event) = self.receiver.try_recv() {
            match event {
                ServiceEvent::ServiceResolved(info) => {
                    let parsed = (|| -> Result<Candidate> {
                        let prop = |k: &str| {
                            info.get_property_val_str(k)
                                .context("incomplete announcement")
                                .map(str::to_owned)
                        };
                        if let Some(pair) = info.get_property_val_str("pair") {
                            ensure!(pair == "1", "pairing not available");
                        }
                        let id = prop("id")?;
                        ensure!(id != own, "own device");
                        let name = prop("label")?;
                        let task_port: u16 = prop("task")?.parse()?;
                        let pair_port = info.get_port();
                        let mut ips: Vec<_> = info
                            .get_addresses_v4()
                            .into_iter()
                            .copied()
                            .filter(|ip| permitted(IpAddr::V4(*ip)) && !ip.is_loopback())
                            .take(8)
                            .collect();
                        ips.sort();
                        ensure!(!ips.is_empty(), "no permitted IPv4 addresses");
                        let urls: Vec<String> = ips
                            .iter()
                            .map(|ip| format!("https://{ip}:{pair_port}/"))
                            .collect();
                        let task_urls: Vec<String> = ips
                            .iter()
                            .map(|ip| format!("https://{ip}:{task_port}/"))
                            .collect();
                        let offer = fetch_offer_blocking(&urls, Duration::from_millis(500))
                            .ok()
                            .filter(|o| o.id == id);
                        Ok(Candidate {
                            name,
                            id,
                            source: "nearby".into(),
                            urls,
                            task_urls,
                            offer,
                        })
                    })();
                    if let Ok(value) = parsed
                        && let Ok(mut cache) = self.cache.lock()
                        && (cache.len() < 64 || cache.contains_key(&value.id))
                    {
                        cache.insert(
                            value.id.clone(),
                            Entry {
                                value,
                                seen: Instant::now(),
                                fullname: info.get_fullname().into(),
                            },
                        );
                    }
                }
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    if let Ok(mut cache) = self.cache.lock() {
                        cache.retain(|_, e| e.fullname != fullname);
                    }
                }
                _ => {}
            }
        }
        let should_poll_ts = self
            .last_tailscale_poll
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
            || std::env::var_os("FABRIC_TEST_TAILSCALE_JSON").is_some();
        if should_poll_ts {
            self.last_tailscale_poll = Some(Instant::now());
            self.poll_tailscale(own);
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|_, e| e.seen.elapsed() < Duration::from_secs(120));
        }
    }

    pub fn poll_tailscale(&mut self, own: &str) {
        for peer in tailscale_peers() {
            if peer.id == own {
                continue;
            }
            let urls: Vec<String> = peer
                .ips
                .iter()
                .map(|ip| format!("https://{ip}:{}/", peer.pair_port))
                .collect();
            let offer = peer.offer.or_else(|| {
                fetch_offer_blocking(&urls, Duration::from_millis(400))
                    .ok()
                    .filter(|o| o.id != own)
            });
            let Some(offer) = offer else {
                continue;
            };
            let candidate = Candidate {
                name: offer.name.clone(),
                id: offer.id.clone(),
                source: "tailscale".into(),
                urls: offer.pairing.urls.clone(),
                task_urls: offer.endpoint.urls.clone(),
                offer: Some(offer),
            };
            if let Ok(mut cache) = self.cache.lock()
                && (cache.len() < 64 || cache.contains_key(&candidate.id))
            {
                cache.insert(
                    candidate.id.clone(),
                    Entry {
                        fullname: format!("tailscale:{}", candidate.id),
                        value: candidate,
                        seen: Instant::now(),
                    },
                );
            }
        }
    }

    pub fn candidates(&self) -> Vec<Candidate> {
        self.cache
            .lock()
            .map(|c| c.values().map(|v| v.value.clone()).collect())
            .unwrap_or_default()
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{a2a, config};
    use base64::{Engine, engine::general_purpose::STANDARD};

    fn sample_offer(name: &str, port: u16) -> Result<(tempfile::TempDir, Offer)> {
        let dir = tempfile::tempdir()?;
        config::init(dir.path(), name.into(), port)?;
        let (mut c, key) = config::load(dir.path())?;
        c.auto_network = true;
        c.network_addresses = vec!["127.0.0.1".parse()?];
        let endpoint = a2a::endpoint(dir.path(), &c)?;
        let offer = Offer {
            name: name.into(),
            id: key.public().to_peer_id().to_string(),
            public_key: STANDARD.encode(key.public().encode_protobuf()),
            pairing: endpoint.clone(),
            endpoint,
        };
        Ok((dir, offer))
    }

    #[test]
    fn mdns_advertisement_txt_contains_no_keys_or_certificates() -> Result<()> {
        let (_dir, offer) = sample_offer("Studio Mac", 17850)?;
        let props = advertise_properties(&offer)?;
        assert_eq!(props.get("v").map(String::as_str), Some("4"));
        assert_eq!(props.get("id").map(String::as_str), Some(offer.id.as_str()));
        assert_eq!(props.get("label").map(String::as_str), Some("Studio Mac"));
        assert_eq!(props.get("pair").map(String::as_str), Some("1"));
        assert_eq!(props.get("task").map(String::as_str), Some("17850"));
        assert!(!props.contains_key("key"));
        assert!(!props.contains_key("tls"));
        for i in 0..16 {
            assert!(!props.contains_key(&format!("c{i}")));
        }
        for val in props.values() {
            assert!(!val.contains(&offer.public_key));
            assert!(!val.contains(&offer.endpoint.certificate[..24]));
        }
        Ok(())
    }

    #[test]
    fn tailscale_status_json_parses_online_peers_and_filters_offline() -> Result<()> {
        let (_dir, mut offer) = sample_offer("Linux Workstation", 17860)?;
        offer.endpoint.urls = vec!["https://100.64.0.2:17860/".into()];
        offer.pairing.urls = vec!["https://100.64.0.2:17861/".into()];
        let raw = serde_json::json!({
            "BackendState": "Running",
            "TailscaleIPs": ["100.64.0.1"],
            "Peer": {
                "nodekey:online": {
                    "ID": "peer-online",
                    "HostName": "linux-workstation",
                    "DNSName": "linux-workstation.tailnet.ts.net.",
                    "Online": true,
                    "PairPort": 17861,
                    "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"],
                    "Offer": offer
                },
                "nodekey:offline": {
                    "ID": "peer-offline",
                    "HostName": "sleeping-laptop",
                    "Online": false,
                    "TailscaleIPs": ["100.64.0.3"]
                }
            }
        })
        .to_string();
        let peers = parse_tailscale_status(&raw)?;
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].name, "linux-workstation");
        assert_eq!(peers[0].ips, vec![Ipv4Addr::new(100, 64, 0, 2)]);
        assert_eq!(peers[0].pair_port, 17861);
        assert!(peers[0].offer.is_some());
        Ok(())
    }
}
