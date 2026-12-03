//! Local token counters from Claude Code and Codex session logs. Reads only
//! usage numbers; prompt and reply text is skipped without being decoded.
//!
//! Each log is read incrementally: the byte offset of the last complete line is
//! remembered, so a 10-second rescan only reads what was appended since.
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use memchr::memmem;
use serde::Deserialize;
use serde_json::Value;

use crate::util::{self, obj, py_str, truthy, Obj};

const WEEK: f64 = 7.0 * 86400.0;
const MAX_LINE: usize = 4 * 1024 * 1024;
const HEAD: usize = 800;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Provider {
    Codex,
    Claude,
}

#[derive(Clone, Debug)]
struct Record {
    at: f64,
    value: u64,
    session: String,
    fallback: bool,
}

struct FileState {
    offset: u64,
    session: String,
    total: u64,
    identity: Option<u64>,
    quick: Option<(u64, u128)>,
}

pub struct ProviderTotals {
    pub id: &'static str,
    pub name: &'static str,
    pub found: bool,
    pub tokens_5h: u64,
    pub tokens_week: u64,
}

pub struct Collector {
    roots: Vec<(Provider, PathBuf)>,
    files: HashMap<PathBuf, FileState>,
    records: HashMap<(Provider, String), Record>,
    explicit_sessions: HashSet<String>,
    found: [bool; 2],
    last_scan: f64,
}

// Only the fields the counters need; serde skips everything else (message
// content, tool output, instructions) without allocating it.
#[derive(Deserialize)]
struct ClaudeLine {
    #[serde(rename = "type")]
    kind: Option<Value>,
    timestamp: Option<Value>,
    uuid: Option<Value>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    id: Option<Value>,
    usage: Option<Value>,
}

#[derive(Deserialize)]
struct CodexLine {
    #[serde(rename = "type")]
    kind: Option<Value>,
    timestamp: Option<Value>,
    payload: Option<CodexPayload>,
}

#[derive(Deserialize, Default)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<Value>,
    id: Option<Value>,
    session_id: Option<Value>,
    response_id: Option<Value>,
    usage: Option<Value>,
    info: Option<Value>,
}

fn count(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => {
            if let Some(u) = n.as_u64() {
                u
            } else if n.is_i64() {
                0
            } else {
                n.as_f64().map_or(0, |f| if f > 0.0 { f as u64 } else { 0 })
            }
        }
        _ => 0,
    }
}

