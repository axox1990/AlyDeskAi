//! PC relay client mode: `alydeskai relay --url https://…`
//!
//! The PC only ever dials *out* to the relay over HTTPS (plain HTTP is
//! refused except for a loopback relay during development). No listening
//! socket is opened. The relay hands this client JSON-RPC commands; each
//! one is forwarded verbatim (after the checks below) into the local MCP
//! server ([`crate::mcp::serve_rw`]) over an in-process duplex pipe, so the
//! existing safety gate, owner confirmation on the HUD, observation
//! fencing, and physical-stop rules apply unchanged. There is no second
//! execution path: relay mode is a transport, not a new tool surface.
//!
//! Relay API contract (relay/relay.py is the reference implementation):
//! - `POST /pc/pair/start` `{device_id, device_secret, device_name}`
//!   → `{status: "pending", pairing_code, expires_in, poll_interval}`
//!   (or `{status: "already_paired"}`); the owner approves the code.
//! - `POST /pc/pair/status` `{device_id, device_secret}`
//!   → `{status: "approved"|"pending"|"expired"|"denied"|"not_found"}`.
//! - `GET /pc/poll?timeout=25` (headers `X-Device-Id` and
//!   `Authorization: Bearer <device_secret>`) → `204` when nothing is
//!   queued, else `{command: {command_id, nonce, method, params,
//!   expires_at}}`. The JSON-RPC request forwarded to the local MCP
//!   server is synthesized as `{jsonrpc: "2.0", id: command_id, method,
//!   params}`.
//! - `POST /pc/respond` (same auth headers)
//!   `{command_id, nonce, result}` XOR `{command_id, nonce, error}`,
//!   split from the local JSON-RPC response.
//!
//! Hardening, because the relay (and anyone who can queue commands on it)
//! is not trusted with the desktop beyond what the MCP gate already allows:
//! - Commands must carry a fresh `expires_at` and a nonce never seen before
//!   (replay cache); expired or replayed commands are never executed.
//! - Sizes are capped at every hop (poll body, each request, each response).
//! - `desktop_observe` screenshots are clamped to at most 1280×800
//!   (screenshot minimization) even if the caller asks for more — or for
//!   the full display by omitting `max_size` or setting it to `null`
//!   (which the MCP layer would otherwise read as "no cap").
//! - Redirects are refused, so the device secret can never be bounced to
//!   a different origin or downgraded to HTTP.
//! - The audit log on stderr records tool name + outcome only: never
//!   screenshot data, typed text, labels, or any other content.
//! - `device_id`/`device_secret`/`url` persist in
//!   `~/.config/alydeskai/relay.json` (mode 0600 on Unix; an owner-only,
//!   inheritance-protected DACL on Windows, applied to the temp file
//!   before the secret is written). The secret is never logged and is
//!   redacted from `Debug`.

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use url::{Host, Url};

use crate::{control::ControlHandle, mcp};

/// Long-poll window asked of the relay, in seconds (per the contract).
const POLL_TIMEOUT_SECS: u64 = 25;
/// HTTP deadline for the long poll: the poll window plus slack.
const POLL_HTTP_TIMEOUT: Duration = Duration::from_secs(POLL_TIMEOUT_SECS + 15);
/// HTTP deadline for pairing/status/respond calls.
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
/// Cap on a pairing/status response body.
const MAX_SMALL_BODY: usize = 64 * 1024;
/// Cap on a poll response body (one command: method + params).
const MAX_POLL_BODY: usize = 1024 * 1024;
/// Minimum device_secret length the relay accepts (`MIN_DEVICE_SECRET_LEN`
/// in relay.py, raised 24 → 32 in the relay audit). Fresh secrets are 64
/// hex chars, well above this; a shorter persisted secret is refused here
/// rather than presented to the relay to be rejected at pairing time.
const MIN_DEVICE_SECRET_LEN: usize = 32;
/// Cap on one forwarded JSON-RPC request, serialized. The MCP server's own
/// line cap is 1 MiB; relay commands are far smaller in practice (the
/// largest legitimate field is 8 KiB of typed text).
const MAX_REQUEST_BYTES: usize = 256 * 1024;
/// Cap on one JSON-RPC response line read back from the MCP pipe. A clamped
/// 1280×800 PNG, base64-encoded, fits comfortably; anything larger is
/// replaced with an error instead of being posted to the relay.
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// The relay caps a serialized PC result/error at 4 MiB
/// (`MAX_PC_RESPONSE` in relay.py) and answers 413 beyond that. Stay
/// under it client-side so the MCP caller gets a clear error instead of
/// futile respond retries against an already-completed command.
const MAX_RELAY_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
/// Screenshot minimization: relayed observations never exceed this size.
const MAX_OBSERVE_WIDTH: u64 = 1280;
const MAX_OBSERVE_HEIGHT: u64 = 800;
/// A command expiring further out than this is not credible and is refused;
/// it also bounds how long its nonce must be remembered.
const MAX_COMMAND_LIFETIME_SECS: i64 = 3600;
/// Small allowance for clock skew between relay and PC on expiry.
const CLOCK_SKEW_SECS: i64 = 5;
/// Replay-cache ceiling. Entries live until the command's expiry (plus a
/// grace), so hitting this means a flood; fail closed rather than forget.
const MAX_REPLAY_ENTRIES: usize = 4096;
const REPLAY_GRACE_SECS: i64 = 300;
/// How long to wait for another instance's replay-cache lock before
/// refusing the command (fail closed). The critical section is one small
/// file write + fsync, so this is generous; a wedged lock holder must not
/// hang command processing forever.
const REPLAY_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
/// Deadline for one command inside the MCP pipe. Owner confirmation times
/// out locally after ~10 s and model work after ~60 s, so this is generous;
/// on expiry the pipe is torn down and respawned (see [`McpPipe`]).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(180);
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
const MAX_URL_BYTES: usize = 2048;
const MAX_NONCE_BYTES: usize = 256;
const MAX_ID_BYTES: usize = 256;

#[derive(Debug, Error)]
pub enum RelayError {
    #[error("relay configuration: {0}")]
    Config(String),
    #[error("relay URL: {0}")]
    Url(String),
    /// HTTP status from the relay. The body is never included: it is
    /// server-controlled text and has no place in logs verbatim.
    #[error("relay answered HTTP {0}")]
    Http(u16),
    #[error("relay transport: {0}")]
    Transport(&'static str),
    #[error("relay protocol: {0}")]
    Protocol(&'static str),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

type Result<T> = std::result::Result<T, RelayError>;

/// Set the Windows console input/output code pages to UTF-8 (65001) so
/// Arabic (and any non-ASCII) text is not mangled by a legacy OEM code
/// page. No-op elsewhere, and harmless when there is no console (the calls
/// simply fail). Declared directly against kernel32 so no extra
/// `windows-sys` feature is needed.
///
/// Note this fixes *encoding*, not *rendering*: legacy conhost/PowerShell
/// 5.1 still lacks proper bidirectional reordering and Arabic shaping, so
/// Arabic may display reversed or disconnected there. See FORK-NOTES.md —
/// use Windows Terminal for correct RTL display. We deliberately do not
/// apply visual-order reversal hacks: they corrupt copy/paste and any
/// redirected log.
pub fn enable_utf8_console() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetConsoleOutputCP(code_page: u32) -> i32;
            fn SetConsoleCP(code_page: u32) -> i32;
        }
        const CP_UTF8: u32 = 65001;
        // SAFETY: plain Win32 calls with a scalar argument; failure (no
        // console attached) is reported by a zero return, which we ignore.
        unsafe {
            SetConsoleOutputCP(CP_UTF8);
            SetConsoleCP(CP_UTF8);
        }
    }
}

/// Options for [`run`], mirroring the `relay` subcommand.
#[derive(Debug, Default)]
pub struct RelayOptions {
    /// Relay base URL. Required on first run; afterwards the persisted URL
    /// is reused when omitted. Pointing at a different host mints a fresh
    /// device identity so the old secret is never sent to a new server.
    pub url: Option<String>,
    /// Name shown to the owner during pairing. Defaults to the host name.
    pub device_name: Option<String>,
    /// Explicit owner opt-out of confirm-all: only gate-classified
    /// destructive actions are confirmed, and screenshots are released
    /// without confirmation (local-MCP behaviour). Default false: every
    /// relayed observe/act/annotate is confirmed on the HUD, because a
    /// compromised relay or prompt-injected remote model must not act
    /// silently through individually-benign steps.
    pub allow_ungated: bool,
}

/// Persisted relay identity. The secret is redacted from `Debug` and must
/// never be logged anywhere else either.
#[derive(Clone, Serialize, Deserialize)]
struct RelayConfig {
    device_id: String,
    device_secret: String,
    url: String,
}

impl fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayConfig")
            .field("device_id", &self.device_id)
            .field("device_secret", &"<redacted>")
            .field("url", &self.url)
            .finish()
    }
}

impl RelayConfig {
    fn fresh(url: String) -> Self {
        // Two v4 UUIDs ≈ 244 bits of entropy as hex; plenty for a bearer
        // secret, and `uuid` is already a dependency (no new rand crate).
        let secret = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        Self {
            device_id: uuid::Uuid::new_v4().to_string(),
            device_secret: secret,
            url,
        }
    }

    fn validate(&self) -> Result<()> {
        // Match the relay's DEVICE_ID_RE exactly
        // (`^[A-Za-z0-9][A-Za-z0-9._-]{2,63}$` in relay.py): an id the
        // relay will refuse at pair/start must be refused here, on load,
        // instead of looping through pairing with a dead identity.
        // Fresh ids are UUIDs (36 chars), well inside this shape.
        let mut id_bytes = self.device_id.bytes();
        let id_ok = (3..=64).contains(&self.device_id.len())
            && id_bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
            && id_bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !id_ok {
            return Err(RelayError::Config(
                "persisted device_id is malformed; delete relay.json to re-pair".into(),
            ));
        }
        if !(MIN_DEVICE_SECRET_LEN..=512).contains(&self.device_secret.len())
            || !self.device_secret.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(RelayError::Config(
                "persisted device_secret is malformed; delete relay.json to re-pair".into(),
            ));
        }
        validate_relay_url(&self.url)?;
        Ok(())
    }
}

