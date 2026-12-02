//! Optional cross-device token totals. Only per-provider counts leave the PC.

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::token_ledger::Summary;

const MAX_RESPONSE_BYTES: u64 = 1024;

#[derive(Deserialize, PartialEq, Eq)]
struct Config {
    endpoint: String,
    token: String,
    device_id: String,
}

impl Config {
    fn load() -> Option<Self> {
        let path = dirs::data_local_dir()?
            .join("CodexUsage")
            .join("token_sync.json");
        let bytes = std::fs::read(path).ok()?;
        let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        let config: Self = serde_json::from_slice(json).ok()?;
        (config.endpoint.starts_with("https://")
            && (32..=128).contains(&config.token.len())
            && (1..=64).contains(&config.device_id.len())
            && [&config.token, &config.device_id].into_iter().all(|value| {
                value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            }))
        .then_some(config)
    }
}

#[derive(Serialize)]
struct Snapshot<'a> {
    device_id: &'a str,
    claude: u64,
    codex: u64,
    antigravity: u64,
}

#[derive(Deserialize)]
struct CombinedTotals {
    claude: String,
    codex: String,
    antigravity: String,
}

static TOTALS: Mutex<Option<[u64; 3]>> = Mutex::new(None);

pub fn combined_total(provider: usize) -> Option<u64> {
    TOTALS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(provider)
        .copied()
}

#[derive(Default)]
pub struct Sync {
    config: Option<Config>,
}

impl Sync {
    /// Called by the ledger thread after publishing the local scan, including unchanged scans.
    pub fn update(&mut self, local: &Summary) {
        let config = Config::load();
        if self.config != config {
            *TOTALS.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.config = config;
        }
        let Some(config) = &self.config else { return };
        match exchange(config, local) {
            Some(totals) => *TOTALS.lock().unwrap_or_else(|e| e.into_inner()) = Some(totals),
            None => crate::diagnose::log("token sync: could not refresh combined totals"),
        }
    }
}

fn exchange(config: &Config, local: &Summary) -> Option<[u64; 3]> {
    let [claude, codex, antigravity] = local.tools.map(|totals| totals.total());
    let snapshot = Snapshot {
        device_id: &config.device_id,
        claude,
        codex,
        antigravity,
    };
    let tls = native_tls::TlsConnector::new().ok()?;
    let response = ureq::AgentBuilder::new()
        .https_only(true)
        .redirects(0)
        .timeout(Duration::from_secs(8))
        .tls_connector(Arc::new(tls))
        .build()
        .put(&config.endpoint)
        .set("Authorization", &format!("Bearer {}", config.token))
        .send_json(snapshot)
        .ok()?;
    if response.status() != 200 {
        return None;
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return None;
    }
    let totals: CombinedTotals = serde_json::from_slice(&bytes).ok()?;
    let combined = [
        totals.claude.parse().ok()?,
        totals.codex.parse().ok()?,
        totals.antigravity.parse().ok()?,
    ];
    (combined[0] >= claude && combined[1] >= codex && combined[2] >= antigravity)
        .then_some(combined)
}
