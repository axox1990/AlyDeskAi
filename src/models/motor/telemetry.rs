//! Optional, call-scoped measurements across the core model traits.
//! No global session registry, prompts, images, credentials or verdict text.
use std::{
    cell::RefCell,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

#[derive(Default)]
pub(crate) struct Trace {
    pub adapter: Option<&'static str>,
    pub model: Option<String>,
    pub server_latency_ms: Option<f64>,
    pub handshake: Option<Duration>,
    pub steps: Vec<Step>,
    pub vla_frame_age_ms: Vec<f64>,
    pub vla_first_row_ready_lag_ms: Vec<f64>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) struct Cache {
    pub global_hit: bool,
    pub fovea_hit: bool,
    pub frame_hits: Option<u64>,
    pub frame_misses: Option<u64>,
}

pub(crate) struct Step {
    pub observation_id: u64,
    pub old_frame_id: Option<u64>,
    pub frame_id: u64,
    pub first_frame_id: u64,
    pub elapsed: Duration,
    pub inference_ms: f64,
    pub cache: Option<Cache>,
    pub status: &'static str,
}

tokio::task_local! {
    static TRACE: Arc<Mutex<Trace>>;
    static MOTION: RefCell<MotionTrace>;
}

pub(crate) async fn measure<T>(work: impl Future<Output = T>) -> (T, Trace) {
    let data = Arc::new(Mutex::new(Trace::default()));
    let result = TRACE.scope(data.clone(), work).await;
    let trace = std::mem::take(&mut *data.lock().unwrap());
    (result, trace)
}

pub(crate) fn record(update: impl FnOnce(&mut Trace)) {
    let _ = TRACE.try_with(|data| update(&mut data.lock().unwrap()));
}

/// Propagate this call's recorder into its WebSocket driver only.
pub(super) fn spawn(worker: impl Future<Output = ()> + Send + 'static) {
    if let Ok(data) = TRACE.try_with(Arc::clone) {
        tokio::spawn(TRACE.scope(data, worker));
    } else {
        tokio::spawn(worker);
    }
}

// Only the actuator task writes these counters. Keep peak drift so a single
// missed deadline is visible even on a long trajectory.
struct MotionTrace {
    started: Instant,
    first_motion: Option<Duration>,
    scheduled_rows: u64,
    schedule_drift: Duration,
    edge_rows: u64,
    edge_drift: Duration,
    coalesced_rows: u64,
    expired_edges: u64,
    release: Option<Duration>,
}

impl Drop for MotionTrace {
    fn drop(&mut self) {
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        tracing::debug!(
            target: "alydeskai::fluidity",
            first_motion_ms = self.first_motion.map(ms),
            scheduled_rows = self.scheduled_rows,
            schedule_drift_ms = (self.scheduled_rows > 0).then(|| ms(self.schedule_drift)),
            edge_rows = self.edge_rows,
            edge_drift_ms = (self.edge_rows > 0).then(|| ms(self.edge_drift)),
            coalesced_rows = self.coalesced_rows,
            expired_edges = self.expired_edges,
            release_ms = self.release.map(ms),
        );
    }
}

pub(crate) async fn scope_motion<T>(work: impl Future<Output = T>) -> T {
    let trace = MotionTrace {
        started: Instant::now(),
        first_motion: None,
        scheduled_rows: 0,
        schedule_drift: Duration::ZERO,
        edge_rows: 0,
        edge_drift: Duration::ZERO,
        coalesced_rows: 0,
        expired_edges: 0,
        release: None,
    };
    MOTION.scope(RefCell::new(trace), work).await
}

fn record_motion(update: impl FnOnce(&mut MotionTrace)) {
    let _ = MOTION.try_with(|trace| update(&mut trace.borrow_mut()));
}

pub(crate) fn record_first_motion() {
    record_motion(|trace| {
        if trace.first_motion.is_none() {
            trace.first_motion = Some(trace.started.elapsed());
        }
    });
}

pub(crate) fn record_schedule_drift(drift: Duration, edge: bool) {
    record_motion(|trace| {
        trace.scheduled_rows += 1;
        trace.schedule_drift = trace.schedule_drift.max(drift);
        if edge {
            trace.edge_rows += 1;
            trace.edge_drift = trace.edge_drift.max(drift);
        }
    });
}

pub(crate) fn record_coalesced() {
    record_motion(|trace| trace.coalesced_rows += 1);
}

pub(crate) fn record_expired_edge() {
    record_motion(|trace| trace.expired_edges += 1);
}

pub(crate) fn record_release(elapsed: Duration) {
    record_motion(|trace| trace.release = Some(elapsed));
}
