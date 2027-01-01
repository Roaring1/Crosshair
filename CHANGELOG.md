# Changelog

## Cross-platform reliability and maintenance pass — 2026-12-31

- **Fixed (Windows):** cursor-active selection follows the pointer with an opt-in 400 ms message-queue timer; missing saved monitor names/indexes no longer silently fall back to primary.
- **Optimized (Windows):** after a transient pointer-query failure clears the overlay, the active-only timer waits without rebuilding empty windows each tick and restores on the next successful pointer query.
- **Fixed (Linux):** the desktop app entry invokes `--config`; Wayland environment recovery also applies to that path; restart tolerates a transient IPC reset after acknowledged quit while still waiting for confirmed daemon exit.
- **Upgraded (Wayland):** Smithay Client Toolkit 0.21.1 dispatch migration uses `delegate_dispatch2!` and explicit `RegionData`, retaining registry handling and click-through input-region semantics.
- **Upgraded dependencies:** Ruff 0.17.8, windows-sys 0.101.0, x11rb 0.14.0, serde 1.0.230, serde_json 1.0.157, thiserror 2.0.27, calloop-wayland-source 0.4.2, libc 0.2.192, and audit-only filelock 4.7.0.
- **Validated:** mainline workflow #295 passed Python 3.10–3.14, dependency audit, Linux Rust/renderer/install/Settings/IPC lifecycle, Windows native tests/build/installer smoke, and published Windows x64 ZIP/checksum as `windows-build-295-1`.

## Dependency audit maintenance — 2026-12-31

- **Updated:** the isolated Python 3.14 dependency-audit environment now pins `filelock==4.7.0`, replacing the earlier fixed 4.3.0 pin. The dependency-only pull request passed the full Python 3.10–3.14 matrix, Linux and Windows Rust suites/builds, and the `pip-audit` vulnerability scan before merge.

## Windows monitor selection reliability — 2026-12-31

- **Fixed:** Windows no longer silently substitutes the primary monitor when a saved named display or monitor index is unavailable. Existing overlay windows are cleared until the selected target returns, matching the Linux backends and `--doctor` diagnostics.
- **Fixed:** Windows `active` monitor mode now follows the display under the pointer instead of sampling only at startup or on unrelated refreshes.
- **Optimized:** active-monitor sampling uses a 400 ms Win32 thread-queue timer only while that optional mode is selected. Fixed-monitor mode keeps its event-blocking message loop without a polling timer or helper thread.
- **Tested:** Windows-native regressions cover missing named/index targets, duplicate-name ordinals, change-only refresh decisions, and active-mode timer start/stop behavior.

## Monitor diagnostics — 2026-11-15

- **Added:** `crosshair --doctor` reports currently connected outputs and warns when the saved monitor name or index is unavailable. It never changes the selected output or silently falls back to another display.
- **Tested:** regression coverage verifies a missing `DP-2` target is reported while an unrelated `HDMI-A-2` remains connected, and duplicate connector names continue to honor their saved ordinal.

## Native Rust reliability maintenance — 2026-11-15

- **Fixed:** Windows named-pipe responses now use a bounded client acknowledgement before the server disconnects a request. Shutdown commands can no longer lose their final CLI response when the daemon exits immediately after writing it.
- **Hardened:** the Windows named-pipe integration test exercises the actual `hide` command and verifies the shutdown acknowledgement before the daemon and pipe terminate.
- **Documented:** the security policy now distinguishes Linux Unix-socket and no-follow file operations from Windows per-user named-pipe ACL, remote-client rejection and atomic config replacement behavior.

## Native Rust mainline migration — Cargo 4.0.0

- Replaced the default Python/GTK application path with the native Rust application for Linux and Windows.
- Added native Wayland layer-shell, X11 and Win32 overlay backends, plus the standalone Slint Settings application.
- Added strict on-demand overlay lifetime, resilient IPC handling, per-user Windows tray lifecycle, and Linux/Windows installation and uninstall flows that retain user configuration.
- Added cross-platform CI for Linux/Windows builds and lifecycle smoke coverage, renderer parity, Python compatibility checks, and dependency auditing.
- Retained the earlier Python implementation as a compatibility and renderer-parity reference; its historical baseline is preserved by tag `working-python-2026-10-31`.


