//! Provider clients speak the same streaming event contract to control.
mod anthropic;
mod chat;
mod deepseek;
mod echo;
pub(super) mod gemini_live;
pub(super) mod media;
mod ollama;
mod openai_compat;
mod responses;
pub(super) mod tools;
pub(super) mod transport;

use std::sync::Arc;

use super::{
    Brain, BrainEvent, BrainInput, Ctx, Input, ModelError, Output, ProfileConfig, ScopePolicy,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MotorMode {
    Direct,
    Grounded,
    #[default]
    Unspecified,
}

struct Disabled;

impl Brain for Disabled {
    fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
        Box::pin(futures::stream::once(async {
            Err(ModelError::Unavailable(
                "No brain selected. Choose a profile with --config.".into(),
            ))
        }))
    }
}

pub fn build(profile: &ProfileConfig, api_key: Option<&str>) -> Result<Arc<dyn Brain>, ModelError> {
    build_with_motor(profile, api_key, MotorMode::Unspecified)
}

pub(crate) fn build_with_motor(
    profile: &ProfileConfig,
    api_key: Option<&str>,
    motor: MotorMode,
) -> Result<Arc<dyn Brain>, ModelError> {
    build_with_motor_and_policy(profile, api_key, motor, ScopePolicy::default())
}

pub(crate) fn build_with_motor_and_policy(
    profile: &ProfileConfig,
    api_key: Option<&str>,
    motor: MotorMode,
    policy: ScopePolicy,
) -> Result<Arc<dyn Brain>, ModelError> {
    if profile.adapter == "disabled" {
        return Ok(Arc::new(Disabled));
    }
    if profile.adapter == "gemini-live" {
        return Ok(Arc::new(gemini_live::Live::with_motor_and_policy(
            profile, api_key, motor, policy,
        )?));
    }
    if profile.adapter == "openai-responses" {
        return Ok(Arc::new(responses::Responses::with_policy(
            profile, api_key, motor, policy,
        )?));
    }
    Ok(Arc::new(chat::Chat::new_with_motor_and_policy(
        profile, api_key, motor, policy,
    )?))
}

/// Tries providers in order. A provider that fails *before emitting any
/// real output* (quota exhausted, auth/transport error at connect) is
/// replaced by the next one and the buffered inputs are replayed to it.
/// Only `TextDelta`/`Audio`/`Update` count as output: a transcript of the
/// user's own words, `Finished` or `Interrupted` proves nothing was done,
/// so a clean EOF after only those is a failure, not a success — treating
/// it as success was the silent no-reaction field failure. A failure
/// after text/actions already streamed is surfaced as-is: replaying could
/// repeat desktop actions, so it never happens.
pub(crate) struct FallbackBrain {
    providers: Vec<(String, Arc<dyn Brain>)>,
}

impl FallbackBrain {
    pub(crate) fn new(providers: Vec<(String, Arc<dyn Brain>)>) -> Self {
        Self { providers }
    }
}

