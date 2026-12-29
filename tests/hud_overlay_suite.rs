#[path = "control_support.rs"]
pub mod support;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use alydeskai::{control::*, desktop::*, models::*, overlay::*};
use futures::{StreamExt, future::BoxFuture, stream::BoxStream};
use support::{Events, Harness, config, envelope};

#[derive(Default)]
struct Recorder {
    io: Arc<Harness>,
    shown: Mutex<Vec<(Scene, HudContext)>>,
    cues: Mutex<Vec<HudCue>>,
    recognition: Events<Result<SpeechEvent, ModelError>>,
    microphone: Mutex<Option<tokio_util::sync::CancellationToken>>,
}

impl Speech for Recorder {
    fn open(&self, ctx: Ctx, _: Input<Pcm>) -> Output<SpeechEvent> {
        *self.microphone.lock().unwrap() = Some(ctx.cancellation_token);
        self.recognition.stream().boxed()
    }
}

impl Overlay for Recorder {
    fn present(&self, scene: Scene) -> BoxFuture<'_, Result<(), OverlayError>> {
        self.io.present(scene)
    }

    fn present_hud(
        &self,
        scene: Scene,
        context: HudContext,
    ) -> BoxFuture<'_, Result<(), OverlayError>> {
        Box::pin(async move {
            self.present(scene.clone()).await?;
            self.shown.lock().unwrap().push((scene, context));
            Ok(())
        })
    }

    fn invalidate_feedback(&self, _generation_id: u64) {
        self.io.log("invalidate");
    }

    fn feedback(&self, cue: HudCue) {
        self.cues.lock().unwrap().push(cue);
    }

    fn events(&self) -> BoxStream<'static, Result<OverlayEvent, OverlayError>> {
        Overlay::events(self.io.as_ref())
    }

    fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
        self.io.hide_for_capture()
    }

    fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
        self.io.restore_after_capture()
    }
}

