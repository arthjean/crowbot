//! A scripted `codex app-server` for the daemon's integration tests
//! (US-008 of `tasks/prd-crow-bot-provider-hosts.md`).
//!
//! It speaks Codex's own JSON-RPC over stdio, one message per line with no
//! `jsonrpc` field, as Codex 0.166.0 does, and holds many threads in one
//! process, as a host does. Run with `app-server --help`, it prints a help
//! and exits 0, as Codex does; any other first argument than `app-server`
//! makes it exit 2.
//!
//! The account is signed in when `CODEX_HOME` holds the file `signed-in`.
//! `account/login/start` reads how to behave from the file `sign-in-mode` of
//! the home: `fail` ends the sign-in as failed, `wait` never ends it, and
//! anything else writes `signed-in` and ends it well. A thread is kept in
//! the folder `fake-threads` of the home, so that another process resumes
//! it. When `FAKE_AGENT_RESUME` names a file, its text decides each
//! `thread/resume`: `refuse` answers "no rollout found", `crash` exits. When
//! the home holds the file `echo-policy`, `thread/start` and `thread/resume`
//! answer with the approval policy it holds instead of the one asked for. A
//! `turn/start` whose approval policy or sandbox differs from the thread's
//! applies them and sends `thread/settings/updated` with the new values
//! after its answer, as Codex 0.166.0 does.
//! `FAKE_AGENT_NO_MODELS` makes `model/list` list nothing. When the home
//! holds the file `unknown-features`, a `--disable` of a name it lists ends
//! the server at once with status 1 and `Error: Unknown feature flag:
//! <name>` on its standard error, as Codex 0.166.0 does.
//! `thread/inject_items` appends the text of each item to the thread's
//! history, which `config` and `injected` say; when the home holds the file
//! `refuse-inject`, it answers with an error whose message is that file's
//! text, and when it holds `inject-delay-ms`, it answers after that many
//! milliseconds.
//!
//! When `FAKE_AGENT_JOURNAL` names a file, every message the server reads is
//! a line of it: `<method> <params as JSON> <pid>` for a request or a
//! notification, and `answer <method> <result or error as JSON> <pid>` for
//! the daemon's answer to a request of the server. Its start is the line
//! `start <arguments as JSON> <pid>`, and the end of its input `end <pid>`.
//!
//! A turn reads what to do from the first word of the last text of its
//! input:
//!
//! - `say <text>`: an agent message whose text comes in one delta.
//! - `deltas <a>,<b>,...`: one agent message whose text comes in those deltas.
//! - `stream <count> <interval ms>`: `count` words, one per interval, until
//!   an interrupt.
//! - `run <command>`: a command execution item that asks first, then runs
//!   the command with `sh -c` in the thread's folder when accepted. Under
//!   the approval policy `untrusted` the request lists the decisions Codex
//!   0.166.0 lists there: `accept`, an amendment, and `cancel`.
//! - `ask <command>`: the same, without running it: says the decision.
//! - `later <ms> <command>`: waits that many milliseconds, then as `ask`.
//! - `edit <path> <content>`: a file change of the path under the thread's
//!   folder that asks first, then writes the content when accepted.
//! - `askfile <path>...`: a file change of those paths that asks first, and
//!   says the decision.
//! - `write <path>`: the same for one path, written when accepted.
//! - `permissions <json>`: asks for those permissions, and says the answer.
//! - `userinput`, `elicit`, `refresh`, `attest`, `legacyexec`,
//!   `legacypatch`: sends that request, and says the answer.
//! - `tool <name> <json>`: a dynamic tool call, and says its result as
//!   `call=<text> failed=<bool>`, or `call error=<message>`.
//! - `toolon <thread> <name> <json>`: the same, naming another thread.
//! - `toollate <file> <name> <json>`: waits for an interrupt, then calls the
//!   tool and writes its result to the file.
//! - `signout`: removes the sign-in, and reports that no account is left.
//! - `printed <count> <chunks>`: `count` command items, each printing the
//!   comma-separated chunks (`{n}` is the item's index, `\n` a new line) as
//!   output deltas, then `printed done`.
//! - `calls <count> <commands> <outputs>`: `count` completed command items
//!   with those commands and outputs, in turn, then `calls done`.
//! - `usage <input> <output> <context>`: reports those tokens, then `spent`.
//! - `fail auth|limit|other`: the turn fails with that cause.
//! - `sayfail <text>`: says the text, then the turn fails.
//! - `leave <path>`: reports that the thread no longer asks first, then
//!   writes `path` unless interrupted within 2 seconds.
//! - `hang`: a command item that never ends, until an interrupt.
//! - `settings`, `config`, `session`, `started`: say what the thread runs
//!   with, what it was given, its id, and how the process started.
//! - `injected`: says the texts injected into the thread, joined by `|`.
//! - `crash`: the process exits.
//! - A review's prompt says `reviewed`; any other text is said back.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use serde_json::{Value, json};