/// `~/.config/alydeskai/relay.json` on every platform, next to the existing
/// `env`/`session` files.
fn relay_config_path() -> Result<PathBuf> {
    let home =
        std::env::home_dir().ok_or_else(|| RelayError::Config("no home directory found".into()))?;
    let current = home.join(".config/alydeskai/relay.json");
    if current.exists() {
        return Ok(current);
    }
    // Pre-rename identity: keep pairing instead of minting a new device.
    for legacy in [".config/musadesk/relay.json", ".config/deskdive/relay.json"] {
        let path = home.join(legacy);
        if path.exists() {
            return Ok(path);
        }
    }
    Ok(current)
}

fn load_config(path: &Path) -> Result<Option<RelayConfig>> {
    // Restrict access *before* reading the secret back: a relay.json left
    // world-readable (Unix) or with an inherited, other-users DACL
    // (Windows, e.g. written by an older build) is tightened first, and
    // if it cannot be tightened we refuse to use it rather than keep
    // presenting a secret other local users may already have copied.
    tighten_private_file(path).map_err(|e| {
        RelayError::Config(format!(
            "cannot restrict access to {} ({e}); refusing to use it — \
             fix its permissions or delete it to re-pair",
            path.display()
        ))
    })?;
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if bytes.len() > 16 * 1024 {
        return Err(RelayError::Config(format!(
            "{} is unexpectedly large; refusing to use it",
            path.display()
        )));
    }
    let config: RelayConfig = serde_json::from_slice(&bytes).map_err(|_| {
        RelayError::Config(format!(
            "{} is not valid relay configuration; delete it to re-pair",
            path.display()
        ))
    })?;
    config.validate()?;
    Ok(Some(config))
}

/// Restrict an existing private file to its owner: 0600 on Unix, an
/// owner-only protected DACL on Windows. A missing file is not an error
/// (first run); any other failure is, so callers fail closed.
fn tighten_private_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(meta) if meta.permissions().mode() & 0o077 != 0 => {
                eprintln!(
                    "[relay] warning: {} was accessible by other users; tightening to 0600",
                    path.display()
                );
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            }
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
    #[cfg(windows)]
    {
        match std::fs::metadata(path) {
            Ok(_) => windows_acl::restrict_to_owner(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

/// Write the config atomically (temp file + rename), owner-only from the
/// moment the temp file is created, so a crash never leaves a truncated
/// identity behind and the secret never sits in a loosely-permissioned
/// file. If the private permissions/ACL cannot be applied, the write
/// fails instead of persisting the secret exposed.
fn save_config(path: &Path, config: &RelayConfig) -> Result<()> {
    let mut text = serde_json::to_string_pretty(config)
        .map_err(|_| RelayError::Config("cannot serialize relay configuration".into()))?;
    text.push('\n');
    write_private_atomic(path, &text)?;
    Ok(())
}

/// Validate a relay base URL: HTTPS only, except plain HTTP to a loopback
/// host for local development. No embedded credentials, query, or fragment.
pub fn validate_relay_url(raw: &str) -> Result<Url> {
    let invalid = |why: &str| RelayError::Url(why.to_string());
    if raw.len() > MAX_URL_BYTES {
        return Err(invalid("URL is too long"));
    }
    let url = Url::parse(raw).map_err(|_| invalid("not a valid URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("URL must not embed credentials"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("URL must not carry a query or fragment"));
    }
    let host = url.host().ok_or_else(|| invalid("URL has no host"))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback(&host) => Ok(url),
        "http" => Err(invalid(
            "plain http is refused except for a localhost relay; use https",
        )),
        _ => Err(invalid("only https (or http to localhost) is allowed")),
    }
}

fn is_loopback(host: &Host<&str>) -> bool {
    match host {
        // Exact "localhost" only: "*.localhost" is loopback in browsers
        // but a plain resolver may send it to DNS, which could answer
        // with a non-loopback address and receive the device secret
        // over plain HTTP.
        Host::Domain(name) => *name == "localhost",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    }
}

/// Same scheme/host/port? Used to decide whether a `--url` change may keep
/// the existing device identity or must mint a fresh one.
fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Strip anything that could smuggle terminal escapes or newlines into
/// server- or environment-supplied text we print (pairing code, device
/// name), and cap its length.
fn sanitize_display(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn default_device_name(requested: Option<&str>) -> String {
    let candidate = requested
        .map(str::to_string)
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .unwrap_or_default();
    let name = sanitize_display(&candidate, 64);
    if name.is_empty() {
        "alydeskai-pc".to_string()
    } else {
        name
    }
}

/// Resolve the effective config: load the persisted identity, apply a
/// `--url` override (fresh identity if the host changes, so a secret minted
/// for one relay is never presented to another), or create and persist a
/// new identity on first run. Persisting happens *before* pairing so the
/// secret is stable across restarts mid-pairing.
fn resolve_config(path: &Path, url_arg: Option<&str>) -> Result<RelayConfig> {
    let existing = load_config(path)?;
    match (existing, url_arg) {
        (Some(config), None) => Ok(config),
        (Some(mut config), Some(raw)) => {
            let wanted = validate_relay_url(raw)?;
            let stored = validate_relay_url(&config.url)?;
            if wanted.as_str() == stored.as_str() {
                return Ok(config);
            }
            if same_origin(&wanted, &stored) {
                config.url = wanted.to_string();
            } else {
                eprintln!(
                    "[relay] relay host changed; minting a fresh device identity \
                     (the old secret is not sent to the new relay)"
                );
                config = RelayConfig::fresh(wanted.to_string());
            }
            save_config(path, &config)?;
            Ok(config)
        }
        (None, Some(raw)) => {
            let url = validate_relay_url(raw)?;
            let config = RelayConfig::fresh(url.to_string());
            save_config(path, &config)?;
            Ok(config)
        }
        (None, None) => Err(RelayError::Config(
            "no relay configured yet; pass --url https://… on the first run".into(),
        )),
    }
}

/// One command as delivered by `/pc/poll`. `command_id` and `nonce` keep
/// their original JSON type so `/pc/respond` echoes exactly what the relay
/// sent; `request` is the synthesized JSON-RPC request (id = command_id).
struct Command {
    command_id: Value,
    nonce: Value,
    expires_at: Value,
    request: Value,
}

/// Parse a `/pc/poll` 200 body: `{command: {command_id, nonce, method,
/// params, expires_at}}`. An empty object (or a `null` command) means
/// nothing queued, like the contract's `204`. The forwarded JSON-RPC
/// request is synthesized here; a missing/non-string `method` is kept
/// as-is so `validate_command` refuses it with an error response the
/// relay can still correlate by command_id/nonce, instead of the command
/// being dropped silently.
fn parse_poll(body: &Value) -> Result<Vec<Command>> {
    let Some(command) = body.get("command") else {
        return if body.is_object() {
            Ok(Vec::new())
        } else {
            Err(RelayError::Protocol("poll response is not an object"))
        };
    };
    if command.is_null() {
        return Ok(Vec::new());
    }
    let field = |name: &str| {
        command
            .get(name)
            .cloned()
            .ok_or(RelayError::Protocol("poll command is missing a field"))
    };
    let command_id = field("command_id")?;
    let request = json!({
        "jsonrpc": "2.0",
        "id": command_id.clone(),
        "method": command.get("method").cloned().unwrap_or(Value::Null),
        "params": command.get("params").cloned().unwrap_or_else(|| json!({})),
    });
    Ok(vec![Command {
        command_id,
        nonce: field("nonce")?,
        expires_at: field("expires_at")?,
        request,
    }])
}

/// Pairing state reported by `POST /pc/pair/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairStatus {
    Approved,
    Pending,
    Expired,
    Denied,
    NotFound,
}

fn parse_pair_status(body: &Value) -> Result<PairStatus> {
    match body.get("status").and_then(Value::as_str) {
        Some("approved") => Ok(PairStatus::Approved),
        Some("pending") => Ok(PairStatus::Pending),
        Some("expired") => Ok(PairStatus::Expired),
        Some("denied") => Ok(PairStatus::Denied),
        Some("not_found") => Ok(PairStatus::NotFound),
        _ => Err(RelayError::Protocol(
            "pair/status returned no recognised status",
        )),
    }
}

/// Outcome of `POST /pc/pair/start`.
enum PairStart {
    /// Show this code to the owner; poll status every `poll_interval`.
    Pending {
        code: String,
        expires_in: u64,
        poll_interval: u64,
    },
    /// This device_id+secret is already paired; no code needed.
    AlreadyPaired,
}

fn parse_pair_start(body: &Value) -> Result<PairStart> {
    match body.get("status").and_then(Value::as_str) {
        Some("already_paired") => Ok(PairStart::AlreadyPaired),
        Some("pending") => {
            let code = match body.get("pairing_code") {
                Some(Value::String(s)) => sanitize_display(s, 64),
                _ => return Err(RelayError::Protocol("pair/start returned no pairing_code")),
            };
            if code.is_empty() {
                return Err(RelayError::Protocol("pair/start returned no pairing_code"));
            }
            let secs = |name: &str, fallback: u64| match body.get(name) {
                Some(Value::Number(n)) => n.as_u64().unwrap_or(fallback),
                Some(Value::String(s)) => s.parse().unwrap_or(fallback),
                _ => fallback,
            };
            Ok(PairStart::Pending {
                code,
                expires_in: secs("expires_in", 600).clamp(30, 3600),
                poll_interval: secs("poll_interval", 3).clamp(1, 30),
            })
        }
        _ => Err(RelayError::Protocol(
            "pair/start returned no recognised status",
        )),
    }
}

/// Split a local JSON-RPC response into the relay's `result` XOR `error`
/// respond payload. The relay treats a JSON `null` result as absent, so a
/// null result is sent as `{}`; a malformed/absent error becomes a generic
/// -32000 so the MCP caller gets an answer instead of a timeout. If both
/// are present (never from our MCP server) the error wins: fail closed.
fn respond_payload(response: &Value) -> Value {
    if let Some(error) = response.get("error").filter(|e| !e.is_null()) {
        let code = error.get("code").and_then(Value::as_i64);
        let message = error.get("message").and_then(Value::as_str);
        return match (code, message) {
            (Some(_), Some(_)) => json!({"error": error.clone()}),
            _ => json!({"error": {"code": -32000,
                                  "message": "malformed error from local MCP server"}}),
        };
    }
    match response.get("result") {
        Some(Value::Null) | None if response.get("result").is_some() => json!({"result": {}}),
        Some(result) => json!({"result": result.clone()}),
        None => json!({"error": {"code": -32000,
                                  "message": "malformed response from local MCP server"}}),
    }
}

/// Replace an over-cap response with a small error the relay will accept.
fn cap_response(response: Value) -> Value {
    let size = serde_json::to_vec(&response)
        .map(|v| v.len())
        .unwrap_or(usize::MAX);
    if size > MAX_RELAY_PAYLOAD_BYTES {
        rpc_error(
            &response,
            "response exceeds the relay size limit; observe at a smaller max_size",
        )
    } else {
        response
    }
}

/// Parse `expires_at` as Unix seconds. Accepts a JSON number (seconds, or
/// milliseconds when implausibly large), a numeric string, or an RFC 3339
/// timestamp string — the contract does not pin the representation down,
/// and guessing wrong in the permissive direction would be worse than
/// accepting the common shapes and still enforcing the deadline.
fn parse_expiry(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => {
            if let Some(secs) = n.as_i64() {
                // Milliseconds since epoch are ~1.7e12 today; seconds ~1.7e9.
                Some(if secs.abs() > 100_000_000_000 {
                    secs / 1000
                } else {
                    secs
                })
            } else {
                n.as_f64().map(|f| f as i64)
            }
        }
        Value::String(s) => {
            let s = s.trim();
            if let Ok(secs) = s.parse::<i64>() {
                Some(if secs.abs() > 100_000_000_000 {
                    secs / 1000
                } else {
                    secs
                })
            } else {
                parse_rfc3339(s)
            }
        }
        _ => None,
    }
}

/// Minimal RFC 3339 parser (`YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)`) — enough
/// for an expiry stamp without pulling in a date crate.
fn parse_rfc3339(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    let num = |from: usize, len: usize| -> Option<i64> { text.get(from..from + len)?.parse().ok() };
    if bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let (year, month, day) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (hour, minute, second) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut idx = 19;
    if bytes.get(idx) == Some(&b'.') {
        idx += 1;
        while bytes.get(idx).is_some_and(|b| b.is_ascii_digit()) {
            idx += 1;
        }
    }
    let offset_secs = match bytes.get(idx) {
        Some(b'Z' | b'z') if idx + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) => {
            let rest = text.get(idx + 1..)?;
            let (oh, om) = rest.split_once(':')?;
            if oh.len() != 2 || om.len() != 2 {
                return None;
            }
            let secs = oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60;
            if *sign == b'-' { -secs } else { secs }
        }
        _ => return None,
    };
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hour * 3600 + minute * 60 + second - offset_secs)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Seen nonces, kept until the command's expiry plus a grace period so a
/// redelivery (relay retry, or a replay attempt) is recognised for as long
/// as the command could still be valid.
///
/// In relay mode the cache is persisted next to `relay.json` and reloaded
/// before every command: the relay redelivers an unanswered command after
/// a few seconds, and with an in-memory-only cache a PC restart (or a
/// second AlyDeskAi instance with the same identity) would execute that
/// redelivery a second time. Recording the nonce on disk *before*
/// execution closes that double-execution window; a cache that cannot be
/// read or written fails closed (commands refused) rather than forgetting.
///
/// Reload-check-insert-persist runs under an exclusive cross-process file
/// lock (`relay-replay.json.lock`, std `File::try_lock` — `flock` on Unix,
/// `LockFileEx` on Windows): without it, two instances polling at once
/// could both reload, both miss the nonce, both persist (the second
/// rename silently dropping the first's entry), and both execute.
#[derive(Default)]
struct ReplayCache {
    seen: HashMap<String, i64>, // nonce -> retain-until (unix secs)
    path: Option<PathBuf>,
    broken: bool,
}

impl ReplayCache {
    fn persistent(path: PathBuf) -> Self {
        let mut cache = Self {
            path: Some(path),
            ..Self::default()
        };
        cache.reload();
        cache
    }

    fn reload(&mut self) {
        let Some(path) = &self.path else { return };
        match std::fs::read(path) {
            Ok(bytes) if bytes.len() <= 1024 * 1024 => {
                match serde_json::from_slice::<HashMap<String, i64>>(&bytes) {
                    Ok(stored) => {
                        for (nonce, until) in stored {
                            let entry = self.seen.entry(nonce).or_insert(until);
                            *entry = (*entry).max(until);
                        }
                    }
                    Err(_) => self.broken = true,
                }
            }
            Ok(_) => self.broken = true, // implausibly large: do not trust it
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => self.broken = true,
        }
    }

    fn persist(&self) -> bool {
        let Some(path) = &self.path else { return true };
        let Ok(text) = serde_json::to_string(&self.seen) else {
            return false;
        };
        write_private_atomic(path, &text).is_ok()
    }

    /// Record `nonce`; `false` means it was already seen (replay), the
    /// cache is full of unexpired entries, the cross-process lock could
    /// not be taken, or it cannot be persisted (all fail closed).
    fn check_and_insert(&mut self, nonce: &str, retain_until: i64, now: i64) -> bool {
        self.check_and_insert_with_lock_timeout(nonce, retain_until, now, REPLAY_LOCK_TIMEOUT)
    }

    fn check_and_insert_with_lock_timeout(
        &mut self,
        nonce: &str,
        retain_until: i64,
        now: i64,
        lock_timeout: Duration,
    ) -> bool {
        // Hold the lock across reload → check → persist so a second
        // instance cannot interleave and execute the same nonce, and its
        // persist cannot clobber this entry (or vice versa). The guard is
        // the lock file handle; dropping it releases the lock.
        let _lock = match &self.path {
            Some(path) => match acquire_replay_lock(path, lock_timeout) {
                Some(lock) => Some(lock),
                None => return false,
            },
            None => None,
        };
        self.reload();
        if self.broken {
            return false;
        }
        self.seen.retain(|_, until| *until > now);
        if self.seen.contains_key(nonce) {
            return false;
        }
        if self.seen.len() >= MAX_REPLAY_ENTRIES {
            return false;
        }
        self.seen.insert(nonce.to_string(), retain_until);
        if !self.persist() {
            self.seen.remove(nonce);
            return false;
        }
        true
    }
}

/// The lock file guarding the replay cache at `cache_path`:
/// `relay-replay.json.lock` next to it.
fn replay_lock_path(cache_path: &Path) -> PathBuf {
    let mut name = cache_path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

/// Take the exclusive replay-cache lock, waiting up to `timeout` for a
/// concurrent instance to finish its (short) critical section. `None` on
/// any failure — the caller refuses the command rather than risk a
/// double execution. The lock file itself is owner-only, so another local
/// user cannot open it to hold the lock and stall commands.
fn acquire_replay_lock(cache_path: &Path, timeout: Duration) -> Option<std::fs::File> {
    let lock_path = replay_lock_path(cache_path);
    if let Some(dir) = lock_path.parent() {
        std::fs::create_dir_all(dir).ok()?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&lock_path).ok()?;
    tighten_private_file(&lock_path).ok()?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::Error(_)) => return None,
        }
    }
}

