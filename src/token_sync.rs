//! Optional cross-device token totals and the names of participating PCs.

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use url::Url;
use windows::core::PWSTR;
use windows::Win32::System::Com::CoCreateGuid;
use windows::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW,
};

use crate::token_ledger::{Summary, Totals};

const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
const ENDPOINT_PATH: &str = "/v1/token-totals";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncInterval {
    OneMinute,
    #[default]
    FiveMinutes,
    TenMinutes,
    ThirtyMinutes,
    OneHour,
}

impl SyncInterval {
    pub const ALL: [Self; 5] = [
        Self::OneMinute,
        Self::FiveMinutes,
        Self::TenMinutes,
        Self::ThirtyMinutes,
        Self::OneHour,
    ];

    fn duration(self) -> Duration {
        Duration::from_secs(match self {
            Self::OneMinute => 60,
            Self::FiveMinutes => 300,
            Self::TenMinutes => 600,
            Self::ThirtyMinutes => 1800,
            Self::OneHour => 3600,
        })
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Config {
    endpoint: String,
    token: String,
    device_id: String,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
    #[serde(default)]
    interval: SyncInterval,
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

    fn same_connection(&self, other: &Self) -> bool {
        self.endpoint == other.endpoint
            && self.token == other.token
            && self.device_id == other.device_id
            && self.enabled == other.enabled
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
    save_connection(Config {
        endpoint: endpoint.into(),
        token: token.into(),
        device_id,
        enabled: true,
        interval: previous
            .as_ref()
            .map_or(SyncInterval::default(), |config| config.interval),
    })
}

pub fn set_enabled(enabled: bool) -> Result<(), SettingsError> {
    let mut config = Config::load()
        .filter(Config::valid)
        .ok_or(SettingsError::Storage)?;
    config.enabled = enabled;
    save_connection(config)
}

pub fn set_interval(interval: SyncInterval) -> Result<(), SettingsError> {
    let mut config = Config::load()
        .filter(Config::valid)
        .ok_or(SettingsError::Storage)?;
    if config.interval == interval {
        return Ok(());
    }
    config.interval = interval;
    write_config(config)?;
    let mut state = state();
    state.interval = interval;
    state.revision = state.revision.wrapping_add(1);
    CHANGED.notify_one();
    Ok(())
}

fn write_config(config: Config) -> Result<(), SettingsError> {
    let path = config_path().ok_or(SettingsError::Storage)?;
    crate::settings_store::save(&path, || Some(config)).map_err(|error| {
        crate::diagnose::log_error("token sync: unable to save settings", error);
        SettingsError::Storage
    })
}

fn save_connection(config: Config) -> Result<(), SettingsError> {
    let status = if config.enabled {
        Status::Syncing
    } else {
        Status::Disabled
    };
    let interval = config.interval;
    write_config(config)?;
    let mut state = state();
    state.status = status;
    state.interval = interval;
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
    breakdown: ByProvider<TokenCounts<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_microusd: Option<ByProvider<u64>>,
}

const MICROS_PER_USD: f64 = 1_000_000.0;

fn cost_microusd(usd: f64) -> Option<u64> {
    let micros = (usd * MICROS_PER_USD).round();
    if usd >= 0.0 && micros <= 9_007_199_254_740_991.0 {
        Some(micros as u64)
    } else {
        None
    }
}

#[derive(Deserialize, Serialize)]
struct ByProvider<T> {
    claude: T,
    codex: T,
    antigravity: T,
}

impl<T> From<[T; 3]> for ByProvider<T> {
    fn from([claude, codex, antigravity]: [T; 3]) -> Self {
        Self {
            claude,
            codex,
            antigravity,
        }
    }
}

impl<T> ByProvider<T> {
    fn into_array(self) -> [T; 3] {
        [self.claude, self.codex, self.antigravity]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TokenCounts<T> {
    pub input: T,
    pub output: T,
    pub cache_read: T,
    pub cache_write: T,
}

impl From<Totals> for TokenCounts<u64> {
    fn from(totals: Totals) -> Self {
        Self {
            input: totals.input,
            output: totals.output,
            cache_read: totals.cache_read,
            cache_write: totals.cache_write,
        }
    }
}

impl TokenCounts<String> {
    fn summarize(self, total: u64) -> Option<Breakdown> {
        let counts = TokenCounts {
            input: self.input.parse::<u64>().ok()?,
            output: self.output.parse().ok()?,
            cache_read: self.cache_read.parse().ok()?,
            cache_write: self.cache_write.parse().ok()?,
        };
        let classified = [
            counts.input,
            counts.output,
            counts.cache_read,
            counts.cache_write,
        ]
        .into_iter()
        .try_fold(0u64, u64::checked_add)?;
        let unclassified = total.checked_sub(classified)?;
        Some(Breakdown {
            counts,
            unclassified,
        })
    }
}

impl TokenCounts<u64> {
    pub fn regular(self) -> u64 {
        self.input + self.output
    }

    pub fn cache(self) -> u64 {
        self.cache_read + self.cache_write
    }
}

#[derive(Deserialize)]
struct CombinedTotals {
    claude: String,
    codex: String,
    antigravity: String,
    #[serde(default)]
    devices: Vec<Device>,
    breakdown: Option<ByProvider<TokenCounts<String>>>,
    costs: Option<ByProvider<Option<CostStrings>>>,
}

#[derive(Deserialize)]
struct CostStrings {
    microusd: String,
    covered_tokens: String,
}

#[derive(Deserialize)]
struct Device {
    device_id: String,
    device_name: Option<String>,
}

struct SyncResult {
    usage: [CombinedUsage; 3],
    devices: Vec<Device>,
    device_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Breakdown {
    pub counts: TokenCounts<u64>,
    pub unclassified: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CombinedUsage {
    pub total: u64,
    pub breakdown: Option<Breakdown>,
    pub cost: Option<CombinedCost>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CombinedCost {
    pub microusd: u64,
    pub covered_tokens: u64,
}

impl CombinedCost {
    pub fn usd(self) -> f64 {
        self.microusd as f64 / MICROS_PER_USD
    }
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
    pub interval: SyncInterval,
    pub devices: Vec<(String, bool)>,
}

struct State {
    revision: u64,
    status: Status,
    interval: SyncInterval,
    result: Option<SyncResult>,
}

static STATE: Mutex<State> = Mutex::new(State {
    revision: 0,
    status: Status::Unconfigured,
    interval: SyncInterval::FiveMinutes,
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
        interval: state.interval,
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

pub fn combined_usage(provider: usize) -> Option<CombinedUsage> {
    state().result.as_ref()?.usage.get(provider).copied()
}

#[derive(Default)]
pub struct Sync {
    config: Option<Config>,
    revision: u64,
    next_sync: Option<Instant>,
}

impl Sync {
    /// Called by the ledger thread after publishing the local scan, including unchanged scans.
    pub fn update(&mut self, local: &Summary) {
        let revision = state().revision;
        let requested = revision != self.revision;
        self.revision = revision;
        let config = Config::load().filter(Config::valid);
        {
            let mut state = state();
            if state.revision != self.revision {
                return;
            }
            if self.config != config {
                let same_connection = self
                    .config
                    .as_ref()
                    .zip(config.as_ref())
                    .is_some_and(|(old, new)| old.same_connection(new));
                if !same_connection {
                    state.result = None;
                }
                self.config = config;
                self.next_sync = None;
            }
            let Some(config) = &self.config else {
                state.status = Status::Unconfigured;
                return;
            };
            state.interval = config.interval;
            if !config.enabled {
                state.status = Status::Disabled;
                return;
            }
            if !requested && self.next_sync.is_some_and(|due| Instant::now() < due) {
                return;
            }
            state.status = Status::Syncing;
        }
        let Some(config) = self.config.as_ref() else {
            return;
        };
        let result = exchange(config, local);
        self.next_sync = Some(Instant::now() + config.interval.duration());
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
        let interval = self.scan_delay(Instant::now(), interval);
        drop(
            CHANGED.wait_timeout_while(state(), interval, |state| state.revision == self.revision),
        );
    }

    fn scan_delay(&self, now: Instant, normal: Duration) -> Duration {
        self.next_sync
            .map_or(normal, |due| normal.min(due.saturating_duration_since(now)))
    }
}

fn exchange(config: &Config, local: &Summary) -> Option<SyncResult> {
    let [claude, codex, antigravity] = local.tools.map(|totals| totals.total());
    let [claude_cost, codex_cost, antigravity_cost] =
        local.tools.map(|totals| cost_microusd(totals.cost_usd));
    let cost_microusd = match (claude_cost, codex_cost, antigravity_cost) {
        (Some(claude), Some(codex), Some(antigravity)) => Some([claude, codex, antigravity].into()),
        _ => None,
    };
    let snapshot = Snapshot {
        device_id: &config.device_id,
        device_name: &computer_name(),
        claude,
        codex,
        antigravity,
        breakdown: local.tools.map(TokenCounts::from).into(),
        cost_microusd,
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
    parse_result(&bytes, [claude, codex, antigravity], &config.device_id)
}

fn parse_result(bytes: &[u8], local: [u64; 3], device_id: &str) -> Option<SyncResult> {
    let totals: CombinedTotals = serde_json::from_slice(bytes).ok()?;
    let combined = [
        totals.claude.parse().ok()?,
        totals.codex.parse().ok()?,
        totals.antigravity.parse().ok()?,
    ];
    if combined
        .into_iter()
        .zip(local)
        .any(|(combined, local)| combined < local)
    {
        return None;
    }
    let mut usage = combined.map(|total| CombinedUsage {
        total,
        breakdown: None,
        cost: None,
    });
    if let Some(breakdown) = totals.breakdown {
        for (usage, counts) in usage.iter_mut().zip(breakdown.into_array()) {
            usage.breakdown = counts.summarize(usage.total);
        }
    }
    if let Some(costs) = totals.costs {
        for (usage, cost) in usage.iter_mut().zip(costs.into_array()) {
            usage.cost = cost.and_then(|cost| {
                let covered_tokens = cost.covered_tokens.parse().ok()?;
                let microusd = cost.microusd.parse().ok()?;
                (covered_tokens <= usage.total).then_some(CombinedCost {
                    microusd,
                    covered_tokens,
                })
            });
        }
    }
    Some(SyncResult {
        usage,
        devices: totals.devices,
        device_id: device_id.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_combined_token_breakdowns_without_reclassifying_legacy_totals() {
        let result = parse_result(
            br#"{
            "claude":"100", "codex":"70", "antigravity":"0",
            "breakdown": {
                "claude": {"input":"20","output":"10","cache_read":"25","cache_write":"5"},
                "codex": {"input":"20","output":"10","cache_read":"40","cache_write":"0"},
                "antigravity": {"input":"0","output":"0","cache_read":"0","cache_write":"0"}
            },
            "costs": {
                "claude": {"microusd":"2300000", "covered_tokens":"60"},
                "codex": {"microusd":"1500000", "covered_tokens":"70"},
                "antigravity": {"microusd":"1", "covered_tokens":"99"}
            }
        }"#,
            [60, 70, 0],
            "test-pc",
        )
        .unwrap();
        assert_eq!(
            result.usage[0],
            CombinedUsage {
                total: 100,
                breakdown: Some(Breakdown {
                    counts: TokenCounts {
                        input: 20,
                        output: 10,
                        cache_read: 25,
                        cache_write: 5
                    },
                    unclassified: 40
                }),
                cost: Some(CombinedCost {
                    microusd: 2_300_000,
                    covered_tokens: 60,
                }),
            }
        );
        assert_eq!(result.usage[1].breakdown.unwrap().unclassified, 0);
        assert_eq!(result.usage[1].cost.unwrap().usd(), 1.5);
        assert_eq!(result.usage[2].cost, None);

        let legacy = parse_result(
            br#"{"claude":"100", "codex":"70", "antigravity":"0"}"#,
            [60, 70, 0],
            "test-pc",
        )
        .unwrap();
        assert_eq!(
            legacy.usage[0],
            CombinedUsage {
                total: 100,
                breakdown: None,
                cost: None,
            }
        );
    }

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
        assert_eq!(config.interval, SyncInterval::FiveMinutes);
        assert_eq!(config.device_id, "original-laptop");
        let mut config = config;
        config.enabled = false;
        config.interval = SyncInterval::ThirtyMinutes;
        let restored = Config::parse(&serde_json::to_vec(&config).unwrap()).unwrap();
        assert!(!restored.enabled);
        assert_eq!(restored.interval, SyncInterval::ThirtyMinutes);
        assert_eq!(restored.device_id, "original-laptop");
    }

    #[test]
    fn auto_sync_wakes_early_for_short_intervals_without_delaying_local_scans() {
        assert_eq!(
            SyncInterval::ALL.map(|interval| interval.duration().as_secs()),
            [60, 300, 600, 1800, 3600]
        );
        let now = Instant::now();
        let normal = Duration::from_secs(300);
        let mut sync = Sync::default();
        assert_eq!(sync.scan_delay(now, normal), normal);
        sync.next_sync = Some(now + SyncInterval::OneMinute.duration());
        assert_eq!(sync.scan_delay(now, normal), Duration::from_secs(60));
        assert_eq!(
            sync.scan_delay(now + Duration::from_secs(60), normal),
            Duration::ZERO
        );
        sync.next_sync = Some(now + SyncInterval::OneHour.duration());
        assert_eq!(sync.scan_delay(now, normal), normal);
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