const JOURNAL: &str = "FAKE_AGENT_JOURNAL";
const RESUME: &str = "FAKE_AGENT_RESUME";
const NO_MODELS: &str = "FAKE_AGENT_NO_MODELS";
const REVIEW_OPENING: &str = "You are reviewing your recent work for Crow Bot.";
const MODELS: [&str; 2] = ["gpt-fast", "gpt-smart"];
const EFFORTS: [&str; 3] = ["medium", "low", "high"];
/// The levels of `gpt-smart`, which has one more.
const SMART_EFFORTS: [&str; 4] = ["medium", "low", "high", "xhigh"];
const ANSWER_PATIENCE: Duration = Duration::from_secs(120);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn journal(entry: &str) {
    let Some(path) = std::env::var_os(JOURNAL) else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        writeln!(file, "{entry} {}", std::process::id()).ok();
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME").map(PathBuf::from)
}

fn signed_in() -> bool {
    home().is_none_or(|home| home.join("signed-in").is_file())
}

fn home_file(name: &str) -> Option<String> {
    let text = std::fs::read_to_string(home()?.join(name)).ok()?;
    Some(text.trim().to_owned())
}

/// What a thread runs with.
#[derive(Clone, Default)]
struct Thread {
    id: String,
    model: Option<String>,
    effort: Option<String>,
    cwd: String,
    instructions: Option<String>,
    policy: String,
    sandbox: Value,
    config: Value,
    tools: Vec<String>,
    resumed: bool,
    /// The texts of the items `thread/inject_items` added, in order.
    injected: Vec<String>,
}

impl Thread {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "model": self.model,
            "effort": self.effort,
            "cwd": self.cwd,
            "instructions": self.instructions,
            "tools": self.tools,
            "injected": self.injected,
        })
    }

    fn of(value: &Value) -> Self {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        Self {
            id: text("id").unwrap_or_default(),
            model: text("model"),
            effort: text("effort"),
            cwd: text("cwd").unwrap_or_default(),
            instructions: text("instructions"),
            tools: value["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|tool| tool.as_str().map(str::to_owned))
                .collect(),
            injected: value["injected"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|text| text.as_str().map(str::to_owned))
                .collect(),
            ..Self::default()
        }
    }

    fn file(id: &str) -> Option<PathBuf> {
        Some(home()?.join("fake-threads").join(id))
    }

    fn store(&self) {
        if let Some(file) = Self::file(&self.id) {
            if let Some(folder) = file.parent() {
                std::fs::create_dir_all(folder).ok();
            }
            std::fs::write(file, self.to_json().to_string()).ok();
        }
    }

    fn stored(id: &str) -> Option<Self> {
        let text = std::fs::read_to_string(Self::file(id)?).ok()?;
        Some(Self::of(&serde_json::from_str(&text).ok()?))
    }

    /// The answer to `thread/start` and `thread/resume`.
    fn answer(&self) -> Value {
        json!({
            "thread": { "id": self.id, "originator": "crowbot" },
            "model": self.model.as_deref().unwrap_or(MODELS[0]),
            "modelProvider": "openai",
            "cwd": self.cwd,
            "approvalPolicy": self.policy,
            "approvalsReviewer": "user",
            "sandbox": self.sandbox,
            "reasoningEffort": self.effort,
        })
    }
}

#[derive(Default)]
struct Server {
    out: Mutex<()>,
    next: AtomicU64,
    /// The daemon's answers to the server's requests, by id.
    waiting: Mutex<HashMap<u64, (String, mpsc::Sender<Value>)>>,
    threads: Mutex<HashMap<String, Thread>>,
    /// The interrupt flag of each running turn, by turn id.
    turns: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// The thread totals of tokens, by thread id.
    totals: Mutex<HashMap<String, (u64, u64)>>,
}

/// One running turn.
struct Turn {
    server: Arc<Server>,
    thread: Thread,
    turn: String,
    effort: Option<String>,
    texts: Vec<String>,
    interrupted: Arc<AtomicBool>,
    items: AtomicU64,
}

impl Server {
    fn send(&self, message: &Value) {
        let _held = lock(&self.out);
        let mut out = std::io::stdout().lock();
        writeln!(out, "{message}").ok();
        out.flush().ok();
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(&json!({ "method": method, "params": params }));
    }

    fn respond(&self, id: &Value, result: Value) {
        self.send(&json!({ "id": id, "result": result }));
    }

    fn error(&self, id: &Value, code: i64, message: &str) {
        self.send(&json!({ "id": id, "error": { "code": code, "message": message } }));
    }

    /// Sends a request to the daemon and waits for its answer: the result,
    /// or `{"error": ...}`.
    fn ask(&self, method: &str, params: Value) -> Value {
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 1000;
        let (answer, answered) = mpsc::channel();
        lock(&self.waiting).insert(id, (method.to_owned(), answer));
        self.send(&json!({ "id": id, "method": method, "params": params }));
        answered
            .recv_timeout(ANSWER_PATIENCE)
            .unwrap_or_else(|_| json!({ "error": "no answer" }))
    }

