//! Codex spoken to natively: `codex app-server` over stdio, its own JSON-RPC
//! protocol, one message per line with no `jsonrpc` field (TD1 of
//! `tasks/prd-crow-bot-provider-hosts.md`). One process, a host
//! (`provider/acp/host.rs`), holds every thread of the provider: the daemon
//! sends `initialize` with the experimental API, reads the account with
//! `account/read`, and opens each conversation's session as a thread of it
//! (`thread.rs`). What the host relies on was observed on the pinned Codex
//! 0.166.0 (`docs/harness-providers.md`, "Codex app-server"). App-server
//! types stay in this module, as ACP types stay in the ACP adapter.

pub mod thread;

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crowbot_protocol::{FailureCause, ModelChoice, ProviderState, cut_text};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch};

use crate::provider::acp::{
    AgentProfile, Launch, Offer, Probe, SessionFailure, SignInOption, SignInStart,
};
use crate::provider::start_clock::{Phase, StartClock};

/// The name the daemon gives Codex at `initialize`.
const CLIENT_NAME: &str = "crowbot";
/// The only sign-in the daemon offers: ChatGPT's, in the browser.
const SIGN_IN: &str = "chatgpt";
/// How long a probe, a list of models, or a host's start gets.
const PATIENCE: Duration = Duration::from_secs(60);
/// How long an agent whose input closed gets to exit before it is killed.
const EXIT_PATIENCE: Duration = Duration::from_secs(1);
/// How much of what the agent printed on its standard error a failure keeps.
const STDERR_BYTES: usize = 4 << 10;
/// How much of an error a person reads.
const FAILURE_BYTES: usize = 4 << 10;
/// The JSON-RPC codes the daemon answers with.
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const INVALID_REQUEST: i64 = -32600;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An error answer of Codex, or the end of its process.
#[derive(Debug, Clone)]
pub struct RpcError {
    pub message: String,
    pub data: Option<Value>,
    /// The process ended before it answered.
    pub ended: bool,
}

impl RpcError {
    fn ended() -> Self {
        Self {
            message: "the agent process ended".to_owned(),
            data: None,
            ended: true,
        }
    }

    fn of(error: &Value) -> Self {
        Self {
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            data: error.get("data").cloned(),
            ended: false,
        }
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// The cause a person can act on, from what Codex names: a sign-in, or a
/// usage limit.
fn cause_of(info: Option<&Value>) -> Option<FailureCause> {
    match info?.as_str()? {
        "unauthorized" => Some(FailureCause::SignInRequired),
        "usageLimitExceeded" | "rateLimitExceeded" => Some(FailureCause::UsageLimit),
        _ => None,
    }
}

fn short(mut text: String) -> String {
    cut_text(&mut text, FAILURE_BYTES);
    text
}

impl From<RpcError> for SessionFailure {
    fn from(error: RpcError) -> Self {
        let info = error
            .data
            .as_ref()
            .and_then(|data| data.get("codexErrorInfo"));
        Self {
            cause: cause_of(info),
            message: short(error.message),
        }
    }
}

struct Pending {
    waiting: HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>,
    closed: bool,
}

/// The JSON-RPC side of one Codex process: requests that wait for their
/// answer, notifications, and the answers to Codex's own requests. Every
/// message goes through one writer, so they leave in the order they are sent.
#[derive(Clone)]
pub struct Rpc {
    out: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<Pending>>,
    next: Arc<AtomicU64>,
}

impl Rpc {
    fn send(&self, message: &Value) -> bool {
        self.out.send(message.to_string()).is_ok()
    }

    /// Sends a request now, in the order of the calls, and returns where its
    /// answer comes.
    fn send_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<oneshot::Receiver<Result<Value, RpcError>>, RpcError> {
        let (answer, answered) = oneshot::channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut pending = lock(&self.pending);
            if pending.closed {
                return Err(RpcError::ended());
            }
            pending.waiting.insert(id, answer);
        }
        if !self.send(&json!({ "id": id, "method": method, "params": params })) {
            lock(&self.pending).waiting.remove(&id);
            return Err(RpcError::ended());
        }
        Ok(answered)
    }

    /// Sends a request and waits for its answer.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let answered = self.send_request(method, params)?;
        answered.await.unwrap_or_else(|_| Err(RpcError::ended()))
    }

