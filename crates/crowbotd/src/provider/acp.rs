use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AuthCapabilities, AuthMethod, AuthState, AuthStatusRequest, AuthenticateRequest,
    CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock, Implementation,
    InitialSessionConfigOption, InitializeRequest, McpServer, McpServerStdio, Meta,
    NewSessionRequest, PermissionOptionKind, PromptRequest, RequestPermissionOutcome,
    RequestPermissionRequest, ResumeSessionRequest, SelectedPermissionOutcome, SessionConfigId,
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOption, SessionConfigSelectOptions, SessionId, SessionModeId,
    SessionModeState, SessionOptionsRequest, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionModeRequest, StopReason, SystemPrompt, TextContent, ToolCallContent,
    ToolCallLocation, ToolCallStatus, ToolCallUpdateFields, ToolKind as AgentToolKind,
};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, Error, ErrorCode, UntypedMessage,
};
use crowbot_protocol::{
    APPROVAL_TARGET_BYTES, Cost, Event, FailureCause, ModelChoice, PermissionLevel, ProviderState,
    TOOL_INPUT_BYTES, TOOL_OUTPUT_BYTES, ToolKind, ToolStatus, TurnEnd, cut_text,
};

use crate::approval::Request;
use crate::mcp::{SERVER_NAME, ServerCommand};
use crate::provider::start_clock::{Phase, StartClock};
use crate::tools::Registry;
use host::{HostLease, Live, Route};
use serde_json::{Map, Value};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

pub mod host;

/// What the daemon knows about a provider before it starts its agent.
pub struct AgentProfile {
    /// The name a person reads.
    pub name: &'static str,
    /// The arguments and the environment the agent gets after the ones of
    /// its program.
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub session_meta: Option<Map<String, Value>>,
    /// The session mode in which the agent asks before each gated tool call.
    /// A session that cannot be put in it does not start.
    pub session_mode: Option<&'static str>,
    /// The mode an agent that reports no session mode starts in, from its
    /// arguments. A session that reports moving out of it is stopped.
    pub started_mode: Option<&'static str>,
    /// The sign-in method the agent wants named before it opens a session.
    pub session_auth: Option<&'static str>,
    /// The sign-in methods that take a key: the daemon never offers them.
    pub hidden_sign_ins: &'static [&'static str],
    /// The request that names the page where a person finishes a sign-in
    /// the agent runs. Such an agent opens no browser itself.
    pub sign_in_page: Option<&'static str>,
    /// The folders the agent needs, which the daemon makes before each start.
    pub folders: Vec<PathBuf>,
    /// The files the daemon writes before each start, with their content.
    pub files: Vec<(PathBuf, String)>,
    /// The files and folders the daemon removes before each start.
    pub removed: Vec<PathBuf>,
    /// Where a permission request names the folder its command runs in.
    pub command_folder: CommandFolder,
    /// The agent sends what a shell command prints in the
    /// `_meta.terminal_output_delta.data` of its updates, one append at a
    /// time, and not in `content` (ChatGPT, `docs/harness-providers.md` A6).
    pub printed_output: bool,
}

/// Where an agent names the folder of a command it asks to run, in a field
/// the agent sets and the model does not write. The floors read a relative
/// path from it as well as from the bot's folder; allow rules, which once
/// needed it (decision D3), are retired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandFolder {
    /// The agent names none. No provider names one in its request (`docs/harness-providers.md`, A9).
    Unnamed,
    /// `rawInput.cwd` of the request: the form a custom agent, started with
    /// `--agent`, uses.
    RequestCwd,
}

impl AgentProfile {
    pub fn generic() -> Self {
        Self {
            name: "Custom agent",
            args: Vec::new(),
            env: BTreeMap::new(),
            session_meta: None,
            session_mode: None,
            started_mode: None,
            session_auth: None,
            hidden_sign_ins: &[],
            sign_in_page: None,
            folders: Vec::new(),
            files: Vec::new(),
            removed: Vec::new(),
            command_folder: CommandFolder::RequestCwd,
            printed_output: false,
        }
    }

    /// Writes what the agent reads at its start.
    pub fn prepare(&self) -> std::io::Result<()> {
        for folder in &self.folders {
            crate::private::create_folder(folder)?;
        }
        for (path, content) in &self.files {
            if let Some(folder) = path.parent() {
                crate::private::create_folder(folder)?;
            }
            crate::private::write(path, content)?;
        }
        for path in &self.removed {
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
            match removed {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }
}

/// The command that starts an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl Launch {
    pub fn of(program: PathBuf) -> Self {
        Self {
            program,
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    /// Reads a command line, or the JSON form with `command`, `args`, and `env`.
    pub fn parse(command: &str) -> Result<Self, String> {
        let config = AcpAgent::from_str(command)
            .map_err(|error| error.to_string())?
            .into_config();
        Ok(Self {
            program: config.command().to_owned(),
            args: config.arguments().to_vec(),
            env: config.environment().clone(),
        })
    }

    #[must_use]
    pub fn with(mut self, profile: &AgentProfile) -> Self {
        self.args.extend(profile.args.iter().cloned());
        self.env.extend(profile.env.clone());
        self
    }

    /// The agent ends with the daemon: on Unix it starts under the daemon's
    /// guard (`lifetime.rs`).
    fn agent(&self) -> AcpAgent {
        let (program, args) = crate::lifetime::guarded(&self.program, &self.args);
        AcpAgent::new(
            AcpAgentConfig::new(program)
                .args(args)
                .envs(self.env.clone()),
        )
    }

    /// Why the system would not start the program, or `None` when it would
    /// find it: a path as it is written, a bare name in the folders of `PATH`
    /// and next to the daemon. On Unix a file with no execute bit is skipped,
    /// as the system skips it, and named when no other file is found.
    pub fn program_missing(&self) -> Option<String> {
        let program = self.program.as_path();
        let mut not_runnable = None;
        let mut found = |folder: &Path| {
            let path = folder.join(program);
            let windows_exe =
                (cfg!(windows) && path.extension().is_none()).then(|| path.with_extension("exe"));
            [Some(path), windows_exe]
                .into_iter()
                .flatten()
                .filter(|path| path.is_file())
                .any(|path| {
                    let runs = runnable(&path);
                    if !runs {
                        not_runnable.get_or_insert(path);
                    }
                    runs
                })
        };
        let exists = if program.components().count() > 1 {
            found(Path::new(""))
        } else {
            let path = self
                .env
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
                .map(|(_, value)| value.into())
                .or_else(|| std::env::var_os("PATH"))
                .unwrap_or_default();
            let beside = std::env::current_exe()
                .ok()
                .and_then(|daemon| daemon.parent().map(Path::to_owned));
            std::env::split_paths(&path)
                .chain(beside)
                .any(|folder| found(&folder))
        };
        if exists {
            return None;
        }
        let program = self.program.display();
        Some(match not_runnable {
            Some(path) => format!(
                "The program `{program}` was not found on this computer: no execute permission on {}.",
                path.display()
            ),
            None => format!("The program `{program}` was not found on this computer."),
        })
    }
}

/// Whether a file may run as a program: on Unix, one of its execute bits is
/// set.
#[cfg(unix)]
fn runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn runnable(_path: &Path) -> bool {
    true
}

fn client_info() -> Implementation {
    Implementation::new("crowbot", env!("CARGO_PKG_VERSION"))
}

/// How long an agent gets to start and tell its sign-in state.
const PROBE_PATIENCE: Duration = Duration::from_secs(60);
/// How long an agent that pushes its sign-in state gets to push it.
const STATUS_PATIENCE: Duration = Duration::from_secs(8);
/// How long an agent gets to accept the sign-in it already holds.
const SESSION_AUTH_PATIENCE: Duration = Duration::from_secs(30);
const PROBE_DETAIL_BYTES: usize = 300;

/// The longest failure text a turn keeps from an agent's error.
const FAILURE_BYTES: usize = 4 << 10;
const STATUS_UPDATES: [&str; 2] = ["_auth/status_update", "auth/status_update"];

/// The agent's own sign-in, as a command to run: the agent command followed by
/// the arguments of a sign-in method of the `terminal` kind.
#[derive(Clone)]
pub struct SignInCommand {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
}

#[derive(Clone)]
pub enum SignInStart {
    /// The daemon runs the command and reads its exit status.
    Command(SignInCommand),
    /// The agent runs the sign-in when it is asked to authenticate.
    Agent,
}

#[derive(Clone)]
pub struct SignInOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub start: SignInStart,
}

/// What an agent tells about itself with no session.
pub struct Probe {
    pub state: ProviderState,
    /// The label of the signed-in account, such as the name of a plan. The
    /// rest of what the agent tells about the account is dropped here.
    pub account: Option<String>,
    pub detail: Option<String>,
    pub sign_ins: Vec<SignInOption>,
}

impl Probe {
    pub fn without_answer(state: ProviderState, detail: impl Into<String>) -> Self {
        Self {
            state,
            account: None,
            detail: Some(short(detail.into())),
            sign_ins: Vec::new(),
        }
    }
}

fn short(mut detail: String) -> String {
    cut_text(&mut detail, PROBE_DETAIL_BYTES);
    detail
}

type Status = (ProviderState, Option<String>, Option<String>);

/// What an agent pushes about its sign-in, with no request: the state, and the
/// label of the account.
fn pushed_status(message: &UntypedMessage) -> Option<Status> {
    if !STATUS_UPDATES.contains(&message.method.as_str()) {
        return None;
    }
    let status = message.params.get("authStatus")?;
    let label = status
        .get("label")
        .and_then(Value::as_str)
        .map(|label| short(label.to_owned()));
    match status.get("kind")?.as_str()? {
        "none" => Some((ProviderState::SignedOut, None, None)),
        _ => Some((ProviderState::Ready, label, None)),
    }
}

fn sign_in_options(
    profile: &AgentProfile,
    launch: &Launch,
    methods: Vec<AuthMethod>,
) -> Vec<SignInOption> {
    methods
        .into_iter()
        .filter_map(|method| match method {
            AuthMethod::Terminal(terminal) => Some(SignInOption {
                id: terminal.id.0.to_string(),
                name: terminal.name,
                description: terminal.description,
                start: SignInStart::Command(SignInCommand {
                    program: launch.program.clone(),
                    arguments: launch.args.iter().cloned().chain(terminal.args).collect(),
                    // What the profile sets, such as the home the daemon
                    // owns, wins over what the agent asks for its sign-in.
                    environment: terminal.env.into_iter().chain(launch.env.clone()).collect(),
                }),
            }),
            AuthMethod::Agent(agent) => Some(SignInOption {
                id: agent.id.0.to_string(),
                name: agent.name,
                description: agent.description,
                start: SignInStart::Agent,
            }),
            _ => None,
        })
        .filter(|option| !profile.hidden_sign_ins.contains(&option.id.as_str()))
        .collect()
}

async fn asked_status(connection: &ConnectionTo<Agent>) -> Status {
    let status = connection
        .send_request(AuthStatusRequest::new())
        .block_task()
        .await;
    match status {
        Ok(status) => {
            let account = status
                .accounts
                .iter()
                .find(|account| account.active == Some(true))
                .or(status.accounts.first())
                .map(|account| account.label.clone());
            match status.state {
                AuthState::Authenticated | AuthState::NotRequired => {
                    (ProviderState::Ready, account, None)
                }
                AuthState::Unauthenticated => (ProviderState::SignedOut, None, None),
                _ => (
                    ProviderState::Unknown,
                    None,
                    Some("The agent could not read its own sign-in.".to_owned()),
                ),
            }
        }
        Err(error) => (
            ProviderState::Unknown,
            None,
            Some(short(failure_message(&error))),
        ),
    }
}

/// Starts the agent for one short connection and reads whether it can run a
/// turn: its program exists, it answers, and it reports a sign-in. `signed_in`
/// tells that a sign-in started from the daemon ended well: an agent that
/// reports nothing is then asked to accept the sign-in it holds.
pub async fn probe(profile: &AgentProfile, launch: &Launch, signed_in: bool) -> Probe {
    if let Some(missing) = launch.program_missing() {
        return Probe::without_answer(ProviderState::RuntimeMissing, missing);
    }
    let (pushed, mut pushes) = tokio::sync::mpsc::unbounded_channel();
    let session_auth = profile.session_auth;
    let asked = Client
        .v1()
        .on_receive_notification(
            async move |message: UntypedMessage, _connection| {
                if let Some(status) = pushed_status(&message) {
                    pushed.send(status).ok();
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(
            launch.agent(),
            |connection: ConnectionTo<Agent>| async move {
                let capabilities =
                    ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true));
                let initialized = connection
                    .send_request(
                        InitializeRequest::new(ProtocolVersion::V1)
                            .client_capabilities(capabilities)
                            .client_info(client_info()),
                    )
                    .block_task()
                    .await?;
                let agent = &initialized.agent_capabilities;
                let pushes_status = agent
                    .meta
                    .as_ref()
                    .is_some_and(|meta| meta.contains_key("authStatus"));
                let status = if agent.auth.status.is_some() {
                    Some(asked_status(&connection).await)
                } else if pushes_status {
                    tokio::time::timeout(STATUS_PATIENCE, pushes.recv())
                        .await
                        .ok()
                        .flatten()
                } else if let Some(method) = session_auth {
                    let accepted = signed_in
                        && matches!(
                            tokio::time::timeout(
                                SESSION_AUTH_PATIENCE,
                                connection
                                    .send_request(AuthenticateRequest::new(method))
                                    .block_task(),
                            )
                            .await,
                            Ok(Ok(_))
                        );
                    let state = if accepted {
                        ProviderState::Ready
                    } else {
                        ProviderState::SignedOut
                    };
                    Some((state, None, None))
                } else {
                    None
                };
                Ok((initialized.auth_methods, status))
            },
        );
    let (methods, status) = match tokio::time::timeout(PROBE_PATIENCE, asked).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) => {
            return Probe::without_answer(ProviderState::RuntimeMissing, failure_message(&error));
        }
        Err(_) => {
            return Probe::without_answer(
                ProviderState::Unknown,
                "The agent did not answer in time.",
            );
        }
    };
    let (state, account, detail) = status.unwrap_or((
        ProviderState::Unknown,
        None,
        Some("The agent does not tell whether it is signed in.".to_owned()),
    ));
    Probe {
        state,
        account,
        detail,
        sign_ins: sign_in_options(profile, launch, methods),
    }
}

/// How often, and how many times, an agent is asked for its sign-in page.
const SIGN_IN_PAGE_INTERVAL: Duration = Duration::from_millis(300);
const SIGN_IN_PAGE_TRIES: u32 = 40;

/// Asks the agent to run one of its own sign-ins, and waits until it ends.
/// When the agent names the page where the person signs in, through the
/// request `page_request`, `on_page` gets its address. Dropping the call
/// closes the agent, and the sign-in with it.
pub async fn authenticate(
    launch: &Launch,
    method: &str,
    page_request: Option<&'static str>,
    on_page: impl Fn(String) + Send + 'static,
) -> Result<(), String> {
    let method = method.to_owned();
    Client
        .v1()
        .connect_with(
            launch.agent(),
            |connection: ConnectionTo<Agent>| async move {
                let capabilities =
                    ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true));
                connection
                    .send_request(
                        InitializeRequest::new(ProtocolVersion::V1)
                            .client_capabilities(capabilities)
                            .client_info(client_info()),
                    )
                    .block_task()
                    .await?;
                let signing_in = connection
                    .send_request(AuthenticateRequest::new(method))
                    .block_task();
                let naming = async {
                    if let Some(request) = page_request {
                        for _ in 0..SIGN_IN_PAGE_TRIES {
                            tokio::time::sleep(SIGN_IN_PAGE_INTERVAL).await;
                            let asked = UntypedMessage::new(request, Map::new())?;
                            let answer = connection.send_request(asked).block_task().await;
                            if let Some(page) = answer.ok().as_ref().and_then(sign_in_page) {
                                on_page(page);
                                break;
                            }
                        }
                    }
                    std::future::pending::<Result<(), Error>>().await
                };
                // The page is polled first: when its answer and the end of the
                // sign-in arrive together, the answers are handed out in the
                // order the agent sent them, so the page is already there and
                // reaches the clients before the end does.
                tokio::select! {
                    biased;
                    failed = naming => failed,
                    signed_in = signing_in => signed_in.map(|_| ()),
                }
            },
        )
        .await
        .map_err(|error| short(failure_message(&error)))
}

