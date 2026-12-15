# In-app Updates Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Check, show and install updates from the Settings tab without a terminal window.

**Architecture:** C# `Updates` class asks GitHub for the latest release and keeps the result in memory. "Update now" runs `Update-TokenTaskbar.ps1 -Quiet` hidden; the script writes each step and the outcome to `data/update-status.json`, which the Settings page polls and reads again after the restart.

**Tech Stack:** C# (.NET Framework 4, WinForms, JavaScriptSerializer, HttpWebRequest), Windows PowerShell 5.1.

**Spec:** `docs/superpowers/specs/2026-12-15-in-app-updates-design.md`

## Global Constraints
- Never install without a click. Auto check ~1 minute after start, then every 24 h.
- Unsaved settings block updating ("Save or undo your changes first").
- A failed update leaves the current files in place (existing rollback).
- GitHub API: `https://api.github.com/repos/micrane12/TokenTaskbar/releases/latest`, User-Agent `TokenTaskbar-Updater`, TLS 1.2.
- No console window at any point in the in-app flow.

## Review Focus
- Offline / GitHub unreachable during a check → row says "Couldn't reach GitHub", no dot, button still works. (Task 2 test: parse failure → error result.)
- Status file left from an old run (`installing` older than 5 min) → treated as finished/failed, not an endless spinner. (Task 2 test.)
- Status file corrupt or missing → ignored. (Task 2 test.)
- Tag like `v0.2.3` vs file version `0.2.3.0` → compared on 3 parts; equal is "up to date". (Task 2 test.)
- Script launched twice → existing mutex says already running; status `failed` with that message. (Task 1.)

---

### Task 1: Quiet mode in the updater script

**Files:** Modify `Update-TokenTaskbar.ps1`, `source/test-update.ps1`

**Interfaces — Produces:** `Update-TokenTaskbar.ps1 -Quiet` writes `data/update-status.json` (UTF-8, no BOM):
`{"state":"checking|downloading|verifying|installing|updated|current|failed","version":"v0.2.3","message":"…","time":"<ISO-8601 UTC>"}`. With `-Quiet` there is no `Read-Host`.

- [ ] Step 1: In `test-update.ps1`, run the install with `-Quiet` and assert `data/update-status.json` has `state=updated`; run the bad-checksum case with `-Quiet` and assert `state=failed` and message contains `Checksum`.
- [ ] Step 2: Run `powershell -File source/test-update.ps1` → FAIL.
- [ ] Step 3: Add `Write-Status($state,$version,$message)` (creates `data/`), call it at each step; skip `Read-Host` when `-Quiet`. Map `WebException` to "Couldn't reach GitHub. Check your internet connection." and the write-probe failure to "This folder can't be changed. Move Token Taskbar somewhere you own, like Documents."
- [ ] Step 4: Run the test → PASS.
- [ ] Step 5: Commit.

### Task 2: `Updates` logic (check, compare, status)

**Files:** Modify `source/TokenTaskbar.cs` (new `static class Updates`; tests in `--test`)

**Interfaces — Produces:**
- `class Release {string Tag; Version Version; string Notes; string Error;}`
- `static Release Updates.Parse(string json)` — from GitHub JSON (`tag_name`, `body`); `Error` set on bad input.
- `static Release Updates.Fetch()` — HTTP GET + `Parse`; network errors → `Error`.
- `static bool Updates.IsNewer(Version latest)` vs `AppVersion` (3 parts).
- `class UpdateStatus {string state,version,message,time;}`; `static UpdateStatus Updates.ReadStatus(string path)` → null if missing/corrupt; an `installing|downloading|verifying|checking` state older than 5 minutes becomes `failed` "The update stopped before it finished. Your current version is unchanged.".
- `static void Updates.StartInstall()` — hidden powershell `-NoProfile -ExecutionPolicy Bypass -File Update-TokenTaskbar.ps1 -Quiet` (`CreateNoWindow`, `UseShellExecute=false`).

- [ ] Step 1: Tests in `--test`: Parse(`{"tag_name":"v0.2.3","body":"x"}`) → 0.2.3 / "x"; Parse("junk").Error!=null; IsNewer(0.2.2)==false for v0.2.2 build; IsNewer(0.2.3)==true; ReadStatus(missing)==null; stale installing → failed.
- [ ] Step 2: Build + `TokenTaskbar.exe --test` → compile fail.
- [ ] Step 3: Implement.
- [ ] Step 4: Build + `--test` → `layout-test.txt` PASS.
- [ ] Step 5: Commit.

### Task 3: Settings update row, tab dot, auto check

**Files:** Modify `source/TokenTaskbar.cs` (`SettingsPage`, `Detail`, `Widget`)

**Interfaces — Consumes:** Task 2. **Produces:** `Widget.LatestRelease` (Release or null), `Widget.LastCheck` (DateTime), `Widget.CheckForUpdates()`, event `Widget.UpdateInfoChanged`.

- [ ] Step 1: Widget: timer, first check after 60 s then every 24 h; `CheckForUpdates()` runs `Fetch` on a Task and raises `UpdateInfoChanged` on the UI thread.
- [ ] Step 2: SettingsPage footer row (y 440): text per spec states, `What's new` link (dark dialog, read-only notes), one button: `Check now` / `Update now` / disabled while installing. 1 s timer polls `ReadStatus` while an install runs; on start reads it once and shows `Updated to vX` (status `updated` with version == running version) or the failure message.
- [ ] Step 3: Detail paints an 8 px dot right of the "Settings" tab when `IsNewer`.
- [ ] Step 4: Build, `--test` PASS. End-to-end: build a copy stamped 0.2.1.0 into a scratch folder, run it (main widget quit first), open Settings → row shows "v0.2.2 available"; click Update now → no console window, app restarts as the published v0.2.2. Screenshot each state.
- [ ] Step 5: Commit.

### Task 4: Version, notes, docs

**Files:** `source/TokenTaskbar.cs` (0.2.3.0), `RELEASE-NOTES.md`, `README.md`

- [ ] Step 1: Bump version, add v0.2.3 notes, replace README updater mention.
- [ ] Step 2: Full build + `cargo test` unaffected; `--test`, `test-update.ps1` PASS.
- [ ] Step 3: Commit. Publishing the release is confirmed with the owner first.