## Historical Python implementation hardening — 2026-10-31

- **Optimized:** the default install is on-demand, not a login daemon. A cold `--toggle` shows the overlay; a toggle against a live daemon hides it, saves state and exits after a short grace period when Settings is closed. `--autostart` remains an explicit opt-in.
- **Optimized:** Settings is created lazily; config polling and the fixed-monitor geometry poll are removed; monitor changes are event-driven; the IPC listener blocks until a real command or explicit shutdown wakeup.
- **Optimized:** the transparent overlay is unmapped while disabled, reducing compositor work. The active overlay remains resident only while it is needed.
- **Fixed:** GTK publishes the `crosshair` Wayland application ID matching `crosshair.desktop`; the installer provides an original hicolor SVG icon for KDE task/window and application-menu lookup.
- **Changed:** removed emoji and decorative glyphs from visible controls and tray labels; the monitor dropdown uses the active GTK icon theme.

- **Hardened:** the delayed-restart helper log now opens with `O_NOFOLLOW|O_NONBLOCK`, requires a regular file, and is permissioned through its descriptor. A FIFO or symlink at the restart-log path is refused before the helper process can be spawned.
- **Added:** a FIFO restart-log regression test verifies that rejected special-file paths never launch the replacement helper.

- **Hardened:** the daemon lock opens nonblocking with `O_NOFOLLOW` and accepts only regular files; FIFO and device-node paths are rejected before flock or file mutation. Lock descriptors are closed on every validation failure.
- **Fixed dependency advisory:** the hosted Python 3.10 resolver identified 17 advisories affecting transitive `filelock==4.1.0`. The audit requirements now pin fixed `filelock==4.2.1`; because that patched release requires Python 3.11+, dependency auditing runs in a dedicated Python 3.14 job while the test/lint/Bandit matrix continues to include Python 3.10.
- **Hardened:** daemon shutdown removes only the exact socket it created, matching device, inode and socket type. A replacement file at the socket path is retained.
- **Added:** a FIFO lock-path regression test verifies this rejection does not block daemon startup.

- **Hardened:** config and IPC JSON parsing now reject duplicate object keys at every nesting level and reject non-standard `NaN`/`Infinity` constants. Deeply nested config input is recovered as invalid data rather than escaping as an uncaught recursion error; the exact original bytes are preserved within the bounded size limit.
- **Added:** regression tests cover duplicate config/IPC keys, nested duplicate keys, non-standard numeric constants, IPC encoder rejection, and deeply nested config recovery.

- **Hardened:** atomic file writes now pin the parent directory with `O_NOFOLLOW`, create unpredictable `O_EXCL` temporary files, and perform rename/cleanup relative to the pinned directory descriptor. Parent-directory replacement is detected and fails closed; non-regular destinations are refused.
- **Hardened:** log files, including the restart handoff log, are opened with `O_NOFOLLOW|O_NONBLOCK`, verified as regular files, and permissioned through their open descriptor. Restart setup closes all acquired log/pipe descriptors on every failure before helper spawn. The IPC socket is created owner-only at bind time and startup refuses to delete a regular file or other non-socket entry at its pathname.
- **Hardened:** config reads are capped at 1 MiB. Oversized files remain untouched, are not copied into a second large backup, and Crosshair continues with in-memory defaults while reporting the issue.
- **Added:** parent-directory replacement, FIFO log, non-socket IPC entry and oversized-config tests exercise these additional denial-of-service and path-redirection boundaries.

- **Hardened:** system helper programs are resolved only from root-owned system directories and must not be writable by the current user (including through supplementary groups or ACLs). User-writable PATH lookalikes are never executed. Legacy systemd unit files are retained unless both trusted disable and daemon-reload operations succeed.
- **Hardened:** application directories are opened with `O_NOFOLLOW` and permissioned through verified directory descriptors. Log files now open with `O_NOFOLLOW` and receive mode 0600 through their open descriptor. The local IPC socket is created with mode 0600 via the bind-time umask, without a post-bind pathname chmod.
- **Added:** adversarial tests cover directory chmod and log-open symlink races, trusted system executable resolution, systemd cleanup failures, and hostile desktop command paths. A real `desktop-file-validate` run accepts the reserved-character Exec test case.

