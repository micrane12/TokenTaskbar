//! Token Taskbar collector. Sends one JSON summary line to the widget over its
//! private stdout pipe every 10 seconds. No listening server, no chat export.
//!
//! `--once` prints a single summary and exits. `--bench` times a cold and a
//! warm scan of the local session logs.
mod accounts;
mod renew;
mod scan;
mod signin;
mod util;
mod win;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use accounts::{Reader, REFRESH_SECONDS};
use util::{get_str, num, obj, to_f64, truthy, Obj};

const BRIDGE_URL: &str = "http://127.0.0.1:5765/ccusage";
const TICK: Duration = Duration::from_secs(10);
const AUTH_FAILURES: [&str; 3] = ["expired", "no-credentials", "auth-rejected"];

struct Readers {
    claude: Arc<Reader>,
    codex: Arc<Reader>,
}

impl Readers {
    fn get(&self, key: &str) -> &Arc<Reader> {
        if key == "claude" {
            &self.claude
        } else {
            &self.codex
        }
    }
}

type Accounts = Vec<(&'static str, Obj)>;

fn account<'a>(accounts: &'a Accounts, key: &str) -> Option<&'a Obj> {
    accounts.iter().find(|(k, _)| *k == key).map(|(_, a)| a)
}

/// Quota windows the widget can draw; invalid percentages are dropped.
fn normalize(account: Option<&Obj>, now: f64) -> Vec<Value> {
    let Some(windows) = account.and_then(|a| a.get("windows")).and_then(Value::as_array) else { return vec![] };
    let mut out = Vec::new();
    for item in windows.iter().filter_map(Value::as_object) {
        let Some(pct) = item.get("pct").and_then(to_f64) else { continue };
        let Some(reset) = util::float_or_zero(item, "resets_at") else { continue };
        if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
            continue;
        }
        let key = get_str(item, "key");
        let short = get_str(item, "short");
        let label = [short, get_str(item, "label")].into_iter().find(|s| !s.is_empty()).unwrap_or("quota");
        let slot = if matches!(key, "session" | "primary") || short == "5h" {
            "short"
        } else if matches!(key, "weekly_all" | "secondary") || short == "wk" {
            "weekly"
        } else {
            "other"
        };
        let active = item.get("active").map_or(true, |v| v.as_bool().unwrap_or(true));
        out.push(json!({"label": label, "used": num(pct), "reset": num(reset), "slot": slot,
                        "active": active, "valid": reset > now}));
    }
    out
}

/// Always the short pool then the weekly one; a missing pool stays in place
/// as unavailable, and scoped pools never stand in for it.
fn display_windows(windows: Vec<Value>) -> Value {
    let pick = |slot: &str, label: &str| {
        windows.iter().find(|w| w["slot"] == slot).cloned().unwrap_or_else(|| {
            json!({"label": label, "slot": slot, "used": 0, "reset": 0, "valid": false})
        })
    };
    json!([pick("short", "5h"), pick("weekly", "wk")])
}

fn snapshot(collector: &mut scan::Collector, accounts: &Accounts, now: f64, claude_note: &str, claude_extra: &Value) -> Value {
    let providers: Vec<Value> = collector
        .snapshot(now)
        .into_iter()
        .map(|p| {
            let a = account(accounts, p.id);
            let empty = Obj::new();
            let a_ref = a.unwrap_or(&empty);
            let origin = a_ref.get("_origin").filter(|v| truthy(Some(v))).cloned();
            let local = truthy(a_ref.get("local"));
            let mut out = json!({
                "id": p.id, "name": p.name, "tokens5h": p.tokens_5h, "tokensWeek": p.tokens_week,
                "found": p.found, "windows": display_windows(normalize(a, now)),
                "state": a_ref.get("state").cloned().unwrap_or_else(|| "loading".into()),
                "source": origin.unwrap_or_else(|| if local { "last session" } else { "account" }.into()),
                "stale": truthy(a_ref.get("stale")) || local,
                "observed": a_ref.get("fetched_at").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!(0)),
                "note": if p.id == "claude" { claude_note } else { "" },
            });
            if p.id == "claude" {
                if let (Some(o), Some(extra)) = (out.as_object_mut(), claude_extra.as_object()) {
                    o.extend(extra.clone());
                }
            }
            out
        })
        .collect();
    let machine = std::env::var("COMPUTERNAME").ok().filter(|m| !m.is_empty()).unwrap_or_else(|| "This PC".into());
    json!({"generated": num(now), "machine": machine, "providers": providers})
}

