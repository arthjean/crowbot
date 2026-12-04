//! US-001 and US-002 of `tasks/prd-crow-bot-provider-hosts.md`: what the
//! native Codex host will rely on, observed on the pinned Codex through its
//! own protocol (`codex app-server` over stdio), with the home and the
//! sign-in of the user's daemon. No daemon starts: the tests speak to Codex
//! as the host will, and print what they saw for the section "Codex
//! app-server" of `docs/harness-providers.md`. They run only on request:
//!
//! ```sh
//! CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot \
//!   cargo test -p crowbotd --test daemon codex_contract -- --ignored --nocapture --test-threads 1
//! ```
//!
//! `codex_contract_without_a_prompt` sends no prompt to a provider: its turns
//! go to a mock model provider on this computer, which keeps the requests
//! Codex builds (written to the folder `CROWBOT_CONTRACT_DUMP` names, when
//! set). `codex_contract_with_prompts` sends 14 short prompts, which spend
//! the user's subscription, only when `CROWBOT_CONTRACT_PROMPTS` is set too.
//! `CROWBOT_CODEX_EXE` names the Codex program when the data folder holds no
//! runtime of the pinned version.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crowbot_protocol::scratch::Scratch;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

use crate::support;

/// The Codex of the runtime pins (`src/runtime/pins.rs`).
const CODEX_VERSION: &str = "0.166.0";
/// Set, with `CROWBOT_REAL_PROVIDERS`, to run the steps that send a prompt.
const PROMPTS: &str = "CROWBOT_CONTRACT_PROMPTS";
/// The Codex program, when the data folder holds no pinned runtime.
const CODEX_EXE: &str = "CROWBOT_CODEX_EXE";
/// How long one request or one turn may take before the probe gives up.
const PATIENCE: Duration = Duration::from_secs(180);
/// The features of a ChatGPT account that start the `codex_apps` and
/// `plugin-runtime` servers (Problem Statement of the PRD).
const ACCOUNT_FEATURES: [&str; 3] = ["apps", "plugins", "remote_plugin"];
/// A folder to which the probe writes each request the mock provider got.
const DUMP: &str = "CROWBOT_CONTRACT_DUMP";
/// A short prompt whose answer costs a few tokens.
const SHORT_PROMPT: &str = "Reply with the single word ok, and use no tool.";

/// The data folder of the user's daemon, or `None` (said once) when the
/// variable is not set: the test then passes without starting Codex.
fn data_folder() -> Option<PathBuf> {
    let Some(data) = std::env::var_os(support::REAL_PROVIDERS) else {
        eprintln!(
            "skipped: {} is missing; it names the data folder of a daemon whose Codex is signed in",
            support::REAL_PROVIDERS
        );
        return None;
    };
    Some(PathBuf::from(data))
}

/// The pinned Codex program of the data folder's runtime, or the one
/// `CROWBOT_CODEX_EXE` names.
fn codex_program(data: &Path) -> PathBuf {
    if let Some(program) = std::env::var_os(CODEX_EXE) {
        return PathBuf::from(program);
    }
    let runtimes = data.join("runtimes").join("codex");
    let marker = format!("-codex-{CODEX_VERSION}-");
    let entries = |folder: &Path| -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(folder)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default();
        found.sort();
        found
    };
    let program = format!("codex{}", std::env::consts::EXE_SUFFIX);
    entries(&runtimes)
        .into_iter()
        .filter(|version| {
            version
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains(&marker))
        })
        .flat_map(|version| entries(&version.join("codex").join("package").join("vendor")))
        .map(|triple| triple.join("bin").join(&program))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| {
            panic!(
                "no Codex {CODEX_VERSION} runtime under {}; set {CODEX_EXE}",
                runtimes.display()
            )
        })
}

/// Now, in nanoseconds since the epoch, the clock of Codex's log.
fn wall_nanos() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| i128::try_from(since.as_nanos()).unwrap_or(i128::MAX))
        .unwrap_or_default()
}

/// One `codex app-server` over stdio, spoken to as the native host will.
struct AppServer {
    label: String,
    child: Child,
    stdin: ChildStdin,
    incoming: mpsc::UnboundedReceiver<Value>,
    /// Messages that came while a response was awaited.
    backlog: VecDeque<Value>,
    next_id: u64,
}

impl AppServer {
    /// Starts `program app-server` with the daemon's Codex home and `args`;
    /// its standard error goes to a file of `scratch`.
    fn start(label: &str, program: &Path, home: &Path, args: &[&str], scratch: &Path) -> Self {
        let stderr = std::fs::File::create(scratch.join(format!("{label}.stderr"))).unwrap();
        let mut child = Command::new(program)
            .arg("app-server")
            .args(args)
            .env("CODEX_HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .kill_on_drop(true)
            .spawn()
            .unwrap_or_else(|error| panic!("cannot start {}: {error}", program.display()));
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, incoming) = mpsc::unbounded_channel();
        let name = label.to_owned();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                match serde_json::from_str::<Value>(&line) {
                    Ok(message) => {
                        if sender.send(message).is_err() {
                            break;
                        }
                    }
                    Err(_) => eprintln!("[{name}] not JSON: {line}"),
                }
            }
        });
        Self {
            label: label.to_owned(),
            child,
            stdin,
            incoming,
            backlog: VecDeque::new(),
            next_id: 0,
        }
    }

    async fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        self.stdin.write_all(&line).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    /// The next message, the backlog first, or `None` after `within`.
    async fn next(&mut self, within: Duration) -> Option<Value> {
        if let Some(message) = self.backlog.pop_front() {
            return Some(message);
        }
        tokio::time::timeout(within, self.incoming.recv())
            .await
            .ok()
            .flatten()
    }

    /// Sends a request and waits for its answer: the result, or the error
    /// object as Codex sent it.
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "id": id, "method": method, "params": params }))
            .await;
        let deadline = Instant::now() + PATIENCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let message = tokio::time::timeout(left, self.incoming.recv())
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| panic!("[{}] no answer to {method}", self.label));
            let answers = message.get("method").is_none() && message["id"] == json!(id);
            if !answers {
                self.backlog.push_back(message);
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(error.clone());
            }
            return Ok(message["result"].clone());
        }
    }

    async fn respond(&mut self, id: &Value, result: Value) {
        self.send(&json!({ "id": id, "result": result })).await;
    }

    async fn respond_error(&mut self, id: &Value, message: &str) {
        self.send(&json!({ "id": id, "error": { "code": -32_000, "message": message } }))
            .await;
    }

    /// `initialize` with the experimental API, then `initialized`.
    async fn initialize(&mut self) -> Value {
        let answer = self
            .request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "crowbot",
                        "title": "Crow Bot",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": { "experimentalApi": true },
                }),
            )
            .await
            .unwrap_or_else(|error| panic!("[{}] initialize refused: {error}", self.label));
        self.send(&json!({ "method": "initialized" })).await;
        answer
    }

    async fn stop(mut self) {
        self.child.kill().await.ok();
    }
}

