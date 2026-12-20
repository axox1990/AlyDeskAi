//! Line-delimited JSON-RPC. Only the transport writes to stdout.
//!
//! Safety boundaries (SECURITY-AUDIT.md H5): there is deliberately no
//! `session_resume` tool — a physical stop/pause can only be undone locally
//! at the HUD, never by an MCP client. Desktop actions require the envelope
//! issued by a recent `desktop_observe` on this same connection; the server
//! never fabricates an envelope for an action, so blind actions are refused.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{self, AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::{
    control::{
        self, Action, ControlError, ControlHandle, ControlStatus, Envelope, ResultMsg,
        SessionState, Update,
    },
    desktop::{CaptureRequest, Observation},
    overlay::OverlayShape,
    ui_copy::ERR_MCP_BLOCKED,
};

#[derive(Debug, Error)]
pub enum McpError {
    #[error("MCP is unavailable")]
    Unavailable,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Control(#[from] ControlError),
}

/// Largest accepted JSON-RPC line. Longer lines are discarded up to the
/// newline and answered with an error, keeping the connection usable.
const MAX_LINE_BYTES: usize = 1 << 20;
/// An observation fences actions only while it is this fresh. After that the
/// client must `desktop_observe` again: the screen may have changed on its
/// own even though no owner action intervened.
const MAX_OBSERVATION_AGE: Duration = Duration::from_secs(30);
/// Bounds on a single action, so one call cannot queue hours of typing or
/// an unbounded overlay (audit Low: unbounded MCP action sizes).
const MAX_TEXT_BYTES: usize = 8 * 1024;
const MAX_CHORD_KEYS: usize = 8;
const MAX_KEY_BYTES: usize = 32;
const MAX_SEMANTIC_BYTES: usize = 2 * 1024;
const MAX_LABEL_BYTES: usize = 512;
const MAX_SHAPES: usize = 64;
const MAX_WAIT: Duration = Duration::from_secs(120);
const MAX_ID_BYTES: usize = 256;

/// What this connection has actually been shown. An action envelope is only
/// honoured for the latest observation served here, while it is fresh.
#[derive(Default)]
struct McpState {
    last_observation: Option<(u64, tokio::time::Instant)>,
}

type SharedState = Arc<Mutex<McpState>>;

/// Where an MCP connection's commands originate, and therefore how much
/// owner confirmation they need. A local stdio client is a process the
/// owner launched on this machine; a relay connection is a remote model
/// (e.g. Gemini) reached through a network relay, where relay compromise
/// or screen-content prompt injection must not silently observe or act.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpOrigin {
    /// Local client: gate-classified destructive actions are confirmed.
    #[default]
    Local,
    /// Relay client, default: `desktop_observe` frames are released only
    /// after owner confirmation, and every `desktop_act` /
    /// `overlay_annotate` is confirmed, gated or not. `tools/list`,
    /// `session_status` and `session_stop` stay unconfirmed (discovery,
    /// read-only state, and the fail-safe halt).
    RemoteConfirmAll,
    /// Relay client with the owner's explicit opt-out: only
    /// gate-classified actions are confirmed, exactly like local.
    RemoteGateOnly,
}

/// All desktop requests go through the owner. Stdout is reserved for JSON-RPC.
pub async fn serve_stdio(control: ControlHandle) -> Result<(), McpError> {
    serve_rw(control, BufReader::new(io::stdin()), io::stdout()).await
}

enum Packet {
    Request(Value),
    Response(Value),
}

impl Packet {
    fn calls(&self, tool: &str) -> bool {
        matches!(self, Packet::Request(value)
            if value["method"] == "tools/call" && value["params"]["name"] == tool)
    }
}

/// Run the stdio protocol on any pair of asynchronous streams.
pub async fn serve_rw(
    control: ControlHandle,
    reader: impl AsyncBufRead + Unpin,
    writer: impl AsyncWrite + Unpin,
) -> Result<(), McpError> {
    serve_rw_with_origin(control, reader, writer, McpOrigin::Local).await
}

