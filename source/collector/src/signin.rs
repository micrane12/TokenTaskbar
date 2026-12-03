//! Watch Claude Code's sign-in file and record what happens to it. Read-only.
//!
//! Claude Code keeps two expiries in ~/.claude/.credentials.json: an access token
//! (about 8 hours, renewed whenever Claude Code runs) and the long-lived sign-in
//! (refreshTokenExpiresAt; once it passes, a real /login is needed). This reports
//! the sign-in expiry for the usage panel and appends one line to
//! data/claude-signin.log whenever the file changes:
//!
//!   renewed     new access token, same sign-in expiry (normal, ~every 8 h)
//!   signed in   the sign-in expiry moved: someone ran /login
//!   signed out  the file or its refresh token disappeared
//!   early       a sign-out or new sign-in while the old sign-in had not expired
//!
//! Tokens are never logged or stored; only an 8-character hash is kept to tell
//! one refresh token from the next.
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::accounts::claude_oauth;
use crate::util::{get_str, num, to_f64};
use crate::win;

const LOG_LIMIT: u64 = 256 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    refresh: String,
    expires: f64,
    login_expires: f64,
}

#[derive(Clone, Debug, PartialEq)]
enum Known {
    Unset,
    Missing,
    Present(Summary),
}

enum Reading {
    Missing,
    Unreadable,
    Present(Summary),
}

fn read_credentials(path: &Path) -> Reading {
    if !path.exists() {
        return Reading::Missing;
    }
    // Claude Code may be mid-write; an unreadable file is tried again next tick.
    let Some(oauth) = claude_oauth(path) else { return Reading::Unreadable };
    let secs = |k: &str| oauth.get(k).and_then(to_f64).map_or(0.0, |ms| ms / 1000.0);
    let refresh = get_str(&oauth, "refreshToken");
    let hash = if refresh.is_empty() {
        String::new()
    } else {
        Sha256::digest(refresh.as_bytes()).iter().take(4).map(|b| format!("{b:02x}")).collect()
    };
    Reading::Present(Summary { refresh: hash, expires: secs("expiresAt"), login_expires: secs("refreshTokenExpiresAt") })
}

/// Image names of running Claude programs, e.g. "Claude.exe x5, claude.exe x2".
pub fn claude_processes() -> String {
    let Some(names) = win::process_names() else { return "unknown".into() };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for name in names {
        let lower = name.to_lowercase();
        if lower.contains("claude") && !lower.starts_with("tokentaskbar") {
            *counts.entry(name).or_default() += 1;
        }
    }
    if counts.is_empty() {
        return "none".into();
    }
    counts.iter().map(|(n, c)| format!("{n} x{c}")).collect::<Vec<_>>().join(", ")
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn date(stamp: f64) -> String {
    if stamp == 0.0 {
        return "unknown".into();
    }
    match win::local_time(stamp) {
        Some((_, mo, d, wd, h, mi, _)) => {
            format!("{} {:02} {} {:02}:{:02}", DAYS[wd as usize % 7], d, MONTHS[(mo as usize + 11) % 12], h, mi)
        }
        None => "unknown".into(),
    }
}

fn log_stamp(now: f64) -> String {
    match win::local_time(now) {
        Some((y, mo, d, _, h, mi, s)) => format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}"),
        None => String::new(),
    }
}

/// Describe a change between two summaries (None = file missing).
fn classify(old: Option<&Summary>, new: Option<&Summary>, now: f64) -> String {
    let new = match new {
        Some(n) if !n.refresh.is_empty() => n,
        _ => {
            return match old {
                Some(o) if o.login_expires > now => {
                    format!("signed out EARLY (sign-in was valid until {})", date(o.login_expires))
                }
                _ => "signed out".into(),
            }
        }
    };
    let old = match old {
        Some(o) if !o.refresh.is_empty() => o,
        _ => return format!("signed in · valid until {}", date(new.login_expires)),
    };
    if (new.login_expires - old.login_expires).abs() > 60.0 {
        if old.login_expires > now + 3600.0 {
            return format!(
                "signed in again EARLY (old sign-in was valid until {}) · now valid until {}",
                date(old.login_expires),
                date(new.login_expires)
            );
        }
        return format!("signed in · valid until {}", date(new.login_expires));
    }
    if new.refresh != old.refresh || (new.expires - old.expires).abs() > 60.0 {
        return format!("renewed · token until {}", date(new.expires));
    }
    String::new()
}

pub type Processes = fn() -> String;