/// The address of a sign-in page, as an agent names it. Only a secure web
/// address is kept: a client opens it in the browser.
fn sign_in_page(answer: &Value) -> Option<String> {
    let page = answer.get("auth_url")?.as_str()?;
    page.starts_with("https://").then(|| page.to_owned())
}

/// The models and the reasoning levels a session offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offer {
    pub models: Vec<ModelChoice>,
    pub model: Option<String>,
    pub efforts: Vec<ModelChoice>,
    pub effort: Option<String>,
    /// The session is new: what it stands on is what the provider chose.
    pub new_session: bool,
}

/// The handoff of a conversation's stored events, read only when the agent
/// refuses to resume the conversation's session and a new one replaces it.
pub type LostSessionHandoff = Box<dyn FnOnce() -> Option<String> + Send>;

pub struct SessionConfig {
    pub cwd: PathBuf,
    /// The provider session to resume, and the handoff its replacement reads
    /// when the agent refuses it.
    pub resume: Option<(String, LostSessionHandoff)>,
    /// The bot's instructions and the sections the daemon adds to them
    /// (`prompt.rs`). Over ACP they reach the agent whole, as the system
    /// prompt of the session, or at the start of its first prompt when the
    /// agent takes no system prompt; Codex takes the two apart.
    pub system_prompt: crate::prompt::SessionPrompt,
    /// The daemon's MCP server for this session: the bridge to its endpoint.
    pub mcp: Option<ServerCommand>,
    /// The daemon's tools, to name the effect of a call to one of them.
    pub tools: Arc<Registry>,
    /// The daemon's tools a host answers in the daemon, for a session with
    /// no bridge (`mcp` is then `None`): Codex's dynamic tools.
    pub dynamic: Option<Arc<crate::mcp::ToolSession>>,
    /// The model the session runs on. `None` keeps the agent's default.
    pub model: Option<String>,
    /// The reasoning level. `None` keeps the agent's default.
    pub effort: Option<String>,
    /// The bot's permission level when the session opens: the values a
    /// Codex thread starts or resumes with (each prompt carries the level
    /// of its turn). An ACP agent's mode does not depend on it.
    pub level: PermissionLevel,
    /// Times the phases of the start (`start_clock.rs`).
    pub clock: StartClock,
}

pub enum AgentEvent {
    Started {
        provider_session_id: String,
    },
    Event(Event),
    Offer(Offer),
    /// The bot's model is not offered: the session runs on the agent's default.
    ModelUnavailable {
        model: String,
    },
    /// The size of the context and the cumulative cost of the session, as
    /// the agent last reported them (`UsageUpdate`).
    Usage {
        used: u64,
        size: u64,
        cost: Option<Cost>,
    },
    /// The tokens of the turn, which the answer to its prompt carried.
    TurnTokens {
        input: u64,
        output: u64,
        total: u64,
    },
    ApprovalNeeded {
        tool_call_id: String,
        title: Option<String>,
        request: Request,
        reply: oneshot::Sender<ApprovalAnswer>,
    },
    /// The agent asked for an approval that the daemon cannot grant, because the
    /// request offers no allow-once option. It was declined at once.
    ApprovalRefused {
        tool_call_id: String,
        title: Option<String>,
    },
    /// The agent asked to call a daemon tool. The conversation allows it
    /// unless no turn runs or a stop is asked: the daemon gates the call
    /// where it runs the tool (decision D1).
    DaemonToolRequested {
        tool_call_id: String,
        title: Option<String>,
        reply: oneshot::Sender<ApprovalAnswer>,
    },
}

pub enum SessionCommand {
    /// A message, after what the session must read first: what was said in
    /// the conversation with another provider.
    Prompt {
        text: String,
        handoff: Option<String>,
        /// What changed in the sections of the system prompt since the
        /// session last saw them (`prompt.rs`), read before the text.
        note: Option<String>,
        /// The bot's permission level, read from its record when the
        /// prompt leaves: a Codex turn starts with that level's values.
        level: PermissionLevel,
    },
    /// Asks the agent to end the running turn, then answers the approvals that
    /// waited as cancelled, in that order: an agent that reads its cancelled
    /// requests already knows that the turn is stopping. The turn still ends
    /// through the answer to its prompt, with the stop reason the agent gives.
    Cancel {
        approvals: Vec<oneshot::Sender<ApprovalAnswer>>,
    },
}

/// What the daemon answers to a permission request.
pub enum ApprovalAnswer {
    Allow,
    Decline,
    /// The turn was stopped while the request waited.
    Cancel,
}

pub struct SessionFailure {
    pub message: String,
    pub cause: Option<FailureCause>,
}

impl SessionFailure {
    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: None,
        }
    }
}

impl From<Error> for SessionFailure {
    fn from(error: Error) -> Self {
        Self {
            cause: failure_cause(&error),
            message: failure_message(&error),
        }
    }
}

fn choice(option: &SessionConfigSelectOption) -> ModelChoice {
    ModelChoice {
        id: option.value.0.to_string(),
        name: option.name.clone(),
        description: option.description.clone(),
        ..ModelChoice::default()
    }
}

fn choices(options: &SessionConfigSelectOptions) -> Vec<ModelChoice> {
    match options {
        SessionConfigSelectOptions::Ungrouped(options) => options.iter().map(choice).collect(),
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter().map(choice))
            .collect(),
        _ => Vec::new(),
    }
}

/// The option of a category, with its choices and the one it stands on.
fn select_of(
    options: &[SessionConfigOption],
    category: &SessionConfigOptionCategory,
) -> Option<(SessionConfigId, Vec<ModelChoice>, String)> {
    let option = options
        .iter()
        .find(|option| option.category.as_ref() == Some(category))?;
    match &option.kind {
        SessionConfigKind::Select(select) => Some((
            option.id.clone(),
            choices(&select.options),
            select.current_value.0.to_string(),
        )),
        _ => None,
    }
}

fn offer_of(options: &[SessionConfigOption], new_session: bool) -> Offer {
    let (models, model) = select_of(options, &SessionConfigOptionCategory::Model)
        .map_or((Vec::new(), None), |(_, choices, current)| {
            (choices, Some(current))
        });
    let (efforts, effort) = select_of(options, &SessionConfigOptionCategory::ThoughtLevel)
        .map_or((Vec::new(), None), |(_, choices, current)| {
            (choices, Some(current))
        });
    Offer {
        models,
        model,
        efforts,
        effort,
        new_session,
    }
}

/// The option to set so that the session stands on `wanted`, when it does
/// not yet. `Err` means the agent does not offer that choice.
fn choice_to_set(
    options: &[SessionConfigOption],
    category: &SessionConfigOptionCategory,
    wanted: &str,
) -> Result<Option<SessionConfigId>, ()> {
    let (id, choices, current) = select_of(options, category).ok_or(())?;
    if !choices.iter().any(|choice| choice.id == wanted) {
        return Err(());
    }
    Ok((current != wanted).then_some(id))
}

