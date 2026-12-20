# Skydive implementations review (2026-12-20)

Aly asked to review open-source "Skydive" (OpenAI Skydive alternatives) for
Windows and reprogram AlyDeskAi on the best of them, preserving Aly's
features: Arabic floating bubble GUI, staged installer + API-key setup,
safety model (local direct execution, two exceptions, remote confirm-all),
session memory, Excel Go To navigation fix, and official logo branding.
AlyDeskAi remains a fork of DeskDive by lymvista — thank you to the original
author; that credit stays regardless of patterns adopted below.

## Candidates reviewed

| Project | License | Stack | Windows state | What is worth adopting |
| --- | --- | --- | --- | --- |
| DollarAkshay/Windows-Skydive | MIT | Rust + Tauri, MCP over HTTP | Windows-first, portable exe, tray app | Accessibility (UIA) named-control targeting without coordinates; activity toasts/logs; Esc stop; bundled accessibility runtime |
| Mars-CRM-Agent/OpenSkydive | MIT | JS + Rust UIA helper | macOS available, Windows 11 preview | observe/act MCP split; background (non-foreground) operation |
| Valen-Team/open-skydive | Apache-2.0 | JS, cross-platform | Windows installer v0.6.2 | Voice/text steering, local ASR/OCR, click approval UX |
| ThinkFlowLab/openSkydive | Apache-2.0 | Python | macOS/Windows/Linux | Model-agnostic MCP surface |
| PansaLegrand/open-source-skydive | Apache-2.0 | Rust | Early prototype | Benchmark-first evaluation approach |

No code was copied from any of them in this step; patterns only, with
attribution here. Any future code reuse must keep the source license notice.

## Verdict

No candidate is a better *base* than the current DeskDive fork: AlyDeskAi
already executes locally in front of Aly (bubble, voice, installer, safety
gate, session memory), while the Skydive projects are mostly MCP servers
driven by an external agent, several with Windows still in preview. A full
reprogram onto one of them would discard working, live-tested features.

The valuable pattern is **UI Automation named-control targeting**
(Windows-Skydive / OpenSkydive): find a control by name/role and invoke it
deterministically instead of estimating coordinates from a screenshot, then
verify the result. That is the same direction as the Excel F5 Go To fix,
generalized to all apps.

## Staged plan

1. **Done:** deterministic targeting guidance + post-action verification in
   the brain prompt (Excel named cells via F5/Name Box, named buttons,
   shortcuts, Ctrl+F, address bars; coordinates last; verify before
   claiming success; ignore garbled voice).
2. **Next:** Windows UIA helper module (`src/desktop/win32/uia.rs`) using
   `windows-sys` UI Automation: enumerate the foreground window's controls
   (name, role, bounding rect, patterns), expose `find_control` /
   `invoke_control` / `set_value` to the brain as structured tools, falling
   back to coordinates when UIA finds nothing. Must be live-tested by Aly
   in Excel and one other app before it is trusted.
3. **Then:** activity log/toast parity (what was done, result, duration)
   inside the bubble panel, without typed-text leakage.
4. **Later:** evaluate observe/act MCP split for the phone relay, keeping
   remote confirm-all and deliberate-stop-final unchanged.

## Upstream DeskDive note

Upstream DeskDive has also moved (v0.4.x, 36 commits past our base,
including Windows focus fixes). A trial merge produced 68 conflicts
(upstream restructured into `src/config/`, TUI, site), so it is not merged
blindly; valuable Windows fixes will be ported individually with tests,
or the fork rebased as a dedicated, separately verified effort.
