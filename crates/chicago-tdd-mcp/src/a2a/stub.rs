use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::{oneshot, Mutex};

use super::types::{AgentCard, Message, Part, Task, TaskSendParams, TaskState};

/// Determines what happens when the stub receives a task whose input text
/// has no registered response.
#[derive(Debug, Clone, Copy)]
pub enum A2aUnmatchedPolicy {
    /// Record the unmatched input, answer with JSON-RPC error -32000, and let tests
    /// fail deterministically via `A2aStubAgent::assert_no_unmatched`.
    FailFast,
    /// Return a JSON-RPC error with the given error code.
    ReturnError(i32),
}

impl Default for A2aUnmatchedPolicy {
    fn default() -> Self {
        Self::FailFast
    }
}

struct StubState {
    agent_card: AgentCard,
    /// Canned responses keyed by the first text part of the incoming message.
    task_responses: HashMap<String, Task>,
    default_response: Option<Task>,
    policy: A2aUnmatchedPolicy,
    /// Bounded: oldest entries are evicted beyond `MAX_RECORDED_TASKS`.
    recorded_tasks: VecDeque<TaskSendParams>,
    /// Bounded FIFO: oldest entries are evicted beyond `MAX_RECORDED_TASKS`.
    unmatched_inputs: VecDeque<String>,
    /// Count of unmatched inputs evicted from `unmatched_inputs`.
    dropped_unmatched: u64,
    /// Tasks that matched a response, each with every id it answers to (the
    /// request id and the response `Task.id`). `tasks/get` and `tasks/cancel`
    /// know only these. Bounded FIFO (`MAX_RECORDED_TASKS`).
    known_tasks: VecDeque<KnownTask>,
}

/// One stored task and all ids (request id, response id) that resolve to it.
struct KnownTask {
    ids: Vec<String>,
    task: Task,
}

impl StubState {
    /// Removes every entry matching any of `ids` and merges them into one
    /// (union of ids; task and stickiness taken from the most recent entry,
    /// `Canceled` if any merged entry was canceled).
    fn take_merged(&mut self, ids: &[&str]) -> Option<KnownTask> {
        let mut merged: Option<KnownTask> = None;
        let mut i = 0;
        while i < self.known_tasks.len() {
            if self.known_tasks[i].ids.iter().any(|k| ids.contains(&k.as_str())) {
                if let Some(e) = self.known_tasks.remove(i) {
                    merged = Some(match merged {
                        None => e,
                        Some(mut m) => {
                            for id in e.ids {
                                if !m.ids.contains(&id) {
                                    m.ids.push(id);
                                }
                            }
                            let canceled = m.task.state == TaskState::Canceled
                                || e.task.state == TaskState::Canceled;
                            m.task = e.task;
                            if canceled {
                                m.task.state = TaskState::Canceled;
                            }
                            m
                        }
                    });
                }
            } else {
                i += 1;
            }
        }
        merged
    }

    /// Looks up `id`, merging overlapping entries and refreshing recency
    /// (the entry moves to the back of the eviction queue).
    fn touch_known(&mut self, id: &str) -> Option<&mut KnownTask> {
        let merged = self.take_merged(&[id])?;
        self.known_tasks.push_back(merged);
        self.known_tasks.back_mut()
    }
}

/// Maximum number of entries retained per bounded buffer (recorded tasks,
/// unmatched inputs, known task ids).
///
/// `tasks/get` and `tasks/cancel` answer only for matched tasks still within
/// this window; an evicted (or never-matched) id yields the typed unknown-task
/// error `-32001`. Eviction is by recency: `tasks/get`, `tasks/cancel` and
/// re-sends move the entry to the back. A canceled id stays canceled until the
/// stub is rebuilt (re-sending it does not reset the canned state).
const MAX_RECORDED_TASKS: usize = 1024;

/// Builder for [`A2aStubAgent`].
pub struct A2aStubAgentBuilder {
    agent_card: AgentCard,
    task_responses: HashMap<String, Task>,
    default_response: Option<Task>,
    policy: A2aUnmatchedPolicy,
}

impl A2aStubAgentBuilder {
    /// Create a new builder with the given [`AgentCard`].
    #[must_use]
    pub fn new(card: AgentCard) -> Self {
        Self {
            agent_card: card,
            task_responses: HashMap::new(),
            default_response: None,
            policy: A2aUnmatchedPolicy::default(),
        }
    }

    /// Register a canned [`Task`] response for tasks whose first text part
    /// equals `input_text`.
    #[must_use]
    pub fn on_task_send(mut self, input_text: impl Into<String>, response: Task) -> Self {
        self.task_responses.insert(input_text.into(), response);
        self
    }

