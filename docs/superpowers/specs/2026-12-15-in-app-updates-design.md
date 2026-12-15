# In-app updates (short design)

**Why:** Updating should feel like part of the widget: see that an update
exists, click once, done. No terminal window.

**Goals**
- Update row at the bottom of Settings: current version, state, one button.
  - `Version v0.2.2 · Up to date (checked 10:42)  [Check now]`
  - `Version v0.2.2 · v0.2.3 available · What's new  [Update now]`
  - `Downloading v0.2.3…` → `Installing · the widget restarts` → after restart `Updated to v0.2.3`
- Quiet automatic check shortly after start and every 24 h; a dot on the
  Settings tab when a newer version exists. Never installs without a click.
- "What's new" shows the release notes from GitHub.
- Failures leave the current version untouched and show a plain message
  (offline, checksum mismatch, folder not writable).
- Unsaved settings must be saved or undone first (unchanged rule).

**Non-goals:** silent auto-install; delta updates; a download percentage
(the ZIP is about 1 MB, so steps are shown instead of a percentage).

**Constraints:** a running exe can't overwrite itself, so a helper still
does the swap. The installed v0.2.2 uses its terminal updater one last time.

## Approaches
1. **App checks; existing script installs hidden (chosen).** C# asks GitHub
   for the latest release (version, notes). "Update now" runs
   `Update-TokenTaskbar.ps1 -Quiet` with no window. The script reports each
   step and the result to `data/update-status.json`; the app shows them and
   reads the result again after it restarts. Keeps the tested
   download/verify/backup/rollback logic in one place.
2. App does everything in C# and spawns a tiny swap helper. Duplicates the
   verified install logic; more code, more risk.
3. Keep the terminal, just restyle it. Doesn't meet the goal.

## Builder's calls
- "What's new" opens a small dark dialog with the notes text.
- Check results are kept in memory; the status file only carries install
  progress/results.
- Version bump to v0.2.3 with release notes; publishing the release is a
  separate step confirmed with the owner.
