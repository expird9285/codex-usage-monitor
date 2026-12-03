//! Limit-reset tickets: Claude's free full resets and Codex's saved resets.
//!
//! Both come from the usage endpoints the poller already calls. Claude lists
//! its resets only when asked with `?cedar_ember=1` by a Claude Code client
//! of a recent version, so that read names the installed CLI's version.

use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;

/// Claude refreshes at most this often; the list changes rarely.
const CLAUDE_REFRESH: Duration = Duration::from_secs(10 * 60);
const CLAUDE_RESETS_URL: &str =
    "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1";
/// Used when no installed Claude Code version can be found.
const FALLBACK_CLAUDE_CLI_VERSION: &str = "2.1.311";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClaudeResets {
    /// Resets left across all grants.
    pub left: u32,
    /// Earliest deadline among grants that still have resets.
    pub ends_at: Option<SystemTime>,
    /// Whether one can be used right now.
    pub usable_now: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CodexResets {
    pub available: u32,
    /// Of those, how many apply to the current limits.
    pub applicable: u32,
}

struct State {
    claude: Option<ClaudeResets>,
    claude_checked: Option<Instant>,
    codex: Option<CodexResets>,
}

static STATE: Mutex<State> = Mutex::new(State {
    claude: None,
    claude_checked: None,
    codex: None,
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn claude() -> Option<ClaudeResets> {
    state().claude
}

pub fn codex() -> Option<CodexResets> {
    state().codex
}

pub fn set_codex(resets: Option<CodexResets>) {
    state().codex = resets;
}

#[derive(Deserialize)]
pub struct CodexResetCredits {
    #[serde(default)]
    available_count: u32,
    #[serde(default)]
    applicable_available_count: u32,
}

impl From<CodexResetCredits> for CodexResets {
    fn from(credits: CodexResetCredits) -> Self {
        CodexResets {
            available: credits.available_count,
            applicable: credits.applicable_available_count,
        }
    }
}

#[derive(Deserialize)]
struct ClaudeResetsResponse {
    cedar_ember: Option<CedarEmber>,
}

#[derive(Deserialize)]
struct CedarEmber {
    #[serde(default)]
    grants: Vec<Grant>,
}

#[derive(Deserialize)]
struct Grant {
    #[serde(default)]
    resets_left: u32,
    ends_at: Option<String>,
    #[serde(default)]
    usable_now: bool,
    #[serde(default)]
    paused: bool,
}

fn summarize_claude(body: &str) -> Option<ClaudeResets> {
    let ember = serde_json::from_str::<ClaudeResetsResponse>(body)
        .ok()?
        .cedar_ember?;
    let mut resets = ClaudeResets::default();
    for grant in ember.grants.iter().filter(|g| g.resets_left > 0) {
        resets.left += grant.resets_left;
        resets.usable_now |= grant.usable_now && !grant.paused;
        if let Some(end) = grant.ends_at.as_deref().and_then(parse_rfc3339) {
            resets.ends_at = Some(resets.ends_at.map_or(end, |e| e.min(end)));
        }
    }
    Some(resets)
}

/// `2026-12-10T22:00:00+00:00` (fraction and offset optional) to a time.
fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let rest = &text[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match rest.as_bytes().first() {
        Some(b'+') | Some(b'-') if rest.len() >= 6 => {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let h: i64 = rest.get(1..3)?.parse().ok()?;
            let m: i64 = rest.get(4..6)?.parse().ok()?;
            sign * (h * 3600 + m * 60)
        }
        _ => 0,
    };
    // Days from 1970-01-01 (proleptic Gregorian).
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    u64::try_from(secs)
        .ok()
        .map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s))
}

/// Highest Claude Code version installed by the native installer.
fn installed_claude_cli_version() -> String {
    let parse = |name: &str| -> Option<Vec<u32>> {
        name.split('.').map(|part| part.parse().ok()).collect()
    };
    dirs::home_dir()
        .map(|home| {
            home.join(".local")
                .join("share")
                .join("claude")
                .join("versions")
        })
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            parse(&name).map(|version| (version, name))
        })
        .max()
        .map(|(_, name)| name)
        .unwrap_or_else(|| FALLBACK_CLAUDE_CLI_VERSION.to_string())
}

/// Refresh Claude's reset list with a fresh access token, at most every few
/// minutes. Failures keep the last known value.
pub fn refresh_claude(agent: &ureq::Agent, token: &str) {
    {
        let mut state = state();
        if state
            .claude_checked
            .is_some_and(|checked| checked.elapsed() < CLAUDE_REFRESH)
        {
            return;
        }
        state.claude_checked = Some(Instant::now());
    }
    let user_agent = format!(
        "claude-cli/{} (external, cli)",
        installed_claude_cli_version()
    );
    let body = agent
        .get(CLAUDE_RESETS_URL)
        .set("Authorization", &format!("Bearer {token}"))
        .set("anthropic-beta", "oauth-2025-04-20")
        .set("User-Agent", &user_agent)
        .call()
        .ok()
        .and_then(|response| response.into_string().ok());
    if let Some(resets) = body.as_deref().and_then(summarize_claude) {
        state().claude = Some(resets);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_resets_sum_grants_and_take_the_first_deadline() {
        let body = r#"{"five_hour":{},"cedar_ember":{"eligible":true,"grants":[
            {"id":"a","resets_left":1,"ends_at":"2026-12-10T22:00:00+00:00","usable_now":true,"paused":false},
            {"id":"b","resets_left":2,"ends_at":"2026-12-20T00:00:00.5+09:00","usable_now":false},
            {"id":"c","resets_left":0,"ends_at":"2026-12-01T00:00:00+00:00","usable_now":true}]}}"#;
        let resets = summarize_claude(body).unwrap();
        assert_eq!(resets.left, 3);
        assert!(resets.usable_now);
        assert_eq!(resets.ends_at, parse_rfc3339("2026-12-10T22:00:00Z"));
    }

    #[test]
    fn claude_without_the_block_reads_as_unknown() {
        assert_eq!(summarize_claude(r#"{"five_hour":{}}"#), None);
        assert_eq!(
            summarize_claude(r#"{"cedar_ember":{"eligible":false,"grants":[]}}"#),
            Some(ClaudeResets::default())
        );
    }

    #[test]
    fn parses_rfc3339_offsets() {
        let utc = parse_rfc3339("2026-12-10T22:00:00+00:00").unwrap();
        let seoul = parse_rfc3339("2026-12-11T07:00:00+09:00").unwrap();
        assert_eq!(utc, seoul);
        assert_eq!(
            parse_rfc3339("1970-01-02T00:00:00Z"),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(86_400))
        );
    }
}