    /// Fallback response when no `input_text` matches.
    #[must_use]
    pub fn default_response(mut self, task: Task) -> Self {
        self.default_response = Some(task);
        self
    }

    /// Set the policy for unmatched task inputs.
    #[must_use]
    pub fn unmatched_policy(mut self, policy: A2aUnmatchedPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Bind to a random port and start the axum server.
    ///
    /// # Errors
    ///
    /// Returns an IO error if the port cannot be bound.
    pub async fn build(self) -> Result<A2aStubAgent, std::io::Error> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        let state = Arc::new(Mutex::new(StubState {
            agent_card: self.agent_card,
            task_responses: self.task_responses,
            default_response: self.default_response,
            policy: self.policy,
            recorded_tasks: VecDeque::new(),
            unmatched_inputs: VecDeque::new(),
            dropped_unmatched: 0,
            known_tasks: VecDeque::new(),
        }));

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let app = Router::new()
            .route("/", post(handle_jsonrpc))
            .route("/.well-known/agent.json", get(handle_agent_card))
            .with_state(state.clone());

        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
                .ok();
        });

        Ok(A2aStubAgent { url: format!("http://{addr}"), state, shutdown_tx: Some(shutdown_tx) })
    }
}

async fn handle_agent_card(State(state): State<Arc<Mutex<StubState>>>) -> Json<AgentCard> {
    let s = state.lock().await;
    Json(s.agent_card.clone())
}

/// Extract the first text part from a message, if present.
fn first_text_part(message: &Message) -> String {
    message
        .parts
        .iter()
        .find_map(|p| if let Part::Text(t) = p { Some(t.text.clone()) } else { None })
        .unwrap_or_default()
}

async fn handle_jsonrpc(
    State(state): State<Arc<Mutex<StubState>>>,
    raw: Bytes,
) -> (StatusCode, Json<Value>) {
    let body: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(e) => {
            let resp = serde_json::json!({
                "jsonrpc": "2.0", "id": Value::Null,
                "error": {"code": -32700, "message": format!("parse error: {e}")}
            });
            return (StatusCode::OK, Json(resp));
        }
    };
    let method = body.get("method").and_then(Value::as_str).unwrap_or("");
    let id = body.get("id").cloned().unwrap_or(Value::Null);

    if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        let resp = serde_json::json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": -32600, "message": "invalid request: jsonrpc must be \"2.0\""}
        });
        return (StatusCode::OK, Json(resp));
    }

    match method {
        "tasks/send" => handle_tasks_send(state, id, &body).await,
        "tasks/get" => handle_tasks_get(state, id, &body).await,
        "tasks/cancel" => {
            let task_id = body
                .get("params")
                .and_then(|p| p.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let known = {
                let mut s = state.lock().await;
                s.touch_known(task_id).map(|k| k.task.state = TaskState::Canceled).is_some()
            };
            let resp = if known {
                serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {"canceled": true}})
            } else {
                serde_json::json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32001, "message": "task not found"}
                })
            };
            (StatusCode::OK, Json(resp))
        }
        other => {
            let resp = serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": format!("method not found: {other}")}
            });
            (StatusCode::OK, Json(resp))
        }
    }
}

async fn handle_tasks_send(
    state: Arc<Mutex<StubState>>,
    id: Value,
    body: &Value,
) -> (StatusCode, Json<Value>) {
    let Some(params_val) = body.get("params") else {
        let resp = serde_json::json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": -32602, "message": "invalid params"}
        });
        return (StatusCode::OK, Json(resp));
    };

    let send_params = match serde_json::from_value::<TaskSendParams>(params_val.clone()) {
        Ok(p) => p,
        Err(e) => {
            let resp = serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32602, "message": format!("invalid params: {e}")}
            });
            return (StatusCode::OK, Json(resp));
        }
    };

    let input_text = first_text_part(&send_params.message);

    let mut s = state.lock().await;
    if s.recorded_tasks.len() >= MAX_RECORDED_TASKS {
        s.recorded_tasks.pop_front();
    }
    s.recorded_tasks.push_back(send_params.clone());

    if let Some(task) = s
        .task_responses
        .get(&input_text)
        .cloned()
        .or_else(|| s.default_response.clone())
    {
        let request_id = send_params.id.clone();
        let response_id = task.id.clone();
        // A canceled id stays canceled until the stub is rebuilt: a re-send
        // refreshes recency and ids but never resurrects a canceled task.
        let merged = s.take_merged(&[request_id.as_str(), response_id.as_str()]);
        let entry = if let Some(mut m) = merged {
            for id in [&request_id, &response_id] {
                if !m.ids.contains(id) {
                    m.ids.push(id.clone());
                }
            }
            let canceled = m.task.state == TaskState::Canceled;
            m.task = task.clone();
            if canceled {
                m.task.state = TaskState::Canceled;
            }
            m
        } else {
            let mut ids = vec![request_id];
            if !ids.contains(&response_id) {
                ids.push(response_id);
            }
            KnownTask { ids, task: task.clone() }
        };
        if s.known_tasks.len() >= MAX_RECORDED_TASKS {
            s.known_tasks.pop_front();
        }
        let task = entry.task.clone();
        s.known_tasks.push_back(entry);
        let resp = serde_json::json!({
            "jsonrpc": "2.0", "id": id, "result": task
        });
        return (StatusCode::OK, Json(resp));
    }

    let policy = s.policy;
    if s.unmatched_inputs.len() >= MAX_RECORDED_TASKS {
        s.unmatched_inputs.pop_front();
        s.dropped_unmatched += 1;
    }
    s.unmatched_inputs.push_back(input_text.clone());
    drop(s);

    match policy {
        // FailFast records the unmatched input (see `A2aStubAgent::unmatched_inputs` /
        // `assert_no_unmatched`) and answers with a JSON-RPC error instead of
        // panicking inside the server task.
        A2aUnmatchedPolicy::FailFast => {
            let resp = serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32000,
                          "message": format!("A2aStubAgent: unmatched task input: {input_text:?}")}
            });
            (StatusCode::OK, Json(resp))
        }
        A2aUnmatchedPolicy::ReturnError(code) => {
            let resp = serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": code, "message": format!("no response for input: {input_text}")}
            });
            (StatusCode::OK, Json(resp))
        }
    }
}

