# OBS Studio display-capture subsystem (clean game, no injection)

Status: **additive slice 3 implementation/research baseline** (protocol `0`,
sidecar-only). OBS Studio is invoked **externally** as a local display-capture
and screenshot service over its bundled **obs-websocket v5** server. Gegenschlag
never injects into Counter-Strike 2, never reads game memory, never installs
hooks, never uses HLAE and never enables OBS Game Capture or Window Capture.

Pinned target: **OBS Studio 33.0.3** (`obsproject/obs-studio` tag `33.0.3`,
commit `f2aa9ce`) with bundled **obs-websocket 5.7.6** (submodule commit
`e28f849`, RPC version 1). Mismatched OBS/obs-websocket versions are accepted
but surfaced as `OBS_VERSION_UNEXPECTED` / `OBS_WEBSOCKET_VERSION_UNEXPECTED`
status warnings; the protocol surface is version-checked at start.

## 1. Why this path is clean/VAC-safe (and what is *not* guaranteed)

- **Display capture only.** The sidecar creates/uses an OBS source whose kind is
  in the display-capture allowlist (`monitor_capture` on Windows,
  `xshm_input_v2` on X11 (legacy `xshm_input` also in allowlist but obsolete in
  OBS 32+), `display_capture`/`screen_capture` on
  macOS, `pipewire-screen-capture-source` on Wayland when preconfigured).
  `game_capture` and `window_capture` are rejected with
  `CAPTURE_UNSAFE_SOURCE`.
- **No game injection/hooks/memory.** On Windows OBS's `monitor_capture` uses
  OS-level DXGI Desktop Duplication or Windows Graphics Capture (WGC), not the
  OBS graphics-hook DLL that Game Capture injects. On Linux X11 it uses
  XSHM/XComposite; Wayland uses the portal.
- **HLAE never used.** HLAE (`HLAE.exe`, `AfxHookSource2.dll` on CS2) is an
  injection-based CamHack/recording tool. It is not invoked, bundled or
  integrated. The sidecar refuses `capture.start` when its best-effort preflight
  sees known HLAE process/module/cmdline markers (`CAPTURE_HLAE_DETECTED`).
  This is a heuristic, not an anti-cheat guarantee: renamed/signed/custom hooks
  or hidden processes can be missed, and no game memory/anti-cheat integrity
  check is performed. Close HLAE and start CS2 cleanly (no HLAE loader,
  `-insecure` or hook flags) before using capture.
- **Display capture vs Game Capture/VAC.** Community/Valve-facing evidence is
  consistent that standard OBS display capture (and OBS itself) is not a VAC
  violation; VAC bans are associated with engine/module tampering. OBS Game
  Capture works by injecting a hook DLL into the game, which conflicts with
  Trusted Mode/anti-cheat restrictions. We therefore do not use Game Capture
  and do not claim a formal Valve guarantee: this sidecar only drives OBS
  display capture and records honest caveats.
