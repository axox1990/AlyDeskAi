# Fork notes — Windows 11 speed & human-like input

Base: upstream DeskDive v0.3.0 (`64aa534`), MIT OR Apache-2.0, license
notices untouched. Safety gate (`src/control/gate.rs`) untouched.

## What changed and why

### Capture (`src/desktop/win32/gdi.rs`)
- The screen DC, memory DC, and DIB section are now **reused across
  captures** (thread-local cache keyed by capture size, rebuilt on
  geometry change) instead of allocated and destroyed per frame.
- BGRA→RGBA swap happens **in place in the DIB** before the single
  unavoidable copy into the owned image buffer.

### Frame encoding (`src/models/brain/media.rs`)
- **Unchanged-frame cache**: xxh3 hash of the raw frame + dimensions;
  an identical frame at the same model limit reuses the previous
  base64 JPEG instead of resize + RGB conversion + encode + base64.
  This is the common case while waiting for an app or verifying.
- JPEG quality 85 → **80** (visually equivalent for UI grounding,
  smaller payloads), output buffer pre-sized, direct RGB8 encode
  without an extra image conversion.
- Resize happens once, straight to the model limit. (The driver only
  resizes when a caller set an explicit `max_size`.)

### Pointer motion (`src/desktop/driver.rs`)
- Glide sampling **60 Hz → 120 Hz**, same total duration
  (90–220 ms by distance).
- Ease-out replaced with a **minimum-jerk S-curve**
  (10t³ − 15t⁴ + 6t⁵): zero velocity/acceleration at both ends, the
  profile human pointing follows.
- Slight **perpendicular bow** (≤18 px, ∝ distance) so paths arc like
  a hand instead of a ruler.
- **Click dwell**: 35 ms between press and release (human range;
  avoids same-millisecond down/up that some apps debounce away).

### Input injection (`src/desktop/win32/input.rs`, `win32.rs`)
- Virtual-desktop bounds **cached for 250 ms** during glides instead
  of `GetSystemMetrics` + DPI-context switch per motion sample;
  stale-cache coordinates trigger one refresh-and-retry.
- **Adaptive text batching**: 8 characters per `SendInput` with a
  10 ms inter-batch gap (~4× faster typing). Win11 Notepad — known to
  drop/repeat VK_PACKET bursts — keeps the proven 15 ms/char path,
  detected via the foreground window class.

## DXGI Desktop Duplication: evaluated, not shipped

DXGI would cut capture cost further and expose dirty rectangles, but
it is per-output (multi-monitor virtual desktop needs compositing
several duplications with rotation/scaling handling), interacts with
`WDA_EXCLUDEFROMCAPTURE` overlay exclusion differently than BitBlt,
and fails on secure desktop / some RDP sessions where GDI still
works. Shipping it without a Windows 11 test bench would risk
breaking capture entirely. The GDI reuse above captures most of the
per-frame overhead safely. DXGI is the right next step **with**
on-device testing: add `Win32_Graphics_Dxgi` + `Win32_Graphics_Direct3D11`
features, keep GDI as fallback.

## Honest limits

- Per-step latency is dominated by the **model round-trip**
  (hundreds of ms cloud). These changes shave local
  capture/encode/input overhead (roughly 30–80 ms → 10–20 ms/step);
  they cannot make a slow model react fast.
- A small local vision model (e.g. Gemma-class on an 8 GB GPU) is
  still impractical for grounding: slow *and* imprecise at clicking.
  Practical use needs a fast cloud vision model, which means screen
  frames leave the machine to that provider.
- Windows binary remains **unsigned** (SmartScreen "Run anyway").
- Safety gate is keyword-based, not a guarantee.

## Build & run on Windows 11

Prerequisites: Rust 1.89+ (`rustup`, MSVC toolchain) and Visual Studio
Build Tools (C++ workload).

```powershell
git clone <your-fork-url> alydeskai
cd alydeskai
cargo build --release --locked
.\target\release\alydeskai.exe --help
```

Configure a model profile in `alydeskai.toml` (see
`alydeskai.example.toml`): a cloud vision model for practical speed,
or Ollama on `127.0.0.1:11434` for fully local (slow) operation.
API keys are entered on the first-run setup screen (or ⚙ Settings in
the bubble) and stored in Windows Credential Manager; environment
variables and the legacy env files are still read, never the repo.
First run: local commands execute directly, irreversible actions
(delete/send/pay/shell/banks/password managers) pause for one-tap
Confirm, double-Escape stops the session, and remote/phone control
stays confirm-all.