/// `serve_rw` for a connection with a known origin (the relay client).
pub async fn serve_rw_with_origin(
    control: ControlHandle,
    mut reader: impl AsyncBufRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    origin: McpOrigin,
) -> Result<(), McpError> {
    let state: SharedState = Arc::default();
    let mut lines = LineReader::default();
    let mut queued = VecDeque::<Packet>::new();
    let mut eof = false;
    loop {
        let packet = match queued.pop_front() {
            Some(packet) => packet,
            None if eof => break,
            None => match lines.read_packet(&mut reader).await? {
                Some(packet) => packet,
                None => break,
            },
        };
        // Keep ordinary requests and responses ordered. A stop must still reach
        // the owner while a slow action or capture is waiting on the same pipe.
        let active = frame(&control, &state, packet, origin);
        tokio::pin!(active);
        let response = loop {
            tokio::select! {
                biased;
                response = &mut active => break response,
                read = lines.read_packet(&mut reader), if !eof && queued.len() < 32 => {
                    let Some(mut next) = read? else { eof = true; continue; };
                    if next.calls("session_stop")
                        && !matches!(control.status().await?.state, SessionState::Paused | SessionState::Terminated | SessionState::Editing) {
                        let Some(reply) = frame(&control, &state, next, origin).await else { continue; };
                        next = Packet::Response(reply);
                    }
                    queued.push_back(next);
                }
            }
        };
        if let Some(response) = response {
            let mut encoded = serde_json::to_vec(&response)?;
            encoded.push(b'\n');
            writer.write_all(&encoded).await?;
            writer.flush().await?;
        }
    }
    Ok(())
}

/// Cancel-safe capped line reader: progress lives in `self`, and bytes are
/// consumed synchronously after each `fill_buf`, so dropping the future in
/// `select!` (when the active request finishes first) loses nothing.
#[derive(Default)]
struct LineReader {
    buf: Vec<u8>,
    oversized: bool,
}

impl LineReader {
    /// Next packet, or `None` at end of input. A final line without a
    /// trailing newline is still delivered, as before.
    async fn read_packet(
        &mut self,
        reader: &mut (impl AsyncBufRead + Unpin),
    ) -> Result<Option<Packet>, McpError> {
        loop {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                // EOF.
                if self.oversized {
                    self.oversized = false;
                    self.buf.clear();
                    return Ok(Some(oversized_packet()));
                }
                if self.buf.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(decode(&mut self.buf)));
            }
            match chunk.iter().position(|byte| *byte == b'\n') {
                Some(end) => {
                    if !self.oversized {
                        if self.buf.len() + end > MAX_LINE_BYTES {
                            self.oversized = true;
                        } else {
                            self.buf.extend_from_slice(&chunk[..end]);
                        }
                    }
                    reader.consume(end + 1);
                    if self.oversized {
                        self.oversized = false;
                        self.buf.clear();
                        return Ok(Some(oversized_packet()));
                    }
                    return Ok(Some(decode(&mut self.buf)));
                }
                None => {
                    let len = chunk.len();
                    if !self.oversized {
                        if self.buf.len() + len > MAX_LINE_BYTES {
                            self.oversized = true;
                            self.buf.clear();
                        } else {
                            self.buf.extend_from_slice(chunk);
                        }
                    }
                    reader.consume(len);
                }
            }
        }
    }
}

fn oversized_packet() -> Packet {
    Packet::Response(json!({"jsonrpc":"2.0","id":null,
        "error":error(-32600, format!("Request line exceeds {MAX_LINE_BYTES} bytes"))}))
}

fn decode(line: &mut Vec<u8>) -> Packet {
    let request = match serde_json::from_slice(line) {
        Ok(value) => Packet::Request(value),
        Err(_) => {
            Packet::Response(json!({"jsonrpc":"2.0","id":null,"error":error(-32700,"Parse error")}))
        }
    };
    line.clear();
    request
}

fn error(code: i32, message: impl Into<String>) -> Value {
    json!({"code": code, "message": message.into()})
}