pub struct SignInWatch {
    state_path: PathBuf,
    log_path: PathBuf,
    cred_path: PathBuf,
    known: Known,
    missing_ticks: u32,
    last_event: String,
    last_event_at: f64,
    processes: Processes,
}

impl SignInWatch {
    pub fn new(data_dir: &Path, cred_path: PathBuf) -> Self {
        Self::with(data_dir, cred_path, claude_processes)
    }

    pub fn with(data_dir: &Path, cred_path: PathBuf, processes: Processes) -> Self {
        let mut w = SignInWatch {
            state_path: data_dir.join("claude-signin.json"),
            log_path: data_dir.join("claude-signin.log"),
            cred_path,
            known: Known::Unset,
            missing_ticks: 0,
            last_event: String::new(),
            last_event_at: 0.0,
            processes,
        };
        if let Some(saved) = std::fs::read(&w.state_path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            w.known = match saved.get("known") {
                None => Known::Unset,
                Some(Value::String(s)) if s == "unset" => Known::Unset,
                Some(Value::Null) => Known::Missing,
                Some(Value::Object(o)) => Known::Present(Summary {
                    refresh: get_str(o, "refresh").to_string(),
                    expires: o.get("expires").and_then(to_f64).unwrap_or(0.0),
                    login_expires: o.get("login_expires").and_then(to_f64).unwrap_or(0.0),
                }),
                Some(_) => Known::Unset,
            };
            w.last_event = saved.get("last_event").and_then(Value::as_str).unwrap_or("").to_string();
            w.last_event_at = saved.get("last_event_at").and_then(to_f64).unwrap_or(0.0);
        }
        w
    }

    fn save(&self) {
        let known = match &self.known {
            Known::Unset => json!("unset"),
            Known::Missing => Value::Null,
            Known::Present(s) => json!({"refresh": s.refresh, "expires": num(s.expires), "login_expires": num(s.login_expires)}),
        };
        if let Some(parent) = self.state_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let text = json!({"known": known, "last_event": self.last_event, "last_event_at": num(self.last_event_at)});
        let _ = std::fs::write(&self.state_path, text.to_string());
    }

    fn log(&self, now: f64, text: &str, note: &str) {
        let line = format!("{}  {}{}  [Claude programs running: {}]\n", log_stamp(now), text, note, (self.processes)());
        if let Some(parent) = self.log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::metadata(&self.log_path).is_ok_and(|m| m.len() > LOG_LIMIT) {
            if let Ok(bytes) = std::fs::read(&self.log_path) {
                // Keep the newer half, starting at a line boundary.
                let tail = &bytes[bytes.len().saturating_sub(LOG_LIMIT as usize / 2)..];
                let start = memchr::memchr(b'\n', tail).map_or(0, |i| i + 1);
                let _ = std::fs::write(&self.log_path, &tail[start..]);
            }
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log_path) {
            let _ = f.write_all(line.as_bytes());
        }
    }

    /// Called once per worker tick. Returns the extra fields for the Claude provider.
    pub fn check(&mut self, now: f64, renewing: bool) -> Value {
        let current = match read_credentials(&self.cred_path) {
            Reading::Unreadable => return self.info(),
            Reading::Missing => Known::Missing,
            Reading::Present(s) => Known::Present(s),
        };
        if current == Known::Missing && matches!(self.known, Known::Present(_)) {
            self.missing_ticks += 1;
            if self.missing_ticks < 2 {
                return self.info(); // Tolerate a replace-in-progress.
            }
        }
        self.missing_ticks = 0;
        let summary = |k: &Known| match k {
            Known::Present(s) => Some(s.clone()),
            _ => None,
        };
        if self.known == Known::Unset {
            let text = match &current {
                Known::Present(s) => classify(None, Some(s), now),
                _ => "no sign-in file".into(),
            };
            self.known = current;
            self.log(now, &format!("watching · {text}"), "");
            self.save();
        } else if current != self.known {
            let text = classify(summary(&self.known).as_ref(), summary(&current).as_ref(), now);
            self.known = current;
            if !text.is_empty() {
                let head = text.split(" · ").next().unwrap_or("");
                self.last_event = head.split(" (").next().unwrap_or("").to_string();
                self.last_event_at = now;
                self.log(now, &text, if renewing { " (by TokenTaskbar's renewal)" } else { "" });
            }
            self.save();
        }
        self.info()
    }

