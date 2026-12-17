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
git clone <your-fork-url> deskdive
cd deskdive
cargo build --release --locked
.\target\release\deskdive.exe --help
```

Configure a model profile in `deskdive.toml` (see
`deskdive.example.toml`): a cloud vision model for practical speed,
or Ollama on `127.0.0.1:11434` for fully local (slow) operation.
API keys go in environment variables or `~/.config/deskdive/env`,
never in the repo. First run: keep a hand on the mouse — moving it
takes control back instantly, double-Escape stops the session, and
destructive actions pause for an on-screen Confirm.

## Rename to MusaDesk (2026-12-18)
- Project renamed **MusaDesk**: Cargo package, library and binary are now
  `musadesk` (`musadesk run/doctor/mcp/bench`). README title updated with
  top credit: based on DeskDive by lymvista
  (https://github.com/lymvista/DeskDive), with thanks; goal is a much
  higher level on Windows 11 — fast human-like mouse/keyboard, strong AI
  reaction. MIT/Apache licenses, NOTICE and original copyright untouched.
- Backward compatibility: `~/.config/musadesk/env` is read first with
  legacy `~/.config/deskdive/env` fallback; `MUSADESK_SESSION` preferred
  with legacy `DESKDIVE_SESSION` accepted; remembered session writes to
  `~/.config/musadesk/session`, legacy path still read. New
  `musadesk.example.toml`; old `deskdive.example.toml` kept.
- Internal identifiers (X11 atoms, KWin desktop file, env vars passed to
  child processes, upstream links/assets) intentionally left unchanged
  where renaming would break compatibility or attribution.