async fn frame(
    control: &ControlHandle,
    state: &SharedState,
    packet: Packet,
    origin: McpOrigin,
) -> Option<Value> {
    let request = match packet {
        Packet::Request(request) => request,
        Packet::Response(response) => return Some(response),
    };
    let id = request.get("id");
    let method = request.get("method").and_then(Value::as_str);
    if request["jsonrpc"] != "2.0"
        || method.is_none()
        || id.is_some_and(|id| !id.is_string() && !id.is_i64() && !id.is_u64())
    {
        return Some(json!({"jsonrpc":"2.0","id":null,"error":error(-32600,"Invalid Request")}));
    }
    // Notifications carry no id. In particular, never run a fire-and-forget mutation.
    let id = id?;
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    let response = match dispatch(control, state, method?, params, origin).await {
        Ok(result) => json!({"jsonrpc":"2.0", "id":id, "result":result}),
        Err(error) => json!({"jsonrpc":"2.0", "id":id, "error":error}),
    };
    Some(response)
}

async fn dispatch(
    control: &ControlHandle,
    state: &SharedState,
    method: &str,
    params: Value,
    origin: McpOrigin,
) -> Result<Value, Value> {
    if !params.is_object() {
        return Err(error(-32602, "Invalid params"));
    }
    match method {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18"))
                .unwrap_or("2025-11-25");
            Ok(json!({
                "protocolVersion":version,
                "capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"alydeskai","version":env!("CARGO_PKG_VERSION")}
            }))
        }
        "ping" => Ok(json!({})),
        "tools/call" => call(control, state, params, origin).await,
        "tools/list" => Ok(json!({"tools":tools()})),
        _ => Err(error(-32601, "Method not found")),
    }
}

