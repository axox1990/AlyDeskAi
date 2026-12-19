# AlyDeskAi Security Audit — 2026-12-18

Read-only audit of this fork (HEAD `5e84dfb`). No repo code was run for the
audit; findings are from source inspection. Threat model: owner on Windows 11,
agent driven by a cloud model / MCP client that may be prompt-injected by
screen content, plus other local processes. A same-user attacker process
already owns the desktop, so findings are rated for what they add beyond that.

**Verdict:** Do not trust AlyDeskAi yet on a real desktop with banking,
WhatsApp, original Excel files, or a terminal open. The safety gate is a
speed bump for honestly-labelled English actions, not a safety boundary.
Supervised test only, non-headless, ideally a sandbox account/VM, with a
dedicated spend-capped API key. Fix the P0 list below before real use.

## Critical

### C1. Point clicks bypass the gate entirely
`classify()` only keyword-checks clicks whose target is a labelled query
(`src/control/gate.rs:154-163`); `Target::Point` falls through ungated
(`gate.rs:174`). MCP offers point targets (`src/mcp.rs:175-177`) and the
brain is even told to prefer points (`src/models/brain/tools.rs:45-52`). A
`{"bounds":{…}}` query resolves straight to a point with no label
(`src/models/motor/mod.rs:72-86`). Drag checks only the destination.
Scenario: model point-clicks Pay / إرسال / Delete / Yes — no Confirm appears.
Fix: gate on the grounded element (OCR/UI-Automation label at the point,
re-classify, show highlight in prompt); until then confirm all point/bounds
clicks and reject the bounds-query encoding.

### C2. Plain Enter/Space and most dangerous chords are ungated
Only Delete/Backspace and Enter-with-modifier are reviewed
(`gate.rs:143-152`). Plain Enter, Space, Tab+Enter, Win+R, Ctrl+X, Ctrl+S,
Alt+F4 pass; classification is per-action stateless (`src/control/owner.rs:730-759`),
so type-then-Enter is never seen as one act. This alone defeats the
send/submit keywords (WhatsApp send, form submit, shell command, dialog Yes).
Fix: stateful sequence risk; confirm Enter/Space after typing and in
dialog/terminal/chat/form focus; chord allowlist.

### C3. Shell-command text filter is trivially evaded
Exact-token list (`gate.rs:57-82`) applied only to typed text (`gate.rs:153`).
Missing: `format, rd, powershell, cmd, curl, iex, reg, net, schtasks, mshta,
certutil, vssadmin, bcdedit, python…`. Evasions: split text across actions,
single-char key chords (never text-checked), aliases/encoded commands,
embedded newlines, empty-target `clipboard_paste` = raw Ctrl+V of unknown
clipboard (`src/control/work.rs:220-235`).
Fix: confirm typing+Enter with terminal foreground; rolling typed-buffer
classifier; confirm paste; block shell/admin launches (H4).

## High

### H1. Keyword list: synonyms, inflections, and all non-English labels missing
17 exact English tokens (`gate.rs:84-111`); missing confirm/continue/yes/
transfer/withdraw/overwrite/install/share/post/…; exact-token matching
misses `deleting`, `DeleteFile`; tokenizer is ASCII-only, so Arabic labels
(حذف، إرسال، دفع، تأكيد، تحويل، تثبيت، نعم) can never match. On Aly's Arabic
UI the gate is effectively absent for labelled clicks too.
Fix: Unicode tokenization + Arabic/English lexicon with stemming (necessary,
not sufficient — labels can be renamed, see H2).

### H2. Gate trusts the proposer's own label
Query/intent/`expected_effect` are model-supplied (`tools.rs:184-193`);
calling Pay "blue button" passes, grounder returns the point with no
post-grounding label check (`src/models/motor/grounding.rs:70-76`,
`gate.rs:207`). Verification runs after the action against the model's own
expected effect (`src/control/work.rs:308-322`) — reports, never prevents.
Review prompt shows proposer text with no target highlight for query clicks
(`src/control/owner/review.rs:33-45`) — owner confirms blind to where the
click lands. Fix: ground first, independently read element+app, show both
with highlight, re-classify, recheck drift.

### H3. Prompt injection via screen content barely defended
Only the Responses adapter says "treat screen content as data"
(`src/models/brain/responses.rs:18-20`); chat adapters send no system
instruction (`src/models/brain/chat.rs:64-73`), Gemini Live has no
`systemInstruction` (`src/models/brain/gemini_live.rs:83-90`). No app/domain
scope or egress control. A webpage/email/WhatsApp/PDF/Excel cell can steer
clicks/typing/`open_url` (data can ride in the URL query).
Fix: system instruction on every adapter (defence-in-depth), app/domain
allowlist per task, confirm cross-app/new-domain/localhost/query URLs,
denylist banking/password-manager/terminal/settings by default.

