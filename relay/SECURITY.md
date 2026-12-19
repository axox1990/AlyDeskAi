# AlyDeskAi Relay — security audit (2026-12-18)

Scope: `relay/relay.py` (OAuth 2.1 + DCR + pairing + command queue),
`src/relay.rs` (PC client), and the integration with `src/mcp.rs` and the
control-owner safety gate (`src/control/`). Audited before any deployment
or live Gemini use, at the owner's request. Critical/high findings were
fixed in code with tests; medium/low items that remain are listed honestly
at the end. Nothing here has been deployed.

## Key question: confirm observe + every act in relay mode?

**Yes — implemented as the default.** Before this audit, relayed commands
went through the same gate as a local MCP client: destructive actions
(point clicks, Enter/Space, launch/open_url, paste, shell-like typing)
were confirmed, but a relay compromise or a prompt-injected Gemini could
still, with no owner confirmation at all:

- `desktop_observe` repeatedly — silent screen exfiltration (1280×800
  clamp limits resolution, not content);
- type benign-looking text into the focused app, navigate with Tab/arrows,
  click *labelled* benign controls (Save, Search, Inbox…), scroll, move,
  drag between labelled targets, focus windows;
- `overlay_annotate` — draw misleading labels/prompts on the owner's
  screen (social-engineering surface);
- reuse a session-remembered `launch_app`/`open_url` approval;
- `session_stop` (fail-safe, but a denial of service until local resume).

Individually benign steps compose into real harm, and the relay is a
network-facing component holding plaintext screenshots — its compromise
must not equal silent desktop control. So relay origin is now a distinct
MCP policy (`McpOrigin::RemoteConfirmAll`, `src/mcp.rs`):

- `desktop_observe`: captured locally, **held**, prompt names the
  foreground app ("Remote: share screenshot of …?"); the frame is
  released only on HUD confirmation, discarded on deny/expiry/stop.
- Every `desktop_act` and `overlay_annotate` is held for HUD
  confirmation with a descriptive summary (move/scroll/label/overlay
  summaries were added so confirmation is never blind), prefixed
  "Remote:". Remembered approvals never downgrade a remote review, and
  a remote approval is never remembered.
- `tools/list`, `session_status`, `session_stop` stay unconfirmed
  (discovery, read-only state, fail-safe halt). E2E `tools/list` /
  `session_status` are unaffected (verified).
- Remote reviews expire after 20 s by refusing just that request and
  restoring the prior state — an unconfirmed remote prompt no longer
  pauses the whole session (previously one gated act while the owner
  was away bricked remote control until a local HUD resume).
- Opt-out: `alydeskai relay --relay-allow-ungated` restores local-MCP
  behaviour (gate-only confirmation, unconfirmed screenshots) with a
  loud startup warning. That is the mode for controlling the PC while
  away from it; it accepts the blast radius above.
- Headless relay + confirm-all cannot confirm anything (no HUD): the
  binary warns at startup and only list/status/stop work. Headless +
  `--relay-allow-ungated` is invisible remote control — both explicit
  acknowledgements are required, and it should be treated as such.

Usability cost, stated plainly: with the default, the owner must be at
the PC and click Confirm for each screenshot and each action (the act
returns a `reviewing` result immediately; after confirming, re-observe
to see the outcome). That is the price of the relay not being a silent
backdoor; `--relay-allow-ungated` is the deliberate trade the other way.

## Findings fixed (critical/high)

### Relay server (`relay.py`)

1. **Pairing-start rate-limit bypass + unbounded persisted state.**
   The limit was keyed `ip:device_id`; rotating `device_id` bypassed it,
   and every attempt persisted a pairing (state-file rewrite + fsync).
   Fixed: limit by IP alone, checked before reading the body, plus a
   cap of 20 pending pairings.
2. **Unauthenticated `/mcp` auth failures were unmetered** and each wrote
   an audit line — disk-fill/CPU DoS. Fixed: per-IP limit before auth.
3. **DCR registry-fill lockout.** Unauthenticated registration could fill
   all 50 client slots permanently, locking out the real Gemini client,
   with no owner UI to recover. Fixed: never-authorized registrations
   older than 1 h are evicted when the registry is full; authorized
   clients are listed at `/pair` with a Revoke button that deletes the
   client and all its codes/access/refresh tokens immediately (also the
   kill switch for a compromised token). Access-token validation now
   also requires the client to still exist.
