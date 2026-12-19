use crate::overlay::{HudTarget, ReviewPrompt};

use super::*;

/// How long a relay-origin request waits for the owner on the HUD. Longer
/// than the local review window: the owner may be holding a phone (that is
/// the point of the relay) and must look up at the PC to confirm. Bounded
/// by the relay command expiry, so a screenshot confirmed at the deadline
/// still answers before the relay gives up on it.
pub(super) const REMOTE_REVIEW_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) enum PendingKind {
    Update(Update),
    /// Relay-origin screenshot: captured locally, held here, and only
    /// released to `reply` if the owner confirms. Deny/expiry/stop
    /// discards the frame; it never reaches the relay unconfirmed.
    Observe {
        reply: Option<Reply<Observation>>,
        observation: Option<Observation>,
    },
}

pub(super) struct Pending {
    pub prompt: ReviewPrompt,
    pub kind: PendingKind,
    /// Relay-origin reviews expire by refusing just that request and
    /// restoring the prior state, instead of pausing the whole session:
    /// an unconfirmed remote prompt (owner away, or a compromised relay
    /// probing) must not brick local control until a HUD resume.
    pub remote: bool,
    pub prior_state: SessionState,
    /// The brain destination held across the confirmation round-trip.
    /// The tool result is sent only once, with the final outcome
    /// (executed / refused / expired): sending an interim
    /// "awaiting confirmation" result consumed the model tool call, so
    /// the real result after approval was dropped and the model forgot
    /// the task it had just been approved to do.
    reply: Destination,
    /// Screen-drift re-proposals of this same action (bounded).
    reproposals: u8,
    withdrawn: bool,
}

impl Pending {
    pub(super) fn withdraw(&mut self, id: Option<&str>) {
        // A model may withdraw its own proposal. The prompt belongs to the user.
        if let Some(tool) = &self.reply.command_id
            && id.is_none_or(|id| id == tool)
        {
            self.withdrawn = true;
        }
    }

    /// Notify a held remote-observation caller that its frame will not be
    /// released. No-op for action proposals (their caller already got a
    /// reviewing Nack when the prompt was proposed).
    pub(super) fn fail_observe(&mut self, error: ControlError) {
        if let PendingKind::Observe { reply, observation } = &mut self.kind {
            *observation = None;
            if let Some(reply) = reply.take() {
                let _ = reply.send(Err(error));
            }
        }
    }
}

impl Owner {
    pub(super) fn propose(
        &mut self,
        update: Update,
        mut reply: Destination,
        review_id: u64,
        deadline: Instant,
        remote: bool,
    ) {
        let prior_state = self.status.state;
        self.status.state = Reviewing;
        self.status.review_id = Some(review_id);
        // Only the supplied destination is review evidence. A query needs
        // grounding, which must wait until the user approves the action.
        let destination = match &update {
            Update::Ready(
                Action::Click {
                    target: Target::Point(point),
                    ..
                }
                | Action::Drag {
                    to: Target::Point(point),
                    ..
                },
            ) => Some(*point),
            _ => None,
        };
        let summary = gate::summary_in(&update, self.gate_context());
        self.pending = Some(Pending {
            prompt: ReviewPrompt {
                review_id,
                deadline,
                // The owner must be able to tell a relay/Gemini request
                // from the local brain at a glance.
                summary: if remote {
                    format!("Remote: {summary}")
                } else {
                    summary
                },
            },
            kind: PendingKind::Update(update),
            remote,
            prior_state,
            reply: Destination {
                command_id: reply.command_id.take(),
                queued: reply.queued,
                ..Destination::default()
            },
            reproposals: 0,
            withdrawn: false,
        });
        let _ = self.events.send(SessionEvent::Review {
            review_id,
            summary: self
                .pending
                .as_ref()
                .map(|pending| pending.prompt.summary.clone())
                .unwrap_or_default(),
        });
        let mut scene = self.scene();
        let mut context = self.hud_context();
        let mut work = self.work();
        self.job = Some(Box::pin(async move {
            let result = async {
                work.wait(work.desktop.release_all_inputs()).await?;
                scene.bounds = work.before().await?.bounds;
                context.review_target = destination.and_then(|point| {
                    Some(HudTarget {
                        point: point.to_pixel(scene.bounds).ok()?,
                        bounds: None,
                    })
                });
                work.wait(work.overlay.present_hud(scene, context)).await
            }
            .await;
            (work, Completion::Proposed(reply, result))
        }));
    }