    pub fn info(&self) -> Value {
        let login = match &self.known {
            Known::Present(s) if !s.refresh.is_empty() => s.login_expires,
            _ => 0.0,
        };
        json!({"loginExpires": num(login), "signinEvent": self.last_event, "signinEventAt": num(self.last_event_at)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::tempdir::Dir;

    const NOW: f64 = 1_790_900_000.0;
    const DAY: f64 = 86400.0;

    fn procs() -> String {
        "claude.exe x1".into()
    }

    struct F(Dir);
    impl F {
        fn cred(&self) -> PathBuf {
            self.0 .0.join(".credentials.json")
        }
        fn write(&self, refresh: &str, expires: f64, login: f64) {
            std::fs::write(self.cred(), json!({"claudeAiOauth": {"accessToken": "secret-access",
                "refreshToken": refresh, "expiresAt": expires * 1000.0, "refreshTokenExpiresAt": login * 1000.0}})
                .to_string()).unwrap();
        }
        fn std(&self) {
            self.write("r1", NOW + 8.0 * 3600.0, NOW + 20.0 * DAY);
        }
        fn log(&self) -> String {
            std::fs::read_to_string(self.0 .0.join("data/claude-signin.log")).unwrap()
        }
        fn watch(&self) -> SignInWatch {
            SignInWatch::with(&self.0 .0.join("data"), self.cred(), procs)
        }
    }

    fn f() -> F {
        F(Dir::new())
    }

    #[test]
    fn reports_login_expiry_and_never_logs_tokens() {
        let f = f();
        f.write("secret-refresh", NOW + 8.0 * 3600.0, NOW + 20.0 * DAY);
        let info = f.watch().check(NOW, false);
        assert_eq!(info["loginExpires"], NOW + 20.0 * DAY);
        assert!(!f.log().contains("secret"));
        assert!(!std::fs::read_to_string(f.0 .0.join("data/claude-signin.json")).unwrap().contains("secret"));
    }

    #[test]
    fn renewal_is_logged_as_renewed() {
        let f = f();
        let mut w = f.watch();
        f.std();
        w.check(NOW, false);
        f.write("r2", NOW + 16.0 * 3600.0, NOW + 20.0 * DAY);
        let info = w.check(NOW + 8.0 * 3600.0, true);
        assert_eq!(info["signinEvent"], "renewed");
        assert!(f.log().contains("by TokenTaskbar's renewal"));
    }

    #[test]
    fn sign_out_before_expiry_is_early() {
        let f = f();
        let mut w = f.watch();
        f.std();
        w.check(NOW, false);
        std::fs::remove_file(f.cred()).unwrap();
        assert_eq!(w.check(NOW + 10.0, false)["signinEvent"], "");
        let info = w.check(NOW + 20.0, false);
        assert_eq!(info["signinEvent"], "signed out EARLY");
        assert_eq!(info["loginExpires"], 0.0);
    }

    #[test]
    fn new_login_while_old_valid_is_early() {
        let f = f();
        let mut w = f.watch();
        f.std();
        w.check(NOW, false);
        f.write("r2", NOW + 8.0 * 3600.0, NOW + 30.0 * DAY);
        assert_eq!(w.check(NOW + 60.0, false)["signinEvent"], "signed in again EARLY");
    }

    #[test]
    fn change_while_app_was_closed_is_detected() {
        let f = f();
        f.std();
        f.watch().check(NOW, false);
        f.write("r2", NOW + 2.0 * DAY, NOW + 20.0 * DAY);
        assert_eq!(f.watch().check(NOW + DAY, false)["signinEvent"], "renewed");
    }

    #[test]
    fn unreadable_file_is_ignored() {
        let f = f();
        let mut w = f.watch();
        f.std();
        w.check(NOW, false);
        std::fs::write(f.cred(), "{partial").unwrap();
        assert_eq!(w.check(NOW + 10.0, false)["signinEvent"], "");
    }

    #[test]
    fn reads_state_saved_by_the_python_collector() {
        let f = f();
        std::fs::create_dir_all(f.0 .0.join("data")).unwrap();
        std::fs::write(f.0 .0.join("data/claude-signin.json"),
            r#"{"known": {"refresh": "abcd1234", "expires": 1.5, "login_expires": 2.5}, "last_event": "renewed", "last_event_at": 7.0}"#).unwrap();
        let w = f.watch();
        assert_eq!(w.known, Known::Present(Summary { refresh: "abcd1234".into(), expires: 1.5, login_expires: 2.5 }));
        assert_eq!(w.info()["signinEvent"], "renewed");
    }
}
