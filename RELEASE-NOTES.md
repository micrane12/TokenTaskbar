# TokenTaskbar preview

## v0.2.5

- Usage and settings now open side by side. Adjust the widget while keeping Claude and Codex usage in view. Save keeps your changes and Undo restores your previous settings.
- The popup header shows when an update is available. If you are upgrading from v0.2.2, you can install future releases directly from Settings.

## v0.2.3

Updates happen inside Token Taskbar. No terminal window opens.

- The bottom of Settings shows your version and whether a newer one exists. **Check now** asks GitHub; **Update now** downloads, verifies and installs it, then the widget reopens and says "Updated to …".
- Token Taskbar checks quietly a minute after it starts and once a day. When an update exists, a dot appears on the Settings tab and the panel header says so. Nothing installs until you click.
- **What's new** shows the release notes before you update.
- If an update fails, your version is unchanged and the reason is shown in Settings.

Updating from v0.2.2 or earlier to this version still uses the old terminal window, one last time.

## v0.2.2

Claude Reconnect opens browser sign-in on this PC when the saved login has expired. If only the access token has expired, Claude Code can still renew the saved session. This build also includes the standalone collector fix described below.

## v0.2.1

Fixes v0.2.0 on PCs without the Microsoft Visual C++ Redistributable: the collector needed its `VCRUNTIME140.dll` and could not start there, leaving the widget without readings. The collector now carries everything it needs.

## v0.2.0

The background collector is rewritten in Rust as a single native file. It shows the same numbers, keeps the same settings and data files, and needs nothing installed.

- Starts about four times faster: the first reading arrives in about 0.4 s instead of 1.7 s, so **Refresh** feels immediate.
- Reads a week of Claude Code and Codex logs in a third of the time or less, and each 10-second check does half the work.
- The download shrinks from a 2.4 MB launcher plus a 27 MB Python runtime to one file under 1 MB.
- The sign-in log lists running Claude programs without starting `tasklist` each time.

`_internal` now holds only a placeholder so that the updater in v0.1.14 and earlier accepts this package; the next update removes the old Python files from it.

## v0.1.14

When the Claude card shows *Sign-in required*, **Reconnect** now runs `claude auth login`. Complete sign-in in your browser. TokenTaskbar checks the renewed credentials on its next account check and refreshes the taskbar when Claude returns a new usage reading.

## v0.1.13

The Usage panel's Claude card now shows when Claude Code's long-lived sign-in expires (**Sign-in valid until …**). That is when a real `/login` is due; the eight-hour access token in between renews by itself. The line turns yellow in the last three days.

TokenTaskbar also records every change to Claude Code's sign-in file in `data\claude-signin.log`: renewed, signed in, or signed out. Each entry lists the Claude programs running at the time and whether TokenTaskbar's own renewal made the change. A sign-out or new sign-in while the previous sign-in was still valid is marked **EARLY** and appears in the panel as *Unexpected*. This helps find out what is logging Claude out. The log never contains tokens, and it stays on this PC and out of the release ZIP.

## v0.1.12

Adds an optional **Renew Claude sign-in** switch, off by default. When the access token has expired and the saved login is still usable, Claude Code sends a small Haiku request to renew its session. Attempts are limited to once every eight hours across restarts and skipped while Chat Bridge supplies the counters. Each request uses about 600 tokens and can start a five-hour usage window. Failed attempts ask you to reconnect. Normal usage monitoring sends no model prompts.

Includes the per-agent Show, Icon and Name switches from v0.1.11.

## v0.1.11

Settings → Agents now has separate **Show**, **Icon**, and **Name** switches for Claude and Codex. Hide either agent's icon or name independently while retaining usage and reset times. The widget narrows to reclaim the hidden header space. Preview, Save, Undo and Reset to defaults include the new settings; upgrades preserve the previous shared hidden-logo preference. All sixteen icon/name combinations are checked for persistence, layout, transparency and visible usage bars.

## v0.1.10

The first normal launch creates **Token Timer - TokenTaskbar** in the current user's Start menu, making the portable download discoverable through Windows Search. Launching from a moved folder repairs the shortcut. The executable, shortcut, tray and panel share an orange/blue application icon with multiple sizes for Windows scaling. Start with Windows remains optional and independent.

## v0.1.9

Claude's Reconnect button opens Claude Code's usage screen instead of forcing a new browser login. This lets the CLI renew its saved session. Standard Windows native/npm launchers are found even when missing from the startup PATH. The widget detects changed credentials promptly, recovers from authentication errors cached by an older Bridge, respects CLAUDE_CONFIG_DIR, and distinguishes expired sessions, rejected sign-ins, offline errors and forbidden access. Existing API rate-limit backoff is preserved. This is a one-click reconnect flow, not unattended renewal at boot.

Windows 11 x64 taskbar usage display for Claude and Codex, with a usage panel, reset countdowns and local reset times, size and position settings, a startup toggle, Renew login and Refresh controls.

Download the Windows ZIP, extract all files into a writable folder, and run TokenTaskbar.exe. No Python or Windhawk installation is required. Existing Claude Code and Codex CLI sign-ins are required for account usage. Use the tray icon to open the panel.

This is an unsigned preview. Taskbar customization, auto-hide and secondary monitors have not been fully verified. It uses free taskbar space and falls back to the tray when space is unavailable. Each PC reads its own accounts and local token records; remote PC monitoring is not included.

The archive contains no credentials, usage cache or personal settings. SHA-256 checksums are provided alongside the ZIP.

## v0.1.1

Visible widget icons, text and bars now open Settings directly; transparent empty space remains click-through. Settings includes Update (opens the latest release) and Uninstall (removes startup registration and stops the portable widget while preserving files). Full installation-file removal and automatic updating are not yet implemented.

## v0.1.2

Automatically shrink to the largest available taskbar slot when the preferred size cannot fit. Windows DPI and taskbar height are respected, the preferred size stays saved, and Settings reports the fitted size. The minimum is 70%; tray fallback remains when space is insufficient.

## v0.1.3

Displays the installed version in the window title and both panel tabs. Includes larger, smoother countdown/reset text, enough space for 100% and stale markers, usage colors changing to yellow at 60% and red at 80%, unified Usage/Settings tabs, and taskbar visibility/provider logo controls.

## v0.1.4

Percentage text is white below 60%, orange from 60%, and red from 80%. Percentage labels fit their content (including 100% and stale markers), with a small gap beside the progress bar. The bar and time row resize together.

## v0.1.7

Settings now has Check for updates. It downloads the latest published ZIP and SHA-256 checksum, verifies the archive and application version before stopping the widget, backs up app files, replaces only application components in the same folder, and restarts. Saved settings, usage cache and startup registration are preserved. It attempts rollback on replacement failure. Download or validation failures leave the running app untouched.

## v0.1.8

Fixes Start with Windows silently failing after a manual update into a new folder (for example, extracting v0.1.7 after deleting the v0.1.3 folder). On launch, an existing Startup shortcut that points to another location is repointed at the running TokenTaskbar.exe. Run v0.1.8 once from its folder and a broken shortcut repairs itself.
