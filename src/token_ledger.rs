//! Cumulative token totals from the session logs that Claude Code, Codex and
//! Antigravity keep on this PC, with a rough cost at API list prices.
//!
//! Every request found in those logs is copied into a ledger under
//! `%APPDATA%\CodexUsage`, so the totals keep counting after the tools prune
//! their own old logs. Files are read incrementally from the last offset.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::diagnose;

const SCAN_INTERVAL: Duration = Duration::from_secs(5 * 60);
const LEDGER_VERSION: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Tool {
    Claude,
    Codex,
    Antigravity,
}

impl Tool {
    fn index(self) -> usize {
        match self {
            Tool::Claude => 0,
            Tool::Codex => 1,
            Tool::Antigravity => 2,
        }
    }
}

/// One request (Claude, Antigravity) or one session (Codex).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    t: Tool,
    /// Model id as logged; empty when the log did not say.
    m: String,
    /// Day of the first record, `YYYY-MM-DD`.
    d: String,
    /// Uncached input.
    i: u64,
    /// Cache writes with a 5-minute and a 1-hour lifetime.
    w5: u64,
    w1: u64,
    /// Cache reads.
    r: u64,
    o: u64,
}

impl Entry {
    /// Streamed Claude messages repeat their usage on every line, sometimes
    /// before the output count is final: keep the largest of each figure.
    fn merge(&mut self, other: &Entry) {
        self.i = self.i.max(other.i);
        self.w5 = self.w5.max(other.w5);
        self.w1 = self.w1.max(other.w1);
        self.r = self.r.max(other.r);
        self.o = self.o.max(other.o);
        if self.m.is_empty() {
            self.m.clone_from(&other.m);
        }
        if self.d.is_empty() || (!other.d.is_empty() && other.d < self.d) {
            self.d.clone_from(&other.d);
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct FileState {
    /// Bytes already read (always at a line boundary).
    offset: u64,
    /// Latest model named in a Codex session file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    model: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    version: u32,
    entries: HashMap<String, Entry>,
    files: HashMap<String, FileState>,
}

/// Token counts for one tool. `input` excludes cache reads and writes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    /// Estimated cost in US dollars at API list prices.
    pub cost_usd: f64,
}

impl Totals {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_write + self.cache_read
    }
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    /// Indexed like the widget's providers: Claude Code, Codex, Antigravity.
    pub tools: [Totals; 3],
    /// First day with a record, `YYYY-MM-DD`.
    pub since: [Option<String>; 3],
}

static SUMMARY: Mutex<Option<Summary>> = Mutex::new(None);

/// Latest totals, or `None` until the first scan has finished.
pub fn summary() -> Option<Summary> {
    SUMMARY.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Scan now and then every few minutes on a background thread.
pub fn spawn() {
    let spawned = std::thread::Builder::new()
        .name("token-ledger".into())
        .spawn(|| {
            let path = ledger_path();
            let mut ledger = load(&path);
            let mut sync = crate::token_sync::Sync::default();
            loop {
                let changed = scan(&mut ledger);
                let summary = summarize(&ledger);
                *SUMMARY.lock().unwrap_or_else(|e| e.into_inner()) = Some(summary.clone());
                if changed {
                    save(&path, &ledger);
                }
                sync.update(&summary);
                sync.wait(SCAN_INTERVAL);
            }
        });
    if let Err(error) = spawned {
        diagnose::log_error("token ledger: unable to start scanner", error);
    }
}

fn ledger_path() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(appdata)
        .join("CodexUsage")
        .join("token_ledger.json")
}

fn load(path: &Path) -> Ledger {
    let ledger = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Ledger>(&bytes).ok())
        .filter(|ledger| ledger.version == LEDGER_VERSION);
    ledger.unwrap_or(Ledger {
        version: LEDGER_VERSION,
        ..Ledger::default()
    })
}

fn save(path: &Path, ledger: &Ledger) {
    let Ok(bytes) = serde_json::to_vec(ledger) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let temporary = path.with_extension("json.tmp");
    if std::fs::write(&temporary, bytes).is_ok() {
        let _ = std::fs::rename(&temporary, path);
    }
}