4. **Queue/thread/memory DoS.** Unbounded pending commands, unbounded
   concurrent long-polls per device, no socket timeout (slowloris held
   threads forever), listen backlog of 5, and a rate-limiter key map
   that grew with attacker-rotated keys. Fixed: 32 pending commands
   (503 beyond), 4 pollers/device, socket timeout sized above the
   longest legitimate wait, backlog 128, rate-limiter key cap with
   expiry sweep and fail-closed new keys.
5. **Consent phishing via DCR.** Client name is self-declared ("Gemini")
   and only the redirect host was shown. Fixed: consent page warns the
   name is unverified and shows the full redirect URI;
   `redirect_uri` validation rejects userinfo
   (`https://gemini.example@evil.example`), whitespace/control/backslash
   smuggling. Approving consent or pairing now requires a password login
   within the last 15 minutes (step-up), so a stolen/unattended 12 h
   session cannot silently grant access.
6. **Plain-HTTP public URL accepted.** `ALYDESKAI_RELAY_PUBLIC_URL=http://…`
   would have put tokens/codes/screenshots on the wire in clear. Fixed:
   startup refuses non-HTTPS public URLs off loopback (and credential/
   query/fragment URLs); HSTS is sent when served over HTTPS.
7. **Refresh tokens lived forever by rotation** (30-day token, endlessly
   renewed). Fixed: 90-day absolute family lifetime; expiry revokes the
   family and forces re-authorization. Rotation-reuse family revocation
   was already present.
8. Smaller hardening in the same pass: device-secret minimum raised
   24→32 chars; owner password minimum 12 chars (`hash-password` and
   plain-env dev mode); `/authorize` POST rate-limited; DCR
   `grant_types`/`response_types` type-checked; tool-name length capped
   (audit-line size); pre-existing audit file chmod 0600.

### PC client + gate integration (`src/relay.rs`, `src/mcp.rs`, `src/control/`)

9. **Ungated remote observe/act/overlay** — see key question above.
10. **Redelivery double-execution after PC restart.** The relay
    redelivers an unanswered command after 5 s; the replay cache was
    in-memory, so a restarted PC (or a second instance sharing the
    identity) would execute it again. Fixed: replay cache persisted
    next to `relay.json` (`relay-replay.json`, 0600, atomic), reloaded
    before every command, nonce recorded *before* execution, fail-closed
    if it cannot be read/written.
11. **Method surface.** The PC accepted any JSON-RPC method from the
    relay; now only `tools/list`/`tools/call` are relayed (the relay
    answers `initialize`/`ping` itself), so a compromised relay cannot
    probe other MCP methods.
12. **`*.localhost` treated as loopback** for plain HTTP: browsers do,
    plain resolvers may not — the device secret could have gone to a
    DNS-answered non-loopback address. Fixed: exact `localhost` or
    loopback IP only.

Already sound before the audit (verified, unchanged): mandatory PKCE
S256 with code burned on failed verifier; exact-match redirect URIs, no
open redirect on unknown client/URI; auth codes single-use/5 min;
access tokens 1 h; all secrets stored as SHA-256 hashes, state file
atomic + 0600; CSRF on every owner form, `HttpOnly; Secure;
SameSite=Lax` session cookie, CSP/frame denial/no-store headers;
pairing code 8 chars from a 31-symbol alphabet (≈8.5×10¹¹) approved only
in an owner session, device secret ≥32 chars, 409 on identity conflict;
command nonce + expiry, respond exactly-once (replay → 409), only from
the paired device; observe clamped to 1280×800 on both relay and PC,
responses size-capped; audit log contains hashes/sizes/tool names only
(never secrets, arguments, screenshots — regression-tested); PC dials
out only, HTTPS except loopback, redirects refused, secret redacted
from logs/`Debug`, identity re-minted when the relay host changes;
no `session_resume` tool — a physical stop can only be undone at the
HUD, remote `session_stop` included (regression-tested); envelope
fencing (fresh observation on the same connection) applies to relayed
actions exactly as locally.