    /// Relay-origin observation: capture first, then ask. Capturing before
    /// the prompt lets the summary name the foreground app the owner would
    /// be sharing; the frame itself stays on this machine until confirmed.
    pub(super) fn propose_observe(&mut self, request: CaptureRequest, reply: Reply<Observation>) {
        let prior_state = self.status.state;
        self.status.next_seq += 1;
        let review_id = self.status.next_seq - 1;
        self.status.state = Reviewing;
        self.status.review_id = Some(review_id);
        self.pending = Some(Pending {
            prompt: ReviewPrompt {
                review_id,
                deadline: Instant::now() + REMOTE_REVIEW_TIMEOUT,
                summary: "Remote screenshot request".into(),
            },
            kind: PendingKind::Observe {
                reply: Some(reply),
                observation: None,
            },
            remote: true,
            prior_state,
            reply: Destination::default(),
            reproposals: 0,
            withdrawn: false,
        });
        let _ = self.events.send(SessionEvent::Review {
            review_id,
            summary: "Remote screenshot request".into(),
        });
        let mut scene = self.scene();
        let context = self.hud_context();
        let mut work = self.work();
        self.job = Some(Box::pin(async move {
            let result = async {
                work.wait(work.desktop.release_all_inputs()).await?;
                let observation = work.capture(request).await?;
                scene.bounds = observation.bounds;
                work.wait(work.overlay.present_hud(scene, context)).await?;
                Ok(observation)
            }
            .await;
            (work, Completion::ObserveHeld(result))
        }));
    }

    /// The capture for a held remote observation finished: name the
    /// foreground app in the prompt and keep holding the frame.
    pub(super) async fn observe_held(&mut self, result: Result<Observation, ControlError>) {
        let Some(mut pending) = self.pending.take() else {
            return; // Interrupted while capturing; caller already notified.
        };
        if !matches!(pending.kind, PendingKind::Observe { .. }) {
            self.pending = Some(pending);
            return;
        }
        match result {
            Ok(observation) => {
                let name = observation
                    .active_window
                    .as_ref()
                    .and_then(|window| {
                        window
                            .app
                            .as_deref()
                            .filter(|app| !app.trim().is_empty())
                            .or(Some(window.title.as_str()))
                    })
                    .map(str::trim)
                    .filter(|name| !name.is_empty());
                pending.prompt.summary = match name {
                    Some(name) => format!(
                        "Remote: share screenshot of {}?",
                        name.chars().take(48).collect::<String>()
                    ),
                    None => "Remote: share screenshot?".into(),
                };
                if let PendingKind::Observe {
                    observation: held, ..
                } = &mut pending.kind
                {
                    *held = Some(observation);
                }
                let _ = self.events.send(SessionEvent::Review {
                    review_id: pending.prompt.review_id,
                    summary: pending.prompt.summary.clone(),
                });
                self.pending = Some(pending);
                // Re-present so the HUD shows the updated summary.
                let _ = self.present().await;
            }
            Err(error) => {
                self.status.review_id = None;
                self.status.state = pending.prior_state;
                pending.fail_observe(error);
                let _ = self.present().await;
            }
        }
    }

    /// A relay-origin review reached its deadline unconfirmed: refuse
    /// just that request, discard any held frame, restore prior state.
    pub(super) async fn expire_remote_review(&mut self) {
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        self.status.review_id = None;
        self.status.state = pending.prior_state;
        pending.fail_observe(ControlError::InvalidRequest(
            "owner did not confirm the remote request in time".into(),
        ));
        let brain_reply = std::mem::take(&mut pending.reply);
        if brain_reply.command_id.is_some() {
            self.respond(
                brain_reply,
                Ok(ResultMsg::Failed(
                    "Owner did not confirm in time; action not executed".into(),
                )),
            );
        }
        self.report_error("Remote request expired without owner confirmation.");
        let _ = self.present().await;
    }