/// Write `text` to `path` atomically (temp file + rename), owner-only
/// from creation: mode 0600 on Unix, an owner-only protected DACL on
/// Windows (see [`windows_acl`]). Shared by the relay identity and the
/// replay cache. The temp file carries the restriction before any bytes
/// are written, and the rename preserves it, so the secret is never in a
/// file other local users can read — not even briefly.
fn write_private_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent")
    })?;
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let tmp = dir.join(format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
    let write = (|| -> std::io::Result<()> {
        let mut file = create_private_file(&tmp)?;
        use std::io::Write;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        // Close before renaming: on Windows the temp file is created with
        // no sharing, so an open handle would block the rename.
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if write.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write?;
    // Belt and braces on Unix (the temp file was already 0600); on
    // Windows the DACL set at creation survives the rename.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Create a new owner-only file at `path` (which must not exist).
fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        windows_acl::create_owner_only(path)
    }
    #[cfg(not(windows))]
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)
    }
}

/// Owner-only file access on Windows.
///
/// The user profile's inherited ACL normally already excludes other
/// standard users, but it also grants SYSTEM and Administrators, and it
/// silently widens if the profile/config directory ACL is ever loosened.
/// `relay.json` holds a bearer secret, so it gets the Windows equivalent
/// of mode 0600: a protected DACL (no inheritance) granting full access
/// to the file owner only — SDDL `D:P(A;;FA;;;OW)`. Declared directly
/// against advapi32/kernel32, like [`enable_utf8_console`], so no extra
/// `windows-sys` feature is needed.
#[cfg(windows)]
mod windows_acl {
    use std::{
        ffi::c_void,
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        path::Path,
    };

    /// Protected DACL, allow full access to the owner (`OW`) and nobody
    /// else. Pinned by a test so it cannot drift weaker unnoticed.
    pub(super) const OWNER_ONLY_SDDL: &str = "D:P(A;;FA;;;OW)";

    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_NEW: u32 = 1;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        security_descriptor: *mut c_void,
        inherit_handle: i32,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            security_descriptor: *mut c_void,
            dacl_present: *mut i32,
            dacl: *mut *mut c_void,
            dacl_defaulted: *mut i32,
        ) -> i32;
        fn SetNamedSecurityInfoW(
            object_name: *const u16,
            object_type: u32,
            security_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *const c_void,
            sacl: *const c_void,
        ) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *mut SecurityAttributes,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: *mut c_void,
        ) -> *mut c_void;
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    /// A security descriptor allocated by advapi32, freed on drop.
    struct Descriptor(*mut c_void);

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: the pointer came from
            // ConvertStringSecurityDescriptorToSecurityDescriptorW, which
            // documents LocalFree as its release function.
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn owner_only_descriptor() -> std::io::Result<Descriptor> {
        let sddl = wide(std::ffi::OsStr::new(OWNER_ONLY_SDDL));
        let mut descriptor: *mut c_void = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated; `descriptor` is a valid
        // out-pointer. On failure the API leaves it untouched (null).
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || descriptor.is_null() {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(Descriptor(descriptor))
        }
    }

    /// Create a new file whose DACL is owner-only from the moment it
    /// exists (no window with an inherited ACL), with no sharing while
    /// the caller writes to it.
    pub(super) fn create_owner_only(path: &Path) -> std::io::Result<std::fs::File> {
        let descriptor = owner_only_descriptor()?;
        let mut attributes = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: descriptor.0,
            inherit_handle: 0,
        };
        let name = wide(path.as_os_str());
        // SAFETY: `name` is NUL-terminated and `attributes` (with its
        // descriptor) outlives the call; CreateFileW copies the security
        // descriptor into the new file. CREATE_NEW fails if the path
        // already exists, matching OpenOptions::create_new.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE,
                0, // no sharing while we write the secret
                &mut attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle as isize == -1 {
            Err(std::io::Error::last_os_error())
        } else {
            // SAFETY: a fresh, valid file handle owned by us.
            Ok(unsafe { std::fs::File::from_raw_handle(handle) })
        }
    }

    /// Replace an existing file's DACL with the owner-only protected
    /// DACL (for files written before this hardening, or loosened since).
    pub(super) fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
        let descriptor = owner_only_descriptor()?;
        let mut present: i32 = 0;
        let mut defaulted: i32 = 0;
        let mut dacl: *mut c_void = std::ptr::null_mut();
        // SAFETY: `descriptor` is a valid security descriptor; the
        // out-pointers are valid. The returned DACL points inside the
        // descriptor and is used only while it is alive.
        let ok = unsafe {
            GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted)
        };
        if ok == 0 || present == 0 || dacl.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let name = wide(path.as_os_str());
        // SAFETY: `name` is NUL-terminated; owner/group/SACL are null
        // because only the DACL (with inheritance protection) is being
        // set, per DACL_SECURITY_INFORMATION |
        // PROTECTED_DACL_SECURITY_INFORMATION.
        let status = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(status as i32))
        }
    }
}

