//! Renew an expired Claude Code sign-in by running Claude Code once. Opt-in.
//!
//! Claude Code's access token lasts about 8 hours and only Claude Code renews it,
//! whenever it runs. This never touches the credentials: it runs the smallest
//! possible request (Haiku, one-character reply, no tools, MCP or settings) and
//! lets Claude Code renew its own sign-in. It runs only when "Renew Claude
//! sign-in" is on, the access token has expired, the long-lived sign-in has not,
//! and no attempt was made in the last 8 hours (remembered across restarts).
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::accounts::claude_oauth;
use crate::util::{self, to_f64};

const MIN_GAP: f64 = 8.0 * 3600.0;
const TIMEOUT: Duration = Duration::from_secs(120);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const PING: &[&str] = &[
    "-p", ".", "--model", "haiku", "--system-prompt", "Reply with one character.", "--tools", "",
    "--strict-mcp-config", "--setting-sources", "", "--no-session-persistence", "--output-format", "json",
];
pub const PLAIN: &[&str] = &["-p", ".", "--model", "haiku", "--output-format", "json"]; // older Claude Code

pub const REFRESH_HINT: &str = "Session expired · Reconnect in Claude Code";
pub const SIGN_IN_HINT: &str = "Sign-in required · Reconnect Claude";

pub type Runner = Arc<dyn Fn(&str, &[&str]) -> String + Send + Sync>;
pub type Finder = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// (access token expiry, sign-in expiry) in epoch seconds.
pub fn credentials(cred_path: &Path) -> Option<(f64, f64)> {
    let oauth = claude_oauth(cred_path)?;
    let secs = |k: &str| oauth.get(k).and_then(to_f64).map_or(0.0, |ms| ms / 1000.0);
    Some((secs("expiresAt"), secs("refreshTokenExpiresAt")))
}

pub fn token_valid(cred_path: &Path, now: f64) -> bool {
    credentials(cred_path).is_some_and(|(expires, _)| expires > now)
}

pub fn find_cli() -> Option<String> {
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .collect();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for ext in &exts {
                let candidate = dir.join(format!("claude{ext}"));
                if candidate.is_file() {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
        }
    }
    let home = util::home();
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
    [appdata.join("npm").join("claude.cmd"), home.join(".local/bin/claude.exe"), home.join(".claude/local/claude.exe")]
        .into_iter()
        .find(|c| c.is_file())
        .map(|c| c.to_string_lossy().into_owned())
}

/// Runs Claude Code from an empty folder (no project CLAUDE.md), returning its output.
pub fn run(cli: &str, args: &[&str]) -> String {
    let folder = std::env::temp_dir().join("tokentaskbar-renew");
    let _ = std::fs::create_dir_all(&folder);
    let child = Command::new(cli)
        .args(args)
        .current_dir(&folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("MAX_THINKING_TOKENS", "0")
        .env("DISABLE_NON_ESSENTIAL_MODEL_CALLS", "1")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    let Ok(mut child) = child else { return String::new() };
    let pipe = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = pipe(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = pipe(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(200)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return String::new();
            }
        }
    }
    let mut text = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    text.push_str(&String::from_utf8_lossy(&err.join().unwrap_or_default()));
    text
}

#[derive(Default)]
struct Shared {
    running: bool,
    result: String,
    last_attempt: f64,
}

pub struct Renewer {
    state_path: PathBuf,
    settings_path: PathBuf,
    cred_path: PathBuf,
    shared: Arc<Mutex<Shared>>,
    runner: Runner,
    finder: Finder,
    background: bool,
}

impl Renewer {
    pub fn new(state_path: PathBuf, settings_path: PathBuf, cred_path: PathBuf) -> Self {
        Self::with(state_path, settings_path, cred_path, Arc::new(run), Arc::new(find_cli), true)
    }