fn tools() -> Value {
    let number = json!({"type":"integer","minimum":0});
    let text = json!({"type":"string"});
    let point = json!({
        "type":"object","required":["x","y"],
        "properties":{"x":{"type":"number","minimum":0,"maximum":1},"y":{"type":"number","minimum":0,"maximum":1}}
    });
    let target = json!({"type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,
        "properties":{"point":point,"query":text}});
    let rect = json!({"type":"object","required":["x","y","width","height"],
        "properties":{"x":{"type":"integer"},"y":{"type":"integer"},"width":number,"height":number}});
    // The envelope is issued by desktop_observe and must be passed back
    // unchanged, observation_id included: actions without a recent
    // observation on this connection are refused, never fenced by a
    // server-fabricated envelope.
    let envelope = json!({
        "type":"object","required":["session_id","generation_id","seq","command_id","observation_id","scene_revision"],
        "properties":{"session_id":text,"generation_id":number,"seq":number,"command_id":text,
            "observation_id":number,"scene_revision":number}
    });
    let circle = json!({"type":"object","required":["center","radius_px"],"properties":{"center":point,"radius_px":{"type":"number","exclusiveMinimum":0}}});
    let box_shape = json!({"type":"object","required":["bounds"],"properties":{"bounds":rect}});
    let arrow =
        json!({"type":"object","required":["from","to"],"properties":{"from":point,"to":point}});
    let label =
        json!({"type":"object","required":["at","text"],"properties":{"at":point,"text":text}});
    let shape = json!({"type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,"properties":{
        "circle":circle,
        "box":box_shape,
        "arrow":arrow,
        "label":label
    }});
    let action = json!({
        "type":"object",
        "description":"Exactly one action key (for stopping or clearing overlays, use session_stop or overlay_annotate with shapes: []).",
        "minProperties":1,
        "maxProperties":1,
        "additionalProperties":false,
        "properties":{
            "text":{"type":"string","maxLength":MAX_TEXT_BYTES,"description":"Type literal text via Unicode injection; this is not a physical key press, so pages may see an empty KeyboardEvent.code. For a real key press (games, shortcut handlers), use key with a single-character chord instead."},
            "key":{"type":"object","description":"Press a real key chord, e.g. {\"chord\":[\"Down\"]} or {\"chord\":[\"s\"]} for a single printable character as a virtual-key press.","required":["chord"],"properties":{"chord":{"type":"array","items":{"type":"string","maxLength":MAX_KEY_BYTES},"minItems":1,"maxItems":MAX_CHORD_KEYS}}},
            "click":{"type":"object","required":["target","button","count"],"properties":{"target":target,"button":{"type":"string","enum":["left","right","middle"]},"count":{"type":"integer","minimum":1,"maximum":255}}},
            "move":{"type":"object","required":["target"],"properties":{"target":target}},
            "drag":{"type":"object","required":["from","to"],"properties":{"from":target,"to":target}},
            "scroll":{"type":"object","required":["target","delta"],"properties":{"target":target,"delta":{"type":"integer"}}},
            "inspect":{"type":"object","properties":{"target":target}},
            "wait":{"type":"object","required":["secs","nanos"],"properties":{"secs":number,"nanos":number}},
            "circle":circle,
            "box":box_shape,
            "arrow":arrow,
            "label":label
        }
    });
    let update = json!({"type":"object","minProperties":1,"maxProperties":1,"additionalProperties":false,
        "properties":{"ready":action,"semantic_action":{"type":"object","required":["intent","target","expected_effect"],
            "properties":{"intent":{"type":"string","description":"Use open_url, launch_app, focus_window or clipboard_paste for native operations."},"target":text,"expected_effect":text}}}});
    let empty = json!({"type":"object","properties":{},"additionalProperties":false});
    json!([
        {"name":"desktop_observe","description":"Capture a PNG and source display geometry without the HUD.","inputSchema":{
            "type":"object","additionalProperties":false,"properties":{"monitor_id":{"type":"string","minLength":1},"max_size":{"type":"array","items":{"type":"integer","minimum":1},"minItems":2,"maxItems":2}}}},
        {"name":"desktop_act","description":"Submit one action or semantic update (provide either action or update, not both). The envelope from the latest desktop_observe on this connection is required and must be fresh (re-observe after each action and when refused as stale); blind actions without an observation are refused. Destructive actions require local confirmation.","inputSchema":{
            "type":"object","properties":{"envelope":envelope,"action":action,"update":update},"required":["envelope"],"additionalProperties":false}},
        {"name":"overlay_annotate","description":"Append shapes on the captured desktop. An empty list clears the canvas. Requires the fresh envelope from the latest desktop_observe on this connection.","inputSchema":{
            "type":"object","properties":{"envelope":envelope,"base_revision":number,"shapes":{"type":"array","items":shape,"maxItems":MAX_SHAPES}},"required":["envelope","shapes"],"additionalProperties":false}},
        {"name":"session_status","description":"Read the current session state and revision counters.","inputSchema":empty},
        {"name":"session_stop","description":"Stop automation, release held input and flush audio. A stopped or paused session can only be resumed locally at the HUD; no MCP tool can resume it.","inputSchema":empty}
    ])
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Act {
    envelope: Option<Envelope>,
    action: Option<Action>,
    update: Option<Update>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Annotate {
    envelope: Option<Envelope>,
    base_revision: Option<u64>,
    shapes: Vec<OverlayShape>,
}

fn params<T: DeserializeOwned>(value: Value) -> Result<T, Value> {
    serde_json::from_value(value).map_err(|err| error(-32602, err.to_string()))
}

fn capture_params(args: Value) -> Result<CaptureRequest, Value> {
    // CaptureRequest permits missing fields. An unrecognized monitor selector
    // must not silently widen the capture to the whole desktop.
    if args.as_object().is_none_or(|fields| {
        fields
            .keys()
            .any(|key| !matches!(key.as_str(), "monitor_id" | "max_size"))
    }) {
        return Err(error(-32602, "Expected monitor_id or max_size"));
    }
    let request: CaptureRequest = params(args)?;
    if request
        .monitor_id
        .as_ref()
        .is_some_and(|id| id.trim().is_empty())
        || matches!(request.max_size, Some((0, _) | (_, 0)))
    {
        return Err(error(-32602, "Invalid capture region or size"));
    }
    Ok(request)
}

fn blocked(state: SessionState) -> Value {
    let state = json!(state);
    let message = ERR_MCP_BLOCKED.replacen("{}", state.as_str().unwrap_or("unknown"), 1);
    json!({"code":-32001,"message":message,"data":{"state":state}})
}

fn control_error(err: ControlError) -> Value {
    match err {
        ControlError::Blocked(state) => blocked(state),
        ControlError::InvalidRequest(reason) => error(-32602, reason),
        _ => error(-32000, err.to_string()),
    }
}

fn tool_result(data: Value, failed: bool) -> Value {
    json!({
        "content":[{"type":"text","text":data.to_string()}],
        "structuredContent":data,
        "isError":failed,
    })
}

/// Envelope issued with an observation for the client to pass back. Never
/// used to fence an action the client did not observe first.
fn envelope(status: &ControlStatus) -> Envelope {
    Envelope {
        session_id: status.session_id.clone(),
        generation_id: status.generation_id,
        scene_revision: status.scene_revision,
        command_id: format!("mcp-{}", status.next_seq),
        seq: status.next_seq,
        observation_id: status.observation_id,
    }
}

/// Require the envelope from a recent observation on this connection.
/// Fresh means: present, carrying an observation_id, that id is both the
/// owner's latest observation and the latest one served here, and it was
/// served within `MAX_OBSERVATION_AGE`. Anything else is refused so the
/// client re-observes instead of acting blind or on a stale screen.
fn require_fresh_envelope(
    state: &SharedState,
    status: &ControlStatus,
    envelope: Option<Envelope>,
) -> Result<Envelope, Value> {
    let envelope = envelope.ok_or_else(|| {
        error(
            -32602,
            "envelope required: call desktop_observe first and pass its envelope unchanged",
        )
    })?;
    if envelope.session_id.len() > MAX_ID_BYTES || envelope.command_id.len() > MAX_ID_BYTES {
        return Err(error(-32602, "envelope identifiers too long"));
    }
    let observation_id = envelope.observation_id.ok_or_else(|| {
        error(
            -32602,
            "envelope.observation_id required: call desktop_observe first and pass its envelope unchanged",
        )
    })?;
    let served = state.lock().unwrap().last_observation;
    let fresh_here = matches!(served, Some((id, at))
        if id == observation_id && at.elapsed() <= MAX_OBSERVATION_AGE);
    if !fresh_here || status.observation_id != Some(observation_id) {
        return Err(error(
            -32002,
            "stale observation: call desktop_observe again and act on its fresh envelope",
        ));
    }
    Ok(envelope)
}

/// Bound one action/update so a single call cannot queue unbounded work.
fn validate_update(update: &Update) -> Result<(), Value> {
    fn too_large(what: &str) -> Value {
        error(-32602, format!("{what} exceeds the MCP size limit"))
    }
    match update {
        Update::Ready(action) => match action {
            Action::Text(text) if text.len() > MAX_TEXT_BYTES => Err(too_large("text")),
            Action::Key { chord }
                if chord.len() > MAX_CHORD_KEYS
                    || chord.iter().any(|key| key.len() > MAX_KEY_BYTES) =>
            {
                Err(too_large("key chord"))
            }
            Action::Wait(duration) if *duration > MAX_WAIT => Err(too_large("wait")),
            Action::Label { text, .. } if text.len() > MAX_LABEL_BYTES => {
                Err(too_large("label text"))
            }
            _ => Ok(()),
        },
        Update::SemanticAction {
            intent,
            target,
            expected_effect,
        } if intent.len() > MAX_SEMANTIC_BYTES
            || target.len() > MAX_SEMANTIC_BYTES
            || expected_effect.len() > MAX_SEMANTIC_BYTES =>
        {
            Err(too_large("semantic action"))
        }
        Update::SceneDelta { changes, .. } if changes.len() > MAX_SHAPES => {
            Err(too_large("shapes"))
        }
        _ => Ok(()),
    }
}

async fn call(
    control: &ControlHandle,
    state: &SharedState,
    request: Value,
    origin: McpOrigin,
) -> Result<Value, Value> {
    let name = request["name"]
        .as_str()
        .ok_or_else(|| error(-32602, "Expected a tool name"))?;
    let args = request
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return Err(error(-32602, "Expected an arguments object"));
    }
    match name {
        // No session_resume: undoing a physical stop/pause is local-HUD only.
        "session_status" | "session_stop" => {
            if args != json!({}) {
                return Err(error(-32602, "This tool takes no arguments"));
            }
            if name == "session_stop" {
                control.stop().await.map_err(control_error)?;
            }
            let status = control.status().await.map_err(control_error)?;
            return Ok(tool_result(json!(status), false));
        }
        "desktop_observe" | "desktop_act" | "overlay_annotate" => {}
        _ => return Err(error(-32602, "Unknown tool")),
    }

    // Parse desktop_act first: stopping must never wait on an envelope or a
    // blocked state, so a stop action goes straight to the owner halt.
    let mut act = None;
    if name == "desktop_act" {
        let parsed: Act = params(args.clone())?;
        let update = match (parsed.action, parsed.update) {
            (Some(action), None) => Update::Ready(action),
            (None, Some(update @ (Update::Ready(_) | Update::SemanticAction { .. }))) => update,
            _ => return Err(error(-32602, "Provide one action or semantic update")),
        };
        if matches!(update, Update::Ready(Action::Stop)) {
            control.stop().await.map_err(control_error)?;
            let status = control.status().await.map_err(control_error)?;
            return Ok(tool_result(
                json!({"status":"executed","state":status.state}),
                false,
            ));
        }
        act = Some((parsed.envelope, update));
    }

    let status = control.status().await.map_err(control_error)?;
    if control::blocked(status.state) {
        return Err(blocked(status.state));
    }
    let (header, update) = match name {
        "desktop_observe" => {
            let capture = capture_params(args)?;
            let observation = if origin == McpOrigin::RemoteConfirmAll {
                control.observe_remote(capture).await
            } else {
                control.observe(capture).await
            }
            .map_err(control_error)?;
            state.lock().unwrap().last_observation =
                Some((observation.observation_id, tokio::time::Instant::now()));
            return screenshot(envelope(&status), observation).await;
        }
        "desktop_act" => {
            let (envelope, update) =
                act.ok_or_else(|| error(-32602, "desktop_act arguments were not parsed"))?;
            validate_update(&update)?;
            (require_fresh_envelope(state, &status, envelope)?, update)
        }
        _ => {
            let annotation: Annotate = params(args)?;
            let header = require_fresh_envelope(state, &status, annotation.envelope)?;
            let base_revision = annotation.base_revision.unwrap_or(header.scene_revision);
            let update = Update::SceneDelta {
                base_revision,
                changes: annotation.shapes,
            };
            validate_update(&update)?;
            (header, update)
        }
    };
    let outcome = if origin == McpOrigin::RemoteConfirmAll {
        control.submit_remote(header, update).await
    } else {
        control.submit_mcp(header, update).await
    }
    .map_err(control_error)?;
    // An executed action changes the screen the observation described, so
    // it cannot fence another action: the client must re-observe. (Annotate
    // is already fenced by the scene-revision bump.)
    if name == "desktop_act"
        && matches!(outcome, ResultMsg::Executed { .. } | ResultMsg::Verified(_))
    {
        state.lock().unwrap().last_observation = None;
    }
    let data = match outcome {
        ResultMsg::Executed { receipt, timings } => json!({
            "status":"executed", "observation_id":receipt.observation_id,
            "timings":{"queued":timings.queued,"grounding":timings.grounding,"execution":timings.execution}
        }),
        ResultMsg::Verified(evidence) => json!({
            "status":"verified","observation_id":evidence.observation_id,
            "verdict":evidence.verdict,"elapsed":evidence.elapsed
        }),
        ResultMsg::Failed(reason) => {
            return Ok(tool_result(
                json!({"status":"failed","reason":reason}),
                true,
            ));
        }
        ResultMsg::Nack {
            reason,
            current_generation,
            current_revision,
        } => {
            let status = control.status().await.map_err(control_error)?;
            if let Some(review_id) = status.review_id {
                return Ok(tool_result(
                    json!({"status":"reviewing","review_id":review_id,"reason":reason}),
                    false,
                ));
            }
            if control::blocked(status.state) {
                return Err(blocked(status.state));
            }
            return Ok(tool_result(
                json!({
                    "status":"nack","reason":reason,"current_generation":current_generation,"current_revision":current_revision
                }),
                true,
            ));
        }
    };
    Ok(tool_result(data, false))
}