/// Chat Bridge's authoritative counters, when it runs here; never its estimates.
fn bridge_accounts() -> Option<Accounts> {
    let resp = win::http_get(BRIDGE_URL, "TokenTaskbar", &[], 2000).ok()?;
    if resp.status >= 400 {
        return None;
    }
    let raw: Value = serde_json::from_slice(&resp.body).ok()?;
    let mut out = Accounts::new();
    for (key, field) in [("claude", "account"), ("codex", "codex")] {
        let mut a = obj(raw.get(field))?.clone();
        if a.get("windows").is_some_and(|w| !w.is_array()) {
            return None;
        }
        a.insert("_origin".into(), "Bridge cache".into());
        out.push((key, a));
    }
    Some(out)
}

fn account_status(readers: &Readers, block: bool) -> Accounts {
    if let Some(mut shared) = bridge_accounts() {
        // Seed the standalone readers too, keeping the provider's retry deadline
        // if Bridge disappears. No separate provider request is made here.
        for (key, a) in shared.iter_mut() {
            if *key == "claude" && AUTH_FAILURES.contains(&get_str(a, "state")) {
                // An older Bridge may hold on to an auth failure after Claude Code
                // renews; let the standalone reader see the new credentials.
                *a = readers.claude.status(block);
                continue;
            }
            let retry = a.get("retry_at").and_then(to_f64).unwrap_or(0.0);
            readers.get(key).seed(a.clone(), (util::now() + REFRESH_SECONDS).max(retry));
        }
        return shared;
    }
    if block {
        let codex = Arc::clone(&readers.codex);
        let job = std::thread::spawn(move || codex.status(true));
        let claude = readers.claude.status(true);
        let codex = job.join().unwrap_or_default();
        return vec![("codex", codex), ("claude", claude)];
    }
    vec![("codex", readers.codex.status(false)), ("claude", readers.claude.status(false))]
}

fn restore_accounts(path: &Path, readers: &Readers) {
    let Some(saved) = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return };
    let now = util::now();
    for key in ["claude", "codex"] {
        let Some(a) = obj(saved.get(key)) else { continue };
        if a.get("windows").is_some_and(|w| !w.is_array()) {
            continue;
        }
        let observed = a.get("fetched_at").and_then(to_f64).unwrap_or(0.0);
        if observed > now || observed < now - 7.0 * 86400.0 {
            continue;
        }
        let mut a = a.clone();
        a.insert("stale".into(), true.into());
        a.insert("_origin".into(), "Saved reading".into());
        let retry = a.get("retry_at").and_then(to_f64).unwrap_or(0.0);
        readers.get(key).seed(a, retry);
    }
}

/// Writes the last-known counters (never tokens or error text) when they change.
fn save_accounts(path: &Path, accounts: &Accounts, previous: Option<String>) -> Option<String> {
    const FIELDS: [&str; 7] = ["ok", "state", "windows", "stale", "fetched_at", "retry_at", "local"];
    let mut root = Obj::new();
    for (key, a) in accounts {
        let kept: Obj = FIELDS.iter().filter_map(|f| a.get(*f).map(|v| (f.to_string(), v.clone()))).collect();
        root.insert(key.to_string(), Value::Object(kept));
    }
    let text = Value::Object(root).to_string();
    if previous.as_deref() == Some(text.as_str()) {
        return previous;
    }
    let write = || -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, &text)?;
        std::fs::rename(&temporary, path)
    };
    match write() {
        Ok(()) => Some(text),
        Err(_) => previous,
    }
}