## Rename to AlyDeskAi (2026-12-19)
- Project renamed **AlyDeskAi**: Cargo package, library and binary are now
  `alydeskai` (`alydeskai run/doctor/mcp/bench`). README title updated with
  top credit: based on DeskDive by lymvista
  (https://github.com/lymvista/DeskDive), with thanks; goal is a much
  higher level on Windows 11 — fast human-like mouse/keyboard, strong AI
  reaction. MIT/Apache licenses, NOTICE and original copyright untouched.
- Backward compatibility: `~/.config/alydeskai/env` is read first with
  legacy `~/.config/deskdive/env` fallback; `ALYDESKAI_SESSION` preferred
  with legacy `DESKDIVE_SESSION` accepted; remembered session writes to
  `~/.config/alydeskai/session`, legacy path still read. New
  `alydeskai.example.toml`; old example removed in favour of `alydeskai.example.toml`.
- Internal identifiers (X11 atoms, KWin desktop file, env vars passed to
  child processes, upstream links/assets) intentionally left unchanged
  where renaming would break compatibility or attribution.

## PC relay client mode (`alydeskai relay`, 2026-12-18)

- `alydeskai relay --url https://…` dials **out** to a relay over HTTPS
  only (plain HTTP refused except to localhost for development; redirects
  refused so the device secret cannot be bounced to another origin). No
  listening socket is opened on the PC.
- First run shows a prominent pairing code for the owner to approve;
  `device_id`/`device_secret`/`url` persist in
  `~/.config/alydeskai/relay.json` (0600 on Unix, atomic write; the secret
  is never logged). Re-running without `--url` reuses the persisted relay;
  pointing at a different host mints a fresh identity so the old secret is
  never sent to a new server.
- Relayed JSON-RPC commands are forwarded into the local MCP server
  over an in-process duplex pipe with a remote-origin policy
  (`mcp::McpOrigin::RemoteConfirmAll`, 2026-12-18 audit): every
  relayed screenshot is held until the owner confirms its release on
  the HUD, and every relayed action/overlay change is confirmed,
  gated or not; remembered approvals never downgrade a remote review.
  `tools/list`/`session_status`/`session_stop` stay unconfirmed.
  `--relay-allow-ungated` opts back into local-MCP behaviour with a
  loud warning. `--headless` alone is refused exactly as for `mcp`;
  headless + confirm-all can only list/status/stop (warned at startup).
  Full audit and remaining risks: `relay/SECURITY.md`.
- Integrated with `relay/relay.py` (the contract reference) on 2026-12-18:
  `POST /pc/pair/status` status enum, `pairing_code`/`already_paired`,
  single-command poll (`204` or `{command:{command_id,nonce,method,
  params,expires_at}}`, JSON-RPC request synthesized with
  `id=command_id`), `X-Device-Id` + `Authorization: Bearer` auth, and
  `result` XOR `error` respond payloads. Verified end-to-end on loopback
  with the real binary (headless ack, temp HOME): owner approval, OAuth
  DCR + PKCE as a simulated Gemini, `tools/list`, `tools/call
  session_status`, unknown-tool error, and a client restart reusing the
  persisted identity. That restart exposed a relay bug — a zombie
  long-poll from the dead client could steal a command — fixed by
  redelivering delivered-but-unanswered commands after 5 s (respond
  stays exactly-once). Not deployed; live Gemini connector untested.
- Client-side hardening: commands must carry a fresh `expires_at` and a
  never-seen nonce (replay cache persisted in `relay-replay.json` next
  to `relay.json`, so a restart or second instance cannot re-execute a
  redelivered command; replays get no response), only
  `tools/list`/`tools/call` are accepted from the relay, sizes are
  capped at every hop, `desktop_observe` is clamped to at most 1280×800
  (screenshot minimization, including when `max_size` is omitted),
  reconnect uses exponential backoff, and the stderr audit log records
  tool name + outcome only — never screenshot or text content.

## Arabic / RTL console output on Windows

- AlyDeskAi sets the Windows console input/output code pages to UTF-8
  (65001) at startup, so Arabic text is not mangled by a legacy OEM code
  page. This is a no-op on Linux/macOS and when no console is attached.
- **Remaining limitation:** code page ≠ rendering. Legacy conhost and
  Windows PowerShell 5.1 do not perform proper bidirectional reordering
  or Arabic letter shaping, so Arabic may still display reversed or with
  disconnected letters there even though the underlying bytes are correct
  UTF-8. Use **Windows Terminal** (with PowerShell 7) for correct RTL
  display. We deliberately do not apply visual-order reversal hacks: they
  corrupt copy/paste and any redirected log file. Pairing codes and audit
  lines are Latin/digits and are unaffected either way.

## Freeze + safety + installer (2026-12-19, owner-approved)
- Session memory/resumption and provider failover are frozen OFF behind
  `ALYDESKAI_ENABLE_SESSION_MEMORY` / `ALYDESKAI_ENABLE_PROVIDER_FAILOVER`
  until basic control is proven live (Excel A1=99). Diagnostics log and
  the Arabic floating GUI stay on, decoupled from the execution loop.
- Safety model: local owner commands execute directly; screen content
  is never an instruction; irreversible actions need one-tap
  confirmation even locally; remote/phone stays confirm-all; the
  owner's deliberate stop is final.
- First-run API-key setup screen (Gemini/NVIDIA/DeepSeek/OpenAI/custom,
  test-key before save, default + voice provider) reused from the
  bubble's ⚙ Settings; keys in Windows Credential Manager with one-time
  migration from the legacy env file.
- Per-user Inno Setup installer (`installer/alydeskai.iss`, no admin,
  default `%LOCALAPPDATA%\AlyDeskAi`); uninstall asks before removing
  keys/settings. Unsigned: SmartScreen will warn until code signing.
- GitHub repo renamed MusaDesk -> AlyDeskAi on 2026-12-19 with the
  owner's go-ahead; doc/installer/CLI URLs updated to the new repo
  (old URLs redirect automatically).