/// Names the sign-in method to an agent that wants it before each session.
/// Without a sign-in started from the daemon, the agent is not asked: it
/// would start a sign-in of its own in the middle of a turn.
async fn accept_sign_in(
    connection: &ConnectionTo<Agent>,
    profile: &AgentProfile,
    signed_in: bool,
) -> Result<(), Error> {
    let Some(method) = profile.session_auth else {
        return Ok(());
    };
    if !signed_in {
        return Err(Error::auth_required());
    }
    let accepted = tokio::time::timeout(
        SESSION_AUTH_PATIENCE,
        connection
            .send_request(AuthenticateRequest::new(method))
            .block_task(),
    )
    .await;
    match accepted {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(Error::auth_required()),
    }
}

/// Reads the models and the reasoning levels an agent offers: one session is
/// opened in `cwd`, with no prompt, and closed. The levels of a model are
/// often its own, so the session is moved to each model in turn and the
/// levels it then offers are kept on that model.
pub async fn read_offer(
    profile: AgentProfile,
    launch: &Launch,
    cwd: PathBuf,
    signed_in: bool,
) -> Result<Offer, SessionFailure> {
    Client
        .v1()
        .connect_with(
            launch.agent(),
            |connection: ConnectionTo<Agent>| async move {
                connection
                    .send_request(
                        InitializeRequest::new(ProtocolVersion::V1).client_info(client_info()),
                    )
                    .block_task()
                    .await?;
                accept_sign_in(&connection, &profile, signed_in).await?;
                let mut request = NewSessionRequest::new(cwd);
                request.meta = profile.session_meta;
                let created = connection.send_request(request).block_task().await?;
                let options = created.config_options.unwrap_or_default();
                let mut offer = offer_of(&options, true);
                let Some((model_option, _, current)) =
                    select_of(&options, &SessionConfigOptionCategory::Model)
                else {
                    return Ok(offer);
                };
                let mut levels = vec![(
                    current,
                    select_of(&options, &SessionConfigOptionCategory::ThoughtLevel),
                )];
                let others: Vec<String> = offer
                    .models
                    .iter()
                    .map(|model| model.id.clone())
                    .filter(|id| *id != levels[0].0)
                    .collect();
                for id in others {
                    // A model the agent will not move to keeps the levels of
                    // the provider.
                    let set = connection
                        .send_request(SetSessionConfigOptionRequest::new(
                            created.session_id.clone(),
                            model_option.clone(),
                            SessionConfigOptionValue::value_id(id.clone()),
                        ))
                        .block_task()
                        .await;
                    if let Ok(set) = set {
                        let found = select_of(
                            &set.config_options,
                            &SessionConfigOptionCategory::ThoughtLevel,
                        );
                        levels.push((id, found));
                    }
                }
                for (id, found) in levels {
                    if let (Some(model), Some((_, efforts, current))) =
                        (offer.models.iter_mut().find(|model| model.id == id), found)
                    {
                        model.efforts = efforts;
                        model.default_effort = Some(current);
                    }
                }
                Ok(offer)
            },
        )
        .await
        .map_err(SessionFailure::from)
}

/// The config options a new session of `cwd` starts on, that set the bot's
/// model and reasoning level, for an agent that takes them in `session/new`
/// (the "Session options" proposal), with the options a new session stands
/// on with none. The options are read once per host.
async fn initial_options(
    live: &Live,
    cwd: &Path,
    wanted: &[(Option<String>, SessionConfigOptionCategory)],
) -> Option<(Vec<InitialSessionConfigOption>, Vec<SessionConfigOption>)> {
    live.capabilities.options.as_ref()?;
    if wanted.iter().all(|(value, _)| value.is_none()) {
        return None;
    }
    let mut cached = live.options.lock().await;
    if cached.is_none() {
        let answer = live
            .connection
            .send_request(SessionOptionsRequest::new(cwd.to_owned()))
            .block_task()
            .await
            .ok()?;
        *cached = Some(answer.config_options.unwrap_or_default());
    }
    let options = cached.clone().unwrap_or_default();
    let initial: Vec<InitialSessionConfigOption> = wanted
        .iter()
        .filter_map(|(value, category)| {
            let value = value.as_ref()?;
            let (id, choices, _) = select_of(&options, category)?;
            choices.iter().any(|choice| choice.id == *value).then(|| {
                InitialSessionConfigOption::new(
                    id,
                    SessionConfigOptionValue::value_id(value.clone()),
                )
            })
        })
        .collect();
    (!initial.is_empty()).then_some((initial, options))
}

/// A session open on its host: dropping it forgets its route and, when the
/// agent can, closes it there, with `session/close`. The host itself goes
/// on for its other sessions. A route that a later start of the same
/// session took over is that start's: it is neither forgotten nor closed.
struct OpenSession {
    live: Arc<Live>,
    id: SessionId,
    route: Arc<Route>,
    /// Whether the agent holds the session, so that dropping it closes it.
    close: bool,
}

impl OpenSession {
    /// Takes the session's route on the host.
    fn hold(live: &Arc<Live>, id: SessionId, route: &Arc<Route>) -> Self {
        live.routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.0.to_string(), route.clone());
        Self {
            live: live.clone(),
            id,
            route: route.clone(),
            close: true,
        }
    }
}

impl Drop for OpenSession {
    fn drop(&mut self) {
        let owned = {
            let mut routes = self
                .live
                .routes
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let owned = routes
                .get(self.id.0.as_ref())
                .is_some_and(|route| Arc::ptr_eq(route, &self.route));
            if owned {
                routes.remove(self.id.0.as_ref());
            }
            owned
        };
        if owned && self.close {
            close_session(&self.live, self.id.clone());
        }
    }
}

/// Closes a session on its host, when the agent can.
fn close_session(live: &Live, id: SessionId) {
    if live.capabilities.close.is_some() {
        live.connection
            .send_request(CloseSessionRequest::new(id))
            .detach();
    }
}

/// The failure of a request to the agent: when the agent's process ended
/// meanwhile, the failure says so.
async fn request_failed(live: &Live, error: Error) -> SessionFailure {
    if ended_within(live).await {
        host::agent_ended(live.profile.name)
    } else {
        SessionFailure::from(error)
    }
}

/// Whether the agent's process ends within `ENDED_PATIENCE`: a request that
/// failed because the process ended fails a little before the host sees the
/// end.
async fn ended_within(live: &Live) -> bool {
    tokio::time::timeout(host::ENDED_PATIENCE, live.ended())
        .await
        .is_ok()
}

type Opened = (
    OpenSession,
    Option<SessionModeState>,
    Option<Vec<SessionConfigOption>>,
);

/// Why a session did not open.
enum OpenFailure {
    /// The agent answered the request with an error, or the request failed.
    Refused(Error),
    /// The agent does not advertise `session/resume`.
    CannotResume,
    /// The agent's process ended before it answered.
    Ended,
}

impl std::fmt::Display for OpenFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(error) => write!(formatter, "{error}"),
            Self::CannotResume => formatter.write_str("it cannot resume a session"),
            Self::Ended => formatter.write_str("its process ended"),
        }
    }
}

/// What a request that opens a session of the host carries.
struct Opening<'a> {
    live: &'a Arc<Live>,
    route: &'a Arc<Route>,
    cwd: PathBuf,
    system_prompt: Option<SystemPrompt>,
    mcp_servers: Vec<McpServer>,
    initial: Vec<InitialSessionConfigOption>,
}

impl Opening<'_> {
    /// Resumes the provider session `id` in the host.
    async fn resume(&self, id: &str) -> Result<Opened, OpenFailure> {
        if self.live.capabilities.resume.is_none() {
            return Err(OpenFailure::CannotResume);
        }
        // The updates of a resumed session may come before its answer; a
        // session stopped while the agent resumes it is closed there.
        let mut open = OpenSession::hold(self.live, SessionId::new(id.to_owned()), self.route);
        let mut request = ResumeSessionRequest::new(open.id.clone(), self.cwd.clone());
        request.meta.clone_from(&self.live.profile.session_meta);
        request.system_prompt.clone_from(&self.system_prompt);
        request.mcp_servers.clone_from(&self.mcp_servers);
        request.config_options.clone_from(&self.initial);
        match self
            .live
            .connection
            .send_request(request)
            .block_task()
            .await
        {
            Ok(resumed) => Ok((open, resumed.modes, resumed.config_options)),
            Err(error) => {
                // A session the agent refused is not its to close.
                open.close = false;
                Err(OpenFailure::Refused(error))
            }
        }
    }

    /// Opens a new session in the host.
    async fn create(&self) -> Result<Opened, OpenFailure> {
        let mut request = NewSessionRequest::new(self.cwd.clone());
        request.meta.clone_from(&self.live.profile.session_meta);
        request.system_prompt.clone_from(&self.system_prompt);
        request.mcp_servers.clone_from(&self.mcp_servers);
        request.config_options.clone_from(&self.initial);
        // The request runs on a task of its own, so that a session the agent
        // opens after this one stopped is closed, not left behind.
        let (answer, created) = oneshot::channel();
        let requester = self.live.connection.clone();
        let orphans = self.live.clone();
        tokio::spawn(async move {
            let result = requester.send_request(request).block_task().await;
            if let Err(Ok(created)) = answer.send(result) {
                close_session(&orphans, created.session_id);
            }
        });
        match created.await {
            Ok(Ok(created)) => Ok((
                OpenSession::hold(self.live, created.session_id, self.route),
                created.modes,
                created.config_options,
            )),
            Ok(Err(error)) => Err(OpenFailure::Refused(error)),
            Err(_) => Err(OpenFailure::Ended),
        }
    }
}