## Second review (2026-12-18, external line-by-line + verification)

An external reviewer (Gemini, via the owner) re-read `relay.py`,
`src/relay.rs`, `src/control/gate.rs` and
`src/control/owner/dialogue.rs` line by line. Every finding was
verified against the code before fixing; essentially all were real
(two sub-cases were already covered). Fixed, each with regression
tests:

**High**

1. **Pair-action step-up bypass**: an unknown `action` value on the
   owner pair form was treated as approval, so a stale session (no
   recent password login) could approve pairing. Now a strict
   allowlist (`approve`/`deny`/`revoke_device`/`revoke_client`);
   anything else is a 400 + audit event.
2. **`X-Forwarded-For` spoofing**: forwarded headers were honoured
   from any peer when `TRUST_PROXY=1`, letting a directly-connected
   attacker spoof its IP past every rate limit. Now only loopback or
   `ALYDESKAI_RELAY_TRUSTED_PROXIES` peers may supply them, the chain
   is walked right-to-left skipping trusted hops, and a malformed
   chain trusts nothing.
3. **`max_size: null` clamp bypass** (`src/relay.rs`): a missing,
   null or malformed observe size skipped the 1280×800 clamp. It is
   now forced to the cap.
4. **Terminal foreground not fail-closed** (`gate.rs`): Shift,
   punctuation, Ctrl+J/M, arrow-up and right/middle clicks could
   still reach a focused terminal. All keys/clicks into a sensitive
   foreground are now blocked; escape hatches to non-sensitive apps
   remain.
5. **Blocked-launch bypasses**: quoted/dotted/extension/argument and
   chained forms (`"node.exe" -e …`, `node.exe.`, `curl https://…`,
   `excel; node -e …`) evaded the launch blocklist. All now blocked.
6. **Sensitive windows in the gate**: banks and password managers
   (including Arabic بنك/مصرف) are hard-blocked for launch, focus,
   click and `open_url`, and for all input into a sensitive
   foreground; never rememberable. Caveat: the gate uses the default
   lists, not user-configured scope additions.
7. **HUD summary injection**: confirmation summaries always show
   intent + target (+ expected effect), and BiDi/zero-width/control
   characters are stripped, so a crafted label cannot disguise what
   is being approved.

**Medium**

- Relay: `pc_device` rate limit moved after authentication; revoking
  a device cancels its queued commands and delivery re-authenticates;
  `Host`/`X-Forwarded-Proto` poisoning closed by requiring
  `ALYDESKAI_RELAY_PUBLIC_URL` (non-loopback) off loopback/behind a
  proxy; PBKDF2 hashes validated with minimums (600k iterations,
  16+ byte salt, 32–64 byte key) and weak hashes refused at startup;
  owner sessions rotate on login, capped at 20, `__Host-` cookies,
  insecure cookies refused in real deployments; `/revoke` requires
  authentication as the token's own client; 128-thread cap, 10 s
  header deadline, header caps.
- PC client: replay-cache cross-process file lock (fail-closed);
  Windows `relay.json` owner-only protected DACL before the secret
  is written; TLS `https_only` + minimum TLS 1.2; device-secret
  minimum 32; device-id contract matched to the server; MCP response
  id must match the command id.
- Dialogue: stale-generation guard in `bind_turn`; voice-initiated
  instant `open_url` now goes through review (only owner-typed may
  skip); unwrap guards; `pending_feedback` capped at 64;
  `speech_event` state guard.

**Breaking changes for existing deployments** (none is live yet):
public URL required off loopback; `__Host-` cookies force one owner
re-login; `/revoke` needs client authentication; weak PBKDF2 hashes
refused (regenerate with `hash-password`); a non-loopback proxy must
be listed in `ALYDESKAI_RELAY_TRUSTED_PROXIES` (the shipped compose
file pins its Caddy subnet for this).

## Remaining risks (medium/low, not fixed)

- **The relay is trusted with plaintext in flight.** TLS ends at the
  reverse proxy; whoever controls the relay host/proxy sees screenshots
  and arguments and can inject commands. Confirm-all bounds injection
  to "owner must click", but a confirmed screenshot is visible to the
  relay, and prompt fatigue is a real attack (approve-without-reading).
  End-to-end encryption PC↔Gemini is not possible with a generic MCP
  connector. Deploy only on a host you control.
