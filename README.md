# TokenTaskbar

Portable Windows 11 x64 taskbar widget for Claude and Codex account usage.

## Run on another Windows PC

1. Extract the entire ZIP into a writable folder.
2. Run `TokenTaskbar.exe`. Keep `TokenTaskbar.Collector.exe` beside it. (`_internal` only holds a placeholder for older updaters.)
3. Claude and Codex appear together. Each compact chip shows five-hour usage and reset time, followed by weekly usage and reset time. Close panel keeps the widget running; Quit widget exits it. Running the executable again opens the existing panel.
4. After the first launch, press the Windows key and search **Token Timer** or **TokenTaskbar**. The app creates a **Token Timer - TokenTaskbar** shortcut in your personal Start menu, with its orange/blue application icon. Windows Search may take a moment to index it. If you move the extracted folder, run the executable from its new location once to repair the shortcut.

Start menu registration does not enable Start with Windows. To remove the portable app, turn off Start with Windows if enabled, quit it, remove **Token Timer - TokenTaskbar** from your Start menu Programs folder, and delete the extracted folder.

Python and Windhawk do not need to be installed. The collector is a single native executable (under 1 MB); the UI uses Windows' .NET Framework. Target: Windows 11 x64, standard horizontal primary taskbar. ARM64, other Windows versions, secondary monitors, and customized taskbars have not been verified. This unsigned development build may receive a Windows reputation prompt.

Each PC uses its **own** existing Codex / Claude Code sign-in and local usage records. This package contains no account credentials, chat histories, or usage snapshots. Monitoring another PC from this PC is not implemented. Startup registration is optional through Settings. No installer or firewall rule is required.

## Structure

- `source/TokenTaskbar.cs`: native Windows Forms app, simultaneous provider chips, usage popup, taskbar attachment and layout-gap calculation.
- `source/collector/` (Rust): the background collector, `TokenTaskbar.Collector.exe`. It sends one summary JSON line to the app over a private stdout pipe every 10 seconds.
  - `main.rs`: coordinator, Chat Bridge sharing, quota cache, widget summary.
  - `scan.rs`: local token counters from Claude Code and Codex session logs. Reads each log incrementally and skips prompt text without decoding it.
  - `accounts.rs`: provider account percentages with caching and backoff, over Windows' own HTTPS stack (WinHTTP).
  - `renew.rs`: opt-in Claude sign-in renewal. `signin.rs`: read-only watch on Claude Code's sign-in file; reports the sign-in expiry and logs renewals/sign-outs to `data/claude-signin.log` (no tokens).
- `source/build.ps1`: reproducible UI and collector build.

The collector was rewritten from Python in v0.2.0 with the same behaviour and data files. On this PC it reads a week of logs (433 MB) in 0.35 s instead of 1.2–3.7 s, starts in about 0.4 s instead of 1.7 s, and ships as one 0.9 MB file instead of a 2.4 MB launcher plus a 27 MB Python runtime.

The taskbar uses the chosen minimal lanes design, with orange Claude and blue Codex bars. Both agents remain visible. Percentages sit immediately to the right of their bars, vertically centred; reset countdowns sit below. The 5h/Week labels are removed from the taskbar: the first pool is the short window and the second is weekly. The detail panel and tooltip identify each pool. Official app icons are embedded in the executable. Bars mean **quota used**. Account quotas and this-PC token totals are separate measurements. `*` marks a last-known quota. `—` means no valid reading; weekly or model-specific data never substitutes for a missing five-hour pool.

When Chat Bridge is running on this PC at its default localhost port, the collector shares its authoritative account counters instead of issuing duplicate provider requests. Bridge estimates are never used. Without Bridge, the included readers operate independently. Last-known account counters and retry deadlines are retained in `data/quota-cache.json`; stale data is labelled, and expired windows are hidden. Provider credentials and chat text are not stored there or included in the portable ZIP.

## Verified and unfinished

Verified: C# compilation; standalone collector build; 43 collector tests (`cargo test`); layout gap/overlap tests; live Codex responses and shared last-known Claude counters. Regression tests cover both Claude response formats, missing/scoped pools, inactive-but-reported pools, shared-source fallback and cache contents. Inactive pool metadata does not invalidate an otherwise usable reported counter and reset time. Claude's provider endpoint is currently rate-limited; its Bridge cache supplies the last-known readings with an explicit stale label.

The taskbar widget uses a per-pixel transparent layered child window rather than painting a rectangular background. It attaches inside the Windows.UI.Composition.DesktopWindowContentBridge content host, and maintains its child z-order without becoming globally topmost. The current build was seen on the desktop with the taskbar background visible through it. The widget scales to your size preference and taskbar height. The drawing surface uses 4× supersampling, grayscale text antialiasing and 256px source icons; transparency/antialiasing checks pass at normal and 150% scale.

The app runs independently of the taskbar child-window lifetime. Three forced replacements of its own HWND recovered in the same process and returned to the correct parent and screen position. Layout scans that fail during transitions retain the previous slot; reliable reports of insufficient space must persist before activating the tray fallback. Reparenting no longer hides the widget first. **The exact rapid Windhawk fullscreen toggling still needs a visual retest**: the recovery test simulates child-window replacement, not every Windhawk animation. Auto-hide and multi-monitor checks also remain.

The current approach embeds a separate app window into unused taskbar space. It does not reserve space or make Windows reflow its buttons. If no safe gap is found, it hides the element and leaves a tray fallback. Whether this approach is robust enough without Windhawk remains an integration question.

See `RELEASING.md` for the build and GitHub release process.

## Build

