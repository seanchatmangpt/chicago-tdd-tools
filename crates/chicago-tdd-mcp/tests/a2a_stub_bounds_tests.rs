//! Bounds and error-shape tests for `A2aStubAgent` (real stub, real HTTP).
//!
//! Requires: `cargo test -p chicago-tdd-mcp --features a2a`

#[cfg(feature = "a2a")]
mod a2a_bounds {
    use chicago_tdd_mcp::a2a::A2aTestError;
    use chicago_tdd_mcp::a2a::{
        types::{AgentCard, Message, MessageRole, Part, TaskSendParams, TextPart},
        A2aStubAgent, A2aTaskHarness, A2aUnmatchedPolicy,
    };

    const CAP: usize = 1024;

    fn card() -> AgentCard {
        AgentCard {
            name: "bounds".into(),
            description: "bounds stub".into(),
            url: String::new(),
            skills: vec![],
            version: "1.0.0".into(),
        }
    }

    fn params(id: &str, text: &str) -> TaskSendParams {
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
    async fn unmatched_inputs_are_capped_fifo_with_dropped_counter() {
        let stub = A2aStubAgent::builder(card())
            .unmatched_policy(A2aUnmatchedPolicy::FailFast)
            .build()
            .await
            .expect("build stub");
        let harness = A2aTaskHarness::new(stub.url());
        let extra = 5;
        for i in 0..(CAP + extra) {
            let r = harness.send_task(params(&format!("t{i}"), &format!("in{i}"))).await;
            assert!(matches!(r, Err(A2aTestError::A2aError { code: -32000, .. })));
        }
        let inputs = stub.unmatched_inputs().await;
        assert_eq!(inputs.len(), CAP);
        assert_eq!(inputs.first().map(String::as_str), Some("in5"));
        assert_eq!(stub.dropped_unmatched_count().await, extra as u64);
    }

    #[tokio::test]
    async fn unmatched_task_id_is_unknown_for_get_and_cancel() {
        let stub = A2aStubAgent::builder(card()).build().await.expect("build stub");
        let harness = A2aTaskHarness::new(stub.url());
        let _ = harness.send_task(params("ghost", "nobody home")).await;

        let got = harness.get_task("ghost").await;
        assert!(matches!(got, Err(A2aTestError::A2aError { code: -32001, .. })), "{got:?}");
        let cancelled = harness.cancel_task("ghost").await;
        assert!(
            matches!(cancelled, Err(A2aTestError::A2aError { code: -32001, .. })),
            "{cancelled:?}"
        );
    }

    #[tokio::test]
    async fn bad_params_return_http_200_with_jsonrpc_error() {
        let stub = A2aStubAgent::builder(card()).build().await.expect("build stub");
        let client = reqwest::Client::new();
        for body in [
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tasks/send"}),
            serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tasks/send",
                               "params": {"id": 7}}),
        ] {
            let resp = client.post(stub.url()).json(&body).send().await.expect("post");
            assert_eq!(resp.status().as_u16(), 200);
            let v: serde_json::Value = resp.json().await.expect("json");
            assert_eq!(v["error"]["code"], -32602);
        }
    }
}