impl Brain for FallbackBrain {
    fn open(&self, ctx: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
        use futures::StreamExt;
        use std::sync::Mutex;
        use tokio::sync::mpsc;

        let providers = self.providers.clone();
        let cancellation = ctx.cancellation_token.clone();
        let (events_tx, events_rx) = mpsc::channel::<Result<BrainEvent, ModelError>>(64);
        // Inputs are buffered (bounded) so they can be replayed to a
        // fallback; the forwarder always sends to the current provider.
        let buffer = Arc::new(Mutex::new(Vec::<BrainInput>::new()));
        let destination = Arc::new(Mutex::new(None::<mpsc::Sender<BrainInput>>));
        let replayable = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let input_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let buffer = buffer.clone();
            let destination = destination.clone();
            let replayable = replayable.clone();
            let input_done = input_done.clone();
            tokio::spawn(async move {
                let mut input = input;
                while let Some(item) = input.next().await {
                    let target = {
                        let mut buffered = buffer.lock().unwrap();
                        if buffered.len() < 256 {
                            buffered.push(item.clone());
                        } else {
                            replayable.store(false, std::sync::atomic::Ordering::Relaxed);
                        }
                        destination.lock().unwrap().clone()
                    };
                    if let Some(target) = target {
                        let _ = target.send(item).await;
                    }
                }
                // Closing the destination signals EOF to the provider.
                input_done.store(true, std::sync::atomic::Ordering::Relaxed);
                *destination.lock().unwrap() = None;
            });
        }
        tokio::spawn(async move {
            let mut last_error = None;
            for (index, (label, provider)) in providers.iter().enumerate() {
                let (tx, rx) = mpsc::channel::<BrainInput>(128);
                {
                    // Replay buffered inputs, then hand live forwarding to
                    // this provider, atomically w.r.t. the forwarder.
                    let buffered = buffer.lock().unwrap().clone();
                    {
                        *destination.lock().unwrap() = Some(tx.clone());
                    }
                    if index > 0 {
                        for item in buffered {
                            if tx.send(item).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                // Only the forwarder (via destination) keeps the input
                // channel open now; dropping our handle lets EOF through.
                // If input already ended before this provider started
                // (fallback replay), close the destination ourselves.
                drop(tx);
                if input_done.load(std::sync::atomic::Ordering::Relaxed) {
                    *destination.lock().unwrap() = None;
                }
                let input_stream = futures::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                })
                .boxed();
                let mut events = provider.open(ctx.clone(), input_stream);
                let mut emitted = false;
                let mut failure = None;
                while let Some(event) = events.next().await {
                    match event {
                        Ok(event) => {
                            if matches!(
                                event,
                                BrainEvent::TextDelta(_)
                                    | BrainEvent::Audio(_)
                                    | BrainEvent::Update { .. }
                            ) {
                                emitted = true;
                            }
                            if events_tx.send(Ok(event)).await.is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    }
                }
                // A clean EOF with no real output is a failure, not a
                // success: fall back if possible, else surface the error
                // instead of ending the turn in silence.
                let failure = match failure {
                    Some(error) => Some(error),
                    None if emitted => None,
                    None => {
                        crate::diag::log(&format!(
                            "fallback_clean_eof provider={label} emitted=false"
                        ));
                        Some(ModelError::Unavailable(format!(
                            "{label} ended without responding (empty response, no text, audio or action)"
                        )))
                    }
                };
                match failure {
                    None => return,
                    Some(error) => {
                        // Cancellation/deadline is the owner stopping us
                        // (Stop button, double-Escape, pause), NOT a
                        // provider failure: never switch providers or
                        // replay the request after it.
                        if matches!(error, ModelError::Cancelled | ModelError::DeadlineExceeded)
                            || cancellation.is_cancelled()
                        {
                            crate::diag::log(&format!(
                                "fallback_cancelled provider={label} error={error}"
                            ));
                            let _ = events_tx.send(Err(error)).await;
                            return;
                        }
                        let can_fallback = !emitted
                            && index + 1 < providers.len()
                            && replayable.load(std::sync::atomic::Ordering::Relaxed);
                        if !can_fallback {
                            crate::diag::log(&format!(
                                "fallback_failure provider={label} emitted={emitted} error={error}"
                            ));
                            let _ = events_tx.send(Err(error)).await;
                            return;
                        }
                        let next = &providers[index + 1].0;
                        crate::diag::log(&format!(
                            "fallback_switch from={label} to={next} error={error}"
                        ));
                        tracing::warn!(
                            provider = %label,
                            next = %next,
                            "Brain failed before responding; switching provider"
                        );
                        let note = format!(
                            "\n⚠ {label} ما ردش (غالبًا الحصة خلصت أو خطأ مزوّد)، بدّلت لـ{next} وكملت نفس الطلب.\n"
                        );
                        if events_tx
                            .send(Ok(BrainEvent::TextDelta(note)))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        last_error = Some(error);
                    }
                }
            }
            if let Some(error) = last_error {
                let _ = events_tx.send(Err(error)).await;
            }
        });
        Box::pin(futures::stream::unfold(events_rx, |mut rx| async move {
            rx.recv().await.map(|event| (event, rx))
        }))
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;
    use futures::StreamExt;

    struct Failing;
    impl Brain for Failing {
        fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
            Box::pin(futures::stream::once(async {
                Err(ModelError::Unavailable("quota".into()))
            }))
        }
    }
    struct Echo;
    impl Brain for Echo {
        fn open(&self, _: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
            Box::pin(futures::stream::unfold(
                (input, false),
                |(mut input, done)| async move {
                    if done {
                        return None;
                    }
                    match input.next().await {
                        Some(BrainInput::Text(text)) => Some((
                            Ok(BrainEvent::TextDelta(format!("echo:{text}"))),
                            (input, false),
                        )),
                        Some(_) => Some((Ok(BrainEvent::Finished), (input, true))),
                        None => Some((Ok(BrainEvent::Finished), (input, true))),
                    }
                },
            ))
        }
    }
    /// Clean EOF with zero real output: the silent field failure.
    struct Silent;
    impl Brain for Silent {
        fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
            Box::pin(futures::stream::iter(vec![Ok(BrainEvent::Finished)]))
        }
    }
    /// Only the user's own transcript, then failure.
    struct UserTextThenFail;
    impl Brain for UserTextThenFail {
        fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
            Box::pin(futures::stream::iter(vec![
                Ok(BrainEvent::UserText("افتح الإكسل".into())),
                Err(ModelError::Transport("dropped".into())),
            ]))
        }
    }
    struct EmitThenFail;
    impl Brain for EmitThenFail {
        fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
            Box::pin(futures::stream::iter(vec![
                Ok(BrainEvent::TextDelta("partial".into())),
                Err(ModelError::Transport("dropped".into())),
            ]))
        }
    }

    fn ctx() -> Ctx {
        Ctx {
            session_id: "test".into(),
            generation_id: 1,
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(30),
            cancellation_token: tokio_util::sync::CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn quota_failure_before_any_event_switches_and_replays() {
        let brain = FallbackBrain::new(vec![
            ("Gemini".into(), Arc::new(Failing) as Arc<dyn Brain>),
            ("NVIDIA".into(), Arc::new(Echo) as Arc<dyn Brain>),
        ]);
        let input = futures::stream::iter(vec![BrainInput::Text("اعمل ورك بوك".into())]).boxed();
        let events: Vec<_> = brain.open(ctx(), input).collect().await;
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                Ok(BrainEvent::TextDelta(t)) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains("بدّلت لـNVIDIA"), "{text}");
        assert!(text.contains("echo:اعمل ورك بوك"), "{text}");
        assert!(events.iter().all(|e| e.is_ok()));
    }

    #[tokio::test]
    async fn clean_eof_with_no_output_falls_back_instead_of_succeeding_silently() {
        let brain = FallbackBrain::new(vec![
            ("Gemini".into(), Arc::new(Silent) as Arc<dyn Brain>),
            ("NVIDIA".into(), Arc::new(Echo) as Arc<dyn Brain>),
        ]);
        let input = futures::stream::iter(vec![BrainInput::Text("اعمل ورك بوك".into())]).boxed();
        let events: Vec<_> = brain.open(ctx(), input).collect().await;
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                Ok(BrainEvent::TextDelta(t)) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains("بدّلت لـNVIDIA"), "{text}");
        assert!(text.contains("echo:اعمل ورك بوك"), "{text}");
        assert!(events.iter().all(|e| e.is_ok()), "{events:?}");
    }

    #[tokio::test]
    async fn clean_eof_with_no_fallback_surfaces_an_error() {
        let brain = FallbackBrain::new(vec![("Gemini".into(), Arc::new(Silent) as Arc<dyn Brain>)]);
        let input = futures::stream::iter(vec![BrainInput::Text("x".into())]).boxed();
        let events: Vec<_> = brain.open(ctx(), input).collect().await;
        assert!(
            matches!(events.last(), Some(Err(ModelError::Unavailable(_)))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn user_text_only_then_failure_still_falls_back() {
        let brain = FallbackBrain::new(vec![
            (
                "Gemini".into(),
                Arc::new(UserTextThenFail) as Arc<dyn Brain>,
            ),
            ("NVIDIA".into(), Arc::new(Echo) as Arc<dyn Brain>),
        ]);
        let input = futures::stream::iter(vec![BrainInput::Text("افتح الإكسل".into())]).boxed();
        let events: Vec<_> = brain.open(ctx(), input).collect().await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Ok(BrainEvent::TextDelta(t)) if t.contains("echo:"))),
            "{events:?}"
        );
        assert!(events.iter().all(|e| e.is_ok()), "{events:?}");
    }

    struct Cancelled;
    impl Brain for Cancelled {
        fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
            Box::pin(futures::stream::once(async { Err(ModelError::Cancelled) }))
        }
    }
    struct Deadline;
    impl Brain for Deadline {
        fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
            Box::pin(futures::stream::once(async {
                Err(ModelError::DeadlineExceeded)
            }))
        }
    }
    /// Panics if opened: proves the fallback never switched to it.
    struct NeverOpened;
    impl Brain for NeverOpened {
        fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
            panic!("fallback provider must not open after cancellation")
        }
    }

    #[tokio::test]
    async fn cancelled_provider_never_switches_or_replays() {
        for first in [
            Arc::new(Cancelled) as Arc<dyn Brain>,
            Arc::new(Deadline) as Arc<dyn Brain>,
        ] {
            let brain = FallbackBrain::new(vec![
                ("Gemini".into(), first),
                ("NVIDIA".into(), Arc::new(NeverOpened) as Arc<dyn Brain>),
            ]);
            let input =
                futures::stream::iter(vec![BrainInput::Text("اعمل ورك بوك".into())]).boxed();
            let events: Vec<_> = brain.open(ctx(), input).collect().await;
            assert_eq!(events.len(), 1, "{events:?}");
            assert!(
                matches!(
                    events[0],
                    Err(ModelError::Cancelled) | Err(ModelError::DeadlineExceeded)
                ),
                "{events:?}"
            );
        }
    }

    #[tokio::test]
    async fn cancelled_token_never_switches_even_on_provider_error() {
        let brain = FallbackBrain::new(vec![
            ("Gemini".into(), Arc::new(Failing) as Arc<dyn Brain>),
            ("NVIDIA".into(), Arc::new(NeverOpened) as Arc<dyn Brain>),
        ]);
        let ctx = ctx();
        ctx.cancellation_token.cancel();
        let input = futures::stream::iter(vec![BrainInput::Text("x".into())]).boxed();
        let events: Vec<_> = brain.open(ctx, input).collect().await;
        assert!(
            matches!(events.last(), Some(Err(ModelError::Unavailable(_)))),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Ok(BrainEvent::TextDelta(t)) if t.contains("بدّلت"))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn failure_after_emitting_is_never_replayed() {
        let brain = FallbackBrain::new(vec![
            ("Gemini".into(), Arc::new(EmitThenFail) as Arc<dyn Brain>),
            ("NVIDIA".into(), Arc::new(Echo) as Arc<dyn Brain>),
        ]);
        let input = futures::stream::iter(vec![BrainInput::Text("x".into())]).boxed();
        let events: Vec<_> = brain.open(ctx(), input).collect().await;
        assert!(matches!(events.last(), Some(Err(_))), "{events:?}");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Ok(BrainEvent::TextDelta(t)) if t.contains("echo"))),
            "{events:?}"
        );
    }
}