    /// Sends a request whose answer nobody waits for. It leaves before any
    /// message sent after this call: a turn's interrupt goes before the
    /// answers that cancel its requests.
    pub fn request_detached(&self, method: &str, params: Value) {
        self.send_request(method, params).ok();
    }

    pub fn notify(&self, method: &str, params: Option<Value>) {
        let message = match params {
            Some(params) => json!({ "method": method, "params": params }),
            None => json!({ "method": method }),
        };
        self.send(&message);
    }

    pub fn respond(&self, id: &Value, result: Value) {
        self.send(&json!({ "id": id, "result": result }));
    }

    pub fn respond_error(&self, id: &Value, code: i64, message: &str) {
        self.send(&json!({ "id": id, "error": { "code": code, "message": message } }));
    }

    /// The process ended: every request still waiting fails.
    fn close(&self) {
        let waiting = {
            let mut pending = lock(&self.pending);
            pending.closed = true;
            std::mem::take(&mut pending.waiting)
        };
        for answer in waiting.into_values() {
            answer.send(Err(RpcError::ended())).ok();
        }
    }
}

/// A message Codex sent that is not an answer.
pub enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
}

/// One Codex process: its JSON-RPC side, what it sends unasked, and whether
/// it ended. Dropping it closes the process's input, which ends Codex; a
/// process still running after `EXIT_PATIENCE` is killed with its group.
pub struct Connection {
    pub rpc: Rpc,
    pub incoming: mpsc::UnboundedReceiver<Incoming>,
    pub ended: watch::Receiver<bool>,
    stderr: Arc<Mutex<String>>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            shutdown.send(()).ok();
        }
    }
}