/// Why a command was refused before reaching the MCP pipe.
#[derive(Debug)]
struct Reject {
    /// Audit-log outcome word.
    outcome: &'static str,
    /// Whether to post an error response back. Replays get no response:
    /// the original delivery owns the reply, and answering a duplicate
    /// could race/overwrite it on the relay.
    respond: bool,
    message: &'static str,
}

/// Validate one command and return the request to forward (with the
/// observe clamp applied). Checks, in order: request size/shape, expiry,
/// nonce shape, replay. The nonce is recorded only for a command that
/// passes everything else and is about to execute.
fn validate_command(
    command: &Command,
    replay: &mut ReplayCache,
    now: i64,
) -> std::result::Result<Value, Reject> {
    let reject = |outcome, respond, message| Reject {
        outcome,
        respond,
        message,
    };
    let mut request = command.request.clone();
    if !request.is_object() {
        return Err(reject(
            "rejected_invalid",
            true,
            "request is not a JSON-RPC object",
        ));
    }
    let serialized_len = serde_json::to_vec(&request)
        .map(|v| v.len())
        .unwrap_or(usize::MAX);
    if serialized_len > MAX_REQUEST_BYTES {
        return Err(reject(
            "rejected_too_large",
            true,
            "request exceeds the relay size limit",
        ));
    }
    // A relayed command must be a request with an id we can answer to.
    // Notifications are refused rather than forwarded: the MCP server
    // (correctly) never answers them, which would desync the pipe, and it
    // never executes fire-and-forget mutations anyway.
    // Non-empty string or integer id only — the shapes the MCP layer
    // echoes back verbatim. A float/empty id would draw a null-id error
    // response that cannot be correlated with this command.
    let id_ok = matches!(request.get("id"), Some(Value::String(s))
            if !s.is_empty() && s.len() <= MAX_ID_BYTES)
        || matches!(request.get("id"), Some(Value::Number(n))
            if n.is_i64() || n.is_u64());
    if !id_ok || request.get("method").and_then(Value::as_str).is_none() {
        return Err(reject(
            "rejected_invalid",
            true,
            "request must carry a string/number id and a method",
        ));
    }
    // The relay contract forwards only tools/list and tools/call (it
    // answers initialize/ping itself). Anything else arriving here is a
    // compromised or confused relay; refuse it before the MCP pipe.
    if !matches!(
        request.get("method").and_then(Value::as_str),
        Some("tools/list" | "tools/call")
    ) {
        return Err(reject(
            "rejected_invalid",
            true,
            "only tools/list and tools/call are relayed",
        ));
    }
    let Some(expires_at) = parse_expiry(&command.expires_at) else {
        return Err(reject(
            "rejected_invalid",
            true,
            "command has no usable expires_at",
        ));
    };
    if expires_at <= now - CLOCK_SKEW_SECS {
        return Err(reject("rejected_expired", true, "command has expired"));
    }
    if expires_at > now + MAX_COMMAND_LIFETIME_SECS {
        return Err(reject(
            "rejected_invalid",
            true,
            "command expiry is implausibly far in the future",
        ));
    }
    let nonce = match &command.nonce {
        Value::String(s) if !s.is_empty() && s.len() <= MAX_NONCE_BYTES => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => {
            return Err(reject(
                "rejected_invalid",
                true,
                "command nonce is missing or malformed",
            ));
        }
    };
    if !replay.check_and_insert(&nonce, expires_at + REPLAY_GRACE_SECS, now) {
        return Err(reject(
            "rejected_replay",
            false,
            "command nonce was already used",
        ));
    }
    clamp_observe(&mut request);
    Ok(request)
}

/// Screenshot minimization: a relayed `desktop_observe` never captures
/// larger than 1280×800, whatever shape the caller sent. An oversized
/// `max_size` is clamped per-axis; a missing, `null`, or malformed one is
/// replaced with the cap itself (mirroring `clamp_observe_params` in
/// relay.py). This must not merely pass malformed values through for the
/// MCP server to reject: `max_size: null` deserializes there as `None` —
/// "no cap", i.e. the full display — so it was a clamp bypass. The
/// invariant on exit is that a forwarded observe always carries a
/// concrete `max_size` within the cap, independent of how the MCP layer
/// happens to deserialize odd shapes.
fn clamp_observe(request: &mut Value) {
    if request.get("method").and_then(Value::as_str) != Some("tools/call") {
        return;
    }
    let Some(params) = request.get_mut("params").and_then(Value::as_object_mut) else {
        return;
    };
    if params.get("name").and_then(Value::as_str) != Some("desktop_observe") {
        return;
    }
    let arguments = params.entry("arguments").or_insert_with(|| json!({}));
    if !arguments.is_object() {
        // e.g. `arguments: null` — normalize rather than forward a shape
        // whose meaning depends on downstream deserialization.
        *arguments = json!({});
    }
    let Some(arguments) = arguments.as_object_mut() else {
        return;
    };
    let clamped = match arguments.get("max_size") {
        Some(Value::Array(size)) if size.len() == 2 => match (size[0].as_u64(), size[1].as_u64()) {
            (Some(w), Some(h)) if w >= 1 && h >= 1 => {
                json!([w.min(MAX_OBSERVE_WIDTH), h.min(MAX_OBSERVE_HEIGHT)])
            }
            _ => json!([MAX_OBSERVE_WIDTH, MAX_OBSERVE_HEIGHT]),
        },
        _ => json!([MAX_OBSERVE_WIDTH, MAX_OBSERVE_HEIGHT]),
    };
    arguments.insert("max_size".into(), clamped);
}

/// Audit label for a request: the tool/method name, but only from an
/// allowlist — arbitrary caller strings never reach the log.
fn audit_label(request: &Value) -> &'static str {
    match request.get("method").and_then(Value::as_str) {
        Some("initialize") => "initialize",
        Some("ping") => "ping",
        Some("tools/list") => "tools/list",
        Some("tools/call") => match request["params"]["name"].as_str() {
            Some("desktop_observe") => "desktop_observe",
            Some("desktop_act") => "desktop_act",
            Some("overlay_annotate") => "overlay_annotate",
            Some("session_status") => "session_status",
            Some("session_stop") => "session_stop",
            _ => "tools/call",
        },
        _ => "other",
    }
}

/// Audit outcome for a JSON-RPC response, without looking at any content.
fn audit_outcome(response: &Value) -> &'static str {
    if response.get("error").is_some() {
        "rpc_error"
    } else if response["result"]["isError"] == json!(true) {
        "tool_error"
    } else {
        "ok"
    }
}

/// The one and only audit shape: tool name + outcome. No ids, no content.
fn audit(label: &str, outcome: &str) {
    eprintln!("[relay] tool={label} outcome={outcome}");
}

fn rpc_error(request: &Value, message: &str) -> Value {
    let id = match request.get("id") {
        Some(id @ (Value::String(_) | Value::Number(_))) => id.clone(),
        _ => Value::Null,
    };
    json!({"jsonrpc": "2.0", "id": id,
           "error": {"code": -32000, "message": message}})
}

/// The local MCP server on a duplex pipe. One pipe is one MCP connection:
/// observation envelopes are fenced to it exactly as over stdio. If a
/// command times out or the pipe breaks, the pipe is dropped and the next
/// command respawns a fresh connection — which fails closed, because a
/// fresh connection has no observation, so the caller must re-observe
/// before acting. A late response can therefore never be mistaken for the
/// next command's reply.
struct McpPipe {
    writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    reader: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    task: tokio::task::JoinHandle<std::result::Result<(), mcp::McpError>>,
}

impl McpPipe {
    fn spawn(control: ControlHandle, allow_ungated: bool) -> Self {
        let (client, server) = tokio::io::duplex(256 * 1024);
        let (server_read, server_write) = tokio::io::split(server);
        let origin = if allow_ungated {
            mcp::McpOrigin::RemoteGateOnly
        } else {
            mcp::McpOrigin::RemoteConfirmAll
        };
        let task = tokio::spawn(mcp::serve_rw_with_origin(
            control,
            BufReader::new(server_read),
            server_write,
            origin,
        ));
        let (client_read, client_write) = tokio::io::split(client);
        Self {
            writer: client_write,
            reader: BufReader::new(client_read),
            task,
        }
    }

    async fn call(
        &mut self,
        request: &Value,
        timeout: Duration,
    ) -> std::result::Result<Value, &'static str> {
        let mut line = serde_json::to_vec(request).map_err(|_| "request not serializable")?;
        line.push(b'\n');
        let exchange = async {
            self.writer
                .write_all(&line)
                .await
                .map_err(|_| "mcp pipe write failed")?;
            self.writer
                .flush()
                .await
                .map_err(|_| "mcp pipe write failed")?;
            read_capped_line(&mut self.reader, MAX_RESPONSE_BYTES).await
        };
        let bytes = tokio::time::timeout(timeout, exchange)
            .await
            .map_err(|_| "command timed out")??;
        let response: Value =
            serde_json::from_slice(&bytes).map_err(|_| "mcp response was not JSON")?;
        // The reply must be for *this* command. A mismatched id means the
        // pipe is desynced (e.g. a late reply to an earlier request); the
        // caller drops the pipe on this error, and the command gets a
        // generic error instead of another command's result.
        if !response_id_matches(request, &response) {
            return Err("mcp response id mismatch");
        }
        Ok(response)
    }
}