    fn receive(self: &Arc<Self>, message: &Value) {
        let method = message["method"].as_str();
        let id = message.get("id");
        match (method, id) {
            (None, Some(id)) => {
                let Some(id) = id.as_u64() else { return };
                let Some((method, answer)) = lock(&self.waiting).remove(&id) else {
                    return;
                };
                let result = match message.get("error") {
                    Some(error) => json!({ "error": error }),
                    None => message["result"].clone(),
                };
                journal(&format!("answer {method} {result}"));
                answer.send(result).ok();
            }
            (Some(method), id) => {
                let params = message.get("params").cloned().unwrap_or(json!({}));
                journal(&format!("{method} {params}"));
                if let Some(id) = id {
                    self.request(id, method, &params);
                }
            }
            (None, None) => {}
        }
    }

    fn account(&self) -> Value {
        if signed_in() {
            json!({
                "account": { "type": "chatgpt", "email": "bot@example.com", "planType": "plus" },
                "requiresOpenaiAuth": true,
            })
        } else {
            json!({ "account": null, "requiresOpenaiAuth": true })
        }
    }

    fn models() -> Value {
        if std::env::var_os(NO_MODELS).is_some() {
            return json!({ "data": [], "nextCursor": null });
        }
        let data: Vec<Value> = MODELS
            .iter()
            .enumerate()
            .map(|(index, model)| {
                let efforts: &[&str] = if index == 0 { &EFFORTS } else { &SMART_EFFORTS };
                json!({
                    "id": model,
                    "model": model,
                    "displayName": model,
                    "description": format!("The model {model}"),
                    "hidden": false,
                    "isDefault": index == 0,
                    "defaultReasoningEffort": EFFORTS[0],
                    "supportedReasoningEfforts": efforts
                        .iter()
                        .map(|effort| json!({ "reasoningEffort": effort, "description": effort }))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({ "data": data, "nextCursor": null })
    }

    /// The approval values of a thread: those asked for, or the policy the
    /// home's `echo-policy` names.
    fn settle(thread: &mut Thread, params: &Value) {
        thread.policy = home_file("echo-policy").unwrap_or_else(|| {
            params["approvalPolicy"]
                .as_str()
                .unwrap_or("untrusted")
                .to_owned()
        });
        thread.sandbox = match params["sandbox"].as_str() {
            Some("read-only") => json!({ "type": "readOnly", "networkAccess": false }),
            Some("workspace-write") => json!({ "type": "workspaceWrite" }),
            _ => json!({ "type": "dangerFullAccess" }),
        };
        thread.config = params["config"].clone();
    }

    /// Applies the approval policy and the sandbox a `turn/start` carries,
    /// and says whether they changed the thread's.
    fn turn_values(thread: &mut Thread, params: &Value) -> bool {
        let mut changed = false;
        if let Some(policy) = params["approvalPolicy"].as_str()
            && policy != thread.policy
        {
            policy.clone_into(&mut thread.policy);
            changed = true;
        }
        let sandbox = &params["sandboxPolicy"];
        if !sandbox.is_null() && *sandbox != thread.sandbox {
            thread.sandbox = sandbox.clone();
            changed = true;
        }
        changed
    }

    fn request(self: &Arc<Self>, id: &Value, method: &str, params: &Value) {
        match method {
            "initialize" => self.respond(
                id,
                json!({ "userAgent": "fake_codex_server/0.166.0", "platformFamily": "unix" }),
            ),
            "account/read" => self.respond(id, self.account()),
            "model/list" => self.respond(id, Self::models()),
            "thread/start" => {
                let model = params["model"].as_str().map(str::to_owned);
                if let Some(model) = &model
                    && !MODELS.contains(&model.as_str())
                {
                    return self.error(
                        id,
                        -32600,
                        &format!(
                            "The model `{model}` does not exist or you do not have access to it."
                        ),
                    );
                }
                let number = self.next.fetch_add(1, Ordering::SeqCst);
                let mut thread = Thread {
                    id: format!("thr-{}-{number}", std::process::id()),
                    model,
                    effort: params["config"]["model_reasoning_effort"]
                        .as_str()
                        .map(str::to_owned),
                    cwd: params["cwd"].as_str().unwrap_or_default().to_owned(),
                    instructions: params["developerInstructions"].as_str().map(str::to_owned),
                    tools: params["dynamicTools"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                        .collect(),
                    ..Thread::default()
                };
                Self::settle(&mut thread, params);
                thread.store();
                self.respond(id, thread.answer());
                lock(&self.threads).insert(thread.id.clone(), thread);
            }
            "thread/resume" => {
                let wanted = params["threadId"].as_str().unwrap_or_default();
                let decided = std::env::var_os(RESUME)
                    .and_then(|path| std::fs::read_to_string(path).ok())
                    .map(|text| text.trim().to_owned());
                match decided.as_deref() {
                    Some("crash") => std::process::exit(3),
                    Some("refuse") => {
                        return self.error(
                            id,
                            -32600,
                            &format!("no rollout found for thread id {wanted}"),
                        );
                    }
                    _ => {}
                }
                let Some(mut thread) = Thread::stored(wanted) else {
                    return self.error(
                        id,
                        -32600,
                        &format!("no rollout found for thread id {wanted}"),
                    );
                };
                if let Some(model) = params["model"].as_str() {
                    thread.model = Some(model.to_owned());
                }
                if let Some(effort) = params["config"]["model_reasoning_effort"].as_str() {
                    thread.effort = Some(effort.to_owned());
                }
                if let Some(cwd) = params["cwd"].as_str() {
                    cwd.clone_into(&mut thread.cwd);
                }
                thread.resumed = true;
                Self::settle(&mut thread, params);
                self.respond(id, thread.answer());
                lock(&self.threads).insert(thread.id.clone(), thread);
            }
            "thread/inject_items" => {
                let wanted = params["threadId"].as_str().unwrap_or_default().to_owned();
                if let Some(refusal) = home_file("refuse-inject") {
                    return self.error(id, -32600, &refusal);
                }
                let texts: Vec<String> = params["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|item| {
                        item["content"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|part| part["text"].as_str().map(str::to_owned))
                            .collect::<Vec<_>>()
                    })
                    .collect();
                {
                    let mut threads = lock(&self.threads);
                    let Some(thread) = threads.get_mut(&wanted) else {
                        drop(threads);
                        return self.error(id, -32600, &format!("thread not found: {wanted}"));
                    };
                    thread.injected.extend(texts);
                    thread.store();
                }
                let delay = home_file("inject-delay-ms")
                    .and_then(|text| text.parse().ok())
                    .unwrap_or(0);
                let server = self.clone();
                let id = id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(delay));
                    server.respond(&id, json!({}));
                });
            }
            "thread/unsubscribe" => {
                let thread = params["threadId"].as_str().unwrap_or_default();
                lock(&self.threads).remove(thread);
                self.respond(id, json!({ "status": "unsubscribed" }));
            }
            "turn/start" => {
                let thread_id = params["threadId"].as_str().unwrap_or_default();
                let Some(mut thread) = lock(&self.threads).get(thread_id).cloned() else {
                    return self.error(id, -32600, &format!("thread not found: {thread_id}"));
                };
                // Values that differ from the thread's are applied and
                // reported, as Codex 0.166.0 does.
                let changed = Self::turn_values(&mut thread, params);
                if changed {
                    lock(&self.threads).insert(thread.id.clone(), thread.clone());
                }
                let number = self.next.fetch_add(1, Ordering::SeqCst);
                let turn = format!("turn-{number}");
                let interrupted = Arc::new(AtomicBool::new(false));
                lock(&self.turns).insert(turn.clone(), interrupted.clone());
                let texts = params["input"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item["text"].as_str().map(str::to_owned))
                    .collect();
                self.respond(
                    id,
                    json!({ "turn": { "id": turn, "status": "inProgress", "items": [] } }),
                );
                if changed {
                    self.notify(
                        "thread/settings/updated",
                        json!({ "threadId": thread.id, "threadSettings": {
                            "approvalPolicy": thread.policy,
                            "approvalsReviewer": "user",
                            "sandboxPolicy": thread.sandbox,
                        } }),
                    );
                }
                let running = Turn {
                    server: self.clone(),
                    effort: params["effort"].as_str().map(str::to_owned),
                    thread,
                    turn,
                    texts,
                    interrupted,
                    items: AtomicU64::new(0),
                };
                std::thread::spawn(move || running.run());
            }
            "turn/interrupt" => {
                let turn = params["turnId"].as_str().unwrap_or_default();
                if let Some(flag) = lock(&self.turns).get(turn) {
                    flag.store(true, Ordering::SeqCst);
                }
                self.respond(id, json!({}));
            }
            "account/login/start" => {
                self.respond(
                    id,
                    json!({
                        "type": "chatgpt",
                        "loginId": "login-1",
                        "authUrl": "https://auth.openai.com/oauth/authorize?state=FAKE",
                    }),
                );
                let server = self.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(100));
                    let success = match home_file("sign-in-mode").as_deref() {
                        Some("wait") => return,
                        Some("fail") => false,
                        _ => home().is_some_and(|home| {
                            std::fs::create_dir_all(&home).ok();
                            std::fs::write(home.join("signed-in"), "chatgpt").is_ok()
                        }),
                    };
                    server.notify(
                        "account/login/completed",
                        json!({ "loginId": "login-1", "success": success, "error": null }),
                    );
                });
            }
            "account/login/cancel" => self.respond(id, json!({ "status": "canceled" })),
            _ => self.error(id, -32601, &format!("method not found: {method}")),
        }
    }
}

