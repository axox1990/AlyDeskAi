#[path = "control_support.rs"]
pub mod support;

use std::sync::Arc;

use alydeskai::{
    control::{ControlHandle, SessionState},
    desktop::{InputKind, Primitive},
    mcp::{McpOrigin, serve_rw, serve_rw_with_origin},
    overlay::PillState,
    ui_copy::ERR_MCP_BLOCKED,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use support::*;

async fn exchange(control: &ControlHandle, requests: &[Value]) -> Vec<Value> {
    let mut bytes = Vec::new();
    for request in requests {
        serde_json::to_writer(&mut bytes, request).unwrap();
        bytes.push(b'\n');
    }
    frames(control, &bytes).await
}

async fn frames(control: &ControlHandle, bytes: &[u8]) -> Vec<Value> {
    let mut output = Vec::new();
    serve_rw(control.clone(), bytes, &mut output).await.unwrap();
    assert!(output.is_empty() || output.ends_with(b"\n"));
    std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(|line| {
            let frame: Value =
                serde_json::from_str(line).expect("stdout must contain only JSON-RPC");
            assert_eq!(frame["jsonrpc"], "2.0");
            assert!(frame.get("id").is_some());
            assert_ne!(frame.get("result").is_some(), frame.get("error").is_some());
            frame
        })
        .collect()
}

#[tokio::test]
async fn handshake_and_tool_discovery_are_one_frame_per_request_and_silent_for_notifications() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let replies = exchange(&control, &[
        json!({"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"local","version":"1"},"capabilities":{}},"id":"hello"}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","method":"tools/list","id":42}),
    ]).await;
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["id"], "hello");
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert!(replies[0]["result"]["capabilities"]["tools"].is_object());
    assert_eq!(replies[1]["id"], 42);
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 5);
    for name in [
        "desktop_observe",
        "desktop_act",
        "overlay_annotate",
        "session_status",
        "session_stop",
    ] {
        let tool = tools.iter().find(|item| item["name"] == name).unwrap();
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
    // A physical stop can never be undone over MCP.
    assert!(tools.iter().all(|item| item["name"] != "session_resume"));
}

fn call(id: i64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}})
}

/// One MCP connection: actions are only fenced by observations served on
/// the same connection, so tests observe and act through one client.
struct Client {
    writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    task: tokio::task::JoinHandle<Result<(), alydeskai::mcp::McpError>>,
    next_id: i64,
}

impl Client {
    fn start(control: &ControlHandle) -> Self {
        use tokio::io::BufReader;
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (reader, writer) = tokio::io::split(server);
        let task = tokio::spawn(serve_rw(control.clone(), BufReader::new(reader), writer));
        let (read_half, write_half) = tokio::io::split(client);
        Self {
            writer: write_half,
            lines: BufReader::new(read_half).lines(),
            task,
            next_id: 1,
        }
    }

    fn start_remote(control: &ControlHandle) -> Self {
        use tokio::io::BufReader;
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (reader, writer) = tokio::io::split(server);
        let task = tokio::spawn(serve_rw_with_origin(
            control.clone(),
            BufReader::new(reader),
            writer,
            McpOrigin::RemoteConfirmAll,
        ));
        let (read_half, write_half) = tokio::io::split(client);
        Self {
            writer: write_half,
            lines: BufReader::new(read_half).lines(),
            task,
            next_id: 1,
        }
    }

