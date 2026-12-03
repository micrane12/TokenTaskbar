//! Account quota readers: the percentages Claude Code's `/usage` and Codex's
//! `/status` show, read from each provider's usage endpoint with the access
//! token the CLI already stored.
//!
//! Credentials are read-only. Neither reader refreshes, rotates or writes a
//! token: both CLIs rotate their refresh token on use, so racing them would sign
//! the user out. An expired token is reported as `expired` and left for the CLI.
//!
//! Each reader caches its last answer, reaches the provider at most once a
//! minute (three minutes after a failure, or whatever Retry-After asks) and
//! never blocks the caller unless asked to.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::util::{self, float_or_zero, get_str, num, obj, round1, to_f64, truthy, Obj};
use crate::win;

pub const REFRESH_SECONDS: f64 = 60.0;
const ERROR_BACKOFF: f64 = 180.0;
const TIMEOUT_MS: i32 = 8000;
const CLAUDE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CODEX_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const LOCAL_LOOKBACK_DAYS: f64 = 3.0;
const TAIL_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Claude,
    Codex,
}

pub type Fetch = Box<dyn Fn() -> Obj + Send + Sync>;

struct State {
    cache: Obj,
    next_fetch: f64,
    inflight: bool,
    credential_stamp: Option<(u128, u64)>,
}

pub struct Reader {
    kind: Kind,
    cred_path: PathBuf,
    sessions_root: PathBuf,
    fetch: Fetch,
    state: Mutex<State>,
}

fn initial_cache() -> Obj {
    match json!({"ok": false, "state": "loading", "fetched_at": 0.0, "windows": []}) {
        Value::Object(o) => o,
        _ => unreachable!(),
    }
}

fn failure(state: &str, detail: &str) -> Obj {
    let mut o = Obj::new();
    o.insert("ok".into(), false.into());
    o.insert("state".into(), state.into());
    o.insert("detail".into(), detail.into());
    o
}

pub fn claude_cred_path() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| util::home().join(".claude"))
        .join(".credentials.json")
}

pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| util::home().join(".codex"))
}

impl Reader {
    pub fn claude() -> Arc<Reader> {
        let path = claude_cred_path();
        let p = path.clone();
        Self::with_fetch(Kind::Claude, path, PathBuf::new(), Box::new(move || claude_fetch(&p)))
    }

    pub fn codex() -> Arc<Reader> {
        let home = codex_home();
        let (auth, sessions) = (home.join("auth.json"), home.join("sessions"));
        let a = auth.clone();
        Self::with_fetch(Kind::Codex, auth, sessions, Box::new(move || codex_fetch(&a)))
    }