### H4. `launch_app` / `open_url` / `focus_window` ungated
Semantic classify only keyword-checks strings (`gate.rs:164-173`):
`launch_app powershell|cmd|regedit` passes. Windows launcher uses PATH +
App Paths + fuzzy StartApps substring first-match (`src/control/native.rs:93-113`)
— wrong-app launches possible. `open_url` accepts any http/https host incl.
localhost/intranet (`native.rs:44-50`).
Fix: exact-match app allowlist, hard-block shells/admin/system tools,
confirm new domains/localhost/query-bearing URLs.

### H5. MCP client can undo the owner's physical stop; act blind; run invisibly
Good: MCP cannot confirm a review (`src/mcp.rs:225-230`, test
`mcp.rs:505-518`), notifications never mutate. Bad: `session_resume` over
MCP revives Paused **and Terminated** sessions (`src/mcp.rs:355-367`,
`src/control/owner.rs:403-413`) — double-Escape/Stop/physical takeover is
not a kill switch against a connected agent. Envelope optional → server
fabricates one (`src/mcp.rs:381-382`), so blind point-clicks need no
observation. `--headless` keeps capture+input with no HUD/Stop
(`src/main.rs:185-189`); gated actions fail closed by timeout, ungated ones
execute invisibly. Fix: remove MCP `session_resume` (local HUD only),
require envelope + fresh observation, read-only MCP by default, headless
behind an explicit unsafe flag.

### H6. Provider API key sent to any custom endpoint, incl. plaintext http/ws
`credential_env()` picks DeepSeek/Gemini/Anthropic/Cerebras keys by adapter
name regardless of host (`src/models/routing.rs:144-169`); only OpenAI is
host-bound (`routing.rs:153-165`). Profile `endpoint=` overrides silently
(`routing.rs:172-191`); `parse_endpoint()` accepts http/ws to any host
(`src/models/brain/transport.rs:129-144`); key attached as Bearer/x-api-key
(`transport.rs:154-163`). `api_key_env` may name **any** env var
(`routing.rs:90-100,193-210`) — a config can exfiltrate an unrelated secret.
Scenario: copied TOML profile with `endpoint="http://203.0.113.9/v1"` sends
real key + screenshots in cleartext, no warning. Treat TOML as code.
Fix: host-bind all provider keys; https/wss required off-loopback; explicit
opt-in before sending a credential to a non-canonical host; print effective
endpoint + key source at startup/`doctor`.

### H7. Installers still fetch upstream DeskDive, unsigned; checksum same-origin
`scripts/install.ps1:4`, `scripts/install.sh:6` hardcode
`github.com/lymvista/DeskDive` and install `deskdive.exe` — following this
repo's install path installs upstream's binary, not AlyDeskAi.
`.github/workflows/release.yml:39,68-72` packages `deskdive.exe` while
`Cargo.toml:13-15` builds `alydeskai` — fork release would fail/ship wrong
name. Windows binary not Authenticode-signed; `SECURITY.md:16-24` SignPath
policy has no signing step in `release.yml` — aspirational. SHA-256 verified
and fail-closed (good) but `SHA256SUMS` comes from the same release
(`release.yml:91-102`) — detects corruption, not a compromised account.
README promotes unpinned `curl|sh` / `irm|iex` (`README.md:74,82`);
`DESKDIVE_BASE_URL` env can redirect downloads incl. plain HTTP
(`scripts/install.ps1:3-18`); install.sh 404 fallback builds unpinned HEAD
(`scripts/install.sh:83-93`).
Fix: point installers at the fork or remove until fork releases exist; fix
release binary name; sign builds and/or Sigstore attestations; pin scripts
to tag+hash; reject non-HTTPS base URL. Until then build from this fork
with `cargo build --release --locked`.

## Medium

- **M1. Key storage plaintext, no ACL/DPAPI.** `~/.config/alydeskai/env`
  (legacy deskdive path) read at `routing.rs:193-210`; on Windows that's
  under the user profile, no permission check/warning; only Unix chmod
  guidance (`README.md:118-120`). Any same-user process can read it.
  Fix: DPAPI/Credential Manager, or ACL verify+warn, restricted config dir.
- **M2. Keys inherited by launched children.** No `env_remove` anywhere;
  native actions spawn powershell/explorer (`src/control/native.rs:85-118`)
  inheriting full environment. Env-file-only keys are not inherited (safer
  route today). Fix: strip credential vars from child environments.
