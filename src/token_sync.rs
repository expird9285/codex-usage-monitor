//! Optional cross-device token totals and the names of participating PCs.

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;
use windows::core::PWSTR;
use windows::Win32::System::Com::CoCreateGuid;
use windows::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW,
};

use crate::token_ledger::Summary;

const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
const ENDPOINT_PATH: &str = "/v1/token-totals";

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Config {
    endpoint: String,
    token: String,
    device_id: String,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

fn config_path() -> Option<PathBuf> {
    Some(
        dirs::data_local_dir()?
            .join("CodexUsage")
            .join("token_sync.json"),
    )
}

impl Config {
    fn load() -> Option<Self> {
        let bytes = std::fs::read(config_path()?).ok()?;
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        serde_json::from_slice(json).ok()
    }

    fn valid(&self) -> bool {
        endpoint_url(&self.endpoint).is_some()
            && valid_identifier(&self.token, 32, 128)
            && valid_identifier(&self.device_id, 1, 64)
    }
}

fn valid_identifier(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn endpoint_url(value: &str) -> Option<Url> {
    let mut url = Url::parse(value.trim()).ok()?;
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    if url.path() == "/" {
        url.set_path(ENDPOINT_PATH);
    }
    Some(url)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsError {
    Endpoint,
    Token,
    Storage,
}

pub fn configured_endpoint() -> Option<String> {
    Some(Config::load()?.endpoint)
}

pub fn save_settings(endpoint: &str, token: &str) -> Result<(), SettingsError> {
    let endpoint = endpoint_url(endpoint).ok_or(SettingsError::Endpoint)?;
    let previous = Config::load();
    let token = if token.trim().is_empty() {
        previous
            .as_ref()
            .filter(|config| {
                endpoint_url(&config.endpoint)
                    .is_some_and(|saved| saved.origin() == endpoint.origin())
            })
            .map_or("", |config| config.token.as_str())
    } else {
        token.trim()
    };
    if !valid_identifier(token, 32, 128) {
        return Err(SettingsError::Token);
    }
    let device_id = match previous.as_ref().map(|config| &config.device_id) {
        Some(id) if valid_identifier(id, 1, 64) => id.clone(),
        _ => format!(
            "{:032x}",
            unsafe { CoCreateGuid() }
                .map_err(|_| SettingsError::Storage)?
                .to_u128()
        ),
    };
    save(Config {
        endpoint: endpoint.into(),
        token: token.into(),
        device_id,
        enabled: true,
    })
}

pub fn set_enabled(enabled: bool) -> Result<(), SettingsError> {
    let mut config = Config::load()
        .filter(Config::valid)
        .ok_or(SettingsError::Storage)?;
    config.enabled = enabled;
    save(config)
}

fn save(config: Config) -> Result<(), SettingsError> {
    let path = config_path().ok_or(SettingsError::Storage)?;
    let status = if config.enabled {
        Status::Syncing
    } else {
        Status::Disabled
    };
    crate::settings_store::save(&path, || Some(config)).map_err(|error| {
        crate::diagnose::log_error("token sync: unable to save settings", error);
        SettingsError::Storage
    })?;
    let mut state = state();
    state.status = status;
    state.result = None;
    state.revision = state.revision.wrapping_add(1);
    CHANGED.notify_one();
    Ok(())
}

pub fn computer_name() -> String {
    let mut buffer = [0u16; 256];
    let mut size = buffer.len() as u32;
    let name = unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    };
    if name.is_ok() && size > 0 {
        String::from_utf16_lossy(&buffer[..size as usize])
    } else {
        "Windows PC".into()
    }
}

#[derive(Serialize)]
struct Snapshot<'a> {
    device_id: &'a str,
    device_name: &'a str,
    claude: u64,
    codex: u64,
    antigravity: u64,
}

#[derive(Deserialize)]
struct CombinedTotals {
    claude: String,
    codex: String,
    antigravity: String,
    #[serde(default)]
    devices: Vec<Device>,
}

#[derive(Deserialize)]
struct Device {
    device_id: String,
    device_name: Option<String>,
}

struct SyncResult {
    totals: [u64; 3],
    devices: Vec<Device>,
    device_id: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Unconfigured,
    Disabled,
    Syncing,
    Synced,
    Failed,
}

pub struct View {
    pub status: Status,
    pub devices: Vec<(String, bool)>,
}

struct State {
    revision: u64,
    status: Status,
    result: Option<SyncResult>,
}

static STATE: Mutex<State> = Mutex::new(State {
    revision: 0,
    status: Status::Unconfigured,
    result: None,
});
static CHANGED: Condvar = Condvar::new();

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn view() -> View {
    let state = state();
    let mut devices = Vec::new();
    if let Some(result) = &state.result {
        for device in &result.devices {
            let name = device.device_name.as_ref().unwrap_or(&device.device_id);
            devices.push((name.clone(), device.device_id == result.device_id));
        }
    }
    devices.sort_by_key(|(_, current)| !*current);
    View {
        status: state.status,
        devices,
    }
}

pub fn request_sync() {
    let mut state = state();
    if !matches!(state.status, Status::Unconfigured | Status::Disabled) {
        state.status = Status::Syncing;
        state.revision = state.revision.wrapping_add(1);
        CHANGED.notify_one();
    }
}

pub fn combined_total(provider: usize) -> Option<u64> {
    state().result.as_ref()?.totals.get(provider).copied()
}

#[derive(Default)]
pub struct Sync {
    config: Option<Config>,
    revision: u64,
}

impl Sync {
    /// Called by the ledger thread after publishing the local scan, including unchanged scans.
    pub fn update(&mut self, local: &Summary) {
        self.revision = state().revision;
        let config = Config::load().filter(Config::valid);
        {
            let mut state = state();
            if state.revision != self.revision {
                return;
            }
            if self.config != config {
                state.result = None;
                state.status = Status::Syncing;
                self.config = config;
            }
            state.status = match &self.config {
                None => Status::Unconfigured,
                Some(config) if !config.enabled => Status::Disabled,
                _ => state.status,
            };
        }
        let Some(config) = self.config.as_ref().filter(|config| config.enabled) else {
            return;
        };
        let result = exchange(config, local);
        let mut state = state();
        if state.revision != self.revision {
            return;
        }
        if let Some(result) = result {
            state.result = Some(result);
            state.status = Status::Synced;
        } else {
            state.status = Status::Failed;
            crate::diagnose::log("token sync: could not refresh combined totals");
        }
    }

    pub fn wait(&self, interval: Duration) {
        drop(
            CHANGED.wait_timeout_while(state(), interval, |state| state.revision == self.revision),
        );
    }
}

fn exchange(config: &Config, local: &Summary) -> Option<SyncResult> {
    let [claude, codex, antigravity] = local.tools.map(|totals| totals.total());
    let snapshot = Snapshot {
        device_id: &config.device_id,
        device_name: &computer_name(),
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
        .put(endpoint_url(&config.endpoint)?.as_str())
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
    (combined[0] >= claude && combined[1] >= codex && combined[2] >= antigravity).then_some(
        SyncResult {
            totals: combined,
            devices: totals.devices,
            device_id: config.device_id.clone(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_config_keeps_device_identity_and_enables_sync() {
        let config = Config::parse(
            br#"{
            "endpoint":"https://example.test/v1/token-totals",
            "token":"example_token_0123456789_abcdefghi",
            "device_id":"original-laptop"
        }"#,
        )
        .unwrap();
        assert!(config.valid());
        assert!(config.enabled);
        assert_eq!(config.device_id, "original-laptop");
        let mut config = config;
        config.enabled = false;
        let restored = Config::parse(&serde_json::to_vec(&config).unwrap()).unwrap();
        assert!(!restored.enabled);
        assert_eq!(restored.device_id, "original-laptop");
    }

    #[test]
    fn worker_origin_uses_sync_route_and_requires_https() {
        assert_eq!(
            endpoint_url(" https://sync.example.test ").unwrap().path(),
            ENDPOINT_PATH
        );
        assert!(endpoint_url("http://sync.example.test").is_none());
        assert!(endpoint_url("https://secret@sync.example.test").is_none());
    }
}