    pub fn with_fetch(kind: Kind, cred_path: PathBuf, sessions_root: PathBuf, fetch: Fetch) -> Arc<Reader> {
        Arc::new(Reader {
            kind,
            cred_path,
            sessions_root,
            fetch,
            state: Mutex::new(State { cache: initial_cache(), next_fetch: 0.0, inflight: false, credential_stamp: None }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Metadata only; tokens are never copied into diagnostics or caches.
    fn credentials_changed(&self, st: &mut State) -> bool {
        let stamp = std::fs::metadata(&self.cred_path).ok().map(|m| {
            let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            (mtime.map_or(0, |d| d.as_nanos()), m.len())
        });
        let changed = stamp != st.credential_stamp;
        st.credential_stamp = stamp;
        changed
    }

    /// Replace the cached reading, e.g. with Chat Bridge's counters or the saved cache.
    pub fn seed(&self, account: Obj, next_fetch: f64) {
        let mut st = self.lock();
        st.cache = account;
        st.next_fetch = next_fetch;
    }

    #[cfg(test)]
    fn set_for_test(&self, cache: Obj, next_fetch: f64, stamp: Option<(u128, u64)>) {
        let mut st = self.lock();
        st.cache = cache;
        st.next_fetch = next_fetch;
        st.credential_stamp = stamp;
    }

    /// Cached account usage. Starts a refresh when one is due; waits for it only if `block`.
    pub fn status(self: &Arc<Self>, block: bool) -> Obj {
        let due = {
            let mut st = self.lock();
            let mut next_due = st.next_fetch;
            if self.kind == Kind::Claude {
                let changed = self.credentials_changed(&mut st);
                let auth_failed = matches!(get_str(&st.cache, "state"), "expired" | "no-credentials" | "auth-rejected");
                if changed && auth_failed {
                    // A CLI renewal recovers on the next poll instead of after the
                    // authentication backoff. A provider 429 is never bypassed.
                    next_due = 0.0;
                }
            }
            let due = util::now() >= next_due && !st.inflight;
            if due {
                st.inflight = true;
            }
            due
        };
        if due {
            if block {
                self.refresh();
            } else {
                let me = Arc::clone(self);
                std::thread::spawn(move || me.refresh());
            }
        }
        self.lock().cache.clone()
    }

    fn refresh(&self) {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.fetch)()))
            .unwrap_or_else(|_| failure("offline", "reader failed"));
        let now = util::now();
        let ok = truthy(res.get("ok"));
        let wait = if ok {
            REFRESH_SECONDS
        } else {
            res.get("retry_after").and_then(to_f64).filter(|w| *w > 0.0).unwrap_or(ERROR_BACKOFF)
        };
        // A codex fallback snapshot reads files; do it before taking the lock.
        let needs_local = self.kind == Kind::Codex && !ok && {
            let st = self.lock();
            !(truthy(st.cache.get("ok")) && !truthy(st.cache.get("local")))
        };
        let local = if needs_local { local_snapshot(&self.sessions_root) } else { None };
        let mut st = self.lock();
        st.inflight = false;
        st.next_fetch = now + wait;
        let next_fetch = st.next_fetch;
        if ok {
            st.cache = res;
            return;
        }
        let state = res.get("state").cloned().unwrap_or(Value::Null);
        let detail = res.get("detail").cloned().unwrap_or_else(|| "".into());
        match self.kind {
            Kind::Claude => {
                // Keep the last good numbers visible, marked stale.
                let had = truthy(st.cache.get("ok"));
                let mut next = if had { st.cache.clone() } else { Obj::new() };
                next.insert("ok".into(), had.into());
                next.insert("state".into(), state);
                next.insert("detail".into(), detail);
                next.insert("stale".into(), had.into());
                next.insert("retry_at".into(), num(next_fetch));
                st.cache = next;
            }
            Kind::Codex => {
                let live = truthy(st.cache.get("ok")) && !truthy(st.cache.get("local"));
                if live {
                    st.cache.insert("state".into(), state);
                    st.cache.insert("detail".into(), detail);
                    st.cache.insert("stale".into(), true.into());
                    st.cache.insert("retry_at".into(), num(next_fetch));
                    return;
                }
                // No live reading at all: the last Codex turn's snapshot, labelled `local`.
                st.cache = match local.filter(|s| s.windows.as_array().is_some_and(|w| !w.is_empty())) {
                    Some(snap) => {
                        let as_of = if snap.as_of != 0.0 { snap.as_of } else { now };
                        obj_from(json!({"ok": true, "state": state, "detail": detail, "local": true,
                            "windows": snap.windows, "plan": snap.plan, "credits": snap.credits,
                            "fetched_at": num(as_of), "retry_at": num(next_fetch)}))
                    }
                    None => obj_from(json!({"ok": false, "state": state, "detail": detail, "windows": [],
                        "fetched_at": 0.0, "retry_at": num(next_fetch)})),
                };
            }
        }
    }
}

fn obj_from(v: Value) -> Obj {
    match v {
        Value::Object(o) => o,
        _ => Obj::new(),
    }
}

fn read_json(path: &std::path::Path) -> Option<Value> {
    let text = std::fs::read(path).ok()?;
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
    serde_json::from_slice(text).ok()
}

/// The `claudeAiOauth` block of Claude Code's credentials file.
pub fn claude_oauth(path: &std::path::Path) -> Option<Obj> {
    let root = read_json(path)?;
    let oauth = root.as_object()?.get("claudeAiOauth");
    if !truthy(oauth) {
        return Some(Obj::new());
    }
    oauth.and_then(Value::as_object).cloned()
}

fn get_or_retry(url: &str, headers: &[(&str, &str)]) -> Result<Value, Obj> {
    let resp = win::http_get(url, "chat-bridge", headers, TIMEOUT_MS).map_err(|e| failure("offline", &e))?;
    if resp.status == 429 {
        // This endpoint rate-limits; honour Retry-After instead of the generic backoff.
        let retry = resp.retry_after.and_then(|r| r.trim().parse::<f64>().ok()).filter(|r| *r > 0.0);
        let mut f = failure("rate-limited", "HTTP 429 - the usage API is rate-limiting");
        f.insert("retry_after".into(), num(retry.unwrap_or(ERROR_BACKOFF)));
        return Err(f);
    }
    if resp.status >= 400 {
        let mut f = failure("http-error", &format!("HTTP {}", resp.status));
        f.insert("code".into(), resp.status.into());
        return Err(f);
    }
    serde_json::from_slice(&resp.body).map_err(|e| failure("offline", &e.to_string().chars().take(120).collect::<String>()))
}

// ── Claude ───────────────────────────────────────────────────────────────────

pub fn claude_fetch(cred_path: &std::path::Path) -> Obj {
    let Some(oauth) = claude_oauth(cred_path) else {
        return failure("no-credentials", "no ~/.claude/.credentials.json - run `claude` once to sign in");
    };
    let token = get_str(&oauth, "accessToken");
    if token.is_empty() {
        return failure("no-credentials", "no ~/.claude/.credentials.json - run `claude` once to sign in");
    }
    let expires = oauth.get("expiresAt").and_then(to_f64).map_or(0.0, |ms| ms / 1000.0);
    if expires != 0.0 && expires <= util::now() {
        return failure("expired", "the stored access token has expired; run any Claude Code command to refresh it");
    }
    let auth = format!("Bearer {token}");
    let raw = match get_or_retry(
        CLAUDE_URL,
        &[("Authorization", &auth), ("Content-Type", "application/json"), ("anthropic-beta", "oauth-2025-04-20")],
    ) {
        Ok(v) => v,
        Err(mut f) => {
            if let Some(code) = f.remove("code").and_then(|c| c.as_u64()) {
                let state = match code {
                    401 => "auth-rejected",
                    403 => "forbidden",
                    _ => "http-error",
                };
                f.insert("state".into(), state.into());
            }
            return f;
        }
    };
    let Some(raw) = raw.as_object() else { return failure("http-error", "unexpected payload") };
    let extra = obj(raw.get("extra_usage")).filter(|x| truthy(x.get("is_enabled"))).map(|x| {
        json!({"used_credits": x.get("used_credits"), "limit": x.get("monthly_limit"),
               "pct": x.get("utilization"), "currency": x.get("currency")})
    });
    let plan = oauth.get("subscriptionType").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| "".into());
    let tier = oauth.get("rateLimitTier").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| "".into());
    obj_from(json!({"ok": true, "state": "ok", "windows": claude_normalise(raw), "extra_usage": extra,
        "plan": plan, "tier": tier, "fetched_at": num(util::now())}))
}