    async fn send(&mut self, request: &Value) {
        use tokio::io::AsyncWriteExt;
        self.writer
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn recv(&mut self) -> Value {
        let line = self.lines.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn call(&mut self, name: &str, arguments: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&call(id, name, arguments)).await;
        let reply = self.recv().await;
        assert_eq!(reply["id"], id);
        reply
    }

    /// Observe and return the issued envelope.
    async fn observe_envelope(&mut self) -> Value {
        let reply = self.call("desktop_observe", json!({})).await;
        let meta: Value =
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        meta["envelope"].clone()
    }

    async fn act_text(&mut self, text: &str) -> Value {
        let envelope = self.observe_envelope().await;
        self.call(
            "desktop_act",
            json!({"envelope": envelope, "action": {"text": text}}),
        )
        .await
    }

    async fn finish(self) {
        drop(self.writer);
        drop(self.lines);
        self.task.await.unwrap().unwrap();
    }
}

use tokio::io::AsyncBufReadExt as _;

#[tokio::test]
async fn observe_returns_a_png_and_an_envelope_that_fences_act_and_annotate() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut client = Client::start(&control);
    let reply = client.call("desktop_observe", json!({})).await;
    let result = &reply["result"];
    assert!(result.get("structuredContent").is_none());
    assert_eq!(result["content"][1]["mimeType"], "image/png");
    let png = STANDARD
        .decode(result["content"][1]["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        image::load_from_memory(&png)
            .unwrap()
            .to_rgba8()
            .dimensions(),
        (64, 48)
    );
    let meta: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(meta["bounds"]["x"], -20);
    let header = meta["envelope"].clone();
    assert_eq!(header["observation_id"], 1);

    let annotate = client
        .call(
            "overlay_annotate",
            json!({"envelope":header,"shapes":[{"circle":{"center":{"x":0.2,"y":0.4},"radius_px":12.}}]}),
        )
        .await;
    assert_eq!(
        annotate["result"]["structuredContent"]["status"],
        "executed"
    );
    // Annotating bumped the scene revision, so the owner nacks reuse.
    let stale = client
        .call(
            "desktop_act",
            json!({"envelope":header,"action":{"text":"old"}}),
        )
        .await;
    assert_eq!(stale["result"]["structuredContent"]["status"], "nack");
    // No envelope at all: the server must not fabricate one.
    let blind = client
        .call("desktop_act", json!({"action":{"text":"blind"}}))
        .await;
    assert_eq!(blind["error"]["code"], -32602);
    let blind_annotate = client.call("overlay_annotate", json!({"shapes":[]})).await;
    assert_eq!(blind_annotate["error"]["code"], -32602);
    // A fabricated observation id is stale too.
    let mut forged = client.observe_envelope().await;
    forged["observation_id"] = json!(9999);
    let forged = client
        .call(
            "desktop_act",
            json!({"envelope":forged,"action":{"text":"forged"}}),
        )
        .await;
    assert_eq!(forged["error"]["code"], -32002);
    assert!(io.applied.lock().unwrap().is_empty());

    // Fresh observation, then the action executes.
    let envelope = client.observe_envelope().await;
    let acted = client
        .call(
            "desktop_act",
            json!({"envelope":envelope.clone(),"action":{"text":"new"}}),
        )
        .await;
    assert_eq!(acted["result"]["structuredContent"]["status"], "executed");
    // That observation is superseded by the post-action capture: reuse is
    // refused as stale before it can execute again.
    let reused = client
        .call(
            "desktop_act",
            json!({"envelope":envelope,"action":{"text":"again"}}),
        )
        .await;
    assert_eq!(reused["error"]["code"], -32002);
    let status = client.call("session_status", json!({})).await;
    assert_eq!(status["result"]["structuredContent"]["scene_revision"], 1);
    assert_eq!(
        *io.applied.lock().unwrap(),
        [(3, Primitive::Text("new".into()))]
    );
    assert_eq!(io.scenes.lock().unwrap().last().unwrap().shapes.len(), 1);
    client.finish().await;
}

#[tokio::test(start_paused = true)]
async fn an_observation_older_than_the_freshness_window_no_longer_fences_actions() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut client = Client::start(&control);
    let envelope = client.observe_envelope().await;
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    let reply = client
        .call(
            "desktop_act",
            json!({"envelope":envelope,"action":{"text":"too late"}}),
        )
        .await;
    assert_eq!(reply["error"]["code"], -32002);
    assert!(io.applied.lock().unwrap().is_empty());
    client.finish().await;
}