// ---------------------------------------------------------------- scanning

fn home() -> Option<PathBuf> {
    dirs::home_dir()
}

fn jsonl_files_under(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => jsonl_files_under(&path, out),
            Ok(kind) if kind.is_file() => {
                if path.extension().is_some_and(|ext| ext == "jsonl") {
                    out.push(path);
                }
            }
            _ => {}
        }
    }
}

fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|k| k.is_dir()))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default()
}

/// Antigravity keeps each conversation under `brain/<id>/`, next to scratch
/// files of its own, so walk only the transcript chunk folders.
fn antigravity_files(gemini: &Path) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    for app in subdirectories(gemini) {
        let app_name = app.file_name().map(|n| n.to_string_lossy().into_owned());
        let Some(app_name) = app_name.filter(|n| n.starts_with("antigravity")) else {
            continue;
        };
        for brain in subdirectories(&app.join("brain")) {
            let brain_id = brain
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let chunks = brain.join(".system_generated").join("logs").join("chunks");
            for kind in subdirectories(&chunks) {
                let mut found = Vec::new();
                jsonl_files_under(&kind, &mut found);
                for path in found {
                    files.push((path, format!("{app_name}:{brain_id}")));
                }
            }
        }
    }
    files
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Claude,
    Codex,
    /// Conversation key shared by a transcript's chunk files.
    Antigravity(&'a str),
}

/// Read every log's new lines into the ledger. Returns whether it changed.
fn scan(ledger: &mut Ledger) -> bool {
    let Some(home) = home() else { return false };
    let mut changed = false;

    let mut claude = Vec::new();
    jsonl_files_under(&home.join(".claude").join("projects"), &mut claude);
    for path in &claude {
        changed |= scan_file(ledger, path, Source::Claude);
    }

    let mut codex = Vec::new();
    jsonl_files_under(&home.join(".codex").join("sessions"), &mut codex);
    jsonl_files_under(&home.join(".codex").join("archived_sessions"), &mut codex);
    for path in &codex {
        changed |= scan_file(ledger, path, Source::Codex);
    }

    for (path, conversation) in antigravity_files(&home.join(".gemini")) {
        changed |= scan_file(ledger, &path, Source::Antigravity(&conversation));
    }
    changed
}

fn scan_file(ledger: &mut Ledger, path: &Path, source: Source) -> bool {
    let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else {
        return false;
    };
    let key = path.to_string_lossy().into_owned();
    let mut state = ledger.files.get(&key).cloned().unwrap_or_default();
    if len < state.offset {
        // Rewritten or truncated: read it again (entries are keyed, so
        // nothing is counted twice).
        state = FileState::default();
    }
    if len == state.offset {
        return false;
    }
    let Some(bytes) = read_from(path, state.offset) else {
        return false;
    };
    let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else {
        return false;
    };
    for line in bytes[..end].split(|&b| b == b'\n') {
        match source {
            Source::Claude => claude_line(ledger, line),
            Source::Codex => codex_line(ledger, path, &mut state, line),
            Source::Antigravity(conversation) => antigravity_line(ledger, conversation, line),
        };
    }
    state.offset += end as u64 + 1;
    ledger.files.insert(key, state);
    // The stored offset moved, so the ledger needs saving either way.
    true
}

fn read_from(path: &Path, offset: u64) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn parse(line: &[u8]) -> Option<Value> {
    serde_json::from_slice(line).ok()
}

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn day(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .and_then(|s| s.get(..10))
        .unwrap_or_default()
        .to_string()
}

fn record(ledger: &mut Ledger, key: String, entry: Entry) -> bool {
    match ledger.entries.get_mut(&key) {
        Some(existing) => {
            let before = existing.clone();
            existing.merge(&entry);
            *existing != before
        }
        None => {
            ledger.entries.insert(key, entry);
            true
        }
    }
}