impl Connection {
    /// Starts `launch` under the daemon's guard (`lifetime.rs`), in a
    /// process group of its own.
    pub fn open(launch: &Launch) -> Result<Self, SessionFailure> {
        let (program, args) = crate::lifetime::guarded(&launch.program, &launch.args);
        let mut command = tokio::process::Command::new(&program);
        command
            .args(&args)
            .envs(&launch.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|error| {
            SessionFailure::plain(format!(
                "Cannot start {}: {error}",
                launch.program.display()
            ))
        })?;
        let (Some(mut stdin), Some(stdout), Some(mut stderr_pipe)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(SessionFailure::plain("Cannot read the agent's output."));
        };
        let (out, mut lines_out) = mpsc::unbounded_channel::<String>();
        let rpc = Rpc {
            out,
            pending: Arc::new(Mutex::new(Pending {
                waiting: HashMap::new(),
                closed: false,
            })),
            next: Arc::new(AtomicU64::new(0)),
        };
        let (incoming_sender, incoming) = mpsc::unbounded_channel();
        let (ended_sender, ended) = watch::channel(false);
        let (shutdown, shut) = oneshot::channel::<()>();
        let stderr = Arc::new(Mutex::new(String::new()));

        // What Codex prints on its standard error: the last part is kept for
        // a failure, and the pipe is read to its end so it never fills.
        let kept = stderr.clone();
        tokio::spawn(async move {
            let mut buffer = [0_u8; 4096];
            while let Ok(read) = stderr_pipe.read(&mut buffer).await {
                if read == 0 {
                    break;
                }
                let mut text = lock(&kept);
                text.push_str(&String::from_utf8_lossy(&buffer[..read]));
                if text.len() > STDERR_BYTES * 2 {
                    let mut cut = text.len() - STDERR_BYTES;
                    while !text.is_char_boundary(cut) {
                        cut += 1;
                    }
                    text.drain(..cut);
                }
            }
        });

        // The writer: one line per message, in order. It ends, closing the
        // process's input, once the connection is dropped.
        let writer = tokio::spawn(async move {
            let mut shut = shut;
            loop {
                tokio::select! {
                    line = lines_out.recv() => {
                        let Some(mut line) = line else { break };
                        line.push('\n');
                        if stdin.write_all(line.as_bytes()).await.is_err()
                            || stdin.flush().await.is_err()
                        {
                            break;
                        }
                    }
                    _ = &mut shut => break,
                }
            }
            drop(stdin);
        });

        // The reader: answers go to the request that waits for them, the
        // rest to the host.
        let reading = rpc.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let method = message
                    .get("method")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                match (method, message.get("id")) {
                    (Some(method), Some(id)) => {
                        let request = Incoming::Request {
                            id: id.clone(),
                            method,
                            params,
                        };
                        incoming_sender.send(request).ok();
                    }
                    (Some(method), None) => {
                        incoming_sender
                            .send(Incoming::Notification { method, params })
                            .ok();
                    }
                    (None, Some(id)) => {
                        let Some(id) = id.as_u64() else { continue };
                        let answer = lock(&reading.pending).waiting.remove(&id);
                        if let Some(answer) = answer {
                            let result = match message.get("error") {
                                Some(error) => Err(RpcError::of(error)),
                                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            answer.send(result).ok();
                        }
                    }
                    (None, None) => {}
                }
            }
            reading.close();
            ended_sender.send_replace(true);
        });

        // The process ends with the connection: its input closes, and one
        // that does not exit is killed with its group.
        tokio::spawn(async move {
            writer.await.ok();
            if tokio::time::timeout(EXIT_PATIENCE, child.wait())
                .await
                .is_err()
            {
                #[cfg(unix)]
                if let Some(group) = child.id().and_then(|id| i32::try_from(id).ok()) {
                    // SAFETY: `kill` takes plain integers; a group that is
                    // gone is an error it reports, with no other effect.
                    unsafe {
                        libc::kill(-group, libc::SIGKILL);
                    }
                }
                child.kill().await.ok();
            }
        });

        Ok(Self {
            rpc,
            incoming,
            ended,
            stderr,
            shutdown: Some(shutdown),
        })
    }

    /// What the process printed on its standard error last, for a failure.
    fn stderr_tail(&self) -> Option<String> {
        let text = lock(&self.stderr).trim().to_owned();
        (!text.is_empty()).then(|| {
            let mut cut = text.len().saturating_sub(STDERR_BYTES);
            while !text.is_char_boundary(cut) {
                cut += 1;
            }
            text[cut..].to_owned()
        })
    }

    /// The failure of a request: when the process ended, what it printed.
    fn failed(&self, name: &str, error: RpcError) -> SessionFailure {
        if !error.ended {
            return error.into();
        }
        let said = self
            .stderr_tail()
            .map(|said| format!(": {said}"))
            .unwrap_or_default();
        SessionFailure::plain(short(format!("The agent process of {name} ended{said}")))
    }

    /// `initialize` with the experimental API (dynamic tools, TD4), then
    /// `initialized`.
    pub async fn initialize(&self, name: &str) -> Result<Value, SessionFailure> {
        let answer = self
            .rpc
            .request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": CLIENT_NAME,
                        "title": "Crow Bot",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": { "experimentalApi": true },
                }),
            )
            .await
            .map_err(|error| self.failed(name, error))?;
        self.rpc.notify("initialized", None);
        Ok(answer)
    }

    /// Whether the account can run a turn: one is signed in, or the model
    /// provider needs none.
    async fn signed_in(&self, name: &str) -> Result<Account, SessionFailure> {
        let answer = self
            .rpc
            .request("account/read", json!({ "refreshToken": false }))
            .await
            .map_err(|error| self.failed(name, error))?;
        Ok(Account::of(&answer))
    }
}

/// What `account/read` tells.
struct Account {
    ready: bool,
    /// The label of the account a person reads: its plan.
    label: Option<String>,
}

impl Account {
    fn of(answer: &Value) -> Self {
        let account = answer.get("account").filter(|account| !account.is_null());
        let needs = answer
            .get("requiresOpenaiAuth")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let label = account
            .and_then(|account| account.get("planType"))
            .and_then(Value::as_str)
            .map(|plan| format!("ChatGPT {plan}"));
        Self {
            ready: account.is_some() || !needs,
            label,
        }
    }
}

/// What the daemon learns of the provider's account while a host runs: a
/// sign-out elsewhere, an account that expired.
#[derive(Clone)]
pub struct AccountWatch(Arc<dyn Fn(bool) + Send + Sync>);

impl AccountWatch {
    pub fn new(changed: impl Fn(bool) + Send + Sync + 'static) -> Self {
        Self(Arc::new(changed))
    }
}