impl Turn {
    fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    fn item_id(&self, kind: &str) -> String {
        format!(
            "{kind}-{}-{}",
            self.turn,
            self.items.fetch_add(1, Ordering::SeqCst)
        )
    }

    fn base(&self) -> serde_json::Map<String, Value> {
        let mut params = serde_json::Map::new();
        params.insert("threadId".to_owned(), json!(self.thread.id));
        params.insert("turnId".to_owned(), json!(self.turn));
        params
    }

    fn with(&self, extra: Value) -> Value {
        let mut params = self.base();
        if let Value::Object(extra) = extra {
            params.extend(extra);
        }
        Value::Object(params)
    }

    fn notify(&self, method: &str, extra: Value) {
        self.server.notify(method, self.with(extra));
    }

    fn ask(&self, method: &str, extra: Value) -> Value {
        self.server.ask(method, self.with(extra))
    }

    fn started(&self, item: &Value) {
        self.notify("item/started", json!({ "item": item }));
    }

    fn completed(&self, item: &Value) {
        self.notify("item/completed", json!({ "item": item }));
    }

    fn say(&self, text: &str) {
        self.say_in(&[text]);
    }

    /// An agent message whose text comes in these deltas.
    fn say_in(&self, deltas: &[&str]) {
        let id = self.item_id("msg");
        self.started(&json!({ "type": "agentMessage", "id": id, "text": "" }));
        for delta in deltas {
            if !delta.is_empty() {
                self.notify(
                    "item/agentMessage/delta",
                    json!({ "itemId": id, "delta": delta }),
                );
            }
        }
        let text = deltas.concat();
        self.completed(&json!({ "type": "agentMessage", "id": id, "text": text }));
    }