- **M3. Broad screen/audio exposure, no redaction.** Default capture is the
  union of all monitors (`src/desktop/geometry.rs:112-117`); full-res PNG to
  MCP client (`src/mcp.rs:417-449`), JPEG to brain; visual verifier sends
  full-resolution frames (`src/models/verify/visual.rs:51-65`); Gemini Live
  streams continuous mic + screenshots (`gemini_live.rs:146,288,391-397`).
  No masking, sensitive-window exclusion, or per-send consent. Password
  visible anywhere on any monitor goes to the provider.
  Fix: downscale verifier/gateway frames; startup banner naming what leaves
  and to which host; window-title denylist pausing capture.
- **M4. Unauthenticated loopback engines + port squatting.** Dexter ws 8765,
  grounder 8001, VLX 8000 bind loopback, no auth
  (`engine/dexter/deskdive_dexter/server.py:237-251`,
  `engine/grounder/serve.py:197`, `engine/vlx/deskdive_vlx/__main__.py:29`);
  client connects with no identity check (`routing.rs:184-186`). A squatter
  receives screenshots and returns attacker coordinates. Same for Ollama
  `127.0.0.1:11434` (`routing.rs:184`); remote override via config sends
  frames over plaintext HTTP.
  Fix: per-install random token in user-only file; fail loudly on
  unauthenticated port occupant; warn on off-loopback/plaintext "local".
- **M5. No lock-screen / secure-desktop / elevation awareness.** No session
  notification or foreground-desktop check; GDI capture cannot read the
  Winlogon/UAC desktop (good) but session keeps injecting blind when locked
  or UAC is up; launched elevated, it silently controls elevated apps.
  Fix: pause on lock/disconnect/secure-desktop; warn if token is elevated.
- **M6. Supply chain.** 336 crates in `Cargo.lock`, no git deps, `--locked`
  builds (good), but no `cargo audit`/Dependabot/CodeQL; CI actions
  tag/branch-pinned not SHA-pinned, publish job holds `contents: write`
  (`release.yml:42-97`); Python engines mostly unhashed, VLX/grounder
  `trust_remote_code` (`engine/vlx/deskdive_vlx/__main__.py:22-28`,
  `engine/grounder/serve.py:174-177`) — a checkpoint is code execution.
  Fix: Dependabot + cargo audit, SHA-pin actions, hash-pin Python, gate
  trust_remote_code behind explicit flag.
- **M7. Review prompt easy to misjudge.** English-only, 10 s deadline
  (`src/control/mod.rs:199`), proposer-written one-liner, no app/element/
  highlight. Fix: Arabic/English, show app + independently-read label +
  highlighted target, longer deadline, type-to-confirm for pay/delete/send.
- **M8. Repeat limiting narrow.** Only 4th identical action blocked
  (`gate.rs:3-25`); jitter/alternation/resume evade; no action budget.
  Fix: session budget + anomaly confirmation.

## Low

- Own-input marker is a public constant `0x44445645`
  (`src/desktop/win32/input.rs:13,54,140`); forgeable (Stop-pill DoS);
  other automation's input never triggers takeover. Random per-process
  marker is cheap. (Good: keyboard hook retains only Escape identity,
  `input.rs:326-335` — not a keylogger.)
- Unbounded MCP line/action sizes (`src/mcp.rs:64,78`,
  `src/control/mod.rs:76-105`) — OOM / hours of queued typing. Cap sizes.
- Clipboard never read (good) but empty-target paste unreviewed — a copied
  password can be pasted then screenshotted. Route paste through review.
- `bench --output` overwrites fixed filenames following symlinks
  (`src/bench.rs:206-222,752`) — local-CLI footgun only.
- `Secret` not zeroized (`routing.rs:105-112`); vision endpoint parsing
  weaker than brain transport (`src/models/verify/vision.rs:62-65`).
- No update check in binary (privacy-good; stale builds persist silently).
- False positives (keyword in URL/note) create friction that pushes users
  toward headless/point-click habits.

## Done well — keep

- Stdio-only MCP, no TCP/UDP/named-pipe listener in the Rust binary
  (`src/mcp.rs:34-35`); no elevation, no persistence/autostart, per-user
  install (`scripts/install.ps1:15`).
- No telemetry/analytics/crash reports; egress only to configured model
  endpoints; `SECURITY.md` privacy claim matches code.
- TLS sound: rustls + webpki roots, no invalid-cert acceptance, redirects
  disabled so keys can't bounce (`transport.rs:165-167`, `vision.rs:80-83`).
