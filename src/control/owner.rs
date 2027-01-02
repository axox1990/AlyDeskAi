//! The only writer of session state. Slow work is polled alongside input and
//! HUD events. A second operation cannot start until the first one has drained.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::AtomicU64;

use futures::{StreamExt, future::BoxFuture, stream::BoxStream};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::desktop::{InputEvent, InputKind, InputSource};
use crate::models::{BrainEvent, BrainInput, Ctx, Output, SpeechEvent};
use crate::overlay::{HudContext, HudCue, HudCueKind, HudPhase, OverlayEvent, PillState, Scene};

use super::{work::Work, *};
use SessionState::*;

mod dialogue;
use dialogue::{BrainStep, Destination, Dialogue, Microphone};
mod feedback;
use feedback::ActionFeedback;
mod review;
use review::Pending;

const MAX_AUDIO_CHUNKS: usize = 512;
const MAX_AUDIO_SAMPLES: usize = 24_000 * 60;

type Job = BoxFuture<'static, (Work, Completion)>;

enum TurnWork {
    Dialogue(Result<BrainStep, String>),
    Playback(Result<(), AudioError>),
    Job(Box<Work>, Completion),
    Speech(Option<Result<SpeechEvent, ModelError>>),
}

async fn next_work(
    dialogue: &mut Option<Dialogue>,
    playback: &mut Option<BoxFuture<'static, Result<(), AudioError>>>,
    job: &mut Option<Job>,
    speech: &mut Option<Microphone>,
    has_pending: bool,
) -> TurnWork {
    let has_job = job.is_some();
    let busy = has_job || playback.is_some() || has_pending;
    let has_dialogue = dialogue.is_some();
    let speech_ready = speech.is_some() && !has_pending && (!has_job || has_dialogue);
    let audio_sink = dialogue
        .as_ref()
        .filter(|_| playback.is_some() && speech_ready)
        .map(|brain| brain.input.clone());
    let poll_dialogue = async {
        dialogue
            .as_mut()
            .unwrap()
            .next_event(has_job, has_pending, busy)
            .await
    };
    let poll_speech = async {
        if let Some(input) = audio_sink {
            // We are the only producer. Wait for space for this PCM
            // chunk plus the outstanding tool result and its frame, but do not
            // let a closed brain channel impersonate microphone EOF.
            let _ = input.reserve_many(3).await;
        }
        speech.as_mut().unwrap().events.next().await
    };
    if busy {
        tokio::select! {
            biased;
            // Urgent withdrawals and errors must preempt busy work.
            event = poll_dialogue, if has_dialogue => TurnWork::Dialogue(event),
            result = async { playback.as_mut().unwrap().await }, if playback.is_some() => {
                TurnWork::Playback(result)
            }
            (work, completion) = async { job.as_mut().unwrap().await }, if job.is_some() => {
                TurnWork::Job(Box::new(work), completion)
            }
            event = poll_speech, if speech_ready => TurnWork::Speech(event),
        }
    } else {
        tokio::select! {
            biased;
            // While idle, queued user speech wins over an ordinary Brain completion.
            event = poll_speech, if speech_ready => TurnWork::Speech(event),
            event = poll_dialogue, if has_dialogue => TurnWork::Dialogue(event),
        }
    }
}

enum Completion {
    Prompt(Option<Reply<()>>, Result<BrainInput, ControlError>),
    Proposed(Destination, Result<(), ControlError>),
    Rechecked(Destination, Result<Gate, ControlError>),
    Submitted(Destination, Result<ResultMsg, ControlError>),
    Observed(Reply<Observation>, Result<Observation, ControlError>),
    /// Relay-origin capture finished; frame is held pending confirmation.
    ObserveHeld(Result<Observation, ControlError>),
    Annotated(
        Destination,
        Result<Vec<OverlayShape>, ControlError>,
        Option<ResultMsg>,
    ),
}

pub(super) struct Owner {
    status: ControlStatus,
    events: broadcast::Sender<SessionEvent>,
    job: Option<Job>,
    last: Option<Observation>,
    capture_request: CaptureRequest,
    token: CancellationToken,
    config: ControlConfig,
    desktop: Arc<dyn DesktopBackend>,
    overlay: Arc<dyn Overlay>,
    audio: Option<Arc<dyn AudioBackend>>,
    models: ModelBundle,
    shapes: Vec<OverlayShape>,
    last_escape: Option<Instant>,
    repeats: gate::RepeatGuard,
    /// Rolling text typed in this generation, so the gate can judge
    /// type-then-Enter and commands split across actions as one act.
    typed_buffer: String,
    typed_at: Option<Instant>,
    /// Session-remembered owner approvals (`gate::remember_key`): only exact
    /// safe app launches / URL origins, never destructive or point/Enter.
    approved: HashSet<String>,
    pending: Option<Pending>,
    active_command: Option<String>,
    hud_command: Option<Arc<str>>,
    hud_seq: Arc<AtomicU64>,
    has_partial: bool,
    review_observation: Option<u64>,
    instant_turn: bool,
    /// The instant command was typed locally by the owner, not heard
    /// through speech recognition. Only typed instant URLs may skip
    /// review (see `gate::instant_url_downgrade`).
    instant_owner_typed: bool,
    /// One slow-model recovery queued after fast verification failure.
    slow_recovery: Option<String>,
    slow_intervention_used: bool,
    audio_queue: VecDeque<Vec<i16>>,
    dialogue: Option<Dialogue>,
    speech: Option<Microphone>,
    /// Aly muted the mic: nothing may silently turn it back on
    /// (2026-12-21 review: mute -> typed command -> mic live again).
    mic_muted: bool,
    /// Persistent task state outside the model (NOCA pattern):
    /// last app/window/workbook/browser/command/step+result.
    task_state: task_state::TaskState,
    /// observation_id -> foreground window id it was taken on, so a
    /// Key/Text step planned on an older frame may proceed ONLY on
    /// the same window (PR #2 typing bypass, scoped).
    observation_windows: HashMap<u64, (String, String, u64)>,
    playback: Option<BoxFuture<'static, Result<(), AudioError>>>,
}