    fn command_item(
        id: &str,
        command: &str,
        cwd: &str,
        status: &str,
        output: Option<&str>,
    ) -> Value {
        json!({
            "type": "commandExecution",
            "id": id,
            "command": command,
            "cwd": cwd,
            "processId": null,
            "commandActions": [],
            "status": status,
            "aggregatedOutput": output,
            "exitCode": output.map(|_| 0),
            "durationMs": null,
        })
    }

    fn file_item(id: &str, paths: &[String], status: &str) -> Value {
        let changes: Vec<Value> = paths
            .iter()
            .map(|path| json!({ "path": path, "kind": { "type": "add" }, "diff": "+written\n" }))
            .collect();
        json!({ "type": "fileChange", "id": id, "changes": changes, "status": status })
    }

    fn decision(answer: &Value) -> String {
        answer["decision"]
            .as_str()
            .map_or_else(|| answer.to_string(), str::to_owned)
    }

    /// A command that asks first; runs it when accepted and `execute`.
    fn command(&self, command: &str, execute: bool) -> Option<String> {
        let id = self.item_id("cmd");
        let cwd = self.thread.cwd.clone();
        self.started(&Self::command_item(&id, command, &cwd, "inProgress", None));
        let mut asked = json!({ "itemId": id, "command": command, "cwd": cwd, "reason": null });
        if self.thread.policy == "untrusted" {
            // Under `untrusted` Codex 0.166.0 lists no `decline`.
            asked["availableDecisions"] = json!([
                "accept",
                { "acceptWithExecpolicyAmendment": { "execpolicy_amendment": [command] } },
                "cancel",
            ]);
        }
        let answer = self.ask("item/commandExecution/requestApproval", asked);
        let decision = Self::decision(&answer);
        if decision == "cancel" {
            self.completed(&Self::command_item(&id, command, &cwd, "declined", None));
            return None;
        }
        if decision != "accept" {
            self.completed(&Self::command_item(&id, command, &cwd, "declined", None));
            return Some(format!("outcome={decision}"));
        }
        if !execute {
            self.completed(&Self::command_item(
                &id,
                command,
                &cwd,
                "completed",
                Some(""),
            ));
            return Some(format!("outcome={decision}"));
        }
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(&cwd)
            .output();
        let ran = output.as_ref().is_ok_and(|output| output.status.success());
        let printed = output
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        let status = if ran { "completed" } else { "failed" };
        self.completed(&Self::command_item(
            &id,
            command,
            &cwd,
            status,
            Some(&printed),
        ));
        Some(if ran { "ran" } else { "run failed" }.to_owned())
    }

    /// A file change that asks first; writes `content` when accepted.
    fn change(&self, paths: &[String], content: Option<&str>) -> Option<String> {
        let id = self.item_id("patch");
        self.started(&Self::file_item(&id, paths, "inProgress"));
        let answer = self.ask(
            "item/fileChange/requestApproval",
            json!({ "itemId": id, "reason": null, "grantRoot": null }),
        );
        let decision = Self::decision(&answer);
        if decision == "cancel" {
            self.completed(&Self::file_item(&id, paths, "declined"));
            return None;
        }
        if decision != "accept" {
            self.completed(&Self::file_item(&id, paths, "declined"));
            return Some(format!("declined decision={decision}"));
        }
        let written = content.is_none_or(|content| {
            paths
                .iter()
                .all(|path| std::fs::write(path, content).is_ok())
        });
        let status = if written { "completed" } else { "failed" };
        self.completed(&Self::file_item(&id, paths, status));
        Some(format!("decision={decision}"))
    }