fn claude_line(ledger: &mut Ledger, line: &[u8]) -> bool {
    if !contains(line, b"\"usage\"") {
        return false;
    }
    let Some(value) = parse(line) else {
        return false;
    };
    let Some(message) = value.get("message") else {
        return false;
    };
    let Some(usage) = message.get("usage") else {
        return false;
    };
    let model = message.get("model").and_then(Value::as_str).unwrap_or("");
    if model == "<synthetic>" {
        return false;
    }
    let id = message
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| value.get("uuid").and_then(Value::as_str));
    let Some(id) = id else { return false };
    let request = value.get("requestId").and_then(Value::as_str).unwrap_or("");
    let written = number(usage, "cache_creation_input_tokens");
    let (w5, w1) = match usage.get("cache_creation") {
        Some(split) if split.is_object() => (
            number(split, "ephemeral_5m_input_tokens"),
            number(split, "ephemeral_1h_input_tokens"),
        ),
        _ => (written, 0),
    };
    // Older logs report only the sum; count anything unaccounted as 5-minute.
    let w5 = w5 + written.saturating_sub(w5 + w1);
    record(
        ledger,
        format!("c:{id}:{request}"),
        Entry {
            t: Tool::Claude,
            m: model.to_string(),
            d: day(value.get("timestamp")),
            i: number(usage, "input_tokens"),
            w5,
            w1,
            r: number(usage, "cache_read_input_tokens"),
            o: number(usage, "output_tokens"),
        },
    )
}

/// A Codex session logs a running total; its last one is the session's usage.
fn codex_line(ledger: &mut Ledger, path: &Path, state: &mut FileState, line: &[u8]) -> bool {
    let is_context = contains(line, b"\"turn_context\"");
    if !is_context && !contains(line, b"\"token_count\"") {
        return false;
    }
    let Some(value) = parse(line) else {
        return false;
    };
    let payload = value.get("payload").unwrap_or(&Value::Null);
    if is_context {
        if let Some(model) = payload.get("model").and_then(Value::as_str) {
            state.model = model.to_string();
        }
        return false;
    }
    let Some(total) = payload
        .get("info")
        .and_then(|info| info.get("total_token_usage"))
    else {
        return false;
    };
    let input = number(total, "input_tokens");
    let cached = number(total, "cached_input_tokens").min(input);
    let session = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let key = format!("x:{session}");
    let entry = Entry {
        t: Tool::Codex,
        m: state.model.clone(),
        d: ledger
            .entries
            .get(&key)
            .map(|e| e.d.clone())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| day(value.get("timestamp"))),
        // Cache writes are part of `input_tokens` already.
        i: input - cached,
        w5: 0,
        w1: 0,
        r: cached,
        o: number(total, "output_tokens"),
    };
    // The running total replaces the session's previous figure.
    let changed = ledger.entries.get(&key) != Some(&entry);
    ledger.entries.insert(key, entry);
    changed
}

fn antigravity_line(ledger: &mut Ledger, conversation: &str, line: &[u8]) -> bool {
    if !contains(line, b"\"input_tokens\"") {
        return false;
    }
    let Some(value) = parse(line) else {
        return false;
    };
    let Some(step) = value.get("step_index").and_then(Value::as_u64) else {
        return false;
    };
    // `transcript` and `transcript_full` repeat the same steps.
    record(
        ledger,
        format!("a:{conversation}:{step}"),
        Entry {
            t: Tool::Antigravity,
            m: value
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            d: day(value.get("created_at")),
            i: number(&value, "input_tokens"),
            w5: 0,
            w1: 0,
            r: number(&value, "cache_read_tokens"),
            o: number(&value, "output_tokens"),
        },
    )
}

// ----------------------------------------------------------------- pricing

/// US dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Price {
    input: f64,
    output: f64,
    cache_read: f64,
    write_5m: f64,
    write_1h: f64,
}

impl Price {
    /// Anthropic: 5-minute writes cost 1.25x input, 1-hour writes 2x.
    fn anthropic(input: f64, output: f64, cache_read: f64) -> Self {
        Price {
            input,
            output,
            cache_read,
            write_5m: input * 1.25,
            write_1h: input * 2.0,
        }
    }

    /// OpenAI and Google bill cache writes as ordinary input.
    fn flat(input: f64, output: f64, cache_read: f64) -> Self {
        Price {
            input,
            output,
            cache_read,
            write_5m: input,
            write_1h: input,
        }
    }
}