/// Does `response` answer `request`? Exact JSON equality of the ids —
/// the MCP layer echoes the id verbatim, so anything else (missing,
/// null, a different command's id) is not this command's reply.
fn response_id_matches(request: &Value, response: &Value) -> bool {
    match (request.get("id"), response.get("id")) {
        (Some(request_id), Some(response_id)) => request_id == response_id,
        _ => false,
    }
}

impl Drop for McpPipe {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Read one `\n`-terminated line, refusing to buffer more than `cap` bytes.
async fn read_capped_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    cap: usize,
) -> std::result::Result<Vec<u8>, &'static str> {
    let mut buf = Vec::new();
    loop {
        let chunk = reader
            .fill_buf()
            .await
            .map_err(|_| "mcp pipe read failed")?;
        if chunk.is_empty() {
            return Err("mcp pipe closed");
        }
        match chunk.iter().position(|b| *b == b'\n') {
            Some(end) => {
                if buf.len() + end > cap {
                    return Err("mcp response exceeds the relay size limit");
                }
                buf.extend_from_slice(&chunk[..end]);
                reader.consume(end + 1);
                return Ok(buf);
            }
            None => {
                let len = chunk.len();
                if buf.len() + len > cap {
                    return Err("mcp response exceeds the relay size limit");
                }
                buf.extend_from_slice(chunk);
                reader.consume(len);
            }
        }
    }
}

/// Exponential backoff with a little jitter, reset after any success.
struct Backoff {
    current: Duration,
}

impl Backoff {
    fn new() -> Self {
        Self {
            current: BACKOFF_START,
        }
    }
    fn reset(&mut self) {
        self.current = BACKOFF_START;
    }
    async fn sleep(&mut self) {
        let jitter_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| (d.subsec_nanos() % 250) as u64)
            .unwrap_or(0);
        tokio::time::sleep(self.current + Duration::from_millis(jitter_ms)).await;
        self.current = (self.current * 2).min(BACKOFF_MAX);
    }
}

/// HTTPS client for one relay + device identity. Redirects are refused so
/// the secret header can never be forwarded to another origin.
struct RelayClient {
    http: reqwest::Client,
    base: Url,
    config: RelayConfig,
}

/// Minimum TLS version for the relay connection. rustls already refuses
/// anything below TLS 1.2; pinning it here keeps that guarantee explicit
/// if the TLS backend ever changes.
const MIN_TLS_VERSION: reqwest::tls::Version = reqwest::tls::Version::TLS_1_2;

/// Build the relay HTTP client for `base` (already validated by
/// [`validate_relay_url`]). Redirects are refused, and for an HTTPS relay
/// `https_only` forbids any plain-HTTP request from this client at all,
/// so the device secret cannot be downgraded even if a future code path
/// constructed a different URL. The loopback-HTTP development relay is
/// the one exception, and only because its base URL is loopback HTTP.
fn build_http_client(base: &Url) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(base.scheme() == "https")
        .min_tls_version(MIN_TLS_VERSION)
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("alydeskai/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| RelayError::Transport("cannot initialize HTTP client"))
}

impl RelayClient {
    fn new(config: RelayConfig) -> Result<Self> {
        let base = validate_relay_url(&config.url)?;
        let http = build_http_client(&base)?;
        Ok(Self { http, base, config })
    }

    fn endpoint(&self, path: &str, query: &[(&str, &str)]) -> Url {
        let mut url = self.base.clone();
        let prefix = url.path().trim_end_matches('/').to_string();
        url.set_path(&format!("{prefix}{path}"));
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        url
    }

    /// Relay PC auth: `X-Device-Id` + `Authorization: Bearer <secret>`.
    /// The bearer value is marked sensitive so reqwest/debug output
    /// redacts it; redirects are refused at the client level, so it can
    /// never be forwarded to another origin.
    fn device_auth(&self, request: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        let mut bearer = reqwest::header::HeaderValue::from_str(&format!(
            "Bearer {}",
            self.config.device_secret
        ))
        .map_err(|_| RelayError::Config("device_secret is not header-safe".into()))?;
        bearer.set_sensitive(true);
        Ok(request
            .header("X-Device-Id", &self.config.device_id)
            .header(reqwest::header::AUTHORIZATION, bearer))
    }

    /// Send one request and parse a capped JSON body. Error messages never
    /// carry the URL (it contains the device_id) or the response body.
    async fn send_json(&self, request: reqwest::RequestBuilder, max_body: usize) -> Result<Value> {
        self.send_json_inner(request, max_body, false).await
    }

    /// Like `send_json`, but a 404 with a JSON body is returned instead of
    /// an error: `POST /pc/pair/status` reports `not_found` that way.
    async fn send_json_allow_404(
        &self,
        request: reqwest::RequestBuilder,
        max_body: usize,
    ) -> Result<Value> {
        self.send_json_inner(request, max_body, true).await
    }

    async fn send_json_inner(
        &self,
        request: reqwest::RequestBuilder,
        max_body: usize,
        allow_404: bool,
    ) -> Result<Value> {
        let mut response = request.send().await.map_err(|e| {
            RelayError::Transport(if e.is_timeout() {
                "request timed out"
            } else if e.is_connect() {
                "cannot connect to relay"
            } else {
                "request failed"
            })
        })?;
        let status = response.status();
        if !status.is_success() && !(allow_404 && status.as_u16() == 404) {
            return Err(RelayError::Http(status.as_u16()));
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > max_body {
                        return Err(RelayError::Protocol("relay response too large"));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(_) => return Err(RelayError::Transport("response body interrupted")),
            }
        }
        if body.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_slice(&body)
            .map_err(|_| RelayError::Protocol("relay response is not JSON"))
    }

    /// `POST /pc/pair/start` → pairing code to show the owner, or
    /// `AlreadyPaired` when this identity is already approved.
    async fn pair_start(&self, device_name: &str) -> Result<PairStart> {
        let body = self
            .send_json(
                self.http
                    .post(self.endpoint("/pc/pair/start", &[]))
                    .timeout(HTTP_TIMEOUT)
                    .json(&json!({
                        "device_id": self.config.device_id,
                        "device_secret": self.config.device_secret,
                        "device_name": device_name,
                    })),
                MAX_SMALL_BODY,
            )
            .await?;
        parse_pair_start(&body)
    }

    /// `POST /pc/pair/status` `{device_id, device_secret}` → pairing state.
    /// `not_found` arrives as HTTP 404 with a JSON body, hence allow-404.
    async fn pair_status(&self) -> Result<PairStatus> {
        let body = self
            .send_json_allow_404(
                self.http
                    .post(self.endpoint("/pc/pair/status", &[]))
                    .timeout(HTTP_TIMEOUT)
                    .json(&json!({
                        "device_id": self.config.device_id,
                        "device_secret": self.config.device_secret,
                    })),
                MAX_SMALL_BODY,
            )
            .await?;
        parse_pair_status(&body)
    }

    /// `GET /pc/poll?timeout=25` long-poll. `204` (empty body) and an
    /// empty-object 200 both mean nothing queued.
    async fn poll(&self) -> Result<Vec<Command>> {
        let timeout = POLL_TIMEOUT_SECS.to_string();
        let request = self.device_auth(
            self.http
                .get(self.endpoint("/pc/poll", &[("timeout", timeout.as_str())]))
                .timeout(POLL_HTTP_TIMEOUT),
        )?;
        let body = self.send_json(request, MAX_POLL_BODY).await?;
        parse_poll(&body)
    }

    /// `POST /pc/respond` with exactly one of `result`/`error`, split from
    /// the local JSON-RPC `response`.
    async fn respond(&self, command: &Command, response: &Value) -> Result<()> {
        let mut payload = respond_payload(response);
        if let Some(object) = payload.as_object_mut() {
            object.insert("command_id".into(), command.command_id.clone());
            object.insert("nonce".into(), command.nonce.clone());
        }
        let request = self.device_auth(
            self.http
                .post(self.endpoint("/pc/respond", &[]))
                .timeout(HTTP_TIMEOUT)
                .json(&payload),
        )?;
        self.send_json(request, MAX_SMALL_BODY).await?;
        Ok(())
    }
}

/// Show the pairing code prominently for the owner to approve. The code is
/// sanitized first: it is server-supplied text headed for a terminal.
fn display_pairing_code(code: &str, expires_in: u64, device_name: &str) {
    let code = sanitize_display(code, 64);
    let name = sanitize_display(device_name, 64);
    let rule = "=".repeat(56);
    eprintln!("\n{rule}");
    eprintln!("  AlyDeskAi relay pairing");
    eprintln!("  Device: {name}");
    eprintln!("\n      Pairing code:   {code}\n");
    eprintln!("  Approve this code in your relay / Muse to pair this PC.");
    eprintln!(
        "  The code expires in about {} minute(s).",
        expires_in.div_ceil(60)
    );
    eprintln!("{rule}\n");
}

/// Drive pairing until the owner approves. Returns `Ok(())` once paired.
/// A relay that rejects our identity outright (401/403/409 on pair/start —
/// e.g. its database was reset, or this device_id is paired under a
/// different secret) is surfaced so the caller can mint a fresh identity
/// once, rather than looping forever on a dead secret.
async fn ensure_paired(client: &RelayClient, device_name: &str) -> Result<()> {
    let mut backoff = Backoff::new();
    loop {
        match client.pair_status().await {
            Ok(PairStatus::Approved) => {
                eprintln!("[relay] paired; waiting for commands");
                return Ok(());
            }
            // Pending from an earlier run: we no longer know that code, so
            // start a fresh round (the relay replaces the pending pairing).
            // Expired/denied/not_found likewise need a new code.
            Ok(
                PairStatus::Pending
                | PairStatus::Expired
                | PairStatus::Denied
                | PairStatus::NotFound,
            )
            | Err(RelayError::Http(401 | 403 | 404)) => {}
            Err(e) => {
                eprintln!("[relay] pairing status check failed ({e}); retrying");
                backoff.sleep().await;
                continue;
            }
        }
        let (code, expires_in, poll_interval) = match client.pair_start(device_name).await {
            Ok(PairStart::AlreadyPaired) => {
                eprintln!("[relay] paired; waiting for commands");
                return Ok(());
            }
            Ok(PairStart::Pending {
                code,
                expires_in,
                poll_interval,
            }) => (code, expires_in, poll_interval),
            Err(e @ RelayError::Http(401 | 403 | 409)) => return Err(e),
            Err(e) => {
                eprintln!("[relay] pairing start failed ({e}); retrying");
                backoff.sleep().await;
                continue;
            }
        };
        backoff.reset();
        display_pairing_code(&code, expires_in, device_name);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(expires_in);
        loop {
            tokio::time::sleep(Duration::from_secs(poll_interval)).await;
            match client.pair_status().await {
                Ok(PairStatus::Approved) => {
                    eprintln!("[relay] paired; waiting for commands");
                    return Ok(());
                }
                Ok(PairStatus::Pending) => {}
                Ok(PairStatus::Denied) => {
                    eprintln!("[relay] pairing was denied; requesting a new code");
                    break;
                }
                Ok(PairStatus::Expired | PairStatus::NotFound) => {
                    eprintln!("[relay] pairing code expired; requesting a new one");
                    break;
                }
                Err(RelayError::Http(401 | 403 | 404)) => {}
                Err(e) => {
                    eprintln!("[relay] pairing status check failed ({e}); still waiting");
                }
            }
            if tokio::time::Instant::now() >= deadline {
                eprintln!("[relay] pairing code expired; requesting a new one");
                break;
            }
        }
    }
}