fn claude_label(e: &Obj, short: bool) -> String {
    if get_str(e, "kind") == "session" {
        return if short { "5h" } else { "session (5h)" }.into();
    }
    let name = obj(e.get("scope")).and_then(|s| obj(s.get("model"))).map(|m| m.get("display_name"));
    match name.flatten().filter(|n| truthy(Some(n))) {
        Some(n) => {
            let n = util::py_str(n);
            if short {
                n
            } else {
                format!("week · {}", n.to_lowercase())
            }
        }
        None => if short { "wk" } else { "week (all models)" }.into(),
    }
}

/// Claude's self-describing `limits` list, plus the older named pools when absent.
pub fn claude_normalise(raw: &Obj) -> Vec<Value> {
    let mut entries: Vec<Value> = raw.get("limits").and_then(Value::as_array).cloned().unwrap_or_default();
    let known: Vec<String> = entries
        .iter()
        .filter_map(|e| e.as_object().map(|o| get_str(o, "kind").to_string()))
        .collect();
    for (field, kind, group) in [("five_hour", "session", "session"), ("seven_day", "weekly_all", "weekly")] {
        if let Some(value) = obj(raw.get(field)) {
            if !known.iter().any(|k| k == kind) {
                let mut v = value.clone();
                v.insert("kind".into(), kind.into());
                v.insert("group".into(), group.into());
                entries.push(Value::Object(v));
            }
        }
    }
    let mut out: Vec<(i32, f64, Value)> = Vec::new();
    for e in entries.iter().filter_map(Value::as_object) {
        let mut pct = e.get("percent").filter(|v| !v.is_null());
        if pct.is_none() {
            pct = e.get("utilization").filter(|v| !v.is_null());
        }
        let Some(pct) = pct.filter(|v| !v.is_boolean()).and_then(to_f64) else { continue };
        let pct = round1(pct);
        let key = get_str(e, "kind").to_string();
        let order = match key.as_str() {
            "session" => 0,
            "weekly_all" => 1,
            "weekly_scoped" => 2,
            _ => 9,
        };
        let severity = e.get("severity").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| "normal".into());
        let resets = e.get("resets_at").and_then(util::epoch).map(|t| t.floor());
        out.push((order, pct, json!({
            "key": key, "group": get_str(e, "group"), "label": claude_label(e, false),
            "short": claude_label(e, true), "pct": num(pct), "severity": severity,
            "resets_at": resets.map(num), "active": e.get("is_active") != Some(&Value::Bool(false)),
        })));
    }
    // Session first, then weekly, then scoped pools: the order the popover uses.
    out.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)));
    out.into_iter().map(|(_, _, v)| v).collect()
}

