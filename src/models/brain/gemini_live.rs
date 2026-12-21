//! Gemini Live uses one duplex socket per open stream. Capture and playback
//! are mono signed little-endian PCM at 16 kHz and 24 kHz respectively.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use serde_json::{Value, json};
use tokio::time::Instant;
use url::Url;

use super::{
    Brain, BrainEvent, BrainInput, Ctx, Input, ModelError, Output, ProfileConfig,
    echo::EchoGate,
    media, tools,
    transport::{Events, Socket, Transport, invalid_response, output, receive, send},
};
use crate::{
    control::{ResultMsg, Update},
    models::{
        Pcm, SCREEN_CONTENT_GUARD, ScopePolicy, Speech, SpeechEvent, brain_system_instruction,
    },
};

const API_PATH: &str =
    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const MALFORMED_CALL_LIMIT: usize = 3;
const MAX_COALESCED_OBSERVATIONS: usize = 64;
type EncodedFrame = (u64, u64, Result<String, ModelError>);

impl Update {
    pub(crate) const LIVE_TOOL_CANCELLED: &str = "Tool call cancelled";
}

/// Conversation memory shared by every socket this brain opens. The owner
/// retires a dialogue after each turn (and a mic toggle/stop can too), so
/// without this each utterance started a brand-new Live session and the
/// model forgot the task it had just agreed to ("نفذ" -> "ننفذ ايه؟").
/// Two layers: the server session-resumption handle when the provider
/// issues one, plus a local transcript replayed as clientContent history
/// when no handle is available.
#[derive(Default)]
struct Memory {
    handle: Option<String>,
    /// Full setup was rejected once: go straight to compat on every
    /// later socket instead of paying a failed setup + warning each
    /// reconnect (Aly 2026-12-21: repeated advanced-settings warning
    /// and slow voice).
    compat_needed: bool,
    /// (is_model, text) in order, bounded.
    history: VecDeque<(bool, String)>,
}

const HISTORY_LIMIT: usize = 48;
const HISTORY_ENTRY_CHARS: usize = 2_000;

impl Memory {
    fn record(&mut self, is_model: bool, text: &str) {
        let text: String = text.trim().chars().take(HISTORY_ENTRY_CHARS).collect();
        if text.is_empty() {
            return;
        }
        // Merge consecutive fragments from the same side.
        if let Some((last_model, last)) = self.history.back_mut()
            && *last_model == is_model
            && last.chars().count() + text.chars().count() <= HISTORY_ENTRY_CHARS
        {
            if !last.ends_with([' ', '\n']) {
                last.push(' ');
            }
            last.push_str(&text);
            return;
        }
        self.history.push_back((is_model, text));
        while self.history.len() > HISTORY_LIMIT {
            self.history.pop_front();
        }
    }
}

#[derive(Clone)]
pub(in crate::models) struct Live {
    motor: super::MotorMode,
    policy: ScopePolicy,
    transport: Transport,
    model: String,
    memory: Arc<Mutex<Memory>>,
    /// Frozen OFF by default (crate::features): no resumption handle,
    /// no context compression, no transcript replay/recording.
    memory_enabled: bool,
}

enum Destination {
    Brain(Events<BrainEvent>),
    Speech(Events<SpeechEvent>),
}

enum ServeEnd {
    Done,
    /// Server closed the socket (goAway/session limit) while the owner
    /// still wants this dialogue: reconnect and resume. `progress` marks
    /// a socket that actually produced a reply/tool call, which resets
    /// the reconnect budget; repeated closes without progress exhaust it
    /// and surface as an error instead of silence.
    Reconnect {
        progress: bool,
    },
}

/// Budget for the Gemini setup acknowledgement (`setupComplete`).
const SETUP_ACK_TIMEOUT: Duration = Duration::from_secs(15);