impl Recorder {
    fn listening(duplex: bool) -> Arc<Self> {
        Arc::new(Self {
            io: Arc::new(Harness {
                capabilities: ModelCapabilities {
                    speech_input: true,
                    brain_audio_input: duplex,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    async fn start(self: &Arc<Self>) -> ControlHandle {
        self.start_with(self.io.clone(), self.io.clone()).await
    }

    async fn start_with(
        self: &Arc<Self>,
        desktop: Arc<dyn DesktopBackend>,
        verify: Arc<dyn Verify>,
    ) -> ControlHandle {
        start_control(
            config(),
            desktop,
            self.clone(),
            Some(self.io.clone()),
            ModelBundle {
                speech: self.clone(),
                brain: self.io.clone(),
                motor: self.io.clone(),
                verify,
                capabilities: self.io.capabilities,
            },
        )
        .await
        .unwrap()
    }

    fn last(&self) -> (Scene, HudContext) {
        self.shown.lock().unwrap().last().unwrap().clone()
    }

    fn partials(&self) -> Vec<String> {
        self.cues
            .lock()
            .unwrap()
            .iter()
            .filter_map(|cue| match &cue.kind {
                HudCueKind::Partial(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
}

async fn until(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !done() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn accepted_editor_command_survives_annotations_and_retires_with_the_turn() {
    let hud = Arc::new(Recorder::default());
    let control = hud.start().await;
    control.begin_edit().await.unwrap();
    assert_eq!(hud.last().0.pill, PillState::Editing);
    hud.io
        .hud
        .push(OverlayEvent::SubmitCommand("check the inbox".into()));
    until(|| !hud.io.brains.lock().unwrap().is_empty()).await;
    let status = control.status().await.unwrap();
    let (scene, context) = hud.last();
    assert_eq!(scene.pill, PillState::Running);
    assert_eq!(context.command.as_deref(), Some("check the inbox"));
    assert_eq!(context.generation_id, status.generation_id);

    control
        .submit(
            envelope(&status),
            Update::Ready(Action::Circle {
                center: NormPoint { x: 0.1, y: 0.2 },
                radius_px: 10.,
            }),
        )
        .await
        .unwrap();
    let (scene, context) = hud.last();
    assert_eq!(scene.revision, status.scene_revision + 1);
    assert_eq!(scene.shapes.len(), 1);
    assert_eq!(context.command.as_deref(), Some("check the inbox"));
    hud.io.brains.lock().unwrap()[0]
        .1
        .unbounded_send(BrainEvent::Finished)
        .unwrap();
    until(|| hud.last().0.pill == PillState::Ready).await;
    assert!(hud.last().1.command.is_none());
}

#[tokio::test]
async fn partials_only_replace_listening_text_and_only_the_final_reaches_the_brain() {
    let hud = Recorder::listening(false);
    let control = hud.start().await;
    let listening = control.status().await.unwrap();
    for text in ["scroll down", "", "open in"] {
        hud.recognition.push(Ok(SpeechEvent::Partial(text.into())));
    }
    until(|| hud.partials().len() == 3).await;
    assert_eq!(hud.partials(), ["scroll down", "", "open in"]);
    assert_eq!(control.status().await.unwrap(), listening);
    assert_eq!(hud.shown.lock().unwrap().len(), 1);
    assert!(hud.io.brains.lock().unwrap().is_empty());
    assert!(hud.io.applied.lock().unwrap().is_empty());

    hud.recognition
        .push(Ok(SpeechEvent::Final("open inbox".into())));
    until(|| hud.io.brain_inputs.lock().unwrap().len() == 2).await;
    assert_eq!(hud.last().1.command.as_deref(), Some("open inbox"));
    assert_eq!(hud.last().0.pill, PillState::Running);
    hud.recognition
        .push(Ok(SpeechEvent::Partial("ignored".into())));
    hud.recognition
        .push(Err(ModelError::Unavailable("mic".into())));
    // The microphone is dropped only after both preceding events were handled.
    let mic = hud.microphone.lock().unwrap().clone().unwrap();
    tokio::time::timeout(Duration::from_secs(2), mic.cancelled())
        .await
        .unwrap();
    assert_eq!(hud.partials(), ["scroll down", "", "open in", ""]);
    let inputs = hud.io.brain_inputs.lock().unwrap();
    assert!(
        matches!(inputs.as_slice(), [BrainInput::Text(text), BrainInput::Observation {..}] if text.ends_with("open inbox"))
    );
}

#[tokio::test]
async fn instant_browser_chord_is_acknowledged_once_and_the_command_retires() {
    let hud = Arc::new(Recorder::default());
    let desktop = Arc::new(FakeDesktop::new());
    desktop.set_active_window(Some(WindowInfo {
        id: "1".into(),
        title: "Inbox".into(),
        app: Some("Firefox".into()),
        bounds: None,
    }));
    let control = hud.start_with(desktop.clone(), hud.io.clone()).await;
    control.command("next tab".into()).await.unwrap();
    assert_eq!(control.status().await.unwrap().state, SessionState::Ready);
    assert_eq!(
        desktop.recorded(),
        [Primitive::Key {
            chord: vec!["Ctrl".into(), "Tab".into()]
        }]
    );
    // Fresh capture before + verify capture after (2026-12-30).
    assert_eq!(desktop.observations().len(), 3);
    assert!(hud.io.brains.lock().unwrap().is_empty());
    assert!(hud.last().1.command.is_none());
    let cues = hud.cues.lock().unwrap();
    let badges: Vec<_> = cues
        .iter()
        .filter_map(|c| match &c.kind {
            HudCueKind::Shortcut(chord) => Some(chord.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(badges, ["Ctrl+Tab"]);
    assert!(cues.windows(2).all(|pair| pair[0].seq < pair[1].seq));
}

fn click(label: &str) -> Update {
    Update::Ready(Action::Click {
        target: Target::Query(label.into()),
        button: MouseButton::Left,
        count: 1,
    })
}

async fn submit(control: &ControlHandle, update: Update) -> Result<ResultMsg, ControlError> {
    control
        .submit(envelope(&control.status().await.unwrap()), update)
        .await
}

struct VerifyFailure;

impl Verify for VerifyFailure {
    fn assess(&self, _: Ctx, _: Check) -> BoxFuture<'static, Result<Verdict, ModelError>> {
        Box::pin(async { Err(ModelError::Transport("offline".into())) })
    }
}

#[tokio::test]
async fn click_on_a_downscaled_frame_ripples_once_even_when_verification_fails() {
    let hud = Arc::new(Recorder::default());
    let control = hud
        .start_with(hud.io.clone(), Arc::new(VerifyFailure))
        .await;
    let bounds = Rect {
        x: -20,
        y: 10,
        width: 30,
        height: 25,
    };
    *hud.io.motor_events.lock().unwrap() = Some(vec![MotorEvent::Target {
        observation_id: 1,
        point: NormPoint { x: 0.01, y: 0.02 },
        bounds: Some(bounds),
    }]);
    let failure = submit(&control, click("inbox")).await;
    assert!(matches!(
        failure,
        Err(ControlError::Model(ModelError::Transport(_)))
    ));
    assert_eq!(hud.io.goals.lock().unwrap().len(), 1);
    assert_eq!(hud.io.applied.lock().unwrap().len(), 1);
    assert_eq!(
        hud.io.captures.load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    let cues = hud.cues.lock().unwrap();
    let ripples: Vec<_> = cues
        .iter()
        .filter_map(|cue| match cue.kind {
            HudCueKind::Click { at } => Some(at),
            _ => None,
        })
        .collect();
    assert_eq!(ripples, [(-14, 20)]);
    assert!(cues.iter().any(|cue| matches!(cue.kind,
        HudCueKind::Target(target) if target.bounds == Some(bounds) && target.point == (-14, 20))));
    let phases: Vec<_> = cues
        .iter()
        .filter_map(|cue| match cue.kind {
            HudCueKind::Phase(phase) => Some(phase),
            _ => None,
        })
        .collect();
    assert_eq!(
        phases,
        [HudPhase::Locating, HudPhase::Clicking, HudPhase::Checking]
    );
    assert!(matches!(
        cues.last().unwrap().kind,
        HudCueKind::ActionFinished
    ));
}

#[tokio::test]
async fn stale_desktop_rejects_the_primitive_without_an_impact_cue() {
    let hud = Arc::new(Recorder::default());
    let desktop = Arc::new(FakeDesktop::new());
    let control = hud.start_with(desktop.clone(), hud.io.clone()).await;
    let mut monitors = control
        .observe(CaptureRequest::default())
        .await
        .unwrap()
        .monitors;
    monitors[0].bounds.width -= 1;
    desktop.set_monitors(monitors).unwrap();
    assert!(matches!(
        submit(&control, click("inbox")).await.unwrap(),
        ResultMsg::Nack { .. }
    ));
    assert!(desktop.recorded().is_empty());
    let cues = hud.cues.lock().unwrap();
    assert!(
        cues.iter()
            .any(|c| matches!(c.kind, HudCueKind::Phase(HudPhase::Clicking)))
    );
    assert!(
        !cues
            .iter()
            .any(|c| matches!(c.kind, HudCueKind::Click { .. }))
    );
}

#[tokio::test(start_paused = true)]
async fn sample_edges_preserve_trajectory_timing_and_only_clicks_ripple() {
    let start = NormPoint { x: 0., y: 0. };
    let end = NormPoint { x: 1., y: 1. };
    for drag in [false, true] {
        let hud = Arc::new(Recorder {
            io: Arc::new(Harness {
                capabilities: ModelCapabilities {
                    continuous_motor: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        });
        let control = hud.start().await;
        let dest = if drag { end } else { start };
        let row = |point, left, ms| TimedPointerState {
            offset: Duration::from_millis(ms),
            state: PointerState {
                point,
                left,
                right: false,
                scroll: 0,
            },
        };
        *hud.io.motor_events.lock().unwrap() = Some(vec![MotorEvent::Samples {
            observation_id: 1,
            timed_pointer_states: vec![row(start, true, 0), row(dest, false, 75)],
        }]);
        let action = if drag {
            Update::Ready(Action::Drag {
                from: Target::Query("start".into()),
                to: Target::Query("end".into()),
            })
        } else {
            click("inbox")
        };
        let result = submit(&control, action).await.unwrap();
        assert!(
            matches!(result, ResultMsg::Verified(Evidence { observation_id: 2, elapsed, .. }) if elapsed == Duration::from_millis(75))
        );
        let button = MouseButton::Left;
        assert_eq!(
            *hud.io.applied.lock().unwrap(),
            [
                (1, Primitive::Move { point: start }),
                (1, Primitive::Press { button }),
                (1, Primitive::Move { point: dest }),
                (1, Primitive::Release { button }),
            ]
        );
        let cues = hud.cues.lock().unwrap();
        assert_eq!(
            cues.iter().any(|c| matches!(
                c.kind,
                HudCueKind::Drag {
                    from: (-20, 10),
                    to: (619, 489)
                }
            )),
            drag
        );
        assert_eq!(
            cues.iter()
                .filter(|c| matches!(c.kind, HudCueKind::Click { .. }))
                .count(),
            usize::from(!drag)
        );
        let phases: Vec<_> = cues
            .iter()
            .filter_map(|c| match c.kind {
                HudCueKind::Phase(phase) => Some(phase),
                _ => None,
            })
            .collect();
        let expected_act = if drag {
            HudPhase::Dragging
        } else {
            HudPhase::Clicking
        };
        assert!(phases.contains(&expected_act), "{phases:?}");
        assert_eq!(phases.last(), Some(&HudPhase::Checking), "{phases:?}");
    }
}

#[tokio::test]
#[ignore = "local confirmation cancelled by owner 2026-12-20; remote review covered separately"]
async fn destructive_query_waits_for_confirmation_and_uses_the_rechecked_frame() {
    let hud = Arc::new(Recorder::default());
    let control = hud.start().await;
    control.command("send my draft".into()).await.unwrap();
    let accepted = control.status().await.unwrap();
    hud.cues.lock().unwrap().clear();
    let result = submit(&control, click("Send message")).await.unwrap();
    assert!(matches!(result, ResultMsg::Nack { .. }));
    let (scene, context) = hud.last();
    let PillState::Reviewing(review) = scene.pill else {
        panic!("missing local review")
    };
    assert_eq!(context.command.as_deref(), Some("send my draft"));
    assert_eq!(context.review_target, None);
    assert!(hud.io.goals.lock().unwrap().is_empty());
    assert!(hud.io.applied.lock().unwrap().is_empty());
    assert!(hud.cues.lock().unwrap().is_empty());

    let result = control.confirm_review(review.review_id).await.unwrap();
    assert!(matches!(result, ResultMsg::Verified(_)));
    assert_eq!(hud.last().0.pill, PillState::Running);
    assert_eq!(hud.last().1.command.as_deref(), Some("send my draft"));
    assert_eq!(hud.io.goals.lock().unwrap().len(), 1);
    assert!(matches!(
        hud.io.applied.lock().unwrap().as_slice(),
        [(2, Primitive::Click { .. })]
    ));
    let cues = hud.cues.lock().unwrap();
    assert!(
        cues.iter()
            .all(|c| c.generation_id == accepted.generation_id)
    );
    assert!(cues.iter().any(|c| matches!(c.kind, HudCueKind::Target(_))));
    assert!(
        cues.iter()
            .any(|c| matches!(c.kind, HudCueKind::Click { at: (140, 369) }))
    );
}

#[tokio::test]
#[ignore = "local confirmation cancelled by owner 2026-12-20; remote review covered separately"]
async fn cancelling_during_review_recheck_cannot_leak_action_cues() {
    let hud = Arc::new(Recorder::default());
    let control = hud.start().await;
    submit(&control, click("Delete")).await.unwrap();
    let review = control.status().await.unwrap();
    let id = review.review_id.unwrap();
    hud.io
        .stall_capture
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let confirming = control.clone();
    let pending = tokio::spawn(async move { confirming.confirm_review(id).await });
    until(|| hud.io.trace.lock().unwrap().contains(&"capturing")).await;
    control.cancel_review(id).await.unwrap();
    assert!(pending.await.unwrap().is_err());
    assert_eq!(hud.last().0.pill, PillState::Paused);
    assert!(hud.last().1.command.is_none());
    assert!(hud.last().1.generation_id > review.generation_id);
    assert!(control.confirm_review(id).await.is_err());
    assert!(hud.io.goals.lock().unwrap().is_empty());
    assert!(hud.cues.lock().unwrap().is_empty());
}

#[tokio::test]
async fn stop_preempts_action_feedback_and_rejects_stale_work() {
    let hud = Arc::new(Recorder::default());
    let control = hud.start().await;
    control.command("fill the form".into()).await.unwrap();
    let stale = envelope(&control.status().await.unwrap());
    let applying = control.clone();
    let pending =
        tokio::spawn(
            async move { submit(&applying, Update::Ready(Action::Text("slow".into()))).await },
        );
    until(|| hud.io.trace.lock().unwrap().contains(&"holding")).await;
    let before_stop = hud.cues.lock().unwrap().len();
    assert!(before_stop > 0);
    hud.io.trace.lock().unwrap().clear();
    control.stop().await.unwrap();
    {
        let log = hud.io.trace.lock().unwrap();
        assert_eq!(log.first(), Some(&"invalidate"));
        assert!(log.contains(&"release") && log.contains(&"flush"));
    }
    assert!(pending.await.unwrap().is_err());
    assert_eq!(hud.last().0.pill, PillState::Terminated);
    assert!(hud.last().1.command.is_none());
    assert!(matches!(
        control.submit(stale, click("inbox")).await.unwrap(),
        ResultMsg::Nack { .. }
    ));
    assert_eq!(hud.cues.lock().unwrap().len(), before_stop);
}

#[tokio::test]
async fn typing_and_printable_key_sequences_never_become_shortcut_badges() {
    let hud = Arc::new(Recorder::default());
    let control = hud.start().await;
    for action in [
        Action::Text("private text".into()),
        Action::Key {
            chord: vec!["a".into()],
        },
        Action::Key {
            chord: vec!["Shift".into(), "b".into()],
        },
        Action::Key {
            chord: vec!["Ctrl".into(), "c".into(), "d".into()],
        },
        Action::Key {
            chord: vec!["Ctrl".into(), "secret".into()],
        },
    ] {
        let before = hud.cues.lock().unwrap().len();
        submit(&control, Update::Ready(action)).await.unwrap();
        let cues = hud.cues.lock().unwrap();
        assert!(matches!(
            &cues[before..],
            [
                HudCue {
                    kind: HudCueKind::Phase(HudPhase::Typing),
                    ..
                },
                HudCue {
                    kind: HudCueKind::ActionFinished,
                    ..
                },
            ]
        ));
    }
}

#[tokio::test]
async fn instant_speech_final_is_shown_once_and_clears_on_listening() {
    let hud = Recorder::listening(false);
    let _control = hud.start().await;
    hud.recognition
        .push(Ok(SpeechEvent::Partial("scroll".into())));
    hud.recognition
        .push(Ok(SpeechEvent::Final("scroll down".into())));
    until(|| hud.shown.lock().unwrap().len() >= 3).await;
    assert!(hud.io.brains.lock().unwrap().is_empty());
    assert_eq!(hud.io.applied.lock().unwrap().len(), 1);
    assert_eq!(hud.partials(), ["scroll", ""]);
    let shown = hud.shown.lock().unwrap();
    assert_eq!(shown[1].0.pill, PillState::Running);
    assert_eq!(shown[1].1.command.as_deref(), Some("scroll down"));
    assert_eq!(shown[2].0.pill, PillState::Listening);
    assert!(shown[2].1.command.is_none());
}

#[tokio::test]
async fn duplex_onset_has_no_transcript_and_the_final_owns_the_next_generation() {
    let hud = Recorder::listening(true);
    let control = hud.start().await;
    hud.recognition
        .push(Ok(SpeechEvent::Audio(vec![2048; 4800])));
    until(|| !hud.io.brains.lock().unwrap().is_empty()).await;
    let (scene, onset) = hud.last();
    assert_eq!(scene.pill, PillState::Running);
    assert!(onset.command.is_none());
    hud.recognition
        .push(Ok(SpeechEvent::Final("check the inbox".into())));
    until(|| hud.io.brains.lock().unwrap().len() == 2).await;
    let (_, accepted) = hud.last();
    assert_eq!(accepted.command.as_deref(), Some("check the inbox"));
    assert!(accepted.generation_id > onset.generation_id);
    let cues = hud.cues.lock().unwrap().clone();
    assert_eq!(cues.last().unwrap().generation_id, accepted.generation_id);
    assert!(cues.windows(2).all(|pair| pair[0].seq < pair[1].seq));
    control.stop().await.unwrap();
    assert!(hud.last().1.command.is_none());
}

#[tokio::test]
async fn stopping_clears_an_active_transcript_before_queued_partials_can_replace_it() {
    let hud = Recorder::listening(false);
    let control = hud.start().await;
    hud.recognition
        .push(Ok(SpeechEvent::Partial("inbox".into())));
    until(|| !hud.cues.lock().unwrap().is_empty()).await;
    for _ in 0..512 {
        hud.recognition
            .push(Ok(SpeechEvent::Partial("queued".into())));
    }
    control.stop().await.unwrap();
    assert_eq!(hud.last().0.pill, PillState::Terminated);
    assert_eq!(hud.partials(), ["inbox", ""]);
    assert!(hud.io.brains.lock().unwrap().is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn native_feedback_contention_does_not_starve_presentations() {
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };
    const CHILD: &str = "DESKDIVE_XVFB_FEEDBACK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new("xvfb-run")
            .args(["-a", "-n", "152"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "native_feedback_contention_does_not_starve_presentations",
            ])
            .env(CHILD, "1")
            .status();
        if matches!(&result,Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            eprintln!("Skipping native feedback test because xvfb-run is unavailable.");
            return;
        }
        assert!(result.unwrap().success());
        return;
    }
    let overlay = NativeOverlay::new().unwrap();
    let frame = |pill| Scene {
        revision: 4,
        bounds: Rect {
            x: 0,
            y: 0,
            width: 640,
            height: 480,
        },
        shapes: vec![],
        pill,
    };
    let context = |generation_id| HudContext {
        generation_id,
        ..Default::default()
    };
    overlay
        .present_hud(frame(PillState::Listening), context(1))
        .await
        .unwrap();
    let overlay = Arc::new(overlay);
    let start = Arc::new(Barrier::new(5));
    let done = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicU64::new(0));
    let mut producers = Vec::new();
    for _ in 0..4 {
        let (overlay, start, count, done) =
            (overlay.clone(), start.clone(), count.clone(), done.clone());
        producers.push(std::thread::spawn(move || {
            let send = || {
                let seq = count.fetch_add(1, Ordering::Relaxed);
                overlay.feedback(HudCue {
                    generation_id: 1,
                    seq,
                    at: tokio::time::Instant::now(),
                    kind: HudCueKind::Partial("live".into()),
                });
            };
            send();
            start.wait();
            while !done.load(Ordering::Acquire) {
                send();
            }
        }));
    }
    start.wait();
    let before = count.load(Ordering::Relaxed);
    let ack = tokio::time::timeout(
        Duration::from_secs(2),
        overlay.present_hud(frame(PillState::Terminated), context(2)),
    )
    .await;
    let during = count.load(Ordering::Relaxed);
    done.store(true, Ordering::Release);
    for producer in producers {
        producer.join().unwrap();
    }
    ack.expect("presentation starved by active feedback producers")
        .unwrap();
    assert!(
        during > before,
        "no feedback produced during the acknowledgement"
    );
    overlay.hide_for_capture().await.unwrap();
    overlay.restore_after_capture().await.unwrap();
}
