# AlyDeskAi Relay — remote MCP for a PC behind NAT

A dependency-free Python 3.12 (stdlib only) relay that lets a remote MCP
client which only speaks **Streamable HTTP + OAuth 2.1** — e.g. a Gemini
Custom connector — drive a AlyDeskAi PC that cannot accept inbound
connections. The PC polls the relay outbound over HTTPS; no port is opened
on the PC or the home router.

```
Gemini ──HTTPS──▶ relay (public host) ◀──HTTPS long-poll── AlyDeskAi PC
        OAuth 2.1 + POST /mcp            /pc/poll, /pc/respond
```

The relay answers MCP `initialize`/`ping` itself and forwards only
`tools/list` and `tools/call` to the paired PC. The PC-side agent owns the
local MCP session (including AlyDeskAi's observe-envelope fencing); the
relay never fabricates envelopes or tool results.

> ⚠️ This component has **not been deployed or tested against a live
> Gemini connector yet**. It has had a pre-deployment security audit
> (2026-12-18, see [SECURITY.md](SECURITY.md)): by default the PC asks
> the owner to confirm **every** relayed screenshot and action on its
> HUD, so a compromised relay or prompt-injected model cannot observe
> or act silently. `alydeskai relay --relay-allow-ungated` opts out of
> that (gate-only confirmation) for controlling the PC while away. The PC-side poller is implemented in AlyDeskAi
> (`alydeskai relay`, `src/relay.rs`) and the pair was verified end-to-end
> locally on loopback (owner approval, OAuth DCR + PKCE as a simulated
> Gemini, `tools/list` and `tools/call session_status` through the relay
> to the real client, including a client restart). Re-check Gemini's
> current connector requirements before relying on it.

## What it implements

- **MCP**: `POST /mcp` (Streamable HTTP, stateless — no SSE stream;
  `GET /mcp` returns 405). JSON-RPC `initialize`, `ping`, `tools/list`,
  `tools/call`; notifications get `202`. Protocol versions
  2024-11-05 / 2025-03-26 / 2025-06-18 / 2025-11-25 are echoed.
- **OAuth 2.1**: authorization-code flow with **mandatory PKCE S256**,
  dynamic client registration (`POST /register`), discovery at
  `/.well-known/oauth-authorization-server` and
  `/.well-known/oauth-protected-resource` (+ `/mcp` variant), owner
  login + consent page, access tokens valid **1 hour**, **rotating
  refresh tokens** (reuse of an old one revokes the whole token family),
  `POST /revoke` (RFC 7009; the caller must authenticate as the
  client that owns the token — unauthenticated or cross-client
  revocation is refused).
- **Pairing**: PC calls `POST /pc/pair/start` with a `device_id` +
  high-entropy `device_secret` and shows the returned short code
  (`XXXX-XXXX`, 10 min). The owner logs in and approves it at `/pair`.
  The PC polls `POST /pc/pair/status`, then long-polls `GET /pc/poll`
  and answers with `POST /pc/respond`.
- **Command safety**: each queued command has a random nonce and an
  expiry; a response is accepted exactly once, only from the paired
  device, only before expiry (replay → 409). Commands and screenshots
  live in memory only — never written to disk.
- **Screenshot minimisation**: forwarded `desktop_observe` calls are
  clamped to at most **1280×800** (a missing `max_size` is forced to the
  cap, never full resolution), and PC responses are size-capped
  (4 MiB serialized; oversized answers fail the call with an error
  instead of timing out).
- **Hardening**: tokens/client secrets/device secrets/auth codes/session
  ids stored only as SHA-256 hashes; state in one JSON file with atomic
  writes (temp + fsync + rename, mode 0600) under a lock; constant-time
  secret comparisons; per-IP / per-token / per-device rate limits; body
  size caps; security headers (CSP, nosniff, frame denial, no-store,
  HSTS over HTTPS); CSRF tokens on every owner form; session cookie
  `__Host-`-prefixed `HttpOnly; Secure; SameSite=Lax` (upgrading
  invalidates existing owner sessions — log in again once); approving pairing/consent requires
  a password login within the last 15 minutes; refresh-token families
  expire absolutely after 90 days; registered clients can be revoked
  (with all their tokens) at `/pair`; JSONL audit log containing only
  event names, truncated hashes, tool names and sizes — never secrets,
  arguments or screenshot data. Full audit: [SECURITY.md](SECURITY.md).

## Configuration (environment)

| Variable | Required | Meaning |
|---|---|---|
| `ALYDESKAI_RELAY_OWNER_PASSWORD_HASH` | yes* | Owner password as `pbkdf2_sha256$<iterations>$<salt_b64>$<hash_b64>`. Generate with `python3 relay.py hash-password`. Startup **refuses** weak hashes: at least 600,000 iterations, a 16+ byte salt and a 32–64 byte derived key — regenerate older hashes. |
| `ALYDESKAI_RELAY_OWNER_PASSWORD` | dev only | Plain-text owner password for local development only. Refused at startup when binding a non-loopback host or serving a non-loopback public URL; use the hash form for any real deployment. |
| `ALYDESKAI_RELAY_OWNER_USERNAME` | no | Login username (default `owner`). Single owner only. |
| `ALYDESKAI_RELAY_PUBLIC_URL` | **required** off loopback | Public base URL, e.g. `https://relay.example.com`. Used as OAuth issuer and in discovery documents. **Required** (and must be a non-loopback `https://` URL) whenever the relay binds a non-loopback host or trusts a proxy — otherwise the issuer would be derived from the attacker-controlled `Host` header, so startup refuses. Only a loopback-only dev relay may omit it. |
| `ALYDESKAI_RELAY_HOST` / `ALYDESKAI_RELAY_PORT` (or `PORT`) | no | Bind address (default `127.0.0.1:8080`, loopback only; set `ALYDESKAI_RELAY_HOST=0.0.0.0` explicitly to listen on all interfaces, e.g. inside a container behind a reverse proxy). |
| `ALYDESKAI_RELAY_STATE_FILE` | no | State JSON path (default `./relay-state.json`). Put it on a persistent volume. |
| `ALYDESKAI_RELAY_AUDIT_FILE` | no | Audit JSONL path (default `./relay-audit.jsonl`). |
| `ALYDESKAI_RELAY_TRUST_PROXY` | no | `1` to honour `X-Forwarded-Proto`/`X-Forwarded-For` — but only when the connecting peer is loopback or listed in `ALYDESKAI_RELAY_TRUSTED_PROXIES` (below). A directly-connected client cannot spoof its IP past the rate limits. |
| `ALYDESKAI_RELAY_TRUSTED_PROXIES` | behind a non-loopback proxy | Comma-separated IPs/CIDRs allowed to supply forwarded headers, e.g. your reverse-proxy container subnet (`172.30.99.0/24` in the shipped compose file). The `X-Forwarded-For` chain is walked right-to-left skipping trusted hops, so client-prepended entries are ignored. Invalid entries refuse startup. |
| `ALYDESKAI_RELAY_INSECURE_COOKIES` | dev only | `1` drops the cookie `Secure` attribute for plain-HTTP local testing. Refused at startup off loopback / behind a proxy / with a public URL. |
| `ALYDESKAI_RELAY_COMMAND_TIMEOUT` | no | Seconds to wait for the PC to answer a tool call (default 30). |

\* Exactly one of the two password variables must be set.

## Run it

Locally (development):

```sh
cd relay
ALYDESKAI_RELAY_OWNER_PASSWORD='choose-a-long-one' \
ALYDESKAI_RELAY_INSECURE_COOKIES=1 \
python3 relay.py serve
```

Container / VPS (recommended for real use — you need a stable public
HTTPS URL and a persistent volume for the state file):

```sh
cd relay
python3 relay.py hash-password          # prints the env line to use
docker build -t alydeskai-relay .
docker run -d --name alydeskai-relay \
  -p 127.0.0.1:8080:8080 \
  -v alydeskai-relay-data:/data \
  -e ALYDESKAI_RELAY_OWNER_PASSWORD_HASH='pbkdf2_sha256$...' \
  -e ALYDESKAI_RELAY_PUBLIC_URL='https://relay.example.com' \
  -e ALYDESKAI_RELAY_TRUST_PROXY=1 \
  alydeskai-relay
# (Published on 127.0.0.1 only, so the proxy peer is loopback and is
# trusted automatically. If your proxy connects from another container
# or host, also set ALYDESKAI_RELAY_TRUSTED_PROXIES to its IP/subnet —
# the shipped docker-compose.yml does this for its Caddy network.)
```

Easiest real deployment — Docker Compose with Caddy (automatic HTTPS),
one command once DNS for your domain points at the host:

```sh
cd relay
cp .env.example .env   # set RELAY_DOMAIN + ALYDESKAI_RELAY_OWNER_PASSWORD_HASH
docker compose up -d
```

The relay container is not published on any host port; only Caddy faces
the internet (see `docker-compose.yml` / `Caddyfile`).

Or put any TLS-terminating reverse proxy (Caddy, nginx, Traefik…) in front
of a bare relay; the relay itself speaks plain HTTP and expects the proxy
to provide HTTPS. With Caddy that is essentially:

```
relay.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

**Wasmer**: no `wasmer.toml` is shipped, deliberately. This relay needs a
long-lived process with long-polling connections and a persistent,
writable state file; whether a given Wasmer deployment offers both (with
the durability pairing/tokens need) must be verified against that target
first, and a guessed config that silently loses state would unpair the PC
and invalidate every token on restart. A small VPS or any container host
with a volume is the supported route today. If you do deploy it somewhere
ephemeral, expect to re-pair and re-authorize after every restart.

## Connect Gemini (Custom connector)

Exact menu names change; the shape is:

1. Deploy the relay behind HTTPS and set `ALYDESKAI_RELAY_PUBLIC_URL` to
   that origin.
2. Pair the PC first (below) so `tools/list` has something to answer.
3. In Gemini's connector/MCP settings, add a custom connector pointing at
   `https://relay.example.com/mcp`.
4. Gemini should discover OAuth from
   `https://relay.example.com/.well-known/oauth-protected-resource`,
   register itself via `/register`, and send you to the relay's login +
   consent page. Log in as the owner and approve.
5. Ask Gemini to list/use the desktop tools. Expect the PC to ask you
   to confirm each screenshot/action on its HUD (default). Revoke
   access any time via the client's disconnect flow (`/revoke`), or at
   `/pair` (revoke the registered client and/or the paired PC — do
   both when decommissioning).

If Gemini instead asks for a static client ID/secret, register one
manually: `POST /register` with `"token_endpoint_auth_method":
"client_secret_post"` and Gemini's redirect URI, then paste the returned
`client_id`/`client_secret` into Gemini. (Whether the current Gemini
connector UI supports discovery + dynamic registration must be confirmed
against the live product — this has not been verified yet.)

## PC-side contract (implemented by `alydeskai relay`)

1. Generate a device secret once and store it locally with the same care
   as a password (≥32 chars enforced; AlyDeskAi generates 64 hex chars and
   persists it in `~/.config/alydeskai/relay.json`, mode 0600).
2. `POST /pc/pair/start` `{"device_id": "...", "device_secret": "...",
   "device_name": "..."}` → show `pairing_code` to the user, who approves
   it at `https://relay.example.com/pair`. Poll `POST /pc/pair/status`
   with the same body until `approved` (or `denied`/`expired`).
3. Loop: `GET /pc/poll?timeout=25` with headers `X-Device-Id: <id>` and
   `Authorization: Bearer <device_secret>`. `204` = nothing queued, poll
   again. `200` returns `{"command": {"command_id", "nonce", "method",
   "params", "expires_at"}}`.
4. Execute `method` (`tools/list` or `tools/call`) against the local
   AlyDeskAi MCP session and answer promptly:
   `POST /pc/respond` (same auth headers) with
   `{"command_id", "nonce", "result": <JSON-RPC result>}` or
   `{"command_id", "nonce", "error": {"code": <int>, "message": "..."}}`.
   Answer before `expires_at`; a second answer is rejected as a replay.
   A delivered-but-unanswered command is redelivered to a later poll
   after 5 s (a restarted PC leaves a zombie long-poll that can steal a
   command into a dead socket); a still-running PC refuses the duplicate
   nonce, so redelivery cannot double-execute there.
5. Keep observe results small: the relay already clamps `max_size` to
   1280×800, but a noisy PNG can still exceed the 4 MiB response cap —
   prefer JPEG or stronger compression on the PC side if available.
6. Back off on `429` (honour `Retry-After`) and on network errors; treat
   `401` from poll as "unpaired/revoked — ask the user to pair again".

## Honest limits

- **Single owner, single-digit PCs** (max 5 paired, 50 registered
  clients). This is a personal relay, not a multi-tenant service.
- **The relay is trusted with everything in flight.** Screenshots and
  tool arguments pass through it in plaintext (TLS ends at your proxy).
  Whoever controls the relay host can see confirmed screenshots and
  *propose* tool calls; with the default confirm-all mode each one
  still needs the owner to click Confirm on the PC's HUD, which is the
  last line of defence. `--relay-allow-ungated` removes that line for
  ungated actions — only use it if you accept silent remote control.
- **State is one JSON file.** Fine at this scale; it is rewritten
  atomically on each change. Back it up if re-pairing would annoy you;
  it contains only hashes, but losing it unpairs PCs and kills tokens.
- **No SSE / server-initiated MCP messages** (`tools/listChanged` etc.).
  Stateless request/response only, which matches how Gemini-style
  connectors call tools.
- **Rate limits and queues are in-memory**: restarting the relay drops
  in-flight commands (the MCP client gets an error/timeout and can
  retry) and resets rate-limit windows.
- **Availability = the PC polling.** If the PC is asleep/offline,
  `tools/*` fails fast with a JSON-RPC `-32002` error (HTTP 503).
- Long-polling through some proxies needs generous read timeouts
  (≥35 s) or polls will be cut early — harmless (the PC re-polls), but
  it adds latency to tool calls.

## Tests

```sh
cd relay
python3 -m unittest discover -s tests -v
```

Stdlib `unittest` only. The suite starts the real server on an ephemeral
port, pairs a fake PC, and drives it as a simulated Gemini client:
discovery, dynamic registration, login/consent, PKCE success and failure,
code reuse, `initialize`/`ping`/notification-202, `tools/list`,
`tools/call` with observe clamping, refresh rotation + reuse family
revocation, `/revoke`, PC auth failures, response replay rejection, CSRF,
cookie flags, body caps, and "no secrets/screenshot data in state or
audit log" checks.