async fn handle_tasks_get(
    state: Arc<Mutex<StubState>>,
    id: Value,
    body: &Value,
) -> (StatusCode, Json<Value>) {
    let task_id = body
        .get("params")
        .and_then(|p| p.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let found = {
        let mut s = state.lock().await;
        s.touch_known(task_id).map(|k| k.task.clone())
    };

    if let Some(task) = found {
        let resp = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": task});
        (StatusCode::OK, Json(resp))
    } else {
        let resp = serde_json::json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": -32001, "message": "task not found"}
        });
        (StatusCode::OK, Json(resp))
    }
}

/// An axum-based HTTP stub that implements the A2A protocol for testing.
///
/// Create via [`A2aStubAgent::builder`]. The server binds to a random port on
/// `127.0.0.1` and shuts down when the stub is dropped or [`shutdown`](Self::shutdown)
/// is called.
pub struct A2aStubAgent {
    url: String,
    state: Arc<Mutex<StubState>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl A2aStubAgent {
    /// Returns a [`A2aStubAgentBuilder`] for the given [`AgentCard`].
    #[must_use]
    pub fn builder(card: AgentCard) -> A2aStubAgentBuilder {
        A2aStubAgentBuilder::new(card)
    }

    /// The base URL of this stub (e.g. `"http://127.0.0.1:54321"`).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// All tasks received by this stub so far, in arrival order.
    pub async fn recorded_tasks(&self) -> Vec<TaskSendParams> {
        self.state.lock().await.recorded_tasks.iter().cloned().collect()
    }

    /// Input texts that matched no response (recorded under both policies).
    ///
    /// Bounded to the most recent 1024 entries; see
    /// [`dropped_unmatched_count`](Self::dropped_unmatched_count).
    pub async fn unmatched_inputs(&self) -> Vec<String> {
        self.state.lock().await.unmatched_inputs.iter().cloned().collect()
    }

    /// Number of unmatched inputs evicted from the bounded buffer.
    pub async fn dropped_unmatched_count(&self) -> u64 {
        self.state.lock().await.dropped_unmatched
    }

    /// Assert that no unmatched task input was received.
    ///
    /// # Panics
    ///
    /// Panics if any unmatched input was recorded.
    pub async fn assert_no_unmatched(&self) {
        let u = self.unmatched_inputs().await;
        let dropped = self.dropped_unmatched_count().await;
        assert!(
            u.is_empty() && dropped == 0,
            "A2aStubAgent: unmatched task inputs: {u:?} (+{dropped} dropped)"
        );
    }

    /// Assert that the stub received at least one task whose first text part
    /// contains `text` as a substring.
    ///
    /// # Panics
    ///
    /// Panics if no matching task is found.
    pub async fn assert_received_task_with_text(&self, text: &str) {
        let tasks = self.recorded_tasks().await;
        let found = tasks.iter().any(|t| {
            t.message
                .parts
                .iter()
                .any(|p| matches!(p, Part::Text(tp) if tp.text.contains(text)))
        });
        assert!(found, "expected task with text {text:?}, got: {tasks:?}");
    }

    /// Gracefully shut down the axum server.
    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for A2aStubAgent {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}