// ── Codex ────────────────────────────────────────────────────────────────────

fn b64url(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in input.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// `exp` of an unverified JWT: only used to decide whether to send it.
pub fn jwt_exp(token: &str) -> f64 {
    token
        .split('.')
        .nth(1)
        .and_then(b64url)
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("exp").filter(|e| truthy(Some(e))).and_then(to_f64))
        .unwrap_or(0.0)
}

pub fn codex_fetch(auth_path: &std::path::Path) -> Obj {
    let missing = || failure("no-credentials", "no ~/.codex/auth.json - run `codex` once to sign in");
    let Some(raw) = read_json(auth_path) else { return missing() };
    let Some(raw) = raw.as_object() else { return missing() };
    let tokens = obj(raw.get("tokens")).cloned().unwrap_or_default();
    let token = get_str(&tokens, "access_token");
    if token.is_empty() {
        return missing();
    }
    let mode = get_str(raw, "auth_mode");
    if !mode.is_empty() && mode != "chatgpt" {
        return failure("api-key", "Codex is using an API key, which has no rate-limit windows");
    }
    let expires = jwt_exp(token);
    if expires != 0.0 && expires <= util::now() {
        return failure("expired", "the stored Codex token has expired; run any codex command to refresh it");
    }
    let auth = format!("Bearer {token}");
    let account = get_str(&tokens, "account_id");
    let mut headers = vec![("Authorization", auth.as_str())];
    if !account.is_empty() {
        headers.push(("ChatGPT-Account-Id", account));
    }
    let raw = match get_or_retry(CODEX_URL, &headers) {
        Ok(v) => v,
        Err(mut f) => {
            if let Some(code) = f.remove("code").and_then(|c| c.as_u64()) {
                f.insert("state".into(), if code == 401 || code == 403 { "expired" } else { "http-error" }.into());
            }
            return f;
        }
    };
    let Some(raw) = raw.as_object().filter(|r| r.contains_key("rate_limit")) else {
        return failure("http-error", "unexpected payload");
    };
    let rl = obj(raw.get("rate_limit")).cloned().unwrap_or_default();
    let reached = truthy(rl.get("limit_reached"));
    let now = util::now();
    let windows: Vec<Value> = [("primary", "primary_window"), ("secondary", "secondary_window")]
        .iter()
        .filter_map(|(key, field)| codex_window(key, obj(rl.get(*field)), now, reached))
        .collect();
    let plan = raw.get("plan_type").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| "".into());
    obj_from(json!({"ok": true, "state": "ok", "windows": windows, "plan": plan,
        "credits": credits(raw.get("credits")), "limit_reached": reached,
        "fetched_at": num(now), "local": false}))
}