/// Post a response, retrying transient failures a few times. The command
/// has already executed (or been refused) by this point, so a lost reply
/// must never cause re-execution — the replay cache covers redelivery.
async fn respond_with_retry(
    client: &RelayClient,
    command: &Command,
    response: &Value,
    label: &str,
) {
    let mut backoff = Backoff::new();
    for attempt in 0..3 {
        match client.respond(command, response).await {
            Ok(()) => return,
            Err(e) => {
                if attempt == 2 {
                    eprintln!("[relay] could not deliver response ({e})");
                    audit(label, "respond_failed");
                } else {
                    backoff.sleep().await;
                }
            }
        }
    }
}

/// Validate, execute (via the MCP pipe), audit, and answer one command.
async fn process_command(
    client: &RelayClient,
    control: &ControlHandle,
    pipe: &mut Option<McpPipe>,
    replay: &mut ReplayCache,
    command: &Command,
    allow_ungated: bool,
) {
    let label = audit_label(&command.request);
    let request = match validate_command(command, replay, now_unix()) {
        Ok(request) => request,
        Err(reject) => {
            audit(label, reject.outcome);
            if reject.respond {
                let response = rpc_error(&command.request, reject.message);
                respond_with_retry(client, command, &response, label).await;
            }
            return;
        }
    };
    if pipe.is_none() {
        *pipe = Some(McpPipe::spawn(control.clone(), allow_ungated));
    }
    // Never execute past the relay's expiry: the relay rejects a late
    // response and its MCP caller has already timed out, so running on
    // would be an unobserved side effect. (validate_command has already
    // checked expires_at parses and is within the lifetime cap.)
    let remaining = parse_expiry(&command.expires_at)
        .map(|expires_at| expires_at - now_unix())
        .unwrap_or(0)
        .clamp(1, MAX_COMMAND_LIFETIME_SECS);
    let timeout = COMMAND_TIMEOUT.min(Duration::from_secs(remaining as u64));
    let Some(pipe_ref) = pipe.as_mut() else {
        audit(label, "pipe_missing");
        let response = rpc_error(&request, "local MCP pipe unavailable");
        respond_with_retry(client, command, &response, label).await;
        return;
    };
    let response = match pipe_ref.call(&request, timeout).await {
        Ok(response) => response,
        Err(why) => {
            // Pipe is desynced or dead; drop it so the next command gets a
            // fresh MCP connection (and must re-observe before acting).
            *pipe = None;
            audit(label, "pipe_error");
            rpc_error(&request, why)
        }
    };
    let response = cap_response(response);
    audit(label, audit_outcome(&response));
    respond_with_retry(client, command, &response, label).await;
}