/// Clamp JSON-Schema numeric bounds recursively. The declarations carry
/// `i32::MIN..=i32::MAX` / `u32::MAX` bounds; a strict schema compiler may
/// reject those extremes even though the field itself is documented-valid,
/// so the wire schema never sends anything beyond ±1,000,000. Local tool
/// argument validation is unchanged.
fn clamp_schema_bounds(value: &mut Value) {
    const LIMIT: f64 = 1_000_000.0;
    match value {
        Value::Object(fields) => {
            for (key, field) in fields.iter_mut() {
                if matches!(
                    key.as_str(),
                    "minimum"
                        | "maximum"
                        | "exclusiveMinimum"
                        | "exclusiveMaximum"
                        | "minLength"
                        | "maxLength"
                        | "minItems"
                        | "maxItems"
                        | "minProperties"
                        | "maxProperties"
                ) && let Some(number) = field.as_f64()
                    && number.abs() > LIMIT
                {
                    *field = json!(number.signum() * LIMIT);
                } else {
                    clamp_schema_bounds(field);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                clamp_schema_bounds(item);
            }
        }
        _ => {}
    }
}

/// Whether a setup-phase failure could plausibly be the setup *shape*
/// being rejected, making the compat retry worthwhile. Quota/auth/connect
/// failures would fail identically with the minimal shape (same key,
/// endpoint and model), so they surface immediately instead of doubling
/// the wait and masking the real error.
fn setup_retry_worthwhile(error: &ModelError) -> bool {
    let message = error.to_string().to_ascii_lowercase();
    // A provider 400 during setup can be the setup shape itself.
    if message.contains("provider rejected") && message.contains("(400)") {
        return true;
    }
    if [
        "dns lookup",
        "cannot reach",
        "connect timed out",
        "handshake rejected",
        "handshake failed",
        "provider rejected",
        "invalid model configuration",
        "invalid websocket endpoint",
    ]
    .iter()
    .any(|marker| message.contains(marker))
    {
        return false;
    }
    [
        "code 1007",
        "code 1008",
        "code 1011",
        "setup",
        "closed the connection during setup",
        "websocket closed",
        "websocket connection failed",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

impl Live {
    pub fn new(profile: &ProfileConfig, key: Option<&str>) -> Result<Self, ModelError> {
        Self::with_motor(profile, key, super::MotorMode::Unspecified)
    }

    pub(super) fn with_motor(
        profile: &ProfileConfig,
        key: Option<&str>,
        motor: super::MotorMode,
    ) -> Result<Self, ModelError> {
        Self::with_motor_and_policy(profile, key, motor, ScopePolicy::default())
    }

    pub(super) fn with_motor_and_policy(
        profile: &ProfileConfig,
        key: Option<&str>,
        motor: super::MotorMode,
        policy: ScopePolicy,
    ) -> Result<Self, ModelError> {
        let base = profile.endpoint_url()?;
        let mut url =
            Url::parse(base).map_err(|_| ModelError::Config("Invalid Gemini endpoint".into()))?;
        if url.path() == "/" {
            url.set_path(API_PATH);
        }
        let transport = Transport::new(url.as_str(), key, "x-goog-api-key")?;
        if !transport.websocket() {
            return Err(ModelError::Config(
                "Gemini Live requires a WebSocket endpoint".into(),
            ));
        }
        // gemini-live-1 (GA 2026-12-16) is Google's production Live model
        // with stronger multi-step tool completion; gemini-4-live stays
        // the setup-failure fallback below. Aly asked 2026-12-20 whether
        // an old model explained rambling complex tasks — it was current
        // but no longer the best available.
        let model = profile.model.as_deref().unwrap_or("gemini-live-1");
        Ok(Self {
            motor,
            policy,
            transport,
            model: format!("models/{}", model.trim_start_matches("models/")),
            memory: Arc::new(Mutex::new(Memory::default())),
            memory_enabled: crate::features::session_memory_enabled(),
        })
    }

    /// The setup frame for one socket. Brain sessions declare the desktop
    /// tools as BLOCKING function calls with plain JSON Schema
    /// (`parametersJsonSchema`): the declarations use JSON-Schema types
    /// ("object"/"string"/minimum/maximum), which the OpenAPI-subset
    /// `parameters` field does not accept as-is, and a non-blocking default
    /// lets the model announce a plan and end its turn before acting.
    /// Session resumption + context compression keep the conversation
    /// alive across sockets and past the audio+video session limit.
    ///
    /// `compat` is the minimal known-good shape (the pre-BLOCKING setup):
    /// `parameters`, no behavior, no resumption, no compression — used for
    /// one self-heal retry when the full setup is rejected before
    /// `setupComplete`, so a strict server-side schema compiler cannot
    /// brick the session silently. Transcription, the system instruction
    /// and the tools themselves stay in both shapes.
    #[cfg(test)]
    fn setup_message(&self, brain: bool, handle: Option<&str>, compat: bool) -> Value {
        self.setup_message_for(&self.model, brain, handle, compat)
    }

    fn setup_message_for(
        &self,
        model: &str,
        brain: bool,
        handle: Option<&str>,
        compat: bool,
    ) -> Value {
        let mut setup = json!({
            "model":model, "generationConfig":{"responseModalities":["AUDIO"]},
            "inputAudioTranscription":{}, "outputAudioTranscription":{},
            // Brain: act-don't-explain role + screen-content guard.
            // Speech-only: guard only, it has no tools to act with.
            "systemInstruction":{"parts":[{"text":match brain {
                true => brain_system_instruction(),
                false => SCREEN_CONTENT_GUARD.to_owned(),
            }}]}
        });
        if !compat && self.memory_enabled {
            setup["contextWindowCompression"] = json!({"slidingWindow":{}});
        }
        if brain {
            let declarations: Vec<Value> = tools::declarations(self.motor)
                .into_iter()
                .map(|mut declaration| {
                    if compat {
                        if let Some(parameters) = declaration.get_mut("parameters") {
                            clamp_schema_bounds(parameters);
                        }
                    } else {
                        if let Some(mut parameters) = declaration
                            .as_object_mut()
                            .and_then(|object| object.remove("parameters"))
                        {
                            clamp_schema_bounds(&mut parameters);
                            declaration["parametersJsonSchema"] = parameters;
                        }
                        declaration["behavior"] = json!("BLOCKING");
                    }
                    declaration
                })
                .collect();
            setup["tools"] = json!([{"functionDeclarations":declarations}]);
            if !compat && self.memory_enabled {
                setup["sessionResumption"] = match handle {
                    Some(handle) => json!({"handle":handle}),
                    None => json!({}),
                };
            }
        }
        json!({"setup":setup})
    }

    async fn run(
        &self,
        ctx: Ctx,
        mut input: Input<BrainInput>,
        destination: Destination,
    ) -> Result<(), ModelError> {
        let mut open = true;
        let mut reconnects = 0;
        loop {
            match self.serve(&ctx, &mut input, &destination, &mut open).await {
                Ok(ServeEnd::Done) => return Ok(()),
                Ok(ServeEnd::Reconnect { progress }) => {
                    // A socket that actually replied resets the budget;
                    // repeated closes without progress are a failure the
                    // owner must see, not a silent end of turn.
                    if progress {
                        reconnects = 0;
                    } else {
                        reconnects += 1;
                    }
                    if reconnects > 3 {
                        crate::diag::log("live_reconnect_budget_exhausted");
                        return Err(ModelError::Unavailable(
                            "Gemini Live kept closing the session without responding \
                             (reconnect budget exhausted)"
                                .into(),
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                // Setup failures already self-heal once with the compat
                // shape inside serve(); anything reaching here is real.
                Err(error) => return Err(error),
            }
        }
    }

    /// One connect + setup + setupComplete wait, with a bounded ack wait:
    /// a setup that hangs must fail loudly within seconds, not at the
    /// owner's 60s deadline with zero reaction in the panel.
    async fn connect_setup(
        &self,
        brain: bool,
        handle: Option<&str>,
        compat: bool,
    ) -> Result<Socket, ModelError> {
        self.connect_setup_model(&self.model.clone(), brain, handle, compat)
            .await
    }

    async fn connect_setup_model(
        &self,
        model: &str,
        brain: bool,
        handle: Option<&str>,
        compat: bool,
    ) -> Result<Socket, ModelError> {
        crate::diag::log(&format!(
            "live_connect_attempt compat={compat} brain={brain} resumption_handle={}",
            handle.is_some()
        ));
        let mut socket = self.transport.connect_with_retry("", true).await?;
        crate::diag::log(&format!("live_model={model}"));
        let setup = self.setup_message_for(model, brain, handle, compat);
        let tools = setup["setup"]["tools"][0]["functionDeclarations"]
            .as_array()
            .map_or(0, Vec::len);
        crate::diag::log(&format!(
            "live_setup_sent compat={compat} tools={tools} schema={} blocking={} \
             session_resumption={} context_compression={}",
            if compat {
                "parameters"
            } else {
                "parametersJsonSchema"
            },
            !compat && brain,
            setup["setup"].get("sessionResumption").is_some(),
            setup["setup"].get("contextWindowCompression").is_some(),
        ));
        send(&mut socket, setup).await?;
        let ack = tokio::time::timeout(SETUP_ACK_TIMEOUT, receive(&mut socket))
            .await
            .map_err(|_elapsed| {
                ModelError::Transport(format!(
                    "Gemini setup timed out after {}s (no setupComplete)",
                    SETUP_ACK_TIMEOUT.as_secs()
                ))
            })??
            .ok_or_else(|| {
                ModelError::Transport(
                    "Gemini closed the connection during setup (no setupComplete)".into(),
                )
            })?;
        if ack.get("setupComplete").is_none() {
            return Err(ModelError::Protocol("Expected Gemini setupComplete".into()));
        }
        crate::diag::log(&format!("live_setup_complete compat={compat}"));
        Ok(socket)
    }

    async fn serve(
        &self,
        ctx: &Ctx,
        input: &mut Input<BrainInput>,
        destination: &Destination,
        open: &mut bool,
    ) -> Result<ServeEnd, ModelError> {
        let brain = matches!(destination, Destination::Brain(_));
        let (handle, history) = if self.memory_enabled {
            let memory = self.memory.lock().unwrap();
            (
                memory.handle.clone(),
                memory.history.iter().cloned().collect::<Vec<_>>(),
            )
        } else {
            (None, Vec::new())
        };
        // Setup self-heal: if the full setup fails before setupComplete
        // (close/error/timeout — e.g. a strict schema compiler rejecting
        // the new fields), retry once with the minimal known-good shape
        // and tell Aly in the panel instead of failing silently.
        let start_compat = self.memory.lock().unwrap().compat_needed;
        let (mut socket, compat) = match self
            .connect_setup(brain, handle.as_deref(), start_compat)
            .await
        {
            Ok(socket) => (socket, start_compat),
            Err(first) if !setup_retry_worthwhile(&first) => {
                crate::diag::log(&format!(
                    "live_setup_failed compat=false retry_worthwhile=false error={first}"
                ));
                return Err(first);
            }
            Err(first) => {
                crate::diag::log(&format!("live_setup_failed compat=false error={first}"));
                match self.connect_setup(brain, None, true).await {
                    Ok(socket) => {
                        crate::diag::log("live_setup_compat_succeeded");
                        // The stored handle may be the stale part; drop it
                        // so the next socket tries the full setup clean,
                        // with the local transcript replayed below.
                        {
                            let mut memory = self.memory.lock().unwrap();
                            memory.handle = None;
                            memory.compat_needed = true;
                        }
                        // No panel warning: compat is an internal
                        // transport detail, and repeating it every
                        // reconnect read as a failure to Aly. The log
                        // above keeps the evidence.
                        (socket, true)
                    }
                    Err(second) => {
                        crate::diag::log(&format!("live_setup_failed compat=true error={second}"));
                        // Last resort: previous production Live model.
                        if self.model != "models/gemini-4-live" {
                            if let Ok(socket) = self
                                .connect_setup_model("models/gemini-4-live", brain, None, true)
                                .await
                            {
                                crate::diag::log("live_setup_fallback_model_succeeded");
                                self.memory.lock().unwrap().handle = None;
                                (socket, true)
                            } else {
                                return Err(ModelError::Transport(format!(
                                    "Gemini Live setup failed: {second} \
                                     (first setup attempt also failed: {first})"
                                )));
                            }
                        } else {
                            return Err(ModelError::Transport(format!(
                                "Gemini Live setup failed: {second} \
                                 (first setup attempt also failed: {first})"
                            )));
                        }
                    }
                }
            }
        };
        // No resumption handle (or compat mode, which has none): replay
        // the local transcript so this socket still remembers the task
        // from earlier turns.
        if brain && (compat || handle.is_none()) && !history.is_empty() {
            let turns: Vec<Value> = history
                .iter()
                .map(|(is_model, text)| {
                    json!({"role":if *is_model {"model"} else {"user"},
                           "parts":[{"text":text}]})
                })
                .collect();
            send(
                &mut socket,
                json!({"clientContent":{"turns":turns,"turnComplete":false}}),
            )
            .await?;
        }

        let mut session = Session {
            policy: self.policy.clone(),
            memory: self.memory.clone(),
            memory_enabled: self.memory_enabled,
            ..Session::default()
        };
        let mut ready_frame: Option<EncodedFrame> = None;
        let mut next_frame = Instant::now();
        loop {
            // A readable call still belongs to the last transmitted frame, and
            // an already-readable cancellation must settle before a queued local
            // tool response consumes its pending ID. Service one incoming item,
            // forward non-tool input so Audio/EOF cannot starve, and yield.
            while ready_frame.is_some() || !session.deferred_tools.is_empty() {
                if let Some(incoming) =
                    tokio::task::unconstrained(receive(&mut socket)).now_or_never()
                {
                    let Some(invalidated) = session
                        .handle_incoming(ctx, destination, &mut socket, incoming?)
                        .await?
                    else {
                        return session.close_outcome(*open, brain);
                    };
                    if invalidated {
                        ready_frame = None;
                    }
                    if *open
                        && let Some(item) = tokio::task::unconstrained(input.next()).now_or_never()
                    {
                        let eligible = ready_frame.is_none() && Instant::now() >= next_frame;
                        session
                            .handle_input(input, &mut socket, open, next_frame, item, eligible)
                            .await?;
                    }
                    tokio::task::consume_budget().await;
                    continue;
                }
                while let Some((command_id, result)) = session.deferred_tools.pop_front() {
                    session
                        .send_input(&mut socket, BrainInput::ToolResult { command_id, result })
                        .await?;
                }
                if let Some((id, revision, result)) = ready_frame.take() {
                    let data = result?;
                    send(
                        &mut socket,
                        json!({"realtimeInput":{"video":{"mimeType":"image/jpeg","data":data}}}),
                    )
                    .await?;
                    next_frame = Instant::now() + Duration::from_secs(1);
                    session.scene.observation_id = Some(id);
                    session.scene.revision = revision;
                    session.awaiting_turn = true;
                }
                break;
            }

            if *open
                && session.encoding.is_empty()
                && ready_frame.is_none()
                && Instant::now() >= next_frame
                && session.latest.is_some()
            {
                session
                    .drain_and_admit(input, &mut socket, open, next_frame, false)
                    .await?;
            }
            // An audio end can trigger the model's final reply. Let an admitted
            // screenshot or deferred tool response finish first, without
            // blocking reads or earlier PCM.
            if !*open
                && session.encoding.is_empty()
                && ready_frame.is_none()
                && session.deferred_tools.is_empty()
            {
                if session.audio {
                    send(
                        &mut socket,
                        json!({"realtimeInput":{"audioStreamEnd":true}}),
                    )
                    .await?;
                    session.audio = false;
                }
                if !session.awaiting_turn {
                    let _ = socket.close(None).await;
                    return Ok(ServeEnd::Done);
                }
            }
            tokio::task::consume_budget().await;
            tokio::select! {
                Some(frame) = session.encoding.next(), if !session.encoding.is_empty() => {
                    ready_frame = Some(frame);
                }
                incoming = receive(&mut socket) => {
                    match session.handle_incoming(ctx, destination, &mut socket, incoming?).await? {
                        None => {
                            return session.close_outcome(*open, brain)
                        }
                        Some(true) => ready_frame = None,
                        Some(false) => {}
                    }
                }
                item = input.next(), if *open => {
                    let eligible = ready_frame.is_none() && Instant::now() >= next_frame;
                    session
                        .handle_input(
                            input,
                            &mut socket,
                            open,
                            next_frame,
                            item,
                            eligible,
                        )
                        .await?;
                }
                _ = tokio::time::sleep_until(next_frame),
                    if *open && session.encoding.is_empty() && ready_frame.is_none() && session.latest.is_some() => {}
            }
        }
    }
}

impl Brain for Live {
    fn open(&self, ctx: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
        let client = self.clone();
        output(ctx.clone(), move |events| async move {
            client.run(ctx, input, Destination::Brain(events)).await
        })
    }
}

impl Speech for Live {
    fn open(&self, ctx: Ctx, input: Input<Pcm>) -> Output<SpeechEvent> {
        let client = self.clone();
        output(ctx.clone(), move |events| async move {
            client
                .run(
                    ctx,
                    input.map(BrainInput::Audio).boxed(),
                    Destination::Speech(events),
                )
                .await
        })
    }
}

fn decode_audio(data: &Value) -> Result<Pcm, ModelError> {
    let mime = data["mimeType"].as_str().ok_or_else(invalid_response)?;
    if !matches!(mime, "audio/pcm;rate=24000" | "audio/pcm") {
        return Err(ModelError::Protocol("Expected 24 kHz PCM audio".into()));
    }
    let bytes = STANDARD
        .decode(data["data"].as_str().ok_or_else(invalid_response)?)
        .map_err(|_| invalid_response())?;
    if !bytes.len().is_multiple_of(2) {
        return Err(invalid_response());
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes(*s))
        .collect())
}

/// The model ended its turn announcing future action ("سأقوم بتجهيز...",
/// "I will now...") instead of calling a tool. Deliberately narrow:
/// questions and explanations must not trigger the act-now nudge.
fn promises_action(text: &str) -> bool {
    const MARKERS: &[&str] = &[
        "سأقوم",
        "سأبدأ",
        "سأنفذ",
        "سأجهز",
        "سأعد",
        "سأفتح",
        "سأكتب",
        "سأنشئ",
        "سأعمل",
        "سوف أقوم",
        "سوف أبدأ",
        "هنفذ",
        "هكمل",
        "سأكمل",
        "هكتب باقي",
        "i will continue",
        "i'll continue",
        "هجهز",
        "هبدأ",
        "هعمل",
        "هفتح",
        "i will now",
        "i'll now",
        "i will start",
        "i'll start",
        "let me start",
        "let me open",
        "let me create",
    ];
    let lower = text.to_lowercase();
    MARKERS.iter().any(|marker| lower.contains(marker))
}

#[derive(Default)]
struct Session {
    policy: ScopePolicy,
    memory: Arc<Mutex<Memory>>,
    memory_enabled: bool,
    /// This turn's transcriptions, committed to memory at turnComplete.
    user_buf: String,
    model_buf: String,
    tool_calls_turn: usize,
    nudges: usize,
    user_spoke: bool,
    /// User/tool input was sent and a reply is owed. An empty
    /// turnComplete or a normal close in this state is a failure, not a
    /// silent success. Observation frames alone do not set it.
    input_pending: bool,
    /// This turn produced text, audio or a tool call.
    turn_had_output: bool,
    /// This socket produced at least one real reply/tool call (resets the
    /// reconnect budget in `run`).
    made_progress: bool,
    nudge_pending: bool,
    go_away: bool,
    blocked_notified: bool,
    audio: bool,
    encoding: FuturesUnordered<BoxFuture<'static, EncodedFrame>>,
    awaiting_turn: bool,
    latest: Option<(crate::desktop::Observation, u64)>,
    deferred_tools: VecDeque<(String, ResultMsg)>,
    scene: tools::Scene,
    seq: u64,
    pending: HashMap<String, (String, tools::Scene)>,
    malformed_calls: usize,
    interrupted: bool,
    echo: EchoGate,
    speaking: bool,
    transcript: String,
}

impl Session {
    fn should_reconnect(&self) -> bool {
        self.go_away || (self.memory_enabled && self.memory.lock().unwrap().handle.is_some())
    }

    /// The socket closed (normal close frame or EOF). An announced
    /// goAway / resumable session reconnects; a close while a reply is
    /// still owed, with no way to resume, is an error the owner sees —
    /// never a silent end of turn. Idle closes end cleanly.
    fn close_outcome(&self, open: bool, brain: bool) -> Result<ServeEnd, ModelError> {
        if open && self.should_reconnect() {
            crate::diag::log(&format!(
                "live_close_reconnect go_away={} progress={} input_pending={}",
                self.go_away, self.made_progress, self.input_pending
            ));
            return Ok(ServeEnd::Reconnect {
                progress: self.made_progress,
            });
        }
        if brain && self.awaiting_turn && self.input_pending {
            crate::diag::log("live_close_while_awaiting_response");
            return Err(ModelError::Unavailable(
                "Gemini Live closed the connection while awaiting a response \
                 (no reply received)"
                    .into(),
            ));
        }
        crate::diag::log("live_close_done");
        Ok(ServeEnd::Done)
    }

    fn admit_latest(&mut self) {
        if let Some((observation, revision)) = self.latest.take() {
            self.encoding.push(
                async move {
                    (
                        observation.observation_id,
                        revision,
                        media::jpeg(observation.frame, 1024).await,
                    )
                }
                .boxed(),
            );
        }
    }

    /// Withhold frames whose active window is a blocked app instead of
    /// streaming them to the provider; tell the model once per episode.
    async fn admit_or_withhold(&mut self, socket: &mut Socket) -> Result<(), ModelError> {
        let blocked = self
            .latest
            .as_ref()
            .is_some_and(|(observation, _)| self.policy.observation_blocked(observation).is_some());
        if blocked {
            self.latest = None;
            if !self.blocked_notified {
                self.blocked_notified = true;
                send(
                    socket,
                    json!({"realtimeInput":{"text":
                        "[Screenshot withheld by AlyDeskAi scope policy: the active window                          is a blocked app. Do not act on it; tell the user to switch to                          an allowed app.]"}}),
                )
                .await?;
                self.awaiting_turn = true;
                self.input_pending = true;
            }
        } else {
            self.blocked_notified = false;
            self.admit_latest();
        }
        Ok(())
    }

    async fn drain_and_admit(
        &mut self,
        input: &mut Input<BrainInput>,
        socket: &mut Socket,
        open: &mut bool,
        next_frame: Instant,
        initial_fresh: bool,
    ) -> Result<(), ModelError> {
        // The timer and queued input can become ready together. Preserve
        // FIFO order across audio and text while refreshing video and deferring
        // tool results until readable server cancellations have settled.
        let mut fresh = initial_fresh;
        loop {
            let mut drained = false;
            for _ in 0..MAX_COALESCED_OBSERVATIONS {
                match tokio::task::unconstrained(input.next()).now_or_never() {
                    None => {
                        drained = true;
                        break;
                    }
                    Some(None) => {
                        *open = false;
                        if !fresh {
                            self.latest = None;
                        }
                        drained = true;
                        break;
                    }
                    Some(Some(BrainInput::Observation {
                        observation,
                        scene_revision,
                    })) => {
                        fresh |= observation.captured_at >= next_frame;
                        self.latest = Some((observation, scene_revision));
                    }
                    Some(Some(BrainInput::ToolResult { command_id, result })) => {
                        self.deferred_tools.push_back((command_id, result));
                    }
                    Some(Some(other)) => self.send_input(socket, other).await?,
                }
            }
            if drained {
                self.admit_or_withhold(socket).await?;
                return Ok(());
            }
            tokio::task::consume_budget().await;
        }
    }

    async fn handle_input(
        &mut self,
        input: &mut Input<BrainInput>,
        socket: &mut Socket,
        open: &mut bool,
        next_frame: Instant,
        item: Option<BrainInput>,
        eligible: bool,
    ) -> Result<(), ModelError> {
        match item {
            Some(BrainInput::Observation {
                observation,
                scene_revision,
            }) => {
                let had_cached = self.latest.is_some();
                let fresh = observation.captured_at >= next_frame;
                self.latest = Some((observation, scene_revision));
                if eligible && self.encoding.is_empty() {
                    if had_cached {
                        self.drain_and_admit(input, socket, open, next_frame, fresh)
                            .await?;
                    } else {
                        self.admit_or_withhold(socket).await?;
                    }
                }
            }
            Some(BrainInput::ToolResult { command_id, result }) => {
                self.deferred_tools.push_back((command_id, result));
            }
            Some(other) => self.send_input(socket, other).await?,
            None => {
                self.latest = None;
                *open = false;
            }
        }
        Ok(())
    }

    async fn send_input(
        &mut self,
        socket: &mut Socket,
        item: BrainInput,
    ) -> Result<(), ModelError> {
        let value = match item {
            BrainInput::Observation { .. } => unreachable!("observations use the video encoder"),
            BrainInput::Text(text) => {
                self.user_spoke = true;
                self.input_pending = true;
                if self.memory_enabled {
                    self.memory.lock().unwrap().record(false, &text);
                }
                json!({"realtimeInput":{"text":text}})
            }
            BrainInput::Audio(pcm) => {
                if pcm.is_empty() || !self.echo.microphone(&pcm) {
                    return Ok(());
                }
                self.user_spoke = true;
                // Raw audio alone does not owe a reply (silence/noise
                // turns end empty legitimately); recognized speech does,
                // set when inputTranscription arrives in receive().
                self.audio = true;
                let bytes: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":STANDARD.encode(bytes)}}})
            }
            BrainInput::ToolResult { command_id, result } => {
                // A cancellation can cross a queued local result.
                let Some((name, _)) = self.pending.remove(&command_id) else {
                    return Ok(());
                };
                self.input_pending = true;
                let result = media::tool_result(result);
                if self.memory_enabled {
                    self.memory.lock().unwrap().record(
                        false,
                        &format!(
                            "[tool {name} result: {}]",
                            result["status"].as_str().unwrap_or("done")
                        ),
                    );
                }
                json!({"toolResponse":{"functionResponses":[{
                    "id":command_id,"name":name,"response":{"result":result}
                }]}})
            }
        };
        send(socket, value).await?;
        self.awaiting_turn = true;
        Ok(())
    }

    async fn handle_incoming(
        &mut self,
        ctx: &Ctx,
        destination: &Destination,
        socket: &mut Socket,
        incoming: Option<Value>,
    ) -> Result<Option<bool>, ModelError> {
        let Some(value) = incoming else {
            return Ok(None);
        };
        if value.get("goAway").is_some() {
            self.go_away = true;
            crate::diag::log("live_go_away");
        }
        if self.memory_enabled
            && let Some(update) = value.get("sessionResumptionUpdate")
            && update["resumable"] != false
            && let Some(handle) = update["newHandle"].as_str().filter(|h| !h.is_empty())
        {
            self.memory.lock().unwrap().handle = Some(handle.to_owned());
        }
        if let (Destination::Brain(events), Some(call)) = (destination, value.get("toolCall")) {
            self.interrupted = false;
            self.tool_calls(ctx, events, socket, call).await?;
            self.awaiting_turn = true;
            return Ok(Some(false));
        }
        let invalidated = self.receive(ctx, destination, &value).await?;
        let nudged = self.nudge_pending;
        if self.nudge_pending {
            self.nudge_pending = false;
            self.nudges += 1;
            tracing::warn!("Live model announced an action without a tool call; nudging it to act");
            send(
                socket,
                json!({"realtimeInput":{"text":
                    "[AlyDeskAi: you announced an action but called no tool, so nothing                      happened on the computer. Call the tool NOW (semantic_action, click,                      text or key) and actually do the task you just described. Do not                      reply with another plan or promise.]"}}),
            )
            .await?;
            self.awaiting_turn = true;
            self.input_pending = true;
            self.turn_had_output = false;
        }
        if invalidated {
            self.encoding.clear();
            self.latest = None;
            self.scene = tools::Scene::default();
        }
        if value["serverContent"]["turnComplete"] == true && !nudged {
            self.awaiting_turn = false;
            self.input_pending = false;
            self.turn_had_output = false;
        }
        Ok(Some(invalidated))
    }

    async fn tool_calls(
        &mut self,
        ctx: &Ctx,
        events: &Events<BrainEvent>,
        socket: &mut Socket,
        call: &Value,
    ) -> Result<(), ModelError> {
        let calls = call["functionCalls"]
            .as_array()
            .filter(|calls| !calls.is_empty())
            .ok_or_else(|| {
                ModelError::Protocol("Expected a nonempty functionCalls array".into())
            })?;
        if crate::models::garbled_voice_transcript(&self.user_buf) {
            // Mis-heard foreign/garbled speech must not act. Refuse the
            // batch and tell the model to ask for a repeat in Arabic.
            let responses: Vec<_> = calls
                .iter()
                .map(|call| {
                    json!({"id":call["id"],"name":call["name"],"response":{"error":
                        "Blocked: the voice transcription was garbled or in another language, so nothing was executed. Apologize briefly in Egyptian Arabic and ask the user to say it again. Do not write or click anything."}})
                })
                .collect();
            send(
                socket,
                json!({"toolResponse":{"functionResponses":responses}}),
            )
            .await?;
            return Ok(());
        }
        let mut ids = HashSet::new();
        let mut batch = Vec::with_capacity(calls.len());
        for call in calls {
            // Without an unambiguous id and name we cannot address a response.
            let id = call["id"].as_str().unwrap_or_default();
            let name = call["name"].as_str().unwrap_or_default();
            let malformed = |reason: &str| {
                let error = ModelError::Protocol(reason.into());
                tools::warn_rejected(name, &call["args"], &error);
                error
            };
            if id.trim().is_empty() || name.trim().is_empty() {
                return Err(malformed(
                    "Live tool call requires a nonempty string id and name",
                ));
            }
            if self.pending.contains_key(id) || !ids.insert(id) {
                return Err(malformed("Duplicate Live tool call id"));
            }
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
            batch.push((
                id,
                name,
                tools::update_with_policy(name, args, &self.policy),
            ));
        }

        // Validate the entire batch before publishing actions, reserving ids or
        // advancing the scene sequence. A retry must not repeat partial work.
        let failures = batch
            .iter()
            .filter(|(_, _, update)| update.is_err())
            .count();
        if failures > 0 {
            self.malformed_calls += failures;
            let responses: Vec<_> = batch
                .into_iter()
                .map(|(id, name, update)| {
                    let reason = match update {
                        Err(error) => error.to_string(),
                        Ok(_) => {
                            "Skipped due to another invalid call. Retry the corrected batch.".into()
                        }
                    };
                    json!({"id":id,"name":name,"response":{"error":reason}})
                })
                .collect();
            send(
                socket,
                json!({"toolResponse":{"functionResponses":responses}}),
            )
            .await?;
            if self.malformed_calls >= MALFORMED_CALL_LIMIT {
                return Err(ModelError::Protocol(format!(
                    "{} consecutive malformed desktop tool calls",
                    self.malformed_calls
                )));
            }
            return Ok(());
        }

        self.malformed_calls = 0;
        self.turn_had_output = true;
        self.made_progress = true;
        crate::diag::log(&format!(
            "live_tool_calls names={}",
            batch
                .iter()
                .map(|(_, name, _)| *name)
                .collect::<Vec<_>>()
                .join(",")
        ));
        self.tool_calls_turn += batch.len();
        self.nudges = 0;
        for (id, name, update) in batch {
            self.memory
                .lock()
                .unwrap()
                .record(true, &format!("[called tool {name}]"));
            self.pending.insert(id.into(), (name.into(), self.scene));
            events
                .emit(self.scene.event(ctx, &mut self.seq, id.into(), update?))
                .await?;
        }
        Ok(())
    }

    // A reply can start playing well before turnComplete. Commit the previous
    // utterance before playback so a genuine interruption starts a fresh one.
    async fn finish_utterance(&mut self, events: &Events<SpeechEvent>) -> Result<(), ModelError> {
        if self.speaking {
            if !self.transcript.is_empty() {
                events
                    .emit(SpeechEvent::Final(std::mem::take(&mut self.transcript)))
                    .await?;
            }
            self.speaking = false;
            events.emit(SpeechEvent::SpeechEnded).await?;
        }
        Ok(())
    }

    async fn receive(
        &mut self,
        ctx: &Ctx,
        destination: &Destination,
        value: &Value,
    ) -> Result<bool, ModelError> {
        let mut invalidated = false;
        let content = &value["serverContent"];
        if content.get("modelTurn").is_some() || content.get("outputTranscription").is_some() {
            self.interrupted = false;
        }
        if let Some(parts) = content["modelTurn"]["parts"].as_array() {
            for part in parts {
                if let Some(data) = part.get("inlineData") {
                    let pcm = decode_audio(data)?;
                    self.turn_had_output = true;
                    self.echo.speaker(&pcm);
                    match destination {
                        Destination::Brain(events) => events.emit(BrainEvent::Audio(pcm)).await?,
                        Destination::Speech(events) => {
                            self.finish_utterance(events).await?;
                            events.emit(SpeechEvent::Audio(pcm)).await?;
                        }
                    }
                }
                // AUDIO mode: outputTranscription below is the one
                // text source; modelTurn text parts duplicate it and
                // glued the panel transcript.
                if let Some(text) = part["text"].as_str()
                    && false
                    && let Destination::Brain(events) = destination
                {
                    if !text.is_empty() {
                        self.turn_had_output = true;
                    }
                    self.model_buf.push_str(text);
                    events.emit(BrainEvent::TextDelta(text.into())).await?;
                }
            }
        }
        {
            // Server "interrupted" is never gated on the local echo
            // estimate: gating it swallowed Aly's barge-in and the
            // model kept talking over him (2026-12-21).
            let interrupted = content["interrupted"] == true;
            if interrupted {
                self.echo.interrupted();
                if let Destination::Brain(events) = destination {
                    self.interrupted = true;
                    self.user_buf.clear();
                    self.model_buf.clear();
                    self.tool_calls_turn = 0;
                    self.pending.clear();
                    self.deferred_tools.clear();
                    invalidated = true;
                    events.emit(BrainEvent::Interrupted).await?;
                }
            }
            if let Destination::Speech(events) = destination {
                let text = content["inputTranscription"]["text"]
                    .as_str()
                    .unwrap_or_default();
                if !self.speaking && (interrupted || !text.trim().is_empty()) {
                    self.speaking = true;
                    events.emit(SpeechEvent::BargeIn).await?;
                }
                if self.speaking && !text.is_empty() {
                    self.transcript.push_str(text);
                    events
                        .emit(SpeechEvent::Partial(self.transcript.clone()))
                        .await?;
                }
            }
        }
        if let Destination::Speech(events) = destination
            && content["turnComplete"] == true
        {
            self.finish_utterance(events).await?;
        }
        if let Destination::Brain(events) = destination {
            if let Some(text) = content["inputTranscription"]["text"].as_str()
                && !text.is_empty()
                && self.echo.allows_activity()
            {
                self.user_spoke = true;
                self.input_pending = true;
                self.user_buf.push_str(text);
                events.emit(BrainEvent::UserText(text.into())).await?;
            }
            if let Some(text) = content["outputTranscription"]["text"].as_str() {
                if !text.is_empty() {
                    self.turn_had_output = true;
                }
                self.model_buf.push_str(text);
                events.emit(BrainEvent::TextDelta(text.into())).await?;
            }
            if let Some(ids) = value["toolCallCancellation"]["ids"].as_array() {
                for id in ids {
                    let id = id.as_str().ok_or_else(invalid_response)?;
                    self.deferred_tools.retain(|(cid, _)| cid != id);
                    if let Some((_, original)) = self.pending.remove(id) {
                        invalidated = true;
                        let update = Update::Cancelled(Update::LIVE_TOOL_CANCELLED.into());
                        events
                            .emit(original.event(ctx, &mut self.seq, id.into(), update))
                            .await?;
                    }
                }
            }
            // An interrupted turn still gets a turnComplete. Its replacement
            // has already started sending PCM on this socket.
            if content["turnComplete"] == true && !std::mem::take(&mut self.interrupted) {
                // Commit the turn to shared memory before anything else, so
                // the next socket (next utterance, mic toggle, reconnect)
                // still knows the task.
                if self.memory_enabled {
                    let mut memory = self.memory.lock().unwrap();
                    memory.record(false, &self.user_buf);
                    memory.record(true, &self.model_buf);
                }
                let promised = promises_action(&self.model_buf);
                self.user_buf.clear();
                self.model_buf.clear();
                // User input went in and the turn ended with zero text,
                // audio or tool calls: that is a failure to surface (and
                // fall back from), not a Finished the panel swallows.
                if self.input_pending && !self.turn_had_output && self.tool_calls_turn == 0 {
                    crate::diag::log("live_empty_turn_complete");
                    return Err(ModelError::Unavailable(
                        "Gemini Live ended the turn with no response \
                         (empty turnComplete: no text, audio or tool call)"
                            .into(),
                    ));
                }
                if self.turn_had_output {
                    self.made_progress = true;
                }
                // Announced-but-did-nothing turn: keep the socket open and
                // make the model actually call a tool instead of ending
                // the turn on a promise (the observed Excel failure).
                if self.user_spoke && promised && self.nudges < 2 {
                    self.nudge_pending = true;
                } else {
                    events.emit(BrainEvent::Finished).await?;
                }
                self.tool_calls_turn = 0;
                self.user_spoke = false;
            }
        }
        Ok(invalidated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(mime: &str, bytes: &[u8]) -> Value {
        json!({ "mimeType": mime, "data": STANDARD.encode(bytes) })
    }

    #[test]
    fn audio_is_little_endian_16_bit_samples_in_order() {
        let bytes = [0x01, 0x00, 0xff, 0xff, 0x00, 0x80, 0xff, 0x7f];
        for mime in ["audio/pcm;rate=24000", "audio/pcm"] {
            let samples = decode_audio(&pcm(mime, &bytes)).unwrap();
            assert_eq!(samples, [1, -1, i16::MIN, i16::MAX]);
        }
        assert!(decode_audio(&pcm("audio/pcm", &[])).unwrap().is_empty());
    }

    #[test]
    fn a_half_sample_is_rejected_instead_of_silently_dropped() {
        for len in [1, 3, 101] {
            assert!(
                decode_audio(&pcm("audio/pcm", &vec![0; len])).is_err(),
                "{len}"
            );
        }
    }

    #[test]
    fn other_formats_and_malformed_events_are_protocol_errors() {
        let bad = [
            pcm("audio/pcm;rate=16000", &[0, 0]),
            json!({ "data": "AAA=" }),
            json!({ "mimeType": "audio/pcm" }),
            json!({ "mimeType": "audio/pcm", "data": "not base64!" }),
        ];
        for data in bad {
            assert!(
                matches!(decode_audio(&data), Err(ModelError::Protocol(_))),
                "{data}"
            );
        }
    }

    fn fixture_live() -> Live {
        let profile = ProfileConfig {
            adapter: "gemini-live".into(),
            model: Some("fixture".into()),
            endpoint: Some("wss://generativelanguage.googleapis.com".into()),
            api_key_env: None,
            thinking: None,
            reasoning_effort: None,
            allow_custom_endpoint_with_key: false,
        };
        Live::new(&profile, Some("fixture")).unwrap()
    }

    #[test]
    fn brain_setup_declares_blocking_tools_with_json_schema_and_resumption() {
        let mut live = fixture_live();
        live.memory_enabled = true;
        let setup = live.setup_message(true, Some("handle-1"), false);
        let setup = &setup["setup"];
        assert_eq!(setup["sessionResumption"]["handle"], "handle-1");
        assert!(setup["contextWindowCompression"]["slidingWindow"].is_object());
        let declarations = setup["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap();
        assert!(declarations.len() >= 10);
        for declaration in declarations {
            assert_eq!(declaration["behavior"], "BLOCKING", "{declaration}");
            assert!(
                declaration.get("parameters").is_none(),
                "JSON Schema must not ride in the OpenAPI parameters field: {declaration}"
            );
            assert_eq!(
                declaration["parametersJsonSchema"]["type"], "object",
                "{declaration}"
            );
        }
        let names: Vec<_> = declarations
            .iter()
            .filter_map(|d| d["name"].as_str())
            .collect();
        for required in ["click", "text", "key", "semantic_action", "inspect"] {
            assert!(names.contains(&required), "{names:?}");
        }
        // Speech-only sessions get no tools and no resumption.
        let speech = live.setup_message(false, None, false);
        assert!(speech["setup"].get("tools").is_none());
        assert!(speech["setup"].get("sessionResumption").is_none());
    }

    #[test]
    fn frozen_memory_setup_has_no_resumption_or_compression() {
        // Opted out: the basic path declares tools only. (Memory is ON
        // by default since 2026-12-19; fixture_live reflects that.)
        let mut live = fixture_live();
        assert!(live.memory_enabled);
        live.memory_enabled = false;
        let setup = live.setup_message(true, Some("handle-1"), false);
        assert!(setup["setup"].get("sessionResumption").is_none());
        assert!(setup["setup"].get("contextWindowCompression").is_none());
        assert!(setup["setup"]["tools"][0]["functionDeclarations"].is_array());
    }

    #[test]
    fn compat_setup_is_the_minimal_known_good_shape() {
        let live = fixture_live();
        let setup = live.setup_message(true, Some("handle-1"), true);
        let setup = &setup["setup"];
        // No new fields at all in compat mode.
        assert!(setup.get("sessionResumption").is_none(), "{setup}");
        assert!(setup.get("contextWindowCompression").is_none(), "{setup}");
        // Transcription, system instruction and tools stay.
        assert!(setup.get("inputAudioTranscription").is_some());
        assert!(setup.get("outputAudioTranscription").is_some());
        assert!(
            setup["systemInstruction"]["parts"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("AlyDeskAi"))
        );
        let declarations = setup["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap();
        assert!(declarations.len() >= 10);
        for declaration in declarations {
            assert!(declaration.get("behavior").is_none(), "{declaration}");
            assert!(
                declaration.get("parametersJsonSchema").is_none(),
                "{declaration}"
            );
            assert_eq!(declaration["parameters"]["type"], "object", "{declaration}");
        }
    }

    #[test]
    fn schema_bounds_are_clamped_recursively_in_both_shapes() {
        fn assert_clamped(value: &Value) {
            match value {
                Value::Object(fields) => {
                    for (key, field) in fields {
                        if matches!(key.as_str(), "minimum" | "maximum")
                            && let Some(number) = field.as_f64()
                        {
                            assert!(number.abs() <= 1_000_000.0, "{key}={number}");
                        }
                        assert_clamped(field);
                    }
                }
                Value::Array(items) => items.iter().for_each(assert_clamped),
                _ => {}
            }
        }
        let live = fixture_live();
        for compat in [false, true] {
            assert_clamped(&live.setup_message(true, None, compat));
        }
        // Direct clamp: extremes shrink, sane bounds and other numbers stay.
        let mut schema = json!({
            "type": "object",
            "properties": {
                "x": {"type": "integer", "minimum": i32::MIN, "maximum": u32::MAX},
                "y": {"type": "number", "minimum": 0, "maximum": 1},
                "items": {"type": "array", "maxItems": 9_999_999}
            }
        });
        clamp_schema_bounds(&mut schema);
        assert_eq!(schema["properties"]["x"]["minimum"], -1_000_000.0);
        assert_eq!(schema["properties"]["x"]["maximum"], 1_000_000.0);
        assert_eq!(schema["properties"]["y"]["maximum"], 1);
        assert_eq!(schema["properties"]["items"]["maxItems"], 1_000_000.0);
    }

    #[test]
    fn compat_retry_only_for_setup_shaped_failures() {
        for error in [
            ModelError::Transport("WebSocket closed with code 1007: bad field".into()),
            ModelError::Transport("WebSocket closed with code 1008".into()),
            ModelError::Transport("Gemini setup timed out after 15s (no setupComplete)".into()),
            ModelError::Protocol("Expected Gemini setupComplete".into()),
            ModelError::Protocol("Provider rejected the request (400)".into()),
        ] {
            assert!(setup_retry_worthwhile(&error), "{error}");
        }
        for error in [
            ModelError::Protocol("Provider rejected the request (429)".into()),
            ModelError::Transport("DNS lookup failed for WebSocket endpoint".into()),
            ModelError::Transport("Cannot reach WebSocket endpoint".into()),
            ModelError::Transport("WebSocket connect timed out after 15s".into()),
            ModelError::Transport(
                "WebSocket handshake rejected (HTTP 403). Check your API key.".into(),
            ),
        ] {
            assert!(!setup_retry_worthwhile(&error), "{error}");
        }
    }

    #[test]
    fn promise_detection_catches_announced_action_not_questions() {
        assert!(promises_action(
            "سأقوم بتجهيز الأعمدة الأساسية لحركة الصندوق في ملف الإكسيل."
        ));
        assert!(promises_action("ممتاز، سأقوم بإعداد مصنف Excel لك"));
        assert!(promises_action(
            "I will now open Excel and create the sheets."
        ));
        assert!(!promises_action("كيف يمكنني مساعدتك اليوم؟"));
        assert!(!promises_action(
            "تمام، برنامج الإكسيل مفتوح وجاهز. أقدر أساعدك في إيه؟"
        ));
        assert!(!promises_action("الملف فيه 12 شيت، واحد لكل شهر."));
    }

    #[test]
    fn memory_merges_fragments_and_stays_bounded() {
        let mut memory = Memory::default();
        memory.record(false, "اعمل ملف حركات الصندوق");
        memory.record(true, "سأقوم");
        memory.record(true, "بتجهيز الأعمدة");
        assert_eq!(memory.history.len(), 2);
        assert_eq!(memory.history[1].1, "سأقوم بتجهيز الأعمدة");
        for i in 0..100 {
            memory.record(i % 2 == 0, &format!("turn {i}"));
        }
        assert!(memory.history.len() <= HISTORY_LIMIT);
    }
}