- **Hardened:** config files are opened with `O_NOFOLLOW`; symlink and non-regular destinations are refused at open time. Invalid non-object JSON is preserved as a corrupt backup rather than silently replaced with defaults.
- **Hardened:** atomic writes no longer chmod the destination after rename, closing a symlink-swap window in which a raced destination could redirect the permission change to another file.
- **Hardened:** installed POSIX launchers quote both the interpreter and script path with shell-safe argument quoting. Desktop `Exec` paths now escape quotes, backslashes, dollar signs, backticks and literal field-code percent signs, and reject control characters and unsupported executable paths.
- **Hardened:** local IPC fails closed when peer credentials cannot be verified.
- **Added:** exploit-oriented tests cover symlink reads (including dangling links), non-regular config files, atomic-write symlink swaps, desktop field-code escaping, shell injection through hostile install paths and missing peer credentials.
- **Added:** Bandit medium/high severity analysis and `pip-audit` dependency vulnerability scanning to CI, pinned development tool versions, immutable GitHub Actions references, and weekly Dependabot updates. The complete pinned audit requirements report no known vulnerabilities.

- **Fixed:** legacy `purplecrosshair` config migration now creates or verifies
  the destination config directory with mode 0700 before writing the mode-0600
  file. A symlinked destination is refused and logged rather than followed.
- **Added:** adversarial IPC tests cover oversized frames, symlinked lock and
  socket paths, lock release after failed server startup, and peer-UID
  rejection. Migration tests verify private directory permissions and
  symlink refusal.

- **Fixed:** generated app-menu and desktop-shortcut entries no longer use
  `--daemon --no-ui`. Normal clicks now route through the default CLI
  activation path, which opens settings for an existing daemon or starts it
  with the settings window visible. XDG login autostart remains headless.
- **Fixed:** the first CLI command after a stopped daemon no longer mistakes
  the temporary "daemon is still starting up" IPC response for a failed
  command. It retries until the daemon finishes wiring its GTK dispatcher,
  which makes first-use `--toggle` reliable as well.
- **Fixed:** `--quit` can no longer silently report success while the
  daemon remains alive if the GTK main loop is wedged. The IPC server queues
  the quit callback through `GLib.idle_add`; a bounded (~3s) watchdog now
  self-terminates this process if the main loop never confirms shutdown.
  This never signals another process by PID or name, preserving the
  C-01/C-02 decoy-process safety. Normal quit remains unaffected (<1s).
- **Fixed:** status reads and GUI-mutating IPC commands now execute on
  the GTK thread and wait for a bounded completion acknowledgement. Commands
  that have not started before the deadline are cancelled instead of being
  left queued to execute unexpectedly after the UI recovers. A callback that
  has started but cannot finish in time is reported as incomplete.
- **Fixed:** restart prepares the pipe-EOF replacement handoff before asking
  GTK to save/quit. A watchdog releases the handoff if the GTK main loop is
  wedged, so a restart no longer silently stalls behind an unprocessed idle
  callback.
- **Fixed:** `--restart` now reports daemon rejection and cold-start failures
  with a nonzero exit status instead of always returning success.
- **Fixed:** same-sized monitors no longer share a cached display name.
  Monitor cache identity includes logical geometry while remaining stable
  across GDK wrapper recreation.
- **Fixed:** the settings dropdown now persists `monitor_name_ordinal`, so
  choosing the second display of a duplicate model survives save/restart.
- **Fixed:** monitor-added/removed signals and GDK monitor-property
  notifications coalesce the same topology change into one overlay rebuild.
  Active-monitor state is initialized from the first build, avoiding an
  unnecessary rebuild shortly after startup; stale monitor-name cache entries
  are pruned. The later on-demand optimization removed the fixed-mode polling
  fallback; only cursor-following active-monitor mode polls every 400 ms.