fn assert_blocked(response: &Value, state: &str) {
    let error = &response["error"];
    assert_eq!(error["code"], -32001);
    assert_eq!(error["data"]["state"], state);
    assert_eq!(error["message"], ERR_MCP_BLOCKED.replace("{}", state));
}

#[tokio::test]
async fn deliberate_pause_and_emergency_lock_reject_desktop_tools_and_mcp_cannot_resume() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut client = Client::start(&control);
    let acted = client.act_text("example").await;
    assert_eq!(acted["result"]["structuredContent"]["status"], "executed");
    // Normal physical use never pauses a session.
    io.physical(InputKind::Button {
        button: alydeskai::desktop::MouseButton::Left,
        pressed: true,
        on_overlay: false,
    });
    let status = client.call("session_status", json!({})).await;
    assert_ne!(
        status["result"]["structuredContent"]["state"], "paused",
        "physical click must not pause"
    );
    // The deliberate local pause does, and MCP cannot undo it.
    control.pause().await.unwrap();

    let act = client
        .call("desktop_act", json!({"action":{"text":"example"}}))
        .await;
    assert_blocked(&act, "paused");
    let annotate = client.call("overlay_annotate", json!({"shapes":[]})).await;
    assert_blocked(&annotate, "paused");
    let status = client.call("session_status", json!({})).await;
    assert_eq!(status["result"]["structuredContent"]["state"], "paused");
    let stopped = client.call("session_stop", json!({})).await;
    assert_eq!(
        stopped["result"]["structuredContent"]["state"],
        "terminated"
    );
    let act = client
        .call("desktop_act", json!({"action":{"text":"example"}}))
        .await;
    assert_blocked(&act, "terminated");
    let observe = client.call("desktop_observe", json!({})).await;
    assert_blocked(&observe, "terminated");
    // No MCP tool can undo the deliberate local stop.
    let resume = client.call("session_resume", json!({})).await;
    assert_eq!(resume["error"]["code"], -32602);
    let status = client.call("session_status", json!({})).await;
    assert_eq!(status["result"]["structuredContent"]["state"], "terminated");
    assert_eq!(io.applied.lock().unwrap().len(), 1);

    // Only the local (HUD) resume path revives the session.
    control.resume().await.unwrap();
    let acted = client.act_text("example").await;
    assert_eq!(acted["result"]["structuredContent"]["status"], "executed");
    assert_eq!(io.applied.lock().unwrap().len(), 2);
    client.finish().await;
}

#[tokio::test]
async fn mcp_delete_requires_local_review_no_tool_can_confirm_or_bypass_it() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut client = Client::start(&control);
    let envelope = client.observe_envelope().await;
    let reply = client
        .call(
            "desktop_act",
            json!({"envelope":envelope,"action":{"key":{"chord":["Delete"]}}}),
        )
        .await;
    let result = &reply["result"]["structuredContent"];
    assert_eq!(result["status"], "reviewing");
    let review_id = result["review_id"].as_u64().unwrap();
    assert!(matches!(&io.scenes.lock().unwrap().last().unwrap().pill,
        PillState::Reviewing(prompt) if prompt.review_id == review_id));
    let resume = client.call("session_resume", json!({})).await;
    assert_eq!(resume["error"]["code"], -32602);
    let act = client
        .call("desktop_act", json!({"action":{"text":"oops"}}))
        .await;
    assert_blocked(&act, "reviewing");
    let confirm = client.call("confirm_review", json!({"review_id":1})).await;
    assert_eq!(confirm["error"]["code"], -32602);
    assert!(io.applied.lock().unwrap().is_empty());
    assert_eq!(
        control.status().await.unwrap().state,
        SessionState::Reviewing
    );
    control.confirm_review(review_id).await.unwrap();
    assert_eq!(
        *io.applied.lock().unwrap(),
        [(
            2,
            Primitive::Key {
                chord: vec!["Delete".into()]
            }
        )]
    );
    client.finish().await;
}