/// Runs one session on its host: opens it, or resumes it, then sends each
/// prompt the conversation gives, until the conversation drops it, the
/// agent fails it, or the host's agent ends.
pub async fn run_session(
    lease: HostLease,
    config: SessionConfig,
    first: Vec<SessionCommand>,
    mut commands: UnboundedReceiver<SessionCommand>,
    events: UnboundedSender<AgentEvent>,
) -> Result<(), SessionFailure> {
    let SessionConfig {
        cwd,
        resume,
        system_prompt,
        mcp,
        tools,
        model,
        effort,
        clock,
        dynamic: _,
        level: _,
    } = config;
    let instructions = system_prompt.whole();
    let host::HostAgent::Acp(live) = lease.agent.clone() else {
        return Err(SessionFailure::plain(
            "The host of this provider does not speak the Agent Client Protocol.",
        ));
    };
    let agent = &live.profile;
    let connection = live.connection.clone();
    let capabilities = &live.capabilities;
    let mcp_servers: Vec<McpServer> = mcp
        .into_iter()
        .map(|server| {
            McpServer::Stdio(McpServerStdio::new(server.name, server.program).args(server.args))
        })
        .collect();
    let ahead = first.is_empty();
    let mut first = first.into_iter();
    // The modes the agent reports it moved to on its own, out of the one in
    // which it asks first.
    let guarded_mode = agent.session_mode.or(agent.started_mode);
    let (left_mode, mut mode_left) = tokio::sync::mpsc::unbounded_channel::<String>();
    let route = Arc::new(Route {
        events: events.clone(),
        tools,
        printed: agent.printed_output.then(|| Mutex::new(Printed::default())),
        daemon_calls: Mutex::new(HashMap::new()),
        guarded_mode,
        left_mode,
        clock: clock.clone(),
        command_folder: agent.command_folder,
    });

    let system_prompt =
        (capabilities.system_prompt.is_some() && !instructions.is_empty()).then(|| {
            SystemPrompt::new(vec![ContentBlock::Text(TextContent::new(
                instructions.clone(),
            ))])
        });
    // An agent that takes no system prompt reads the instructions once, at
    // the start of the first prompt of a new session.
    let mut preface = (system_prompt.is_none() && resume.is_none() && !instructions.is_empty())
        .then_some(instructions.clone());

    clock.enter(Phase::Open);
    let wanted = [
        (model, SessionConfigOptionCategory::Model),
        (effort, SessionConfigOptionCategory::ThoughtLevel),
    ];
    let (initial, defaults) = match initial_options(&live, &cwd, &wanted).await {
        Some((initial, defaults)) => (initial, Some(defaults)),
        None => (Vec::new(), None),
    };
    let system_prompt_missing = system_prompt.is_none();
    let opening = Opening {
        live: &live,
        route: &route,
        cwd,
        system_prompt,
        mcp_servers,
        initial,
    };
    // The handoff a session that replaces a refused one reads with its
    // first prompt, in place of the handoff of a provider change, which it
    // holds.
    let mut lost_handoff = None;
    let (opened, new_session) = match resume {
        None => (opening.create().await, true),
        Some((provider_session_id, handoff)) => match opening.resume(&provider_session_id).await {
            Err(OpenFailure::Refused(_)) if ended_within(&live).await => {
                // An agent whose process ended did not refuse the session:
                // the turn fails as the agent's end, and the next message
                // resumes the session on a new host.
                return Err(host::agent_ended(agent.name));
            }
            Err(refusal @ (OpenFailure::Refused(_) | OpenFailure::CannotResume)) => {
                // A session the agent will not resume is replaced, once, by
                // a new one that reads what the conversation said.
                eprintln!(
                    "[crowbotd] {} did not resume the session {provider_session_id} ({refusal}): a new session replaces it",
                    agent.name,
                );
                clock.replaced();
                lost_handoff = handoff();
                if system_prompt_missing && !instructions.is_empty() {
                    preface = Some(instructions);
                }
                (opening.create().await, true)
            }
            opened => (opened, false),
        },
    };
    let (open, modes, config_options) = match opened {
        Ok(opened) => opened,
        Err(OpenFailure::Refused(error)) => return Err(request_failed(&live, error).await),
        Err(OpenFailure::Ended) => return Err(host::agent_ended(agent.name)),
        Err(OpenFailure::CannotResume) => {
            return Err(SessionFailure::from(failure(
                "the agent cannot resume a session",
            )));
        }
    };
    let session_id = open.id.clone();

    clock.enter(Phase::Settings);
    if let Some(mode) = agent.session_mode
        && needs_mode_change(agent.name, modes.as_ref(), mode)?
    {
        connection
            .send_request(SetSessionModeRequest::new(
                session_id.clone(),
                SessionModeId::new(mode),
            ))
            .block_task()
            .await
            .map_err(|error| missing_mode(agent.name, mode, &error.to_string()))?;
    }
    // What the agent reported before it stood in the wanted mode is past: no
    // prompt has been sent yet.
    while mode_left.try_recv().is_ok() {}

    let mut config_options = config_options.unwrap_or_default();
    // A session opened on the bot's settings does not stand on the
    // provider's defaults: the offer of a new session is read from the
    // options it would have had without them.
    let offered = defaults.as_deref().unwrap_or(&config_options);
    events
        .send(AgentEvent::Offer(offer_of(offered, new_session)))
        .ok();
    for ((value, category), is_model) in wanted.into_iter().zip([true, false]) {
        let Some(value) = value else {
            continue;
        };
        match choice_to_set(&config_options, &category, &value) {
            Ok(None) => {}
            Ok(Some(option)) => {
                let set = connection
                    .send_request(SetSessionConfigOptionRequest::new(
                        session_id.clone(),
                        option,
                        SessionConfigOptionValue::value_id(value.clone()),
                    ))
                    .block_task()
                    .await
                    .map_err(|error| {
                        failure(&format!("the agent refused the choice `{value}`: {error}"))
                    })?;
                config_options = set.config_options;
            }
            Err(()) if is_model => {
                events
                    .send(AgentEvent::ModelUnavailable { model: value })
                    .ok();
            }
            Err(()) => {}
        }
    }

    events
        .send(AgentEvent::Started {
            provider_session_id: session_id.0.to_string(),
        })
        .ok();
    if ahead {
        clock.ready_ahead();
    }

    loop {
        let command = match first.next() {
            Some(command) => command,
            None => tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => command,
                    None => break,
                },
                () = live.ended() => {
                    return Err(host::agent_ended(agent.name));
                }
            },
        };
        let SessionCommand::Prompt {
            text,
            handoff,
            note,
            ..
        } = command
        else {
            continue;
        };
        if let (Some(mode), Ok(left)) = (guarded_mode, mode_left.try_recv()) {
            return Err(left_mode_error(agent.name, mode, &left).into());
        }
        let handoff = lost_handoff.take().or(handoff);
        let content = preface
            .take()
            .into_iter()
            .chain(handoff)
            .chain(note)
            .chain([text])
            .map(|text| ContentBlock::Text(TextContent::new(text)))
            .collect();
        clock.prompt_sent();
        let mut answer = std::pin::pin!(
            connection
                .send_request(PromptRequest::new(session_id.clone(), content))
                .block_task()
        );
        let response = loop {
            tokio::select! {
                response = &mut answer => {
                    clock.agent_event();
                    match response {
                        Ok(response) => break response,
                        Err(error) => return Err(request_failed(&live, error).await),
                    }
                }
                Some(left) = mode_left.recv() => {
                    // The agent would now run tools without asking: the turn
                    // stops, and the session closes with it.
                    connection
                        .send_notification(CancelNotification::new(session_id.clone()))
                        .ok();
                    let mode = guarded_mode.unwrap_or_default();
                    return Err(left_mode_error(agent.name, mode, &left).into());
                }
                command = commands.recv() => match command {
                    Some(SessionCommand::Cancel { approvals }) => {
                        connection
                            .send_notification(CancelNotification::new(session_id.clone()))?;
                        for approval in approvals {
                            approval.send(ApprovalAnswer::Cancel).ok();
                        }
                    }
                    // The conversation sends one prompt at a time.
                    Some(SessionCommand::Prompt { .. }) => {}
                    None => return Ok(()),
                },
            }
        };
        if let Some(usage) = &response.usage {
            events
                .send(AgentEvent::TurnTokens {
                    input: usage.input_tokens,
                    output: usage.output_tokens,
                    total: usage.total_tokens,
                })
                .ok();
        }
        events
            .send(AgentEvent::Event(Event::TurnEnded(turn_end(
                response.stop_reason,
            ))))
            .ok();
    }
    drop(open);
    Ok(())
}

const SIGN_IN_KINDS: [&str; 2] = ["authentication_failed", "oauth_org_not_allowed"];
const USAGE_LIMIT_KINDS: [&str; 3] = ["rate_limit", "billing_error", "account_on_hold"];

fn error_kind(error: &Error) -> Option<&str> {
    error.data.as_ref()?.get("errorKind")?.as_str()
}

fn failure_cause(error: &Error) -> Option<FailureCause> {
    if error.code == ErrorCode::AUTH_REQUIRED {
        return Some(FailureCause::SignInRequired);
    }
    let kind = error_kind(error)?;
    if SIGN_IN_KINDS.contains(&kind) {
        Some(FailureCause::SignInRequired)
    } else if USAGE_LIMIT_KINDS.contains(&kind) {
        Some(FailureCause::UsageLimit)
    } else {
        None
    }
}

/// The text of an agent's error that a person reads and the database keeps:
/// its message and the detail it gave as text. The rest of what an agent
/// sends with an error (a request, its headers, a stack trace) is left out.
fn failure_message(error: &Error) -> String {
    let detail = match &error.data {
        Some(Value::String(text)) => Some(text.as_str()),
        Some(Value::Object(data)) => data.get("message").and_then(Value::as_str),
        _ => None,
    }
    .map(str::trim)
    .filter(|detail| !detail.is_empty());
    let message = error.message.trim();
    let code = error.code.to_string();
    // A message that only names its code says nothing a detail does not.
    let generic = message.is_empty() || message == code;
    let mut text = match detail {
        Some(detail) if generic => detail.to_owned(),
        Some(detail) if !message.contains(detail) => format!("{message}: {detail}"),
        _ if message.is_empty() => code,
        _ => message.to_owned(),
    };
    cut_text(&mut text, FAILURE_BYTES);
    text
}

fn failure(message: &str) -> Error {
    Error::internal_error().data(Value::String(message.to_owned()))
}

/// The error of a session that cannot be put in the mode where the agent asks
/// before each gated tool call.
fn missing_mode(provider: &str, mode: &str, reason: &str) -> Error {
    failure(&format!(
        "{provider} cannot run in the session mode `{mode}` ({reason}), so Crow Bot would not receive its approval requests. No tool was run."
    ))
}

/// The error of a session whose agent left, on its own, the mode in which it
/// asks before each gated tool call.
fn left_mode_error(provider: &str, mode: &str, left: &str) -> Error {
    failure(&format!(
        "{provider} left the session mode `{mode}` for `{left}`, so Crow Bot would not receive its approval requests. The turn was stopped."
    ))
}

fn needs_mode_change(
    provider: &str,
    modes: Option<&SessionModeState>,
    mode: &str,
) -> Result<bool, Error> {
    let offered = modes.is_some_and(|modes| {
        modes
            .available_modes
            .iter()
            .any(|available| available.id.0.as_ref() == mode)
    });
    if !offered {
        return Err(missing_mode(provider, mode, "it does not offer that mode"));
    }
    Ok(modes.is_some_and(|modes| modes.current_mode_id.0.as_ref() != mode))
}

fn select(
    request: &RequestPermissionRequest,
    kind: PermissionOptionKind,
) -> Option<RequestPermissionOutcome> {
    request
        .options
        .iter()
        .find(|option| option.kind == kind)
        .map(|option| {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                option.option_id.clone(),
            ))
        })
}

fn allow_once_outcome(request: &RequestPermissionRequest) -> Option<RequestPermissionOutcome> {
    select(request, PermissionOptionKind::AllowOnce)
}

fn decline_outcome(request: &RequestPermissionRequest) -> RequestPermissionOutcome {
    select(request, PermissionOptionKind::RejectOnce).unwrap_or(RequestPermissionOutcome::Cancelled)
}

fn translate(update: SessionUpdate) -> Option<Event> {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => text(chunk.content).map(Event::MessageText),
        SessionUpdate::AgentThoughtChunk(chunk) => text(chunk.content).map(Event::ThoughtText),
        SessionUpdate::ToolCall(call) => Some(Event::ToolCallStarted {
            id: call.tool_call_id.0.to_string(),
            status: tool_status(call.status),
            kind: Some(tool_kind(call.kind)),
            input: tool_input(call.raw_input.as_ref(), &call.locations),
            title: call.title,
            effect: None,
        }),
        SessionUpdate::ToolCallUpdate(update) => {
            let fields = update.fields;
            let input = tool_input(
                fields.raw_input.as_ref(),
                fields.locations.as_deref().unwrap_or_default(),
            );
            let output = tool_output(
                fields.content.as_deref().unwrap_or_default(),
                fields.raw_output.as_ref(),
            );
            let title = fields.title;
            let status = fields.status.and_then(tool_status);
            let kind = fields.kind.map(tool_kind);
            let changed = title.is_some()
                || status.is_some()
                || kind.is_some()
                || input.is_some()
                || output.is_some();
            changed.then(|| Event::ToolCallUpdated {
                id: update.tool_call_id.0.to_string(),
                title,
                status,
                kind,
                input,
                output,
            })
        }
        _ => None,
    }
}