impl Owner {
    pub(super) fn new(
        config: ControlConfig,
        desktop: Arc<dyn DesktopBackend>,
        overlay: Arc<dyn Overlay>,
        audio: Option<Arc<dyn AudioBackend>>,
        models: ModelBundle,
    ) -> Self {
        Self {
            events: broadcast::channel(256).0,
            status: ControlStatus {
                session_id: Uuid::new_v4().to_string(),
                generation_id: 1,
                scene_revision: 0,
                observation_id: None,
                next_seq: 1,
                state: Ready,
                review_id: None,
            },
            token: CancellationToken::new(),
            job: None,
            last: None,
            capture_request: config.capture.clone(),
            config,
            desktop,
            overlay,
            audio,
            models,
            shapes: Vec::new(),
            last_escape: None,
            repeats: gate::RepeatGuard::default(),
            typed_buffer: String::new(),
            typed_at: None,
            approved: HashSet::new(),
            pending: None,
            active_command: None,
            hud_command: None,
            hud_seq: Arc::default(),
            has_partial: false,
            review_observation: None,
            instant_turn: false,
            instant_owner_typed: false,
            slow_recovery: None,
            slow_intervention_used: false,
            audio_queue: VecDeque::new(),
            dialogue: None,
            speech: None,
            mic_muted: false,
            task_state: task_state::TaskState::load(),
            observation_windows: HashMap::new(),
            playback: None,
        }
    }