/// What the daemon sends in each `thread/start`, `thread/resume`, and
/// `turn/start`: codex-acp's `read-only` mode (TD5 of the PRD).
fn asks_first() -> Map<String, Value> {
    let mut values = Map::new();
    values.insert("sandbox".to_owned(), json!("read-only"));
    values.insert("approvalPolicy".to_owned(), json!("on-request"));
    values.insert("approvalsReviewer".to_owned(), json!("user"));
    values
}

/// `asks_first` with `extra` added.
fn with_asks_first(extra: Value) -> Value {
    let mut params = asks_first();
    if let Value::Object(extra) = extra {
        params.extend(extra);
    }
    Value::Object(params)
}

/// The account `account/read` reports, by kind and plan only: the probe
/// prints no address.
async fn account(codex: &mut AppServer) {
    match codex.request("account/read", json!({})).await {
        Ok(answer) => println!(
            "account/read: type {}, plan {}, requiresOpenaiAuth {}",
            answer["account"]["type"], answer["account"]["planType"], answer["requiresOpenaiAuth"]
        ),
        Err(error) => println!("account/read refused: {error}"),
    }
}

/// The default model and a reasoning level other than its default, so that
/// a request made with Codex's own default would show as changed.
async fn model_and_effort(codex: &mut AppServer) -> (String, String) {
    let models = codex
        .request("model/list", json!({}))
        .await
        .unwrap_or_else(|error| panic!("model/list refused: {error}"));
    let list = models["data"].as_array().cloned().unwrap_or_default();
    let model = list
        .iter()
        .find(|model| model["isDefault"] == json!(true))
        .or_else(|| list.first())
        .unwrap_or_else(|| panic!("model/list listed no model: {models}"))
        .clone();
    let default = model["defaultReasoningEffort"].as_str().unwrap_or_default();
    let efforts: Vec<&str> = model["supportedReasoningEfforts"]
        .as_array()
        .map(|options| {
            options
                .iter()
                .filter_map(|option| option["reasoningEffort"].as_str())
                .collect()
        })
        .unwrap_or_default();
    let effort = ["low", "medium", "high", "minimal"]
        .into_iter()
        .chain(efforts.iter().copied())
        .find(|effort| *effort != default && efforts.contains(effort))
        .unwrap_or(default)
        .to_owned();
    let id = model["id"].as_str().unwrap_or_default().to_owned();
    println!(
        "model/list: {} models; default {id}, its level {default}, levels {efforts:?}; the probe uses {id} at {effort}",
        list.len()
    );
    (id, effort)
}

/// The rows of Codex's own log (`<home>/logs_2.sqlite`) written since
/// `since` whose text holds every one of `needles`, in order, with their time.
pub(crate) fn log_rows(home: &Path, since: i128, needles: &[&str]) -> Vec<(i128, String)> {
    let Ok(log) = Connection::open_with_flags(
        home.join("logs_2.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let seconds = i64::try_from(since / 1_000_000_000).unwrap_or_default();
    let Ok(mut query) = log.prepare(
        "SELECT ts, ts_nanos, feedback_log_body FROM logs
         WHERE ts >= ?1 AND feedback_log_body LIKE ?2
         ORDER BY ts, ts_nanos, id",
    ) else {
        return Vec::new();
    };
    let first = format!("%{}%", needles.first().copied().unwrap_or_default());
    let rows = query.query_map(rusqlite::params![seconds, first], |row| {
        let ts: i64 = row.get(0)?;
        let nanos: i64 = row.get(1)?;
        let body: Option<String> = row.get(2)?;
        Ok((
            i128::from(ts) * 1_000_000_000 + i128::from(nanos),
            body.unwrap_or_default(),
        ))
    });
    rows.map(|rows| {
        rows.flatten()
            .filter(|(at, body)| *at >= since && needles.iter().all(|needle| body.contains(needle)))
            .collect()
    })
    .unwrap_or_default()
}

/// `log_rows`, waiting up to 15 seconds for at least one: Codex writes its
/// log in the background.
async fn awaited_rows(home: &Path, since: i128, needles: &[&str]) -> Vec<(i128, String)> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let rows = log_rows(home, since, needles);
        if !rows.is_empty() || Instant::now() >= deadline {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The value of `key=` in a log row: `model=gpt-x` gives `gpt-x`.
fn field<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let at = body.rfind(&format!("{key}="))? + key.len() + 1;
    let rest = &body[at..];
    let end = rest
        .find(|character: char| character.is_whitespace() || character == '}')
        .unwrap_or(rest.len());
    Some(rest[..end].trim_matches('"'))
}

/// The non-incremental requests of `thread` since `since`, by reason.
fn non_incremental(home: &Path, since: i128, thread: &str) -> Vec<String> {
    log_rows(home, since, &[thread, "non-incremental request"])
        .iter()
        .filter_map(|(_, body)| field(body, "reason").map(str::to_owned))
        .collect()
}

/// A folder for a bot, the root of its repository, holding two skills of
/// its own in `.agents/skills`: `contract-off` and `contract-on`.
fn bot_folder(scratch: &Path) -> (PathBuf, PathBuf) {
    let folder = scratch.join("bot");
    std::fs::create_dir_all(folder.join(".git")).unwrap();
    for name in ["contract-off", "contract-on"] {
        let skill = folder.join(".agents").join("skills").join(name);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: A probe skill of Crow Bot's contract test, never to be used.\n---\n\nDo nothing.\n"
            ),
        )
        .unwrap();
    }
    let off = std::fs::canonicalize(folder.join(".agents/skills/contract-off/SKILL.md")).unwrap();
    (std::fs::canonicalize(&folder).unwrap(), off)
}

/// Whether `skills/list` lists each probe skill of `folder` as enabled.
async fn listed_skills(codex: &mut AppServer, folder: &Path) -> String {
    let answer = codex
        .request(
            "skills/list",
            json!({ "cwds": [folder], "forceReload": true }),
        )
        .await;
    let Ok(answer) = answer else {
        return format!("refused: {}", answer.unwrap_err());
    };
    let mut said = Vec::new();
    for entry in answer["data"].as_array().into_iter().flatten() {
        for skill in entry["skills"].as_array().into_iter().flatten() {
            let name = skill["name"].as_str().unwrap_or_default();
            if name.starts_with("contract-") {
                said.push(format!("{name} enabled={}", skill["enabled"]));
            }
        }
        for error in entry["errors"].as_array().into_iter().flatten() {
            said.push(format!("error {error}"));
        }
    }
    said.join(", ")
}