/// The running Codex of a host, shared by its threads.
pub struct Live {
    pub(crate) rpc: Rpc,
    pub(crate) name: &'static str,
    pub(crate) routes: thread::Routes,
    /// What `model/list` answered, read once per host.
    models: tokio::sync::Mutex<Option<Vec<Value>>>,
    ended: watch::Receiver<bool>,
}

impl Live {
    /// Returns once the host's process ended.
    pub async fn ended(&self) {
        let mut ended = self.ended.clone();
        ended.wait_for(|ended| *ended).await.ok();
    }

    pub fn has_ended(&self) -> bool {
        *self.ended.borrow()
    }

    /// The models the account offers, read once per host.
    pub(crate) async fn models(&self) -> Option<Vec<Value>> {
        let mut cached = self.models.lock().await;
        if cached.is_none() {
            *cached = Some(list_models(&self.rpc).await.ok()?);
        }
        cached.clone()
    }
}

/// Every model `model/list` names, page by page.
async fn list_models(rpc: &Rpc) -> Result<Vec<Value>, RpcError> {
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    // A list longer than this many pages is cut, rather than read forever.
    for _ in 0..20 {
        let answer = rpc
            .request(
                "model/list",
                json!({ "cursor": cursor, "includeHidden": false }),
            )
            .await?;
        models.extend(
            answer
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        cursor = answer
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(models)
}

/// What the daemon offers for a model list: each model with its levels,
/// and the default model and its level as the provider's defaults.
pub(crate) fn offer_of(models: &[Value]) -> Offer {
    let mut offer = Offer {
        new_session: true,
        ..Offer::default()
    };
    for model in models {
        let Some(id) = model.get("id").and_then(Value::as_str) else {
            continue;
        };
        let text = |key: &str| model.get(key).and_then(Value::as_str).map(str::to_owned);
        let efforts: Vec<ModelChoice> = model
            .get("supportedReasoningEfforts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|option| {
                let effort = option.get("reasoningEffort")?.as_str()?;
                Some(ModelChoice {
                    id: effort.to_owned(),
                    name: effort.to_owned(),
                    description: option
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    ..ModelChoice::default()
                })
            })
            .collect();
        let default_effort = text("defaultReasoningEffort");
        if model.get("isDefault").and_then(Value::as_bool) == Some(true) {
            offer.model = Some(id.to_owned());
            offer.effort.clone_from(&default_effort);
            offer.efforts.clone_from(&efforts);
        }
        offer.models.push(ModelChoice {
            id: id.to_owned(),
            name: text("displayName").unwrap_or_else(|| id.to_owned()),
            description: text("description").filter(|text| !text.is_empty()),
            efforts,
            default_effort,
        });
    }
    if offer.model.is_none()
        && let Some(first) = offer.models.first()
    {
        offer.model = Some(first.id.clone());
        offer.effort.clone_from(&first.default_effort);
        offer.efforts.clone_from(&first.efforts);
    }
    offer
}

/// The failure of a thread whose host's process ended under it.
pub(crate) fn agent_ended(name: &str) -> SessionFailure {
    crate::provider::acp::host::agent_ended(name)
}

/// Runs the Codex of a host until it ends, or until `stopped` fires. Once it
/// answered `initialize` and `account/read` found an account, `on_ready`
/// gets what its threads share.
pub async fn run_host(
    profile: &AgentProfile,
    launch: &Launch,
    account: AccountWatch,
    clock: StartClock,
    stopped: oneshot::Receiver<()>,
    on_ready: impl FnOnce(Arc<Live>) + Send + 'static,
) -> Result<(), SessionFailure> {
    clock.enter(Phase::Initialize);
    let mut connection = Connection::open(launch)?;
    connection.initialize(profile.name).await?;
    if !connection.signed_in(profile.name).await?.ready {
        return Err(SessionFailure {
            message: format!("{} is not signed in.", profile.name),
            cause: Some(FailureCause::SignInRequired),
        });
    }
    let live = Arc::new(Live {
        rpc: connection.rpc.clone(),
        name: profile.name,
        routes: thread::Routes::default(),
        models: tokio::sync::Mutex::new(None),
        ended: connection.ended.clone(),
    });
    on_ready(live.clone());
    let mut stopped = stopped;
    let mut ended = connection.ended.clone();
    loop {
        tokio::select! {
            _ = &mut stopped => return Ok(()),
            message = connection.incoming.recv() => match message {
                Some(message) => dispatch(&live, &account, message),
                None => break,
            },
            changed = ended.wait_for(|ended| *ended) => {
                if changed.is_ok() {
                    // What the reader handed over before the end still runs.
                    while let Ok(message) = connection.incoming.try_recv() {
                        dispatch(&live, &account, message);
                    }
                }
                break;
            }
        }
    }
    Err(connection.failed(profile.name, RpcError::ended()))
}

/// Hands what Codex sent unasked to the thread it names. A request of a
/// thread the host does not hold runs nothing.
fn dispatch(live: &Arc<Live>, account: &AccountWatch, message: Incoming) {
    match message {
        Incoming::Notification { method, params } => {
            if method == "account/updated" {
                let signed_in = params.get("authMode").is_some_and(|mode| !mode.is_null());
                (account.0)(signed_in);
                return;
            }
            if let Some(route) = live.routes.of(&params) {
                route.notify(&method, params);
            }
        }
        Incoming::Request { id, method, params } => {
            thread::request(live, id, &method, params);
        }
    }
}

/// Starts Codex for one short connection and reads whether it can run a
/// turn: its program exists, it answers, and it holds an account.
pub async fn probe(profile: &AgentProfile, launch: &Launch) -> Probe {
    if let Some(missing) = launch.program_missing() {
        return Probe::without_answer(ProviderState::RuntimeMissing, missing);
    }
    let asked = async {
        let connection = Connection::open(launch)?;
        connection.initialize(profile.name).await?;
        connection.signed_in(profile.name).await
    };
    let account = match tokio::time::timeout(PATIENCE, asked).await {
        Ok(Ok(account)) => account,
        Ok(Err(failure)) => {
            return Probe::without_answer(ProviderState::RuntimeMissing, failure.message);
        }
        Err(_) => {
            return Probe::without_answer(
                ProviderState::Unknown,
                "The agent did not answer in time.",
            );
        }
    };
    Probe {
        state: if account.ready {
            ProviderState::Ready
        } else {
            ProviderState::SignedOut
        },
        account: account.label.filter(|_| account.ready),
        detail: None,
        sign_ins: vec![SignInOption {
            id: SIGN_IN.to_owned(),
            name: "ChatGPT".to_owned(),
            description: Some("Sign in with your ChatGPT account in the browser.".to_owned()),
            start: SignInStart::Agent,
        }],
    }
}

/// How a sign-in ended.
pub enum SignInEnd {
    Finished(bool),
    Cancelled,
}

/// Runs ChatGPT's sign-in: `account/login/start` names the page where the
/// person signs in, which `on_page` gets, and `account/login/completed`
/// tells how it ended. A cancel calls `account/login/cancel` before the
/// process closes. The daemon never reads the tokens: Codex keeps them in
/// its home.
pub async fn sign_in(
    launch: &Launch,
    name: &str,
    on_page: impl Fn(String) + Send + 'static,
    cancelled: oneshot::Receiver<()>,
) -> Result<SignInEnd, String> {
    let mut connection = Connection::open(launch).map_err(|failure| failure.message)?;
    connection
        .initialize(name)
        .await
        .map_err(|failure| failure.message)?;
    let started = connection
        .rpc
        .request("account/login/start", json!({ "type": "chatgpt" }))
        .await
        .map_err(|error| short(error.message))?;
    let login = started
        .get("loginId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(page) = started
        .get("authUrl")
        .and_then(Value::as_str)
        .filter(|page| page.starts_with("https://") || page.starts_with("http://"))
    {
        on_page(page.to_owned());
    }
    let mut cancelled = cancelled;
    loop {
        tokio::select! {
            _ = &mut cancelled => {
                if let Some(login) = &login {
                    let cancel = connection
                        .rpc
                        .request("account/login/cancel", json!({ "loginId": login }));
                    tokio::time::timeout(EXIT_PATIENCE, cancel).await.ok();
                }
                return Ok(SignInEnd::Cancelled);
            }
            message = connection.incoming.recv() => match message {
                Some(Incoming::Notification { method, params })
                    if method == "account/login/completed" =>
                {
                    let ours = match (&login, params.get("loginId").and_then(Value::as_str)) {
                        (Some(login), Some(named)) => login == named,
                        _ => true,
                    };
                    if ours {
                        let success = params.get("success").and_then(Value::as_bool) == Some(true);
                        return Ok(SignInEnd::Finished(success));
                    }
                }
                Some(Incoming::Request { id, .. }) => {
                    // A sign-in asks nothing of the daemon.
                    connection.rpc.respond_error(&id, METHOD_NOT_FOUND, "Not served.");
                }
                Some(Incoming::Notification { .. }) => {}
                None => return Ok(SignInEnd::Finished(false)),
            },
        }
    }
}

/// Reads the models and the reasoning levels the account offers, with
/// `model/list`: no thread opens.
pub async fn read_offer(launch: &Launch, name: &str) -> Result<Offer, SessionFailure> {
    let connection = Connection::open(launch)?;
    connection.initialize(name).await?;
    if !connection.signed_in(name).await?.ready {
        return Err(SessionFailure {
            message: format!("{name} is not signed in."),
            cause: Some(FailureCause::SignInRequired),
        });
    }
    let models = list_models(&connection.rpc)
        .await
        .map_err(|error| connection.failed(name, error))?;
    Ok(offer_of(&models))
}

/// Whether `program` is Codex: it answers `app-server --help`. A program the
/// user set that does not is refused before a host starts it.
pub async fn answers_app_server(program: &Path) -> bool {
    let checked = tokio::process::Command::new(program)
        .args(["app-server", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    matches!(
        tokio::time::timeout(Duration::from_secs(10), checked).await,
        Ok(Ok(status)) if status.success()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offer_keeps_each_model_with_its_levels_and_the_default() {
        let models = vec![
            json!({
                "id": "gpt-fast", "displayName": "GPT fast", "description": "",
                "isDefault": false, "defaultReasoningEffort": "low",
                "supportedReasoningEfforts": [
                    { "reasoningEffort": "low", "description": "Quick" },
                    { "reasoningEffort": "high", "description": "Deep" },
                ],
            }),
            json!({
                "id": "gpt-smart", "displayName": "GPT smart", "description": "Smart",
                "isDefault": true, "defaultReasoningEffort": "medium",
                "supportedReasoningEfforts": [{ "reasoningEffort": "medium", "description": "" }],
            }),
        ];
        let offer = offer_of(&models);
        assert!(offer.new_session);
        assert_eq!(offer.model.as_deref(), Some("gpt-smart"));
        assert_eq!(offer.effort.as_deref(), Some("medium"));
        assert_eq!(offer.models.len(), 2);
        assert_eq!(offer.models[0].name, "GPT fast");
        assert_eq!(offer.models[0].description, None);
        assert_eq!(offer.models[0].efforts.len(), 2);
        assert_eq!(offer.models[0].default_effort.as_deref(), Some("low"));
        assert_eq!(offer.efforts.len(), 1);
    }

    #[test]
    fn an_account_is_ready_when_one_is_signed_in_or_none_is_needed() {
        let signed = Account::of(&json!({
            "account": { "type": "chatgpt", "email": "a@b.c", "planType": "plus" },
            "requiresOpenaiAuth": true,
        }));
        assert!(signed.ready);
        assert_eq!(signed.label.as_deref(), Some("ChatGPT plus"));
        assert!(!Account::of(&json!({ "account": null, "requiresOpenaiAuth": true })).ready);
        assert!(Account::of(&json!({ "account": null, "requiresOpenaiAuth": false })).ready);
    }

    #[test]
    fn a_failure_names_the_cause_codex_gives() {
        let failure = SessionFailure::from(RpcError {
            message: "You've hit your usage limit.".to_owned(),
            data: Some(json!({ "codexErrorInfo": "usageLimitExceeded" })),
            ended: false,
        });
        assert_eq!(failure.cause, Some(FailureCause::UsageLimit));
        assert_eq!(
            cause_of(Some(&json!("unauthorized"))),
            Some(FailureCause::SignInRequired)
        );
        assert_eq!(cause_of(Some(&json!({ "httpConnectionFailed": {} }))), None);
    }
}