/// API list prices as of December 2026.
fn claude_price(model: &str) -> Price {
    let m = model.to_ascii_lowercase();
    let has = |s: &str| m.contains(s);
    if has("fable-5-2") || has("mythos-5-2") {
        Price::anthropic(8.0, 40.0, 0.20)
    } else if has("fable") || has("mythos") {
        Price::anthropic(10.0, 50.0, 1.00)
    } else if has("opus-5-5") {
        Price::anthropic(4.0, 20.0, 0.20)
    } else if has("opus") {
        Price::anthropic(5.0, 25.0, 0.50)
    } else if has("sonnet-5-5") {
        Price::anthropic(2.0, 10.0, 0.10)
    } else if has("sonnet-4") {
        Price::anthropic(3.0, 15.0, 0.30)
    } else if has("sonnet") {
        Price::anthropic(2.0, 10.0, 0.20)
    } else if has("haiku-5-5") {
        Price::anthropic(0.10, 0.50, 0.01)
    } else if has("haiku") {
        Price::anthropic(1.0, 5.0, 0.10)
    } else {
        Price::anthropic(4.0, 20.0, 0.20)
    }
}

fn price(tool: Tool, model: &str) -> Price {
    let m = model.to_ascii_lowercase();
    match tool {
        Tool::Claude => claude_price(&m),
        Tool::Codex if m.contains("astra") => Price::flat(8.0, 40.0, 0.40),
        Tool::Codex => Price::flat(2.0, 10.0, 0.10),
        Tool::Antigravity if m.starts_with("claude") => claude_price(&m),
        Tool::Antigravity if m.contains("hydrogen") => Price::flat(1.5, 7.5, 0.075),
        Tool::Antigravity if m.contains("carbon") || m.contains("argon") => {
            Price::flat(4.0, 20.0, 0.20)
        }
        // Neon, and early steps that did not log a model.
        Tool::Antigravity => Price::flat(3.0, 15.0, 0.15),
    }
}

fn cost(entry: &Entry) -> f64 {
    let p = price(entry.t, &entry.m);
    (entry.i as f64 * p.input
        + entry.o as f64 * p.output
        + entry.r as f64 * p.cache_read
        + entry.w5 as f64 * p.write_5m
        + entry.w1 as f64 * p.write_1h)
        / 1_000_000.0
}

fn summarize(ledger: &Ledger) -> Summary {
    let mut summary = Summary::default();
    for entry in ledger.entries.values() {
        let index = entry.t.index();
        let totals = &mut summary.tools[index];
        totals.input += entry.i;
        totals.output += entry.o;
        totals.cache_write += entry.w5 + entry.w1;
        totals.cache_read += entry.r;
        totals.cost_usd += cost(entry);
        if !entry.d.is_empty() {
            let since = &mut summary.since[index];
            if since.as_ref().map_or(true, |s| entry.d < *s) {
                *since = Some(entry.d.clone());
            }
        }
    }
    summary
}

// -------------------------------------------------------------- formatting

/// "835M", "17.9M", "8.5K", "1.37B".
pub fn format_tokens(n: u64) -> String {
    let trim = |s: String| {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    };
    let f = n as f64;
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        trim(format!("{:.1}", f / 1e3)) + "K"
    } else if n < 100_000_000 {
        trim(format!("{:.1}", f / 1e6)) + "M"
    } else if n < 1_000_000_000 {
        format!("{:.0}M", f / 1e6)
    } else {
        trim(format!("{:.2}", f / 1e9)) + "B"
    }
}