#[tokio::test]
async fn malformed_lines_do_not_corrupt_the_following_frame_or_execute_notifications() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let replies = frames(&control, br#"{
{"jsonrpc":"2.0","id":true,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"unknown"}
{"jsonrpc":"2.0","method":"tools/call","params":{"name":"desktop_act","arguments":{"action":{"text":"silent"}}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"desktop_act","arguments":{"action":{"key":false}}}}
{"jsonrpc":"2.0","id":5,"method":"ping"}
"#).await;
    assert_eq!(replies.len(), 5);
    for (frame, code) in replies.iter().zip([-32700, -32600, -32601, -32602]) {
        assert_eq!(frame["error"]["code"], code);
    }
    assert!(replies[0]["id"].is_null());
    assert_eq!(replies[4]["id"], 5);
    assert!(replies[4]["result"].is_object());
    assert!(io.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn session_stop_on_the_same_pipe_preempts_an_unfinished_action() {
    use std::time::Duration;
    use tokio::time::timeout;

    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut client = Client::start(&control);
    let envelope = client.observe_envelope().await;
    client
        .send(&call(
            90,
            "desktop_act",
            json!({"envelope":envelope,"action":{"text":"slow"}}),
        ))
        .await;
    timeout(Duration::from_secs(1), async {
        while !io.trace.lock().unwrap().contains(&"holding") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    client.send(&call(91, "session_stop", json!({}))).await;
    let mut responses = [client.recv().await, client.recv().await];
    responses.sort_by_key(|r| r["id"].as_u64().unwrap());
    assert_blocked(&responses[0], "terminated");
    assert_eq!(
        responses[1]["result"]["structuredContent"]["state"],
        "terminated"
    );
    assert!(io.applied.lock().unwrap().is_empty());
    client.finish().await;
}

#[tokio::test(start_paused = true)]
async fn pipelined_stop_does_not_wait_for_a_long_action_or_unblock_queued_input() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut client = Client::start(&control);
    let envelope = client.observe_envelope().await;
    // Pipeline all three without reading: the stop must preempt the wait and
    // the queued action must not execute afterwards.
    client
        .send(&call(
            90,
            "desktop_act",
            json!({"envelope":envelope,"action":{"wait":{"secs":60,"nanos":0}}}),
        ))
        .await;
    client
        .send(&call(
            91,
            "desktop_act",
            json!({"action":{"text":"queued"}}),
        ))
        .await;
    client.send(&call(92, "session_stop", json!({}))).await;
    let mut replies = Vec::new();
    for _ in 0..3 {
        replies.push(
            tokio::time::timeout(std::time::Duration::from_secs(1), client.recv())
                .await
                .unwrap(),
        );
    }
    replies.sort_by_key(|r| r["id"].as_u64().unwrap());
    assert_blocked(&replies[0], "terminated");
    assert_blocked(&replies[1], "terminated");
    assert_eq!(
        replies[2]["result"]["structuredContent"]["state"],
        "terminated"
    );
    assert!(io.applied.lock().unwrap().is_empty());
    client.finish().await;
}

#[tokio::test]
async fn oversized_lines_are_refused_without_corrupting_the_connection() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut bytes = vec![b'x'; (1 << 20) + 1];
    bytes.push(b'\n');
    bytes.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"ping\"}\n");
    let replies = frames(&control, &bytes).await;
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["error"]["code"], -32600);
    assert!(
        replies[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("exceeds")
    );
    assert_eq!(replies[1]["id"], 5);
    assert!(replies[1]["result"].is_object());
}

#[tokio::test]
async fn invalid_capture_constraints_never_default_to_an_unscoped_screenshot() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let replies = exchange(
        &control,
        &[
            call(1, "desktop_observe", json!({"monitor":"secondary"})),
            call(2, "desktop_observe", json!({"max_size":[0,100]})),
            call(3, "desktop_observe", json!({"monitor_id":""})),
        ],
    )
    .await;
    for reply in replies {
        assert_eq!(reply["error"]["code"], -32602);
    }
    assert!(!io.trace.lock().unwrap().contains(&"observe"));
}

