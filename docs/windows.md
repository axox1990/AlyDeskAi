# Windows Setup

AlyDeskAi's primary target is Windows 11 (x86_64). It is a single console
binary (`alydeskai.exe`); there is no installer wizard and no background
service, autostart, or administrator requirement.

## Install

No published AlyDeskAi releases exist yet, so build from source or use a
release archive you trust:

```powershell
git clone https://github.com/axox1990/AlyDeskAi.git
cd AlyDeskAi
cargo build --release --locked
.\target\release\alydeskai.exe doctor
```

Once releases exist, `scripts/install.ps1` installs from a AlyDeskAi release
base URL with SHA256 verification (it refuses plaintext HTTP and never
fetches the upstream DeskDive binary):

```powershell
$env:ALYDESKAI_BASE_URL = 'https://github.com/axox1990/AlyDeskAi/releases/download/v0.1.0'
.\scripts\install.ps1
```

## First run

- **SmartScreen**: the binary is unsigned, so Windows may warn on first
  launch. Verify `SHA256SUMS` from the release, then choose
  "More info" → "Run anyway" only if the hash matches.
- **No admin needed**: run as your normal user. AlyDeskAi cannot (and
  should not) control windows running elevated; UAC prompts and the secure
  desktop are out of reach by design.
- **Doctor first**: `alydeskai doctor` checks capture, input injection,
  monitor geometry/DPI, HUD scale, blocked apps/domains, and prints a data
  disclosure (what leaves this machine and to which host) before any model
  sees a screenshot.
- **Model key**: enter it hidden, never paste it into chat or scripts:

  ```powershell
  $env:GEMINI_API_KEY = [System.Net.NetworkCredential]::new('', (Read-Host 'GEMINI_API_KEY' -AsSecureString)).Password
  .\alydeskai.exe run --text-only --prompt "Describe the active window."
  ```

  Or keep keys in `~/.config/alydeskai/env` with restricted ACLs. Keys are
  only sent to the provider's canonical host (or loopback) unless you
  explicitly allow a custom endpoint.

## Capture and input notes (Win32/GDI)

- Capture uses GDI (`BitBlt` into a reused DIB section) with in-place
  BGRA→RGBA conversion and unchanged-frame detection. DXGI Desktop
  Duplication is evaluated in `FORK-NOTES.md` but not shipped yet: it needs
  a supervised Windows 11 test bench (per-output duplication, multi-monitor
  compositing, overlay exclusion) before it can replace GDI safely.
- Multi-monitor and mixed-DPI setups are supported through virtual-desktop
  coordinates; `doctor` reports each monitor's geometry and scale. The HUD
  overlay is excluded from captures where the OS allows it.
- Input uses `SendInput` with a human-like minimum-jerk glide at 120 Hz,
  click dwell, and adaptive text batching. Windows 11 Notepad is detected
  and kept on the slower per-character path that it handles reliably.
- **Arabic text**: use the floating GUI (double-click the exe, or
  `alydeskai gui`) — replies render inside it with correct Arabic RTL/bidi
  shaping. Legacy PowerShell 5.1 / conhost lacks bidi shaping, so Arabic
  can render reversed there; that is a console limitation, not an encoding
  bug. The bubble expands on hover/click and collapses when the mouse
  leaves (click to pin it open); typed and voice commands, replies, and
  gate confirmations all appear in the panel. Voice needs
  `GEMINI_API_KEY` (see README); without it the panel says so and typing
  still works.

## Safety on Windows

- Every point click/drag, plain Enter/Space, paste, app launch, and URL open
  requires local owner confirmation in the HUD; destructive actions are
  never remembered.
- Terminals/shells (PowerShell, cmd, Windows Terminal, regedit, …),
  password managers, and banking are blocked by default: screenshots of a
  blocked foreground window are withheld and typing into terminals is
  refused.
- Normal use never interrupts work: typing, clicking anywhere (including
  in Excel), mouse movement and scrolling are all fine while a task runs.
  Only a deliberate stop does: the floating GUI/HUD Stop button or
  double-Escape (a single Escape cancels a pending confirmation). The
  panel always says why it paused. No MCP or relay client can undo a
  local stop/pause.
- Remote (relay) actions are confirm-all by default: each screenshot and
  action waits for your HUD confirmation naming the foreground app.

See `SECURITY-AUDIT.md` and `relay/SECURITY.md` for the full model and
known remaining limits (unsigned binary, no DPAPI key storage yet).