fn credits(c: Option<&Value>) -> Value {
    match obj(c).filter(|c| truthy(c.get("has_credits"))) {
        Some(c) => json!({"balance": c.get("balance"), "unlimited": truthy(c.get("unlimited"))}),
        None => Value::Null,
    }
}

fn codex_labels(sec: Option<f64>) -> (String, String) {
    let Some(sec) = sec.filter(|s| *s != 0.0) else { return ("window".into(), "?".into()) };
    let h = sec / 3600.0;
    if h < 24.0 {
        let n = h.round_ties_even() as i64;
        return (format!("{n}h"), format!("{n}h"));
    }
    let d = (h / 24.0).round_ties_even() as i64;
    if d == 7 {
        ("week".into(), "wk".into())
    } else {
        (format!("{d}d"), format!("{d}d"))
    }
}

/// One Codex window. The live payload speaks seconds; the rollout snapshot minutes.
pub fn codex_window(key: &str, w: Option<&Obj>, now: f64, limit_reached: bool) -> Option<Value> {
    let w = w?;
    let pct = round1(float_or_zero(w, "used_percent")?);
    let mut sec = w.get("limit_window_seconds").filter(|v| !v.is_null()).and_then(to_f64);
    if sec.is_none() {
        sec = w.get("window_minutes").filter(|v| !v.is_null()).and_then(to_f64).map(|m| m * 60.0);
    }
    let resets_raw = if truthy(w.get("reset_at")) { w.get("reset_at") } else { w.get("resets_at") };
    let resets = if resets_raw.map_or(true, Value::is_null) {
        w.get("reset_after_seconds").filter(|v| !v.is_null()).and_then(to_f64).map(|a| now + a)
    } else if truthy(resets_raw) {
        resets_raw.and_then(to_f64)
    } else {
        None
    };
    let (long, short) = codex_labels(sec);
    let severity = if pct >= 100.0 || (limit_reached && key == "primary") {
        "critical"
    } else if pct >= 80.0 {
        "warning"
    } else {
        "normal"
    };
    Some(json!({"key": key, "label": long, "short": short, "pct": num(pct), "severity": severity,
        "resets_at": resets.filter(|r| *r != 0.0).map(num), "window_sec": sec.map(num), "active": true}))
}

pub struct LocalSnapshot {
    pub windows: Value,
    pub plan: Value,
    pub credits: Value,
    pub as_of: f64,
}