async fn screenshot(mut header: Envelope, observation: Observation) -> Result<Value, Value> {
    let frame = observation.frame;
    let (width, height) = frame.dimensions();
    let data = tokio::task::spawn_blocking(move || {
        let mut png = Vec::new();
        PngEncoder::new(&mut png).write_image(&frame, width, height, ExtendedColorType::Rgba8)?;
        Ok::<_, image::ImageError>(STANDARD.encode(png))
    })
    .await
    .map_err(|_| error(-32603, "Image encoder unavailable"))?
    .map_err(|err| error(-32603, err.to_string()))?;
    header.observation_id = Some(observation.observation_id);
    // Omit structuredContent on image-bearing responses: clients such as Codex
    // CLI serialize structuredContent alone and drop the sibling image block.
    let meta = json!({
        "observation_id": observation.observation_id,
        "envelope": header,
        "bounds": observation.bounds,
        "monitors": observation.monitors,
        "active_window": observation.active_window,
        "pointer": observation.pointer,
        "width": width,
        "height": height,
    });
    Ok(json!({
        "content": [
            {"type": "text", "text": meta.to_string()},
            {"type": "image", "mimeType": "image/png", "data": data},
        ],
        "isError": false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains_key(value: &Value, needle: &str) -> bool {
        match value {
            Value::Object(map) => {
                map.contains_key(needle) || map.values().any(|entry| contains_key(entry, needle))
            }
            Value::Array(items) => items.iter().any(|entry| contains_key(entry, needle)),
            _ => false,
        }
    }

    #[test]
    fn tool_schemas_avoid_one_of_and_keep_action_wire_compatibility() {
        let list = tools();
        assert!(!contains_key(&list, "oneOf"));
        let act = list
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "desktop_act")
            .unwrap();
        let action = &act["inputSchema"]["properties"]["action"];
        assert_eq!(action["type"], "object");
        let props = action["properties"].as_object().unwrap();
        for key in [
            "text", "key", "click", "move", "drag", "scroll", "inspect", "wait", "circle", "box",
            "arrow", "label",
        ] {
            assert!(props.contains_key(key), "missing action schema key {key}");
        }
        assert_eq!(props["click"]["properties"]["button"]["type"], "string");
        assert!(
            params::<Act>(json!({
                "action": {
                    "click": {
                        "target": {"point": {"x": 0.5, "y": 0.5}},
                        "button": "left",
                        "count": 1
                    }
                }
            }))
            .is_ok()
        );
        assert!(
            params::<Act>(json!({
                "action": {
                    "circle": {"center": {"x": 0.25, "y": 0.25}, "radius_px": 10.0}
                }
            }))
            .is_ok()
        );
        assert!(params::<Act>(json!({"action": "stop"})).is_ok());
        assert!(params::<Act>(json!({"action": "clear"})).is_ok());
    }

    #[test]
    fn capture_arguments_preserve_monitor_and_resolution() {
        let capture = capture_params(json!({"monitor_id":"right", "max_size":[640, 360]})).unwrap();
        assert_eq!(capture.monitor_id.as_deref(), Some("right"));
        assert_eq!(capture.max_size, Some((640, 360)));
    }

    #[test]
    fn semantic_update_accepts_the_frozen_wire_format_and_rejects_a_remote_confirmation() {
        let update = json!({"semantic_action":{
            "intent":"focus_window", "target":"Notes", "expected_effect":"Notes has focus"
        }});
        let args: Act = params(json!({"update":update})).unwrap();
        assert!(
            matches!(args.update, Some(Update::SemanticAction { target, .. }) if target == "Notes")
        );
        assert!(params::<Act>(json!({"update":update, "confirm":true})).is_err());
    }

    #[test]
    fn no_resume_tool_and_actions_require_an_envelope() {
        let list = tools();
        let names: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(!names.contains(&"session_resume"), "{names:?}");
        for name in ["desktop_act", "overlay_annotate"] {
            let tool = list
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap();
            let required = tool["inputSchema"]["required"].as_array().unwrap();
            assert!(required.iter().any(|field| field == "envelope"), "{name}");
        }
    }

    fn status_with_observation(observation_id: Option<u64>) -> ControlStatus {
        ControlStatus {
            state: SessionState::Ready,
            session_id: "s".into(),
            generation_id: 1,
            scene_revision: 0,
            observation_id,
            next_seq: 1,
            review_id: None,
        }
    }

    fn envelope_with_observation(observation_id: Option<u64>) -> Envelope {
        Envelope {
            session_id: "s".into(),
            generation_id: 1,
            seq: 1,
            command_id: "c".into(),
            observation_id,
            scene_revision: 0,
        }
    }

    #[test]
    fn fresh_envelope_must_be_observed_here_recently_and_still_latest() {
        let state: SharedState = Arc::default();
        let status = status_with_observation(Some(7));
        // No envelope, and envelope without an observation: refused.
        assert_eq!(
            require_fresh_envelope(&state, &status, None).unwrap_err()["code"],
            -32602
        );
        assert_eq!(
            require_fresh_envelope(&state, &status, Some(envelope_with_observation(None)))
                .unwrap_err()["code"],
            -32602
        );
        // Fabricated id never served on this connection: stale.
        assert_eq!(
            require_fresh_envelope(&state, &status, Some(envelope_with_observation(Some(7))))
                .unwrap_err()["code"],
            -32002
        );
        // Served here just now and still the owner's latest: accepted.
        state.lock().unwrap().last_observation = Some((7, tokio::time::Instant::now()));
        assert!(
            require_fresh_envelope(&state, &status, Some(envelope_with_observation(Some(7))))
                .is_ok()
        );
        // Owner has since observed something else: stale.
        assert_eq!(
            require_fresh_envelope(
                &state,
                &status_with_observation(Some(8)),
                Some(envelope_with_observation(Some(7)))
            )
            .unwrap_err()["code"],
            -32002
        );
        // Served here but too long ago: stale.
        state.lock().unwrap().last_observation = Some((
            7,
            tokio::time::Instant::now() - MAX_OBSERVATION_AGE - Duration::from_secs(1),
        ));
        assert_eq!(
            require_fresh_envelope(&state, &status, Some(envelope_with_observation(Some(7))))
                .unwrap_err()["code"],
            -32002
        );
    }

    #[test]
    fn action_sizes_are_capped() {
        assert!(validate_update(&Update::Ready(Action::Text("x".repeat(MAX_TEXT_BYTES)))).is_ok());
        assert!(
            validate_update(&Update::Ready(Action::Text("x".repeat(MAX_TEXT_BYTES + 1)))).is_err()
        );
        assert!(
            validate_update(&Update::Ready(Action::Key {
                chord: vec!["a".into(); MAX_CHORD_KEYS + 1],
            }))
            .is_err()
        );
        assert!(
            validate_update(&Update::Ready(Action::Wait(
                MAX_WAIT + Duration::from_secs(1)
            )))
            .is_err()
        );
        assert!(
            validate_update(&Update::SemanticAction {
                intent: "open_url".into(),
                target: "x".repeat(MAX_SEMANTIC_BYTES + 1),
                expected_effect: "y".into(),
            })
            .is_err()
        );
    }
}