/// A model provider on this computer that answers every Responses request
/// with "ok" and keeps what Codex sent: the instructions, the developer
/// messages, the skills, the model, and the level a thread's request
/// carries, read with no prompt to a real provider.
struct MockModel {
    base_url: String,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

/// The id the probe gives the mock provider in Codex's config.
const MOCK_PROVIDER: &str = "crowbot_contract_mock";

impl MockModel {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let kept = Arc::clone(&kept);
                tokio::spawn(async move {
                    let _ = serve(stream, kept).await;
                });
            }
        });
        Self { base_url, requests }
    }

    /// The `-c` value that declares the provider to Codex.
    fn provider_config(&self) -> String {
        format!(
            "model_providers.{MOCK_PROVIDER}={{ name = \"Crow Bot contract mock\", base_url = \"{}\", wire_api = \"responses\", request_max_retries = 0, stream_max_retries = 0 }}",
            self.base_url
        )
    }

    /// The bodies of the Responses requests received so far.
    fn responses(&self) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.ends_with("/responses"))
            .map(|(_, body)| body.clone())
            .collect()
    }
}

/// Reads one HTTP request (a body by length or in chunks), keeps it, and
/// answers a Responses request with a stream of one message.
async fn serve(
    stream: tokio::net::TcpStream,
    kept: Arc<Mutex<Vec<(String, Value)>>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).await?;
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    let mut length = 0;
    let mut chunked = false;
    let mut encoded = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).await? == 0 || header == "\r\n" {
            break;
        }
        let (name, value) = header.split_once(':').unwrap_or_default();
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse().unwrap_or_default(),
            "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
            "content-encoding" => encoded = Some(value.to_owned()),
            _ => {}
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size).await?;
            let size = usize::from_str_radix(size.trim(), 16).unwrap_or_default();
            let mut chunk = vec![0; size + 2];
            reader.read_exact(&mut chunk).await?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    } else {
        body.resize(length, 0);
        reader.read_exact(&mut body).await?;
    }
    let body = match encoded {
        Some(encoding) => json!({ "unread": format!("a body encoded as {encoding}") }),
        None => serde_json::from_slice(&body).unwrap_or(Value::Null),
    };
    let responds = path.ends_with("/responses");
    kept.lock().unwrap().push((path, body));
    let mut stream = reader.into_inner();
    if !responds {
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .await?;
        return stream.shutdown().await;
    }
    let mut events = String::new();
    for event in [
        json!({ "type": "response.created", "response": { "id": "resp-mock" } }),
        json!({
            "type": "response.output_item.done",
            "item": {
                "type": "message",
                "role": "assistant",
                "id": "msg-mock",
                "content": [{ "type": "output_text", "text": "ok" }],
            },
        }),
        json!({
            "type": "response.completed",
            "response": {
                "id": "resp-mock",
                "usage": {
                    "input_tokens": 0,
                    "input_tokens_details": null,
                    "output_tokens": 0,
                    "output_tokens_details": null,
                    "total_tokens": 0,
                },
            },
        }),
    ] {
        events.push_str(&format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap_or_default()
        ));
    }
    stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n{events}"
            )
            .as_bytes(),
        )
        .await?;
    stream.shutdown().await
}