    pub(super) async fn run(
        mut self,
        mut controls: mpsc::Receiver<Control>,
        mut requests: mpsc::Receiver<Request>,
        inputs: BoxStream<'static, Result<InputEvent, DesktopError>>,
        hud: BoxStream<'static, Result<OverlayEvent, OverlayError>>,
    ) {
        let mut inputs = inputs.fuse();
        let mut hud = hud.fuse();
        let mut state = self.status.state;
        loop {
            let draining_audio = self.finish_if_idle().await;
            if state != self.status.state {
                state = self.status.state;
                crate::diag::log(&format!("owner_state={state:?}"));
                let _ = self.events.send(SessionEvent::State(state));
            }
            let deadline = self
                .pending
                .as_ref()
                .map(|review| review.prompt.deadline)
                .or_else(|| self.dialogue.as_ref().map(|brain| brain.deadline));
            let backlogged = self.dialogue.as_ref().and_then(Dialogue::backlogged);
            let watchdog = self.dialogue.as_ref().and_then(Dialogue::watchdog_deadline);
            let has_pending = self.pending.is_some();
            let can_request = self.job.is_none();
            let has_work = self.dialogue.is_some()
                || self.job.is_some()
                || self.playback.is_some()
                || (self.speech.is_some() && !has_pending);
            tokio::select! {
                biased;
                _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                    if self.pending.as_ref().is_some_and(|pending| pending.remote) {
                        self.expire_remote_review().await;
                    } else if has_pending {
                        // Refuse just the unconfirmed action and tell the
                        // brain; pausing here dropped the whole task.
                        self.expire_local_review().await;
                    } else {
                        self.pause_with_error(
                            ModelError::DeadlineExceeded.to_string(),
                            "model_deadline",
                        )
                        .await;
                    }
                }
                _ = async { tokio::time::sleep_until(watchdog.unwrap()).await }, if watchdog.is_some() => {
                    if self.job.is_some() || self.pending.is_some() {
                        // A desktop action/confirmation is in flight; brain
                        // silence is expected. Re-arm from now.
                        if let Some(brain) = &mut self.dialogue {
                            brain.last_event_at = Instant::now();
                        }
                    } else if let Some(brain) = &mut self.dialogue {
                        brain.watchdog_warned = true;
                        crate::diag::log("owner_watchdog_no_brain_event_15s");
                        let _ = self.events.send(SessionEvent::Note(
                            "⏳ لسه مستني رد النموذج… لو طولت أوي دوس إيقاف وجرّب تاني."
                                .to_string(),
                        ));
                    }
                }
                Some(input) = inputs.next() => match input {
                    Ok(event) => self.input(event).await,
                    // A lagged broadcast receiver only lost some physical
                    // events; resync and keep the session. Only a real
                    // hook/stream death is fatal.
                    Err(error) if error.to_string().contains("lagged") => {
                        crate::diag::log(&format!(
                            "owner_input_stream_lagged_resync error={error}"
                        ));
                    }
                    Err(error) => {
                        crate::diag::log(&format!(
                            "owner_input_stream_error error={error}"
                        ));
                        let _ = self.interrupt(Terminated, "input_stream_error").await;
                    }
                },
                Some(event) = hud.next() => match event {
                    Ok(event) => self.overlay_event(event).await,
                    Err(error) if error.to_string().contains("lagged") => {
                        crate::diag::log(&format!(
                            "owner_hud_stream_lagged_resync error={error}"
                        ));
                    }
                    Err(error) => {
                        crate::diag::log(&format!("owner_hud_stream_error error={error}"));
                        let _ = self.interrupt(Terminated, "hud_stream_error").await;
                    }
                },
                control = controls.recv() => match control {
                    Some(control) => self.control(control).await,
                    None => {
                        crate::diag::log("owner_loop_break reason=controls_closed");
                        break;
                    }
                },
                work = next_work(
                    &mut self.dialogue,
                    &mut self.playback,
                    &mut self.job,
                    &mut self.speech,
                    has_pending,
                ), if has_work => match work {
                    TurnWork::Dialogue(event) => self.brain_event(event).await,
                    TurnWork::Playback(result) => {
                        self.playback = None;
                        if let Err(error) = result {
                            // Audio is decoupled: a dead speaker/mic must
                            // never pause the session or kill a text
                            // command (Aly live test 2026-12-20).
                            crate::diag::log(&format!("playback_error_decoupled error={error}"));
                            self.report_error(format!(
                                "🔇 الصوت وقف: {error}. الأوامر النصية شغالة عادي."
                            ));
                        }
                        self.start_playback();
                    }
                    TurnWork::Job(work, completion) => {
                        let work = *work;
                        self.job = None;
                        self.active_command = None;
                        self.review_observation = match completion {
                            Completion::Rechecked(..) => self.status.observation_id,
                            _ => None,
                        };
                        self.last = work.last;
                        self.capture_request = work.capture_request;
                        self.status.observation_id = self.last.as_ref().map(|o| o.observation_id);
                        // Every fresh capture folds into task state —
                        // including windows Aly opened himself — so
                        // the next command builds on reality, not on
                        // the previous frame.
                        if let Some(observation) = &self.last {
                            self.task_state
                                .observe(observation.active_window.as_ref(), observation.observation_id);
                            if let Some(window) = &observation.active_window {
                                if self.observation_windows.len() > 64 {
                                    self.observation_windows.clear();
                                }
                                self.observation_windows.insert(
                                    observation.observation_id,
                                    (
                                        window.id.clone(),
                                        window.title.clone(),
                                        self.status.generation_id,
                                    ),
                                );
                            }
                        }
                        match (work.marker, completion) {
                            (Some(marker), Completion::Submitted(reply, Ok(receipt))) => {
                                self.annotate(reply, vec![marker], Some(receipt));
                            }
                            (_, completion) => self.complete(completion).await,
                        }
                    }
                    TurnWork::Speech(speech) => self.speech_event(speech).await,
                },
                permit = async { backlogged.as_ref().unwrap().reserve().await }, if backlogged.is_some() => {
                    // Release the reservation before the sole producer drains feedback first.
                    drop(permit);
                    self.dialogue.as_mut().unwrap().flush_input();
                }
                request = requests.recv(), if can_request => match request {
                    Some(Request::Submit(queued_at, envelope, update, reply, remote, mcp)) => {
                        let reply = Destination { queued: queued_at.elapsed(), ..reply.into() };
                        self.submit(envelope, update, reply, remote, mcp).await;
                    }
                    Some(Request::Observe(request, reply, remote)) => {
                        if blocked(self.status.state) {
                            let _ = reply.send(Err(ControlError::Blocked(self.status.state)));
                            continue;
                        }
                        if remote {
                            // Capture locally, hold the frame, ask owner.
                            self.propose_observe(request, reply);
                            continue;
                        }
                        let mut work = self.work();
                        self.job = Some(Box::pin(async move {
                            let result = work.capture(request).await;
                            (work, Completion::Observed(reply, result))
                        }));
                    }
                    None => {
                        crate::diag::log("owner_loop_break reason=requests_closed");
                        break;
                    }
                },
                _ = tokio::time::sleep(Duration::from_millis(50)), if draining_audio => {}
            }
        }
        let _ = self.interrupt(Terminated, "owner_loop_ended").await;
    }

    async fn control(&mut self, control: Control) {
        match control {
            Control::Confirm(id, reply) => self.confirm_review(id, reply.into()).await,
            Control::Cancel(id, reply) => {
                let _ = reply.send(self.cancel_review(id).await);
            }
            Control::Status(reply) => {
                let _ = reply.send(Ok(self.status.clone()));
            }
            Control::Subscribe(reply) => {
                let _ = reply.send(Ok(self.events.subscribe()));
            }
            Control::Stop(reply) => {
                let _ = reply.send(self.interrupt(Terminated, "control_stop").await);
            }
            Control::BeginEdit(reply) => {
                let _ = reply.send(self.begin_edit().await);
            }
            Control::Resume(reply) => {
                let _ = reply.send(self.resume().await);
            }
            Control::Pause(reply) => {
                let result = if self.status.state == Terminated {
                    Ok(())
                } else {
                    self.interrupt(Paused, "control_pause").await
                };
                let _ = reply.send(result);
            }
            Control::Interrupt(envelope, update, reply) => {
                self.submit(envelope, update, reply.into(), false, false)
                    .await;
            }
            Control::Command(text, reply) => self.command(text, Some(reply)).await,
            Control::SetMic(on, reply) => {
                let _ = reply.send(self.set_mic(on).await);
            }
        }
    }

    async fn overlay_event(&mut self, event: OverlayEvent) {
        match event {
            OverlayEvent::StopClicked => {
                let _ = self.interrupt(Terminated, "hud_stop_clicked").await;
            }
            OverlayEvent::BeginEdit => {
                let _ = self.begin_edit().await;
            }
            OverlayEvent::CancelEdit => {
                if self.status.state == Editing {
                    let _ = self.interrupt(Paused, "hud_cancel_edit").await;
                }
            }
            OverlayEvent::ResumeClicked => {
                if matches!(self.status.state, Paused | Editing) {
                    let _ = self.resume().await;
                }
            }
            OverlayEvent::ConfirmClicked(id) => {
                self.confirm_review(id, Destination::default()).await
            }
            OverlayEvent::CancelClicked(id) => {
                self.refuse_review(id).await;
            }
            OverlayEvent::SubmitCommand(text) => {
                if self.status.state == Editing {
                    self.command(text, None).await;
                }
            }
        }
    }

    async fn input(&mut self, event: InputEvent) {
        if event.source == InputSource::Synthetic {
            return;
        }
        // Normal use NEVER pauses a running task (Aly's explicit rule):
        // physical keys, mouse buttons anywhere (panel, Excel, anywhere),
        // motion and scroll are all ignored here. The only physical
        // stops are deliberate: double-Escape terminates, and a single
        // Escape while a confirmation is Reviewing cancels that review.
        // The GUI Stop button is the other deliberate stop.
        let InputKind::Key { key, pressed: true } = &event.kind else {
            return;
        };
        if !(key.eq_ignore_ascii_case("Escape") || key.eq_ignore_ascii_case("Esc")) {
            return;
        }
        if self
            .last_escape
            .replace(event.at)
            .and_then(|last| event.at.checked_duration_since(last))
            .is_some_and(|gap| gap <= self.config.double_escape_window)
        {
            self.last_escape = None;
            let _ = self.interrupt(Terminated, "double_escape").await;
        } else if self.status.state == Reviewing {
            let _ = self.interrupt(Paused, "escape_during_review").await;
        }
    }

    async fn begin_edit(&mut self) -> Result<(), ControlError> {
        if self.status.state == Terminated {
            return Err(ControlError::Blocked(Terminated));
        }
        self.interrupt(Editing, "begin_edit").await
    }

    async fn resume(&mut self) -> Result<(), ControlError> {
        if self.status.state == Reviewing {
            return Err(ControlError::Blocked(Reviewing));
        }
        if matches!(self.status.state, Terminated | Paused | Editing) {
            self.mic_muted = false;
            self.last_escape = None;
            self.status.state = Ready;
            self.listen();
            self.present().await?;
        } else if self.status.state == Ready && self.speech.is_none() {
            // Mic button after capture died (or never started): restart
            // listening instead of doing nothing.
            self.listen();
            self.present().await?;
        }
        Ok(())
    }

    /// Mic toggle: stop/start capture only. The dialogue and its memory
    /// survive; pause/stop remain the deliberate hard stops.
    async fn set_mic(&mut self, on: bool) -> Result<(), ControlError> {
        self.mic_muted = !on;
        if on {
            if matches!(self.status.state, Paused | Editing) {
                return self.resume().await;
            }
            if self.speech.is_none() && self.status.state != Terminated {
                self.listen();
                self.present().await?;
            }
        } else {
            self.speech = None;
            self.partial(String::new());
            if self.status.state == Listening {
                self.status.state = Ready;
                self.present().await?;
            }
        }
        Ok(())
    }

    fn retire_generation(&mut self) {
        self.partial(String::new());
        self.repeats.reset();
        self.typed_buffer.clear();
        self.typed_at = None;
        self.active_command = None;
        self.hud_command = None;
        self.review_observation = None;
        self.instant_turn = false;
        self.instant_owner_typed = false;
        self.audio_queue.clear();
        self.token.cancel();
        self.dialogue = None;
        self.speech = None;
        self.playback = None;
        self.token = CancellationToken::new();
        self.status.generation_id += 1;
    }

    fn report_error(&self, error: impl std::fmt::Display) {
        // Raw wording goes to the diagnostics log and the event; the
        // panel/console render it in plain Arabic (diag::arabic_error).
        crate::diag::log(&format!("owner_error raw={error}"));
        let _ = self.events.send(SessionEvent::Error(error.to_string()));
    }

    async fn pause_with_error(&mut self, error: impl std::fmt::Display, reason: &'static str) {
        self.report_error(error);
        let _ = self.interrupt(Paused, reason).await;
    }

    async fn interrupt(
        &mut self,
        state: SessionState,
        reason: &'static str,
    ) -> Result<(), ControlError> {
        let from = self.status.state;
        crate::diag::log(&format!(
            "owner_interrupt from={from:?} to={state:?} reason={reason}"
        ));
        // The panel must SAY it paused/terminated and why, and how to
        // continue. Error pauses already carry the error note via
        // report_error, so only non-error reasons add this note; the
        // reason is still in the log either way.
        if matches!(state, Paused | Terminated)
            && from != state
            && !matches!(
                reason,
                "confirmation_expired"
                    | "model_deadline"
                    | "playback_error"
                    | "prompt_error"
                    | "proposed_error"
                    | "present_error"
                    | "brain_error"
            )
        {
            let _ = self
                .events
                .send(SessionEvent::Note(pause_note_ar(state, reason)));
        }
        // A deliberate stop, pause or edit revokes remembered approvals:
        // the owner taking the desktop back must not leave standing consent
        // behind for the next agent turn.
        if matches!(state, Paused | Terminated | Editing) {
            self.approved.clear();
        }
        self.overlay.invalidate_feedback(self.status.generation_id);
        self.retire_generation();
        self.status.scene_revision += 1;
        self.status.state = state;
        self.status.review_id = None;
        if let Some(mut pending) = self.pending.take() {
            pending.fail_observe(ControlError::Blocked(state));
        }
        self.status.observation_id = None;
        self.last = None;
        self.shapes.clear();
        // Poll cancellation while releasing. An in-flight apply may still hold
        // the backend lock that release_all_inputs needs. A hidden HUD also
        // needs its paired restore before we present the new state.
        let job = self.job.take();
        let (drained, released, flushed) = tokio::join!(
            async move {
                match job {
                    Some(job) => Some(job.await.1),
                    None => None,
                }
            },
            self.desktop.release_all_inputs(),
            async {
                if let Some(audio) = &self.audio {
                    audio.flush_playback().await?;
                }
                Ok::<_, AudioError>(())
            }
        );
        if let Some(completion) = drained {
            let interrupted = if blocked(state) {
                ControlError::Blocked(state)
            } else {
                ModelError::Cancelled.into()
            };
            match completion {
                Completion::Proposed(reply, _)
                | Completion::Rechecked(reply, _)
                | Completion::Submitted(reply, _)
                | Completion::Annotated(reply, _, _) => {
                    self.respond(reply, Err(interrupted));
                }
                Completion::Prompt(reply, _) => {
                    if let Some(reply) = reply {
                        let _ = reply.send(Err(interrupted));
                    }
                }
                Completion::Observed(reply, _) => {
                    let _ = reply.send(Err(interrupted));
                }
                Completion::ObserveHeld(_) => {
                    // Held frame discarded; caller notified via pending.
                }
            }
        }
        if let Err(error) = &released {
            self.report_error(error);
        }
        if let Err(error) = &flushed {
            self.report_error(error);
        }
        if (released.is_err() || flushed.is_err()) && state != Terminated {
            self.status.state = Paused;
        }
        // A replacement command draws Running in its cancellable capture job.
        if self.status.state != Running {
            self.present()
                .await
                .inspect_err(|error| self.report_error(error))?;
        }
        released?;
        flushed?;
        Ok(())
    }

    pub(super) fn present(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
        self.overlay.present_hud(self.scene(), self.hud_context())
    }

    fn hud_context(&self) -> HudContext {
        HudContext {
            generation_id: self.status.generation_id,
            command: self.hud_command.clone(),
            review_target: None,
        }
    }

    fn scene(&self) -> Scene {
        let pill = match self.status.state {
            Ready => PillState::Ready,
            Listening => PillState::Listening,
            Running => PillState::Running,
            Paused => PillState::Paused,
            Editing => PillState::Editing,
            Reviewing => match &self.pending {
                Some(pending) => PillState::Reviewing(pending.prompt.clone()),
                // State/pending desync must never crash the control loop.
                None => PillState::Paused,
            },
            Terminated => PillState::Terminated,
        };
        // The reference rectangle is only used by canvas shapes after a capture.
        let bounds = self.last.as_ref().map(|o| o.bounds).unwrap_or(Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        });
        Scene {
            revision: self.status.scene_revision,
            bounds,
            shapes: self.shapes.clone(),
            pill,
        }
    }

    async fn complete(&mut self, completion: Completion) {
        match completion {
            Completion::Prompt(reply, result) => {
                // prepare_brain captured a FRESH frame before this
                // point and job completion folded it into task state;
                // only now build the model's context, from reality —
                // never from the stale pre-command window (that is
                // how "مش شايف المفتوح" happened).
                let original = match &result {
                    Ok(BrainInput::Text(text)) => Some(text.clone()),
                    _ => None,
                };
                let result = result.map(|input| match input {
                    BrainInput::Text(text) => {
                        if !self.desktop.capabilities().capture {
                            return BrainInput::Text(text);
                        }
                        let active = self.last.as_ref().and_then(|o| o.active_window.as_ref());
                        super::app_memory::record(active, &format!("طلب علي: {text}"));
                        let recall = super::app_memory::recall(active).unwrap_or_default();
                        BrainInput::Text(format!(
                            "{}{recall}{text}",
                            self.task_state.context_block()
                        ))
                    }
                    other => other,
                });
                if let Some(text) = &original {
                    let caps = self.desktop.capabilities();
                    let active = self.last.as_ref().and_then(|o| o.active_window.as_ref());
                    if caps.capture
                        && caps.input_injection
                        && let Some(update) = instant::parse_browser(text, active)
                    {
                        self.submit_instant(update, reply, false).await;
                        return;
                    }
                }
                if let Err(error) = &result {
                    self.pause_with_error(error, "prompt_error").await;
                }
                let result = result.map(|input| self.open_brain(input));
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                }
            }
            Completion::Proposed(reply, result) => {
                if let Err(error) = &result {
                    self.pause_with_error(error, "proposed_error").await;
                }
                self.respond(
                    reply,
                    result.map(|()| self.nack("Awaiting confirmation on the desktop")),
                );
            }
            Completion::Rechecked(reply, result) => {
                if let Err(error) = &result {
                    self.report_error(error);
                }
                self.rechecked(reply, result).await;
            }
            Completion::Submitted(reply, result) => {
                if result.is_err() {
                    let _ = self.desktop.release_all_inputs().await;
                }
                let result = match result {
                    Err(ControlError::Desktop(DesktopError::StaleObservation(_))) => {
                        Ok(self.nack("Stale observation"))
                    }
                    result => result,
                };
                self.respond(reply, result);
            }
            Completion::Observed(reply, result) => {
                let _ = reply.send(result);
            }
            Completion::ObserveHeld(result) => {
                self.observe_held(result).await;
            }
            Completion::Annotated(reply, result, receipt) => {
                let result = result.map(|shapes| {
                    self.shapes = shapes;
                    self.status.scene_revision += 1;
                    receipt.unwrap_or_else(|| self.ack())
                });
                self.respond(reply, result);
            }
        }
    }

    fn context(&self, cancellation_token: CancellationToken) -> Ctx {
        Ctx {
            session_id: self.status.session_id.clone(),
            generation_id: self.status.generation_id,
            deadline: Instant::now() + self.config.model_timeout,
            cancellation_token,
        }
    }

    fn work(&self) -> Work {
        Work {
            ctx: self.context(self.token.child_token()),
            verify: self.models.verify.clone(),
            motor: self.models.motor.clone(),
            continuous: self.models.capabilities.continuous_motor,
            marker: None,
            desktop: self.desktop.clone(),
            overlay: self.overlay.clone(),
            capture_request: self.capture_request.clone(),
            last: self.last.clone(),
            owner_approved: false,
        }
    }

    fn ack(&self) -> ResultMsg {
        let now = Instant::now();
        work::executed(
            Receipt {
                observation_id: self.status.observation_id.unwrap_or_default(),
                started_at: now,
                completed_at: now,
            },
            None,
        )
    }

    fn nack(&self, reason: &str) -> ResultMsg {
        ResultMsg::Nack {
            reason: reason.into(),
            current_generation: self.status.generation_id,
            current_revision: self.status.scene_revision,
        }
    }

    fn reject(
        &self,
        envelope: &Envelope,
        update: &Update,
    ) -> Option<Result<ResultMsg, ControlError>> {
        let status = &self.status;
        if envelope.session_id != status.session_id
            || envelope.generation_id != status.generation_id
        {
            return Some(Ok(self.nack("Stale session or generation")));
        }
        if envelope.scene_revision != status.scene_revision
            || matches!(update, Update::SceneDelta { base_revision, .. } if *base_revision != status.scene_revision)
        {
            return Some(Ok(self.nack("Stale scene revision")));
        }
        // Confirmation captures a fresh frame. The tool can still be cancelled
        // against its original frame, but no other action gets this exception.
        let cancels_reviewed = matches!(update, Update::Cancelled(_))
            && self.active_command.as_ref() == Some(&envelope.command_id)
            && envelope.observation_id == self.review_observation;
        // Observation-bound actions (NOCA control 2): a step planned
        // on an older frame is stale — EXCEPT deterministic
        // Key/Text/Wait steps in the same command whose planned
        // window is still the foreground window (PR #2 bypass,
        // scoped to same window; coordinate actions stay strict).
        let same_window_typing = status.observation_id.is_some()
            && matches!(
                update,
                Update::Ready(Action::Key { .. } | Action::Text(_) | Action::Wait(_))
            )
            && envelope.observation_id.is_some_and(|planned| {
                let planned_window = self.observation_windows.get(&planned);
                let current_window = status
                    .observation_id
                    .and_then(|current| self.observation_windows.get(&current));
                planned_window.is_some()
                    && planned_window == current_window
                    && planned_window
                        .is_some_and(|(_, _, generation)| *generation == envelope.generation_id)
            });
        if envelope.observation_id.is_some()
            && envelope.observation_id != status.observation_id
            && !cancels_reviewed
            && !same_window_typing
        {
            return Some(Ok(self.nack("Stale observation")));
        }
        if blocked(status.state) && !matches!(update, Update::Ready(Action::Stop)) {
            return Some(Err(ControlError::Blocked(status.state)));
        }
        None
    }

    fn input_error(&self, update: &Update) -> Option<ControlError> {
        (!self.desktop.capabilities().input_injection && gate::acts_on_desktop(update)).then(|| {
            DesktopError::Unavailable(
                "Input control is not available on this desktop. It can be observed only".into(),
            )
            .into()
        })
    }

    /// Gate context from owner state: foreground window of the last
    /// observation plus recently typed text (stale typing is not context for
    /// a later, unrelated Enter).
    fn gate_context(&self) -> gate::Context<'_> {
        self.gate_context_for(false, false)
    }

    fn gate_context_for(&self, remote: bool, mcp: bool) -> gate::Context<'_> {
        const TYPED_CONTEXT_WINDOW: Duration = Duration::from_secs(120);
        gate::Context {
            active_window: self.last.as_ref().and_then(|o| o.active_window.as_ref()),
            recent_typed: self
                .typed_at
                .filter(|at| at.elapsed() <= TYPED_CONTEXT_WINDOW)
                .filter(|_| !self.typed_buffer.is_empty())
                .map(|_| self.typed_buffer.as_str()),
            // Local owner commands execute directly with no confirmation
            // (Aly 2026-12-20); relay-origin stays strict + confirm-all.
            origin: if remote {
                gate::Origin::Remote
            } else if mcp {
                gate::Origin::LocalMcp
            } else {
                gate::Origin::LocalOwner
            },
        }
    }

    /// Record an action that is about to execute in the rolling typed
    /// buffer. Enter (or typed text carrying a newline) submits, so it
    /// clears the buffer; Space is part of the text.
    fn note_typed(&mut self, update: &Update) {
        if gate::is_enter_key(update) {
            self.typed_buffer.clear();
            self.typed_at = None;
            return;
        }
        if gate::is_backspace_key(update) {
            self.typed_buffer.pop();
            self.typed_at = Some(Instant::now());
            return;
        }
        if let Some(fragment) = gate::typed_fragment(update) {
            if fragment.contains(['\n', '\r']) {
                self.typed_buffer.clear();
                self.typed_at = None;
                return;
            }
            if self.gate_context().recent_typed.is_none() {
                self.typed_buffer.clear();
            }
            self.typed_buffer.push_str(&fragment);
            // Keep only the tail: enough to judge a split command and to
            // show the owner what Enter would submit.
            let excess = self.typed_buffer.chars().count().saturating_sub(512);
            if excess > 0 {
                self.typed_buffer = self.typed_buffer.chars().skip(excess).collect();
            }
            self.typed_at = Some(Instant::now());
        }
    }

    async fn submit(
        &mut self,
        envelope: Envelope,
        update: Update,
        reply: Destination,
        remote: bool,
        mcp: bool,
    ) {
        if let Some(rejected) = self.reject(&envelope, &update) {
            self.respond(reply, rejected);
            return;
        }
        if !self.desktop.capabilities().capture
            && !matches!(update, Update::Ready(Action::Stop) | Update::Cancelled(_))
        {
            self.respond(
                reply,
                Err(DesktopError::Unavailable("No display connected".into()).into()),
            );
            return;
        }
        // A capture-only desktop can be watched but not driven. This runs before
        // anything is proposed for review or handed to a motor or the launcher,
        // so no route to the desktop is left open, semantic actions included.
        if let Some(error) = self.input_error(&update) {
            self.respond(reply, Err(error));
            return;
        }
        self.status.next_seq += 1;
        if matches!(update, Update::Ready(Action::Stop) | Update::Cancelled(_)) {
            let state = if matches!(update, Update::Cancelled(_)) {
                Paused
            } else {
                Terminated
            };
            let reason = if state == Paused {
                "model_cancelled"
            } else {
                "model_stop"
            };
            let result = self.interrupt(state, reason).await.map(|_| self.ack());
            self.respond(reply, result);
            return;
        }
        let review_timeout = if remote {
            self.config
                .review_timeout
                .max(review::REMOTE_REVIEW_TIMEOUT)
        } else {
            self.config.review_timeout
        };
        let mut gate = gate::classify_in(
            &update,
            self.status.next_seq - 1,
            review_timeout,
            self.gate_context_for(remote, mcp),
        );
        // Relay origin: EVERY action/overlay change is confirmed by the
        // owner, not only gate-classified destructive ones. A compromised
        // relay or a prompt-injected remote model must not be able to
        // observe, type, scroll, click labelled controls or annotate
        // silently just because each step looks benign in isolation.
        // (Stop/Cancelled returned above and are never held.)
        if remote
            && gate == Gate::Allow
            && matches!(
                update,
                Update::Ready(_) | Update::SemanticAction { .. } | Update::SceneDelta { .. }
            )
        {
            gate = Gate::Review {
                review_id: self.status.next_seq - 1,
                deadline: Instant::now() + review_timeout,
            };
        }
        if matches!(gate, Gate::Review { .. }) {
            // A remembered approval covers only the exact safe launch/origin
            // the owner already confirmed (see gate::remember_key); blocked
            // and destructive actions never reach this downgrade. An instant
            // `open <url>` is the owner's own exact typed command, which a
            // model cannot fabricate, so it needs no second confirmation —
            // but only for the same narrow safe URLs `remember_key` accepts:
            // a destructive path (`/delete`, `/pay`), a query or a
            // non-public origin is still reviewed.
            let safe_key = gate::remember_key(&update);
            // Remembered approvals and the owner's own instant command
            // never downgrade a relay-origin review.
            let remembered = !remote
                && safe_key
                    .as_ref()
                    .is_some_and(|key| self.approved.contains(key));
            let own_instant_url = gate::instant_url_downgrade(
                self.instant_owner_typed,
                remote,
                self.instant_turn,
                safe_key.is_some(),
            ) && matches!(
                &update,
                Update::SemanticAction { intent, .. } if intent == "open_url"
            );
            if remembered || own_instant_url {
                gate = Gate::Allow;
            }
        }
        if let Gate::Block(reason) = gate {
            self.respond(reply, Ok(ResultMsg::Failed(reason)));
            return;
        }
        if reply.command_id.is_some()
            && gate::acts_on_desktop(&update)
            && self.repeats.blocks(&update)
        {
            self.respond(
                reply,
                Ok(self.nack(
                    "Repeated identical desktop action blocked. Inspect the screen or try a different approach.",
                )),
            );
            return;
        }
        if let Gate::Review {
            deadline,
            review_id,
        } = gate
        {
            self.propose(update, reply, review_id, deadline, remote);
            return;
        }
        self.note_typed(&update);
        self.execute(update, reply, !remote && !mcp);
    }

    fn execute(&mut self, update: Update, reply: Destination, owner_approved: bool) {
        let entering = self.status.state != Running;
        self.status.state = Running;
        if let Some(changes) = canvas::changes(&update) {
            self.annotate(reply, changes, None);
            return;
        }
        let mut work = self.work();
        work.owner_approved = owner_approved;
        let instant = self.instant_turn;
        let presentation = (entering || instant).then(|| (self.scene(), self.hud_context()));
        let cues = self.feedback();
        let fragment = matches!(update, Update::Begin(_) | Update::Delta(_));
        let ack = self.ack();
        self.active_command = reply.command_id.clone();
        self.job = Some(Box::pin(async move {
            let result = async {
                if let Some((scene, context)) = presentation {
                    work.wait(work.overlay.present_hud(scene, context)).await?;
                }
                if fragment {
                    return Ok(ack);
                }
                ActionFeedback::attach(&mut work, cues.clone());
                if instant {
                    // Instant paths fresh-capture before and verify
                    // after; work.last is that verified frame and
                    // feeds task state — never discard it as stale.
                    return instant::execute(&mut work, update).await;
                }
                let feedback = reply.command_id.is_some()
                    && !matches!(update, Update::Ready(Action::Inspect { .. }));
                let result = work.execute(update).await?;
                // Verification already supplies the post-action observation.
                // Never label the pre-action frame as the Brain's next view.
                if feedback
                    && matches!(result, ResultMsg::Executed { .. })
                    && let Err(failure) = work.after().await
                {
                    return Ok(failure);
                }
                Ok(result)
            }
            .await;
            if !fragment {
                cues.send(HudCueKind::ActionFinished);
            }
            (work, Completion::Submitted(reply, result))
        }));
    }

    fn annotate(
        &mut self,
        reply: Destination,
        changes: Vec<OverlayShape>,
        receipt: Option<ResultMsg>,
    ) {
        if !changes.iter().all(canvas::valid) {
            self.respond(
                reply,
                Err(ControlError::InvalidRequest("Invalid canvas shape".into())),
            );
            return;
        }
        let mut scene = self.scene();
        let context = self.hud_context();
        scene.revision += 1;
        if changes.is_empty() {
            scene.shapes.clear();
        }
        scene.shapes.extend(changes);
        let mut work = self.work();
        self.active_command = reply.command_id.clone();
        self.job = Some(Box::pin(async move {
            let result = async {
                if !scene.shapes.is_empty() {
                    scene.bounds = work.before().await?.bounds;
                }
                work.wait(work.overlay.present_hud(scene.clone(), context))
                    .await?;
                Ok(scene.shapes)
            }
            .await;
            (work, Completion::Annotated(reply, result, receipt))
        }));
    }
}