    /// A local (owner-command) confirmation reached its deadline
    /// unconfirmed: refuse just that action, tell the brain the final
    /// outcome, and keep the task alive instead of pausing the whole
    /// session and dropping the conversation.
    pub(super) async fn expire_local_review(&mut self) {
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        self.status.review_id = None;
        self.status.state = pending.prior_state;
        pending.fail_observe(ControlError::InvalidRequest(
            "owner did not confirm in time".into(),
        ));
        let brain_reply = std::mem::take(&mut pending.reply);
        let _ = self.events.send(SessionEvent::Note(
            "⏰ وقت التأكيد خلص، فما نفذتش الإجراء. لو لسه عايزه قولي وأنا أطلبه تاني.".to_string(),
        ));
        self.renew_dialogue_deadline();
        if brain_reply.command_id.is_some() {
            self.respond(
                brain_reply,
                Ok(ResultMsg::Failed(
                    "Owner did not confirm in time; action not executed. Ask again if still needed."
                        .into(),
                )),
            );
        }
        let _ = self.present().await;
    }

    /// The owner refused this action (Cancel button): final outcome to
    /// the brain, prior state restored, task continues.
    pub(super) async fn refuse_review(&mut self, id: u64) {
        if self.status.review_id != Some(id) {
            return;
        }
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        self.status.review_id = None;
        self.status.state = pending.prior_state;
        pending.fail_observe(ControlError::InvalidRequest(
            "owner refused the action".into(),
        ));
        let brain_reply = std::mem::take(&mut pending.reply);
        self.renew_dialogue_deadline();
        if brain_reply.command_id.is_some() {
            self.respond(
                brain_reply,
                Ok(ResultMsg::Failed(
                    "Owner refused this action; do not retry it. Continue the rest of the task or report."
                        .into(),
                )),
            );
        }
        let _ = self.present().await;
    }

    pub(super) async fn cancel_review(&mut self, id: u64) -> Result<(), ControlError> {
        if self.status.review_id != Some(id) {
            return Err(ControlError::InvalidRequest("No matching review".into()));
        }
        self.interrupt(Paused, "review_cancelled").await
    }

    async fn refuse_withdrawn(&mut self, reply: Destination) {
        let _ = self.interrupt(Paused, "review_withdrawn").await;
        self.respond(
            reply,
            Ok(ResultMsg::Failed(
                "Tool call cancelled before confirmation".into(),
            )),
        );
    }