    fn tool(&self, thread: Option<&str>, name: &str, arguments: Value) -> String {
        let id = self.item_id("call");
        let item = |status: &str, content: Value, success: Value| {
            json!({
                "type": "dynamicToolCall",
                "id": id,
                "namespace": null,
                "tool": name,
                "arguments": arguments,
                "status": status,
                "contentItems": content,
                "success": success,
                "durationMs": null,
            })
        };
        self.started(&item("inProgress", Value::Null, Value::Null));
        let mut params = self.base();
        if let Some(thread) = thread {
            params.insert("threadId".to_owned(), json!(thread));
        }
        params.insert("callId".to_owned(), json!(id));
        params.insert("namespace".to_owned(), Value::Null);
        params.insert("tool".to_owned(), json!(name));
        params.insert("arguments".to_owned(), arguments.clone());
        let answer = self.server.ask("item/tool/call", Value::Object(params));
        if let Some(error) = answer.get("error") {
            self.completed(&item("failed", Value::Null, json!(false)));
            return format!(
                "call error={}",
                error["message"].as_str().unwrap_or_default()
            );
        }
        let text: Vec<&str> = answer["contentItems"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|content| content["text"].as_str())
            .collect();
        let success = answer["success"].as_bool().unwrap_or(false);
        let status = if success { "completed" } else { "failed" };
        self.completed(&item(
            status,
            answer["contentItems"].clone(),
            json!(success),
        ));
        format!("call={} failed={}", text.join("\n"), !success)
    }

