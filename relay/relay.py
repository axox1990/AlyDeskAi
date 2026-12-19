#!/usr/bin/env python3
"""AlyDeskAi remote MCP relay (dependency-free, Python 3.12 stdlib only).

Lets a remote MCP client that only speaks Streamable HTTP + OAuth 2.1
(e.g. a Gemini Custom connector) reach a AlyDeskAi PC that cannot accept
inbound connections. The PC long-polls this relay outbound; the relay
queues JSON-RPC ``tools/list`` / ``tools/call`` commands for it and
returns the PC's answer to the MCP client.

Security model (see README.md for the full picture and honest limits):
  * Single owner. Owner login (password from env, PBKDF2 hash preferred)
    gates consent and PC pairing approval.
  * OAuth 2.1 authorization-code flow with mandatory PKCE S256 and
    dynamic client registration. Access tokens live 1 hour; refresh
    tokens rotate and reuse of an old refresh token revokes the family.
  * Tokens, client secrets, device secrets, auth codes and session ids
    are stored only as SHA-256 hashes. State is one JSON file written
    atomically (temp file + fsync + os.replace) under a lock.
  * PC commands carry a random nonce and an expiry; a response is
    accepted exactly once (replay -> 409), only from the paired device,
    only before expiry.
  * Screenshot minimisation: forwarded ``desktop_observe`` calls are
    clamped to at most 1280x800 and PC responses are size-capped.
  * Audit log is JSONL with hashes/sizes/tool names only -- never
    secrets, arguments, or screenshot data.

Run:  python3 relay.py serve          (configuration via environment)
      python3 relay.py hash-password  (print a PBKDF2 hash for the env)
      python3 relay.py gen-secret     (print a device secret for the PC)
"""
from __future__ import annotations

import base64
import hashlib
import hmac
import html
import ipaddress
import json
import os
import re
import secrets
import sys
import threading
import time
import urllib.parse
import uuid
from collections import defaultdict, deque
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# --------------------------------------------------------------------------
# Constants / limits
# --------------------------------------------------------------------------

SUPPORTED_PROTOCOLS = ("2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25")
DEFAULT_PROTOCOL = "2025-03-26"
SCOPE = "mcp"

ACCESS_TOKEN_TTL = 3600            # 1 hour
REFRESH_TOKEN_TTL = 30 * 24 * 3600
AUTH_CODE_TTL = 300                # 5 minutes, single use
SESSION_TTL = 12 * 3600
PAIRING_TTL = 600                  # 10 minutes
MAX_CLIENTS = 50
MAX_DEVICES = 5
MAX_PENDING_PAIRINGS = 20          # unauthenticated pair/start cannot grow state
MAX_PENDING_COMMANDS = 32          # queued MCP commands awaiting the PC
MAX_POLLERS_PER_DEVICE = 4         # concurrent long-polls per paired PC
REFRESH_FAMILY_TTL = 90 * 24 * 3600  # absolute cap; rotation cannot extend forever
STEP_UP_TTL = 15 * 60              # fresh owner login required to approve pairing/consent
UNUSED_CLIENT_TTL = 3600           # never-authorized DCR clients are evictable after this
MAX_SESSIONS = 20                  # owner sessions; oldest evicted past this
MAX_CONCURRENT_REQUESTS = 128      # hard cap on handler threads
HEADER_TIMEOUT = 10.0              # request line + headers must arrive within this
BODY_TIMEOUT = 30.0                # per-read inactivity bound while reading a body
MAX_HEADERS = 100
MAX_HEADER_BYTES = 64 * 1024

OBSERVE_MAX_W = 1280
OBSERVE_MAX_H = 800
MAX_OBSERVE_RESPONSE = 4 * 1024 * 1024     # serialized PC result cap (observe)
MAX_PC_RESPONSE = 4 * 1024 * 1024          # serialized PC result cap (other)
MAX_BODY_SMALL = 64 * 1024                 # forms / register / pair / token
MAX_BODY_MCP = 256 * 1024
MAX_BODY_PC_RESPOND = MAX_PC_RESPONSE + 128 * 1024

PAIR_ALPHABET = "ABCDEFGHJKMNPQRSTUVWXYZ23456789"  # no 0/O/1/I/L confusion
DEVICE_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{2,63}$")
MIN_DEVICE_SECRET_LEN = 32


def sha256_hex(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def short_hash(value: str) -> str:
    """Truncated hash for audit logs (correlatable, not reversible)."""
    return sha256_hex(value)[:16]


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def now() -> float:
    return time.time()


# --------------------------------------------------------------------------
# Owner password (PBKDF2-HMAC-SHA256)
# Format: pbkdf2_sha256$<iterations>$<salt_b64>$<derived_key_b64>
# --------------------------------------------------------------------------

# OWASP-recommended work factor for PBKDF2-HMAC-SHA256. A stored hash
# below this (or with a short salt / truncated derived key) is refused
# outright rather than verified weakly: it guards remote PC control.
PBKDF2_MIN_ITERATIONS = 600_000
PBKDF2_MAX_ITERATIONS = 5_000_000
PBKDF2_MIN_SALT_BYTES = 16
PBKDF2_MIN_DK_BYTES = 32
PBKDF2_MAX_DK_BYTES = 64


def hash_password(password: str, iterations: int = PBKDF2_MIN_ITERATIONS) -> str:
    if not (PBKDF2_MIN_ITERATIONS <= iterations <= PBKDF2_MAX_ITERATIONS):
        raise ValueError(
            f"iterations must be {PBKDF2_MIN_ITERATIONS}.."
            f"{PBKDF2_MAX_ITERATIONS}")
    salt = secrets.token_bytes(16)
    dk = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, iterations)
    return "pbkdf2_sha256${}${}${}".format(
        iterations,
        base64.b64encode(salt).decode("ascii"),
        base64.b64encode(dk).decode("ascii"),
    )


def parse_password_hash(stored: str) -> tuple[int, bytes, bytes] | None:
    """Strictly validate a stored PBKDF2 hash; None when malformed/weak."""
    if not isinstance(stored, str):
        return None
    parts = stored.split("$")
    if len(parts) != 4 or parts[0] != "pbkdf2_sha256":
        return None
    _, iter_s, salt_b64, dk_b64 = parts
    if not re.fullmatch(r"[0-9]+", iter_s):
        return None
    iterations = int(iter_s)
    if not (PBKDF2_MIN_ITERATIONS <= iterations <= PBKDF2_MAX_ITERATIONS):
        return None
    try:
        salt = base64.b64decode(salt_b64, validate=True)
        expected = base64.b64decode(dk_b64, validate=True)
    except (ValueError, TypeError):
        return None
    # Canonical base64 only (no missing-padding / alternate encodings).
    if (base64.b64encode(salt).decode("ascii") != salt_b64
            or base64.b64encode(expected).decode("ascii") != dk_b64):
        return None
    if len(salt) < PBKDF2_MIN_SALT_BYTES:
        return None
    if not (PBKDF2_MIN_DK_BYTES <= len(expected) <= PBKDF2_MAX_DK_BYTES):
        return None
    return iterations, salt, expected


def verify_password_hash(password: str, stored: str) -> bool:
    parsed = parse_password_hash(stored)
    if parsed is None:
        return False
    iterations, salt, expected = parsed
    dk = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, iterations,
                             dklen=len(expected))
    return hmac.compare_digest(dk, expected)


# --------------------------------------------------------------------------
# Proxy trust / client IP resolution
# --------------------------------------------------------------------------

def parse_ip(value: str):
    try:
        return ipaddress.ip_address(str(value).strip())
    except ValueError:
        return None


def is_loopback_host(host: str) -> bool:
    if host in ("localhost",):
        return True
    ip = parse_ip(host or "")
    return bool(ip and ip.is_loopback)


def trusted_proxy_networks(trusted_proxies) -> list:
    networks = []
    for entry in trusted_proxies or ():
        try:
            networks.append(ipaddress.ip_network(str(entry).strip(),
                                                 strict=False))
        except ValueError:
            continue  # check_owner_config refuses these at startup
    return networks


def ip_is_trusted_proxy(ip, trusted_proxies) -> bool:
    """A peer may speak for other clients only if it is loopback (a
    same-host reverse proxy / tunnel) or in the operator's explicit
    trusted-proxy list. Trusting forwarded headers from any peer lets a
    directly-connected attacker spoof its IP past every rate limit."""
    if ip is None:
        return False
    if ip.is_loopback:
        return True
    return any(ip in net for net in trusted_proxy_networks(trusted_proxies)
               if net.version == ip.version)


def resolve_client_ip(peer: str, headers, trust_proxy: bool,
                      trusted_proxies=()) -> str:
    """Real client IP, honouring forwarded headers only from a trusted
    proxy peer. X-Forwarded-For is walked right-to-left skipping trusted
    hops, so entries a client prepends to spoof its address are ignored;
    the first untrusted hop is the client the nearest trusted proxy saw.
    X-Real-IP is only a fallback when no usable XFF chain is present
    (a proxy that sets XFF correctly may pass a client X-Real-IP through).
    """
    peer_ip = parse_ip(peer)
    if not trust_proxy or not ip_is_trusted_proxy(peer_ip, trusted_proxies):
        return peer
    forwarded = headers.get("X-Forwarded-For", "") if headers else ""
    if forwarded:
        entries = [e.strip() for e in forwarded.split(",") if e.strip()]
        parsed = [parse_ip(e) for e in entries]
        if entries and all(ip is not None for ip in parsed):
            for ip in reversed(parsed):
                if not ip_is_trusted_proxy(ip, trusted_proxies):
                    return str(ip)
            return str(parsed[0])  # every hop trusted (e.g. loopback dev)
        return peer  # malformed chain: trust nothing in it
    real_ip = parse_ip(headers.get("X-Real-IP", "")) if headers else None
    if real_ip is not None:
        return str(real_ip)
    return peer


def resolve_forwarded_proto(peer: str, headers, trust_proxy: bool,
                            trusted_proxies=()) -> str:
    """Forwarded scheme, only from a trusted proxy peer. With several
    values the rightmost is the one the nearest proxy appended."""
    if not trust_proxy or not ip_is_trusted_proxy(parse_ip(peer),
                                                  trusted_proxies):
        return ""
    values = [v.strip().lower() for v in
              (headers.get("X-Forwarded-Proto", "") if headers else "").split(",")
              if v.strip()]
    proto = values[-1] if values else ""
    return proto if proto in ("http", "https") else ""


# --------------------------------------------------------------------------
# Configuration
# --------------------------------------------------------------------------