fn app_root() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn bench() {
    let start = Instant::now();
    let mut collector = scan::Collector::from_env();
    let now = util::now();
    let totals = collector.snapshot(now);
    let cold = start.elapsed();
    let start = Instant::now();
    collector.snapshot(now + 3.0);
    let warm = start.elapsed();
    println!("cold scan {:.3}s  warm rescan {:.4}s  files {}  records {}", cold.as_secs_f64(), warm.as_secs_f64(),
             collector.file_count(), collector.record_count());
    for p in totals {
        println!("{} 5h={} week={} found={}", p.id, p.tokens_5h, p.tokens_week, p.found);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--bench") {
        bench();
        return;
    }
    if args.iter().any(|a| a == "--accounts") {
        // Ask both providers directly (not through Chat Bridge). Prints no tokens.
        for (name, reader) in [("claude", Reader::claude()), ("codex", Reader::codex())] {
            let a = reader.status(true);
            let fields: Obj = ["ok", "state", "detail", "plan", "local", "stale", "windows"]
                .iter()
                .filter_map(|k| a.get(*k).map(|v| (k.to_string(), v.clone())))
                .collect();
            println!("{name}: {}", Value::Object(fields));
        }
        return;
    }
    let once = args.iter().any(|a| a == "--once");
    let root = app_root();
    let data = root.join("data");
    let cache = data.join("quota-cache.json");
    let cred_path = accounts::claude_cred_path();
    let readers = Readers { claude: Reader::claude(), codex: Reader::codex() };
    restore_accounts(&cache, &readers);
    let renewer = renew::Renewer::new(data.join("claude-renew.json"), root.join("widget-settings.json"), cred_path.clone());
    let mut watch = signin::SignInWatch::new(&data, cred_path);

    // The first log scan and the first account requests overlap.
    let mut collector = scan::Collector::from_env();
    let mut accounts = std::thread::scope(|s| {
        let job = s.spawn(|| account_status(&readers, true));
        collector.scan(util::now());
        job.join().unwrap_or_default()
    });

    let mut saved = None;
    let stdout = std::io::stdout();
    loop {
        saved = save_accounts(&cache, &accounts, saved);
        let now = util::now();
        let claude = account(&accounts, "claude").cloned().unwrap_or_default();
        // While Bridge supplies the counters, Bridge's own Claude Code use keeps the sign-in fresh.
        let note = if get_str(&claude, "_origin") == "Bridge cache" {
            String::new()
        } else {
            renewer.check(get_str(&claude, "state"), now)
        };
        // Claude Code writes the new token while the renewal runs; allow for the tick delay.
        let renewing = renewer.running() || now - renewer.last_attempt() < 180.0;
        let extra = watch.check(now, renewing);
        let line = snapshot(&mut collector, &accounts, now, &note, &extra).to_string();
        let mut out = stdout.lock();
        if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
            return; // The widget closed the pipe.
        }
        drop(out);
        if once {
            return;
        }
        std::thread::sleep(TICK);
        accounts = account_status(&readers, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: Value) -> Obj {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn expired_is_not_reset_to_zero() {
        let r = normalize(Some(&a(json!({"windows": [{"pct": 85, "resets_at": 90}]}))), 100.0);
        assert_eq!(r[0]["used"], 85.0);
        assert_eq!(r[0]["valid"], false);
    }

    #[test]
    fn invalid_percentages_are_rejected() {
        let r = normalize(Some(&a(json!({"windows": [{"pct": "nan"}, {"pct": -1}, {"pct": 101}, {"resets_at": 5}]}))), 100.0);
        assert!(r.is_empty());
    }

    #[test]
    fn inactive_reported_pool_is_visible_but_missing_reset_unavailable() {
        let r = normalize(Some(&a(json!({"windows": [{"pct": 0}, {"pct": 20, "resets_at": 200, "active": false}]}))), 100.0);
        assert_eq!(r[0]["valid"], false);
        assert_eq!(r[1]["valid"], true);
        assert_eq!(r[1]["active"], false);
    }

    #[test]
    fn valid_zero_and_full_quota() {
        let r = normalize(Some(&a(json!({"windows": [{"pct": 0, "resets_at": 200}, {"pct": 100, "resets_at": 200}]}))), 100.0);
        assert!(r.iter().all(|w| w["valid"] == true));
    }

    #[test]
    fn missing_short_does_not_shift_weekly() {
        let raw = a(json!({"limits": [{"kind": "weekly_all", "percent": 37, "resets_at": 400}]}));
        let windows = json!({"windows": accounts::claude_normalise(&raw)});
        let d = display_windows(normalize(Some(&a(windows)), 100.0));
        assert_eq!(d[0]["valid"], false);
        assert_eq!(d[0]["label"], "5h");
        assert_eq!(d[1]["used"], 37.0);
    }

    #[test]
    fn scoped_pool_does_not_replace_all_models() {
        let raw = a(json!({"limits": [{"kind": "weekly_scoped", "percent": 80, "resets_at": 400,
                                       "scope": {"model": {"display_name": "Opus"}}}]}));
        let windows = json!({"windows": accounts::claude_normalise(&raw)});
        let d = display_windows(normalize(Some(&a(windows)), 100.0));
        assert!(d.as_array().unwrap().iter().all(|w| w["valid"] == false));
    }

    #[test]
    fn named_response_shows_both_pools() {
        let raw = a(json!({"five_hour": {"utilization": 16, "resets_at": 200}, "seven_day": {"utilization": 37, "resets_at": 400}}));
        let windows = json!({"windows": accounts::claude_normalise(&raw)});
        let d = display_windows(normalize(Some(&a(windows)), 100.0));
        assert_eq!((d[0]["used"].as_f64(), d[1]["used"].as_f64()), (Some(16.0), Some(37.0)));
        assert!(d.as_array().unwrap().iter().all(|w| w["valid"] == true));
    }

    #[test]
    fn cache_does_not_store_credential_or_error_fields() {
        let dir = scan::tests::tempdir::Dir::new();
        let path = dir.0.join("quota.json");
        let accounts = vec![("claude", a(json!({"ok": true, "windows": [], "access_token": "PRIVATE", "detail": "PRIVATE ERROR"})))];
        let text = save_accounts(&path, &accounts, None).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert_eq!(raw, text);
        assert!(!raw.contains("PRIVATE"));
        assert_eq!(serde_json::from_str::<Value>(&raw).unwrap()["claude"]["windows"], json!([]));
        // Unchanged contents are not rewritten.
        std::fs::remove_file(&path).unwrap();
        save_accounts(&path, &accounts, Some(text));
        assert!(!path.exists());
    }

    #[test]
    fn saved_reading_is_restored_as_stale() {
        let dir = scan::tests::tempdir::Dir::new();
        let path = dir.0.join("quota.json");
        let fetched = util::now() - 600.0;
        std::fs::write(&path, json!({"claude": {"ok": true, "state": "ok", "windows": [{"pct": 5}], "fetched_at": fetched},
                                     "codex": {"ok": true, "windows": [], "fetched_at": 1}}).to_string()).unwrap();
        let readers = Readers {
            claude: Reader::with_fetch(accounts::Kind::Claude, dir.0.join("none"), PathBuf::new(), Box::new(Obj::new)),
            codex: Reader::with_fetch(accounts::Kind::Codex, dir.0.join("none"), PathBuf::new(), Box::new(Obj::new)),
        };
        restore_accounts(&path, &readers);
        // retry_at absent -> due now; the fake fetch fails, so the saved numbers stay, marked stale.
        let claude = readers.claude.status(true);
        assert_eq!(claude["windows"], json!([{"pct": 5}]));
        assert_eq!(claude["stale"], true);
        // A reading older than a week is ignored.
        assert_eq!(readers.codex.status(true)["windows"], json!([]));
    }
}