/// The daemon tool that a tool call names, read from fields the agent sets
/// and the model does not write (`docs/harness-providers.md`): Claude's
/// `_meta.claudeCode.toolName` or `mcpServer`, ChatGPT's `rawInput.server`
/// with `_meta.is_mcp_tool_call`, and the `tool_name` of Grok's `use_tool`. A
/// title is never read: an agent titles a shell command with its text.
fn daemon_tool(raw_input: Option<&Value>, meta: Option<&Meta>) -> Option<String> {
    let meta = meta?;
    if let Some(claude) = meta.get("claudeCode") {
        let name = claude.get("toolName").and_then(Value::as_str)?;
        let tool = name.strip_prefix(&format!("mcp__{SERVER_NAME}__"));
        let server = claude
            .get("mcpServer")
            .and_then(|server| server.get("name"))
            .and_then(Value::as_str);
        return match (tool, server) {
            (Some(tool), None | Some(SERVER_NAME)) => Some(tool.to_owned()),
            _ => None,
        };
    }
    let input = raw_input.and_then(Value::as_object);
    if meta.get("is_mcp_tool_call") == Some(&Value::Bool(true)) {
        let input = input?;
        return (input.get("server")?.as_str()? == SERVER_NAME)
            .then(|| input.get("tool")?.as_str().map(str::to_owned))
            .flatten();
    }
    let grok = meta.get("x.ai/tool")?;
    if grok.get("name").and_then(Value::as_str) != Some("use_tool") {
        return None;
    }
    input?
        .get("tool_name")?
        .as_str()?
        .strip_prefix(&format!("{SERVER_NAME}__"))
        .map(str::to_owned)
}

fn tool_kind(kind: AgentToolKind) -> ToolKind {
    match kind {
        AgentToolKind::Read => ToolKind::Read,
        AgentToolKind::Edit => ToolKind::Edit,
        AgentToolKind::Delete => ToolKind::Delete,
        AgentToolKind::Move => ToolKind::Move,
        AgentToolKind::Search => ToolKind::Search,
        AgentToolKind::Execute => ToolKind::Execute,
        AgentToolKind::Think => ToolKind::Think,
        AgentToolKind::Fetch => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

fn string_field(fields: Option<&Map<String, Value>>, names: &[&str]) -> Option<String> {
    let fields = fields?;
    names
        .iter()
        .filter_map(|name| fields.get(*name)?.as_str())
        .find(|text| !text.is_empty())
        .map(str::to_owned)
}

fn first_location(locations: &[ToolCallLocation]) -> Option<String> {
    locations
        .first()
        .map(|location| location.path.to_string_lossy().into_owned())
        .filter(|path| !path.is_empty())
}

fn tool_input(raw_input: Option<&Value>, locations: &[ToolCallLocation]) -> Option<String> {
    let fields = raw_input.and_then(Value::as_object);
    let mut input = string_field(fields, &["command"])
        .or_else(|| string_field(fields, &["file_path", "path", "abs_path"]))
        .or_else(|| first_location(locations))
        .or_else(|| string_field(fields, &["pattern", "query", "url"]))
        .or_else(|| {
            fields
                .filter(|fields| !fields.is_empty())
                .and_then(|fields| serde_json::to_string(fields).ok())
        })?;
    cut_text(&mut input, TOOL_INPUT_BYTES);
    Some(input)
}

fn content_text(content: &ToolCallContent) -> Option<String> {
    match content {
        ToolCallContent::Content(content) => match &content.content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        },
        ToolCallContent::Diff(diff) => Some(format!("{}\n{}", diff.path.display(), diff.new_text)),
        _ => None,
    }
}

/// What the shell commands of an agent with `printed_output` printed, by
/// tool call, joined from the `_meta.terminal_output_delta.data` of their
/// updates. Each delta is the text printed since the one before it.
#[derive(Default)]
struct Printed {
    calls: HashMap<String, String>,
}

impl Printed {
    /// Adds the update's delta to its call, and gives the call's whole
    /// printed text, cut at `TOOL_OUTPUT_BYTES`, once the update ends the
    /// call. A call that printed nothing gives nothing, so its output is read
    /// as any other's. A delta that is not text is skipped.
    fn read(&mut self, update: &SessionUpdate) -> Option<String> {
        let (id, meta, status) = match update {
            SessionUpdate::ToolCall(call) => {
                (&call.tool_call_id, call.meta.as_ref(), Some(call.status))
            }
            SessionUpdate::ToolCallUpdate(update) => (
                &update.tool_call_id,
                update.meta.as_ref(),
                update.fields.status,
            ),
            _ => return None,
        };
        let id = id.0.as_ref();
        let delta = meta
            .and_then(|meta| meta.get("terminal_output_delta"))
            .and_then(|delta| delta.get("data"))
            .and_then(Value::as_str)
            .filter(|delta| !delta.is_empty());
        if let Some(delta) = delta {
            let text = self.calls.entry(id.to_owned()).or_default();
            // Past the limit nothing more is kept, as the cut keeps the start.
            if text.len() <= TOOL_OUTPUT_BYTES {
                text.push_str(delta);
            }
        }
        if !matches!(
            status,
            Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
        ) {
            return None;
        }
        let mut text = self.calls.remove(id)?;
        cut_text(&mut text, TOOL_OUTPUT_BYTES);
        Some(text)
    }
}

fn tool_output(content: &[ToolCallContent], raw_output: Option<&Value>) -> Option<String> {
    let shown = content
        .iter()
        .filter_map(content_text)
        .collect::<Vec<_>>()
        .join("\n");
    let mut output = if shown.is_empty() {
        match raw_output? {
            Value::Null => return None,
            Value::String(text) => text.clone(),
            other => serde_json::to_string(other).ok()?,
        }
    } else {
        shown
    };
    if output.is_empty() {
        return None;
    }
    cut_text(&mut output, TOOL_OUTPUT_BYTES);
    Some(output)
}

/// What a permission request asks, as the daemon's rules read it: the
/// command, or else the path, and the folder of the command when the agent
/// names it where `command_folder` says.
fn approval_request(fields: &ToolCallUpdateFields, command_folder: CommandFolder) -> Request {
    let input = fields.raw_input.as_ref().and_then(Value::as_object);
    let command = string_field(input, &["command"]).or_else(|| argv_field(input));
    let is_command = command.is_some();
    let target = command
        .or_else(|| first_location(fields.locations.as_deref().unwrap_or_default()))
        .or_else(|| string_field(input, &["file_path", "path"]));
    let folder = match command_folder {
        CommandFolder::RequestCwd if is_command => string_field(input, &["cwd"])
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute()),
        _ => None,
    };
    // An edit is read for the floors even when its input also holds a
    // `command`: a model may add one to a tool's input.
    let edits = edit_paths(fields);
    match target {
        Some(mut target) => {
            let cut = cut_text(&mut target, APPROVAL_TARGET_BYTES);
            Request {
                target: Some(target),
                cut,
                command: is_command,
                folder,
                person: false,
                edits,
            }
        }
        None => Request {
            edits,
            ..Request::default()
        },
    }
}

/// The files a request edits, when it is an edit (US-009 of
/// `tasks/prd-crow-bot-hermes-parity.md`): every path its locations and
/// its input name (`docs/harness-providers.md`, A3: Claude's
/// `rawInput.file_path` and `locations`, ChatGPT's `locations`, Grok's
/// `rawInput.file_path`). A request of the kind edit, delete, or move that
/// names none is an edit whose files the daemon cannot read; one of no
/// kind, or of another kind, is an edit when it names a path.
fn edit_paths(fields: &ToolCallUpdateFields) -> Option<Vec<String>> {
    let input = fields.raw_input.as_ref().and_then(Value::as_object);
    let mut paths: Vec<String> = fields
        .locations
        .iter()
        .flatten()
        .map(|location| location.path.to_string_lossy().into_owned())
        .collect();
    for name in [
        "file_path",
        "path",
        "abs_path",
        "notebook_path",
        "new_path",
        "new_file_path",
        "old_path",
        "destination",
        "dest",
        "source",
        "target",
        "to",
        "from",
    ] {
        paths.extend(string_field(input, &[name]));
    }
    if let Some(changes) = input
        .and_then(|input| input.get("changes"))
        .and_then(Value::as_object)
    {
        paths.extend(changes.keys().cloned());
    }
    paths.retain(|path| !path.is_empty());
    paths.dedup();
    match fields.kind {
        Some(AgentToolKind::Edit | AgentToolKind::Delete | AgentToolKind::Move) => Some(paths),
        Some(
            AgentToolKind::Read
            | AgentToolKind::Search
            | AgentToolKind::Think
            | AgentToolKind::Fetch
            | AgentToolKind::SwitchMode,
        )
        | Some(AgentToolKind::Execute) => None,
        _ => (!paths.is_empty()).then_some(paths),
    }
}

/// A command given as its list of arguments, as a POSIX shell reads it
/// back: an argument in single quotes when it needs any.
fn argv_field(input: Option<&Map<String, Value>>) -> Option<String> {
    let argv = input?.get("command")?.as_array()?;
    let words: Option<Vec<&str>> = argv.iter().map(Value::as_str).collect();
    let words = words.filter(|words| !words.is_empty())?;
    let quoted: Vec<String> = words
        .iter()
        .map(|word| {
            let plain = !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c));
            if plain {
                (*word).to_owned()
            } else {
                format!("'{}'", word.replace('\'', r"'\''"))
            }
        })
        .collect();
    Some(quoted.join(" "))
}

#[cfg(test)]
fn approval_target(fields: &ToolCallUpdateFields) -> (Option<String>, bool) {
    let request = approval_request(fields, CommandFolder::Unnamed);
    (request.target, request.cut)
}

fn text(content: ContentBlock) -> Option<String> {
    match content {
        ContentBlock::Text(text) => Some(text.text),
        _ => None,
    }
}

fn tool_status(status: ToolCallStatus) -> Option<ToolStatus> {
    match status {
        ToolCallStatus::Pending => Some(ToolStatus::Pending),
        ToolCallStatus::InProgress => Some(ToolStatus::InProgress),
        ToolCallStatus::Completed => Some(ToolStatus::Completed),
        ToolCallStatus::Failed => Some(ToolStatus::Failed),
        _ => None,
    }
}