@dataclass
class Config:
    host: str = "127.0.0.1"  # loopback by default; opt in to 0.0.0.0 explicitly
    port: int = 8080
    state_file: str = "relay-state.json"
    audit_file: str = "relay-audit.jsonl"
    owner_username: str = "owner"
    owner_password_hash: str = ""
    owner_password_plain: str = ""        # local dev only; warns loudly
    public_url: str = ""                  # e.g. https://relay.example.com
    trust_proxy: bool = False             # honour X-Forwarded-Proto/For
    # Extra proxy peers (IPs/CIDRs) allowed to supply forwarded headers,
    # beyond loopback. E.g. the reverse-proxy container's subnet.
    trusted_proxies: tuple = ()
    cookie_secure: bool = True            # Secure attribute on cookies
    max_concurrent_requests: int = MAX_CONCURRENT_REQUESTS
    header_timeout: float = HEADER_TIMEOUT
    command_timeout: float = 30.0         # MCP wait for PC answer
    poll_max_timeout: float = 25.0        # long-poll ceiling
    # Rate limits: (max_events, window_seconds). Tests may raise these.
    rate_limits: dict = field(default_factory=lambda: {
        "login_ip": (10, 300),
        "register_ip": (10, 3600),
        "token_ip": (60, 300),
        "mcp_token": (240, 60),
        "mcp_ip": (480, 60),
        "pair_start": (10, 3600),
        "pair_approve": (20, 600),
        "pc_device": (300, 60),
        "pc_ip": (600, 60),
        "authorize_ip": (60, 300),
    })

    @classmethod
    def from_env(cls) -> "Config":
        # ALYDESKAI_* is current; MUSADESK_* (pre-rename) still read.
        class _Env(dict):
            def get(self, key, default=None):
                if key.startswith("ALYDESKAI_"):
                    legacy = "MUSADESK_" + key[len("ALYDESKAI_"):]
                    if legacy in os.environ and key not in os.environ:
                        return os.environ[legacy]
                return os.environ.get(key, default)
        env = _Env()
        cfg = cls(
            host=env.get("ALYDESKAI_RELAY_HOST", "127.0.0.1"),
            port=int(env.get("ALYDESKAI_RELAY_PORT", env.get("PORT", "8080"))),
            state_file=env.get("ALYDESKAI_RELAY_STATE_FILE", "relay-state.json"),
            audit_file=env.get("ALYDESKAI_RELAY_AUDIT_FILE", "relay-audit.jsonl"),
            owner_username=env.get("ALYDESKAI_RELAY_OWNER_USERNAME", "owner"),
            owner_password_hash=env.get("ALYDESKAI_RELAY_OWNER_PASSWORD_HASH", ""),
            owner_password_plain=env.get("ALYDESKAI_RELAY_OWNER_PASSWORD", ""),
            public_url=env.get("ALYDESKAI_RELAY_PUBLIC_URL", "").rstrip("/"),
            trust_proxy=env.get("ALYDESKAI_RELAY_TRUST_PROXY", "") == "1",
            trusted_proxies=tuple(
                e.strip() for e in
                env.get("ALYDESKAI_RELAY_TRUSTED_PROXIES", "").split(",")
                if e.strip()),
            cookie_secure=env.get("ALYDESKAI_RELAY_INSECURE_COOKIES", "") != "1",
            command_timeout=float(env.get("ALYDESKAI_RELAY_COMMAND_TIMEOUT", "30")),
        )
        return cfg

    def check_owner_config(self) -> None:
        # Trusted-proxy entries must parse; a typo must not silently
        # widen (or quietly drop) who may spoof forwarded headers.
        for entry in self.trusted_proxies:
            try:
                ipaddress.ip_network(str(entry).strip(), strict=False)
            except ValueError:
                raise SystemExit(
                    "ALYDESKAI_RELAY_TRUSTED_PROXIES entry "
                    f"{entry!r} is not an IP address or CIDR range.")
        if self.max_concurrent_requests < 1:
            raise SystemExit("max_concurrent_requests must be at least 1.")
        loopback_host = is_loopback_host(self.host)
        parsed_public = (urllib.parse.urlparse(self.public_url)
                         if self.public_url else None)
        public_loopback = bool(parsed_public) and is_loopback_host(
            parsed_public.hostname or "")
        if self.public_url:
            if (any(c.isspace() or ord(c) < 0x20 or c == "\\"
                    for c in self.public_url)
                    or not parsed_public.hostname):
                raise SystemExit(
                    "ALYDESKAI_RELAY_PUBLIC_URL is malformed.")
            try:
                _ = parsed_public.port
            except ValueError:
                raise SystemExit(
                    "ALYDESKAI_RELAY_PUBLIC_URL has an invalid port.")
            if parsed_public.scheme != "https" and not (
                    parsed_public.scheme == "http" and public_loopback):
                raise SystemExit(
                    "ALYDESKAI_RELAY_PUBLIC_URL must be https:// (http only for "
                    "a loopback development relay); tokens, pairing codes and "
                    "screenshots must never travel in plain text.")
            if (parsed_public.username or parsed_public.password
                    or parsed_public.query or parsed_public.fragment):
                raise SystemExit(
                    "ALYDESKAI_RELAY_PUBLIC_URL must not contain credentials, "
                    "a query, or a fragment.")
        # Without a configured public URL the OAuth issuer / discovery /
        # WWW-Authenticate URLs would be derived from the request Host
        # (and forwarded proto) -- attacker-poisonable. That derivation
        # is only acceptable for a loopback-only dev relay with no
        # proxy in front; anything reachable beyond loopback, directly
        # or via a trusted proxy, must pin its public URL, and that URL
        # must itself be non-loopback.
        if not loopback_host or self.trust_proxy:
            if not self.public_url:
                raise SystemExit(
                    "ALYDESKAI_RELAY_PUBLIC_URL is required when binding a "
                    "non-loopback host or trusting a proxy; without it the "
                    "OAuth issuer would be derived from the attacker-"
                    "controlled Host header. Set it to the public https:// "
                    "base URL of this relay.")
            if public_loopback:
                raise SystemExit(
                    "ALYDESKAI_RELAY_PUBLIC_URL must be a non-loopback "
                    "public URL when binding a non-loopback host or "
                    "trusting a proxy.")
        if self.owner_password_hash:
            if parse_password_hash(self.owner_password_hash) is None:
                raise SystemExit(
                    "ALYDESKAI_RELAY_OWNER_PASSWORD_HASH is malformed or "
                    "too weak; it must be pbkdf2_sha256$<iterations>$"
                    "<salt_b64>$<hash_b64> with at least "
                    f"{PBKDF2_MIN_ITERATIONS} iterations, a "
                    f"{PBKDF2_MIN_SALT_BYTES}+ byte salt and a "
                    f"{PBKDF2_MIN_DK_BYTES}+ byte derived key. Generate "
                    "one with: python3 relay.py hash-password")
        elif self.owner_password_plain:
            if not loopback_host or (self.public_url and not public_loopback):
                raise SystemExit(
                    "ALYDESKAI_RELAY_OWNER_PASSWORD (plain text) is refused "
                    "when binding a non-loopback host or serving a public "
                    "URL; use ALYDESKAI_RELAY_OWNER_PASSWORD_HASH "
                    "(python3 relay.py hash-password).")
            if len(self.owner_password_plain) < 12:
                raise SystemExit(
                    "ALYDESKAI_RELAY_OWNER_PASSWORD is too short (minimum 12 "
                    "characters, even for local development).")
            print("WARNING: ALYDESKAI_RELAY_OWNER_PASSWORD is set in plain text. "
                  "This is for local development only; use "
                  "ALYDESKAI_RELAY_OWNER_PASSWORD_HASH in any real deployment.",
                  file=sys.stderr)
        else:
            raise SystemExit(
                "Set ALYDESKAI_RELAY_OWNER_PASSWORD_HASH (preferred; generate "
                "with: python3 relay.py hash-password) or, for local dev "
                "only, ALYDESKAI_RELAY_OWNER_PASSWORD.")
        if not self.cookie_secure:
            # Dropping Secure outside loopback dev would let the owner
            # session cookie travel (and be planted) over plain HTTP.
            if (not loopback_host or self.trust_proxy
                    or (self.public_url and not public_loopback)):
                raise SystemExit(
                    "ALYDESKAI_RELAY_INSECURE_COOKIES=1 is refused when "
                    "binding a non-loopback host, trusting a proxy, or "
                    "serving a public URL; session cookies must keep the "
                    "Secure attribute there.")
            print("WARNING: ALYDESKAI_RELAY_INSECURE_COOKIES=1 -- session "
                  "cookies will not have the Secure attribute. Local dev only.",
                  file=sys.stderr)

    def verify_owner_password(self, password: str) -> bool:
        if self.owner_password_hash:
            return verify_password_hash(password, self.owner_password_hash)
        if self.owner_password_plain:
            return hmac.compare_digest(password, self.owner_password_plain)
        return False


# --------------------------------------------------------------------------
# Rate limiter (sliding window, in-memory)
# --------------------------------------------------------------------------

class RateLimiter:
    def __init__(self, limits: dict):
        self.limits = limits
        self.events: dict[str, deque] = defaultdict(deque)
        self.lock = threading.Lock()

    MAX_KEYS = 10_000  # rotating attacker-chosen keys cannot grow memory

    def allow(self, bucket: str, key: str) -> tuple[bool, int]:
        """Record an event; return (allowed, retry_after_seconds)."""
        max_events, window = self.limits[bucket]
        ident = f"{bucket}:{key}"
        t = now()
        with self.lock:
            if len(self.events) >= self.MAX_KEYS and ident not in self.events:
                # Sweep expired windows; if still full, fail closed for
                # new keys rather than letting memory grow unboundedly.
                for stale in [k for k, dq in self.events.items()
                              if not dq or dq[-1] <= t - self.limits[
                                  k.split(":", 1)[0]][1]]:
                    del self.events[stale]
                if len(self.events) >= self.MAX_KEYS:
                    return False, 60
            dq = self.events[ident]
            while dq and dq[0] <= t - window:
                dq.popleft()
            if len(dq) >= max_events:
                return False, max(1, int(dq[0] + window - t) + 1)
            dq.append(t)
            return True, 0


# --------------------------------------------------------------------------
# Persistent state (JSON file, atomic writes, hashed secrets only)
# --------------------------------------------------------------------------

EMPTY_STATE = {
    "version": 1,
    "clients": {},          # client_id -> {secret_hash, redirect_uris, name, auth_method, created}
    "codes": {},            # sha256(code) -> {client_id, redirect_uri, challenge, scope, exp, used}
    "access_tokens": {},    # sha256(token) -> {client_id, scope, exp, family}
    "refresh_tokens": {},   # sha256(token) -> {client_id, scope, exp, family, used}
    "sessions": {},         # sha256(session) -> {exp, csrf}
    "pairings": {},         # pairing_id -> {code_hash, device_id, name, secret_hash, exp, status, created}
    "devices": {},          # device_id -> {secret_hash, name, paired_at, last_seen}
}


class State:
    def __init__(self, path: str):
        self.path = Path(path)
        self.lock = threading.RLock()
        self.data = json.loads(json.dumps(EMPTY_STATE))
        if self.path.exists():
            loaded = json.loads(self.path.read_text(encoding="utf-8"))
            for key in EMPTY_STATE:
                if key in loaded:
                    self.data[key] = loaded[key]
            self._prune_locked()
        self.path.parent.mkdir(parents=True, exist_ok=True)

    def _prune_locked(self) -> None:
        t = now()
        d = self.data
        for section in ("codes", "access_tokens", "refresh_tokens", "sessions"):
            d[section] = {k: v for k, v in d[section].items() if v.get("exp", 0) > t}
        d["pairings"] = {k: v for k, v in d["pairings"].items()
                         if v.get("exp", 0) > t and v.get("status") in ("pending", "approved")}

    def save_locked(self) -> None:
        """Atomic write: temp file in same dir, fsync, os.replace, 0600."""
        self._prune_locked()
        tmp = self.path.with_name(self.path.name + f".tmp-{os.getpid()}-{secrets.token_hex(4)}")
        payload = json.dumps(self.data, separators=(",", ":"), sort_keys=True)
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                fh.write(payload)
                fh.flush()
                os.fsync(fh.fileno())
            os.replace(tmp, self.path)
            try:
                os.chmod(self.path, 0o600)
            except OSError:
                pass
        finally:
            try:
                tmp.unlink()
            except OSError:
                pass