- **Fixed:** large diagonal `X` and `X-dot` crosshairs now allocate enough
  window space for their radial endpoints. The settings preview scales large
  designs to fit its preview area without changing the actual overlay size.
- **Fixed:** the installer now deploys `crosshair_core.py` beside
  `crosshair.py`. Previously it updated only the frontend, leaving an
  older installed core module behind; the new frontend then crashed at
  startup when it imported helpers missing from that stale module. Core is
  installed before the frontend, and both modules are removed on uninstall.
- **Fixed:** uninstall now removes the generated Desktop shortcut. Purging
  configuration is recursive, refuses a symlinked config root, and never
  follows symlinks inside the config tree.
- **Fixed:** installer source symlink detection now checks the original path
  before resolving it. Relative `xdg-user-dir DESKTOP` output is rejected in
  favor of the home Desktop fallback; dangling legacy systemd unit symlinks
  are cleaned up.
- **Fixed:** `--doctor` determines the actual GDK display backend before
  consulting environment hints, so GTK Layer Shell is mandatory on native
  Wayland even when `XDG_SESSION_TYPE` is unset. `--status` and default
  settings activation now report an unresponsive daemon accurately.
- **Fixed:** CLI output piped to an early-closing consumer no longer emits an
  uncaught `BrokenPipeError` traceback.
- **Added:** GitHub Actions checks on Python 3.10–3.14, running Ruff,
  byte-compilation and the full headless regression suite.

## v3.2.0 — Nobara/KDE hardening pass

Rewrite of the lifecycle, configuration, IPC, and installer layers on top
of the original v3.1 drawing/UI code. Findings referenced below (C-xx,
H-xx) are from the static audit that preceded this pass.

### Critical

- **Removed all `pgrep`/PID-file-based process termination (C-01, C-02).**
  There is no code path left that signals a process based on its name or
  a PID read from disk. Single-instance enforcement is now an advisory
  `flock` on `$XDG_RUNTIME_DIR/crosshair/daemon.lock`, owned only by the
  process that holds the file descriptor. Verified: a decoy process named
  `crosshair.py` survives both `--restart` and `--quit`.
- **Autostart is XDG-only (C-03).** `--autostart` no longer creates a
  systemd user service; it writes one `.desktop` file to
  `$XDG_CONFIG_HOME/autostart/`. If a systemd unit from a pre-3.2 install
  is found, it's disabled and removed as an explicit, logged migration
  step during `--autostart` or `--uninstall`.
- **`--install`/`--autostart` report real success or failure (C-04).**
  Desktop entries are validated with `desktop-file-validate` when
  available; a failed validation removes the just-written file and
  raises, instead of reporting success regardless of exit code.
- **Config writes are atomic (C-05).** Every write goes through a sibling
  temp file, `fsync`, `os.replace`, and a directory `fsync` where
  supported. Symlinked destinations are refused. An invalid file is
  copied to a timestamped `.corrupt-*` backup before defaults are used —
  it is never silently overwritten.
- **Real backend detection (C-06).** The GDK backend is read from the
  live `Gdk.Display`'s GObject type name, not `$XDG_SESSION_TYPE` (which
  can disagree under XWayland).
- **No fake-Wayland fallback (C-07).** On native Wayland without GTK
  Layer Shell, the daemon now exits with a clear error (exit 2) instead
  of drawing an ordinary window that can't guarantee placement/stacking.

### High

- **H-02 / H-03 (watcher self-trigger, auto-save-off not persisted).**
  The config-file watcher compares an inode/size/mtime fingerprint, and
  every internal save updates that fingerprint — the daemon never
  reloads its own writes. Turning auto-save off is itself force-saved,
  through *both* the settings-window checkbox and the IPC `set` command
  (the latter was a gap found during testing of this same fix — see
  below).
- **H-04 (active-monitor mode only sampled once).** Monitor state is
  polled every 400 ms; in `active` mode this actually follows the
  monitor under the cursor instead of freezing at startup.
- **H-05 / H-06 (IPC desync, size, transport-vs-command success).** The
  IPC protocol is a bounded (64 KiB), newline-delimited JSON protocol
  with a mandatory boolean `ok` on every response, so callers can tell a
  transport failure from an application-level rejection.