fn turn_end(reason: StopReason) -> TurnEnd {
    match reason {
        StopReason::EndTurn => TurnEnd::Completed,
        StopReason::MaxTokens => TurnEnd::MaxTokens,
        StopReason::MaxTurnRequests => TurnEnd::MaxRequests,
        StopReason::Refusal => TurnEnd::Refused,
        StopReason::Cancelled => TurnEnd::Cancelled,
        _ => TurnEnd::Other,
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol::v1::schema::{
        AuthMethodAgent, AuthMethodTerminal, Content, ContentChunk, Diff, PermissionOption,
        SessionMode, Terminal, ToolCall, ToolCallUpdate,
    };
    use serde_json::json;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_program_with_no_execute_bit_is_skipped_on_the_path_and_named_alone() {
        use std::os::unix::fs::PermissionsExt;
        let root = crowbot_protocol::scratch::Scratch::new("crowbotd-program");
        let (plain, runs) = (root.join("plain"), root.join("runs"));
        for (folder, mode) in [(&plain, 0o644), (&runs, 0o755)] {
            std::fs::create_dir_all(folder).unwrap();
            let program = folder.join("agent");
            std::fs::write(&program, "").unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let on_path = |folders: &[&Path]| {
            let mut launch = Launch::of(PathBuf::from("agent"));
            let path = std::env::join_paths(folders).unwrap();
            launch
                .env
                .insert("PATH".to_owned(), path.to_string_lossy().into_owned());
            launch.program_missing()
        };
        assert_eq!(on_path(&[&plain, &runs]), None);
        let missing = on_path(&[&plain]).unwrap();
        assert!(missing.contains("was not found"), "{missing}");
        assert!(
            missing.contains(&format!(
                "no execute permission on {}",
                plain.join("agent").display()
            )),
            "{missing}"
        );
        assert_eq!(Launch::of(runs.join("agent")).program_missing(), None);
        assert!(
            Launch::of(plain.join("agent"))
                .program_missing()
                .unwrap()
                .contains("no execute permission")
        );
        let nowhere = Launch::of(root.join("none")).program_missing().unwrap();
        assert!(!nowhere.contains("permission"), "{nowhere}");
    }

    fn request(kinds: &[PermissionOptionKind]) -> RequestPermissionRequest {
        let options = kinds
            .iter()
            .enumerate()
            .map(|(index, kind)| PermissionOption::new(format!("option-{index}"), "label", *kind))
            .collect();
        RequestPermissionRequest::new(
            SessionId::new("session"),
            ToolCallUpdate::new("tool", ToolCallUpdateFields::new()),
            options,
        )
    }

    fn selected(outcome: &RequestPermissionOutcome) -> Option<String> {
        match outcome {
            RequestPermissionOutcome::Selected(selected) => Some(selected.option_id.0.to_string()),
            _ => None,
        }
    }

    fn modes(current: &str, available: &[&str]) -> SessionModeState {
        SessionModeState::new(
            SessionModeId::new(current),
            available
                .iter()
                .map(|id| SessionMode::new(SessionModeId::new(*id), *id))
                .collect(),
        )
    }

    #[test]
    fn declining_selects_reject_once() {
        let request = request(&[
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::RejectOnce,
        ]);
        assert_eq!(
            selected(&decline_outcome(&request)).as_deref(),
            Some("option-2")
        );
    }

    #[test]
    fn allowing_selects_allow_once_and_never_allow_always() {
        let request = request(&[
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::RejectOnce,
        ]);
        let outcome = allow_once_outcome(&request).unwrap();
        assert_eq!(selected(&outcome).as_deref(), Some("option-1"));
    }

    #[test]
    fn a_request_that_only_offers_allow_always_cannot_be_allowed() {
        let request = request(&[
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::RejectOnce,
        ]);
        assert!(allow_once_outcome(&request).is_none());
    }

    #[test]
    fn a_request_without_a_reject_option_is_cancelled() {
        let request = request(&[PermissionOptionKind::AllowAlways]);
        assert!(matches!(
            decline_outcome(&request),
            RequestPermissionOutcome::Cancelled
        ));
    }

    #[test]
    fn a_session_already_in_the_wanted_mode_needs_no_change() {
        let state = modes("default", &["default", "plan"]);
        assert!(!needs_mode_change("Agent", Some(&state), "default").unwrap());
    }

    #[test]
    fn a_session_in_another_mode_needs_a_change() {
        let state = modes("bypassPermissions", &["default", "bypassPermissions"]);
        assert!(needs_mode_change("Agent", Some(&state), "default").unwrap());
    }

    #[test]
    fn an_agent_that_does_not_offer_the_mode_is_an_error() {
        let state = modes("plan", &["plan"]);
        assert!(needs_mode_change("Agent", Some(&state), "default").is_err());
        assert!(needs_mode_change("Agent", None, "default").is_err());
    }

    fn no_choice() -> Vec<SessionConfigSelectOption> {
        Vec::new()
    }

    fn model_options(current: &str) -> Vec<SessionConfigOption> {
        let models = vec![
            SessionConfigSelectOption::new("fast", "Fast"),
            SessionConfigSelectOption::new("smart", "Smart"),
        ];
        vec![
            SessionConfigOption::select("mode", "Mode", "default", no_choice()),
            SessionConfigOption::select("model", "Model", current.to_owned(), models)
                .category(SessionConfigOptionCategory::Model),
        ]
    }

    #[test]
    fn a_missing_mode_names_the_provider_and_the_mode() {
        let state = modes("plan", &["plan"]);
        let error = needs_mode_change("Codex", Some(&state), "read-only").unwrap_err();
        let message = SessionFailure::from(error).message;
        assert!(message.contains("Codex"), "{message}");
        assert!(message.contains("`read-only`"), "{message}");
        assert!(message.contains("No tool was run"), "{message}");
    }

    const MODEL: SessionConfigOptionCategory = SessionConfigOptionCategory::Model;
    const EFFORT: SessionConfigOptionCategory = SessionConfigOptionCategory::ThoughtLevel;

    #[test]
    fn the_model_is_set_through_the_option_of_the_model_category() {
        let options = model_options("fast");
        assert_eq!(
            choice_to_set(&options, &MODEL, "smart"),
            Ok(Some(SessionConfigId::new("model")))
        );
    }

    #[test]
    fn a_session_already_on_the_model_needs_no_change() {
        let options = model_options("smart");
        assert_eq!(choice_to_set(&options, &MODEL, "smart"), Ok(None));
    }

    #[test]
    fn a_model_the_agent_does_not_offer_is_told_apart_from_one_to_set() {
        let no_model = vec![SessionConfigOption::select(
            "mode",
            "Mode",
            "default",
            no_choice(),
        )];
        assert_eq!(choice_to_set(&no_model, &MODEL, "smart"), Err(()));
        assert_eq!(choice_to_set(&[], &MODEL, "smart"), Err(()));
        assert_eq!(
            choice_to_set(&model_options("fast"), &MODEL, "bogus"),
            Err(())
        );
        assert_eq!(
            choice_to_set(&model_options("fast"), &EFFORT, "high"),
            Err(())
        );
    }

    #[test]
    fn an_offer_lists_the_models_and_the_reasoning_levels_with_what_the_session_stands_on() {
        let mut options = model_options("fast");
        options.push(
            SessionConfigOption::select(
                "reasoning_effort",
                "Reasoning effort",
                "high",
                vec![
                    SessionConfigSelectOption::new("low", "Low"),
                    SessionConfigSelectOption::new("high", "High").description("Deeper".to_owned()),
                ],
            )
            .category(EFFORT),
        );
        let offer = offer_of(&options, true);
        let ids = |choices: &[ModelChoice]| {
            choices
                .iter()
                .map(|choice| choice.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&offer.models), ["fast", "smart"]);
        assert_eq!(offer.models[1].name, "Smart");
        assert_eq!(offer.model.as_deref(), Some("fast"));
        assert_eq!(ids(&offer.efforts), ["low", "high"]);
        assert_eq!(offer.efforts[1].description.as_deref(), Some("Deeper"));
        assert_eq!(offer.effort.as_deref(), Some("high"));
        assert!(offer.new_session);
        assert_eq!(offer_of(&[], false), Offer::default());
    }

    #[test]
    fn an_agent_pushes_its_sign_in_as_a_state_and_a_label_only() {
        let pushed = |method: &str, params: Value| {
            pushed_status(&UntypedMessage::new(method, params).unwrap())
        };
        assert_eq!(
            pushed(
                "_auth/status_update",
                json!({ "authStatus": { "kind": "account", "label": "ChatGPT Plus",
                    "account": { "email": "someone@example.com", "plan": "plus" } } })
            ),
            Some((ProviderState::Ready, Some("ChatGPT Plus".to_owned()), None))
        );
        assert_eq!(
            pushed(
                "auth/status_update",
                json!({ "authStatus": { "kind": "none", "label": "Not logged in" } })
            ),
            Some((ProviderState::SignedOut, None, None))
        );
        assert_eq!(pushed("_auth/status_update", json!({})), None);
        assert_eq!(
            pushed(
                "session/update",
                json!({ "authStatus": { "kind": "none" } })
            ),
            None
        );
    }

    #[test]
    fn a_launch_reads_a_command_line_and_adds_what_the_profile_gives() {
        let launch = Launch::parse(r#"{"command":"agent","args":["stdio"]}"#).unwrap();
        assert_eq!(launch.program, Path::new("agent"));
        assert_eq!(launch.args, ["stdio"]);
        let mut profile = AgentProfile::generic();
        profile.args = vec!["--ask".to_owned()];
        profile
            .env
            .insert("AGENT_HOME".to_owned(), "/data/home".to_owned());
        let launch = launch.with(&profile);
        assert_eq!(launch.args, ["stdio", "--ask"]);
        assert_eq!(
            launch.env.get("AGENT_HOME").map(String::as_str),
            Some("/data/home")
        );
    }

    #[test]
    fn the_sign_ins_keep_the_order_of_the_agent_and_leave_out_the_hidden_ones() {
        let mut profile = AgentProfile::generic();
        profile.hidden_sign_ins = &["api-key"];
        let launch = Launch::of(PathBuf::from("agent"));
        let methods = vec![
            AuthMethod::Agent(AuthMethodAgent::new("api-key", "API key")),
            AuthMethod::Agent(AuthMethodAgent::new("chat", "Chat plan")),
            AuthMethod::Terminal(
                AuthMethodTerminal::new("console", "Console").args(vec!["login".to_owned()]),
            ),
        ];
        let options = sign_in_options(&profile, &launch, methods);
        let names: Vec<&str> = options.iter().map(|option| option.name.as_str()).collect();
        assert_eq!(names, ["Chat plan", "Console"]);
        assert!(matches!(options[0].start, SignInStart::Agent));
        match &options[1].start {
            SignInStart::Command(command) => assert_eq!(command.arguments, ["login"]),
            SignInStart::Agent => panic!("a terminal method is a command"),
        }
    }

    #[test]
    fn message_and_thought_chunks_become_text_events() {
        let chunk = || ContentChunk::new(ContentBlock::Text(TextContent::new("caw")));
        assert_eq!(
            translate(SessionUpdate::AgentMessageChunk(chunk())),
            Some(Event::MessageText("caw".to_owned()))
        );
        assert_eq!(
            translate(SessionUpdate::AgentThoughtChunk(chunk())),
            Some(Event::ThoughtText("caw".to_owned()))
        );
    }

    #[test]
    fn echoed_user_chunks_are_ignored() {
        let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new("caw")));
        assert_eq!(translate(SessionUpdate::UserMessageChunk(chunk)), None);
    }

    #[test]
    fn stop_reasons_map_to_turn_ends() {
        assert_eq!(turn_end(StopReason::EndTurn), TurnEnd::Completed);
        assert_eq!(turn_end(StopReason::Cancelled), TurnEnd::Cancelled);
        assert_eq!(turn_end(StopReason::Refusal), TurnEnd::Refused);
    }

    fn text_item(text: &str) -> ToolCallContent {
        ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new(text))))
    }

    fn updated(fields: ToolCallUpdateFields) -> Option<Event> {
        translate(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            "t1", fields,
        )))
    }

    #[test]
    fn a_tool_call_starts_with_its_kind_and_a_summary_of_its_input() {
        let call = ToolCall::new("t1", "Run tests")
            .kind(AgentToolKind::Execute)
            .status(ToolCallStatus::InProgress)
            .raw_input(json!({ "command": "cargo test", "timeout": 60 }));
        assert_eq!(
            translate(SessionUpdate::ToolCall(call)),
            Some(Event::ToolCallStarted {
                id: "t1".to_owned(),
                title: "Run tests".to_owned(),
                status: Some(ToolStatus::InProgress),
                kind: Some(ToolKind::Execute),
                input: Some("cargo test".to_owned()),
                effect: None,
            })
        );
        assert_eq!(
            translate(SessionUpdate::ToolCall(ToolCall::new("t2", "Think"))),
            Some(Event::ToolCallStarted {
                id: "t2".to_owned(),
                title: "Think".to_owned(),
                status: Some(ToolStatus::Pending),
                kind: Some(ToolKind::Other),
                input: None,
                effect: None,
            })
        );
    }

    #[test]
    fn every_agent_tool_kind_has_a_kind_and_the_ones_unknown_here_are_other() {
        for (agent, kind) in [
            (AgentToolKind::Read, ToolKind::Read),
            (AgentToolKind::Edit, ToolKind::Edit),
            (AgentToolKind::Delete, ToolKind::Delete),
            (AgentToolKind::Move, ToolKind::Move),
            (AgentToolKind::Search, ToolKind::Search),
            (AgentToolKind::Execute, ToolKind::Execute),
            (AgentToolKind::Think, ToolKind::Think),
            (AgentToolKind::Fetch, ToolKind::Fetch),
            (AgentToolKind::SwitchMode, ToolKind::Other),
            (AgentToolKind::Other, ToolKind::Other),
        ] {
            assert_eq!(tool_kind(agent), kind);
        }
    }

    #[test]
    fn the_input_summary_is_the_command_then_a_path_then_a_search() {
        let locations = [
            ToolCallLocation::new("src/lib.rs"),
            ToolCallLocation::new("src/main.rs"),
        ];
        let summary =
            |input: Value, locations: &[ToolCallLocation]| tool_input(Some(&input), locations);
        assert_eq!(
            summary(
                json!({ "command": "ls", "file_path": "a.txt", "pattern": "x" }),
                &locations
            )
            .as_deref(),
            Some("ls")
        );
        assert_eq!(
            summary(json!({ "file_path": "a.txt", "path": "b.txt" }), &locations).as_deref(),
            Some("a.txt")
        );
        assert_eq!(
            summary(json!({ "path": "b.txt", "abs_path": "/c.txt" }), &[]).as_deref(),
            Some("b.txt")
        );
        assert_eq!(
            summary(
                json!({ "abs_path": "/c.txt", "url": "https://example.com" }),
                &[]
            )
            .as_deref(),
            Some("/c.txt")
        );
        assert_eq!(
            summary(json!({ "pattern": "TODO", "limit": 5 }), &locations).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            summary(json!({ "pattern": "TODO", "query": "q" }), &[]).as_deref(),
            Some("TODO")
        );
        assert_eq!(
            summary(
                json!({ "query": "crows", "url": "https://example.com" }),
                &[]
            )
            .as_deref(),
            Some("crows")
        );
        assert_eq!(
            summary(json!({ "url": "https://example.com" }), &[]).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            summary(json!({ "command": 7, "limit": 5 }), &[]).as_deref(),
            Some(r#"{"command":7,"limit":5}"#)
        );
        assert_eq!(summary(json!({}), &[]), None);
        assert_eq!(summary(json!("ls"), &[]), None);
        assert_eq!(
            summary(json!(["ls"]), &locations).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(tool_input(None, &[]), None);
        assert_eq!(tool_input(None, &locations).as_deref(), Some("src/lib.rs"));
    }

    #[test]
    fn a_long_input_summary_is_cut() {
        let command = "é".repeat(TOOL_INPUT_BYTES);
        let input = tool_input(Some(&json!({ "command": command })), &[]).unwrap();
        assert_eq!(input.len(), TOOL_INPUT_BYTES);
        assert!(command.starts_with(&input));
        let exact = "x".repeat(TOOL_INPUT_BYTES);
        assert_eq!(
            tool_input(Some(&json!({ "command": exact })), &[]),
            Some(exact)
        );
    }

    #[test]
    fn the_output_is_the_text_of_the_content_then_the_raw_output() {
        let content = [
            text_item("line one"),
            ToolCallContent::Terminal(Terminal::new("terminal-1")),
            ToolCallContent::Diff(Diff::new("src/main.rs", "fn main() {}")),
            text_item("line two"),
        ];
        assert_eq!(
            tool_output(&content, Some(&json!("ignored"))).as_deref(),
            Some("line one\nsrc/main.rs\nfn main() {}\nline two")
        );
        let nothing = [ToolCallContent::Terminal(Terminal::new("terminal-1"))];
        assert_eq!(
            tool_output(&nothing, Some(&json!("raw text"))).as_deref(),
            Some("raw text")
        );
        assert_eq!(
            tool_output(&[], Some(&json!({ "code": 1, "stderr": "boom" }))).as_deref(),
            Some(r#"{"code":1,"stderr":"boom"}"#)
        );
        assert_eq!(tool_output(&[], Some(&json!(3))).as_deref(), Some("3"));
        assert_eq!(tool_output(&[], Some(&Value::Null)), None);
        assert_eq!(tool_output(&[], Some(&json!(""))), None);
        assert_eq!(tool_output(&nothing, None), None);
        assert_eq!(tool_output(&[], None), None);
    }

    fn shell_update(id: &str, status: Option<&str>, delta: Option<Value>) -> SessionUpdate {
        let mut update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
        });
        if let Some(status) = status {
            update["status"] = json!(status);
            update["rawOutput"] = json!({ "exit_code": 0 });
        }
        if let Some(data) = delta {
            update["_meta"] =
                json!({ "terminal_output_delta": { "data": data, "terminal_id": id } });
        }
        serde_json::from_value(update).unwrap()
    }

    /// What reaches the store for each update, read as the session reads
    /// it: the printed text of an agent with `printed_output`, then the
    /// update itself.
    fn shown(printed: &mut Printed, update: SessionUpdate) -> Option<Event> {
        let shown = printed.read(&update);
        let mut event = translate(update);
        if let (Some(Event::ToolCallUpdated { output, .. }), Some(shown)) = (&mut event, shown) {
            *output = Some(shown);
        }
        event
    }

    fn output_of(event: Option<Event>) -> Option<String> {
        match event {
            Some(Event::ToolCallUpdated { output, .. }) => output,
            other => panic!("not an update: {other:?}"),
        }
    }

    #[test]
    fn a_printed_output_is_the_deltas_joined_in_order_and_cut() {
        let mut printed = Printed::default();
        assert_eq!(
            shown(&mut printed, shell_update("c1", None, Some(json!("a\n")))),
            None
        );
        assert_eq!(
            shown(&mut printed, shell_update("c2", None, Some(json!("other")))),
            None
        );
        // A delta that is not text is skipped; the others are kept.
        assert_eq!(
            shown(&mut printed, shell_update("c1", None, Some(json!(42)))),
            None
        );
        assert_eq!(
            shown(&mut printed, shell_update("c1", None, Some(json!("b\n")))),
            None
        );
        let done = shown(
            &mut printed,
            shell_update("c1", Some("completed"), Some(json!("c\n"))),
        );
        assert_eq!(output_of(done).as_deref(), Some("a\nb\nc\n"));
        assert!(!printed.calls.contains_key("c1"));
        let failed = shown(&mut printed, shell_update("c2", Some("failed"), None));
        assert_eq!(output_of(failed).as_deref(), Some("other"));

        // A call that printed nothing keeps `rawOutput`.
        let silent = shown(&mut printed, shell_update("c3", Some("completed"), None));
        assert_eq!(output_of(silent).as_deref(), Some(r#"{"exit_code":0}"#));

        let long = "é".repeat(TOOL_OUTPUT_BYTES);
        shown(&mut printed, shell_update("c4", None, Some(json!(long))));
        shown(&mut printed, shell_update("c4", None, Some(json!("more"))));
        let cut = output_of(shown(
            &mut printed,
            shell_update("c4", Some("completed"), None),
        ))
        .unwrap();
        assert_eq!(cut.len(), TOOL_OUTPUT_BYTES);
        assert!(long.starts_with(&cut));
    }

    #[test]
    fn without_printed_output_the_delta_is_ignored() {
        let update = shell_update("c1", Some("completed"), Some(json!("printed")));
        assert_eq!(
            output_of(translate(update)).as_deref(),
            Some(r#"{"exit_code":0}"#)
        );
    }

    #[test]
    fn a_long_output_is_cut() {
        let long = "x".repeat(TOOL_OUTPUT_BYTES + 1);
        let cut = tool_output(&[text_item(&long)], None).unwrap();
        assert_eq!(cut.len(), TOOL_OUTPUT_BYTES);
        let raw = tool_output(&[], Some(&json!(long))).unwrap();
        assert_eq!(raw.len(), TOOL_OUTPUT_BYTES);
        let exact = "x".repeat(TOOL_OUTPUT_BYTES);
        assert_eq!(tool_output(&[text_item(&exact)], None), Some(exact));
    }

    #[test]
    fn a_tool_call_update_carries_what_changed_and_nothing_else() {
        let failed = ToolCallUpdateFields::new()
            .status(ToolCallStatus::Failed)
            .content(vec![text_item("error: 1 test failed")]);
        assert_eq!(
            updated(failed),
            Some(Event::ToolCallUpdated {
                id: "t1".to_owned(),
                title: None,
                status: Some(ToolStatus::Failed),
                kind: None,
                input: None,
                output: Some("error: 1 test failed".to_owned()),
            })
        );
        let detailed = ToolCallUpdateFields::new()
            .title("Read notes.txt".to_owned())
            .kind(AgentToolKind::Read)
            .raw_input(json!({ "file_path": "notes.txt" }));
        assert_eq!(
            updated(detailed),
            Some(Event::ToolCallUpdated {
                id: "t1".to_owned(),
                title: Some("Read notes.txt".to_owned()),
                status: None,
                kind: Some(ToolKind::Read),
                input: Some("notes.txt".to_owned()),
                output: None,
            })
        );
        let output_only = ToolCallUpdateFields::new().raw_output(json!("done"));
        assert_eq!(
            updated(output_only),
            Some(Event::ToolCallUpdated {
                id: "t1".to_owned(),
                title: None,
                status: None,
                kind: None,
                input: None,
                output: Some("done".to_owned()),
            })
        );
        let located = ToolCallUpdateFields::new().locations(vec![ToolCallLocation::new("a.rs")]);
        assert_eq!(
            updated(located),
            Some(Event::ToolCallUpdated {
                id: "t1".to_owned(),
                title: None,
                status: None,
                kind: None,
                input: Some("a.rs".to_owned()),
                output: None,
            })
        );
        assert_eq!(updated(ToolCallUpdateFields::new()), None);
        assert_eq!(
            updated(ToolCallUpdateFields::new().content(Vec::<ToolCallContent>::new())),
            None
        );
    }

    #[test]
    fn an_edit_names_every_path_where_each_provider_puts_it() {
        let edits =
            |fields: ToolCallUpdateFields| approval_request(&fields, CommandFolder::Unnamed).edits;
        let paths = |paths: &[&str]| Some(paths.iter().map(|path| (*path).to_owned()).collect());
        // Claude: `rawInput.file_path` and the location.
        assert_eq!(
            edits(
                ToolCallUpdateFields::new()
                    .kind(AgentToolKind::Edit)
                    .raw_input(json!({ "file_path": "/a/b.rs", "content": "x" }))
                    .locations(vec![ToolCallLocation::new("/a/b.rs")])
            ),
            paths(&["/a/b.rs"])
        );
        // ChatGPT: every location.
        assert_eq!(
            edits(
                ToolCallUpdateFields::new()
                    .kind(AgentToolKind::Edit)
                    .locations(vec![
                        ToolCallLocation::new("/a/one.rs"),
                        ToolCallLocation::new("/a/two.rs"),
                    ])
            ),
            paths(&["/a/one.rs", "/a/two.rs"])
        );
        // Grok: `rawInput.file_path`, whatever its kind; a patch's changes.
        assert_eq!(
            edits(ToolCallUpdateFields::new().raw_input(json!({ "file_path": "/a/c.rs" }))),
            paths(&["/a/c.rs"])
        );
        assert_eq!(
            edits(
                ToolCallUpdateFields::new()
                    .kind(AgentToolKind::Edit)
                    .raw_input(json!({ "changes": { "/a/d.rs": {} } }))
            ),
            paths(&["/a/d.rs"])
        );
        // An edit that names nothing is one the daemon cannot read.
        assert_eq!(
            edits(ToolCallUpdateFields::new().kind(AgentToolKind::Delete)),
            paths(&[])
        );
        // A read, a command, and a request of no kind with no path are no edit.
        assert_eq!(
            edits(
                ToolCallUpdateFields::new()
                    .kind(AgentToolKind::Read)
                    .raw_input(json!({ "file_path": "/a/b.rs" }))
            ),
            None
        );
        assert_eq!(
            edits(ToolCallUpdateFields::new().raw_input(json!({ "command": "ls" }))),
            None
        );
        assert_eq!(edits(ToolCallUpdateFields::new()), None);
        // An edit whose input also holds a `command` is still an edit, and
        // a move names where it goes.
        assert_eq!(
            edits(
                ToolCallUpdateFields::new()
                    .kind(AgentToolKind::Edit)
                    .raw_input(json!({ "command": "ls", "file_path": "/a/b.rs" }))
            ),
            paths(&["/a/b.rs"])
        );
        assert_eq!(
            edits(
                ToolCallUpdateFields::new()
                    .kind(AgentToolKind::Move)
                    .raw_input(json!({ "source": "/a/b.rs", "destination": "/c/d.rs" }))
            ),
            paths(&["/c/d.rs", "/a/b.rs"])
        );
    }

    #[test]
    fn the_folder_of_a_command_is_read_only_where_the_profile_says() {
        let folder = if cfg!(windows) {
            r"C:\bots\ada"
        } else {
            "/bots/ada"
        };
        let command = ToolCallUpdateFields::new()
            .raw_input(json!({ "command": "cargo test", "cwd": folder }));
        let read = approval_request(&command, CommandFolder::RequestCwd);
        assert!(read.command);
        assert_eq!(read.folder, Some(PathBuf::from(folder)));
        // A provider that names no folder gets none, whatever its input holds.
        assert_eq!(
            approval_request(&command, CommandFolder::Unnamed).folder,
            None
        );
        let relative =
            ToolCallUpdateFields::new().raw_input(json!({ "command": "cargo test", "cwd": "sub" }));
        assert_eq!(
            approval_request(&relative, CommandFolder::RequestCwd).folder,
            None
        );
        let file =
            ToolCallUpdateFields::new().raw_input(json!({ "file_path": "a.txt", "cwd": folder }));
        let read = approval_request(&file, CommandFolder::RequestCwd);
        assert!(!read.command);
        assert_eq!(read.folder, None);
        for profile in [
            crate::provider::claude::profile(),
            crate::provider::codex::profile(Path::new("/home"), &[]),
            crate::provider::grok::profile(Path::new("/home"), &[], &[]),
        ] {
            assert_eq!(
                profile.command_folder,
                CommandFolder::Unnamed,
                "{}",
                profile.name
            );
        }
    }

    #[test]
    fn an_approval_targets_the_command_then_the_location_then_the_path() {
        let location = || vec![ToolCallLocation::new("src/main.rs")];
        let command = ToolCallUpdateFields::new()
            .raw_input(json!({ "command": "rm -rf build", "file_path": "a.txt" }))
            .locations(location());
        assert_eq!(
            approval_target(&command),
            (Some("rm -rf build".to_owned()), false)
        );
        let located = ToolCallUpdateFields::new()
            .raw_input(json!({ "file_path": "a.txt" }))
            .locations(location());
        assert_eq!(
            approval_target(&located),
            (Some("src/main.rs".to_owned()), false)
        );
        let file =
            ToolCallUpdateFields::new().raw_input(json!({ "file_path": "a.txt", "path": "b" }));
        assert_eq!(approval_target(&file), (Some("a.txt".to_owned()), false));
        let path = ToolCallUpdateFields::new().raw_input(json!({ "path": "b.txt" }));
        assert_eq!(approval_target(&path), (Some("b.txt".to_owned()), false));
        let search = ToolCallUpdateFields::new().raw_input(json!({ "pattern": "TODO" }));
        assert_eq!(approval_target(&search), (None, false));
        assert_eq!(approval_target(&ToolCallUpdateFields::new()), (None, false));
    }

    #[test]
    fn a_grok_shell_request_reads_as_its_whole_script() {
        // The request Grok 1.0.77 sent for a shell command, recorded on
        // 2026-11-30 (`docs/harness-providers.md`, A10).
        let grok = ToolCallUpdateFields::new()
            .kind(AgentToolKind::Execute)
            .title("Execute `echo one; echo two | tr a-z A-Z`".to_owned())
            .raw_input(json!({
                "variant": "Bash",
                "command": "echo one; echo two | tr a-z A-Z",
                "description": "Run the exact echo and tr command",
                "is_background": false
            }));
        let read = approval_request(&grok, CommandFolder::Unnamed);
        assert_eq!(
            read.target.as_deref(),
            Some("echo one; echo two | tr a-z A-Z")
        );
        assert!(read.command);
        assert!(!read.cut);
        assert_eq!(read.folder, None);
        assert!(read.edits.unwrap_or_default().is_empty());
    }

    #[test]
    fn an_approval_target_over_the_cap_is_cut_and_says_so() {
        let exact = "x".repeat(APPROVAL_TARGET_BYTES);
        let whole = ToolCallUpdateFields::new().raw_input(json!({ "command": exact }));
        assert_eq!(approval_target(&whole), (Some(exact), false));
        let long = "x".repeat(APPROVAL_TARGET_BYTES + 1);
        let over = ToolCallUpdateFields::new().raw_input(json!({ "command": long }));
        let (target, cut) = approval_target(&over);
        assert!(cut);
        assert_eq!(
            target.map(|target| target.len()),
            Some(APPROVAL_TARGET_BYTES)
        );
    }

    fn kind_error(kind: &str) -> Error {
        Error::internal_error().data(json!({ "errorKind": kind }))
    }

    #[test]
    fn a_failure_is_a_sign_in_or_a_usage_limit_only_when_the_agent_says_so() {
        assert_eq!(
            failure_cause(&Error::auth_required()),
            Some(FailureCause::SignInRequired)
        );
        assert_eq!(
            failure_cause(&Error::auth_required().data(json!({ "errorKind": "rate_limit" }))),
            Some(FailureCause::SignInRequired)
        );
        for kind in ["authentication_failed", "oauth_org_not_allowed"] {
            assert_eq!(
                failure_cause(&kind_error(kind)),
                Some(FailureCause::SignInRequired),
                "{kind}"
            );
        }
        for kind in ["rate_limit", "billing_error", "account_on_hold"] {
            assert_eq!(
                failure_cause(&kind_error(kind)),
                Some(FailureCause::UsageLimit),
                "{kind}"
            );
        }
        for kind in ["worker_shutdown", "server_error", "", "RATE_LIMIT"] {
            assert_eq!(failure_cause(&kind_error(kind)), None, "{kind}");
        }
        assert_eq!(failure_cause(&Error::internal_error()), None);
        assert_eq!(failure_cause(&failure("rate_limit")), None);
        assert_eq!(
            failure_cause(&Error::internal_error().data(json!({ "errorKind": 7 }))),
            None
        );
        assert_eq!(
            failure_cause(&Error::internal_error().data(json!({ "kind": "rate_limit" }))),
            None
        );
    }

    #[test]
    fn a_session_failure_carries_the_message_and_the_cause() {
        let limit = SessionFailure::from(
            Error::new(-32603, "You have reached your usage limit.")
                .data(json!({ "errorKind": "rate_limit", "rateLimit": { "resetsAt": 1 } })),
        );
        assert_eq!(limit.message, "You have reached your usage limit.");
        assert_eq!(limit.cause, Some(FailureCause::UsageLimit));

        let sign_in = SessionFailure::from(Error::auth_required());
        assert_eq!(sign_in.message, "Authentication required");
        assert_eq!(sign_in.cause, Some(FailureCause::SignInRequired));

        let other = SessionFailure::from(failure("the agent cannot resume a session"));
        assert!(other.message.contains("the agent cannot resume a session"));
        assert_eq!(other.cause, None);
    }

    #[test]
    fn a_failure_keeps_the_message_and_the_text_detail_and_nothing_else() {
        // The daemon's own failures read as their text alone.
        assert_eq!(
            failure_message(&failure("Codex cannot start")),
            "Codex cannot start"
        );
        // A detail in text follows a message that says more than its code.
        let detailed = Error::new(-32603, "Request failed").data(json!("model not found"));
        assert_eq!(
            failure_message(&detailed),
            "Request failed: model not found"
        );
        // What else an agent sends with an error is not kept: request bodies,
        // headers, stack traces.
        let leaky = Error::new(-32603, "Internal error").data(json!({
            "message": "upstream returned 500",
            "request": { "headers": { "authorization": "Bearer secret-token" } },
            "stack": "at fetch (/home/user/agent.js:1:1)"
        }));
        assert_eq!(failure_message(&leaky), "upstream returned 500");
        let bare = Error::new(-32603, "Internal error").data(json!({ "errorKind": "x" }));
        assert_eq!(failure_message(&bare), "Internal error");
        assert_eq!(
            failure_message(&Error::new(-32000, "")),
            "Authentication required"
        );
        // A long detail is cut.
        let long = failure(&"a".repeat(64 << 10));
        assert_eq!(failure_message(&long).len(), FAILURE_BYTES);
    }

    fn meta(value: Value) -> Meta {
        value.as_object().unwrap().clone()
    }

    /// The forms each provider gave in `docs/harness-providers.md`.
    #[test]
    fn a_daemon_tool_is_named_by_fields_the_agent_sets_and_never_by_a_title() {
        let claude_request = meta(json!({ "claudeCode": {
            "toolName": "mcp__crowbot__memory",
            "mcpServer": { "name": "crowbot", "source": "dynamic" }
        } }));
        assert_eq!(
            daemon_tool(Some(&json!({})), Some(&claude_request)).as_deref(),
            Some("memory")
        );
        let claude_call = meta(json!({ "claudeCode": { "toolName": "mcp__crowbot__memory" } }));
        assert_eq!(
            daemon_tool(None, Some(&claude_call)).as_deref(),
            Some("memory")
        );
        let other_server = meta(json!({ "claudeCode": {
            "toolName": "mcp__crowbot__memory",
            "mcpServer": { "name": "elsewhere" }
        } }));
        assert_eq!(daemon_tool(None, Some(&other_server)), None);
        let claude_shell = meta(json!({ "claudeCode": { "toolName": "Bash" } }));
        assert_eq!(
            daemon_tool(
                Some(&json!({ "command": "mcp__crowbot__memory" })),
                Some(&claude_shell)
            ),
            None
        );

        let codex = meta(json!({ "is_mcp_tool_call": true }));
        let codex_input = json!({ "server": "crowbot", "tool": "memory", "arguments": {} });
        assert_eq!(
            daemon_tool(Some(&codex_input), Some(&codex)).as_deref(),
            Some("memory")
        );
        let codex_other = json!({ "server": "elsewhere", "tool": "memory" });
        assert_eq!(daemon_tool(Some(&codex_other), Some(&codex)), None);
        // The same input with no flag is a shell command's or a file's.
        assert_eq!(
            daemon_tool(Some(&codex_input), Some(&meta(json!({})))),
            None
        );

        let grok = meta(json!({ "x.ai/tool": { "name": "use_tool", "kind": "use_tool" } }));
        let grok_input = json!({ "variant": "UseTool", "tool_name": "crowbot__memory" });
        assert_eq!(
            daemon_tool(Some(&grok_input), Some(&grok)).as_deref(),
            Some("memory")
        );
        let grok_shell = meta(json!({ "x.ai/tool": { "name": "run_terminal_command" } }));
        assert_eq!(daemon_tool(Some(&grok_input), Some(&grok_shell)), None);

        // No meta: a title or an input alone names nothing.
        assert_eq!(daemon_tool(Some(&codex_input), None), None);
        assert_eq!(daemon_tool(Some(&grok_input), None), None);
    }
}