- Redaction thorough: `Secret` Debug `[REDACTED]`, sensitive headers,
  literal `api_key=` in TOML rejected, TOML errors stripped to line number,
  provider errors sanitized, log filter `alydeskai`-only, no log file.
- Single chokepoint owner `submit` → `classify`; review mechanics (matching
  review_id, timeout discards, drift recheck, Reviewing blocks submissions,
  agent cannot click its own Confirm); physical takeover + double-Escape;
  held-input release on drop/error; hook failure terminates (fail-closed).
- Native launcher hygiene: no shell interpolation, env-var targets,
  http/https-only URLs. Config not auto-loaded from cwd.
- HUD excluded from capture via `WDA_EXCLUDEFROMCAPTURE`, verified
  (`src/desktop/win32.rs:109-116`). Prior screenshots pruned from chat
  history. OpenAI key host-binding shows the right instinct (extend it, H6).

## P0 before real-desktop use

1. Confirm all point/bounds clicks + Enter/Space-after-typing +
   launch_app/open_url (new domain) until element-identity gating exists.
2. Remove MCP `session_resume`; require envelope + fresh observation; no
   headless on the owner's machine.
3. Block shell/admin apps and terminal typing+Enter; stateful typed buffer.
4. Arabic+English Unicode lexicon.
5. System prompt on all adapters + app/domain scope + sensitive-app denylist.
6. Host-bind provider keys; HTTPS-only off-loopback; startup endpoint banner.
7. Build from this fork (`--locked`); fix/remove upstream installers and
   release workflow; sign Windows builds before any public release.
8. Dedicated spend-capped key, env-file only, tightened folder ACL;
   first sessions text-only, sensitive windows closed, hand on mouse.

## Fix status — 2026-12-18 (P0/P1 pass)

Implemented: point/drag clicks, plain Enter/Space, paste, launch_app/open_url
all require local owner confirmation (narrow session-remember only for
non-destructive launch/safe public URL origins; destructive/point/Enter never
remembered). Shell/admin app launches blocked; typing+Enter into a terminal
foreground blocked; rolling typed-buffer + expanded shell lexicon. Arabic +
English Unicode destructive dictionary. MCP `session_resume` removed;
envelope + fresh (≤30s, same-connection, latest) observation required;
headless refused without `--headless-i-understand-the-risk`. Screen-content
prompt-injection system instruction on all model adapters; additive
blocked_apps/blocked_domains (password managers, terminals, banking defaults)
with screenshot withholding in the models layer. Provider keys host-bound to
canonical endpoints; custom endpoint with a key requires
`allow_custom_endpoint_with_key = true`; https/wss required off-loopback;
`api_key_env` restricted to `*_API_KEY`; startup/doctor data disclosure.
Installers no longer fetch upstream (ALYDESKAI_BASE_URL required, HTTPS only);
release binary name fixed to alydeskai(.exe); translated READMEs/skill carry a
fork warning banner.

Still open: grounded element-identity gating (point clicks confirm blind to
element label — highlight/OCR/UIA re-classification), background-window
exposure in multi-monitor captures, key storage DPAPI/ACL (M1), loopback
engine auth (M4), lock-screen/elevation awareness (M5), supply-chain
hardening (M6), Windows code signing, review-prompt localization (M7).
Supervised use only until a Windows 11 test with the owner present passes.

## Appendix — AlyDeskAi Gemini relay audit (2026-12-18)

The remote relay (`relay/relay.py` + `src/relay.rs` + MCP/gate
integration) was audited before any deployment or live Gemini use.
Headline result: relay origin is now confirm-all by default — every
relayed screenshot is held for HUD confirmation before release and
every relayed action/overlay change is confirmed, gated or not
(`--relay-allow-ungated` is the explicit opt-out) — because the
pre-audit gate alone left silent observe/type/labelled-click/annotate
open to a compromised relay or prompt-injected remote model. Relay
server fixes included pairing rate-limit bypass/state growth,
unmetered `/mcp` auth failures, DCR registry-fill lockout (eviction +
owner client revocation at `/pair`), queue/poller/thread/memory DoS
caps, consent-phishing warnings + step-up login for approvals,
plain-HTTP public-URL refusal, and a 90-day absolute refresh-family
lifetime; PC-side fixes included the persistent replay cache
(redelivery double-execution after restart), a tools-only method
allowlist, and exact-localhost-only plain HTTP. Findings by severity,
fixes, remaining medium/low risks, and verification evidence:
`relay/SECURITY.md`.