- **H-07 (status trusted a PID file).** `--status` makes a live IPC call
  and reports "not running" (falling back to on-disk config) when the
  socket is unreachable — it never trusts a PID file.
- **H-08 (SIGTERM skipped cleanup).** `SIGINT`/`SIGTERM` are handled via
  `GLib.unix_signal_add` and run the same clean-shutdown path as `--quit`
  when the GTK main loop can dispatch them (stop IPC, release lock, exit).
  A wedged main loop can starve these signal sources too; the CLI `--quit`
  watchdog is the preferred recovery path in that situation.
- **H-09 (tray backend order).** Ayatana `AppIndicator3` is tried first,
  then legacy `AppIndicator3`, then `Gtk.StatusIcon`. Absence of any of
  them is a warning, never a startup failure.
- **H-10 (tall tabs don't scroll).** Every settings tab is wrapped in a
  `Gtk.ScrolledWindow`.
- **H-11 (racy restart).** `--restart` uses a pipe-EOF handoff: a helper
  process waits for the outgoing daemon to close a pipe (which happens
  only after the lock and socket are released) before spawning the
  replacement. No arbitrary sleep-and-hope delay.
- **H-12 (size/position drift).** Resizing now calls `resize()` in
  addition to `set_default_size()`, and a `configure-event` handler
  recenters from the *actual* allocation once the compositor reports it.
- **H-13 (runtime files in cache instead of `$XDG_RUNTIME_DIR`).** Socket
  and lock live under `$XDG_RUNTIME_DIR/crosshair`; a private fallback is
  used only if the runtime dir is unset/invalid, and `--doctor` warns
  about it.
- **H-14 (`--doctor` always exits 0).** Now returns non-zero if a
  mandatory dependency is missing.
- **H-16 (IPC `set` accepted anything).** Patches are validated strictly:
  unknown keys, wrong types, and out-of-range values are rejected with a
  specific message, not silently clamped.

### Medium (selected)

- Desktop-folder path uses `xdg-user-dir DESKTOP` when available instead
  of assuming `~/Desktop`.
- `--install` now also writes an application-menu entry, matching what
  the old README claimed but the old code didn't actually do.
- Click-through (`input_shape_combine_region`) is (re)applied on both
  `realize` and `map-event`, since some compositors reset the input
  region on first map.
- Legacy `purplecrosshair` config migration is now an explicit, logged
  step inside `--daemon` startup — never at import time, so `--help` and
  `--doctor` never touch the filesystem for it.
- `--uninstall` and `--purge-config` are separate, idempotent commands;
  config is only ever removed by an explicit `--purge-config`.

### Removed

- `--kill-all` / "Kill All & Restart Fresh" is gone. There is no safe way
  to keep that feature without a name-pattern kill, which is exactly what
  C-01 says not to do. The System tab now has an "Uninstall App" button
  (confirmation dialog, config kept) in its place.

### Behavior changes worth knowing about

- **`--set` is now strict**, not lenient. Previously out-of-range or
  wrong-typed values were clamped/coerced; now they're rejected with a
  non-zero exit and a message explaining why.
- **Native Wayland without GTK Layer Shell now refuses to start**
  (exit 2) instead of falling back to an unmanaged window.
- **A second concurrent launch fails fast** (exit 3, "already running")
  before doing any GTK/tray/D-Bus work, instead of building the full UI
  first and only then discovering another instance owns the lock.

### Fixed during integration testing (not in the original static audit)

- The IPC `set` handler had the same auto-save-off gap as the
  settings-window checkbox (H-03): setting `auto_save: false` via
  `--set` didn't itself get persisted, because the save was gated on the
  *new* (now-false) value. Both paths now share a `_save_if_needed()`
  helper that forces exactly one save on the on→off transition.
- Duplicate daemon launches originally acquired the lock *after*
  building all windows, the settings UI, and the tray — meaning a
  second launch did a full GTK/AppIndicator/D-Bus startup (which can
  block for seconds, or hang entirely without a session bus) before
  ever finding out another instance was running. The lock/socket are
  now acquired immediately after the mandatory display/backend checks,
  before any window is created.
