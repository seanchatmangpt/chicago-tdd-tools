//! Integration tests for the A2A stub and harness.
//!
//! Requires: `cargo test -p chicago-tdd-mcp --features a2a`

#[cfg(feature = "a2a")]
mod a2a {
    use chicago_tdd_mcp::a2a::{
        assert::{assert_task_completed, assert_task_text_content},
        types::*,
        A2aStubAgent, A2aTaskHarness,
    };

    fn sample_card() -> AgentCard {
        AgentCard {
            name: "test-agent".into(),
            description: "A stub agent for testing".into(),
            url: String::new(),
            skills: vec![AgentSkill {
                id: "echo".into(),
                name: "Echo".into(),
                description: "Echoes messages".into(),
            }],
            version: "1.0.0".into(),
        }
    }

    fn hello_task(id: &str) -> Task {
        Task {
            id: id.into(),
            state: TaskState::Completed,
            messages: vec![Message {
                role: MessageRole::Agent,
                parts: vec![Part::Text(TextPart { text: "Hello back!".into() })],
            }],
            error: None,
        }
    }

    fn send_params(id: &str, text: &str) -> TaskSendParams {
        TaskSendParams {
            id: id.into(),
            message: Message {
                role: MessageRole::User,
                parts: vec![Part::Text(TextPart { text: text.into() })],
            },
            session_id: None,
        }
    }

    #[tokio::test]
    async fn stub_responds_to_task_send() {
        let stub = A2aStubAgent::builder(sample_card())
            .on_task_send("hello", hello_task("task-1"))
            .build()
            .await
            .expect("failed to build stub");

        let harness = A2aTaskHarness::new(stub.url());
        let task = harness
            .send_task(send_params("task-1", "hello"))
            .await
            .expect("send_task failed");

        assert_task_completed(&task);
        assert_task_text_content(&task, "Hello back!");
        stub.shutdown();
    }

    #[tokio::test]
    async fn stub_records_received_tasks() {
        let stub = A2aStubAgent::builder(sample_card())
            .default_response(hello_task("task-2"))
            .build()
            .await
            .expect("failed to build stub");

        let harness = A2aTaskHarness::new(stub.url());
        harness.send_task(send_params("task-2", "ping")).await.expect("send failed");
        harness.send_task(send_params("task-3", "pong")).await.expect("send failed");

        let recorded = stub.recorded_tasks().await;
        assert_eq!(recorded.len(), 2, "expected 2 recorded tasks");
        stub.assert_received_task_with_text("ping").await;
        stub.assert_received_task_with_text("pong").await;
        stub.shutdown();
    }

    #[tokio::test]
    async fn harness_fetches_agent_card() {
        let stub = A2aStubAgent::builder(sample_card())
            .build()
            .await
            .expect("failed to build stub");

        let harness = A2aTaskHarness::new(stub.url());
        let card = harness.fetch_agent_card().await.expect("fetch_agent_card failed");

        assert_eq!(card.name, "test-agent");
        assert_eq!(card.skills.len(), 1);
        assert_eq!(card.skills[0].id, "echo");
        stub.shutdown();
    }

    #[tokio::test]
    async fn cancel_task_returns_success() {
        let stub = A2aStubAgent::builder(sample_card())
            .on_task_send("work", hello_task("task-99"))
            .build()
            .await
            .expect("failed to build stub");

        let harness = A2aTaskHarness::new(stub.url());

        // Unknown id: the stub answers JSON-RPC task-not-found, never success.
        let unknown = harness.cancel_task("task-99").await;
        match unknown {
            Err(_) => {}
            Ok(v) => assert_ne!(v["canceled"], true, "unknown task must not cancel: {v}"),
        }

        // Known id: send the task first, then cancel it.
        harness.send_task(send_params("task-99", "work")).await.expect("send failed");
        let result = harness.cancel_task("task-99").await.expect("cancel failed");
        assert_eq!(result["canceled"], true);
        stub.shutdown();
    }