/// Run relay client mode until interrupted (the caller handles Ctrl-C).
/// Outbound connections only; reconnects with backoff; re-enters pairing
/// if the relay reports the device unpaired or unknown.
pub async fn run(control: ControlHandle, options: RelayOptions) -> Result<()> {
    enable_utf8_console();
    let path = relay_config_path()?;
    let mut config = resolve_config(&path, options.url.as_deref())?;
    let device_name = default_device_name(options.device_name.as_deref());
    eprintln!(
        "[relay] connecting to {} as device {} ({})",
        config.url, config.device_id, device_name
    );
    if options.allow_ungated {
        eprintln!(
            "[relay] WARNING: --relay-allow-ungated is set: screenshots are              released and ungated actions execute without owner confirmation;              only gate-classified destructive actions are confirmed"
        );
    } else {
        eprintln!(
            "[relay] remote screenshots and every remote action require              owner confirmation on the HUD (tools/list, session_status and              session_stop do not)"
        );
    }
    let mut client = RelayClient::new(config.clone())?;
    let mut pipe: Option<McpPipe> = None;
    let mut replay = ReplayCache::persistent(path.with_file_name("relay-replay.json"));
    let mut regenerated = false;

    loop {
        match ensure_paired(&client, &device_name).await {
            Ok(()) => {}
            Err(RelayError::Http(401 | 403 | 409)) if !regenerated => {
                // The relay rejects this identity (reset database, revoked
                // device, …). Mint a fresh one once and pair from scratch;
                // the owner still has to approve the new code.
                regenerated = true;
                eprintln!(
                    "[relay] relay rejected this device identity; \
                     minting a fresh one and re-pairing"
                );
                config = RelayConfig::fresh(config.url.clone());
                save_config(&path, &config)?;
                client = RelayClient::new(config.clone())?;
                continue;
            }
            Err(e) => return Err(e),
        }

        let mut backoff = Backoff::new();
        loop {
            let started = tokio::time::Instant::now();
            match client.poll().await {
                Ok(commands) => {
                    backoff.reset();
                    if commands.is_empty() {
                        // A well-behaved relay held the long poll; if it
                        // answered instantly, don't hot-loop against it.
                        if started.elapsed() < Duration::from_secs(1) {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                        continue;
                    }
                    for command in &commands {
                        process_command(
                            &client,
                            &control,
                            &mut pipe,
                            &mut replay,
                            command,
                            options.allow_ungated,
                        )
                        .await;
                    }
                }
                Err(RelayError::Http(401 | 403 | 404)) => {
                    eprintln!("[relay] relay no longer recognises this device; re-pairing");
                    break;
                }
                Err(e) => {
                    eprintln!("[relay] poll failed ({e}); reconnecting");
                    backoff.sleep().await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(nonce: &str, expires_at: Value, request: Value) -> Command {
        Command {
            command_id: json!("cmd-1"),
            nonce: json!(nonce),
            expires_at,
            request,
        }
    }

    fn observe_request(arguments: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": "desktop_observe", "arguments": arguments}})
    }

    #[test]
    fn url_validation_requires_https_except_loopback() {
        assert!(validate_relay_url("https://relay.example.com").is_ok());
        assert!(validate_relay_url("https://relay.example.com:8443/base").is_ok());
        assert!(validate_relay_url("http://localhost:8080").is_ok());
        assert!(validate_relay_url("http://127.0.0.1:8080").is_ok());
        assert!(validate_relay_url("http://[::1]:8080").is_ok());
        for bad in [
            "http://relay.example.com",
            "http://192.168.1.10:8080",
            "ws://relay.example.com",
            "ftp://relay.example.com",
            "https://user:pass@relay.example.com",
            "https://relay.example.com/?token=1",
            "https://relay.example.com/#frag",
            "relay.example.com",
            "",
        ] {
            assert!(validate_relay_url(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn observe_max_size_is_clamped_and_filled_in() {
        // Missing max_size would mean full display: filled with the cap.
        let mut req = observe_request(json!({}));
        clamp_observe(&mut req);
        assert_eq!(req["params"]["arguments"]["max_size"], json!([1280, 800]));

        // Oversized: clamped per axis.
        let mut req = observe_request(json!({"max_size": [3840, 2160]}));
        clamp_observe(&mut req);
        assert_eq!(req["params"]["arguments"]["max_size"], json!([1280, 800]));

        // One axis over, one under.
        let mut req = observe_request(json!({"max_size": [2000, 600]}));
        clamp_observe(&mut req);
        assert_eq!(req["params"]["arguments"]["max_size"], json!([1280, 600]));

        // Already small: untouched. Monitor selector preserved.
        let mut req = observe_request(json!({"monitor_id": "right", "max_size": [640, 360]}));
        clamp_observe(&mut req);
        assert_eq!(req["params"]["arguments"]["max_size"], json!([640, 360]));
        assert_eq!(req["params"]["arguments"]["monitor_id"], json!("right"));

        // No arguments object at all: created with the cap.
        let mut req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": "desktop_observe"}});
        clamp_observe(&mut req);
        assert_eq!(req["params"]["arguments"]["max_size"], json!([1280, 800]));

        // Other tools are untouched.
        let mut req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": "desktop_act", "arguments": {"max_size": [9999, 9999]}}});
        clamp_observe(&mut req);
        assert_eq!(req["params"]["arguments"]["max_size"], json!([9999, 9999]));
    }

    #[test]
    fn observe_null_and_malformed_max_size_cannot_bypass_the_clamp() {
        // Regression: `max_size: null` used to pass through untouched and
        // deserialize in the MCP layer as None = full display.
        for arguments in [
            json!({"max_size": null}),
            json!({"max_size": "huge"}),
            json!({"max_size": [null, null]}),
            json!({"max_size": [3840]}),
            json!({"max_size": [3840, 2160, 1]}),
            json!({"max_size": [-3840, 2160]}),
            json!({"max_size": [3840.0, 2160.0]}),
            json!({"max_size": [0, 2160]}),
            json!({"max_size": {"width": 3840, "height": 2160}}),
        ] {
            let mut req = observe_request(arguments.clone());
            clamp_observe(&mut req);
            assert_eq!(
                req["params"]["arguments"]["max_size"],
                json!([1280, 800]),
                "{arguments} must be forced to the cap"
            );
        }
        // `arguments: null` is normalized to a capped observe, not
        // forwarded as a shape whose meaning is up to the MCP layer.
        let mut req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": "desktop_observe", "arguments": null}});
        clamp_observe(&mut req);
        assert_eq!(req["params"]["arguments"]["max_size"], json!([1280, 800]));

        // End to end through validate_command: the forwarded request for a
        // null max_size carries the cap.
        let now = 1_700_000_000;
        let mut replay = ReplayCache::default();
        let cmd = command(
            "n-null-size",
            json!(now + 120),
            observe_request(json!({"max_size": null})),
        );
        let forwarded = validate_command(&cmd, &mut replay, now).unwrap();
        assert_eq!(
            forwarded["params"]["arguments"]["max_size"],
            json!([1280, 800])
        );
    }

    #[test]
    fn expiry_parsing_accepts_common_shapes() {
        assert_eq!(parse_expiry(&json!(1_700_000_000)), Some(1_700_000_000));
        assert_eq!(
            parse_expiry(&json!(1_700_000_000_000i64)),
            Some(1_700_000_000)
        );
        assert_eq!(parse_expiry(&json!("1700000000")), Some(1_700_000_000));
        assert_eq!(
            parse_expiry(&json!("2023-11-14T22:13:20Z")),
            Some(1_700_000_000)
        );
        assert_eq!(
            parse_expiry(&json!("2023-11-15T01:13:20+03:00")),
            Some(1_700_000_000)
        );
        assert_eq!(
            parse_expiry(&json!("2023-11-14T22:13:20.123Z")),
            Some(1_700_000_000)
        );
        for bad in [
            json!(null),
            json!(true),
            json!("soon"),
            json!({}),
            json!([]),
        ] {
            assert_eq!(parse_expiry(&bad), None, "{bad}");
        }
    }

    #[test]
    fn expired_and_implausible_commands_are_refused() {
        let now = 1_700_000_000;
        let mut replay = ReplayCache::default();
        let req = || json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});

        let expired = command("n-expired", json!(now - 60), req());
        let err = validate_command(&expired, &mut replay, now).unwrap_err();
        assert_eq!(err.outcome, "rejected_expired");
        assert!(err.respond);

        let far = command("n-far", json!(now + MAX_COMMAND_LIFETIME_SECS + 60), req());
        let err = validate_command(&far, &mut replay, now).unwrap_err();
        assert_eq!(err.outcome, "rejected_invalid");

        let missing = command("n-missing", Value::Null, req());
        assert_eq!(
            validate_command(&missing, &mut replay, now)
                .unwrap_err()
                .outcome,
            "rejected_invalid"
        );

        // Within the skew grace and within lifetime: accepted, clamp applied.
        let fresh = command("n-fresh", json!(now + 120), observe_request(json!({})));
        let forwarded = validate_command(&fresh, &mut replay, now).unwrap();
        assert_eq!(
            forwarded["params"]["arguments"]["max_size"],
            json!([1280, 800])
        );
    }

    #[test]
    fn replayed_nonce_is_refused_without_a_response() {
        let now = 1_700_000_000;
        let mut replay = ReplayCache::default();
        let req = || json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});

        let first = command("same-nonce", json!(now + 120), req());
        assert!(validate_command(&first, &mut replay, now).is_ok());

        // Same nonce again — even with a later expiry — is a replay, and
        // gets no response (the original delivery owns the reply).
        let replayed = command("same-nonce", json!(now + 300), req());
        let err = validate_command(&replayed, &mut replay, now).unwrap_err();
        assert_eq!(err.outcome, "rejected_replay");
        assert!(!err.respond);

        // A different nonce still goes through.
        let other = command("other-nonce", json!(now + 120), req());
        assert!(validate_command(&other, &mut replay, now).is_ok());

        // An expired command does not burn its nonce: a fresh command that
        // legitimately reuses the value after expiry is judged on its own
        // expiry. (The cache entry is pruned once retention passes.)
        let mut cache = ReplayCache::default();
        assert!(cache.check_and_insert("n", now + 10, now));
        assert!(!cache.check_and_insert("n", now + 10, now + 5));
        assert!(cache.check_and_insert("n", now + 100, now + 11));
    }

    #[test]
    fn persistent_replay_cache_survives_restart_and_second_instance() {
        let dir = std::env::temp_dir().join(format!(
            "alydeskai-replay-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("relay-replay.json");
        let now = 1_700_000_000;
        // Second instance created before the first records anything
        // (two AlyDeskAi processes sharing one identity).
        let mut second = ReplayCache::persistent(path.clone());
        let mut first = ReplayCache::persistent(path.clone());
        assert!(first.check_and_insert("nonce-1", now + 600, now));
        // Redelivery to the other instance: recognised via reload.
        assert!(!second.check_and_insert("nonce-1", now + 600, now));
        // Restart: a fresh cache over the same file still refuses it.
        let mut restarted = ReplayCache::persistent(path.clone());
        assert!(!restarted.check_and_insert("nonce-1", now + 600, now));
        // A different nonce still goes through; expired entries prune.
        assert!(restarted.check_and_insert("nonce-2", now + 600, now));
        assert!(restarted.check_and_insert("nonce-1", now + 1200, now + 601));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_instances_cannot_both_claim_the_same_nonce() {
        // Regression: reload-check-persist without a cross-process lock
        // let two instances polling at once both miss the nonce and both
        // execute; concurrent distinct nonces could also clobber each
        // other's persisted entries.
        let dir = std::env::temp_dir().join(format!(
            "alydeskai-replay-race-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("relay-replay.json");
        let now = 1_700_000_000;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let claims: Vec<bool> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let barrier = barrier.clone();
                    let path = path.clone();
                    scope.spawn(move || {
                        let mut cache = ReplayCache::persistent(path);
                        barrier.wait();
                        cache.check_and_insert("raced-nonce", now + 600, now)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(
            claims.iter().filter(|claimed| **claimed).count(),
            1,
            "exactly one instance may claim the nonce: {claims:?}"
        );

        // Distinct nonces claimed concurrently are all persisted (no
        // lost update from a clobbering rename).
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        std::thread::scope(|scope| {
            for i in 0..8 {
                let barrier = barrier.clone();
                let path = path.clone();
                scope.spawn(move || {
                    let mut cache = ReplayCache::persistent(path);
                    barrier.wait();
                    assert!(cache.check_and_insert(&format!("nonce-{i}"), now + 600, now));
                });
            }
        });
        let mut restarted = ReplayCache::persistent(path.clone());
        for i in 0..8 {
            assert!(
                !restarted.check_and_insert(&format!("nonce-{i}"), now + 600, now),
                "nonce-{i} must survive concurrent persists"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_cache_fails_closed_when_the_lock_is_held() {
        let dir = std::env::temp_dir().join(format!(
            "alydeskai-replay-lock-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("relay-replay.json");
        let now = 1_700_000_000;
        // Another holder (a wedged instance, or a local process that
        // grabbed the lock file) must cause refusal, not execution
        // without the replay check.
        let held = acquire_replay_lock(&path, Duration::from_secs(1)).unwrap();
        let mut cache = ReplayCache::persistent(path.clone());
        assert!(!cache.check_and_insert_with_lock_timeout(
            "nonce-1",
            now + 600,
            now,
            Duration::from_millis(100)
        ));
        drop(held);
        // Once released, the same nonce is claimable exactly once.
        assert!(cache.check_and_insert("nonce-1", now + 600, now));
        assert!(!cache.check_and_insert("nonce-1", now + 600, now));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_tools_list_and_tools_call_are_relayed() {
        let now = 1_700_000_000;
        let mut replay = ReplayCache::default();
        for method in ["initialize", "ping", "resources/list", "session_resume"] {
            let cmd = command(
                &format!("n-{method}"),
                json!(now + 120),
                json!({"jsonrpc": "2.0", "id": 1, "method": method}),
            );
            assert_eq!(
                validate_command(&cmd, &mut replay, now)
                    .unwrap_err()
                    .outcome,
                "rejected_invalid",
                "{method}"
            );
        }
    }

    #[test]
    fn notifications_and_oversized_requests_are_refused() {
        let now = 1_700_000_000;
        let mut replay = ReplayCache::default();

        let notification = command(
            "n-note",
            json!(now + 120),
            json!({"jsonrpc": "2.0", "method": "tools/call",
                   "params": {"name": "session_stop", "arguments": {}}}),
        );
        assert_eq!(
            validate_command(&notification, &mut replay, now)
                .unwrap_err()
                .outcome,
            "rejected_invalid"
        );

        let huge = command(
            "n-huge",
            json!(now + 120),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": "desktop_act",
                              "arguments": {"action": {"text": "x".repeat(MAX_REQUEST_BYTES)}}}}),
        );
        assert_eq!(
            validate_command(&huge, &mut replay, now)
                .unwrap_err()
                .outcome,
            "rejected_too_large"
        );
    }

    #[test]
    fn server_supplied_display_text_cannot_inject_terminal_escapes() {
        assert_eq!(sanitize_display("AB\x1b[31mCD\nEF", 64), "AB[31mCDEF");
        assert_eq!(sanitize_display("  123 456  ", 64), "123 456");
        assert_eq!(sanitize_display(&"x".repeat(100), 8), "xxxxxxxx");
    }

    #[test]
    fn audit_label_is_allowlisted() {
        assert_eq!(audit_label(&observe_request(json!({}))), "desktop_observe");
        let sneaky = json!({"method": "tools/call",
                            "params": {"name": "desktop_act\n[relay] tool=x outcome=ok"}});
        assert_eq!(audit_label(&sneaky), "tools/call");
        assert_eq!(audit_label(&json!({"method": "evil"})), "other");
        assert_eq!(
            audit_outcome(&json!({"result": {"isError": true}})),
            "tool_error"
        );
        assert_eq!(audit_outcome(&json!({"error": {"code": -1}})), "rpc_error");
        assert_eq!(audit_outcome(&json!({"result": {}})), "ok");
    }

    #[test]
    fn config_debug_redacts_the_secret() {
        let config = RelayConfig::fresh("https://relay.example.com".into());
        let debug = format!("{config:?}");
        assert!(!debug.contains(&config.device_secret), "{debug}");
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn config_persists_with_0600_and_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "alydeskai-relay-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("relay.json");
        let config = resolve_config(&path, Some("https://relay.example.com")).unwrap();
        // Reloading without --url reuses the same identity.
        let again = resolve_config(&path, None).unwrap();
        assert_eq!(again.device_id, config.device_id);
        assert_eq!(again.device_secret, config.device_secret);
        // Same host, different path: identity kept, URL updated.
        let moved = resolve_config(&path, Some("https://relay.example.com/v2")).unwrap();
        assert_eq!(moved.device_id, config.device_id);
        assert!(moved.url.ends_with("/v2"));
        // Different host: fresh identity, old secret not carried over.
        let other = resolve_config(&path, Some("https://other.example.com")).unwrap();
        assert_ne!(other.device_id, config.device_id);
        assert_ne!(other.device_secret, config.device_secret);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "relay.json must be 0600");
            // A relay.json loosened since (or written by an older build)
            // is tightened back to 0600 on load, before the secret is read.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let reloaded = resolve_config(&path, None).unwrap();
            assert_eq!(reloaded.device_secret, other.device_secret);
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "load must re-tighten relay.json");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_parsing_synthesizes_jsonrpc_request() {
        // 204 reaches parse_poll as an empty object; null command likewise.
        assert!(parse_poll(&json!({})).unwrap().is_empty());
        assert!(parse_poll(&json!({"command": null})).unwrap().is_empty());
        let commands = parse_poll(&json!({"command": {
            "command_id": "abc123", "nonce": "n1", "method": "tools/call",
            "params": {"name": "session_status", "arguments": {}},
            "expires_at": 1_700_000_120}}))
        .unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command_id, json!("abc123"));
        assert_eq!(commands[0].nonce, json!("n1"));
        assert_eq!(
            commands[0].request,
            json!({"jsonrpc": "2.0", "id": "abc123", "method": "tools/call",
                   "params": {"name": "session_status", "arguments": {}}})
        );
        // Missing params default to {}; missing method is preserved as
        // null so validate_command refuses it with a correlated error.
        let commands = parse_poll(&json!({"command": {
            "command_id": "x", "nonce": "n", "expires_at": 1}}))
        .unwrap();
        assert_eq!(commands[0].request["params"], json!({}));
        assert_eq!(commands[0].request["method"], Value::Null);
        assert!(parse_poll(&json!({"command": {"command_id": "a"}})).is_err());
        assert!(parse_poll(&json!([])).is_err());
    }

    #[test]
    fn pair_status_and_start_parsing_match_relay_contract() {
        for (text, expected) in [
            ("approved", PairStatus::Approved),
            ("pending", PairStatus::Pending),
            ("expired", PairStatus::Expired),
            ("denied", PairStatus::Denied),
            ("not_found", PairStatus::NotFound),
        ] {
            assert_eq!(
                parse_pair_status(&json!({"status": text})).unwrap(),
                expected
            );
        }
        assert!(parse_pair_status(&json!({"paired": true})).is_err());
        assert!(parse_pair_status(&json!({"status": "whatever"})).is_err());

        match parse_pair_start(&json!({"status": "pending",
                                      "pairing_code": "ABCD-EFGH",
                                      "expires_in": 600, "poll_interval": 3}))
        .unwrap()
        {
            PairStart::Pending {
                code,
                expires_in,
                poll_interval,
            } => {
                assert_eq!(code, "ABCD-EFGH");
                assert_eq!((expires_in, poll_interval), (600, 3));
            }
            PairStart::AlreadyPaired => panic!("expected pending"),
        }
        assert!(matches!(
            parse_pair_start(&json!({"status": "already_paired"})).unwrap(),
            PairStart::AlreadyPaired
        ));
        // The old mismatched shape (bare `code`) is not accepted.
        assert!(parse_pair_start(&json!({"code": "ABCD-EFGH"})).is_err());
    }

    #[test]
    fn respond_payload_is_result_xor_error() {
        assert_eq!(
            respond_payload(&json!({"jsonrpc": "2.0", "id": "c", "result": {"tools": []}})),
            json!({"result": {"tools": []}})
        );
        assert_eq!(
            respond_payload(&json!({"jsonrpc": "2.0", "id": "c",
                                    "error": {"code": -32601, "message": "nope"}})),
            json!({"error": {"code": -32601, "message": "nope"}})
        );
        // Null result: relay reads it as absent, so send {} instead.
        assert_eq!(
            respond_payload(&json!({"result": null})),
            json!({"result": {}})
        );
        // Malformed responses become a generic error, never a bare payload
        // the relay would reject with 400 (result/error both absent).
        for bad in [
            json!({}),
            json!({"error": "boom"}),
            json!({"error": {"code": "x"}}),
        ] {
            let payload = respond_payload(&bad);
            assert_eq!(payload["error"]["code"], json!(-32000), "{bad}");
            assert!(payload.get("result").is_none(), "{bad}");
        }
        // Both present: error wins.
        let both = respond_payload(&json!({"result": {}, "error": {"code": 1, "message": "m"}}));
        assert!(both.get("result").is_none() && both.get("error").is_some());
    }

    #[test]
    fn oversized_response_is_capped_for_the_relay() {
        let big = json!({"jsonrpc": "2.0", "id": "c",
                         "result": {"data": "x".repeat(MAX_RELAY_PAYLOAD_BYTES)}});
        let capped = cap_response(big);
        assert_eq!(capped["id"], json!("c"));
        assert!(capped.get("result").is_none());
        assert!(
            capped["error"]["message"]
                .as_str()
                .unwrap()
                .contains("size limit")
        );
        let small = json!({"jsonrpc": "2.0", "id": "c", "result": {}});
        assert_eq!(cap_response(small.clone()), small);
    }

    #[test]
    fn fresh_device_secret_meets_relay_minimum() {
        let config = RelayConfig::fresh("https://relay.example.com".into());
        assert!(config.device_secret.len() >= MIN_DEVICE_SECRET_LEN);
        // The relay's minimum is 32 (relay.py MIN_DEVICE_SECRET_LEN); the
        // client previously accepted 24 and would loop at pairing.
        assert_eq!(MIN_DEVICE_SECRET_LEN, 32);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn persisted_identity_must_match_the_relay_contract() {
        let base = RelayConfig::fresh("https://relay.example.com".into());
        let with = |device_id: &str, secret_len: usize| RelayConfig {
            device_id: device_id.to_string(),
            device_secret: "a".repeat(secret_len),
            url: base.url.clone(),
        };
        // Secret length: 31 is refused here, 32 (the relay minimum) passes.
        assert!(with(&base.device_id, 31).validate().is_err());
        assert!(with(&base.device_id, 32).validate().is_ok());
        // device_id shape matches relay.py DEVICE_ID_RE
        // (^[A-Za-z0-9][A-Za-z0-9._-]{2,63}$): UUIDs pass; too short,
        // too long, and non-alphanumeric-first ids are refused on load
        // instead of failing pair/start forever.
        assert!(with(&base.device_id, 64).validate().is_ok());
        assert!(with("abc", 64).validate().is_ok());
        assert!(with("a.b-c_d", 64).validate().is_ok());
        for bad in ["", "ab", "-abc", ".abc", "_abc", "a b", "ab/c"] {
            assert!(with(bad, 64).validate().is_err(), "{bad:?} must be refused");
        }
        assert!(with(&"a".repeat(64), 64).validate().is_ok());
        assert!(with(&"a".repeat(65), 64).validate().is_err());
    }

    #[test]
    fn http_client_pins_tls_floor_and_https_only() {
        assert_eq!(MIN_TLS_VERSION, reqwest::tls::Version::TLS_1_2);
        // HTTPS relay: builds (https_only + TLS floor applied inside).
        let https = validate_relay_url("https://relay.example.com").unwrap();
        assert!(build_http_client(&https).is_ok());
        // Loopback HTTP development relay still builds; https_only is
        // scoped to HTTPS bases so this stays usable.
        let loopback = validate_relay_url("http://127.0.0.1:8080").unwrap();
        assert!(build_http_client(&loopback).is_ok());
    }

    #[test]
    fn mcp_response_id_must_match_the_command() {
        let request = json!({"jsonrpc": "2.0", "id": "cmd-1", "method": "tools/list"});
        assert!(response_id_matches(
            &request,
            &json!({"jsonrpc": "2.0", "id": "cmd-1", "result": {}})
        ));
        for bad in [
            json!({"jsonrpc": "2.0", "id": "cmd-2", "result": {}}),
            json!({"jsonrpc": "2.0", "id": null, "result": {}}),
            json!({"jsonrpc": "2.0", "result": {}}),
            json!({"jsonrpc": "2.0", "id": 1, "result": {}}),
        ] {
            assert!(!response_id_matches(&request, &bad), "{bad}");
        }
        // Empty/float command ids are refused before the pipe, so they
        // can never draw an uncorrelated null-id error response.
        let now = 1_700_000_000;
        let mut replay = ReplayCache::default();
        for id in [json!(""), json!(1.5), json!(null), json!(true)] {
            let mut cmd = command(
                "n-bad-id",
                json!(now + 120),
                json!({"jsonrpc": "2.0", "method": "tools/list"}),
            );
            cmd.request["id"] = id.clone();
            cmd.command_id = id;
            assert_eq!(
                validate_command(&cmd, &mut replay, now)
                    .unwrap_err()
                    .outcome,
                "rejected_invalid"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_relay_json_gets_owner_only_acl_and_still_round_trips() {
        // The DACL must stay exactly owner-only/protected; weakening it
        // (adding a group, dropping the P flag) fails this pin.
        assert_eq!(windows_acl::OWNER_ONLY_SDDL, "D:P(A;;FA;;;OW)");
        let dir = std::env::temp_dir().join(format!(
            "alydeskai-relay-acl-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("relay.json");
        let config = resolve_config(&path, Some("https://relay.example.com")).unwrap();
        // Owner can still read it back and replace it (fresh identity on
        // host change rewrites the file under the protected DACL).
        let again = resolve_config(&path, None).unwrap();
        assert_eq!(again.device_secret, config.device_secret);
        let other = resolve_config(&path, Some("https://other.example.com")).unwrap();
        assert_ne!(other.device_secret, config.device_secret);
        let reloaded = resolve_config(&path, None).unwrap();
        assert_eq!(reloaded.device_secret, other.device_secret);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn capped_line_reader_enforces_the_cap() {
        let (mut write, read) = tokio::io::duplex(1024);
        let mut reader = BufReader::new(read);
        write.write_all(b"{\"ok\":true}\n").await.unwrap();
        let line = read_capped_line(&mut reader, 64).await.unwrap();
        assert_eq!(line, br#"{"ok":true}"#);
        write.write_all(&[b'x'; 128]).await.unwrap();
        write.write_all(b"\n").await.unwrap();
        assert!(read_capped_line(&mut reader, 64).await.is_err());
    }
}