    pub fn with(state_path: PathBuf, settings_path: PathBuf, cred_path: PathBuf, runner: Runner, finder: Finder, background: bool) -> Self {
        let mut shared = Shared::default();
        if let Some(saved) = std::fs::read(&state_path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            shared.last_attempt = saved.get("last_attempt").and_then(to_f64).unwrap_or(0.0);
            shared.result = saved.get("result").and_then(Value::as_str).unwrap_or("").to_string();
        }
        Renewer { state_path, settings_path, cred_path, shared: Arc::new(Mutex::new(shared)), runner, finder, background }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn running(&self) -> bool {
        self.lock().running
    }

    pub fn last_attempt(&self) -> f64 {
        self.lock().last_attempt
    }

    #[cfg(test)]
    pub fn result(&self) -> String {
        self.lock().result.clone()
    }

    fn enabled(&self) -> bool {
        std::fs::read(&self.settings_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).ok())
            .is_some_and(|v| v.get("RenewClaude") == Some(&Value::Bool(true)))
    }

    fn save(path: &Path, s: &Shared) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, json!({"last_attempt": s.last_attempt, "result": s.result}).to_string());
    }

    /// Called once per worker tick. Returns the status note for the Claude chip.
    pub fn check(&self, account_state: &str, now: f64) -> String {
        if self.running() {
            return "Renewing Claude sign-in…".into();
        }
        if account_state != "expired" {
            return String::new();
        }
        let cred = credentials(&self.cred_path);
        if cred.is_some_and(|(expires, _)| expires > now) {
            return String::new(); // Claude Code already renewed it; the reader picks that up.
        }
        match cred {
            None => return SIGN_IN_HINT.into(),
            Some((_, login)) if login != 0.0 && login <= now => return SIGN_IN_HINT.into(),
            _ => {}
        }
        if !self.enabled() {
            return REFRESH_HINT.into();
        }
        let mut s = self.lock();
        if now - s.last_attempt < MIN_GAP {
            return if s.result == "signed-out" { SIGN_IN_HINT } else { REFRESH_HINT }.into();
        }
        s.last_attempt = now; // Persist first so a crash can never cause a loop.
        let Some(cli) = (self.finder)() else {
            s.result = "no-cli".into();
            Self::save(&self.state_path, &s);
            return REFRESH_HINT.into();
        };
        s.result = "running".into();
        Self::save(&self.state_path, &s);
        s.running = true;
        drop(s);
        let (shared, runner, cred_path, state_path) =
            (self.shared.clone(), self.runner.clone(), self.cred_path.clone(), self.state_path.clone());
        let job = move || {
            let mut output = runner(&cli, PING);
            if !token_valid(&cred_path, util::now()) && output.to_lowercase().contains("unknown option") {
                output = runner(&cli, PLAIN);
            }
            let result = if token_valid(&cred_path, util::now()) {
                "ok"
            } else {
                let text = output.to_lowercase();
                if text.contains("login") || text.contains("log in") { "signed-out" } else { "failed" }
            };
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            s.result = result.into();
            Self::save(&state_path, &s);
            s.running = false;
        };
        if self.background {
            std::thread::spawn(job);
        } else {
            job();
        }
        "Renewing Claude sign-in…".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::tempdir::Dir;
    use std::sync::Mutex as M;

    const NOW: f64 = 1_790_900_000.0;

    struct Fixture {
        dir: Dir,
        calls: Arc<M<Vec<Vec<String>>>>,
    }

    impl Fixture {
        fn new() -> Self {
            let f = Fixture { dir: Dir::new(), calls: Arc::new(M::new(Vec::new())) };
            f.write_cred(NOW - 60.0, NOW + 20.0 * 86400.0);
            f.enable(true);
            f
        }
        fn cred(&self) -> PathBuf {
            self.dir.0.join(".credentials.json")
        }
        fn write_cred(&self, expires: f64, login: f64) {
            std::fs::write(self.cred(), json!({"claudeAiOauth": {"accessToken": "x",
                "expiresAt": expires * 1000.0, "refreshTokenExpiresAt": login * 1000.0}}).to_string()).unwrap();
        }
        fn enable(&self, on: bool) {
            std::fs::write(self.dir.0.join("widget-settings.json"), json!({"RenewClaude": on}).to_string()).unwrap();
        }
        /// `renews`: the fake Claude Code writes a fresh token when given these args.
        fn renewer(&self, output: &'static [&'static str], renews_on: Option<&'static [&'static str]>) -> Renewer {
            let calls = self.calls.clone();
            let cred = self.cred();
            let n = Arc::new(M::new(0usize));
            let runner: Runner = Arc::new(move |_cli, args| {
                calls.lock().unwrap().push(args.iter().map(|s| s.to_string()).collect());
                if renews_on.is_some_and(|want| want == args) {
                    std::fs::write(&cred, json!({"claudeAiOauth": {"accessToken": "x",
                        "expiresAt": (util::now() + 8.0 * 3600.0) * 1000.0,
                        "refreshTokenExpiresAt": (NOW + 20.0 * 86400.0) * 1000.0}}).to_string()).unwrap();
                }
                let mut i = n.lock().unwrap();
                let text = output.get(*i).or(output.last()).unwrap_or(&"").to_string();
                *i += 1;
                text
            });
            Renewer::with(self.dir.0.join("data/claude-renew.json"), self.dir.0.join("widget-settings.json"),
                          self.cred(), runner, Arc::new(|| Some("claude".into())), false)
        }
        fn count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    #[test]
    fn off_by_default_never_runs() {
        let f = Fixture::new();
        std::fs::write(f.dir.0.join("widget-settings.json"), "{}").unwrap();
        assert_eq!(f.renewer(&[""], Some(PING)).check("expired", NOW), REFRESH_HINT);
        assert_eq!(f.count(), 0);
    }

    #[test]
    fn only_when_expired() {
        let f = Fixture::new();
        assert_eq!(f.renewer(&[""], Some(PING)).check("ok", NOW), "");
        assert_eq!(f.renewer(&[""], Some(PING)).check("rate-limited", NOW), "");
        assert_eq!(f.count(), 0);
    }

    #[test]
    fn runs_once_then_waits_eight_hours_across_restarts() {
        let f = Fixture::new();
        f.renewer(&["boom"], None).check("expired", NOW);
        assert_eq!(f.count(), 1);
        assert_eq!(f.renewer(&["boom"], None).check("expired", NOW + 3600.0), REFRESH_HINT);
        f.renewer(&["boom"], None).check("expired", NOW + 7.9 * 3600.0);
        assert_eq!(f.count(), 1);
        f.renewer(&["boom"], None).check("expired", NOW + 8.1 * 3600.0);
        assert_eq!(f.count(), 2);
    }

    #[test]
    fn success_is_judged_by_a_renewed_token() {
        let f = Fixture::new();
        let r = f.renewer(&[""], Some(PING));
        r.check("expired", NOW);
        assert_eq!(r.result(), "ok");
        assert!(token_valid(&f.cred(), util::now()));
    }

    #[test]
    fn expired_login_needs_a_real_sign_in() {
        let f = Fixture::new();
        f.write_cred(NOW - 60.0, NOW - 1.0);
        assert_eq!(f.renewer(&[""], Some(PING)).check("expired", NOW), SIGN_IN_HINT);
        assert_eq!(f.count(), 0);
    }

    #[test]
    fn signed_out_reply_asks_for_sign_in() {
        let f = Fixture::new();
        let r = f.renewer(&["Invalid API key · Please run /login"], None);
        r.check("expired", NOW);
        assert_eq!(r.check("expired", NOW + 60.0), SIGN_IN_HINT);
    }

    #[test]
    fn already_renewed_does_not_run() {
        let f = Fixture::new();
        f.write_cred(NOW + 3600.0, NOW + 20.0 * 86400.0);
        assert_eq!(f.renewer(&[""], Some(PING)).check("expired", NOW), "");
        assert_eq!(f.count(), 0);
    }

    #[test]
    fn older_cli_gets_plain_retry() {
        let f = Fixture::new();
        let r = f.renewer(&["error: unknown option '--tools'", ""], Some(PLAIN));
        r.check("expired", NOW);
        let calls = f.calls.lock().unwrap().clone();
        let expect: Vec<Vec<String>> = [PING, PLAIN].iter().map(|a| a.iter().map(|s| s.to_string()).collect()).collect();
        assert_eq!(calls, expect);
        assert_eq!(r.result(), "ok");
    }
}