/// The rate-limit block Codex wrote with its most recent turn (sessions/y/m/d/rollout-*.jsonl).
pub fn local_snapshot(root: &std::path::Path) -> Option<LocalSnapshot> {
    let cutoff = util::now() - LOCAL_LOOKBACK_DAYS * 86400.0;
    let mut found: Vec<(f64, PathBuf)> = Vec::new();
    let mut level = vec![root.to_path_buf()];
    for _ in 0..3 {
        let mut next = Vec::new();
        for dir in &level {
            if let Ok(entries) = std::fs::read_dir(dir) {
                next.extend(entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()));
            }
        }
        level = next;
    }
    for dir in &level {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("rollout-") && name.ends_with(".jsonl")) {
                continue;
            }
            let Some(mt) = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) else {
                continue;
            };
            if mt.as_secs_f64() >= cutoff {
                found.push((mt.as_secs_f64(), e.path()));
            }
        }
    }
    found.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    for (_, path) in found.into_iter().take(5) {
        let Some((rl, at)) = last_rate_limits(&path) else { continue };
        let reached = truthy(rl.get("rate_limit_reached_type"));
        let now = util::now();
        let windows: Vec<Value> = ["primary", "secondary"]
            .iter()
            .filter_map(|k| codex_window(k, obj(rl.get(*k)), now, reached))
            .collect();
        let plan = rl.get("plan_type").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| "".into());
        return Some(LocalSnapshot { windows: Value::Array(windows), plan, credits: credits(rl.get("credits")), as_of: at });
    }
    None
}