- **OBS Safe Mode is avoided.** OBS 33 changed Safe Mode to not start the
  WebSocket server (PR #13984), and Safe Mode disables third-party plugins; our
  launch plan never passes `--safe-mode`.

## 2. Research summary and sources (Firecrawl + OBS source inspection)

Research was performed with the `firecrawl search` CLI plus a shallow checkout
of `obsproject/obs-studio` tag `33.0.3` and its `obs-websocket` submodule
(gitignored under `prior-art/`, never committed).

Key findings and sources:

1. **OBS 33.0.3 release/notes**
   - <https://obsproject.com/blog/obs-studio-33-0-release-notes> — OBS 33
     changes: plugin-loading overhaul (`core` plugin folder), plugin-manager
     updates, Safe Mode no longer starts WebSocket Server (#13984), CEF 150
     update, improved Game Capture fullscreen detection, WGC naming changes on
     Windows.
   - <https://github.com/obsproject/obs-studio/releases/tag/33.0.3> — assets:
     Windows x64 installer/zip, Windows arm64, macOS Apple/Intel dmg, Ubuntu
     26.04 x86_64 `.deb`, sources tarball. **No official Linux AppImage/tarball
     artifact** for 33.0.3; Linux packaging is a `.deb` for Ubuntu 26.04.
   - <https://obsproject.com/osx_update/notes_stable.html> — 33.0.1/33.0.2/
     33.0.3 hotfix notes (browser startup crash, Twitch login crash,
     Hybrid MP4 split fix, browser panel race).
   - <https://github.com/obsproject/obs-studio/discussions/13570> — OBS 33
     dropped Ubuntu 24.04/Qt <6.4.2/FFmpeg <6.1.1 support.
2. **Display capture vs Game Capture / VAC**
   - OBS display capture docs
     <https://obsproject.com/kb/display-capture-sources> — Display capture
     properties: Display/monitor, Show Cursor; Linux XSHM Display/Capture
     Cursor; macOS Screen Capture method/display/cursor.
   - OBS forum, *Windows Graphics Capture vs DXGI Desktop Duplication*
     <https://obsproject.com/forum/threads/windows-graphics-capture-vs-dxgi-desktop-duplication.149320/>
     — WGC works cross-GPU without user intervention; DXGI needs OBS on the
     same GPU as the display. Both are OS desktop duplication, not game hooks.
   - OBS win-capture source (`plugins/win-capture/duplicator-monitor-capture.c`,
     `plugin-main.c`) registers `monitor_capture` (DXGI/WGC); `game_capture.c`
     / `graphics-hook` is separate injection-based capture and is rejected by
     our allowlist.
   - Steam discussion *will obs game capture vac ban in cs2?*
     <https://steamcommunity.com/app/730/discussions/0/4039228831367849053/> —
     VAC bans are tied to engine DLL/module modification, not OBS display
     capture; community reports Game Capture black screens with Trusted Mode.
   - OBS forum *Compability to Steam Value Anti Cheat (VAC)*
     <https://obsproject.com/forum/threads/compability-to-steam-value-anti-cheat-vac.2110/>
     and Reddit pcgaming thread on Game Capture/Trusted Mode
     <https://www.reddit.com/r/pcgaming/comments/hnwfcy/players_can_no_longer_use_obs_game_capture_while/>
     — Game Capture injection was blocked/challenged in anti-cheat "trusted
     mode"; display capture remained the safe route.
   - OBS issue *Poor frame pacing with WGC window capture*
    <https://github.com/obsproject/obs-studio/issues/13893> — WGC window
    capture has had frame-pacing regressions; display capture (DXGI/WGC auto)
    is our baseline and game/window capture are not used.
  - AdvancedFX wiki *AfxHookSource2*
     <https://github.com/advancedfx/advancedfx/wiki/AfxHookSource2> — confirms
     HLAE for CS2 uses `HLAE.exe` + `AfxHookSource2.dll` hook DLL
     (`AfxHookSource.dll` for older CS:GO). Used for guard name patterns only;
     no HLAE code/asset is used.
3. **obs-websocket v5 API/auth**
   - <https://github.com/obsproject/obs-websocket/blob/master/docs/generated/protocol.md>
     — OpCodes: Hello 0, Identify 1, Identified 2, Event 5, Request 6,
     RequestResponse 7; authentication string
     `base64(sha256(base64(sha256(password + salt)) + challenge))`; requests used
     by this sidecar: `GetVersion`, `GetSceneList`, `CreateScene`,
     `GetInputList`, `CreateInput`, `GetSceneItemList`, `CreateSceneItem`,
     `SetCurrentProgramScene`, `GetInputPropertiesListPropertyItems`,
     `SetInputSettings`, `GetSourceScreenshot` (plus `GetInputSettings` in mock).
   - `GetSourceScreenshot`
     <https://github.com/obsproject/obs-websocket/blob/master/docs/generated/protocol.md#getsourcescreenshot>
     — returns `imageData` as a `data:image/<fmt>;base64,...` string; optional
     `imageWidth`/`imageHeight` (8..4096) and `imageCompressionQuality`
     (-1..100). `SaveSourceScreenshot` writes to an arbitrary filesystem path
     inside the OBS process and is **not used** (avoids letting a compromised
     WebSocket client drive file writes; the sidecar decodes and atomically
     writes into the session capture directory itself).
   - obs-websocket README
     <https://github.com/obsproject/obs-websocket> — WebSocket server default
     port 4455, `--websocket_port`, `--websocket_password`,
     `--websocket_ipv4_only`, `--websocket_debug`; authentication strongly
     recommended.
   - `obs-websocket` security write-up
     <https://jorianwoltjer.com/blog/p/research/obs-websocket-rce> — weak or
     disabled authentication plus permissive file requests can lead to RCE;
     hence a long generated password, auth always enabled, loopback-only
     client connection, explicit refusal of mismatched auth, and no
     `SaveSourceScreenshot`.
4. **Headless/CLI/background**
   - OBS forum *Best solution for headless OBS on Linux?*
     <https://obsproject.com/forum/threads/best-solution-for-headless-obs-on-linux.169182/>
     — OBS is a Qt GUI application; no official headless mode; common approach
     is Xvfb + WebSocket control.
   - <https://space-node.net/blog/obs-headless-linux-vps-xvfb-remote-control> —
     Xvfb virtual display + remote WebSocket control; standard GUI process.
   - OBS source `frontend/obs-main.cpp` CLI flags: `--multi`,
     `--minimize-to-tray`, `--disable-updater`, `--disable-missing-files-check`,
     `--collection`, `--profile`, `--scene`, `--portable` (Windows/allowed
     builds), `--websocket_port`/`--websocket_password`/`--websocket_ipv4_only`
     (handled by obs-websocket). No `--headless`; `--minimize-to-tray` hides
     the window only when the system tray is available (`SysTrayEnabled` +
     `QSystemTrayIcon::isSystemTrayAvailable()`).
   - <https://obsproject.com/kb/portable-mode> — Windows ZIP portable mode uses
     `portable_mode`/`portable_mode.txt`/`obs_portable_mode` marker or the
     `--portable` flag; config lives under `<OBS root>/config/obs-studio`.
   - OBS source `frontend/OBSApp.cpp`/`libobs/util/platform-nix.c` — Linux
     config root is `$XDG_CONFIG_HOME/obs-studio` (fallback `~/.config`);
     module config (obs-websocket) is
     `<config>/obs-studio/plugin_config/obs-websocket/config.json`;
     `-safe-mode` disables WebSocket startup.
   - OBS Linux capture source `plugins/linux-capture/xshm-input.c` — X11
     display capture kind `xshm_input`/`xshm_input_v2`, settings `screen`,
     `show_cursor`; Wayland `plugins/linux-pipewire` uses
     `pipewire-screen-capture-source` with a desktop portal picker (not
     automatable unattended).

## 3. Architecture (sidecar only)

```text
crates/gegenschlag-core/src/capture.rs
  pure types: FrameRecord, FrameManifest, GsiCorrelation, GsiFrameSample,
              correlate_frame() deterministic nearest/tolerance/tie-break logic

crates/gegenschlag-capture/
  config.rs   persisted <dataDir>/capture.json (password redacted in Debug,
              0600 on Unix), validation, display-kind allowlist, managed OBS
              launch plans (Linux/Windows), isolated user.ini + obs-websocket
              config.json rendering/preparation, executable discovery
  guard.rs    best-effort clean-game/HLAE preflight (Linux /proc, Windows
              ToolHelp process/module names); pure evaluate_guard() for tests
  ws.rs       minimal RFC 6455 local WebSocket client/server codec with role-aware
              masking (client masks all frames incl. ping/pong/close; server
              frames unmasked; invalid masking rejected) + obs-websocket v5
              Hello/Identify/Identified + SHA-256 challenge auth + correlated
              requests + clean close handshake; 32 MiB message guard; loopback
  obs.rs      CaptureProvider trait seam + ObsCaptureProvider: managed OBS
              process launch/wait/stop, existing-server connect, display-capture
              scene/source provisioning, GetSourceScreenshot capture, auth/version/
              format/source-kind safety checks
  store.rs    per-session atomic image files + manifest.json, retention eviction,
              corrupt-manifest quarantine, PNG/JPEG/BMP dimension parsing,
              data-URI helper
  mock.rs     in-process mock obs-websocket v5 server for tests/dev (loopback)

crates/gegenschlag-engine/
  capture_runtime.rs  worker task, GSI timestamp context, timed/transition/manual
                      capture, status/events, protocol error mapping
  engine.rs           additive capture methods/state/engine.status.capture,
                      session.replay.captureFrames, payload->context sample
                      publication + transition notifications
  protocol.rs         additive NDJSON methods + capture.status/capture.frame events
```

Existing prove architecture is preserved: raw GSI facts/payload logs remain
unchanged; capture frames are separate per-session artifacts with explicit
timestamps/correlation and never overwrite GSI/manual economy facts. `vision.rs`
stays trait/type/stub only (future OCR can consume captured frames with
`source:"vision"` provenance). No existing methods/fields were removed or
renamed. `hello.features` adds `"obs-capture"`.

### 3.1 Provider seam

`CaptureProvider` (`start`, `screenshot`, `stop`) isolates capture backends from
engine protocol/state. The baseline is `ObsCaptureProvider` (obs-websocket v5 +
external OBS display capture). Future clean backends (e.g. native WGC/xcap) can
implement the same trait without touching protocol/storage/correlation.

## 4. Managed OBS launch, isolation and configuration

### Linux (validated with real apt OBS 32.1.0 on X11; 33.0.3 blocked on this host CPU)

- Config root: `<dataDir>/obs/config/obs-studio` via child env
  `XDG_CONFIG_HOME=<dataDir>/obs/config` (no user `~/.config` pollution; works
  with the official `obs` binary built without portable config).
- Arguments: `--multi --minimize-to-tray --disable-missing-files-check
  --disable-updater --websocket_port <port> --websocket_ipv4_only`.
  Password is **not** passed on the command line; it lives only in the private
  plugin config file.
- Precreated isolated files:
  - The controller queries `GetInputKindList` and chooses the current OBS
    display-capture kind (`xshm_input_v2` on Linux X11; legacy `xshm_input` is
    rejected by OBS 32+ `CreateInput` with code 605). `sourceKind` is
    validated before `CreateInput` (`CAPTURE_SOURCE_KIND_UNSUPPORTED`).
  - OBS's WebSocket server starts during plugin load, before the frontend is
    ready; requests can return status `207 NotReady` while the scene collection
    loads. Provisioning retries `207` until `startTimeoutMs` (`request_ready`).
  - `<config>/obs-studio/user.ini` (if missing): `[General] FirstRun=true`
    (avoids auto-config wizard), `[Basic] Profile=GegenschlagCapture
    SceneCollection=GegenschlagCapture`, `[BasicWindow] SysTrayEnabled=true
    SysTrayWhenStarted=true`.
  - XSHM `GetInputPropertiesListPropertyItems` prepends a disabled
    "Select a Display" placeholder (`itemValue -1`); the controller filters
    disabled/placeholder entries before mapping `displayIndex` and selects by
    numeric value where applicable.
  - `<config>/obs-studio/plugin_config/obs-websocket/config.json`:
    `server_enabled=true`, `server_port=<port>`, `auth_required=true`,
    `alerts_enabled=false`, `first_load=false`, `server_password=<generated>`.
    Written atomically and hardened to `0600` on Unix.
- OBS creates the missing private profile/collection itself; the worker then
  selects/creates the private scene + display source via WebSocket and sets it
  as program scene.

### Windows (compile/test in CI; live runtime not yet validated)

- Recommended artifact: official OBS 33.0.3 Windows ZIP extracted to a writable
  folder (e.g. under the user profile or `<dataDir>/obs`), with
  `obsExecutable` pointed at `...\bin\64bit\obs64.exe`. Installed OBS under
  `Program Files` has a non-writable portable config root and will fail
  `CAPTURE_OBS_CONFIG_FAILED`; configure an explicit portable OBS path instead.
- Arguments: `--portable --multi --minimize-to-tray
  --disable-missing-files-check --disable-updater --websocket_port <port>
  --websocket_ipv4_only`, working directory = OBS exe directory so relative
  portable config path resolves to `<OBS root>/config/obs-studio`.
- Windows has no config-env isolation comparable to `XDG_CONFIG_HOME`; portable
  mode gives the isolated `<OBS root>/config` tree. Do not share that config
  root with another OBS instance. `--minimize-to-tray` hides the window when a
  system tray is available; `--multi` avoids the "already running" warning.
- macOS managed launch is intentionally unsupported in this slice
  (`CAPTURE_PLATFORM_UNSUPPORTED`); use `launchMode: "existing"` with a dedicated
  display-capture OBS if ever needed.

### Existing mode

`launchMode: "existing"` connects to an already-running OBS WebSocket server on
`127.0.0.1:<obsWebSocketPort>` using the configured password. It still rejects
non-display-capture source kinds, still provisions/selects the private scene
with its display source, and is what the mock integration tests use. For real
use, run a dedicated OBS instance/profile/collection (accessibility note: in
existing mode the sidecar uses the current scene collection; keep a dedicated
collection active and do not reuse your streaming scenes).

### Provisioning sequence (obs-websocket requests)

1. `GetVersion` — record `obsVersion`, `obsWebSocketVersion`, `platform`,
   `supportedImageFormats`; verify configured `imageFormat` supported.
2. `GetSceneList` / `CreateScene` — find or create `sceneName` (default
   `GegenschlagCapture`).
3. `GetInputList` / `CreateInput` — find or create `sourceName` (default
   `GegenschlagDisplay`) with a display-capture kind; existing non-display
   kinds are refused before any screenshot.
4. `GetSceneItemList` / `CreateSceneItem` + `SetCurrentProgramScene` — ensure
   the display source is in the active scene and rendered.
5. `GetInputPropertiesListPropertyItems` on the display property
   (`monitor_id` Windows, `screen` X11, `display` macOS) picks the configured
   `displayIndex`; missing displays error `CAPTURE_DISPLAY_NOT_FOUND`.
6. `SetInputSettings` (`overlay: true`) applies the selected display and
   disables cursor capture (`capture_cursor:false` / `show_cursor:false`).
7. `GetSourceScreenshot` at the configured low rate/on demand.

No `StartRecord`/`StartStream`/`StartVirtualCam`/`SaveSourceScreenshot` requests
are ever issued.

## 5. Capture timing, storage and correlation

- **Defaults:** timed interval `1000 ms` (1 fps; allowed `250..60000 ms`),
  `captureOnTransitions: true` (extra immediate frame on GSI round/phase/bomb
  transitions, min spacing 250 ms), on-demand `capture.screenshot`, image format
  `jpg`, scaled width `1280` (configurable `null`/`0` for full source, 8..4096),
  quality `80`, `maxFrames: 300` per session, `skewToleranceMs: 250`.
- **Per-session files:** `<dataDir>/sessions/<sessionId>/capture/manifest.json`
  (atomic rewrite) and `capture/frames/frame-<08d>.<ext>` (atomic tmp+rename).
  Oldest frames/files are evicted beyond `maxFrames` after manifest write; a
  corrupt manifest is quarantined to `manifest.json.invalid.<ms>` and reset with
  a `CAPTURE_MANIFEST_RECOVERED` warning. Missing active session -> timed
  captures are skipped (`framesSkipped`), manual captures return
  `NO_ACTIVE_SESSION`.
- **FrameRecord metadata:** `frameId`, `sessionId`, `capturedAtMs`,
  `requestedAtMs`, `responseAtMs`, `requestLatencyMs`, `trigger`
  (`timed`/`manual`/`transition`), `sourceName`, `sourceKind`, `displayIndex`,
  `roi` (currently full frame bounds; future cropping can narrow it), `width`,
  `height` (parsed from PNG/JPEG/BMP header of returned bytes), `format`,
  `quality`, `filePath` (relative to session dir), `bytes`, `correlation`.
- **Timestamp honesty:** `requestedAtMs` is captured before sending
  `GetSourceScreenshot`, `responseAtMs` after receiving it, and `capturedAtMs`
  is the **midpoint**. The true game frame lies within that request/response
  window; `requestLatencyMs` exposes the uncertainty. `deltaMs` is signed
  `capturedAtMs - payload.receivedAtMs` (positive = frame after payload
  receipt), `absDeltaMs` is absolute, `withinTolerance` compares
  `absDeltaMs <= skewToleranceMs`, `matchQuality` is
  `within_tolerance | outside_tolerance | no_payload`. Tie-break picks the
  payload already received at/before frame time, then lower seq. Every
  correlation carries explicit assumptions.
- **No false exactness:** `payload.receivedAtMs` is the sidecar HTTP listener
  receipt time; CS2's GSI `buffer`/`throttle` (cfg uses 0.1 s each) can lag game
  state, so `deltaMs` is a local temporal correlation, not an exact game-event
  timestamp. Consumers must show the delta/tolerance and treat
  `outside_tolerance`/`no_payload` as uncorrelated.
- GSI sample window: worker shares an in-memory ring of the last 600 accepted
  payload samples for the active session (cleared on session boundary); each
  sample stores seq/receivedAtMs/map/round/roundPhase/mapPhase.

## 6. Clean-game / HLAE guard

- `capture.preflight` runs on demand; `capture.start` runs it before launching/
  connecting. `requireCleanGame` defaults `true`; when a known HLAE marker is
  detected, start returns `CAPTURE_HLAE_DETECTED` (status `blocked`) and OBS is
  not started. Setting `requireCleanGame: false` only skips refusal; the path
  itself still never injects/uses HLAE.
- Detection is best-effort name matching only:
  - process names containing `hlae` (`HLAE.exe`);
  - command lines containing `hlae.exe`, `\hlae`, `/hlae`, `afxhooksource`
    only for processes whose name looks like HLAE/Wine (Linux
    `/proc/<pid>/cmdline`; this avoids false positives from editors/shells
    whose arguments merely mention HLAE);
  - loaded modules containing `afxhooksource` or `hlae`
    (`AfxHookSource.dll`, `AfxHookSource2.dll`) for cs2/counter/hlae/wine/proton
    processes on Linux (`/proc/<pid>/maps`) and cs2/counter/hlae/wine processes
    via Windows ToolHelp (`Module32FirstW`/`Module32NextW`), subject to OS
    permissions.
- Documented limitations are returned in every report: renamed/custom hooks may
  be missed, no memory/anti-cheat/VAC integrity verification is performed,
  module enumeration can be permission-limited, Linux/Wine detection is
  heuristic. This is not a security boundary; it is a safety preflight.

## 7. Security, local-only and privacy

- OBS WebSocket is contacted only on `127.0.0.1:<port>`; GSI listener remains
  loopback-only. No other network calls.
- **Password handling:** generated 32-hex-char password stored in
  `<dataDir>/capture.json` (`0600` on Unix) and in the isolated OBS plugin config
  (`0600` on Unix); never placed in OBS CLI args/env, never logged, never
  returned over protocol/status/events/errors. `capture.configure` accepts a
  new password write-only. Tests assert no leak in stdout/stderr/protocol.
- **OBS WebSocket bind caveat:** obs-websocket listens on all interfaces of the
  selected address family when enabled; we pass `--websocket_ipv4_only` to
  limit it to IPv4, but it is not loopback-bound by OBS. Keep authentication
  enabled with the generated password and block TCP `<port>` at the OS firewall
  if other LAN hosts are untrusted. Never disable auth.
- No `SaveSourceScreenshot`/arbitrary OBS file-write requests. Captured image
  bytes are decoded in-process and written atomically under the local session
  capture directory.
- **Privacy:** captured frames can include game HUD, player names, killfeed or
  chat/overlays visible on the captured display. They are stored locally under
  `<dataDir>/sessions/<id>/capture/`, capped per session (`maxFrames`, default
  300), deleted when sessions are pruned, and never uploaded. Known demo
  archive workflow is out of scope; users should clean data dirs as desired.
- OBS is GPL-2.0 (external program). Gegenschlag invokes it as a separate
  process and does not link/copy GPL code; protocol/implementation here is
  original. OBS is not bundled/downloaded by the sidecar or repository.

## 8. Validation status and evidence

### Performed locally (Linux dev host)

- `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D
  warnings`, `cargo test --locked`, `cargo build --locked --release` (final
  validation evidence reported in the commit/PR report).
- Core pure correlation tests (nearest/signed delta/tolerance/tie/no payload,
  serialization).
- Capture crate unit tests: config defaults/validation/redaction/0600/corrupt
  fallback, Linux+Windows launch plans (`--portable`, XDG_CONFIG_HOME, password
  never in args/env), isolated config file contents, guard detection/clean/
  limitations/host scan, obs-websocket auth vector and RFC6455 accept vector,
  mock WebSocket server auth failure/success, provider provisioning via mock OBS
  (display source only, settings per platform, screenshot), unsafe
  `game_capture` refusal, wrong-password auth failure, frame store
  roundtrip/pruning/quarantine/path safety/image dimension parsing (PNG/JPEG/
  BMP).
- Engine integration tests spawning the real `gegenschlag-engine` binary against
  the loopback mock OBS WebSocket server:
  `capture_obs_mock_end_to_end_correlation_retention_replay_and_timed_capture`
  and `capture_auth_failure_is_coded_and_never_leaks_password` — covers
  configure/preflight/start/auth, no-session screenshot error, GSI payload ->
  session, manual screenshot correlation, manifest/files, frames list/get with
  image data URI, `session.replay.captureFrames`, retention eviction, stop,
  timed 250 ms capture, auth failure coding, password non-leak and `0600`
  `capture.json`.
- Protocol fixture `fixtures/protocol/slice3.jsonl` validated by tests/selftest.

### Real OBS Linux X11 runtime validation (passed with apt OBS 32.1.0)

Validated on the dev host (Ubuntu 26.04, X11 `DISPLAY=:0`, 1366x768,
Intel i5-3337U, Firefox fullscreen playing a CS2 YouTube video):

- OBS: `/usr/bin/obs` = **32.1.0-0ubuntu3** with obs-websocket **5.7.2** (apt
  package; not the 33.0.3 target, so `OBS_VERSION_UNEXPECTED` was emitted as a
  status warning and start/stop continued gracefully).
- Reproducible script: `scripts/obs-real-smoke.py` (real engine binary, managed
  OBS launch with isolated `<tmp>/data/obs/config` via `XDG_CONFIG_HOME`,
  auth-enabled GSI fixture POST, preflight, configure, start, timed + manual
  screenshot, frames/frame.get, replay, status, stop/shutdown, password/token
  non-leak assertions, optional `--save-frame` with ffmpeg luma check).
- Command used for the release check:
  `python3 scripts/obs-real-smoke.py --engine target/release/gegenschlag-engine --save-frame /tmp/real-smoke-release.jpg`
  (frame not committed).
- Results (release run): `guard.cleanGame=true`,
  `obsVersion=32.1.0`, `obsWebSocketVersion=5.7.2`,
  `sourceKind=xshm_input_v2`, `displaySelected=eDP-1 (1366x768 @ 0,0)`,
  `warnings=["OBS_VERSION_UNEXPECTED"]`; timed frame 1 and manual frame 2 were
  **1366x768 JPEG** (`bytes=136354/136080`, request latency `59/79 ms`),
  manifest/session persisted under `sessions/<id>/capture/`, `capture.frames`
  and `capture.frame.get` (`imageData` data URI) worked, `session.replay`
  returned 2 `captureFrames`, `capture.status` showed `state=running` then
  `capture.stop` returned `state=stopped`. GSI correlation for the single
  posted fixture payload was explicit: `payloadSeq=1`, `deltaMs=2039`,
  `skewToleranceMs=500`, `withinTolerance=false`,
  `matchQuality=outside_tolerance` (expected because the fixture was posted
  ~2 s before the screenshot; the synthetic test did not simulate a stream of
  payloads). No password or GSI token appeared in stdout protocol/stderr.
  OBS log confirmed `User added source 'GegenschlagDisplay' (xshm_input_v2)`,
  `xshm-input: Geometry 1366x768 @ 0,0`, WebSocket close code `1000`
  (`gegenschlag done`), and clean OBS shutdown; no OBS/engine processes were
  left running.
- Frame evidence (release run): `/tmp/real-smoke-release.jpg`, SHA-256
  `baeea0f1103eab15b29b176957b4659ae05f1cfcff01515382637e9a82c2c6cc`,
  `ffprobe` mjpeg 1366x768; `ffmpeg signalstats` YMIN=0, YAVG≈46.19, YMAX=255
  (nonblank); visually inspected and confirmed to show the Firefox window/
  YouTube CS2 video page on the captured desktop (earlier debug run captured
  Firefox fullscreen CS2 gameplay, also visually confirmed). No screenshots
  committed.
- Earlier real failures found and fixed during this pass:
  1. WebSocket client sent **unmasked Close/Pong** frames (`write_close` and
     auto-Pong hardcoded `mask=false`); real OBS closed the session with code
     `1002 Clients may not send unmasked frames`. Fixed role-aware masking in
     `WsConn` (client masks all frames; server frames unmasked; invalid masking
     rejected) and mock server now enforces the same; added tests for ping/pong/
     close masking, >125/>65535 extended lengths, mock rejection of unmasked
     client frames, and client rejection of masked server frames.
  2. Linux default source kind `xshm_input` is obsolete in OBS 32.1.0; OBS
     `CreateInput` returned code 605 (`input kind is not supported`). Fixed
     default to `xshm_input_v2`, added `GetInputKindList` validation/selection
     and `CAPTURE_SOURCE_KIND_UNSUPPORTED` error.
  3. XSHM v2 property list starts with disabled "Select a Display" (`-1`), so
     `displayIndex:0` was read as disabled (`CAPTURE_DISPLAY_NOT_FOUND`). Fixed
     by filtering disabled items/value matching (mock reproduces placeholder).
  4. OBS WebSocket server may be listening before frontend/scene collection is
     ready (`GetVersion` returned `207 NotReady` in early-connect trace).
     Added `request_ready` retry on status 207 until `startTimeoutMs`; managed
     runs then provisioned reliably. Original `CreateScene` timeout was not
     reproduced after the readiness/masking/kind fixes; managed smoke repeated
     successfully across 3 real runs.
- Caveats observed: OBS 32.1.0 logs a harmless portal warning on this host
  (`Failed to register with host portal ... Connection already associated with
  an application ID`) and in one of three runs logged an OBS-internal source
  cleanup warning on SIGTERM shutdown (`Not all sources were cleared ...` /
  `Double destroy`); the sidecar closed WebSocket cleanly (code 1000) and the
  OBS process exited cleanly. These are external OBS behaviors; the official
  33.0.3 target remains to be re-validated on a supported CPU.

### Real OBS 33.0.3 Linux artifact inspection (still blocked at execution)

- Downloaded official release asset
  `OBS-Studio-33.0.3-Ubuntu-26.04-x86_64.deb` (159,285,850 bytes, SHA-256
  `5056f517efafcf720047fb3848e5c04398ddbd9caea548f5e2024ed32c97689a`) into
  gitignored `prior-art/` and extracted with `dpkg-deb -x` (no system install).
- Host is Ubuntu 26.04.1 x86_64 on an Intel i5-3337U (Ivy Bridge, no AVX2).
  The official OBS 33.0.3 ELF carries an ISA requirement note
  `x86-64-baseline, x86-64-v2, x86-64-v3`; running it fails with
  `CPU ISA level is lower than required`. Missing shared libraries
  (`libmbedtls.so.21` etc.) were extracted from Ubuntu packages for inspection,
  but execution is impossible on this CPU. Therefore **no real OBS process,
  no CS2 live capture and no Windows runtime/VAC capture was validated here**.
- Source inspection at pinned tag/commits verified config paths, CLI flags,
  plugin config JSON schema, WebSocket protocol/requests, display source kinds/
  settings, portable mode and safe-mode WebSocket behavior.

### Exact real OBS / Windows validation checklist (still required)

1. **Windows (runtime + CS2/VAC validation target; not yet performed):**
   - Use OBS Studio 33.0.3 Windows x64 ZIP portable extracted to a writable
     directory (e.g. `%USERPROFILE%\\obs-33.0.3-portable`); close any other OBS.
   - Ensure HLAE is not running and CS2 was launched cleanly (no HLAE loader,
     no `-insecure`, no hook flags). Start CS2 normally; preferably borderless/
     windowed fullscreen on the display index to capture.
   - Configure engine capture: `launchMode:"managed"`, `obsExecutable` to the
     portable `bin\\64bit\\obs64.exe`, `displayIndex` matching the CS2 monitor,
     `intervalMs` 1000, `imageFormat` `"jpg"` (or `"png"` for OCR), `maxFrames`
     300, `requireCleanGame:true`.
   - Call `capture.preflight` (confirm `launchPlanError:null`,
     `obsConfigRoot:<portable>/config` writable, guard clean), then
     `capture.start`; verify `state:"running"`, `obsVersion:"33.0.3"`,
     `obsWebSocketVersion:"5.7.6"`, `sourceKind:"monitor_capture"` (WGC/DXGI
     display capture; OBS log should show monitor capture, no game capture).
   - Start a local CS2 match/bot game, observe `capture.frame` events, call
     `capture.screenshot`, verify manifest/frames under
     `sessions/<id>/capture/`, verify correlation delta/tolerance vs real GSI
     payload timing, retention eviction, `capture.stop` terminates OBS cleanly.
   - Verify no VAC/Trusted Mode warning is triggered by the OBS display capture
     path (still no formal guarantee; monitor logs). Verify the guest display
     isn't blanked by exclusive fullscreen; if so use borderless/windowed.
   - Optional: repeat with `launchMode:"existing"` against a dedicated OBS
     instance/profile/collection with display capture and WebSocket enabled/
     password set; confirm non-display source names are refused.
2. **Linux real OBS (on a CPU supporting x86-64-v3, e.g. AVX2, or an OBS build
   compiled for baseline):**
   - Install official 33.0.3 `.deb` on Ubuntu 26.04 (or build tag `33.0.3` from
     source); run under X11 or `xvfb-run` for headless validation; verify
     `xshm_input_v2` source, isolated `<dataDir>/obs/config` tree, screenshot
     correlation. Wayland: configure an existing display source via portal
     (`pipewire-screen-capture-source`) or use X11/Xvfb; unattended portal
     selection is not supported.
3. Record exact OBS/obs-websocket versions, source kind selected, monitor/WGC
   vs DXGI method (OBS log), capture latency/delta stats, disk usage per minute,
   and any anti-cheat/Trusted Mode observations in a follow-up validation note.
   Re-run `python3 scripts/obs-real-smoke.py --engine target/release/gegenschlag-engine`
   against the pinned 33.0.3 binary on an x86-64-v3 capable host when available.

## 9. Alternatives, critique and recommendation

| Approach | VAC/injection safety | Windows | Linux | Headless/background | Latency/skew | Cost/complexity |
| --- | --- | --- | --- | --- | --- | --- |
| **OBS display capture + obs-websocket `GetSourceScreenshot` (baseline)** | Clean (OS display duplication; no game injection); OBS external GPL process | Good (DXGI/WGC, works with CS2 Trusted Mode; portable config) | Good on X11 (`xshm_input_v2`, real OBS 32.1.0 validated); Wayland portal needs user selection; official 33.0.3 bin requires x86-64-v3 | No true headless; minimized-to-tray on desktop; Xvfb on Linux | Request/response ~tens of ms + midpoint uncertainty exposed; GSI buffer/throttle lag dominates | Modest sidecar code; requires user-installed OBS 33.0.3; CPU cost of OBS render + monitor capture, low at 1 fps |
| xcap / Rust WGC+DXGI (Linux X11/Wayland portal) | Clean OS capture, no OBS/GPL process | WGC/DXGI support available in modern crates; needs per-monitor/WGC work | x11rb/pipewire/portal complexity; Wayland permissions | Truly background/headless possible (Linux Xvfb; Windows service-like) | Direct capture likely lower latency than OBS request | Adds substantial capture/platform crate deps; must maintain Win/Linux backends; no OBS dependency |
| Native DXGI Desktop Duplication (own C++/windows-rs) | Clean | Good cross-GPU caveats; fullscreen exclusive/display-change handling needed | N/A (X11 XSHM/portal separately) | Background capable | Low capture latency; still needs frame encode/IO | High maintenance/platform edge cases; Windows-only |
| OBS recording (MKV/MP4) + ffmpeg frame extraction | Clean if display capture used | Good | Good | Same OBS GUI limitation | High: container/encoder buffering, frame PTS alignment harder; post-hoc not live | High disk/CPU (video stream), needs ffmpeg, more failure modes; unnecessary for low-rate snapshots |
| OBS Virtual Camera + consumer | Clean if OBS display capture used | Good | Needs v4l2loopback/virtualcam | Same OBS GUI limitation | Extra pipeline; harder headless | Extra virtual device setup; no benefit over source screenshot |
| OBS `SaveSourceScreenshot` | Clean but OBS writes arbitrary path from remote request | Good | Good | Same | Similar | Avoided for security (path write in OBS process; RCE risk if creds leak); `GetSourceScreenshot` + local atomic write is safer |
| Game Capture / HLAE / native hook | **Rejected**: injection/hooks, Trusted Mode/anti-cheat conflict, explicit task exclusion | — | — | — | — | Never implement for this sidecar |

Critique of baseline:

- **Right baseline for this slice.** Low-rate (1–2 fps) state snapshots do not
  need a video pipeline; OBS display capture avoids game injection, matches the
  user's normal OBS setup, gives a stable local WebSocket API with
  authentication, and lets the sidecar stay free of GPL linking and platform
  capture code. `GetSourceScreenshot` + local atomic writes plus explicit
  midpoint/skew metadata is honest and sufficient for GSI cross-checking/OCR
  seed frames.
- **Main weaknesses:** OBS must be installed/pinned by the user
  (version/portable-config requirement), no official headless mode (desktop
  session required on Windows; Xvfb/portal caveats on Linux), OBS monitor
  capture has a larger CPU footprint than a targeted WGC window capture, and
  capture/encode latency adds tens of ms of timestamp uncertainty. GSI
  `buffer`/`throttle` lag means "few ms" alignment is not physically enforceable
  purely from sidecar timestamps; exposing `deltaMs`/tolerance is the right
  contract.
- **Next step recommendation:** keep OBS display capture + WebSocket
  `GetSourceScreenshot` as the default clean provider, complete the real
  Windows + CS2 validation checklist (including portable OBS config, monitor
  selection, exclusive-fullscreen behavior, VAC/Trusted Mode observation), and
  keep the `CaptureProvider` seam so a native WGC/xcap provider can be added
  later if OBS startup/CPU/headless limitations block routine use. Do not add
  Game Capture, HLAE, injection or in-OBS plugin code.
- **Decisions needing user input:** (1) preferred Windows OBS packaging/path
  (portable ZIP under data dir vs user-managed dedicated OBS existing mode);
  (2) default frame format/quality/width and `maxFrames` (JPEG lightweight vs
  PNG for OCR); (3) whether CS2 runs fullscreen-exclusive or borderless (affects
  display capture and monitor selection); (4) whether to invest in a native
  WGC/xcap provider after Windows validation. Defaults are configurable over
  `capture.configure` and can be changed without breaking storage/protocol.