On a Windows x64 development PC with Rust (rustup, stable) installed, run `source/build.ps1` in PowerShell. The script uses the Windows .NET Framework C# compiler and Cargo. Building needs Rust; using the packaged app does not.

Run `cargo test --release --manifest-path source/collector/Cargo.toml` from this folder. `TokenTaskbar.Collector.exe --once` prints one summary; `--bench` times a cold and a warm log scan; `--accounts` asks both providers directly and prints their state (never tokens). Run `TokenTaskbar.exe --test` for gap-placement, overlap, alpha transparency, antialiasing, scaled rendering and icon assertions; it writes `layout-test.txt`. With the regular widget closed, `--test-recovery` runs an approximately 19-second check that replaces only its own HWND three times, verifies same-process reattachment, writes `recovery-test.txt` and quits. `--diagnose` writes `taskbar-host.txt` showing the native taskbar ancestry and widget position. `lifecycle.log` records process/window lifecycle events to distinguish real exits from hiding. These diagnostics and personal usage cache are excluded from the ZIP. Any older settings.json is ignored; preferences are set in widget-settings.json through the Settings panel.

The reused Bridge account readers use provider usage endpoints that may change. They read existing access tokens for requests to their respective provider, but do not refresh, rotate, or export credentials. They are copied modules rather than live dependencies on `C:\Dev`.

## Widget settings

Usage and settings share one window with **Usage** and **Settings** tabs. Clicking the widget or tray icon opens the Usage tab; right-clicking either and choosing Settings opens the Settings tab. The window opens above the widget.

- **Show on taskbar** turns the taskbar widget off without quitting. Token Taskbar keeps running from its tray icon; turn the switch back on (and Save) to bring the widget back. Quit widget on the Usage tab exits the app.

- **Size** (70-125%, 5% steps), **Position** (Left/Center/Right) and **Nudge** (±400 px; arrows move 10 px, Shift+arrows 1 px) change the widget on the taskbar as you adjust them. Size is capped to taskbar height, and position uses the nearest unoccupied gap.
- A status line reports where the widget landed: placed as asked, moved to the nearest free space, or in the tray because no gap is wide enough.
- **Agents → Icon / Name** independently shows or hides each agent's taskbar icon and name. Claude and Codex each have their own switches. Hiding an icon reclaims 31 logical pixels; hiding a name reclaims 64. Usage and reset times remain visible, and the usage window keeps its headings. Existing hidden-logo preferences are preserved when upgrading.
- **Show Claude / Show Codex** hide one provider on the taskbar, which halves the widget's width. At least one stays on. The usage panel always shows both.
- **Start with Windows** adds or removes a Startup-folder shortcut. If the app is moved or a newer ZIP is extracted to a different folder, the next launch repoints an existing shortcut at the running executable.
- **Renew Claude sign-in** (off by default) lets the widget renew an expired Claude session on its own. See below.

Changes are previews until you click **Save**; the footer shows "Not saved yet" meanwhile. **Undo changes**, Esc or closing the window returns the taskbar to the saved settings. Switching tabs keeps unsaved changes. **Reset to defaults** previews the defaults (Start with Windows unchanged); Save keeps them. Settings are stored locally in widget-settings.json beside the executable.

## Claude session renewal

Each PC has its own Claude Code login. If the saved login has expired, is missing or was rejected, **Reconnect** starts browser sign-in on that PC. Check the Claude card for the local expiry date and `data/claude-signin.log` for sign-out and renewal times.

Claude's access token can expire while the PC is off even though the saved login is still usable. Click **Reconnect** in the Claude card to open Claude Code's `/usage` screen. Claude Code renews its own saved session; follow its sign-in instructions only if the saved session is no longer accepted. Use `/exit` when finished. The widget detects changed credentials on its next 10-second poll and retries without waiting out the previous authentication backoff. It still respects API rate limits.

Reconnect also finds standard native and npm installations when the Windows startup PATH is missing Claude Code. `CLAUDE_CONFIG_DIR` is respected by the standalone Claude reader. Authentication failures cached by an older Chat Bridge fall back to the standalone reader. Offline, expired-session, rejected-login and forbidden-access states are displayed separately, with the age of any retained reading.

By default renewal is user-initiated: the CLI has no dedicated silent-renew command. TokenTaskbar never rotates or writes Claude Code credentials itself.

**Renew Claude sign-in** (Settings → Startup and sign-in, off by default) automates it. When the stored access token has expired, the collector runs Claude Code once with the smallest possible request (Haiku, one-character reply, no tools, MCP or settings; about 600 tokens, roughly 2.5 seconds). Claude Code then renews its own session. It runs only when the access token has expired, the saved login has not, Chat Bridge is not supplying the counters, and no attempt was made in the previous 8 hours (remembered in `data/claude-renew.json` across restarts). Success means Claude Code wrote an unexpired token. If Claude Code cannot be found or the attempt fails, the status line asks you to reconnect. The request counts toward Claude usage like any other and starts a 5-hour window if none is open.

## Updating the application

The bottom of the Settings tab shows the installed version and whether a newer release exists. Token Taskbar checks GitHub a minute after it starts and then once a day; a dot on the Settings tab and the panel header announce a new version. Nothing installs until you click **Update now**. It downloads and verifies the release (SHA-256), updates files in place and restarts the widget, without a console window: `Update-TokenTaskbar.ps1 -Quiet` reports each step to `data/update-status.json`, which the Settings row shows. **What's new** shows the release notes. Save or undo pending settings first. Your saved preferences remain. The app folder must be writable. A failed installation restores the previous files, and the reason appears in Settings. Versions before v0.2.3 update through a terminal window; existing versions before v0.1.7 need one manual ZIP update.