    pub(super) async fn confirm_review(&mut self, id: u64, reply: Destination) {
        if self.status.review_id != Some(id) || self.job.is_some() {
            self.respond(
                reply,
                Err(ControlError::InvalidRequest("No matching review".into())),
            );
            return;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.withdrawn)
        {
            self.refuse_withdrawn(reply).await;
            return;
        }
        // Held remote screenshot: confirmation releases the frame to the
        // waiting caller; there is no action to recheck or execute.
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| matches!(pending.kind, PendingKind::Observe { .. }))
        {
            let Some(mut pending) = self.pending.take() else {
                // Desync: fail closed, execute nothing.
                self.respond(
                    reply,
                    Err(ControlError::InvalidRequest(
                        "review state desync; nothing executed".into(),
                    )),
                );
                return;
            };
            self.status.review_id = None;
            self.status.state = pending.prior_state;
            let expired = Instant::now() >= pending.prompt.deadline;
            if let PendingKind::Observe {
                reply: observe_reply,
                observation,
            } = &mut pending.kind
            {
                let outcome = match (expired, observation.take()) {
                    (false, Some(observation)) => Ok(observation),
                    _ => Err(ControlError::InvalidRequest(
                        "remote screenshot confirmation expired".into(),
                    )),
                };
                if let Some(observe_reply) = observe_reply.take() {
                    let _ = observe_reply.send(outcome);
                }
            }
            let _ = self.present().await;
            self.respond(reply, Ok(self.ack()));
            return;
        }
        let mut work = self.work();
        let mut scene = self.scene();
        scene.pill = PillState::Running;
        let context = self.hud_context();
        self.job = Some(Box::pin(async move {
            let result = async {
                let before = work.last.clone().ok_or_else(|| {
                    ControlError::InvalidRequest(
                        "review has no baseline observation; nothing executed".into(),
                    )
                })?;
                let after = work.capture(work.capture_request.clone()).await?;
                let gate = gate::recheck(&before, &after);
                if gate == Gate::Allow {
                    work.wait(work.overlay.present_hud(scene, context)).await?;
                }
                Ok(gate)
            }
            .await;
            (work, Completion::Rechecked(reply, result))
        }));
    }

    pub(super) async fn rechecked(
        &mut self,
        mut reply: Destination,
        result: Result<Gate, ControlError>,
    ) {
        let Some(mut pending) = self.pending.take() else {
            // Recheck arrived with no active review: fail closed.
            self.respond(
                reply,
                Err(ControlError::InvalidRequest(
                    "recheck with no active review; nothing executed".into(),
                )),
            );
            return;
        };
        // A withdrawal can also arrive during the asynchronous screen capture.
        if pending.withdrawn {
            self.refuse_withdrawn(reply).await;
            return;
        }
        if !matches!(pending.kind, PendingKind::Update(_)) {
            // Observe reviews never reach recheck; fail closed if one does.
            let _ = self.interrupt(Paused, "review_desync").await;
            self.respond(
                reply,
                Err(ControlError::InvalidRequest("No matching review".into())),
            );
            return;
        }
        // Screen drifted between proposal and approval (caret blink,
        // clock, the panel itself expanding under the pointer): the
        // approved action must not run against a changed screen, but
        // discarding it and pausing the session made the tool forget
        // the task. Re-propose the SAME action against the fresh frame
        // for one more confirmation, bounded so it cannot loop.
        if matches!(result, Ok(Gate::Block(_)))
            && pending.reproposals < 3
            && Instant::now() < pending.prompt.deadline + self.config.review_timeout
        {
            pending.reproposals += 1;
            self.status.next_seq += 1;
            let review_id = self.status.next_seq - 1;
            pending.prompt.review_id = review_id;
            pending.prompt.deadline = Instant::now()
                + if pending.remote {
                    self.config.review_timeout.max(REMOTE_REVIEW_TIMEOUT)
                } else {
                    self.config.review_timeout
                };
            if !pending.prompt.summary.starts_with("الشاشة اتغيرت") {
                pending.prompt.summary =
                    format!("الشاشة اتغيرت، أكد تاني: {}", pending.prompt.summary);
            }
            self.status.state = Reviewing;
            self.status.review_id = Some(review_id);
            let _ = self.events.send(SessionEvent::Review {
                review_id,
                summary: pending.prompt.summary.clone(),
            });
            self.pending = Some(pending);
            self.renew_dialogue_deadline();
            let _ = self.present().await;
            self.respond(
                reply,
                Ok(self.nack("Screen changed; confirmation requested again")),
            );
            return;
        }
        let PendingKind::Update(update) = pending.kind else {
            unreachable!("checked above")
        };
        reply.command_id = pending.reply.command_id;
        self.status.review_id = None;
        self.renew_dialogue_deadline();
        let result = match result {
            Ok(Gate::Allow) if Instant::now() < pending.prompt.deadline => {
                self.status.state = Running;
                // The owner just confirmed this exact action: remember it
                // only if it is a narrow safe launch/origin (never a point
                // click, Enter, typing or anything destructive), and record
                // approved typing in the rolling buffer. A relay-origin
                // approval is never remembered: the next remote action is
                // confirmed again, whatever it is.
                if !pending.remote
                    && let Some(key) = gate::remember_key(&update)
                {
                    self.approved.insert(key);
                }
                self.note_typed(&update);
                self.execute(update, reply, true);
                return;
            }
            Ok(Gate::Block(reason)) => Ok(ResultMsg::Failed(reason)),
            Ok(_) => Ok(ResultMsg::Failed("Review expired".into())),
            Err(err) => Err(err),
        };
        if matches!(result, Err(_)) {
            // Capture/infrastructure failure: pause as before, the
            // desktop itself is not trustworthy right now.
            let _ = self.interrupt(Paused, "review_failed").await;
            self.respond(reply, result);
            return;
        }
        // Final outcome to the brain, prior state restored: a failed
        // recheck refuses this action, it does not pause the session
        // or drop the conversation.
        self.status.state = pending.prior_state;
        self.respond(reply, result);
        let _ = self.present().await;
    }
}