- **Prompt injection through screen content** can still steer Gemini
  into *proposing* harmful actions; the defence is the owner reading
  each confirmation summary. Point-click summaries show coordinates,
  not element identity (known gate limitation).
- **Availability attacks remain**: `session_stop` by an authorized (or
  relay-compromised) caller terminates the session until local resume;
  repeated remote prompts can nag the HUD (each expires in 20 s);
  connection floods are bounded per-IP but a distributed flood can
  still saturate a small VPS. Rate limits/queues are in-memory and
  reset on relay restart.
- **Multi-device confusion**: with several PCs paired, commands go to
  the most recently polling one; a token is not bound to a specific PC.
  Single-owner assumption; pair only PCs you mean to expose.
- **Revoking a PC does not revoke OAuth clients** (and vice versa) —
  revoke both at `/pair` when decommissioning. Revoking a PC now
  cancels its queued commands and re-checks pairing at delivery time,
  but a command already delivered *and confirmed* still executes.
- **Timing/oracle residue**: pairing-status and pair/start distinguish
  known vs unknown device ids (UUIDs are unguessable; existence leaks
  only to someone who already has the id). Login runs the password
  check even for a wrong username.
- **Audit log** has no rotation, fsync, or tamper-evidence; a relay-host
  compromise can rewrite it. Rotate it with logrotate; treat it as
  operational evidence, not proof.
- **State file** is rewritten (fsync) on every token/pairing change;
  fine at personal scale, a wear/latency ceiling beyond it. Backups of
  it contain only hashes, but restoring an old backup resurrects
  revoked tokens/devices from that point in time.
- **Windows ACLs**: `relay.json` gets an owner-only protected DACL
  before the secret is written (tightened again on load); the replay
  cache relies on the user-profile ACL. No DPAPI yet — same known
  limitation as provider keys, SECURITY-AUDIT.md M1. The Windows ACL
  path is compile-checked for the Windows target but has not yet run
  on a real Windows machine.
- **Proxy trust**: forwarded headers are honoured only from a loopback
  peer or an IP/CIDR in `ALYDESKAI_RELAY_TRUSTED_PROXIES`, and the
  `X-Forwarded-For` chain is walked right-to-left skipping trusted
  hops — but listing an over-broad range (e.g. a whole LAN) re-opens
  IP spoofing for anything inside it. List exactly your proxy.
  `ALYDESKAI_RELAY_PUBLIC_URL` is now required off loopback, so discovery
  URLs are never `Host`-derived in a real deployment.
- **HTTP parsing** is Python stdlib behind your proxy; chunked request
  bodies are refused, but request-smuggling defence ultimately depends
  on the proxy normalizing requests.
- **Clock skew** between relay and PC affects command expiry (5 s grace
  on the PC); keep both NTP-synced.
- Live Gemini Custom-connector behaviour (DCR support, redirect URI,
  token lifetimes it tolerates) is still unverified — first real
  connection is a test, with confirm-all on.

## Verification

- `relay/tests`: 26 tests pass (18 pre-existing + 8 new: redirect-uri
  smuggling, client revocation kills tokens, step-up, refresh family
  expiry, DCR eviction, queue cap, rate-limiter key cap, public-URL
  HTTPS refusal).
- `cargo test --lib relay::`: 18 pass (incl. persistent replay across
  restart/second instance, method allowlist).
- `cargo test --test mcp_suite`: 12 pass, incl. new remote confirm-all
  (observe held until confirm; ungated scroll held; list/status free)
  and held-observe discarded by `session_stop` with no resume.
- Full `cargo test`: all suites pass except one pre-existing
  environment-dependent DNS test in `models_brain_suite`
  (`gemini_live_reports_dns_failure_without_private_details` — sandbox
  resolver answers differently; unrelated to relay changes).
- Local E2E (`/tmp/alydeskai-relay-e2e.py`, real binary + relay.py +
  simulated Gemini, headless ack): PASS — pairing, DCR+PKCE,
  `tools/list`, `session_status`, unknown-tool error, restart reusing
  identity, no secret in logs/state.