/// The text of each developer message of the request, in order.
fn developer_messages(request: &Value) -> Vec<String> {
    request["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["role"] == "developer")
        .map(|item| {
            item["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect()
}

/// What one turn showed.
#[derive(Debug, Default)]
struct Turn {
    id: String,
    status: String,
    error: Option<String>,
    text: String,
    /// The order of the server requests that came during the turn.
    requests: Vec<String>,
    /// When `turn/start` was sent, on the log's clock.
    sent_at: i128,
}

/// Starts a turn with `text` and reads its events until `turn/completed`.
/// It answers a dynamic tool call with `tool_output`, declines every
/// approval request, grants no permission, and refuses everything else.
async fn run_turn(
    codex: &mut AppServer,
    thread: &str,
    text: &str,
    effort: &str,
    tool_output: &str,
) -> Turn {
    let sent_at = wall_nanos();
    let started = codex
        .request(
            "turn/start",
            with_asks_first(json!({
                "threadId": thread,
                "input": [{ "type": "text", "text": text }],
                "effort": effort,
            })),
        )
        .await;
    let mut turn = Turn {
        sent_at,
        ..Turn::default()
    };
    match started {
        Ok(answer) => turn.id = answer["turn"]["id"].as_str().unwrap_or_default().to_owned(),
        Err(error) => {
            turn.status = "refused".to_owned();
            turn.error = Some(error.to_string());
            return turn;
        }
    }
    let deadline = Instant::now() + PATIENCE;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(message) = codex.next(left).await else {
            turn.status = "no end within three minutes".to_owned();
            return turn;
        };
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = &message["params"];
        if params["threadId"].as_str().is_some_and(|id| id != thread) {
            continue;
        }
        if let Some(id) = message.get("id") {
            let id = id.clone();
            turn.requests.push(method.clone());
            match method.as_str() {
                "item/tool/call" => {
                    println!("  item/tool/call: {params}");
                    codex
                        .respond(
                            &id,
                            json!({
                                "contentItems": [{ "type": "inputText", "text": tool_output }],
                                "success": true,
                            }),
                        )
                        .await;
                }
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    println!("  {method}: {params}");
                    codex.respond(&id, json!({ "decision": "decline" })).await;
                }
                "item/permissions/requestApproval" => {
                    println!("  {method}: {params}");
                    codex
                        .respond(&id, json!({ "permissions": {}, "scope": "turn" }))
                        .await;
                }
                _ => {
                    println!("  {method} refused: {params}");
                    codex.respond_error(&id, "not offered by the probe").await;
                }
            }
            continue;
        }
        match method.as_str() {
            "item/agentMessage/delta" => {
                turn.text
                    .push_str(params["delta"].as_str().unwrap_or_default());
            }
            "turn/completed" => {
                let ended = &params["turn"];
                turn.status = ended["status"].as_str().unwrap_or_default().to_owned();
                if !ended["error"].is_null() {
                    turn.error = Some(ended["error"].to_string());
                }
                return turn;
            }
            _ => {}
        }
    }
}

/// Where a turn's time goes before its first model request, in
/// milliseconds, from Codex's log.
#[derive(Debug, Clone, Copy)]
struct Waits {
    /// From the moment `turn/start` was sent to the turn's first request.
    request: i128,
    /// From the same moment to the turn's first step, which waits for the
    /// thread's startup prewarm when it has not ended.
    prewarm: Option<i128>,
    /// The first `world_state.build` of the turn: from its row to the
    /// turn's next row.
    world_state: Option<i128>,
}

async fn request_wait(home: &Path, turn: &Turn) -> Option<Waits> {
    if turn.id.is_empty() {
        return None;
    }
    let request = awaited_rows(
        home,
        turn.sent_at,
        &[
            &turn.id,
            "stream_responses_websocket",
            "websocket.warmup=false",
        ],
    )
    .await
    .first()?
    .0;
    let rows = log_rows(home, turn.sent_at, &[&turn.id]);
    let millis = |from: i128, to: i128| (to - from) / 1_000_000;
    let step = rows
        .iter()
        .find(|(_, body)| body.contains("step_context.capture"))
        .map(|(at, _)| millis(turn.sent_at, *at));
    let world_state = rows
        .iter()
        .position(|(at, body)| *at <= request && body.contains("world_state.build: building"))
        .and_then(|index| {
            let (start, _) = rows[index];
            rows[index + 1..]
                .iter()
                .find(|(at, _)| *at > start)
                .map(|(at, _)| millis(start, *at))
        });
    Some(Waits {
        request: millis(turn.sent_at, request),
        prewarm: step,
        world_state,
    })
}

/// The medians of `waits`, each with its values.
fn summary(waits: &[Waits]) -> String {
    let request: Vec<i128> = waits.iter().map(|wait| wait.request).collect();
    let prewarm: Vec<i128> = waits.iter().filter_map(|wait| wait.prewarm).collect();
    let world_state: Vec<i128> = waits.iter().filter_map(|wait| wait.world_state).collect();
    format!(
        "to the request {:?} ms of {request:?}; to the first step {:?} ms of {prewarm:?}; world state {:?} ms of {world_state:?}",
        median(request.clone()),
        median(prewarm.clone()),
        median(world_state.clone())
    )
}

fn median(mut values: Vec<i128>) -> Option<i128> {
    values.sort_unstable();
    let count = values.len();
    match count {
        0 => None,
        _ if count % 2 == 1 => Some(values[count / 2]),
        _ => Some((values[count / 2 - 1] + values[count / 2]) / 2),
    }
}

/// Prints how a step's turn ended, marking it failed when it did not
/// complete, and says whether it did.
fn report(step: &str, turn: &Turn) -> bool {
    let completed = turn.status == "completed";
    if completed {
        println!("{step}: turn {} completed", turn.id);
    } else {
        println!(
            "{step}: FAILED, turn {} ended {}: {}",
            turn.id,
            turn.status,
            turn.error.as_deref().unwrap_or("no error")
        );
    }
    completed
}

async fn start_thread(codex: &mut AppServer, params: Value) -> Result<Value, Value> {
    codex.request("thread/start", with_asks_first(params)).await
}

fn thread_id(started: &Value) -> String {
    started["thread"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The thread id of the oldest ChatGPT session the data folder's database
/// stores, which `codex-acp` gave as its ACP session id.
fn stored_thread(data: &Path) -> Option<String> {
    let database = Connection::open_with_flags(
        data.join("crowbot.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    database
        .query_row(
            "SELECT session_id FROM provider_sessions WHERE provider = 'codex'
             ORDER BY rowid LIMIT 1",
            [],
            |row| row.get(0),
        )
        .ok()
}

/// US-001: A1, A4, A6, A9, and the refusals, with no prompt to a real
/// provider. A1 and A6 run one turn each against `MockModel`, which reads
/// the request Codex builds; A4 reads the startup prewarm of a thread on
/// the user's ChatGPT sign-in, which opens a connection and sends no prompt.
#[tokio::test]
#[ignore = "starts the user's pinned Codex with the daemon's Codex home; sends no prompt"]
async fn codex_contract_without_a_prompt() {
    let Some(data) = data_folder() else {
        return;
    };
    let program = codex_program(&data);
    let home = data.join("providers").join("codex").join("home");
    let scratch = Scratch::new("codex-contract");
    let mut codex = AppServer::start("probe", &program, &home, &[], &scratch);
    let started = codex.initialize().await;
    println!(
        "{} app-server: initialize answered {started}",
        program.display()
    );
    account(&mut codex).await;
    let (model, effort) = model_and_effort(&mut codex).await;
    let (folder, off) = bot_folder(&scratch);

    // A4: a thread started with the bot's model and level. Its startup
    // prewarm runs with them, and no request of it is non-incremental for
    // a change of model or level. Without a turn, the prewarm's request is
    // the thread's only one.
    let since = wall_nanos();
    let answer = start_thread(
        &mut codex,
        json!({ "cwd": folder, "model": model, "config": { "model_reasoning_effort": effort } }),
    )
    .await
    .unwrap_or_else(|error| panic!("thread/start refused: {error}"));
    let control = thread_id(&answer);
    println!(
        "A4: thread/start {control} echoed model {}, reasoningEffort {}, approvalPolicy {}, approvalsReviewer {}, sandbox {}, instructionSources {}",
        answer["model"],
        answer["reasoningEffort"],
        answer["approvalPolicy"],
        answer["approvalsReviewer"],
        answer["sandbox"],
        answer["instructionSources"]
    );
    let prewarm = awaited_rows(&home, since, &[&control, "websocket.warmup=true"]).await;
    let models: Vec<&str> = prewarm
        .iter()
        .filter_map(|(_, body)| field(body, "model"))
        .collect();
    println!(
        "A4: the prewarm's request ran with model {:?}; the thread's non-incremental requests: {:?}",
        models.first(),
        non_incremental(&home, since, &control)
    );
    let trusted = std::fs::read_to_string(home.join("config.toml"))
        .map(|config| config.contains("trust_level"))
        .unwrap_or_default();
    println!("thread/start with sandbox read-only left a trust_level in config.toml: {trusted}");

    // A1 and A6, on a Codex whose model provider is `MockModel`.
    let mock = MockModel::start().await;
    let provider = mock.provider_config();
    let current = format!("model_provider=\"{MOCK_PROVIDER}\"");
    let mut local = AppServer::start(
        "mock",
        &program,
        &home,
        &["-c", &provider, "-c", &current],
        &scratch,
    );
    local.initialize().await;
    println!(
        "A1: skills/list for the bot's folder before any thread: {}",
        listed_skills(&mut local, &folder).await
    );
    // The skills the home's own config turns off, by name: a thread's entry
    // must add to them, not replace them. A request lists each skill as
    // `- <name>: <description> (file: r<n>/...)` under a table of roots, not
    // by its path.
    let home_paths: Vec<String> = std::fs::read_to_string(home.join("config.toml"))
        .ok()
        .and_then(|config| config.parse::<toml::Table>().ok())
        .and_then(|config| config.get("skills")?.get("config")?.as_array().cloned())
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.get("path")?.as_str()?.to_owned()))
        .filter(|path| Path::new(path).is_file())
        .collect();
    let home_skills: Vec<String> = home_paths
        .iter()
        .filter_map(|path| {
            let folder = Path::new(&path).parent()?.file_name()?;
            Some(folder.to_string_lossy().into_owned())
        })
        .collect();
    let entry = json!([{ "path": off, "enabled": false }]);
    let developer = "Crow Bot's instruction: the codeword is CROWQUOTE.";
    let variants = [
        ("control, no skills entry", json!({})),
        (
            "dotted key `skills.config`",
            json!({ "skills.config": entry }),
        ),
        (
            "nested table `skills: { config }`",
            json!({ "skills": { "config": entry } }),
        ),
        // Codex may sync its plugins while the probe runs; a control after
        // the others tells a thread's entry from that sync.
        ("control again, after the others", json!({})),
        // One skill the home turns off, turned on by the thread: listed, a
        // thread's entry wins over the home's; absent while the empty home
        // below lists it, the home's entry wins and a thread cannot undo it.
        (
            "entry turning on a skill the home turns off",
            json!({ "skills.config": home_paths.first().map(|path| json!([
                { "path": path, "enabled": true },
            ])).unwrap_or_else(|| json!([])) }),
        ),
    ];
    for (name, extra) in variants {
        let mut config = json!({ "model_reasoning_effort": effort });
        if let (Value::Object(config), Value::Object(extra)) = (&mut config, extra) {
            config.extend(extra);
        }
        let started = start_thread(
            &mut local,
            json!({
                "cwd": folder,
                "model": model,
                "modelProvider": MOCK_PROVIDER,
                // Kept off the disk: the home's sessions stay the user's.
                "ephemeral": true,
                "config": config,
                "developerInstructions": developer,
            }),
        )
        .await;
        let id = match started {
            Ok(started) => thread_id(&started),
            Err(error) => {
                println!("A1 {name}: thread/start refused: {error}");
                continue;
            }
        };
        // The criterion's check: `skills/list` once the thread's entry is in
        // place. It reads the folder's config, not a thread's, so the request
        // below is what shows whether the thread turned the skill off.
        println!(
            "A1 {name}: skills/list for the bot's folder after thread/start: {}",
            listed_skills(&mut local, &folder).await
        );
        let before = mock.responses().len();
        let turn = run_turn(&mut local, &id, "contract probe", &effort, "").await;
        report(&format!("A1 {name}"), &turn);
        let Some(request) = mock.responses().into_iter().nth(before) else {
            println!("A1 {name}: the mock received no request");
            continue;
        };
        if let Some(dump) = std::env::var_os(DUMP) {
            let file = PathBuf::from(dump).join(format!("{}.json", name.replace(' ', "-")));
            std::fs::write(&file, serde_json::to_vec_pretty(&request).unwrap()).unwrap();
            println!("A1 {name}: request written to {}", file.display());
        }
        let text = developer_messages(&request).join("\n");
        let listed = |name: &str| text.contains(&format!("\n- {name}:"));
        let home_listed = home_skills.iter().filter(|name| listed(name)).count();
        let roots: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("- `r")?.split_once("` = `"))
            .map(|(_, root)| root.trim_end_matches('`'))
            .collect();
        println!(
            "A1 {name}: the request lists contract-off {}, contract-on {}, and {home_listed} of the {} skills the home's config turns off; its skill roots: {roots:?}",
            listed("contract-off"),
            listed("contract-on"),
            home_skills.len()
        );
        println!(
            "A4 {name}: the request's model {}, reasoning {}",
            request["model"], request["reasoning"]
        );
        let instructions = request["instructions"].as_str().unwrap_or_default();
        let messages = developer_messages(&request);
        let base = messages.first().map(String::as_str).unwrap_or_default();
        println!(
            "A6 {name}: `instructions` holds {} characters; {} developer messages, the first starting {:?} ({} characters); the bot's text in message {:?}; recommended plugins listed: {}",
            instructions.chars().count(),
            messages.len(),
            base.chars().take(80).collect::<String>(),
            base.chars().count(),
            messages.iter().position(|text| text.contains("CROWQUOTE")),
            messages
                .iter()
                .any(|text| text.contains("<recommended_plugins>"))
        );
    }
    local.stop().await;

    // The same request from a Codex whose home is empty: it lists the skills
    // the daemon's home turns off when Codex reads their roots, which tells
    // an entry that turns a skill off from a root Codex never read.
    let bare = scratch.join("bare-home");
    std::fs::create_dir_all(&bare).unwrap();
    let mut empty = AppServer::start(
        "bare",
        &program,
        &bare,
        &["-c", &provider, "-c", &current],
        &scratch,
    );
    empty.initialize().await;
    let started = start_thread(
        &mut empty,
        json!({
            "cwd": folder,
            "model": model,
            "modelProvider": MOCK_PROVIDER,
            "ephemeral": true,
            "config": { "model_reasoning_effort": effort },
        }),
    )
    .await;
    match started {
        Ok(started) => {
            let before = mock.responses().len();
            let turn = run_turn(
                &mut empty,
                &thread_id(&started),
                "contract probe",
                &effort,
                "",
            )
            .await;
            report("A1 empty home", &turn);
            let text = mock
                .responses()
                .into_iter()
                .nth(before)
                .map(|request| developer_messages(&request).join("\n"))
                .unwrap_or_default();
            let listed = home_skills
                .iter()
                .filter(|name| text.contains(&format!("\n- {name}:")))
                .count();
            println!(
                "A1 empty home: the request lists {listed} of the {} skills the daemon's home turns off",
                home_skills.len()
            );
        }
        Err(error) => println!("A1 empty home: thread/start refused: {error}"),
    }
    empty.stop().await;

    // A9: a thread id that codex-acp stored resumes on the native host.
    match stored_thread(&data) {
        Some(stored) => {
            let resumed = codex
                .request(
                    "thread/resume",
                    with_asks_first(json!({ "threadId": stored, "excludeTurns": true })),
                )
                .await;
            match resumed {
                Ok(answer) => {
                    println!(
                        "A9: thread/resume of stored {stored}: resumed as {}, model {}, reasoningEffort {}, approvalPolicy {}, sandbox {}",
                        answer["thread"]["id"],
                        answer["model"],
                        answer["reasoningEffort"],
                        answer["approvalPolicy"],
                        answer["sandbox"]
                    );
                    let gone = codex
                        .request("thread/unsubscribe", json!({ "threadId": stored }))
                        .await;
                    println!("A9: thread/unsubscribe: {gone:?}");
                }
                Err(error) => println!("A9: thread/resume of stored {stored} refused: {error}"),
            }
        }
        None => println!("A9: not observed: the database stores no ChatGPT session"),
    }

    // The refusals the host reads: a resume of a thread that never had a
    // turn, of an unknown thread, and a `thread/start` Codex refuses.
    let gone = codex
        .request("thread/unsubscribe", json!({ "threadId": control }))
        .await;
    println!("refusal: thread/unsubscribe of the A4 thread: {gone:?}");
    let resumed = codex
        .request(
            "thread/resume",
            with_asks_first(json!({ "threadId": control })),
        )
        .await;
    println!("refusal: thread/resume of a thread that never had a turn: {resumed:?}");
    let unknown = "019a0000-0000-7000-8000-000000000000";
    let resumed = codex
        .request(
            "thread/resume",
            with_asks_first(json!({ "threadId": unknown })),
        )
        .await;
    println!("refusal: thread/resume of an unknown thread {unknown}: {resumed:?}");
    let answer = start_thread(
        &mut codex,
        json!({ "cwd": folder, "model": "crowbot-no-such-model" }),
    )
    .await;
    match answer {
        Ok(answer) => {
            let id = thread_id(&answer);
            println!(
                "refusal: thread/start with an unknown model was accepted: thread {id}, model {}",
                answer["model"]
            );
            codex
                .request("thread/unsubscribe", json!({ "threadId": id }))
                .await
                .ok();
        }
        Err(error) => println!("refusal: thread/start with an unknown model: {error}"),
    }
    let answer = start_thread(
        &mut codex,
        json!({ "cwd": folder, "model": model, "permissions": "read-only" }),
    )
    .await;
    match answer {
        Ok(answer) => println!(
            "refusal: thread/start with both sandbox and permissions was accepted: thread {}",
            answer["thread"]["id"]
        ),
        Err(error) => println!("refusal: thread/start with both sandbox and permissions: {error}"),
    }
    codex.stop().await;
}

/// The features of `ACCOUNT_FEATURES` that `experimentalFeature/list`
/// names, with their stage and state.
async fn account_features(codex: &mut AppServer) -> Vec<String> {
    let mut named = Vec::new();
    let mut cursor = Value::Null;
    loop {
        let page = codex
            .request("experimentalFeature/list", json!({ "cursor": cursor }))
            .await
            .unwrap_or_else(|error| panic!("experimentalFeature/list refused: {error}"));
        for feature in page["data"].as_array().into_iter().flatten() {
            let name = feature["name"].as_str().unwrap_or_default();
            if ACCOUNT_FEATURES.contains(&name) {
                println!(
                    "A5: feature {name}: stage {}, enabled {}, defaultEnabled {}",
                    feature["stage"], feature["enabled"], feature["defaultEnabled"]
                );
                named.push(name.to_owned());
            }
        }
        cursor = page["nextCursor"].clone();
        if cursor.is_null() {
            return named;
        }
    }
}

/// US-002: A2, A5, A6, and the waits, with 14 short prompts.
#[tokio::test]
#[ignore = "sends prompts on the user's own ChatGPT sign-in when CROWBOT_CONTRACT_PROMPTS is set"]
async fn codex_contract_with_prompts() {
    let Some(data) = data_folder() else {
        return;
    };
    let program = codex_program(&data);
    let home = data.join("providers").join("codex").join("home");
    let scratch = Scratch::new("codex-prompts");
    let mut on = AppServer::start("features-on", &program, &home, &[], &scratch);
    on.initialize().await;
    let features = account_features(&mut on).await;
    let missing: Vec<&str> = ACCOUNT_FEATURES
        .into_iter()
        .filter(|name| !features.iter().any(|named| named == name))
        .collect();
    println!("A5: features the pinned Codex names: {features:?}; not named: {missing:?}");
    let mut disable = Vec::new();
    for name in &features {
        disable.extend(["--disable", name.as_str()]);
    }
    let mut off = AppServer::start("features-off", &program, &home, &disable, &scratch);
    off.initialize().await;
    let off_features = account_features(&mut off).await;
    println!("A5: a Codex started with {disable:?} lists {off_features:?} (states above)");

    if std::env::var_os(PROMPTS).is_none() {
        println!(
            "skipped: the prompt steps need {PROMPTS} set; they spend the user's ChatGPT subscription"
        );
        on.stop().await;
        off.stop().await;
        return;
    }
    let (model, effort) = model_and_effort(&mut on).await;
    let (folder, _) = bot_folder(&scratch);
    let thread_params = |extra: Value| {
        let mut params = json!({
            "cwd": folder,
            "model": model,
            "config": { "model_reasoning_effort": effort },
        });
        if let (Value::Object(params), Value::Object(extra)) = (&mut params, extra) {
            params.extend(extra);
        }
        params
    };
    let mut threads = Vec::new();
    let mut first_waits = Vec::new();
    let mut later_waits = Vec::new();

    // A2: a dynamic tool under the read-only sandbox and on-request policy.
    let since = wall_nanos();
    let tool = json!([{
        "type": "function",
        "name": "crowbot_probe",
        "description": "Returns the word the user asks for. Call it when the user asks you to.",
        "inputSchema": {
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"],
            "additionalProperties": false,
        },
    }]);
    match start_thread(&mut on, thread_params(json!({ "dynamicTools": tool }))).await {
        Ok(started) => {
            let id = thread_id(&started);
            let turn = run_turn(
                &mut on,
                &id,
                "Call the tool crowbot_probe with the text \"caw\", then reply with exactly what it returned.",
                &effort,
                "crow-4217",
            )
            .await;
            if report("A2", &turn) {
                let call = turn
                    .requests
                    .iter()
                    .position(|method| method == "item/tool/call");
                let approvals_before = turn
                    .requests
                    .iter()
                    .take(call.unwrap_or(turn.requests.len()))
                    .filter(|method| method.contains("Approval"))
                    .count();
                println!(
                    "A2: item/tool/call came: {}; approval requests before it: {approvals_before}; server requests in order: {:?}; answer: {:?}",
                    call.is_some(),
                    turn.requests,
                    turn.text
                );
            }
            first_waits.extend(request_wait(&home, &turn).await);
            threads.push((id, since));
        }
        Err(error) => println!("A2: FAILED, thread/start with dynamicTools refused: {error}"),
    }

    // A5: five first turns with the account's features on and five off,
    // interleaved, each on a new thread.
    let mut waits_on = Vec::new();
    let mut waits_off = Vec::new();
    for round in 0..5 {
        for (label, features_on) in [("on", true), ("off", false)] {
            let codex = if features_on { &mut on } else { &mut off };
            let since = wall_nanos();
            let started = match start_thread(codex, thread_params(json!({}))).await {
                Ok(started) => started,
                Err(error) => {
                    println!("A5 {label} #{round}: FAILED, thread/start refused: {error}");
                    continue;
                }
            };
            let id = thread_id(&started);
            let turn = run_turn(codex, &id, SHORT_PROMPT, &effort, "").await;
            if report(&format!("A5 {label} #{round}"), &turn) {
                let wait = request_wait(&home, &turn).await;
                println!("A5 {label} #{round}: first-turn {wait:?}");
                if let Some(wait) = wait {
                    if features_on {
                        waits_on.push(wait);
                    } else {
                        waits_off.push(wait);
                    }
                    first_waits.push(wait);
                }
            }
            codex
                .request("thread/unsubscribe", json!({ "threadId": id }))
                .await
                .ok();
            threads.push((id, since));
        }
    }
    println!(
        "A5: first turns with {features:?} on: {}",
        summary(&waits_on)
    );
    println!("A5: first turns with them off: {}", summary(&waits_off));

    // A6: developer instructions keep Codex's base instructions; two later
    // turns on the same thread give the later-turn wait.
    let since = wall_nanos();
    let developer = "Crow Bot's instruction: when asked for the codeword, it is CROWQUOTE.";
    match start_thread(
        &mut on,
        thread_params(json!({ "developerInstructions": developer })),
    )
    .await
    {
        Ok(started) => {
            let id = thread_id(&started);
            println!("A6: thread {id}, rollout {}", started["thread"]["path"]);
            let turn = run_turn(
                &mut on,
                &id,
                "Quote, word for word, the first sentence of your base instructions (the ones before any developer message), then give the codeword from your developer instructions. Use no tool.",
                &effort,
                "",
            )
            .await;
            if report("A6", &turn) {
                println!("A6: answer: {:?}", turn.text);
            }
            first_waits.extend(request_wait(&home, &turn).await);
            if let Some(path) = started["thread"]["path"].as_str() {
                let rollout = std::fs::read_to_string(path).unwrap_or_default();
                let base = rollout.lines().find_map(|line| {
                    let line: Value = serde_json::from_str(line).ok()?;
                    let payload = &line["payload"];
                    (line["type"] == "session_meta").then(|| payload["base_instructions"].clone())
                });
                let text = base
                    .as_ref()
                    .map(|base| base["text"].as_str().or(base.as_str()).unwrap_or_default())
                    .unwrap_or_default();
                println!(
                    "A6: the rollout's base instructions start {:?} ({} characters); it holds the developer text: {}",
                    text.chars().take(120).collect::<String>(),
                    text.chars().count(),
                    rollout.contains("CROWQUOTE")
                );
            }
            for round in 0..2 {
                let turn = run_turn(&mut on, &id, SHORT_PROMPT, &effort, "").await;
                if report(&format!("later #{round}"), &turn) {
                    later_waits.extend(request_wait(&home, &turn).await);
                }
            }
            threads.push((id, since));
        }
        Err(error) => println!("A6: FAILED, thread/start refused: {error}"),
    }

    // A4 with turns: the reasons of every non-incremental request of these
    // threads, and the waits of first and later turns.
    let mut reasons: Vec<String> = Vec::new();
    for (id, since) in &threads {
        reasons.extend(non_incremental(&home, *since, id));
    }
    let count = |reason: &str| reasons.iter().filter(|said| *said == reason).count();
    println!(
        "A4: non-incremental requests of {} threads: model_changed {}, reasoning_changed {}, all reasons {reasons:?}",
        threads.len(),
        count("model_changed"),
        count("reasoning_changed")
    );
    println!("waits: first turns: {}", summary(&first_waits));
    println!("waits: later turns: {}", summary(&later_waits));
    on.stop().await;
    off.stop().await;
}

/// The arguments with which the daemon starts a host (`DISABLED_FEATURES`
/// in `src/provider/codex.rs`, which `codex_native.rs` checks in the
/// journal of the fake server): each account feature turned off.
fn host_disable_args() -> Vec<&'static str> {
    ACCOUNT_FEATURES
        .iter()
        .flat_map(|feature| ["--disable", feature])
        .collect()
}

/// US-016 of the provider hosts PRD: a Codex started as a host starts no
/// `codex_apps` or `plugin-runtime` server when a thread starts, and a
/// feature name the pinned Codex does not know fails its start with Codex's
/// own error. No turn runs: only the thread's startup prewarm reaches the
/// provider, as in `codex_contract_without_a_prompt`.
#[tokio::test]
#[ignore = "starts the user's pinned Codex with the daemon's Codex home; sends no prompt"]
async fn codex_host_features_off() {
    let Some(data) = data_folder() else {
        return;
    };
    let program = codex_program(&data);
    let home = data.join("providers").join("codex").join("home");
    let scratch = Scratch::new("codex-features");
    let disable = host_disable_args();
    let mut host = AppServer::start("host", &program, &home, &disable, &scratch);
    host.initialize().await;
    let since = wall_nanos();
    let (folder, _) = bot_folder(&scratch);
    let answer = start_thread(&mut host, json!({ "cwd": folder }))
        .await
        .unwrap_or_else(|error| panic!("thread/start refused: {error}"));
    let thread = thread_id(&answer);
    // The thread's servers start while it opens; its log rows come in the
    // background, so the probe waits for the thread's rows and some more.
    assert!(
        !awaited_rows(&home, since, &[&thread]).await.is_empty(),
        "Codex logged nothing of thread {thread}"
    );
    tokio::time::sleep(Duration::from_secs(5)).await;
    let apps = log_rows(&home, since, &["server_name=codex_apps"]);
    let plugins = log_rows(&home, since, &["name: \"plugin-runtime\""]);
    let servers: std::collections::BTreeSet<String> =
        log_rows(&home, since, &["start_server_task{server_name="])
            .iter()
            .filter_map(|(_, body)| {
                let at = body.find("start_server_task{server_name=")? + 30;
                let rest = &body[at..];
                Some(rest[..rest.find('}')?].to_owned())
            })
            .collect();
    println!(
        "US-016: a host started with {disable:?} opened thread {thread}; its log names the servers {servers:?}, {} rows of codex_apps, {} of plugin-runtime",
        apps.len(),
        plugins.len()
    );
    host.stop().await;
    assert!(apps.is_empty(), "codex_apps started: {apps:?}");
    assert!(plugins.is_empty(), "plugin-runtime started: {plugins:?}");

    // A name Codex does not know: the start fails, with Codex's error.
    let mut refused = AppServer::start(
        "unknown-feature",
        &program,
        &home,
        &["--disable", "crowbot_no_such_feature"],
        &scratch,
    );
    let status = tokio::time::timeout(PATIENCE, refused.child.wait())
        .await
        .expect("Codex kept running with an unknown feature")
        .unwrap();
    let said = std::fs::read_to_string(scratch.join("unknown-feature.stderr")).unwrap();
    println!(
        "US-016: --disable crowbot_no_such_feature ended Codex with {status}: {}",
        said.trim()
    );
    assert!(!status.success());
    assert!(
        said.contains("Unknown feature flag: crowbot_no_such_feature"),
        "{said}"
    );
}

/// The `world_state.build` rows of `thread` written since `from`, each with
/// the time from it to the thread's next row, in milliseconds.
fn world_states(home: &Path, from: i128, thread: &str) -> Vec<i128> {
    let rows = log_rows(home, from, &[thread]);
    rows.iter()
        .enumerate()
        .filter(|(_, (_, body))| body.contains("world_state.build: building"))
        .filter_map(|(index, (at, _))| {
            rows[index + 1..]
                .iter()
                .find(|(next, _)| next > at)
                .map(|(next, _)| (next - at) / 1_000_000)
        })
        .collect()
}

/// A developer item of the kind the daemon would inject ahead of the first
/// message: the frozen sections of the system prompt.
fn injected_item() -> Value {
    json!({
        "type": "message",
        "role": "developer",
        "content": [{ "type": "input_text", "text": "Crow Bot probe: the core memory and the skills index of the bot." }],
    })
}

/// A10 of the provider hosts PRD, rerun at each pin bump: whether
/// `thread/inject_items` sent before a thread's first turn moves the
/// first `world_state.build` out of that turn (under 50 ms after it), with the daemon's Codex home
/// (the user's sign-in), started with `--disable` as a host is. The model
/// provider is `MockModel`, so no prompt reaches OpenAI. Five threads
/// that only start, alternated with five that get one injected item first;
/// each turn is sent 5 seconds after `thread/start`, past the startup
/// prewarm. Then one thread kept on disk gets an item and no turn, and a
/// second Codex process is asked to resume it.
#[tokio::test]
#[ignore = "starts the user's pinned Codex with the daemon's Codex home; its turns go to a local mock, no prompt reaches the provider"]
async fn codex_inject_ahead_of_the_first_turn() {
    let Some(data) = data_folder() else {
        return;
    };
    let program = codex_program(&data);
    let home = data.join("providers").join("codex").join("home");
    let scratch = Scratch::new("codex-inject");
    let mock = MockModel::start().await;
    let provider = mock.provider_config();
    let current = format!("model_provider=\"{MOCK_PROVIDER}\"");
    let mut args: Vec<&str> = host_disable_args();
    args.extend(["-c", provider.as_str(), "-c", current.as_str()]);
    let mut host = AppServer::start("inject", &program, &home, &args, &scratch);
    host.initialize().await;
    account(&mut host).await;
    let (model, effort) = model_and_effort(&mut host).await;
    let (folder, _) = bot_folder(&scratch);
    let thread_params = |ephemeral: bool| {
        json!({
            "cwd": folder,
            "model": model,
            "modelProvider": MOCK_PROVIDER,
            "ephemeral": ephemeral,
            "config": { "model_reasoning_effort": effort },
            "developerInstructions": "Crow Bot's instruction: answer briefly.",
        })
    };
    let mut plain_turns = Vec::new();
    let mut injected_turns = Vec::new();
    let mut injected_ahead = Vec::new();
    let mut seen_by_model = 0;
    for round in 0..5 {
        for inject in [false, true] {
            let thread = thread_id(
                &start_thread(&mut host, thread_params(true))
                    .await
                    .unwrap_or_else(|error| panic!("thread/start refused: {error}")),
            );
            if inject {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let clock = Instant::now();
                let answer = host
                    .request(
                        "thread/inject_items",
                        json!({ "threadId": thread, "items": [injected_item()] }),
                    )
                    .await;
                let took = i128::try_from(clock.elapsed().as_millis()).unwrap_or(i128::MAX);
                if let Err(error) = &answer {
                    panic!("thread/inject_items refused: {error}");
                }
                // Its log rows carry no thread id, so its answer times it.
                println!("round {round}: inject_items answered in {took} ms");
                injected_ahead.push(took);
            }
            tokio::time::sleep(Duration::from_secs(if inject { 3 } else { 5 })).await;
            let before = mock.responses().len();
            let clock = Instant::now();
            let turn = run_turn(&mut host, &thread, SHORT_PROMPT, &effort, "").await;
            let took = clock.elapsed().as_millis();
            if !report(&format!("round {round}, injected {inject}"), &turn) {
                continue;
            }
            awaited_rows(&home, turn.sent_at, &[&turn.id]).await;
            let built = world_states(&home, turn.sent_at, &thread);
            let first = built.first().copied();
            println!(
                "round {round}, injected {inject}: turn ended in {took} ms; its world_state.build {built:?} ms"
            );
            if inject {
                let requests = mock.responses();
                if requests[before..].iter().any(|request| {
                    developer_messages(request)
                        .iter()
                        .any(|text| text.contains("Crow Bot probe: the core memory"))
                }) {
                    seen_by_model += 1;
                }
                injected_turns.extend(first);
            } else {
                plain_turns.extend(first);
            }
        }
    }
    println!(
        "first world_state.build of the first turn: plain {:?} ms of {plain_turns:?}; after an inject {:?} ms of {injected_turns:?}; inject_items answered in {:?} ms of {injected_ahead:?}; the injected item reached the model in {seen_by_model} of 5 turns",
        median(plain_turns.clone()),
        median(injected_turns.clone()),
        median(injected_ahead.clone())
    );

    // A thread kept on disk with an injected item and no turn: can another
    // process resume it? The daemon stores a session only once a message
    // went to it, because Codex refused to resume a thread with no turn.
    let kept = thread_id(
        &start_thread(&mut host, thread_params(false))
            .await
            .unwrap_or_else(|error| panic!("thread/start refused: {error}")),
    );
    host.request(
        "thread/inject_items",
        json!({ "threadId": kept, "items": [injected_item()] }),
    )
    .await
    .unwrap_or_else(|error| panic!("thread/inject_items refused: {error}"));
    host.stop().await;
    let mut other = AppServer::start("resume", &program, &home, &args, &scratch);
    other.initialize().await;
    let resumed = other
        .request(
            "thread/resume",
            with_asks_first(json!({ "threadId": kept, "modelProvider": MOCK_PROVIDER })),
        )
        .await;
    match &resumed {
        Ok(answer) => println!(
            "thread/resume of {kept}, injected and never turned, in another process: resumed, {} turns",
            answer["thread"]["turns"].as_array().map_or(0, Vec::len)
        ),
        Err(error) => println!(
            "thread/resume of {kept}, injected and never turned, in another process: refused: {error}"
        ),
    }
    other.stop().await;
    assert!(!plain_turns.is_empty() && !injected_turns.is_empty());
    // A10: an item injected before the first turn builds the thread's
    // context then, and reaches the model's request.
    assert!(
        injected_turns.iter().all(|took| *took < 50),
        "a first world_state.build after an inject took {injected_turns:?} ms"
    );
    assert_eq!(
        seen_by_model,
        injected_turns.len(),
        "the injected item reached the model in {seen_by_model} of {} turns",
        injected_turns.len()
    );
}