/// Arabic panel note for a pause/termination: what happened, why, and
/// how Aly continues. Error pauses use the error note instead.
fn pause_note_ar(state: SessionState, reason: &str) -> String {
    let why = match reason {
        "control_pause" => "اتداس إيقاف من اللوحة",
        "hud_stop_clicked" => "دست زر الإيقاف",
        "control_stop" => "اتطلب إيقاف الجلسة",
        "double_escape" => "دست Escape مرتين",
        "escape_during_review" => "دست Escape وانت بتراجع خطوة محتاجة تأكيد، فاتلغت الخطوة",
        "hud_cancel_edit" => "لغيت التعديل من اللوحة",
        "review_cancelled" => "لغيت خطوة التأكيد",
        "review_withdrawn" => "النموذج سحب خطوة التأكيد قبل ما تأكدها",
        "review_failed" => "خطوة التأكيد ما كملتش (الهدف اتغير أو الوقت خلص)",
        "review_desync" => "حصل لخبطة في حالة التأكيد، فما نفذتش حاجة",
        "model_cancelled" => "النموذج لغى المهمة",
        "model_stop" => "النموذج طلب إيقاف الجلسة",
        "input_stream_error" => "مراقبة الكيبورد والماوس وقعت",
        "hud_stream_error" => "واجهة الإيقاف/التأكيد وقعت",
        "owner_loop_ended" => "حلقة التحكم قفلت",
        _ => "حصل إيقاف مقصود",
    };
    if state == Terminated {
        format!("⛔ الجلسة انتهت: {why}. اقفل اللوحة وشغّل AlyDeskAi من جديد عشان تبدأ جلسة جديدة.")
    } else {
        format!("⏸ وقفت: {why}. دوس ▶ استئناف عشان أكمل.")
    }
}