    async fn rpc(url: &str, method: &str, id: &str) -> serde_json::Value {
        reqwest::Client::new()
            .post(url)
            .json(&serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": method, "params": {"id": id}
            }))
            .send()
            .await
            .expect("rpc send failed")
            .json()
            .await
            .expect("rpc body not json")
    }

    #[tokio::test]
    async fn get_resolves_request_id_and_response_id_then_cancel_is_visible() {
        let stub = A2aStubAgent::builder(sample_card())
            .on_task_send("work", hello_task("t-9"))
            .build()
            .await
            .expect("failed to build stub");
        let harness = A2aTaskHarness::new(stub.url());
        harness.send_task(send_params("req-1", "work")).await.expect("send failed");

        for id in ["t-9", "req-1"] {
            let v = rpc(stub.url(), "tasks/get", id).await;
            assert_eq!(v["result"]["id"], "t-9", "get by {id}: {v}");
            assert_eq!(v["result"]["state"], "completed", "get by {id}: {v}");
        }

        let c = rpc(stub.url(), "tasks/cancel", "t-9").await;
        assert_eq!(c["result"]["canceled"], true);
        for id in ["t-9", "req-1"] {
            let v = rpc(stub.url(), "tasks/get", id).await;
            assert_eq!(v["result"]["state"], "canceled", "after cancel, get by {id}: {v}");
        }

        let unknown = rpc(stub.url(), "tasks/get", "nope").await;
        assert_eq!(unknown["error"]["code"], -32001);
        stub.shutdown();
    }

    #[tokio::test]
    async fn resend_of_canceled_id_stays_canceled() {
        let stub = A2aStubAgent::builder(sample_card())
            .on_task_send("work", hello_task("t-1"))
            .build()
            .await
            .expect("failed to build stub");
        let harness = A2aTaskHarness::new(stub.url());
        harness.send_task(send_params("req-1", "work")).await.expect("send failed");
        let c = rpc(stub.url(), "tasks/cancel", "req-1").await;
        assert_eq!(c["result"]["canceled"], true);

        // Re-send under the request id and under the response id: still canceled.
        harness.send_task(send_params("req-1", "work")).await.expect("resend failed");
        harness.send_task(send_params("t-1", "work")).await.expect("resend failed");
        for id in ["req-1", "t-1"] {
            let v = rpc(stub.url(), "tasks/get", id).await;
            assert_eq!(v["result"]["state"], "canceled", "get by {id}: {v}");
        }
        stub.shutdown();
    }

    #[tokio::test]
    async fn recency_refresh_keeps_canceled_task_past_fifo_window() {
        let mut builder = A2aStubAgent::builder(sample_card()).on_task_send("a", hello_task("ra"));
        for i in 0..1100 {
            builder = builder.on_task_send(format!("n{i}"), hello_task(&format!("rn{i}")));
        }
        let stub = builder.build().await.expect("failed to build stub");
        let harness = A2aTaskHarness::new(stub.url());

        harness.send_task(send_params("A", "a")).await.expect("send failed");
        let c = rpc(stub.url(), "tasks/cancel", "A").await;
        assert_eq!(c["result"]["canceled"], true);

        for i in 0..1100 {
            let id = format!("n{i}");
            harness.send_task(send_params(&id, &id)).await.expect("send failed");
            if i % 100 == 99 {
                let v = rpc(stub.url(), "tasks/get", "A").await;
                assert_eq!(v["result"]["state"], "canceled", "after {i} sends: {v}");
            }
        }
        let v = rpc(stub.url(), "tasks/get", "A").await;
        assert_eq!(v["result"]["state"], "canceled", "final get: {v}");

        // Control: an untouched early task was evicted by the same traffic.
        let evicted = rpc(stub.url(), "tasks/get", "n0").await;
        assert_eq!(evicted["error"]["code"], -32001, "n0 should be evicted: {evicted}");
        stub.shutdown();
    }
}