fn last_rate_limits(path: &std::path::Path) -> Option<(Obj, f64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(size.saturating_sub(TAIL_BYTES))).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    for raw in data.split(|&b| b == b'\n').rev() {
        if memchr::memmem::find(raw, b"\"rate_limits\"").is_none() {
            continue;
        }
        let Ok(o) = serde_json::from_str::<Value>(&String::from_utf8_lossy(raw)) else { continue };
        let Some(rl) = o.get("payload").and_then(|p| p.get("rate_limits")).and_then(Value::as_object) else { continue };
        if truthy(rl.get("primary")) || truthy(rl.get("secondary")) {
            let ts = o.get("timestamp").and_then(Value::as_str).unwrap_or("");
            let at = ts.get(..19).and_then(util::parse_iso).unwrap_or(0.0);
            return Some((rl.clone(), at));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counting(kind: Kind, path: PathBuf) -> (Arc<Reader>, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        let r = Reader::with_fetch(kind, path, PathBuf::new(), Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
            obj_from(json!({"ok": true, "state": "ok", "windows": []}))
        }));
        (r, n)
    }

    fn state(s: &str) -> Obj {
        obj_from(json!({"state": s}))
    }

    #[test]
    fn new_credential_file_is_detected_once() {
        let dir = crate::scan::tests::tempdir::Dir::new();
        let path = dir.0.join("credentials.json");
        let (r, _) = counting(Kind::Claude, path.clone());
        let mut st = r.lock();
        assert!(!r.credentials_changed(&mut st));
        std::fs::write(&path, "{}").unwrap();
        assert!(r.credentials_changed(&mut st));
        assert!(!r.credentials_changed(&mut st));
    }

    #[test]
    fn unchanged_credentials_keep_auth_backoff() {
        let dir = crate::scan::tests::tempdir::Dir::new();
        let (r, n) = counting(Kind::Claude, dir.0.join("missing.json"));
        r.set_for_test(state("expired"), 9_999_999_999.0, None);
        r.status(true);
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn renewed_credentials_bypass_auth_backoff() {
        let dir = crate::scan::tests::tempdir::Dir::new();
        let path = dir.0.join("credentials.json");
        std::fs::write(&path, "{}").unwrap();
        let (r, n) = counting(Kind::Claude, path);
        r.set_for_test(state("expired"), 9_999_999_999.0, Some((1, 1)));
        r.status(true);
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn changed_credentials_do_not_bypass_rate_limit() {
        let dir = crate::scan::tests::tempdir::Dir::new();
        let path = dir.0.join("credentials.json");
        std::fs::write(&path, "{}").unwrap();
        let (r, n) = counting(Kind::Claude, path);
        r.set_for_test(state("rate-limited"), 9_999_999_999.0, Some((1, 1)));
        r.status(true);
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn expired_token_is_not_sent() {
        let dir = crate::scan::tests::tempdir::Dir::new();
        let path = dir.0.join(".credentials.json");
        std::fs::write(&path, r#"{"claudeAiOauth":{"accessToken":"PRIVATE","expiresAt":1000}}"#).unwrap();
        assert_eq!(get_str(&claude_fetch(&path), "state"), "expired");
    }

    #[test]
    fn failure_keeps_last_good_numbers_stale() {
        let (r, _) = counting(Kind::Claude, PathBuf::from("x"));
        r.set_for_test(obj_from(json!({"ok": true, "state": "ok", "windows": [1]})), 0.0, None);
        let fail = Reader::with_fetch(Kind::Claude, PathBuf::from("x"), PathBuf::new(), Box::new(|| failure("offline", "x")));
        fail.set_for_test(r.lock().cache.clone(), 0.0, None);
        let out = fail.status(true);
        assert_eq!(get_str(&out, "state"), "offline");
        assert_eq!(out.get("stale"), Some(&Value::Bool(true)));
        assert_eq!(out.get("windows"), Some(&json!([1])));
    }

    #[test]
    fn named_response_has_short_and_weekly() {
        let raw = obj_from(json!({"five_hour": {"utilization": 16, "resets_at": 200},
                                  "seven_day": {"utilization": 37, "resets_at": 400}}));
        let w = claude_normalise(&raw);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0]["short"], "5h");
        assert_eq!(w[1]["short"], "wk");
        assert_eq!(w[1]["pct"], 37.0);
    }

    #[test]
    fn new_response_wins_over_named_fallback() {
        let raw = obj_from(json!({"limits": [{"kind": "session", "percent": 25, "resets_at": 200}],
                                  "five_hour": {"utilization": 16, "resets_at": 200}}));
        let w = claude_normalise(&raw);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0]["pct"], 25.0);
    }

    #[test]
    fn explicit_inactive_and_missing_percentage() {
        let raw = obj_from(json!({"limits": [
            {"kind": "session", "percent": 10, "resets_at": 200, "is_active": false},
            {"kind": "weekly_all", "resets_at": 400}]}));
        let w = claude_normalise(&raw);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0]["active"], false);
    }

    #[test]
    fn scoped_pool_label() {
        let raw = obj_from(json!({"limits": [{"kind": "weekly_scoped", "percent": 80, "resets_at": "2026-01-01T00:00:00.9Z",
            "scope": {"model": {"display_name": "Opus"}}}]}));
        let w = claude_normalise(&raw);
        assert_eq!(w[0]["short"], "Opus");
        assert_eq!(w[0]["label"], "week · opus");
        assert_eq!(w[0]["resets_at"], 1767225600.0);
    }

    #[test]
    fn codex_windows() {
        let w = obj_from(json!({"used_percent": 85.04, "limit_window_seconds": 18000, "reset_after_seconds": 100}));
        let v = codex_window("primary", Some(&w), 1000.0, false).unwrap();
        assert_eq!((v["short"].as_str(), v["pct"].as_f64(), v["severity"].as_str(), v["resets_at"].as_f64()),
                   (Some("5h"), Some(85.0), Some("warning"), Some(1100.0)));
        let w = obj_from(json!({"used_percent": 3, "window_minutes": 10080, "resets_at": 5000}));
        let v = codex_window("secondary", Some(&w), 1000.0, true).unwrap();
        assert_eq!((v["short"].as_str(), v["resets_at"].as_f64(), v["severity"].as_str()), (Some("wk"), Some(5000.0), Some("normal")));
    }

    #[test]
    fn jwt_expiry() {
        // {"exp":1700000000}
        assert_eq!(jwt_exp("x.eyJleHAiOjE3MDAwMDAwMDB9.y"), 1_700_000_000.0);
        assert_eq!(jwt_exp("garbage"), 0.0);
    }
}