fn tokens(usage: &Obj, provider: Provider) -> u64 {
    match provider {
        Provider::Claude => ["input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
            .iter()
            .fold(0u64, |sum, k| sum.saturating_add(count(usage.get(*k)))),
        // Codex input already includes cached input; reasoning is part of output.
        Provider::Codex => {
            if usage.contains_key("total_tokens") {
                count(usage.get("total_tokens"))
            } else {
                count(usage.get("input_tokens")).saturating_add(count(usage.get("output_tokens")))
            }
        }
    }
}

fn timestamp(v: Option<&Value>) -> f64 {
    v.and_then(util::epoch).filter(|t| t.is_finite()).unwrap_or(0.0)
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Value of the first `"type" : "<value>"` pair in `hay` (the regex
/// `"type"\s*:\s*"([^"]+)"`), found without decoding the JSON.
fn first_type(hay: &[u8]) -> Option<&[u8]> {
    for pos in memmem::find_iter(hay, b"\"type\"") {
        if let Some(value) = type_value_at(hay, pos + 6) {
            return Some(value);
        }
    }
    None
}

fn type_value_at(hay: &[u8], mut i: usize) -> Option<&[u8]> {
    while i < hay.len() && is_space(hay[i]) {
        i += 1;
    }
    if hay.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    while i < hay.len() && is_space(hay[i]) {
        i += 1;
    }
    if hay.get(i) != Some(&b'"') {
        return None;
    }
    let start = i + 1;
    let len = memchr::memchr(b'"', &hay[start..])?;
    (len > 0).then(|| &hay[start..start + len])
}

/// True when any `"type" : "<want>"` pair occurs in `hay`.
fn has_type(hay: &[u8], want: &[u8]) -> bool {
    memmem::find_iter(hay, b"\"type\"").any(|pos| type_value_at(hay, pos + 6) == Some(want))
}

impl Collector {
    pub fn new(home: &Path, codex_home: &Path) -> Self {
        Collector {
            roots: vec![
                (Provider::Codex, codex_home.join("sessions")),
                (Provider::Claude, home.join(".claude").join("projects")),
                (Provider::Claude, home.join(".config").join("claude").join("projects")),
            ],
            files: HashMap::new(),
            records: HashMap::new(),
            explicit_sessions: HashSet::new(),
            found: [false; 2],
            last_scan: 0.0,
        }
    }

    pub fn from_env() -> Self {
        let home = util::home();
        let codex = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
        Self::new(&home, &codex)
    }

    fn mark_found(&mut self, p: Provider) {
        self.found[p as usize] = true;
    }

    fn ingest_claude(&mut self, line: &[u8], now: f64) {
        let Ok(entry) = serde_json::from_slice::<ClaudeLine>(line) else { return };
        let at = timestamp(entry.timestamp.as_ref());
        if at == 0.0 || at > now + 300.0 {
            return;
        }
        if entry.kind.as_ref().and_then(Value::as_str) != Some("assistant") {
            return;
        }
        let Some(message) = entry.message else { return };
        let Some(usage) = obj(message.usage.as_ref()) else { return };
        self.mark_found(Provider::Claude);
        let identity = if truthy(message.id.as_ref()) { message.id.as_ref() } else { entry.uuid.as_ref() };
        if !truthy(identity) {
            return;
        }
        let key = (Provider::Claude, py_str(identity.unwrap()));
        // Streaming entries can repeat a response with updated counters.
        let value = tokens(usage, Provider::Claude);
        let replace = self.records.get(&key).map_or(true, |previous| value >= previous.value);
        if replace {
            self.records.insert(key, Record { at, value, session: String::new(), fallback: false });
        }
    }

    fn ingest_codex(&mut self, line: &[u8], state: &mut FileState, now: f64) {
        let Ok(entry) = serde_json::from_slice::<CodexLine>(line) else { return };
        let at = timestamp(entry.timestamp.as_ref());
        if at == 0.0 || at > now + 300.0 {
            return;
        }
        let payload = entry.payload.unwrap_or_default();
        let kind = entry.kind.as_ref().and_then(Value::as_str).unwrap_or("");
        if kind == "session_meta" {
            if truthy(payload.id.as_ref()) {
                state.session = py_str(payload.id.as_ref().unwrap());
            }
            return;
        }
        if kind == "token_usage_record" {
            if let Some(usage) = obj(payload.usage.as_ref()) {
                let session = if truthy(payload.session_id.as_ref()) {
                    py_str(payload.session_id.as_ref().unwrap())
                } else {
                    state.session.clone()
                };
                self.explicit_sessions.insert(session.clone());
                self.mark_found(Provider::Codex);
                let identity = if truthy(payload.response_id.as_ref()) {
                    py_str(payload.response_id.as_ref().unwrap())
                } else {
                    format!("{session}:{at}")
                };
                let value = tokens(usage, Provider::Codex);
                self.records.insert((Provider::Codex, identity), Record { at, value, session, fallback: false });
                return;
            }
        }
        if kind != "event_msg" || payload.kind.as_ref().and_then(Value::as_str) != Some("token_count") {
            return;
        }
        self.mark_found(Provider::Codex);
        let Some(info) = obj(payload.info.as_ref()) else { return };
        let Some(total_usage) = obj(info.get("total_token_usage")) else { return };
        let total = tokens(total_usage, Provider::Codex);
        if total > state.total {
            let delta = match obj(info.get("last_token_usage")) {
                Some(last) => tokens(last, Provider::Codex),
                None => total - state.total,
            };
            let session = state.session.clone();
            let key = (Provider::Codex, format!("fallback:{session}:{total}"));
            self.records.insert(key, Record { at, value: delta, session, fallback: true });
        }
        state.total = total;
    }

    fn read_file(&mut self, provider: Provider, path: &Path, state: &mut FileState, now: f64) -> std::io::Result<()> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let identity = crate::win::file_identity(&file);
        if size < state.offset || (state.identity.is_some() && identity != state.identity) {
            state.offset = 0;
            state.total = 0;
        }
        file.seek(SeekFrom::Start(state.offset))?;
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let mut line = Vec::with_capacity(64 * 1024);
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                break; // End of file, or the writer has not finished this line yet.
            }
            state.offset += n as u64;
            if n > MAX_LINE {
                continue;
            }
            // Skip prompt/tool lines before decoding any JSON.
            match provider {
                Provider::Codex => {
                    let head = &line[..line.len().min(HEAD)];
                    match first_type(head) {
                        Some(b"session_meta") | Some(b"token_usage_record") => {}
                        Some(b"event_msg") if has_type(head, b"token_count") => {}
                        _ => continue,
                    }
                    self.ingest_codex(&line, state, now);
                }
                Provider::Claude => {
                    if has_type(&line, b"assistant") {
                        self.ingest_claude(&line, now);
                    }
                }
            }
        }
        state.identity = identity;
        Ok(())
    }

    pub fn scan(&mut self, now: f64) {
        let cutoff = now - WEEK;
        for (provider, root) in self.roots.clone() {
            if !root.is_dir() {
                continue;
            }
            let mut pending = vec![root];
            while let Some(dir) = pending.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                for entry in entries.flatten() {
                    let Ok(kind) = entry.file_type() else { continue };
                    if kind.is_dir() {
                        pending.push(entry.path());
                        continue;
                    }
                    if !kind.is_file() || !entry.file_name().to_string_lossy().ends_with(".jsonl") {
                        continue;
                    }
                    // Directory-listing metadata costs nothing extra on Windows.
                    let Ok(meta) = entry.metadata() else { continue };
                    let Some(modified) = meta.modified().ok().and_then(|m| m.duration_since(UNIX_EPOCH).ok()) else {
                        continue;
                    };
                    if modified.as_secs_f64() < cutoff {
                        continue;
                    }
                    let quick = (meta.len(), modified.as_nanos());
                    let path = entry.path();
                    let mut state = self.files.remove(&path).unwrap_or_else(|| FileState {
                        offset: 0,
                        session: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
                        total: 0,
                        identity: None,
                        quick: None,
                    });
                    if state.quick != Some(quick) && self.read_file(provider, &path, &mut state, now).is_ok() {
                        state.quick = Some(quick);
                    }
                    self.files.insert(path, state);
                }
            }
        }
        self.records.retain(|_, r| r.at >= cutoff);
        self.last_scan = now;
    }

    /// Codex first, then Claude, the order the widget has always received.
    pub fn snapshot(&mut self, now: f64) -> Vec<ProviderTotals> {
        if now - self.last_scan >= 2.0 {
            self.scan(now);
        }
        let mut totals = [(0u64, 0u64); 2];
        for ((provider, _), r) in &self.records {
            if r.fallback && self.explicit_sessions.contains(&r.session) {
                continue; // Explicit usage records replace legacy counters for that session.
            }
            let t = &mut totals[*provider as usize];
            if now - 5.0 * 3600.0 <= r.at && r.at <= now {
                t.0 = t.0.saturating_add(r.value);
            }
            if now - WEEK <= r.at && r.at <= now {
                t.1 = t.1.saturating_add(r.value);
            }
        }
        [(Provider::Codex, "codex", "Codex"), (Provider::Claude, "claude", "Claude")]
            .into_iter()
            .map(|(p, id, name)| ProviderTotals {
                id,
                name,
                found: self.found[p as usize],
                tokens_5h: totals[p as usize].0,
                tokens_week: totals[p as usize].1,
            })
            .collect()
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn record_count(&self) -> usize {
        self.records.len()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    const NOW: f64 = 1_790_900_000.0;

    fn iso(at: f64) -> String {
        let secs = at as i64;
        let days = secs.div_euclid(86400);
        let rem = secs.rem_euclid(86400);
        // civil_from_days
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
        format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00", rem / 3600, rem % 3600 / 60, rem % 60)
    }

    fn event(kind: &str, payload: Value, at: f64) -> Vec<u8> {
        serde_json::to_vec(&json!({"type": kind, "timestamp": iso(at), "payload": payload})).unwrap()
    }

    fn setup() -> (tempdir::Dir, Collector, FileState) {
        let dir = tempdir::Dir::new();
        let c = Collector::new(&dir.0, &dir.0.join(".codex"));
        let state = FileState { offset: 0, session: "session-a".into(), total: 0, identity: None, quick: None };
        (dir, c, state)
    }

    #[test]
    fn explicit_codex_records_replace_legacy_and_dedupe() {
        let (_d, mut c, mut s) = setup();
        let usage = json!({"input_tokens": 100, "cached_input_tokens": 80, "output_tokens": 20, "total_tokens": 120});
        c.ingest_codex(&event("event_msg", json!({"type": "token_count", "info": {
            "total_token_usage": usage, "last_token_usage": usage}}), NOW), &mut s, NOW);
        let record = event("token_usage_record", json!({"session_id": "session-a", "response_id": "response-a", "usage": usage}), NOW);
        c.ingest_codex(&record, &mut s, NOW);
        c.ingest_codex(&record, &mut s, NOW);
        let r = &c.snapshot(NOW)[0];
        assert_eq!((r.tokens_5h, r.tokens_week), (120, 120));
    }

    #[test]
    fn claude_counts_cache_once_and_keeps_only_usage() {
        let (_d, mut c, _s) = setup();
        let entry = serde_json::to_vec(&json!({"type": "assistant", "timestamp": iso(NOW),
            "message": {"id": "m", "content": "PRIVATE CONTENT", "usage": {
                "input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 100,
                "cache_creation_input_tokens": 20}}})).unwrap();
        c.ingest_claude(&entry, NOW);
        c.ingest_claude(&entry, NOW);
        let r = &c.snapshot(NOW)[1];
        assert_eq!(r.tokens_5h, 135);
        assert!(r.found);
    }

    #[test]
    fn period_totals() {
        let (_d, mut c, mut s) = setup();
        c.ingest_codex(&event("token_usage_record", json!({"response_id": "old", "usage": {"total_tokens": 300}}), NOW - 6.0 * 3600.0), &mut s, NOW);
        let r = &c.snapshot(NOW)[0];
        assert_eq!((r.tokens_5h, r.tokens_week), (0, 300));
    }

    #[test]
    fn partial_line_is_read_after_writer_finishes() {
        let (d, mut c, _s) = setup();
        let folder = d.0.join(".codex").join("sessions");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("session.jsonl");
        // Real files carry the real clock; use it so the 7-day filter keeps them.
        let now = util::now();
        let raw = event("token_usage_record", json!({"response_id": "r", "usage": {"total_tokens": 20}}), now);
        std::fs::write(&path, &raw[..30]).unwrap();
        assert_eq!(c.snapshot(now)[0].tokens_5h, 0);
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&raw[30..]).unwrap();
        f.write_all(b"\n").unwrap();
        drop(f);
        assert_eq!(c.snapshot(now + 3.0)[0].tokens_5h, 20);
        assert_eq!(c.snapshot(now + 6.0)[0].tokens_5h, 20);
    }

    #[test]
    fn prefilter_matches_regex_semantics() {
        assert_eq!(first_type(br#"{"x":1,"type" : "event_msg","payload":{"type":"token_count"}}"#), Some(&b"event_msg"[..]));
        assert_eq!(first_type(br#"{"type":1,"type":"session_meta"}"#), Some(&b"session_meta"[..]));
        assert!(has_type(br#"{"a":{"type":"text"},"type":"assistant"}"#, b"assistant"));
        assert!(!has_type(br#"{"type":"assistant_x"}"#, b"assistant"));
        assert_eq!(first_type(br#"{"type":""}"#), None);
    }

    pub mod tempdir {
        use std::path::PathBuf;
        pub struct Dir(pub PathBuf);
        impl Dir {
            pub fn new() -> Self {
                use std::sync::atomic::{AtomicU32, Ordering};
                static N: AtomicU32 = AtomicU32::new(0);
                let p = std::env::temp_dir().join(format!(
                    "tokentaskbar-test-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::SeqCst)
                ));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