# --------------------------------------------------------------------------
# Audit log (JSONL; hashes/sizes/names only -- never secrets or payloads)
# --------------------------------------------------------------------------

class Audit:
    def __init__(self, path: str):
        self.path = Path(path)
        self.lock = threading.Lock()
        self.path.parent.mkdir(parents=True, exist_ok=True)
        if self.path.exists():
            try:
                os.chmod(self.path, 0o600)
            except OSError:
                pass

    def log(self, event: str, **fields) -> None:
        record = {"ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                  "event": event}
        record.update(fields)
        line = json.dumps(record, separators=(",", ":"), sort_keys=True) + "\n"
        with self.lock:
            fd = os.open(self.path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
            with os.fdopen(fd, "a", encoding="utf-8") as fh:
                fh.write(line)


# --------------------------------------------------------------------------
# Command queue (in-memory only: commands/screenshots are never persisted)
# --------------------------------------------------------------------------

@dataclass
class Command:
    command_id: str
    device_id: str
    nonce: str
    method: str                 # tools/list | tools/call
    params: dict
    tool_name: str              # "" for tools/list
    created: float
    expires: float
    delivered: bool = False
    delivered_at: float = 0.0
    answered: bool = False
    result: object = None       # JSON-RPC result value
    error: object = None        # JSON-RPC error object
    event: threading.Event = field(default_factory=threading.Event)


# A delivered-but-unanswered command becomes eligible for redelivery after
# this long. A PC that restarts (or whose connection drops) leaves a zombie
# long-poll on the relay which can steal a command and write it into a dead
# socket without error; without redelivery that command would only time
# out. Redelivery is safe against double-answers (respond is exactly-once,
# replay -> 409) and a still-running PC refuses the duplicate nonce; a
# restarted PC has a fresh replay cache and executes it.
REDELIVER_AFTER_SECS = 5.0


class CommandQueue:
    def __init__(self):
        self.cond = threading.Condition()
        self.pending: dict[str, Command] = {}        # command_id -> Command
        self.tombstones: dict[str, float] = {}       # command_id -> expiry (replay guard)

    def enqueue(self, cmd: Command) -> bool:
        """Queue a command; False when the pending cap is reached."""
        with self.cond:
            self._prune_locked()
            if len(self.pending) >= MAX_PENDING_COMMANDS:
                return False
            self.pending[cmd.command_id] = cmd
            self.cond.notify_all()
            return True

    def poll(self, device_id: str, timeout: float) -> Command | None:
        deadline = now() + timeout
        with self.cond:
            while True:
                self._prune_locked()
                for cmd in sorted(self.pending.values(), key=lambda c: c.created):
                    if (cmd.device_id == device_id and not cmd.answered
                            and cmd.expires > now()
                            and (not cmd.delivered
                                 or cmd.delivered_at + REDELIVER_AFTER_SECS <= now())):
                        cmd.delivered = True
                        cmd.delivered_at = now()
                        return cmd
                remaining = deadline - now()
                if remaining <= 0:
                    return None
                self.cond.wait(timeout=min(remaining, 1.0))

    def respond(self, device_id: str, command_id: str, nonce: str,
                result, error) -> tuple[int, str]:
        """Accept a PC response exactly once. Returns (http_status, message)."""
        with self.cond:
            self._prune_locked()
            cmd = self.pending.get(command_id)
            if cmd is None:
                if command_id in self.tombstones:
                    return 409, "command already answered (replay rejected)"
                return 404, "unknown command"
            if cmd.device_id != device_id:
                return 403, "command belongs to a different device"
            if not hmac.compare_digest(nonce or "", cmd.nonce):
                return 403, "nonce mismatch"
            if cmd.answered:
                return 409, "command already answered (replay rejected)"
            if cmd.expires <= now():
                return 410, "command expired"
            cmd.result, cmd.error, cmd.answered = result, error, True
            cmd.event.set()
            self.cond.notify_all()
            return 200, "ok"

    def cancel(self, cmd: Command, message: str) -> None:
        """Fail a command without delivering it (e.g. device revoked)."""
        with self.cond:
            if not cmd.answered and self.pending.get(cmd.command_id) is cmd:
                cmd.result = None
                cmd.error = {"code": -32002, "message": message}
                cmd.answered = True
                cmd.event.set()
                self.cond.notify_all()

    def cancel_device(self, device_id: str, message: str) -> int:
        """Fail every unanswered command for a device; returns count.

        Revoking a PC must stop commands already queued for it -- and a
        long-poll already waiting must not receive one afterwards
        (answered commands are never delivered by poll())."""
        cancelled = 0
        with self.cond:
            for cmd in list(self.pending.values()):
                if cmd.device_id == device_id and not cmd.answered:
                    cmd.result = None
                    cmd.error = {"code": -32002, "message": message}
                    cmd.answered = True
                    cmd.event.set()
                    cancelled += 1
            if cancelled:
                self.cond.notify_all()
        return cancelled

    def undeliver(self, cmd: Command) -> None:
        """Make a command pollable again (its delivery write failed)."""
        with self.cond:
            if not cmd.answered and self.pending.get(cmd.command_id) is cmd:
                cmd.delivered = False
                cmd.delivered_at = 0.0
                self.cond.notify_all()

    def finish(self, cmd: Command) -> None:
        """Drop payload after the MCP waiter consumed it; keep a tombstone."""
        with self.cond:
            self.pending.pop(cmd.command_id, None)
            self.tombstones[cmd.command_id] = cmd.expires + 120
            cmd.result = cmd.error = None
            cmd.params = {}

    def _prune_locked(self) -> None:
        t = now()
        for cid, cmd in list(self.pending.items()):
            if cmd.expires + 120 <= t:
                del self.pending[cid]
                self.tombstones[cid] = t + 120
        self.tombstones = {k: v for k, v in self.tombstones.items() if v > t}


# --------------------------------------------------------------------------
# Screenshot minimisation
# --------------------------------------------------------------------------

def clamp_observe_params(params: dict) -> dict:
    """Force desktop_observe max_size to fit within 1280x800.

    Missing/invalid max_size is replaced with the cap itself so a client
    can never pull a full-resolution frame through the relay.
    """
    params = dict(params)
    args = dict(params.get("arguments") or {})
    size = args.get("max_size")
    w = h = None
    if (isinstance(size, (list, tuple)) and len(size) == 2
            and all(isinstance(v, int) and not isinstance(v, bool) and v >= 1
                    for v in size)):
        w, h = size
    if w is None:
        args["max_size"] = [OBSERVE_MAX_W, OBSERVE_MAX_H]
    elif w > OBSERVE_MAX_W or h > OBSERVE_MAX_H:
        scale = min(OBSERVE_MAX_W / w, OBSERVE_MAX_H / h)
        args["max_size"] = [max(1, int(w * scale)), max(1, int(h * scale))]
    params["arguments"] = args
    return params


def is_observe_call(method: str, params: dict) -> bool:
    if method != "tools/call":
        return False
    name = str(params.get("name") or "")
    return name == "desktop_observe" or name.endswith("_observe") or name == "observe"


# --------------------------------------------------------------------------
# Relay application (transport-independent pieces used by the HTTP handler)
# --------------------------------------------------------------------------

class Relay:
    def __init__(self, config: Config):
        self.config = config
        self.state = State(config.state_file)
        self.audit = Audit(config.audit_file)
        self.limiter = RateLimiter(config.rate_limits)
        self.queue = CommandQueue()
        self.pollers: dict[str, int] = defaultdict(int)  # device_id -> active polls
        self.pollers_lock = threading.Lock()

    # -- devices ---------------------------------------------------------
    def authenticate_device(self, device_id: str, secret: str) -> bool:
        if not device_id or not secret:
            return False
        with self.state.lock:
            device = self.state.data["devices"].get(device_id)
            if not device:
                return False
            ok = hmac.compare_digest(sha256_hex(secret), device["secret_hash"])
            if ok:
                device["last_seen"] = now()
            return ok

    def pick_device(self) -> str | None:
        """Most recently seen paired device, preferring one actively polling."""
        with self.state.lock:
            devices = dict(self.state.data["devices"])
        if not devices:
            return None
        with self.pollers_lock:
            polling = {d for d, n in self.pollers.items() if n > 0}
        candidates = [d for d in devices if d in polling] or list(devices)
        return max(candidates, key=lambda d: devices[d].get("last_seen", 0))

    def device_online(self, device_id: str) -> bool:
        with self.pollers_lock:
            if self.pollers.get(device_id, 0) > 0:
                return True
        with self.state.lock:
            device = self.state.data["devices"].get(device_id) or {}
        return now() - device.get("last_seen", 0) < self.config.poll_max_timeout + 10

    # -- tokens ----------------------------------------------------------
    def issue_tokens_locked(self, client_id: str, scope: str,
                            family: str | None = None) -> dict:
        """Caller must hold state.lock and save afterwards."""
        family = family or uuid.uuid4().hex
        # Absolute family birth: rotation refreshes the 30-day token but
        # never extends the family past REFRESH_FAMILY_TTL from first issue.
        family_created = now()
        for record in self.state.data["refresh_tokens"].values():
            if record.get("family") == family and record.get("family_created"):
                family_created = record["family_created"]
                break
        access = "mdr_at_" + secrets.token_urlsafe(32)
        refresh = "mdr_rt_" + secrets.token_urlsafe(32)
        self.state.data["access_tokens"][sha256_hex(access)] = {
            "client_id": client_id, "scope": scope,
            "exp": now() + ACCESS_TOKEN_TTL, "family": family,
            "family_created": family_created}
        self.state.data["refresh_tokens"][sha256_hex(refresh)] = {
            "client_id": client_id, "scope": scope,
            "exp": now() + REFRESH_TOKEN_TTL, "family": family, "used": False,
            "family_created": family_created}
        return {"access_token": access, "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL, "refresh_token": refresh,
                "scope": scope}

    def revoke_family_locked(self, family: str) -> None:
        d = self.state.data
        d["access_tokens"] = {k: v for k, v in d["access_tokens"].items()
                              if v.get("family") != family}
        for v in d["refresh_tokens"].values():
            if v.get("family") == family:
                v["used"] = True
                v["revoked"] = True

    def validate_access_token(self, token: str) -> dict | None:
        if not token:
            return None
        with self.state.lock:
            record = self.state.data["access_tokens"].get(sha256_hex(token))
            if not record or record["exp"] <= now():
                return None
            # A deleted/revoked client kills its tokens immediately, even
            # if a token record somehow survived.
            if record["client_id"] not in self.state.data["clients"]:
                return None
            return dict(record)


# --------------------------------------------------------------------------
# HTTP handler
# --------------------------------------------------------------------------

SECURITY_HEADERS = {
    "Content-Security-Policy": ("default-src 'none'; style-src 'unsafe-inline'; "
                                "form-action 'self'; base-uri 'none'; "
                                "frame-ancestors 'none'"),
    "X-Content-Type-Options": "nosniff",
    "X-Frame-Options": "DENY",
    "Referrer-Policy": "no-referrer",
    "Permissions-Policy": "camera=(), microphone=(), geolocation=()",
    "Cache-Control": "no-store",
}


class Handler(BaseHTTPRequestHandler):
    server_version = "AlyDeskAiRelay/1.0"
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        # The request line + headers get a short deadline (slow-loris
        # must not hold a handler thread); route() widens it once the
        # headers are in, for bodies / long-poll / MCP waits.
        self._set_socket_timeout(self.cfg.header_timeout)

    def _set_socket_timeout(self, timeout: float) -> None:
        try:
            self.connection.settimeout(timeout)
        except OSError:
            pass

    def handle_one_request(self):
        # Also covers keep-alive: each subsequent request line + headers
        # on the same connection gets the short deadline again.
        self._set_socket_timeout(self.cfg.header_timeout)
        super().handle_one_request()

    def parse_request(self):
        if not super().parse_request():
            return False
        header_bytes = sum(len(k) + len(v) + 4
                           for k, v in self.headers.items())
        if len(self.headers) > MAX_HEADERS or header_bytes > MAX_HEADER_BYTES:
            self.send_error(431, "Request Header Fields Too Large")
            return False
        return True

    # -- plumbing --------------------------------------------------------
    @property
    def relay(self) -> Relay:
        return self.server.relay  # type: ignore[attr-defined]

    @property
    def cfg(self) -> Config:
        return self.relay.config

    def log_message(self, fmt, *args):  # keep stderr clean; audit log instead
        pass

    def client_ip(self) -> str:
        return resolve_client_ip(self.client_address[0], self.headers,
                                 self.cfg.trust_proxy,
                                 self.cfg.trusted_proxies)

    def base_url(self) -> str:
        if self.cfg.public_url:
            return self.cfg.public_url.rstrip("/")
        # Dev-only derivation (check_owner_config requires a pinned
        # public URL for any non-loopback / proxied deployment): never
        # reflect an arbitrary Host header into issuer/discovery URLs.
        # Only a loopback Host is honoured; anything else falls back to
        # the loopback bind address, and the scheme only comes from a
        # trusted proxy peer.
        scheme = resolve_forwarded_proto(
            self.client_address[0], self.headers, self.cfg.trust_proxy,
            self.cfg.trusted_proxies) or "http"
        host = (self.headers.get("Host") or "").strip()
        hostname = host
        port = None
        if host.startswith("["):
            end = host.find("]")
            hostname = host[1:end] if end > 0 else ""
            rest = host[end + 1:] if end > 0 else "?"
            if rest.startswith(":") and rest[1:].isdigit():
                port = int(rest[1:])
            elif rest:
                hostname = ""
        elif ":" in host:
            hostname, _, port_s = host.rpartition(":")
            port = int(port_s) if port_s.isdigit() else None
            if port is None:
                hostname = ""
        if (not is_loopback_host(hostname)
                or (port is not None and not (1 <= port <= 65535))):
            bind = self.cfg.host if is_loopback_host(self.cfg.host) else "127.0.0.1"
            authority = f"[{bind}]" if ":" in bind else bind
            return f"{scheme}://{authority}:{self.cfg.port}"
        return f"{scheme}://{host}"

    def send_bytes(self, status: int, body: bytes, content_type: str,
                   extra_headers: dict | None = None) -> None:
        self.send_response(status)
        for key, value in SECURITY_HEADERS.items():
            self.send_header(key, value)
        if self.base_url().startswith("https://"):
            self.send_header("Strict-Transport-Security",
                             "max-age=31536000; includeSubDomains")
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        for key, value in (extra_headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        if body and self.command != "HEAD":
            self.wfile.write(body)

    def send_json(self, status: int, obj, extra_headers: dict | None = None) -> None:
        self.send_bytes(status, json.dumps(obj).encode("utf-8"),
                        "application/json", extra_headers)

    def send_html(self, status: int, page: str,
                  extra_headers: dict | None = None) -> None:
        self.send_bytes(status, page.encode("utf-8"),
                        "text/html; charset=utf-8", extra_headers)

    def redirect(self, location: str, extra_headers: dict | None = None) -> None:
        headers = {"Location": location}
        headers.update(extra_headers or {})
        self.send_bytes(302, b"", "text/plain", headers)

    def read_body(self, cap: int) -> bytes | None:
        """Read exactly Content-Length bytes; None (after 4xx) on violation."""
        self._set_socket_timeout(BODY_TIMEOUT)
        if self.headers.get("Transfer-Encoding"):
            self.close_connection = True
            self.send_json(400, {"error": "chunked bodies not supported"},
                           {"Connection": "close"})
            return None
        try:
            length = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            self.close_connection = True
            self.send_json(400, {"error": "bad Content-Length"},
                           {"Connection": "close"})
            return None
        if length < 0 or length > cap:
            # Drain modest oversize bodies so the 413 reaches the client
            # cleanly; for huge declared bodies just close the connection
            # instead of reading attacker-controlled amounts of data.
            if 0 < length <= 8 * 1024 * 1024:
                remaining = length
                while remaining > 0:
                    chunk = self.rfile.read(min(remaining, 64 * 1024))
                    if not chunk:
                        break
                    remaining -= len(chunk)
            self.close_connection = True
            self.send_json(413, {"error": "request body too large"},
                           {"Connection": "close"})
            return None
        return self.rfile.read(length) if length else b""

    def read_json(self, cap: int = MAX_BODY_SMALL):
        raw = self.read_body(cap)
        if raw is None:
            return None
        try:
            value = json.loads(raw.decode("utf-8")) if raw else {}
        except (ValueError, UnicodeDecodeError):
            self.send_json(400, {"error": "invalid JSON"})
            return None
        if not isinstance(value, dict):
            self.send_json(400, {"error": "expected a JSON object"})
            return None
        return value

    def read_form(self, cap: int = MAX_BODY_SMALL) -> dict | None:
        raw = self.read_body(cap)
        if raw is None:
            return None
        parsed = urllib.parse.parse_qs(raw.decode("utf-8", "replace"),
                                       keep_blank_values=True)
        return {k: v[0] for k, v in parsed.items()}

    def rate_limited(self, bucket: str, key: str) -> bool:
        allowed, retry = self.relay.limiter.allow(bucket, key)
        if not allowed:
            self.send_json(429, {"error": "rate_limited",
                                 "error_description": "too many requests"},
                           {"Retry-After": str(retry)})
            self.relay.audit.log("rate_limited", bucket=bucket,
                                 key_hash=short_hash(key),
                                 ip_hash=short_hash(self.client_ip()))
        return not allowed

    def audit(self, event: str, **fields) -> None:
        fields.setdefault("ip_hash", short_hash(self.client_ip()))
        self.relay.audit.log(event, **fields)

    # -- cookies / sessions / CSRF ---------------------------------------
    def session_cookie_name(self) -> str:
        # __Host- pins the cookie to this exact host over HTTPS
        # (Secure + Path=/ + no Domain, all of which we set), so a
        # sibling subdomain cannot plant/overwrite the owner session.
        # It is only usable with Secure, hence the plain name in
        # loopback insecure-cookie dev mode.
        return ("__Host-alydeskai_session" if self.cfg.cookie_secure
                else "alydeskai_session")

    def login_csrf_cookie_name(self) -> str:
        return ("__Host-alydeskai_login_csrf" if self.cfg.cookie_secure
                else "alydeskai_login_csrf")

    def cookie_header(self, name: str, value: str, max_age: int) -> str:
        parts = [f"{name}={value}", "Path=/", "HttpOnly", "SameSite=Lax",
                 f"Max-Age={max_age}"]
        if self.cfg.cookie_secure or name.startswith("__Host-"):
            parts.append("Secure")
        return "; ".join(parts)

    def get_cookie(self, name: str) -> str:
        for part in (self.headers.get("Cookie") or "").split(";"):
            key, _, value = part.strip().partition("=")
            if key == name:
                return value
        return ""

    def current_session(self) -> tuple[str, dict] | tuple[None, None]:
        token = self.get_cookie(self.session_cookie_name())
        if not token:
            return None, None
        with self.relay.state.lock:
            record = self.relay.state.data["sessions"].get(sha256_hex(token))
            if not record or record["exp"] <= now():
                return None, None
            return token, dict(record)

    def step_up_fresh(self, session: dict) -> bool:
        """Approving pairing/consent needs a recent password login, so a
        stolen or unattended long-lived session cannot silently grant a
        new client or PC access to the desktop."""
        return now() - session.get("auth_time", 0) <= STEP_UP_TTL

    def check_csrf(self, form: dict, session: dict) -> bool:
        supplied = form.get("csrf_token", "")
        return bool(supplied) and hmac.compare_digest(supplied, session["csrf"])

    def page(self, title: str, body: str) -> str:
        return ("<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">"
                "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">"
                f"<title>{html.escape(title)} - AlyDeskAi Relay</title>"
                "<style>body{font-family:system-ui,sans-serif;max-width:26rem;"
                "margin:3rem auto;padding:0 1rem;line-height:1.5}"
                "input,button{font:inherit;padding:.5rem;width:100%;margin:.3rem 0;"
                "box-sizing:border-box}button{cursor:pointer}"
                ".err{color:#b00020}.muted{color:#666;font-size:.9em}</style>"
                f"</head><body><h1>{html.escape(title)}</h1>{body}</body></html>")

    @staticmethod
    def safe_next(value: str) -> str:
        if (value.startswith("/") and not value.startswith("//")
                and "\\" not in value and "\n" not in value and "\r" not in value):
            return value
        return "/pair"

    # -- routing -----------------------------------------------------------
    def do_GET(self):
        self.route("GET")

    def do_POST(self):
        self.route("POST")

    def do_DELETE(self):
        self.route("DELETE")

    def do_PUT(self):
        self.route("PUT")

    def route(self, method: str) -> None:
        # Headers are in: widen past the header deadline so long-poll /
        # MCP command waits and slow response writes are not cut.
        self._set_socket_timeout(
            max(75.0, self.cfg.command_timeout + 30,
                self.cfg.poll_max_timeout + 30))
        try:
            parsed = urllib.parse.urlparse(self.path)
            path = parsed.path.rstrip("/") or "/"
            query = {k: v[0] for k, v in
                     urllib.parse.parse_qs(parsed.query, keep_blank_values=True).items()}
            routes = {
                ("GET", "/"): self.root,
                ("GET", "/healthz"): self.healthz,
                ("GET", "/.well-known/oauth-authorization-server"): self.discovery_as,
                ("GET", "/.well-known/openid-configuration"): self.discovery_as,
                ("GET", "/.well-known/oauth-protected-resource"): self.discovery_pr,
                ("GET", "/.well-known/oauth-protected-resource/mcp"): self.discovery_pr,
                ("POST", "/register"): self.register,
                ("GET", "/authorize"): lambda: self.authorize_get(query),
                ("POST", "/authorize"): self.authorize_post,
                ("GET", "/login"): lambda: self.login_get(query),
                ("POST", "/login"): self.login_post,
                ("POST", "/logout"): self.logout_post,
                ("POST", "/token"): self.token,
                ("POST", "/revoke"): self.revoke,
                ("GET", "/pair"): self.pair_get,
                ("POST", "/pair"): self.pair_post,
                ("POST", "/pc/pair/start"): self.pc_pair_start,
                ("POST", "/pc/pair/status"): self.pc_pair_status,
                ("GET", "/pc/poll"): lambda: self.pc_poll(query),
                ("POST", "/pc/respond"): self.pc_respond,
                ("POST", "/mcp"): self.mcp,
            }
            handler = routes.get((method, path))
            if handler is None:
                if path == "/mcp":
                    # No server-initiated SSE stream: stateless relay.
                    self.send_json(405, {"error": "method not allowed; POST /mcp"},
                                   {"Allow": "POST"})
                else:
                    self.send_json(404, {"error": "not found"})
                return
            handler()
        except (BrokenPipeError, ConnectionResetError):
            pass
        except Exception as exc:  # never leak internals to the client
            self.audit("internal_error", error_type=type(exc).__name__)
            try:
                self.send_json(500, {"error": "internal error"})
            except Exception:
                pass

    # -- simple endpoints --------------------------------------------------
    def root(self):
        self.send_html(200, self.page("AlyDeskAi Relay",
            "<p>Remote MCP relay for a paired AlyDeskAi PC.</p>"
            "<p><a href=\"/pair\">Pair a PC</a> &middot; "
            "<a href=\"/login\">Owner login</a></p>"))

    def healthz(self):
        self.send_json(200, {"status": "ok"})

    def discovery_as(self):
        base = self.base_url()
        self.send_json(200, {
            "issuer": base,
            "authorization_endpoint": f"{base}/authorize",
            "token_endpoint": f"{base}/token",
            "registration_endpoint": f"{base}/register",
            "revocation_endpoint": f"{base}/revoke",
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported":
                ["none", "client_secret_basic", "client_secret_post"],
            "revocation_endpoint_auth_methods_supported":
                ["none", "client_secret_basic", "client_secret_post"],
            "scopes_supported": [SCOPE],
        })

    def discovery_pr(self):
        base = self.base_url()
        self.send_json(200, {
            "resource": f"{base}/mcp",
            "authorization_servers": [base],
            "scopes_supported": [SCOPE],
            "bearer_methods_supported": ["header"],
        })

    # -- dynamic client registration ---------------------------------------
    @staticmethod
    def valid_redirect_uri(uri: str) -> bool:
        if not isinstance(uri, str) or len(uri) > 2048 or "#" in uri:
            return False
        # No whitespace/control/backslash smuggling, and no userinfo:
        # https://gemini.example@evil.example must not look like Gemini
        # on the consent page.
        if any(c.isspace() or ord(c) < 0x20 or c == "\\" for c in uri):
            return False
        parsed = urllib.parse.urlparse(uri)
        if parsed.username or parsed.password or not parsed.hostname:
            return False
        if parsed.scheme == "https" and parsed.netloc:
            return True
        if parsed.scheme == "http" and parsed.hostname in (
                "localhost", "127.0.0.1", "::1"):
            return True
        return False

    def register(self):
        if self.rate_limited("register_ip", self.client_ip()):
            return
        body = self.read_json()
        if body is None:
            return
        redirect_uris = body.get("redirect_uris")
        if (not isinstance(redirect_uris, list) or not redirect_uris
                or len(redirect_uris) > 10
                or not all(self.valid_redirect_uri(u) for u in redirect_uris)):
            self.send_json(400, {"error": "invalid_redirect_uri",
                                 "error_description": "redirect_uris must be https "
                                 "(http only for localhost) without fragments"})
            return
        grant_types = body.get("grant_types") or ["authorization_code", "refresh_token"]
        response_types = body.get("response_types") or ["code"]
        if not (isinstance(grant_types, list)
                and all(isinstance(g, str) for g in grant_types)
                and isinstance(response_types, list)
                and all(isinstance(r, str) for r in response_types)):
            self.send_json(400, {"error": "invalid_client_metadata"})
            return
        if "authorization_code" not in grant_types or "code" not in response_types:
            self.send_json(400, {"error": "invalid_client_metadata"})
            return
        auth_method = body.get("token_endpoint_auth_method") or "none"
        if auth_method not in ("none", "client_secret_basic", "client_secret_post"):
            self.send_json(400, {"error": "invalid_client_metadata"})
            return
        name = str(body.get("client_name") or "MCP client")[:120]
        client_id = "mdr_client_" + secrets.token_urlsafe(18)
        secret = None
        with self.relay.state.lock:
            clients = self.relay.state.data["clients"]
            if len(clients) >= MAX_CLIENTS:
                # DCR is unauthenticated: an attacker must not be able to
                # permanently fill the registry and lock out the real
                # client. Evict never-authorized registrations older than
                # UNUSED_CLIENT_TTL (a real client authorizes minutes
                # after registering); authorized clients are never evicted
                # here -- the owner revokes those at /pair.
                stale = [cid for cid, rec in clients.items()
                         if not rec.get("authorized")
                         and rec.get("created", 0) < now() - UNUSED_CLIENT_TTL]
                for cid in stale:
                    del clients[cid]
            if len(clients) >= MAX_CLIENTS:
                self.send_json(400, {"error": "too_many_clients",
                                     "error_description": "client registry full; "
                                     "revoke a client at /pair"})
                return
            record = {"redirect_uris": redirect_uris, "name": name,
                      "auth_method": auth_method, "created": now(),
                      "authorized": False, "secret_hash": ""}
            if auth_method != "none":
                secret = "mdr_cs_" + secrets.token_urlsafe(32)
                record["secret_hash"] = sha256_hex(secret)
            clients[client_id] = record
            self.relay.state.save_locked()
        response = {"client_id": client_id, "client_id_issued_at": int(now()),
                    "redirect_uris": redirect_uris, "client_name": name,
                    "grant_types": grant_types, "response_types": response_types,
                    "token_endpoint_auth_method": auth_method, "scope": SCOPE}
        if secret:
            response["client_secret"] = secret
            response["client_secret_expires_at"] = 0
        self.audit("client_registered", client_hash=short_hash(client_id))
        self.send_json(201, response)

    # -- owner login / logout ------------------------------------------------
    def login_get(self, query: dict, error: str = ""):
        nxt = self.safe_next(query.get("next", "/pair"))
        csrf = secrets.token_urlsafe(24)
        err = f"<p class=\"err\">{html.escape(error)}</p>" if error else ""
        body = (f"{err}<form method=\"post\" action=\"/login\">"
                f"<input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">"
                f"<input type=\"hidden\" name=\"next\" value=\"{html.escape(nxt, quote=True)}\">"
                "<label>Username<input name=\"username\" autocomplete=\"username\" required></label>"
                "<label>Password<input name=\"password\" type=\"password\" "
                "autocomplete=\"current-password\" required></label>"
                "<button type=\"submit\">Log in</button></form>")
        self.send_html(200, self.page("Owner login", body),
                       {"Set-Cookie": self.cookie_header(self.login_csrf_cookie_name(), csrf, 600)})

    def login_post(self):
        if self.rate_limited("login_ip", self.client_ip()):
            return
        form = self.read_form()
        if form is None:
            return
        cookie_csrf = self.get_cookie(self.login_csrf_cookie_name())
        if not cookie_csrf or not hmac.compare_digest(
                form.get("csrf_token", ""), cookie_csrf):
            self.send_html(400, self.page("Bad request", "<p class=\"err\">CSRF check failed.</p>"))
            return
        username_ok = hmac.compare_digest(form.get("username", ""),
                                          self.cfg.owner_username)
        # Always run the password check to avoid a username timing oracle.
        password_ok = self.cfg.verify_owner_password(form.get("password", ""))
        if not (username_ok and password_ok):
            self.audit("login_failed")
            self.login_get({"next": form.get("next", "/pair")},
                           "Invalid username or password.")
            return
        session_token = secrets.token_urlsafe(32)
        csrf = secrets.token_urlsafe(24)
        # Rotate: any session presented with the login (e.g. the stale
        # one being stepped up, or a fixated one) dies here.
        presented = self.get_cookie(self.session_cookie_name())
        with self.relay.state.lock:
            sessions = self.relay.state.data["sessions"]
            if presented:
                sessions.pop(sha256_hex(presented), None)
            sessions = {k: v for k, v in sessions.items()
                        if v.get("exp", 0) > now()}
            self.relay.state.data["sessions"] = sessions
            # Bound live sessions: evict oldest first so repeated
            # logins cannot grow state (or keep stolen sessions alive
            # in an ever-longer list) without limit.
            while len(sessions) >= MAX_SESSIONS:
                oldest = min(
                    sessions,
                    key=lambda k: sessions[k].get(
                        "created", sessions[k].get("auth_time", 0)))
                del sessions[oldest]
            sessions[sha256_hex(session_token)] = {
                "exp": now() + SESSION_TTL, "csrf": csrf,
                "auth_time": now(), "created": now()}
            self.relay.state.save_locked()
        self.audit("login_ok")
        self.redirect(self.safe_next(form.get("next", "/pair")),
                      {"Set-Cookie": self.cookie_header(
                          self.session_cookie_name(), session_token,
                          SESSION_TTL)})

    def logout_post(self):
        token, session = self.current_session()
        form = self.read_form()
        if form is None:
            return
        if session and self.check_csrf(form, session):
            with self.relay.state.lock:
                self.relay.state.data["sessions"].pop(sha256_hex(token), None)
                self.relay.state.save_locked()
            self.audit("logout")
        self.redirect("/login", {"Set-Cookie": self.cookie_header(
            self.session_cookie_name(), "", 0)})

    # -- OAuth authorize + consent -------------------------------------------
    def validate_authorize_params(self, params: dict):
        """Return (client_record, error_code, error_description).

        client_record is None when the error must NOT be redirected
        (unknown client or unregistered redirect_uri: open-redirect guard).
        """
        with self.relay.state.lock:
            client = self.relay.state.data["clients"].get(params.get("client_id", ""))
            client = dict(client) if client else None
        if not client:
            return None, "invalid_client", "unknown client_id"
        if params.get("redirect_uri") not in client["redirect_uris"]:
            return None, "invalid_request", "redirect_uri not registered"
        if params.get("response_type") != "code":
            return client, "unsupported_response_type", "only response_type=code"
        challenge = params.get("code_challenge", "")
        if not challenge or params.get("code_challenge_method") != "S256":
            return client, "invalid_request", "PKCE S256 code_challenge required"
        if not re.fullmatch(r"[A-Za-z0-9_-]{43,128}", challenge):
            return client, "invalid_request", "malformed code_challenge"
        scope = params.get("scope") or SCOPE
        if set(scope.split()) - {SCOPE}:
            return client, "invalid_scope", f"only scope '{SCOPE}' is supported"
        return client, "", ""

    def authorize_error_redirect(self, params: dict, error: str, description: str):
        query = {"error": error, "error_description": description}
        if params.get("state"):
            query["state"] = params["state"]
        sep = "&" if "?" in params["redirect_uri"] else "?"
        self.redirect(params["redirect_uri"] + sep + urllib.parse.urlencode(query))

    def authorize_get(self, query: dict):
        if self.rate_limited("authorize_ip", self.client_ip()):
            return
        client, error, description = self.validate_authorize_params(query)
        if error:
            if client is None:
                self.send_html(400, self.page("Authorization error",
                    f"<p class=\"err\">{html.escape(error)}: "
                    f"{html.escape(description)}</p>"))
            else:
                self.authorize_error_redirect(query, error, description)
            return
        token, session = self.current_session()
        if not session:
            nxt = "/authorize?" + urllib.parse.urlencode(query)
            self.redirect("/login?next=" + urllib.parse.quote(nxt, safe=""))
            return
        self.consent_page(query, client, session)

    def consent_page(self, params: dict, client: dict, session: dict):
        hidden = "".join(
            f"<input type=\"hidden\" name=\"{html.escape(k, quote=True)}\" "
            f"value=\"{html.escape(params.get(k, ''), quote=True)}\">"
            for k in ("client_id", "redirect_uri", "response_type", "scope",
                      "state", "code_challenge", "code_challenge_method"))
        body = (
            f"<p><strong>{html.escape(client['name'])}</strong> is asking to "
            f"control your paired AlyDeskAi PC through this relay "
            f"(scope: {html.escape(params.get('scope') or SCOPE)}).</p>"
            f"<p class=\"err\">The name above is self-declared by whoever "
            f"registered this client -- anyone can register a client calling "
            f"itself \"Gemini\". Only approve if you just started this "
            f"connection yourself and the redirect address below is the "
            f"service you expect.</p>"
            f"<p class=\"muted\">After approval you will be sent to "
            f"{html.escape(params['redirect_uri'])}. Access tokens last "
            f"1 hour and the PC asks you to confirm remote screenshots and "
            f"actions on its own screen by default.</p>"
            "<form method=\"post\" action=\"/authorize\">"
            f"<input type=\"hidden\" name=\"csrf_token\" value=\"{session['csrf']}\">"
            f"{hidden}"
            "<button type=\"submit\" name=\"decision\" value=\"approve\">Approve</button>"
            "<button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button>"
            "</form>")
        self.send_html(200, self.page("Authorize client", body))

    def authorize_post(self):
        if self.rate_limited("authorize_ip", self.client_ip()):
            return
        token, session = self.current_session()
        if not session:
            self.redirect("/login?next=/pair")
            return
        form = self.read_form()
        if form is None:
            return
        if not self.check_csrf(form, session):
            self.send_html(400, self.page("Bad request",
                                          "<p class=\"err\">CSRF check failed.</p>"))
            return
        client, error, description = self.validate_authorize_params(form)
        if error:
            if client is None:
                self.send_html(400, self.page("Authorization error",
                    f"<p class=\"err\">{html.escape(error)}: "
                    f"{html.escape(description)}</p>"))
            else:
                self.authorize_error_redirect(form, error, description)
            return
        if form.get("decision") != "approve":
            self.audit("consent_denied", client_hash=short_hash(form["client_id"]))
            self.authorize_error_redirect(form, "access_denied",
                                          "owner denied the request")
            return
        if not self.step_up_fresh(session):
            self.audit("consent_step_up_required",
                       client_hash=short_hash(form["client_id"]))
            nxt = "/authorize?" + urllib.parse.urlencode(
                {k: form.get(k, "") for k in
                 ("client_id", "redirect_uri", "response_type", "scope",
                  "state", "code_challenge", "code_challenge_method")})
            self.redirect("/login?next=" + urllib.parse.quote(nxt, safe=""))
            return
        code = "mdr_code_" + secrets.token_urlsafe(32)
        with self.relay.state.lock:
            approved_client = self.relay.state.data["clients"].get(form["client_id"])
            if approved_client is not None:
                approved_client["authorized"] = True
            self.relay.state.data["codes"][sha256_hex(code)] = {
                "client_id": form["client_id"],
                "redirect_uri": form["redirect_uri"],
                "challenge": form["code_challenge"],
                "scope": form.get("scope") or SCOPE,
                "exp": now() + AUTH_CODE_TTL, "used": False}
            self.relay.state.save_locked()
        self.audit("consent_approved", client_hash=short_hash(form["client_id"]))
        query = {"code": code}
        if form.get("state"):
            query["state"] = form["state"]
        sep = "&" if "?" in form["redirect_uri"] else "?"
        self.redirect(form["redirect_uri"] + sep + urllib.parse.urlencode(query))

    # -- OAuth token + revoke --------------------------------------------------
    def authenticate_client(self, form: dict) -> tuple[str, dict] | tuple[None, None]:
        """Resolve client auth (none / client_secret_basic / _post)."""
        client_id = form.get("client_id", "")
        secret = form.get("client_secret", "")
        auth = self.headers.get("Authorization", "")
        if auth.startswith("Basic "):
            try:
                decoded = base64.b64decode(auth[6:], validate=True).decode("utf-8")
                basic_id, _, basic_secret = decoded.partition(":")
                client_id = urllib.parse.unquote(basic_id)
                secret = urllib.parse.unquote(basic_secret)
            except (ValueError, UnicodeDecodeError):
                return None, None
        with self.relay.state.lock:
            client = self.relay.state.data["clients"].get(client_id)
            client = dict(client) if client else None
        if not client:
            return None, None
        if client["auth_method"] == "none":
            return client_id, client
        if secret and hmac.compare_digest(sha256_hex(secret),
                                          client["secret_hash"]):
            return client_id, client
        return None, None

    def oauth_error(self, status: int, error: str, description: str):
        self.send_json(status, {"error": error, "error_description": description})

    def token(self):
        if self.rate_limited("token_ip", self.client_ip()):
            return
        form = self.read_form()
        if form is None:
            return
        client_id, client = self.authenticate_client(form)
        if not client:
            self.audit("token_client_auth_failed")
            self.oauth_error(401, "invalid_client", "client authentication failed")
            return
        grant = form.get("grant_type", "")
        if grant == "authorization_code":
            self.token_from_code(form, client_id)
        elif grant == "refresh_token":
            self.token_from_refresh(form, client_id)
        else:
            self.oauth_error(400, "unsupported_grant_type",
                             "use authorization_code or refresh_token")

    def token_from_code(self, form: dict, client_id: str):
        code = form.get("code", "")
        verifier = form.get("code_verifier", "")
        with self.relay.state.lock:
            record = self.relay.state.data["codes"].get(sha256_hex(code)) if code else None
            if (not record or record["used"] or record["exp"] <= now()
                    or record["client_id"] != client_id
                    or form.get("redirect_uri") != record["redirect_uri"]):
                self.audit("token_code_rejected",
                           client_hash=short_hash(client_id))
                self.oauth_error(400, "invalid_grant",
                                 "authorization code invalid, expired, or mismatched")
                return
            # Burn the code on any redemption attempt past this point so a
            # guessed verifier cannot be retried against the same code.
            record["used"] = True
            challenge_ok = (
                re.fullmatch(r"[A-Za-z0-9\-._~]{43,128}", verifier or "") is not None
                and hmac.compare_digest(
                    b64url(hashlib.sha256(verifier.encode("ascii")).digest()),
                    record["challenge"]))
            if not challenge_ok:
                self.relay.state.save_locked()
                self.audit("token_pkce_failed", client_hash=short_hash(client_id))
                self.oauth_error(400, "invalid_grant", "PKCE verification failed")
                return
            tokens = self.relay.issue_tokens_locked(client_id, record["scope"])
            self.relay.state.save_locked()
        self.audit("token_issued", grant="authorization_code",
                   client_hash=short_hash(client_id))
        self.send_json(200, tokens)

    def token_from_refresh(self, form: dict, client_id: str):
        presented = form.get("refresh_token", "")
        with self.relay.state.lock:
            record = (self.relay.state.data["refresh_tokens"].get(sha256_hex(presented))
                      if presented else None)
            if not record or record["client_id"] != client_id or record["exp"] <= now():
                self.oauth_error(400, "invalid_grant", "refresh token invalid or expired")
                return
            family_created = record.get("family_created")
            if family_created and now() - family_created > REFRESH_FAMILY_TTL:
                self.relay.revoke_family_locked(record["family"])
                self.relay.state.save_locked()
                self.audit("refresh_family_expired",
                           client_hash=short_hash(client_id))
                self.oauth_error(400, "invalid_grant",
                                 "refresh token family expired; re-authorize")
                return
            if record["used"] or record.get("revoked"):
                # Rotation reuse: treat as token theft, kill the whole family.
                self.relay.revoke_family_locked(record["family"])
                self.relay.state.save_locked()
                self.audit("refresh_reuse_family_revoked",
                           client_hash=short_hash(client_id))
                self.oauth_error(400, "invalid_grant",
                                 "refresh token reuse detected; family revoked")
                return
            record["used"] = True
            tokens = self.relay.issue_tokens_locked(
                client_id, record["scope"], family=record["family"])
            self.relay.state.save_locked()
        self.audit("token_issued", grant="refresh_token",
                   client_hash=short_hash(client_id))
        self.send_json(200, tokens)

    def revoke(self):
        if self.rate_limited("token_ip", self.client_ip()):
            return
        form = self.read_form()
        if form is None:
            return
        # RFC 7009: always 200, even for unknown tokens -- but only an
        # authenticated client may revoke, and only its own tokens.
        # (Previously a missing/failed client auth still revoked, so
        # anyone holding a token string -- or guessing the endpoint
        # with a confidential client's token -- could kill it without
        # proving they are that client; for public clients the
        # client_id itself must match the token's owner.)
        client_id, _client = self.authenticate_client(form)
        presented = form.get("token", "")
        if presented:
            digest = sha256_hex(presented)
            revoked = False
            with self.relay.state.lock:
                d = self.relay.state.data
                access = d["access_tokens"].get(digest)
                refresh = d["refresh_tokens"].get(digest)
                if client_id is not None and access \
                        and access["client_id"] == client_id:
                    del d["access_tokens"][digest]
                    revoked = True
                    kind = "access"
                elif client_id is not None and refresh \
                        and refresh["client_id"] == client_id:
                    self.relay.revoke_family_locked(refresh["family"])
                    revoked = True
                    kind = "refresh_family"
                if revoked:
                    self.relay.state.save_locked()
            if revoked:
                self.audit("token_revoked", kind=kind)
            elif access or refresh:
                self.audit("token_revoke_rejected",
                           client_hash=short_hash(client_id or "?"))
        self.send_json(200, {})

    # -- PC pairing (owner side) ---------------------------------------------
    def pair_get(self, error: str = "", notice: str = ""):
        token, session = self.current_session()
        if not session:
            self.redirect("/login?next=/pair")
            return
        with self.relay.state.lock:
            devices = dict(self.relay.state.data["devices"])
            clients = dict(self.relay.state.data["clients"])
            pending = [p for p in self.relay.state.data["pairings"].values()
                       if p["status"] == "pending" and p["exp"] > now()]
        msg = ""
        if error:
            msg += f"<p class=\"err\">{html.escape(error)}</p>"
        if notice:
            msg += f"<p>{html.escape(notice)}</p>"
        pending_html = ""
        if pending:
            items = "".join(
                f"<li>{html.escape(p.get('name') or p['device_id'])} "
                f"({html.escape(p['device_id'])})</li>" for p in pending)
            pending_html = f"<p>Waiting to pair:</p><ul>{items}</ul>"
        device_rows = ""
        for device_id, device in sorted(devices.items()):
            online = self.relay.device_online(device_id)
            device_rows += (
                f"<li>{html.escape(device.get('name') or device_id)} "
                f"({html.escape(device_id)}) - {'online' if online else 'offline'}"
                "<form method=\"post\" action=\"/pair\" style=\"display:inline\">"
                f"<input type=\"hidden\" name=\"csrf_token\" value=\"{session['csrf']}\">"
                "<input type=\"hidden\" name=\"action\" value=\"revoke_device\">"
                f"<input type=\"hidden\" name=\"device_id\" value=\"{html.escape(device_id, quote=True)}\">"
                "<button type=\"submit\" style=\"width:auto\">Revoke</button></form></li>")
        devices_html = (f"<h2>Paired PCs</h2><ul>{device_rows}</ul>"
                        if device_rows else "<p class=\"muted\">No PC paired yet.</p>")
        client_rows = ""
        for client_id, client in sorted(
                clients.items(), key=lambda kv: kv[1].get("created", 0)):
            hosts = ", ".join(sorted({
                urllib.parse.urlparse(u).netloc
                for u in client.get("redirect_uris", [])}))
            state_word = "authorized" if client.get("authorized") else "never authorized"
            client_rows += (
                f"<li>{html.escape(client.get('name') or client_id)} "
                f"({html.escape(hosts)}; {state_word})"
                "<form method=\"post\" action=\"/pair\" style=\"display:inline\">"
                f"<input type=\"hidden\" name=\"csrf_token\" value=\"{session['csrf']}\">"
                "<input type=\"hidden\" name=\"action\" value=\"revoke_client\">"
                f"<input type=\"hidden\" name=\"client_id\" value=\"{html.escape(client_id, quote=True)}\">"
                "<button type=\"submit\" style=\"width:auto\">Revoke</button></form></li>")
        clients_html = (f"<h2>Registered clients</h2><ul>{client_rows}</ul>"
                        "<p class=\"muted\">Revoking a client deletes it and "
                        "all its access/refresh tokens immediately.</p>"
                        if client_rows else "")
        body = (
            f"{msg}{pending_html}"
            "<p>Start pairing on the PC, then type the short code it shows:</p>"
            "<form method=\"post\" action=\"/pair\">"
            f"<input type=\"hidden\" name=\"csrf_token\" value=\"{session['csrf']}\">"
            "<label>Pairing code<input name=\"code\" autocomplete=\"off\" "
            "placeholder=\"XXXX-XXXX\" required></label>"
            "<button type=\"submit\" name=\"action\" value=\"approve\">Approve pairing</button>"
            "<button type=\"submit\" name=\"action\" value=\"deny\">Deny</button>"
            "</form>"
            f"{devices_html}{clients_html}"
            "<form method=\"post\" action=\"/logout\">"
            f"<input type=\"hidden\" name=\"csrf_token\" value=\"{session['csrf']}\">"
            "<button type=\"submit\">Log out</button></form>")
        self.send_html(200, self.page("Pair a PC", body))

    def pair_post(self):
        token, session = self.current_session()
        if not session:
            self.redirect("/login?next=/pair")
            return
        if self.rate_limited("pair_approve", self.client_ip()):
            return
        form = self.read_form()
        if form is None:
            return
        if not self.check_csrf(form, session):
            self.send_html(400, self.page("Bad request",
                                          "<p class=\"err\">CSRF check failed.</p>"))
            return
        action = form.get("action", "")
        # Strict allowlist: anything else is rejected outright. The
        # fall-through below used to treat every non-"deny" action as
        # an approval, and the step-up check only named the known
        # actions -- so action=<anything-else> with a valid code
        # approved pairing from a stale session, bypassing step-up.
        if action not in ("approve", "deny",
                          "revoke_device", "revoke_client"):
            self.audit("pair_unknown_action", action=action[:40])
            self.send_html(400, self.page(
                "Bad request", "<p class=\"err\">Unknown action.</p>"))
            return
        if action in ("approve", "revoke_device", "revoke_client") \
                and not self.step_up_fresh(session):
            self.audit("pair_step_up_required", action=action)
            self.redirect("/login?next=/pair")
            return
        if action == "revoke_client":
            client_id = form.get("client_id", "")
            with self.relay.state.lock:
                d = self.relay.state.data
                removed = d["clients"].pop(client_id, None)
                if removed:
                    d["access_tokens"] = {
                        k: v for k, v in d["access_tokens"].items()
                        if v.get("client_id") != client_id}
                    d["refresh_tokens"] = {
                        k: v for k, v in d["refresh_tokens"].items()
                        if v.get("client_id") != client_id}
                    d["codes"] = {
                        k: v for k, v in d["codes"].items()
                        if v.get("client_id") != client_id}
                    self.relay.state.save_locked()
            self.audit("client_revoked", client_hash=short_hash(client_id))
            self.pair_get(notice="Client revoked; its tokens are dead."
                          if removed else "Unknown client.")
            return
        if action == "revoke_device":
            device_id = form.get("device_id", "")
            with self.relay.state.lock:
                removed = self.relay.state.data["devices"].pop(device_id, None)
                if removed:
                    self.relay.state.save_locked()
            if removed:
                # Queued commands for a revoked PC fail now instead of
                # being delivered to a poll that started before revoke.
                self.relay.queue.cancel_device(
                    device_id, "Paired PC was revoked by the owner.")
            self.audit("device_revoked", device_hash=short_hash(device_id))
            self.pair_get(notice="Device revoked." if removed else "Unknown device.")
            return
        code = re.sub(r"[^A-Za-z0-9]", "", form.get("code", "")).upper()
        if len(code) != 8:
            self.pair_get(error="Enter the 8-character code shown on the PC.")
            return
        matched = None
        with self.relay.state.lock:
            for pairing in self.relay.state.data["pairings"].values():
                if pairing["status"] != "pending" or pairing["exp"] <= now():
                    continue
                candidate = sha256_hex(f"{code}:{pairing['device_id']}")
                if hmac.compare_digest(candidate, pairing["code_hash"]):
                    matched = pairing
                    break
            if matched is None:
                self.audit("pair_code_rejected")
                self.pair_get(error="Code not recognised or expired. "
                                    "Start pairing on the PC again.")
                return
            if action == "deny":
                matched["status"] = "denied"
                self.relay.state.save_locked()
                self.audit("pair_denied",
                           device_hash=short_hash(matched["device_id"]))
                self.pair_get(notice="Pairing denied.")
                return
            assert action == "approve"  # allowlist above; deny returned
            devices = self.relay.state.data["devices"]
            if matched["device_id"] not in devices and len(devices) >= MAX_DEVICES:
                self.pair_get(error=f"At most {MAX_DEVICES} PCs can be paired; "
                                    "revoke one first.")
                return
            devices[matched["device_id"]] = {
                "secret_hash": matched["secret_hash"],
                "name": matched.get("name", ""),
                "paired_at": now(), "last_seen": 0}
            matched["status"] = "approved"
            self.relay.state.save_locked()
            device_id = matched["device_id"]
        self.audit("pair_approved", device_hash=short_hash(device_id))
        self.pair_get(notice=f"Paired {device_id}. The PC can now poll for commands.")

    # -- PC side: pairing, long-poll, respond --------------------------------
    def pc_pair_start(self):
        if self.rate_limited("pair_start", self.client_ip()):
            return
        body = self.read_json()
        if body is None:
            return
        device_id = str(body.get("device_id") or "")
        secret = str(body.get("device_secret") or "")
        name = str(body.get("device_name") or "")[:80]
        if not DEVICE_ID_RE.match(device_id):
            self.send_json(400, {"error": "invalid device_id"})
            return
        if len(secret) < MIN_DEVICE_SECRET_LEN:
            self.send_json(400, {"error": f"device_secret must be at least "
                                          f"{MIN_DEVICE_SECRET_LEN} characters; "
                                          "generate one with: relay.py gen-secret"})
            return
        with self.relay.state.lock:
            existing = self.relay.state.data["devices"].get(device_id)
            if existing:
                if hmac.compare_digest(sha256_hex(secret), existing["secret_hash"]):
                    self.send_json(200, {"status": "already_paired"})
                else:
                    self.audit("pair_start_conflict",
                               device_hash=short_hash(device_id))
                    self.send_json(409, {"error": "device_id already paired with "
                                                  "a different secret; owner must "
                                                  "revoke it at /pair first"})
                return
            # Replace any earlier pending pairing for this device.
            pairings = self.relay.state.data["pairings"]
            pending_count = sum(1 for v in pairings.values()
                                if v["status"] == "pending" and v["exp"] > now()
                                and v["device_id"] != device_id)
            if pending_count >= MAX_PENDING_PAIRINGS:
                self.audit("pair_start_pending_cap")
                self.send_json(429, {"error": "too many pending pairings; "
                                              "try again shortly"})
                return
            for pid in [k for k, v in pairings.items()
                        if v["device_id"] == device_id and v["status"] == "pending"]:
                del pairings[pid]
            code = "".join(secrets.choice(PAIR_ALPHABET) for _ in range(8))
            pairings[uuid.uuid4().hex] = {
                "code_hash": sha256_hex(f"{code}:{device_id}"),
                "device_id": device_id, "name": name,
                "secret_hash": sha256_hex(secret),
                "exp": now() + PAIRING_TTL, "status": "pending",
                "created": now()}
            self.relay.state.save_locked()
        self.audit("pair_started", device_hash=short_hash(device_id))
        self.send_json(200, {"status": "pending",
                             "pairing_code": f"{code[:4]}-{code[4:]}",
                             "expires_in": PAIRING_TTL, "poll_interval": 3})

    def pc_pair_status(self):
        if self.rate_limited("pc_ip", self.client_ip()):
            return
        body = self.read_json()
        if body is None:
            return
        device_id = str(body.get("device_id") or "")
        secret = str(body.get("device_secret") or "")
        if self.relay.authenticate_device(device_id, secret):
            self.send_json(200, {"status": "approved"})
            return
        with self.relay.state.lock:
            matches = [p for p in self.relay.state.data["pairings"].values()
                       if p["device_id"] == device_id
                       and hmac.compare_digest(sha256_hex(secret), p["secret_hash"])]
        if not matches:
            self.send_json(404, {"status": "not_found"})
            return
        pairing = max(matches, key=lambda p: p["created"])
        if pairing["exp"] <= now() and pairing["status"] == "pending":
            self.send_json(200, {"status": "expired"})
        else:
            self.send_json(200, {"status": pairing["status"]})

    def pc_credentials(self) -> tuple[str, str]:
        device_id = self.headers.get("X-Device-Id", "")
        auth = self.headers.get("Authorization", "")
        secret = auth[7:] if auth.startswith("Bearer ") else ""
        return device_id, secret

    def pc_poll(self, query: dict):
        device_id, secret = self.pc_credentials()
        if self.rate_limited("pc_ip", self.client_ip()):
            return
        # Authenticate before the per-device limit: keying that bucket
        # on the unauthenticated X-Device-Id header let anyone exhaust
        # a victim PC's quota (and mint limiter keys) without its secret.
        if not self.relay.authenticate_device(device_id, secret):
            self.audit("pc_poll_auth_failed",
                       device_hash=short_hash(device_id or "?"))
            self.send_json(401, {"error": "device not paired or bad secret"})
            return
        if self.rate_limited("pc_device", device_id):
            return
        try:
            timeout = float(query.get("timeout", self.cfg.poll_max_timeout))
        except ValueError:
            timeout = self.cfg.poll_max_timeout
        timeout = max(0.0, min(timeout, self.cfg.poll_max_timeout))
        with self.relay.pollers_lock:
            if self.relay.pollers[device_id] >= MAX_POLLERS_PER_DEVICE:
                self.audit("pc_poll_too_many_pollers",
                           device_hash=short_hash(device_id))
                self.send_json(429, {"error": "too many concurrent polls "
                                              "for this device"})
                return
            self.relay.pollers[device_id] += 1
        try:
            cmd = self.relay.queue.poll(device_id, timeout)
        finally:
            with self.relay.pollers_lock:
                self.relay.pollers[device_id] -= 1
        with self.relay.state.lock:
            device = self.relay.state.data["devices"].get(device_id)
            if device:
                device["last_seen"] = now()
        if cmd is None:
            self.send_bytes(204, b"", "application/json")
            return
        # Re-authenticate at delivery time: the device may have been
        # revoked while this poll was waiting, and a revoked PC must
        # not receive the command (its arguments included).
        if not self.relay.authenticate_device(device_id, secret):
            self.relay.queue.cancel(
                cmd, "Paired PC was revoked by the owner.")
            self.audit("pc_poll_revoked_delivery_blocked",
                       device_hash=short_hash(device_id))
            self.send_json(401, {"error": "device not paired or bad secret"})
            return
        try:
            self.send_json(200, {"command": {
                "command_id": cmd.command_id, "nonce": cmd.nonce,
                "method": cmd.method, "params": cmd.params,
                "expires_at": int(cmd.expires)}})
        except (BrokenPipeError, ConnectionResetError, OSError):
            # The poller vanished mid-delivery; hand the command to the
            # next poll instead of losing it until expiry.
            self.relay.queue.undeliver(cmd)
            raise

    def pc_respond(self):
        device_id, secret = self.pc_credentials()
        if self.rate_limited("pc_ip", self.client_ip()):
            return
        # Authenticate before the per-device limit (see pc_poll).
        if not self.relay.authenticate_device(device_id, secret):
            self.audit("pc_respond_auth_failed",
                       device_hash=short_hash(device_id or "?"))
            self.send_json(401, {"error": "device not paired or bad secret"})
            return
        if self.rate_limited("pc_device", device_id):
            return
        body = self.read_json(cap=MAX_BODY_PC_RESPOND)
        if body is None:
            return
        command_id = str(body.get("command_id") or "")
        nonce = str(body.get("nonce") or "")
        result, error = body.get("result"), body.get("error")
        if (result is None) == (error is None):
            self.send_json(400, {"error": "provide exactly one of result/error"})
            return
        if error is not None and not (isinstance(error, dict)
                                      and isinstance(error.get("code"), int)
                                      and isinstance(error.get("message"), str)):
            self.send_json(400, {"error": "error must be {code:int, message:str}"})
            return
        # Size cap on the serialized payload (screenshot minimisation).
        # An oversized answer still completes the command -- with an error
        # for the MCP client -- instead of leaving it to time out.
        payload_size = len(json.dumps(result if error is None else error).encode())
        with self.relay.queue.cond:
            cmd = self.relay.queue.pending.get(command_id)
            observe = bool(cmd and is_observe_call(cmd.method, cmd.params))
        cap = MAX_OBSERVE_RESPONSE if observe else MAX_PC_RESPONSE
        if payload_size > cap:
            status, message = self.relay.queue.respond(
                device_id, command_id, nonce, None,
                {"code": -32003,
                 "message": f"PC response too large ({payload_size} bytes > "
                            f"{cap}); observe at a smaller max_size"})
            self.audit("pc_response_too_large", size=payload_size, cap=cap,
                       device_hash=short_hash(device_id))
            self.send_json(413 if status == 200 else status,
                           {"error": "response too large" if status == 200 else message})
            return
        status, message = self.relay.queue.respond(
            device_id, command_id, nonce, result, error)
        if status != 200:
            self.audit("pc_respond_rejected", status=status,
                       device_hash=short_hash(device_id))
            self.send_json(status, {"error": message})
            return
        self.audit("pc_respond_ok", size=payload_size,
                   device_hash=short_hash(device_id))
        self.send_json(200, {"status": "ok"})

    # -- MCP endpoint ----------------------------------------------------------
    def mcp_unauthorized(self):
        base = self.base_url()
        self.send_json(401, {"error": "invalid_token",
                             "error_description": "Bearer access token required"},
                       {"WWW-Authenticate":
                        f'Bearer resource_metadata="{base}/.well-known/'
                        f'oauth-protected-resource", scope="{SCOPE}"'})

    def mcp(self):
        if self.rate_limited("mcp_ip", self.client_ip()):
            return
        auth = self.headers.get("Authorization", "")
        token = auth[7:] if auth.startswith("Bearer ") else ""
        record = self.relay.validate_access_token(token)
        if not record or SCOPE not in record["scope"].split():
            self.audit("mcp_auth_failed")
            self.mcp_unauthorized()
            return
        if self.rate_limited("mcp_token", short_hash(token)):
            return
        # Accept (and ignore) Mcp-Session-Id / MCP-Protocol-Version headers:
        # the relay is stateless; the PC agent owns the local MCP session.
        body = self.read_json(cap=MAX_BODY_MCP)
        if body is None:
            return
        method = body.get("method")
        request_id = body.get("id")
        params = body.get("params") or {}
        if body.get("jsonrpc") != "2.0" or not isinstance(method, str) \
                or not isinstance(params, dict):
            self.send_json(400, {"jsonrpc": "2.0", "id": request_id,
                                 "error": {"code": -32600,
                                           "message": "Invalid Request"}})
            return
        if request_id is None:
            # Notification (e.g. notifications/initialized): accept, no reply.
            self.audit("mcp_notification", method=method[:80])
            self.send_bytes(202, b"", "application/json")
            return

        def reply(result=None, error=None, status=200):
            payload = {"jsonrpc": "2.0", "id": request_id}
            if error is not None:
                payload["error"] = error
            else:
                payload["result"] = result
            self.send_json(status, payload)

        if method == "initialize":
            requested = params.get("protocolVersion")
            version = requested if requested in SUPPORTED_PROTOCOLS else DEFAULT_PROTOCOL
            self.audit("mcp_initialize", protocol=version)
            reply(result={
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": False}},
                "serverInfo": {"name": "alydeskai-relay", "version": "1.0.0"},
                "instructions": "Tools run on the owner's paired AlyDeskAi PC "
                                "via this relay. Observe before acting; "
                                "screenshots are capped at 1280x800."})
            return
        if method == "ping":
            reply(result={})
            return
        if method not in ("tools/list", "tools/call"):
            reply(error={"code": -32601, "message": f"Method not found: {method}"})
            return
        if method == "tools/call":
            if not isinstance(params.get("name"), str) or not params["name"] \
                    or len(params["name"]) > 128:
                reply(error={"code": -32602, "message": "tools/call requires a tool name"})
                return
            if params.get("arguments") is not None and \
                    not isinstance(params["arguments"], dict):
                reply(error={"code": -32602, "message": "arguments must be an object"})
                return
            if is_observe_call(method, params):
                params = clamp_observe_params(params)

        device_id = self.relay.pick_device()
        if device_id is None:
            reply(error={"code": -32002,
                         "message": "No PC is paired with this relay yet. "
                                    "Pair one at /pair."}, status=503)
            return
        if not self.relay.device_online(device_id):
            reply(error={"code": -32002,
                         "message": "Paired PC is offline (not polling the relay)."},
                  status=503)
            return

        cmd = Command(command_id=uuid.uuid4().hex, device_id=device_id,
                      nonce=secrets.token_urlsafe(24), method=method,
                      params=params,
                      tool_name=str(params.get("name") or ""),
                      created=now(),
                      expires=now() + self.cfg.command_timeout + 5)
        if not self.relay.queue.enqueue(cmd):
            self.audit("mcp_queue_full", method=method, tool=cmd.tool_name)
            reply(error={"code": -32005,
                         "message": "Too many commands already queued for the PC."},
                  status=503)
            return
        started = now()
        answered = cmd.event.wait(timeout=self.cfg.command_timeout)
        duration_ms = int((now() - started) * 1000)
        if not answered:
            self.relay.queue.finish(cmd)
            self.audit("mcp_command_timeout", method=method,
                       tool=cmd.tool_name, duration_ms=duration_ms)
            reply(error={"code": -32004,
                         "message": "PC did not answer in time."}, status=504)
            return
        result, error = cmd.result, cmd.error
        self.relay.queue.finish(cmd)
        self.audit("mcp_command_ok" if error is None else "mcp_command_error",
                   method=method, tool=cmd.tool_name, duration_ms=duration_ms,
                   client_hash=short_hash(record["client_id"]))
        if error is not None:
            reply(error=error)
        else:
            reply(result=result)


# --------------------------------------------------------------------------
# Entry point
# --------------------------------------------------------------------------

class RelayHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    # Listen backlog: the socketserver default (5) drops legitimate
    # bursts (long-poll + MCP + token refresh) under trivial load.
    request_queue_size = 128

    def __init__(self, server_address, handler_class,
                 max_concurrent_requests: int = MAX_CONCURRENT_REQUESTS):
        # Hard cap on handler threads: ThreadingHTTPServer otherwise
        # spawns a thread per connection without bound, so a flood of
        # slow/idle connections exhausts threads/memory. Excess
        # connections get an immediate 503 instead of a thread.
        self._request_slots = threading.BoundedSemaphore(
            max(1, max_concurrent_requests))
        super().__init__(server_address, handler_class)

    def process_request(self, request, client_address):
        if not self._request_slots.acquire(blocking=False):
            try:
                request.sendall(
                    b"HTTP/1.1 503 Service Unavailable\r\n"
                    b"Content-Length: 0\r\nConnection: close\r\n\r\n")
            except OSError:
                pass
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except Exception:
            self._request_slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._request_slots.release()


def make_server(config: Config) -> ThreadingHTTPServer:
    relay = Relay(config)
    server = RelayHTTPServer((config.host, config.port), Handler,
                             config.max_concurrent_requests)
    server.relay = relay  # type: ignore[attr-defined]
    # Clients that vanish mid-request are routine, not server errors.
    server.handle_error = lambda request, address: None  # type: ignore[method-assign]
    return server


def main(argv: list[str]) -> int:
    command = argv[1] if len(argv) > 1 else "serve"
    if command == "hash-password":
        import getpass
        password = getpass.getpass("Owner password: ")
        if len(password) < 12:
            print("Password too short (minimum 12 characters); this "
                  "password guards remote control of your PC.",
                  file=sys.stderr)
            return 1
        if password != getpass.getpass("Repeat password: "):
            print("Passwords do not match.", file=sys.stderr)
            return 1
        print("ALYDESKAI_RELAY_OWNER_PASSWORD_HASH=" + hash_password(password))
        return 0
    if command == "gen-secret":
        print(secrets.token_urlsafe(36))
        return 0
    if command != "serve":
        print(__doc__)
        return 2
    config = Config.from_env()
    config.check_owner_config()
    server = make_server(config)
    print(f"AlyDeskAi relay listening on {config.host}:{config.port} "
          f"(state: {config.state_file}, audit: {config.audit_file})")
    if not config.public_url:
        print("Note: ALYDESKAI_RELAY_PUBLIC_URL is not set (loopback dev "
              "only); issuer/discovery URLs use the loopback address.")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