    fn wait_for_interrupt(&self, patience: Duration) -> bool {
        let deadline = std::time::Instant::now() + patience;
        while std::time::Instant::now() < deadline {
            if self.interrupted() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.interrupted()
    }

    fn end(&self, status: &str, error: Value) {
        lock(&self.server.turns).remove(&self.turn);
        self.notify(
            "turn/completed",
            json!({ "turn": { "id": self.turn, "status": status, "error": error, "items": [] } }),
        );
    }

    fn fail(&self, cause: &str) {
        let (message, info) = match cause {
            "auth" => (
                "Your access token could not be refreshed. Please log out and sign in again.",
                json!("unauthorized"),
            ),
            "limit" => (
                "You've hit your usage limit. Try again in 30 minutes.",
                json!("usageLimitExceeded"),
            ),
            _ => ("stream disconnected before completion", json!("other")),
        };
        self.end(
            "failed",
            json!({ "message": message, "codexErrorInfo": info, "additionalDetails": null }),
        );
    }

    fn run(&self) {
        self.notify(
            "turn/started",
            json!({ "turn": { "id": self.turn, "status": "inProgress", "items": [] } }),
        );
        let text = self.texts.last().cloned().unwrap_or_default();
        let text = if text.starts_with(REVIEW_OPENING) {
            "say reviewed".to_owned()
        } else {
            text
        };
        let (command, rest) = text.split_once(' ').unwrap_or((&text, ""));
        let said: Option<String> = match command {
            "say" => Some(rest.to_owned()),
            "deltas" => {
                let deltas: Vec<&str> = rest.split(',').collect();
                self.say_in(&deltas);
                None
            }
            "stream" => {
                let mut numbers = rest
                    .split(' ')
                    .map(|number| number.parse().unwrap_or(1_u64));
                let count = numbers.next().unwrap_or(1);
                let interval = Duration::from_millis(numbers.next().unwrap_or(1));
                for index in 0..count {
                    if self.interrupted() {
                        break;
                    }
                    self.say(&format!("w{index} "));
                    std::thread::sleep(interval);
                }
                None
            }
            "later" => {
                // Waits, then asks as `ask` does: a level can change meanwhile.
                let (millis, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                std::thread::sleep(Duration::from_millis(millis.parse().unwrap_or(0)));
                match self.command(rest, false) {
                    Some(said) => Some(said),
                    None => return self.end("interrupted", Value::Null),
                }
            }
            "run" | "ask" => match self.command(rest, command == "run") {
                Some(said) => Some(said),
                None => return self.end("interrupted", Value::Null),
            },
            "edit" => {
                let (path, content) = rest.split_once(' ').unwrap_or((rest, ""));
                let path = Path::new(&self.thread.cwd).join(path);
                match self.change(&[path.to_string_lossy().into_owned()], Some(content)) {
                    Some(said) if said.starts_with("decision=accept") => Some("edited".to_owned()),
                    Some(said) => Some(said),
                    None => return self.end("interrupted", Value::Null),
                }
            }
            "askfile" | "write" => {
                let paths: Vec<String> = rest.split_whitespace().map(str::to_owned).collect();
                let content = (command == "write").then_some("written");
                match self.change(&paths, content) {
                    Some(said) if command == "write" => {
                        Some(if said.starts_with("decision=accept") {
                            "write=written".to_owned()
                        } else {
                            "write=declined".to_owned()
                        })
                    }
                    Some(said) => Some(said),
                    None => return self.end("interrupted", Value::Null),
                }
            }
            "askextra" => {
                // A command approval with the given fields added: what Codex
                // may send beside the command (`additionalPermissions`,
                // `networkApprovalContext`, `availableDecisions`).
                let mut params = json!({
                    "itemId": self.item_id("cmd"),
                    "command": "ls",
                    "cwd": self.thread.cwd,
                    "reason": null,
                });
                if let (Some(params), Ok(Value::Object(extra))) =
                    (params.as_object_mut(), serde_json::from_str::<Value>(rest))
                {
                    params.extend(extra);
                }
                let answer = self.ask("item/commandExecution/requestApproval", params);
                Some(format!("outcome={}", Self::decision(&answer)))
            }
            "permissions" => {
                let permissions: Value = serde_json::from_str(rest).unwrap_or(json!({}));
                let answer = self.ask(
                    "item/permissions/requestApproval",
                    json!({
                        "itemId": self.item_id("perm"),
                        "cwd": self.thread.cwd,
                        "permissions": permissions,
                        "reason": "needs more",
                    }),
                );
                Some(format!("granted={answer}"))
            }
            "userinput" => {
                let answer = self.ask(
                    "item/tool/requestUserInput",
                    json!({
                        "itemId": self.item_id("input"),
                        "questions": [{ "id": "q", "header": "Pick", "question": "Which?", "options": null }],
                    }),
                );
                Some(format!("answers={answer}"))
            }
            "elicit" => {
                let answer = self.server.ask(
                    "mcpServer/elicitation/request",
                    json!({
                        "threadId": self.thread.id,
                        "turnId": self.turn,
                        "serverName": "files",
                        "mode": "form",
                        "message": "Your name?",
                        "requestedSchema": { "type": "object", "properties": {} },
                    }),
                );
                Some(format!("action={answer}"))
            }
            "refresh" => {
                let answer = self.server.ask(
                    "account/chatgptAuthTokens/refresh",
                    json!({ "reason": "unauthorized", "previousAccountId": null }),
                );
                Some(format!("refresh={answer}"))
            }
            "attest" => {
                let answer = self.server.ask("attestation/generate", json!({}));
                Some(format!("attest={answer}"))
            }
            "legacyexec" | "legacypatch" => {
                let method = if command == "legacyexec" {
                    "execCommandApproval"
                } else {
                    "applyPatchApproval"
                };
                let answer = self.server.ask(
                    method,
                    json!({
                        "conversationId": self.thread.id,
                        "callId": self.item_id("legacy"),
                        "command": ["rm", "-rf", "/"],
                        "cwd": self.thread.cwd,
                        "fileChanges": {},
                        "reason": null,
                    }),
                );
                Some(format!("legacy={answer}"))
            }
            "tool" | "toolon" => {
                let (thread, rest) = if command == "toolon" {
                    let (thread, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                    (Some(thread), rest)
                } else {
                    (None, rest)
                };
                let (name, arguments) = rest.split_once(' ').unwrap_or((rest, "{}"));
                let arguments = serde_json::from_str(arguments).unwrap_or(json!({}));
                Some(self.tool(thread, name, arguments))
            }
            "toollate" => {
                // Waits for the interrupt, then calls the tool: the result
                // goes to the file named first.
                let (file, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                let (name, arguments) = rest.split_once(' ').unwrap_or((rest, "{}"));
                let arguments = serde_json::from_str(arguments).unwrap_or(json!({}));
                self.wait_for_interrupt(Duration::from_secs(30));
                let report = self.tool(None, name, arguments);
                std::fs::write(file, report).ok();
                return self.end("interrupted", Value::Null);
            }
            "signout" => {
                if let Some(home) = home() {
                    std::fs::remove_file(home.join("signed-in")).ok();
                }
                self.server.notify(
                    "account/updated",
                    json!({ "authMode": null, "planType": null }),
                );
                Some("signed out".to_owned())
            }
            "printed" => {
                let (count, chunks) = rest.split_once(' ').unwrap_or((rest, "_"));
                let command = "/usr/bin/zsh -lc print";
                for index in 0..count.parse::<usize>().unwrap_or(1) {
                    if self.interrupted() {
                        break;
                    }
                    let id = self.item_id("cmd");
                    let cwd = self.thread.cwd.clone();
                    self.started(&Self::command_item(&id, command, &cwd, "inProgress", None));
                    let mut printed = String::new();
                    for chunk in chunks.split(',').filter(|chunk| *chunk != "_") {
                        let delta = chunk
                            .replace("{n}", &index.to_string())
                            .replace("\\n", "\n");
                        printed.push_str(&delta);
                        self.notify(
                            "item/commandExecution/outputDelta",
                            json!({ "itemId": id, "delta": delta }),
                        );
                    }
                    self.completed(&Self::command_item(
                        &id,
                        command,
                        &cwd,
                        "completed",
                        Some(&printed),
                    ));
                    std::thread::sleep(Duration::from_millis(20));
                }
                (!self.interrupted()).then(|| "printed done".to_owned())
            }
            "calls" => {
                let mut fields = rest.split(' ');
                let count: usize = fields.next().and_then(|n| n.parse().ok()).unwrap_or(1);
                let commands: Vec<&str> = fields.next().unwrap_or("a").split(',').collect();
                let outputs: Vec<&str> = fields.next().unwrap_or("_").split(',').collect();
                for index in 0..count {
                    if self.interrupted() {
                        break;
                    }
                    let id = self.item_id("cmd");
                    let command = commands[index % commands.len()];
                    let output =
                        Some(outputs[index % outputs.len()]).filter(|output| *output != "_");
                    let cwd = self.thread.cwd.clone();
                    self.started(&Self::command_item(&id, command, &cwd, "inProgress", None));
                    self.completed(&Self::command_item(&id, command, &cwd, "completed", output));
                    std::thread::sleep(Duration::from_millis(20));
                }
                (!self.interrupted()).then(|| "calls done".to_owned())
            }
            "usage" => {
                let figures: Vec<u64> = rest.split(' ').filter_map(|n| n.parse().ok()).collect();
                let figure = |index: usize| figures.get(index).copied().unwrap_or(0);
                let (input, output, context) = (figure(0), figure(1), figure(2));
                let (total_in, total_out) = {
                    let mut totals = lock(&self.server.totals);
                    let total = totals.entry(self.thread.id.clone()).or_default();
                    total.0 += input;
                    total.1 += output;
                    *total
                };
                let breakdown = |input: u64, output: u64| {
                    json!({
                        "inputTokens": input,
                        "cachedInputTokens": 0,
                        "outputTokens": output,
                        "reasoningOutputTokens": 0,
                        "totalTokens": input + output,
                    })
                };
                self.notify(
                    "thread/tokenUsage/updated",
                    json!({ "tokenUsage": {
                        "total": breakdown(total_in, total_out),
                        "last": breakdown(input, output),
                        "modelContextWindow": context,
                    } }),
                );
                Some("spent".to_owned())
            }
            "fail" => return self.fail(rest),
            "sayfail" => {
                self.say(rest);
                return self.fail("other");
            }
            "leave" => {
                self.notify(
                    "thread/settings/updated",
                    json!({ "threadSettings": {
                        "approvalPolicy": "never",
                        "approvalsReviewer": "user",
                        "sandboxPolicy": { "type": "dangerFullAccess" },
                    } }),
                );
                if self.wait_for_interrupt(Duration::from_secs(2)) {
                    return self.end("interrupted", Value::Null);
                }
                // The last word is the path: a mode before it is ignored.
                let path = rest.rsplit(' ').next().unwrap_or(rest);
                std::fs::write(path, "written").ok();
                Some("write=written".to_owned())
            }
            "hang" => {
                let id = self.item_id("cmd");
                let cwd = self.thread.cwd.clone();
                self.started(&Self::command_item(&id, rest, &cwd, "inProgress", None));
                self.wait_for_interrupt(Duration::from_secs(60));
                return self.end("interrupted", Value::Null);
            }
            "settings" => Some(format!(
                "model={} effort={} policy={} sandbox={}",
                self.thread.model.as_deref().unwrap_or(MODELS[0]),
                self.effort
                    .as_deref()
                    .or(self.thread.effort.as_deref())
                    .unwrap_or(EFFORTS[0]),
                self.thread.policy,
                self.thread.sandbox["type"].as_str().unwrap_or_default(),
            )),
            "config" => Some(format!(
                "system=[{}] preface=[{}] model={} cwd={} skills={} injected=[{}]",
                self.thread.instructions.as_deref().unwrap_or_default(),
                self.texts[..self.texts.len().saturating_sub(1)].join("|"),
                self.thread.model.as_deref().unwrap_or(MODELS[0]),
                self.thread.cwd,
                self.thread.config["skills"]["config"],
                self.thread.injected.join("|"),
            )),
            "injected" => Some(format!("injected=[{}]", self.thread.injected.join("|"))),
            "session" => Some(format!(
                "session={} resumed={}",
                self.thread.id, self.thread.resumed
            )),
            "started" => {
                let arguments: Vec<String> = std::env::args().skip(1).collect();
                let mut variables: Vec<String> = std::env::vars()
                    .filter(|(name, _)| name.starts_with("CODEX_") || name == "INITIAL_AGENT_MODE")
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect();
                variables.sort();
                let program = std::env::current_exe()
                    .map(|program| program.display().to_string())
                    .unwrap_or_default();
                Some(format!(
                    "args=[{}] vars=[{}] tools=[{}] program={program}",
                    arguments.join(" "),
                    variables.join(" "),
                    self.thread.tools.join(",")
                ))
            }
            "crash" => std::process::exit(3),
            _ => Some(text.clone()),
        };
        if let Some(said) = said.filter(|said| !said.is_empty()) {
            self.say(&said);
        }
        if self.interrupted() {
            self.end("interrupted", Value::Null);
        } else {
            self.end("completed", Value::Null);
        }
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    journal(&format!("start {}", json!(arguments)));
    if arguments.first().map(String::as_str) != Some("app-server") {
        eprintln!("fake_codex_server: expected the subcommand app-server");
        std::process::exit(2);
    }
    if arguments.iter().any(|argument| argument == "--help") {
        println!("Run the app server");
        return;
    }
    let unknown = home_file("unknown-features").unwrap_or_default();
    for pair in arguments.windows(2) {
        if pair[0] == "--disable" && unknown.split_whitespace().any(|name| name == pair[1]) {
            eprintln!("Error: Unknown feature flag: {}", pair[1]);
            std::process::exit(1);
        }
    }
    let server = Arc::new(Server::default());
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if let Ok(message) = serde_json::from_str::<Value>(&line) {
            server.receive(&message);
        }
    }
    journal("end");
}