/// "$1,234", "$12.34", "$0.42".
pub fn format_usd(value: f64) -> String {
    if value >= 100.0 {
        let whole = value.round() as u64;
        let digits = whole.to_string();
        let mut grouped = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                grouped.push(',');
            }
            grouped.push(c);
        }
        format!("${grouped}")
    } else {
        format!("${value:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger() -> Ledger {
        Ledger {
            version: LEDGER_VERSION,
            ..Ledger::default()
        }
    }

    #[test]
    fn claude_streamed_lines_count_once_with_the_final_output() {
        let mut ledger = ledger();
        let line = |output: u64| {
            format!(
                r#"{{"timestamp":"2026-11-02T01:00:00Z","requestId":"req_1","message":{{"id":"msg_1","model":"claude-opus-5-5","usage":{{"input_tokens":3,"cache_creation_input_tokens":1000,"cache_read_input_tokens":50000,"output_tokens":{output},"cache_creation":{{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":1000}}}}}}}}"#
            )
        };
        assert!(claude_line(&mut ledger, line(10).as_bytes()));
        assert!(claude_line(&mut ledger, line(400).as_bytes()));
        assert!(!claude_line(&mut ledger, line(400).as_bytes()));
        let summary = summarize(&ledger);
        let claude = summary.tools[0];
        assert_eq!(claude.input, 3);
        assert_eq!(claude.output, 400);
        assert_eq!(claude.cache_write, 1000);
        assert_eq!(claude.cache_read, 50000);
        // 3*4 + 400*20 + 50000*0.2 + 1000*8 per million.
        let expected = (12.0 + 8000.0 + 10000.0 + 8000.0) / 1e6;
        assert!((claude.cost_usd - expected).abs() < 1e-12);
        assert_eq!(summary.since[0].as_deref(), Some("2026-11-02"));
    }

    #[test]
    fn codex_keeps_only_the_latest_running_total() {
        let mut ledger = ledger();
        let mut state = FileState::default();
        let path = Path::new("rollout-1.jsonl");
        let context = br#"{"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#;
        codex_line(&mut ledger, path, &mut state, context);
        for total in [1000, 5000] {
            let line = format!(
                r#"{{"timestamp":"2026-11-25T04:00:00Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{total},"cached_input_tokens":800,"output_tokens":20}}}}}}}}"#
            );
            codex_line(&mut ledger, path, &mut state, line.as_bytes());
        }
        let codex = summarize(&ledger).tools[1];
        assert_eq!(codex.input, 4200);
        assert_eq!(codex.cache_read, 800);
        assert_eq!(codex.output, 20);
    }

    #[test]
    fn antigravity_steps_repeated_across_transcripts_count_once() {
        let mut ledger = ledger();
        let line = br#"{"step_index":3,"created_at":"2026-11-18T07:04:20Z","model":"gemini-4-hydrogen-high","input_tokens":100,"cache_read_tokens":900,"output_tokens":10}"#;
        antigravity_line(&mut ledger, "antigravity:b1", line);
        antigravity_line(&mut ledger, "antigravity:b1", line);
        antigravity_line(&mut ledger, "antigravity-cli:b2", line);
        let agy = summarize(&ledger).tools[2];
        assert_eq!(agy.input, 200);
        assert_eq!(agy.cache_read, 1800);
    }

    #[test]
    fn formats_tokens_and_dollars() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(8_520), "8.5K");
        assert_eq!(format_tokens(3_000_000), "3M");
        assert_eq!(format_tokens(17_940_000), "17.9M");
        assert_eq!(format_tokens(835_400_000), "835M");
        assert_eq!(format_tokens(1_374_000_000), "1.37B");
        assert_eq!(format_usd(0.4213), "$0.42");
        assert_eq!(format_usd(1234.4), "$1,234");
    }

    #[test]
    #[ignore = "reads this PC's real logs"]
    fn print_local_totals() {
        let mut ledger = ledger();
        let started = std::time::Instant::now();
        scan(&mut ledger);
        let elapsed = started.elapsed();
        let again = scan(&mut ledger);
        let summary = summarize(&ledger);
        for (name, totals) in ["claude", "codex", "antigravity"].iter().zip(summary.tools) {
            println!(
                "{name}: input={} output={} cache_write={} cache_read={} total={} cost=${:.2}",
                totals.input,
                totals.output,
                totals.cache_write,
                totals.cache_read,
                totals.total(),
                totals.cost_usd
            );
        }
        println!(
            "since={:?} entries={} files={} first_scan={elapsed:?} rescan_changed={again}",
            summary.since,
            ledger.entries.len(),
            ledger.files.len()
        );
        println!(
            "ledger_bytes={}",
            serde_json::to_vec(&ledger).unwrap().len()
        );
    }
}