async fn wait_reviewing(control: &ControlHandle) -> u64 {
    for _ in 0..200 {
        let status = control.status().await.unwrap();
        if status.state == SessionState::Reviewing {
            return status.review_id.unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("never entered Reviewing");
}

async fn confirm_when_ready(control: &ControlHandle, review_id: u64) {
    for _ in 0..200 {
        if control.confirm_review(review_id).await.is_ok() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("confirm never landed");
}

#[tokio::test]
async fn remote_confirm_all_holds_observe_and_ungated_act_until_owner_confirms() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut client = Client::start_remote(&control);

    // Discovery and read-only status need no confirmation.
    let list = client.call("session_status", json!({})).await;
    assert_eq!(list["result"]["isError"], false);

    // Observe: captured locally but held; no reply until owner confirms.
    let id = client.next_id;
    client.next_id += 1;
    client.send(&call(id, "desktop_observe", json!({}))).await;
    let review_id = wait_reviewing(&control).await;
    confirm_when_ready(&control, review_id).await;
    let reply = client.recv().await;
    assert_eq!(reply["id"], id);
    assert_eq!(reply["result"]["content"][1]["mimeType"], "image/png");
    let meta: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let envelope = meta["envelope"].clone();

    // An ungated scroll is still held for confirmation in remote mode.
    let id = client.next_id;
    client.next_id += 1;
    client
        .send(&call(
            id,
            "desktop_act",
            json!({"envelope": envelope,
                   "action": {"scroll": {"target": {"point": {"x": 0.5, "y": 0.5}}, "delta": 3}}}),
        ))
        .await;
    let review_id = wait_reviewing(&control).await;
    let reply = client.recv().await;
    assert_eq!(reply["id"], id);
    assert_eq!(
        reply["result"]["structuredContent"]["status"], "reviewing",
        "{reply}"
    );
    assert!(
        io.applied.lock().unwrap().is_empty(),
        "ungated remote action executed before confirmation"
    );
    confirm_when_ready(&control, review_id).await;
    for _ in 0..200 {
        if !io.applied.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        !io.applied.lock().unwrap().is_empty(),
        "confirmed remote action never executed"
    );
    client.finish().await;
}

#[tokio::test]
async fn remote_held_observe_is_discarded_by_stop_and_cannot_resume() {
    let io = Arc::new(Harness::default());
    let control = io.start().await;
    let mut client = Client::start_remote(&control);
    let id = client.next_id;
    client.next_id += 1;
    client.send(&call(id, "desktop_observe", json!({}))).await;
    let _review_id = wait_reviewing(&control).await;
    // session_stop preempts the held observation and needs no confirmation.
    let stop_id = client.next_id;
    client.next_id += 1;
    client.send(&call(stop_id, "session_stop", json!({}))).await;
    let observe_reply = client.recv().await;
    assert_eq!(observe_reply["id"], id);
    assert!(
        observe_reply.get("error").is_some(),
        "held screenshot was released after stop: {observe_reply}"
    );
    let stop_reply = client.recv().await;
    assert_eq!(stop_reply["id"], stop_id);
    assert_eq!(
        control.status().await.unwrap().state,
        SessionState::Terminated
    );
    // No MCP path resumes a stopped session, remote or otherwise.
    let reply = client.call("desktop_observe", json!({})).await;
    assert!(reply.get("error").is_some(), "{reply}");
    client.finish().await;
}
