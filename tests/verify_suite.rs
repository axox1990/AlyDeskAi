#[path = "models_motor_fixtures.rs"]
pub mod fixture;

use alydeskai::{
    bench,
    desktop::{
        Capabilities, CaptureRequest, DesktopBackend, DesktopError, InputEvent, Observation,
        Primitive, Receipt, WindowInfo,
    },
    models::{
        Brain, BrainEvent, BrainInput, Check, Ctx, Input, ModelBundle, ModelCapabilities,
        ModelError, OsPredicate, Output, Pcm, Speech, SpeechEvent, Verdict, motor, verify,
    },
};
use futures::{
    FutureExt, StreamExt,
    future::BoxFuture,
    stream::{self, BoxStream},
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

use base64::{Engine, engine::general_purpose::STANDARD};
use fixture::{ctx, observation, profile};
use serde_json::{Value, json};

fn check(predicate: Option<OsPredicate>) -> Check {
    Check {
        before: observation(31),
        after: observation(32),
        expected_effect: "Did the folder change to Downloads?".into(),
        stop_condition: Some("Is the download complete?".into()),
        predicate,
    }
}

fn window(id: &str, title: &str) -> WindowInfo {
    WindowInfo {
        id: id.into(),
        title: title.into(),
        app: Some("Files".into()),
        bounds: None,
    }
}

#[tokio::test]
async fn os_predicates_short_circuit_without_network_and_require_real_evidence() {
    for adapter in ["os", "os_then_vlx"] {
        let verifier =
            verify::build(&profile(adapter, Some("http://127.0.0.1:1".into())), None).unwrap();
        let mut focus = check(Some(OsPredicate::FocusChanged));
        focus.before.active_window = Some(window("one", "Files"));
        focus.after.active_window = Some(window("two", "Downloads"));
        assert!(matches!(
            verifier.assess(ctx(), focus.clone()).await.unwrap(),
            Verdict::Confirmed { .. }
        ));
        focus.after.active_window = focus.before.active_window.clone();
        assert!(matches!(
            verifier.assess(ctx(), focus.clone()).await.unwrap(),
            Verdict::Contradicted { .. }
        ));
        focus.after.active_window.as_mut().unwrap().app = Some("Editor".into());
        assert!(matches!(
            verifier.assess(ctx(), focus.clone()).await.unwrap(),
            Verdict::Confirmed { .. }
        ));
        focus.predicate = Some(OsPredicate::WindowTitleContains("FILES".into()));
        assert!(matches!(
            verifier.assess(ctx(), focus.clone()).await.unwrap(),
            Verdict::Confirmed { .. }
        ));
        focus.predicate = Some(OsPredicate::WindowTitleContains("Calculator".into()));
        assert!(matches!(
            verifier.assess(ctx(), focus).await.unwrap(),
            Verdict::Contradicted { .. }
        ));

        for actual_digest in [1234567, 7654321] {
            let clip = check(Some(OsPredicate::ClipboardMatches {
                expected_digest: 1234567,
                actual_digest,
            }));
            let result = verifier.assess(ctx(), clip).await.unwrap();
            assert_eq!(
                matches!(result, Verdict::Confirmed { .. }),
                actual_digest == 1234567
            );
            assert_eq!(
                matches!(result, Verdict::Contradicted { .. }),
                actual_digest != 1234567
            );
            assert!(!format!("{result:?}").contains("1234567"));
        }
    }
    let verifier = verify::build(&profile("os", None), None).unwrap();
    for predicate in [
        None,
        Some(OsPredicate::FocusChanged),
        Some(OsPredicate::WindowTitleContains("".into())),
    ] {
        assert!(matches!(
            verifier.assess(ctx(), check(predicate)).await.unwrap(),
            Verdict::Uncertain { .. }
        ));
    }
}

#[tokio::test]
async fn pixel_change_hashes_only_the_requested_desktop_roi_and_requires_stable_geometry() {
    let roi = alydeskai::desktop::Rect {
        x: -150,
        y: 70,
        width: 101,
        height: 61,
    };
    let verifier = verify::build_with_roi(&profile("os", None), None, roi).unwrap();
    let mut pixels = check(None);
    Arc::make_mut(&mut pixels.after.frame).put_pixel(24, 10, image::Rgba([255; 4]));
    assert!(matches!(
        verifier.assess(ctx(), pixels.clone()).await.unwrap(),
        Verdict::Contradicted { .. }
    ));
    Arc::make_mut(&mut pixels.after.frame).put_pixel(25, 10, image::Rgba([255; 4]));
    assert!(matches!(
        verifier.assess(ctx(), pixels.clone()).await.unwrap(),
        Verdict::Confirmed { .. }
    ));
    pixels.after.bounds.x += 1;
    assert!(matches!(
        verifier.assess(ctx(), pixels).await.unwrap(),
        Verdict::Uncertain { .. }
    ));
}

fn systemone(effect: f64, stop: f64) -> Value {
    json!({
        "answers": {
            "effect":{"type":"noul","noul":effect},
            "stop":{"type":"noul","noul":stop}
        },
        "usage":{"latency_ms":4.125}
    })
}

#[tokio::test]
async fn hybrid_falls_back_to_systemone_with_ordered_screens_and_separate_stop_evidence() {
    let (url, requests) = fixture::http(vec![
        systemone(0.95, 0.25),
        systemone(0.05, 0.91),
        systemone(0.5, 0.5),
    ])
    .await;
    let verifier = verify::build(&profile("os_then_vlx", Some(url)), None).unwrap();
    let mut effect = check(Some(OsPredicate::FocusChanged));
    Arc::make_mut(&mut effect.after.frame).put_pixel(1, 1, image::Rgba([255; 4]));
    let result = verifier.assess(ctx(), effect.clone()).await.unwrap();
    let Verdict::Confirmed { reason } = result else {
        panic!("expected verified effect")
    };
    for value in ["0.95", "0.25", "4.125"] {
        assert!(reason.contains(value));
    }
    assert!(matches!(
        verifier.assess(ctx(), check(None)).await.unwrap(),
        Verdict::Contradicted { .. }
    ));
    assert!(matches!(
        verifier.assess(ctx(), check(None)).await.unwrap(),
        Verdict::Uncertain { .. }
    ));

    let requests = requests.await.unwrap();
    let request = &requests[0];
    assert!(request.headers.starts_with("POST /v1/systemone HTTP/1.1"));
    let body = &request.body;
    assert!(body["state"].is_object());
    assert_eq!(body["questions"]["effect"]["noul"], effect.expected_effect);
    assert_eq!(
        body["questions"]["stop"]["noul"],
        effect.stop_condition.unwrap()
    );
    assert_eq!(body.as_object().unwrap().len(), 4);
    for (field, obs) in [("before", effect.before), ("after", effect.after)] {
        let data = body[field].as_str().unwrap();
        let png = STANDARD
            .decode(data.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        assert_eq!(
            image::load_from_memory(&png).unwrap().into_rgba8(),
            *obs.frame
        );
    }
}

#[tokio::test]
async fn cloud_verifier_requires_a_structured_verdict_and_keeps_clipboard_digests_local() {
    let (url, requests) = fixture::http(vec![
        json!({"choices":[{"message":{"content":r#"{"verdict":"confirmed","reason":"Folder visible"}"#}}]}),
        json!({"verdict":"contradicted","reason":"Still on desktop"}),
        json!({"verdict":"uncertain","reason":"Window is obscured"}),
        json!({"verdict":"probably","reason":"Maybe"}),
    ]).await;
    let mut config = profile("cloud-verify", Some(format!("{url}/v1/chat/completions")));
    config.model = Some("vision".into());
    let verifier = verify::build(&config, Some("test-token")).unwrap();
    let input = check(Some(OsPredicate::ClipboardMatches {
        expected_digest: 123456789123456,
        actual_digest: 123456789123457,
    }));
    assert_eq!(
        verifier.assess(ctx(), input).await.unwrap(),
        Verdict::Confirmed {
            reason: "Folder visible".into()
        }
    );
    assert!(matches!(
        verifier.assess(ctx(), check(None)).await.unwrap(),
        Verdict::Contradicted { .. }
    ));
    assert!(matches!(
        verifier.assess(ctx(), check(None)).await.unwrap(),
        Verdict::Uncertain { .. }
    ));
    assert!(matches!(
        verifier.assess(ctx(), check(None)).await,
        Err(ModelError::Protocol(_))
    ));
    let requests = requests.await.unwrap();
    assert!(
        requests[0]
            .headers
            .to_lowercase()
            .contains("authorization: bearer test-token")
    );
    let body = &requests[0].body;
    assert!(!body.to_string().contains("12345678912345"));
    assert_eq!(body["model"], "vision");
    let content = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    assert_eq!(content[1]["type"], "image_url");
    assert_eq!(content[2]["type"], "image_url");
}

#[tokio::test]
async fn systemone_rejects_invalid_probabilities_and_negative_latency() {
    let mut invalid_latency = systemone(1., 1.);
    invalid_latency["usage"]["latency_ms"] = json!(-5);
    let (url, requests) = fixture::http(vec![
        systemone(1.1, 0.),
        systemone(1., -0.1),
        invalid_latency,
        json!({}),
    ])
    .await;
    let verifier = verify::build(&profile("systemone", Some(format!("{url}/v1"))), None).unwrap();
    for _ in 0..4 {
        assert!(matches!(
            verifier.assess(ctx(), check(None)).await,
            Err(ModelError::Protocol(_))
        ));
    }
    assert_eq!(requests.await.unwrap().len(), 4);
}

#[tokio::test]
async fn cancelled_or_expired_checks_never_publish_even_a_local_confirmation() {
    for adapter in ["systemone", "os", "os_then_vlx", "cloud-verify"] {
        let verifier =
            verify::build(&profile(adapter, Some("http://127.0.0.1:1".into())), None).unwrap();
        let input = check(Some(OsPredicate::ClipboardMatches {
            expected_digest: 3,
            actual_digest: 3,
        }));
        let cancelled = ctx();
        cancelled.cancellation_token.cancel();
        assert!(matches!(
            verifier.assess(cancelled, input.clone()).await,
            Err(ModelError::Cancelled)
        ));
        let mut expired = ctx();
        expired.deadline = tokio::time::Instant::now();
        assert!(matches!(
            verifier.assess(expired, input).await,
            Err(ModelError::DeadlineExceeded)
        ));
    }
}

#[derive(Default)]
struct TestDesktop(AtomicU64);

impl DesktopBackend for TestDesktop {
    fn observe(&self, _: CaptureRequest) -> BoxFuture<'_, Result<Observation, DesktopError>> {
        async move {
            let id = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            let mut obs = observation(id);
            obs.active_window = Some(window("editor", "Docs"));
            Ok(obs)
        }
        .boxed()
    }
    fn apply(
        &self,
        _: u64,
        _: Primitive,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Receipt, DesktopError>> {
        panic!("an offline benchmark cannot actuate the desktop")
    }
    fn events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        stream::empty().boxed()
    }
    fn release_all_inputs(&self) -> BoxFuture<'_, Result<(), DesktopError>> {
        async { Ok(()) }.boxed()
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            capture: true,
            ..Default::default()
        }
    }
}

struct Disabled;
impl Speech for Disabled {
    fn open(&self, _: Ctx, _: Input<Pcm>) -> Output<SpeechEvent> {
        stream::empty().boxed()
    }
}
impl Brain for Disabled {
    fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
        stream::empty().boxed()
    }
}

fn offline() -> ModelBundle {
    ModelBundle {
        speech: Arc::new(Disabled),
        brain: Arc::new(Disabled),
        motor: motor::build(&profile("direct", None), None).unwrap(),
        verify: verify::build(&profile("os", None), None).unwrap(),
        capabilities: ModelCapabilities::default(),
    }
}

fn read_samples(output: &Path) -> Vec<Value> {
    std::fs::read_to_string(output.join("samples.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn summary(output: &Path) -> Vec<Value> {
    serde_json::from_slice(&std::fs::read(output.join("summary.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn bench_writes_per_call_samples_and_matching_summaries_without_stub_timings() {
    let tmp = tempfile::tempdir().unwrap();
    let output = tmp.path().join("reports");
    let desktop = TestDesktop::default();
    bench::run_benchmarks(&output, &desktop, &offline(), None)
        .await
        .unwrap();
    let samples = read_samples(&output);
    let captures: Vec<_> = samples
        .iter()
        .filter(|s| s["metric"] == "capture")
        .collect();
    assert!(captures.len() > 1);
    assert_eq!(captures.len() as u64, desktop.0.load(Ordering::SeqCst));
    let mut times: Vec<_> = captures
        .iter()
        .map(|s| s["latency_ms"].as_f64().unwrap())
        .collect();
    times.sort_by(f64::total_cmp);
    let summaries = summary(&output);
    let capture = summaries.iter().find(|s| s["metric"] == "capture").unwrap();
    assert_eq!(capture["passed"], times.len());
    let os = summaries
        .iter()
        .find(|s| s["metric"] == "verify_os")
        .unwrap();
    assert_eq!(os["contradicted"], captures.len() - 1);
    assert_eq!(os["confirmed"], 0);
    assert_eq!(os["uncertain"], 0);
    assert_eq!(capture["p50_ms"], times[times.len().div_ceil(2) - 1]);
    assert_eq!(
        capture["p95_ms"],
        times[(times.len() * 95).div_ceil(100) - 1]
    );
    assert!(
        samples
            .iter()
            .any(|s| s["metric"] == "verify_os" && s["latency_ms"].is_number())
    );
    for metric in ["brain_ttft", "vla_step", "grounding", "os_gui_20"] {
        let row = samples.iter().find(|s| s["metric"] == metric).unwrap();
        assert_eq!(row["status"], "skipped");
        assert!(row["latency_ms"].is_null());
    }
    let mut csv = csv::Reader::from_path(output.join("summary.csv")).unwrap();
    assert!(csv.headers().unwrap().iter().any(|h| h == "p95_ms"));
    let records = csv.records().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(records.len(), summaries.len());
}

struct StreamingBrain;

impl Brain for StreamingBrain {
    fn open(&self, _: Ctx, _: Input<BrainInput>) -> Output<BrainEvent> {
        stream::iter([
            Ok(BrainEvent::TextDelta(String::new())),
            Ok(BrainEvent::TextDelta("ready".into())),
        ])
        .chain(stream::pending())
        .boxed()
    }
}

#[tokio::test]
async fn bench_measures_real_grounder_error_systemone_usage_and_first_text_without_waiting_for_eof()
{
    let (ground_url, grounding) = fixture::http(vec![
        json!({"point":[0.25,0.2]}),
        json!({"point":[0.5,0.5]}),
        json!({"point":[0.25,0.8]}),
    ])
    .await;
    let (verify_url, verification) = fixture::http(vec![systemone(0.8, 0.1); 3]).await;
    let mut bundle = offline();
    let mut config = profile("openai-grounding", Some(ground_url));
    config.model = Some("LFM3-VL-2B".into());
    bundle.motor = motor::build(&config, None).unwrap();
    bundle.verify = verify::build(&profile("os_then_vlx", Some(verify_url)), None).unwrap();
    bundle.capabilities.visual_verification = true;
    bundle.brain = Arc::new(StreamingBrain);
    let tmp = tempfile::tempdir().unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        bench::run_benchmarks(tmp.path(), &TestDesktop::default(), &bundle, None),
    )
    .await
    .unwrap()
    .unwrap();
    let summaries = summary(tmp.path());
    let ground = summaries
        .iter()
        .find(|s| s["metric"] == "grounding")
        .unwrap();
    assert_eq!(ground["profile"], "LFM3-VL-2B");
    assert_eq!(ground["passed"], 2);
    assert_eq!(ground["failed"], 1);
    assert_eq!(ground["accuracy"], 2. / 3.);
    let samples = read_samples(tmp.path());
    let missed = samples
        .iter()
        .find(|s| s["metric"] == "grounding" && s["status"] == "failed")
        .unwrap();
    assert_eq!(missed["error_px"], 100.);
    let vlx = samples
        .iter()
        .find(|s| s["metric"] == "verify_systemone")
        .unwrap();
    assert_eq!(vlx["server_latency_ms"], 4.125);
    let visual_summary = summaries
        .iter()
        .find(|s| s["metric"] == "verify_systemone")
        .unwrap();
    assert_eq!(visual_summary["server_p50_ms"], 4.125);
    assert_eq!(visual_summary["confirmed"], 3);
    assert!(vlx["latency_ms"].is_number());
    assert!(
        samples
            .iter()
            .any(|s| s["metric"] == "brain_ttft" && s["latency_ms"].is_number())
    );
    assert_eq!(verification.await.unwrap().len(), 3);
    let requests = grounding.await.unwrap();
    let content = &requests[0].body["messages"][1]["content"];
    let data = content[1]["image_url"]["url"].as_str().unwrap();
    let png = STANDARD
        .decode(data.strip_prefix("data:image/png;base64,").unwrap())
        .unwrap();
    let frame = image::load_from_memory(&png).unwrap().into_rgba8();
    assert_eq!(frame.get_pixel(25, 10).0, [255, 0, 255, 255]);
}

#[tokio::test]
async fn vla_bench_separates_handshake_wire_step_and_server_cache_evidence() {
    use fixture::ws;
    let desktop = Arc::new(TestDesktop::default());
    let captures = desktop.clone();
    let (tcp, url) = ws::listener().await;
    let server = tokio::spawn(async move {
        let (mut socket, sid) = ws::begin(tcp).await;
        let count_at_handshake = captures.0.load(Ordering::SeqCst);
        for id in 0..20 {
            let obs = ws::ack(&mut socket, &sid).await;
            assert_eq!(obs["frame_id"], id);
            if obs["request"] == true {
                let mut packet = ws::actions(&obs, "none");
                if id != 16 {
                    packet["old_frame_id"] = json!(if id < 6 { id } else { id - 6 });
                    packet["cache"] = json!({
                        "global_hit":id == 4 || id == 8,
                        "fovea_hit":id == 4 || id == 12,
                        "frame_hits":if id == 0 { 1 } else { 2 },
                        "frame_misses":if id == 0 { 1 } else { 0 },
                    });
                }
                ws::send(&mut socket, packet).await;
            }
        }
        ws::end(&mut socket, &sid).await;
        count_at_handshake
    });
    let mut bundle = offline();
    bundle.motor = motor::build(&profile("vla-msgpack", Some(url)), None).unwrap();
    bundle.capabilities.continuous_motor = true;
    let tmp = tempfile::tempdir().unwrap();
    bench::run_benchmarks(tmp.path(), &*desktop, &bundle, None)
        .await
        .unwrap();
    let samples = read_samples(tmp.path());
    let steps: Vec<_> = samples
        .iter()
        .filter(|s| s["metric"] == "vla_step")
        .collect();
    assert_eq!(steps.len(), 5);
    assert!(
        samples
            .iter()
            .any(|s| s["metric"] == "vla_handshake" && s["latency_ms"].is_number())
    );
    for (step, cache) in steps
        .iter()
        .zip(["cold", "exact", "global_only", "fovea_only"])
    {
        assert_eq!(step["cache"], cache);
        assert_eq!(step["inference_ms"], 12.5);
        assert!(step["latency_ms"].is_number());
    }
    assert_eq!(steps[1]["observation_id"], 5);
    assert_eq!(
        steps[1]["worker_cache"],
        json!({
            "frame_hits":2, "frame_misses":0, "global_hit":true, "fovea_hit":true
        })
    );
    assert_eq!(steps[2]["old_frame_id"], 2);
    assert!(steps[4]["old_frame_id"].is_null());
    assert!(steps[4]["cache"].is_null());
    let summary = summary(tmp.path());
    assert!(
        summary
            .iter()
            .any(|s| s["metric"] == "vla_step" && s["cache"] == "exact" && s["p95_ms"].is_number())
    );
    assert!(
        server.await.unwrap() < 20,
        "VLA should begin while captures are still arriving"
    );
}

#[tokio::test]
async fn named_grounder_comparison_reuses_a_real_frame_and_keeps_results_separate() {
    let (a_url, a_requests) = fixture::http(vec![json!({"point":[0.0,0.5]})]).await;
    let (b_url, b_requests) = fixture::http(vec![json!({"point":[0.01,0.5]})]).await;
    let a = motor::build(&profile("openai-grounding", Some(a_url)), None).unwrap();
    let b = motor::build(&profile("openai-grounding", Some(b_url)), None).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let options = bench::BenchOptions {
        grounders: &[("one", &*a), ("two", &*b)],
        targets: &[bench::GroundingCase {
            query: "Left edge".into(),
            expected: alydeskai::desktop::NormPoint { x: 0., y: 0.5 },
            tolerance_px: 1.,
        }],
    };
    bench::run_benchmarks_with(
        tmp.path(),
        &TestDesktop::default(),
        &offline(),
        None,
        options,
    )
    .await
    .unwrap();
    let a_request = &a_requests.await.unwrap()[0].body;
    let b_request = &b_requests.await.unwrap()[0].body;
    assert_eq!(a_request["messages"], b_request["messages"]);
    let rows = summary(tmp.path());
    let first = rows.iter().find(|s| s["profile"] == "one").unwrap();
    assert_eq!(first["accuracy"], 1.);
    let second = rows.iter().find(|s| s["profile"] == "two").unwrap();
    assert_eq!(second["accuracy"], 0.);
    assert_eq!(second["mean_error_px"], 2.);
}

#[tokio::test]
async fn invalid_ground_truth_is_rejected_before_capturing_or_writing_reports() {
    let tmp = tempfile::tempdir().unwrap();
    let desktop = TestDesktop::default();
    let bad = bench::GroundingCase {
        query: "Line".into(),
        expected: alydeskai::desktop::NormPoint { x: 1., y: 0.2 },
        tolerance_px: f64::NAN,
    };
    let options = bench::BenchOptions {
        targets: &[bad],
        ..Default::default()
    };
    let result = bench::run_benchmarks_with(tmp.path(), &desktop, &offline(), None, options).await;
    assert!(matches!(
        result,
        Err(bench::BenchError::Model(ModelError::Config(_)))
    ));
    assert_eq!(desktop.0.load(Ordering::SeqCst), 0);
    assert!(!tmp.path().join("summary.csv").exists());
}

#[tokio::test]
async fn protocol_errors_are_counted_but_cannot_supply_a_latency_or_an_accuracy() {
    let (url, server) = fixture::http(vec![json!({"choices":[]}); 3]).await;
    let mut bundle = offline();
    bundle.motor = motor::build(&profile("openai-grounding", Some(url)), None).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    bench::run_benchmarks(tmp.path(), &TestDesktop::default(), &bundle, None)
        .await
        .unwrap();
    server.await.unwrap();
    let rows = summary(tmp.path());
    let result = rows.iter().find(|s| s["metric"] == "grounding").unwrap();
    assert_eq!(result["failed"], 3);
    assert_eq!(result["count"], 0);
    assert!(result["p50_ms"].is_null() && result["accuracy"].is_null());
}

#[tokio::test]
async fn cancelling_systemone_while_waiting_for_a_response_stops_the_request() {
    use tokio::{
        net::TcpListener,
        time::{Duration, timeout},
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
    let verifier = verify::build(&profile("systemone", Some(endpoint)), None).unwrap();
    let context = ctx();
    let cancel = context.cancellation_token.clone();
    let task = tokio::spawn(verifier.assess(context, check(None)));
    let (mut socket, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let request = fixture::request(&mut socket).await;
    assert!(request.headers.starts_with("POST /v1/systemone HTTP/1.1"));
    cancel.cancel();
    assert!(matches!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err(ModelError::Cancelled)
    ));
}
