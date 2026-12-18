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
}

enum Destination {
    Brain(Events<BrainEvent>),
    Speech(Events<SpeechEvent>),
}

enum ServeEnd {
    Done,
    /// Server closed the socket (goAway/session limit) while the owner
    /// still wants this dialogue: reconnect and resume.
    Reconnect,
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
        let model = profile.model.as_deref().unwrap_or("gemini-4-live");
        Ok(Self {
            motor,
            policy,
            transport,
            model: format!("models/{}", model.trim_start_matches("models/")),
            memory: Arc::new(Mutex::new(Memory::default())),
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
    fn setup_message(&self, brain: bool, handle: Option<&str>) -> Value {
        let mut setup = json!({
            "model":self.model, "generationConfig":{"responseModalities":["AUDIO"]},
            "inputAudioTranscription":{}, "outputAudioTranscription":{},
            "contextWindowCompression":{"slidingWindow":{}},
            // Brain: act-don't-explain role + screen-content guard.
            // Speech-only: guard only, it has no tools to act with.
            "systemInstruction":{"parts":[{"text":match brain {
                true => brain_system_instruction(),
                false => SCREEN_CONTENT_GUARD.to_owned(),
            }}]}
        });
        if brain {
            let declarations: Vec<Value> = tools::declarations(self.motor)
                .into_iter()
                .map(|mut declaration| {
                    if let Some(parameters) = declaration
                        .as_object_mut()
                        .and_then(|object| object.remove("parameters"))
                    {
                        declaration["parametersJsonSchema"] = parameters;
                    }
                    declaration["behavior"] = json!("BLOCKING");
                    declaration
                })
                .collect();
            setup["tools"] = json!([{"functionDeclarations":declarations}]);
            setup["sessionResumption"] = match handle {
                Some(handle) => json!({"handle":handle}),
                None => json!({}),
            };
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
                Ok(ServeEnd::Reconnect) if reconnects < 3 => {
                    reconnects += 1;
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                Ok(ServeEnd::Reconnect) => return Ok(()),
                Err(error) => {
                    // A stale resumption handle must not brick the brain:
                    // drop it and retry once with the local transcript.
                    let had_handle = self.memory.lock().unwrap().handle.take().is_some();
                    if had_handle && open && reconnects < 3 {
                        reconnects += 1;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    async fn serve(
        &self,
        ctx: &Ctx,
        input: &mut Input<BrainInput>,
        destination: &Destination,
        open: &mut bool,
    ) -> Result<ServeEnd, ModelError> {
        let brain = matches!(destination, Destination::Brain(_));
        let (handle, history) = {
            let memory = self.memory.lock().unwrap();
            (
                memory.handle.clone(),
                memory.history.iter().cloned().collect::<Vec<_>>(),
            )
        };
        let mut socket = self.transport.connect_with_retry("", true).await?;
        send(&mut socket, self.setup_message(brain, handle.as_deref())).await?;
        let ack = receive(&mut socket).await?.ok_or_else(invalid_response)?;
        if ack.get("setupComplete").is_none() {
            return Err(ModelError::Protocol("Expected Gemini setupComplete".into()));
        }
        // No resumption handle: replay the local transcript so this socket
        // still remembers the task from earlier turns.
        if brain && handle.is_none() && !history.is_empty() {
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
                        return Ok(if *open && session.should_reconnect() {
                            ServeEnd::Reconnect
                        } else {
                            ServeEnd::Done
                        });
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
                            return Ok(if *open && session.should_reconnect() {
                                ServeEnd::Reconnect
                            } else {
                                ServeEnd::Done
                            })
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
    /// This turn's transcriptions, committed to memory at turnComplete.
    user_buf: String,
    model_buf: String,
    tool_calls_turn: usize,
    nudges: usize,
    user_spoke: bool,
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
        self.go_away || self.memory.lock().unwrap().handle.is_some()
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
                        "[Screenshot withheld by MusaDesk scope policy: the active window                          is a blocked app. Do not act on it; tell the user to switch to                          an allowed app.]"}}),
                )
                .await?;
                self.awaiting_turn = true;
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
                self.memory.lock().unwrap().record(false, &text);
                json!({"realtimeInput":{"text":text}})
            }
            BrainInput::Audio(pcm) => {
                if pcm.is_empty() || !self.echo.microphone(&pcm) {
                    return Ok(());
                }
                self.user_spoke = true;
                self.audio = true;
                let bytes: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":STANDARD.encode(bytes)}}})
            }
            BrainInput::ToolResult { command_id, result } => {
                // A cancellation can cross a queued local result.
                let Some((name, _)) = self.pending.remove(&command_id) else {
                    return Ok(());
                };
                let result = media::tool_result(result);
                self.memory.lock().unwrap().record(
                    false,
                    &format!(
                        "[tool {name} result: {}]",
                        result["status"].as_str().unwrap_or("done")
                    ),
                );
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
        }
        if let Some(update) = value.get("sessionResumptionUpdate")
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
                    "[MusaDesk: you announced an action but called no tool, so nothing                      happened on the computer. Call the tool NOW (semantic_action, click,                      text or key) and actually do the task you just described. Do not                      reply with another plan or promise.]"}}),
            )
            .await?;
            self.awaiting_turn = true;
        }
        if invalidated {
            self.encoding.clear();
            self.latest = None;
            self.scene = tools::Scene::default();
        }
        if value["serverContent"]["turnComplete"] == true && !nudged {
            self.awaiting_turn = false;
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
                    self.echo.speaker(&pcm);
                    match destination {
                        Destination::Brain(events) => events.emit(BrainEvent::Audio(pcm)).await?,
                        Destination::Speech(events) => {
                            self.finish_utterance(events).await?;
                            events.emit(SpeechEvent::Audio(pcm)).await?;
                        }
                    }
                }
                if let Some(text) = part["text"].as_str()
                    && let Destination::Brain(events) = destination
                {
                    self.model_buf.push_str(text);
                    events.emit(BrainEvent::TextDelta(text.into())).await?;
                }
            }
        }
        if self.echo.allows_activity() {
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
                self.user_buf.push_str(text);
                events.emit(BrainEvent::UserText(text.into())).await?;
            }
            if let Some(text) = content["outputTranscription"]["text"].as_str() {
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
                {
                    let mut memory = self.memory.lock().unwrap();
                    memory.record(false, &self.user_buf);
                    memory.record(true, &self.model_buf);
                }
                let promised = promises_action(&self.model_buf);
                self.user_buf.clear();
                self.model_buf.clear();
                // Announced-but-did-nothing turn: keep the socket open and
                // make the model actually call a tool instead of ending
                // the turn on a promise (the observed Excel failure).
                if self.user_spoke && self.tool_calls_turn == 0 && promised && self.nudges < 2 {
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

    #[test]
    fn brain_setup_declares_blocking_tools_with_json_schema_and_resumption() {
        let profile = ProfileConfig {
            adapter: "gemini-live".into(),
            model: Some("fixture".into()),
            endpoint: Some("wss://generativelanguage.googleapis.com".into()),
            api_key_env: None,
            thinking: None,
            reasoning_effort: None,
            allow_custom_endpoint_with_key: false,
        };
        let live = Live::new(&profile, Some("fixture")).unwrap();
        let setup = live.setup_message(true, Some("handle-1"));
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
        let speech = live.setup_message(false, None);
        assert!(speech["setup"].get("tools").is_none());
        assert!(speech["setup"].get("sessionResumption").is_none());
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
