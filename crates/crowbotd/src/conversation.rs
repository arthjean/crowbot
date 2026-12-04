use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crowbot_protocol::{
    ApprovalClosure, ApprovalDecision, ApprovalReason, Bot, CheckpointMoment, ConversationSnapshot,
    Event, FailureCause, GoalCheckOutcome, GoalEnd, GoalPause, GoalState, Interruption,
    MESSAGE_LENGTH, MemoryAuthor, MemoryChange, MemoryOperation, QueueState, RestoreRefusal,
    RoutineIncident, RoutinePause, RoutineState, RunOutcome, ServerMessage, SkillAuthor,
    SkillChange, TurnEnd, TurnOrigin, TurnRefusal, UserMessage,
};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

use crate::approval::{self, Answer, Request, Standing};
use crate::checkpoints::{self, Moment, RestoreRequest};
use crate::daemon::Daemon;
use crate::delegation::schema::Schema;
use crate::delegation::{self, CORRECTIONS, Outcome, REPLY_CHARACTERS};
use crate::goals::{self, CheckEnd, Edits, GOAL_CHECK_FAILURES, GOAL_TURN_LIMIT};
use crate::guard::{
    self, BUDGET_SUMMARY, INACTIVITY_LIMIT, INACTIVITY_TOOL_LIMIT, Progress, RETRY_DELAYS,
    SESSION_IDLE_LIMIT, SUMMARY_REFUSAL, StopNote,
};
use crate::handoff::{self, HANDOFF_CHARACTERS};
use crate::mcp::{DirectTools, SessionEndpoint, SessionTools, ToolSignal};
use crate::prompt::{Audience, Sections, SessionPrompt};
use crate::provider::start_clock::{Phase, StartClock};
use crate::provider::{
    self,
    acp::{
        AgentEvent, ApprovalAnswer, LostSessionHandoff, SessionCommand, SessionConfig,
        SessionFailure,
    },
};
use crate::routines::RUN_RETRY_DELAYS;
use crate::store::{
    BotRow, Conversation, DelegationRow, EventsPage, GoalRow, MemoryWriter, ProviderSession,
    Recorder, Reported, ReviewChanges, ReviewRow, RunEnd, SharedStore, SkillPlan, SkillWriter,
    StoreError, Tokens, TurnEndKind, Verdict, session_fingerprint,
};
use crate::tools::{Outputs, SessionKind, SkillUses, ToolContext, TurnGate};

/// How long an agent gets to end its turn after a stop, before its process is closed.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const PAGE_EVENTS: usize = 200;
/// How many events a client gets in one answer so that an event it asked for
/// joins the ones it holds. Past that, it gets a page around the event.
const JOINED_EVENTS: usize = 5 * PAGE_EVENTS;

pub type Sink = UnboundedSender<ServerMessage>;

pub enum Command {
    Subscribe {
        connection: u64,
        sink: Sink,
    },
    Unsubscribe {
        connection: u64,
    },
    Prompt {
        text: String,
        sink: Sink,
    },
    LoadOlder {
        before: i64,
        sink: Sink,
    },
    /// A client wants an event that it has not loaded. It gets the events from
    /// the start of that event's turn up to the oldest one it holds, or a page
    /// around the event when too many lie between.
    Reveal {
        event_id: i64,
        before: i64,
        sink: Sink,
    },
    LoadNewer {
        after: i64,
        until: i64,
        sink: Sink,
    },
    SetDraft {
        text: String,
        sink: Sink,
    },
    ResolveApproval {
        approval_id: String,
        decision: ApprovalDecision,
        sink: Sink,
    },
    Stop,
    EditQueued {
        queue_id: i64,
        text: String,
        sink: Sink,
    },
    DeleteQueued {
        queue_id: i64,
        sink: Sink,
    },
    SendQueuedNow {
        queue_id: i64,
        sink: Sink,
    },
    ResumeQueue {
        sink: Sink,
    },
    /// A client shows the conversation up to its end. With `following`, it
    /// keeps the end on screen, so the turns that end next are read as well.
    MarkRead {
        connection: u64,
        following: bool,
        sink: Sink,
    },
    /// The bot moved to Full access, or its rules changed: each approval
    /// that waits is answered again from the sources as they now stand.
    StandingChanged,
    /// A person changes the bot's memory; the change is recorded in this
    /// conversation, in its place among the events.
    ChangeMemory {
        operations: Vec<MemoryOperation>,
        sink: Sink,
    },
    /// A person accepts a change of memory a review proposed; it applies
    /// whole, recorded in this conversation with the review as its author.
    AcceptProposal {
        proposal_id: i64,
        sink: Sink,
    },
    /// A review of the bot proposed changes of memory: this conversation,
    /// the one the review was started for, records each proposal.
    RecordProposals {
        events: Vec<Event>,
    },
    /// A person, or the curator, changes the bot's skills; the change is
    /// recorded in this conversation, in its place among the events.
    ChangeSkills {
        plans: Vec<SkillPlan>,
        author: SkillAuthor,
        sink: Sink,
    },
    /// The scheduler starts a queued run of this conversation's routine,
    /// with its prompt.
    StartRun {
        run_id: i64,
        text: String,
    },
    /// The daemon records an event of its own here, in its place among the
    /// events.
    Notice {
        event: Event,
    },
    /// The routine this conversation belonged to was deleted.
    RoutineDeleted,
    /// A person puts files of the bot's folder back as they were before the
    /// turn that the `UserText` event `event_id` started.
    Restore {
        event_id: i64,
        paths: Option<Vec<String>>,
        confirm: bool,
        sink: Sink,
    },
    /// A message the daemon wrote arrived in the queue: a delegated goal,
    /// or the result of a delegation. It starts when it can.
    QueueArrived,
    /// A person stops this conversation with what it delegated: the turn
    /// stops, and the queue holds what arrives next for a person.
    StopTree,
    /// A person sets the goal of this conversation, in place of the one it
    /// had, and the bot starts working toward it.
    SetGoal {
        text: String,
        checks: Vec<String>,
        sink: Sink,
    },
    /// A person resumes the paused goal of this conversation.
    ResumeGoal {
        sink: Sink,
    },
    /// A person takes the goal of this conversation away.
    ClearGoal {
        sink: Sink,
    },
    /// The daemon starts the review this conversation holds, with its prompt.
    Review {
        text: String,
    },
    /// A review of this conversation's work changed the bot's memory or
    /// skills: the conversation records what changed, with a link to it.
    RecordReview {
        review_conversation_id: i64,
        memory: Vec<MemoryChange>,
        skills: Vec<SkillChange>,
    },
    /// The bot is being deleted, or the daemon stops: the running turn stops,
    /// then the task ends and tells so through `done`. An agent that has not
    /// ended its turn after `patience` is closed.
    ShutDown {
        done: oneshot::Sender<()>,
        patience: Duration,
    },
}

enum Input {
    Command(Command),
    Agent {
        generation: u64,
        event: AgentEvent,
    },
    SessionClosed {
        generation: u64,
        result: Result<(), SessionFailure>,
    },
    /// A call to a daemon tool, through the session's endpoint.
    Tool {
        generation: u64,
        signal: ToolSignal,
    },
    /// A check of the goal ended, or was not allowed to run.
    Check {
        run: u64,
        result: CheckResult,
    },
}

/// What came of one check of a goal.
enum CheckResult {
    Ended(CheckEnd),
    /// A person declined it, or a rule or a floor refused it.
    Declined,
    /// It was stopped, or its request was cancelled.
    Cancelled,
}

/// The checks of a goal that run after one of its turns completed, one at
/// a time, each once its request is allowed.
struct Checking {
    goal_id: i64,
    text: String,
    checks: Vec<String>,
    /// The check that runs, or waits for its approval.
    next: usize,
    /// The turns of the goal so far, the one just ended included.
    turns: u32,
    /// What the bot said of the turn just ended, read once every check
    /// passed: never `not_met`, which runs no check.
    verdict: Option<Verdict>,
    /// The run of the check that runs: a result of an earlier one is not read.
    run: u64,
    /// Dropped to end the check that runs.
    _cancel: Option<oneshot::Sender<()>>,
}

#[derive(Clone)]
pub struct ConversationHandle {
    inputs: UnboundedSender<Input>,
}

impl ConversationHandle {
    pub fn send(&self, command: Command) {
        self.inputs.send(Input::Command(command)).ok();
    }
}

pub fn spawn(daemon: Arc<Daemon>, conversation: &Conversation) -> ConversationHandle {
    let (inputs, receiver) = mpsc::unbounded_channel();
    let store = daemon.store().clone();
    let review = store
        .with(|store| store.review(conversation.id))
        .unwrap_or_else(|error| {
            eprintln!(
                "[crowbotd] conversation {}: cannot read whether it is a review: {error}",
                conversation.id
            );
            None
        });
    let routine = store
        .with(|store| store.routine_of_conversation(conversation.id))
        .unwrap_or_else(|error| {
            eprintln!(
                "[crowbotd] conversation {}: cannot read whether it is a routine's: {error}",
                conversation.id
            );
            None
        });
    let delegated = store
        .with(|store| store.delegation(conversation.id))
        .unwrap_or_else(|error| {
            eprintln!(
                "[crowbotd] conversation {}: cannot read whether it is delegated: {error}",
                conversation.id
            );
            None
        })
        .is_some();
    let actor = Actor {
        id: conversation.id,
        bot_id: conversation.bot_id,
        review,
        routine,
        delegated,
        held: false,
        next_run: None,
        uses: SkillUses::default(),
        titled: conversation.title.is_some(),
        recorder: Recorder::new(store.clone(), conversation.id),
        store,
        daemon,
        closing: None,
        finished: false,
        followers: HashSet::new(),
        inputs: inputs.clone(),
        subscribers: Vec::new(),
        session: None,
        generation: 0,
        approvals: Vec::new(),
        next_approval: now_ms(),
        turn_active: false,
        turn: 0,
        gate: TurnGate::default(),
        stop_due: None,
        next_after_stop: false,
        running: RunningTurn::default(),
        stop_note: None,
        retry: None,
        checking: None,
        check_runs: 0,
    };
    tokio::spawn(actor.run(receiver));
    ConversationHandle { inputs }
}

struct Subscriber {
    connection: u64,
    sink: Sink,
}

struct Session {
    generation: u64,
    /// The revision of the bot's session settings this session was started with.
    revision: i64,
    /// The bot as it was when the session started. Its model is the one the
    /// session runs on.
    bot: Bot,
    /// The provider that ran the conversation before, when it is another
    /// one. Taken when the session starts, to record the change once.
    moved_from: Option<String>,
    commands: UnboundedSender<SessionCommand>,
    task: AbortHandle,
    /// The versions of the system prompt's sections the session has seen:
    /// at its start, then in each note since.
    sections: BTreeMap<String, String>,
    /// Who the sections are written for, fixed when the session starts.
    audience: Audience,
    /// The daemon's tools for this session. Dropped with the session.
    _tools: Option<SessionTools>,
    /// The provider's id of the session, once the agent started it.
    provider_session_id: Option<String>,
    /// The size of the context the agent reported last.
    context_used: Option<u64>,
    /// The agent reported a smaller context than before: it compacted it,
    /// and the next note sends again what renews (`prompt.rs`).
    compacted: bool,
    /// Set while a session started ahead of its first message waits for
    /// it: the session closes `SESSION_IDLE_LIMIT` after. Such a session is
    /// stored only when that message goes to it, since an agent may refuse
    /// to resume a session that never had a prompt (Codex 0.166.0 does):
    /// one that closes unused leaves the next message to start a new one.
    waiting_since: Option<Instant>,
}

/// What the daemon watches in the turn that runs (`guard.rs`).
struct RunningTurn {
    origin: TurnOrigin,
    /// The message that started the turn, which a retry sends again.
    text: String,
    /// The retries sent before this turn: 0 for a turn of its own.
    retries: usize,
    /// The agent said something, started a tool call, or asked to run one:
    /// a failure that follows is not retried.
    said: bool,
    progress: Progress,
    /// What the agent reported the turn consumed, and the provider and the
    /// provider session that reported it.
    usage: Option<(String, Option<String>, Reported)>,
    /// Why the daemon stopped the turn itself, recorded as its end.
    stop_cause: Option<Interruption>,
    /// What the note of the next message tells of that stop.
    stop_note: Option<StopNote>,
    /// An approval could not be stored, so it was declined: the turn ends
    /// as failed, with this cause.
    not_recorded: Option<String>,
    /// When the turn last heard from its agent or from a person.
    last_activity: Instant,
    /// The active skills of the bot when the turn started: the ones its
    /// index listed.
    indexed: u32,
    /// The run of a routine this turn is.
    run: Option<i64>,
    /// The agent sent an event of the turn: a message, a thought, a tool
    /// call, or a request.
    heard: bool,
    /// The `UserText` event that started the turn, and the bot's folder,
    /// when the daemon recorded it before the turn: the record after the
    /// turn is then taken too.
    checkpoint: Option<(i64, String)>,
    /// The goal that was active when the turn began: its end is read for
    /// that goal.
    goal: Option<i64>,
    /// The agent's tool calls, for the reminder to verify an edit.
    edits: Edits,
}

impl Default for RunningTurn {
    fn default() -> Self {
        Self {
            origin: TurnOrigin::User,
            text: String::new(),
            retries: 0,
            said: false,
            progress: Progress::default(),
            usage: None,
            stop_cause: None,
            stop_note: None,
            not_recorded: None,
            last_activity: Instant::now(),
            indexed: 0,
            run: None,
            heard: false,
            checkpoint: None,
            goal: None,
            edits: Edits::default(),
        }
    }
}

/// The same message, to send again once `due` passes.
struct Retry {
    text: String,
    /// The retries sent before this one.
    retries: usize,
    due: Instant,
}

/// How a message reaches an agent: through the session that runs, or a
/// session to start.
enum Delivery {
    /// The note is the one the message is stored with, and `seen` the
    /// versions it tells, which the session has seen once it reads it.
    Live {
        note: Option<String>,
        seen: BTreeMap<String, String>,
    },
    Start(Box<Plan>),
}

impl Delivery {
    fn note(&self) -> Option<String> {
        match self {
            Self::Live { note, .. } => note.clone(),
            Self::Start(plan) => plan.note.clone(),
        }
    }
}

/// A provider session to start, read before the message is recorded so that
/// the message keeps its note.
struct Plan {
    revision: i64,
    bot: Bot,
    resumed: Option<ProviderSession>,
    moved_from: Option<String>,
    system_prompt: SessionPrompt,
    sections: BTreeMap<String, String>,
    audience: Audience,
    note: Option<String>,
    /// The generation the session runs under, and the endpoint of its
    /// tools, opened first so that the system prompt names only the tools
    /// the session reaches.
    generation: u64,
    tools: Option<SessionTools>,
    /// Times the phases of the start, from the skills projection on.
    clock: StartClock,
    /// The sections the resumed provider session saw last, which a session
    /// started ahead of its message keeps until that message's note.
    held_sections: Option<BTreeMap<String, String>>,
}

/// Waits until the turn is stopped. A stop that comes before the provider
/// session exists ends the turn here: no agent runs yet to end it. A prompt
/// that comes meanwhile is kept in `prompts`, for the session to run once it
/// opens: a session started ahead of its first message gets that message
/// while it starts.
async fn stopped(
    commands: &mut UnboundedReceiver<SessionCommand>,
    prompts: &mut Vec<SessionCommand>,
) {
    loop {
        match commands.recv().await {
            Some(SessionCommand::Cancel { approvals }) => {
                for approval in approvals {
                    approval.send(ApprovalAnswer::Cancel).ok();
                }
                return;
            }
            Some(prompt @ SessionCommand::Prompt { .. }) => prompts.push(prompt),
            None => std::future::pending().await,
        }
    }
}

struct PendingApproval {
    id: String,
    tool_call_id: String,
    title: Option<String>,
    request: Request,
    reply: oneshot::Sender<ApprovalAnswer>,
}

struct TurnFailure {
    message: String,
    cause: Option<FailureCause>,
    provider: Option<String>,
}

impl TurnFailure {
    fn before_session(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: None,
            provider: None,
        }
    }

    fn of_provider(provider: &str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: None,
            provider: Some(provider.to_owned()),
        }
    }

    fn into_event(self) -> Event {
        Event::TurnFailed {
            message: self.message,
            cause: self.cause,
            provider: self.provider,
        }
    }
}

struct Actor {
    id: i64,
    bot_id: i64,
    /// The review this conversation holds, when it is one: its sessions
    /// call the daemon's tools of a review only, and no person writes in it.
    review: Option<ReviewRow>,
    /// The routine this conversation belongs to, when it is one's: its
    /// sessions are of kind `Routine`.
    routine: Option<i64>,
    /// Another conversation delegated to this one: its sessions are of kind
    /// `Delegated`, and its turns of origin `Delegation` return a result.
    delegated: bool,
    /// A person stopped this conversation with what it delegated: what the
    /// daemon queues next waits for a person.
    held: bool,
    /// The run of the routine the next turn is, taken when it begins.
    next_run: Option<i64>,
    /// The skill versions `skill_view` loaded, per turn.
    uses: SkillUses,
    /// The conversation has its title, so no later message can give it one.
    titled: bool,
    daemon: Arc<Daemon>,
    /// Set while the bot is being deleted: answered once no turn runs.
    closing: Option<oneshot::Sender<()>>,
    finished: bool,
    /// The attached clients that keep the end of the conversation on screen.
    followers: HashSet<u64>,
    store: SharedStore,
    recorder: Recorder,
    inputs: UnboundedSender<Input>,
    subscribers: Vec<Subscriber>,
    session: Option<Session>,
    generation: u64,
    approvals: Vec<PendingApproval>,
    next_approval: u64,
    turn_active: bool,
    /// The number of the turn that runs, or that ran last.
    turn: u64,
    /// Open while a turn runs and no stop is asked: the daemon's tools run
    /// only with a permit of it (`tools.rs`).
    gate: TurnGate,
    /// Set while a stop waits for the agent to end the turn.
    stop_due: Option<Instant>,
    /// Set by "send now": the next queued message starts however the turn ends.
    next_after_stop: bool,
    running: RunningTurn,
    /// Why the guards stopped the last turn, which the note of the next
    /// message tells the agent once.
    stop_note: Option<StopNote>,
    /// A failed turn waits to be sent again.
    retry: Option<Retry>,
    /// The checks of the goal run: no turn starts until they end.
    checking: Option<Checking>,
    /// The runs of checks so far, which number each one.
    check_runs: u64,
}

impl Actor {
    async fn run(mut self, mut inputs: UnboundedReceiver<Input>) {
        loop {
            let input = match self.next_deadline() {
                Some(deadline) => tokio::select! {
                    input = inputs.recv() => input,
                    () = tokio::time::sleep_until(deadline.into()) => {
                        self.deadline_passed();
                        continue;
                    }
                },
                None => inputs.recv().await,
            };
            match input {
                Some(Input::Command(command)) => self.handle_command(command),
                Some(Input::Agent { generation, event }) => {
                    if self.is_current(generation) {
                        self.running.last_activity = Instant::now();
                        self.handle_agent(event);
                    }
                }
                Some(Input::SessionClosed { generation, result }) => {
                    self.session_closed(generation, result);
                }
                Some(Input::Tool { generation, signal }) => {
                    if self.is_current(generation) {
                        self.running.last_activity = Instant::now();
                    }
                    self.tool_signal(generation, signal);
                }
                Some(Input::Check { run, result }) => self.check_ended(run, result),
                None => break,
            }
            if self.finished {
                break;
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        [
            self.recorder.save_due(),
            self.stop_due,
            self.inactive_due(),
            self.retry.as_ref().map(|retry| retry.due),
            self.idle_due(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// When a turn the daemon started, which waits on no person, has heard
    /// nothing from its agent for too long: longer while one of its tool
    /// calls runs, since a silent build is busy, not stuck.
    fn inactive_due(&self) -> Option<Instant> {
        (self.turn_active
            && self.running.origin != TurnOrigin::User
            && self.approvals.is_empty()
            && self.stop_due.is_none())
        .then(|| self.running.last_activity + guard::scaled(self.inactivity_limit()))
    }

    /// The silence after which the running turn counts as inactive.
    fn inactivity_limit(&self) -> Duration {
        if self.running.progress.running() {
            INACTIVITY_TOOL_LIMIT
        } else {
            INACTIVITY_LIMIT
        }
    }

    /// When a session started ahead of its first message has waited for it
    /// long enough.
    fn idle_due(&self) -> Option<Instant> {
        let since = self.session.as_ref()?.waiting_since?;
        (!self.turn_active).then(|| since + guard::scaled(SESSION_IDLE_LIMIT))
    }

    fn deadline_passed(&mut self) {
        let now = Instant::now();
        if self.idle_due().is_some_and(|due| due <= now) {
            self.close_session();
        }
        if self.recorder.save_due().is_some_and(|due| due <= now) {
            let saved = self.recorder.save();
            self.report_store(saved);
        }
        if self.stop_due.is_some_and(|due| due <= now) {
            self.close_session();
            self.end_turn(Event::TurnInterrupted {
                cause: Interruption::AgentUnresponsive,
            });
        }
        if self.inactive_due().is_some_and(|due| due <= now) {
            self.guard_stop(Interruption::Inactive);
        }
        if self.retry.as_ref().is_some_and(|retry| retry.due <= now) {
            self.send_retry();
        }
    }

    fn is_current(&self, generation: u64) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.generation == generation)
    }

    fn handle_command(&mut self, command: Command) {
        match command {
            Command::Subscribe { connection, sink } => {
                self.subscribe(connection, sink);
                self.warm();
            }
            Command::Unsubscribe { connection } => {
                self.subscribers
                    .retain(|subscriber| subscriber.connection != connection);
                self.followers.remove(&connection);
            }
            Command::MarkRead {
                connection,
                following,
                sink,
            } => self.mark_read(connection, following, &sink),
            Command::Prompt { text, sink } => self.prompt(text, &sink),
            Command::LoadOlder { before, sink } => {
                let page = self
                    .store
                    .with(|store| store.events_page(self.id, Some(before), PAGE_EVENTS));
                self.send_older(page, &sink);
            }
            Command::Reveal {
                event_id,
                before,
                sink,
            } => {
                let window = self.store.with(|store| {
                    store.events_around(self.id, event_id, before, JOINED_EVENTS, PAGE_EVENTS)
                });
                let answer = match window {
                    Ok(window) if window.newer.is_some() => ServerMessage::EventsWindow {
                        conversation_id: self.id,
                        events: window.events,
                        older: window.older,
                        newer: window.newer,
                    },
                    Ok(window) => ServerMessage::OlderEvents {
                        conversation_id: self.id,
                        events: window.events,
                        older: window.older,
                    },
                    Err(error) => ServerMessage::OlderEventsFailed {
                        conversation_id: self.id,
                        message: error.to_string(),
                    },
                };
                sink.send(answer).ok();
            }
            Command::LoadNewer { after, until, sink } => {
                let page = self
                    .store
                    .with(|store| store.events_between(self.id, after, until, PAGE_EVENTS));
                let answer = match page {
                    Ok(page) => ServerMessage::NewerEvents {
                        conversation_id: self.id,
                        events: page.events,
                        newer: page.newer,
                    },
                    Err(error) => ServerMessage::NewerEventsFailed {
                        conversation_id: self.id,
                        message: error.to_string(),
                    },
                };
                sink.send(answer).ok();
            }
            Command::SetDraft { text, sink } => {
                if let Err(error) = self.store.with(|store| store.set_draft(self.id, &text)) {
                    report(&sink, error.to_string());
                }
            }
            Command::ResolveApproval {
                approval_id,
                decision,
                sink,
            } => self.resolve_approval(&approval_id, decision, &sink),
            Command::Stop => {
                // A person who stops the conversation stops its retry too.
                self.retry = None;
                self.stop(STOP_TIMEOUT);
            }
            Command::EditQueued {
                queue_id,
                text,
                sink,
            } => self.edit_queued(queue_id, &text, &sink),
            Command::DeleteQueued { queue_id, sink } => self.delete_queued(queue_id, &sink),
            Command::SendQueuedNow { queue_id, sink } => self.send_queued_now(queue_id, &sink),
            Command::ResumeQueue { sink } => self.resume_queue(&sink),
            Command::StandingChanged => self.review_approvals(),
            Command::ChangeMemory { operations, sink } => self.change_memory(&operations, &sink),
            Command::AcceptProposal { proposal_id, sink } => {
                self.accept_proposal(proposal_id, &sink);
            }
            Command::RecordProposals { events } => {
                let closed = self.recorder.close();
                self.report_store(closed);
                for event in events {
                    self.emit(event);
                }
            }
            Command::ChangeSkills {
                plans,
                author,
                sink,
            } => self.change_skills(&plans, author, &sink),
            Command::StartRun { run_id, text } => self.start_run(run_id, text),
            Command::Notice { event } => {
                let closed = self.recorder.close();
                self.report_store(closed);
                self.emit(event);
            }
            Command::RoutineDeleted => self.routine = None,
            Command::Restore {
                event_id,
                paths,
                confirm,
                sink,
            } => self.restore(event_id, paths.as_deref(), confirm, &sink),
            Command::QueueArrived => self.queue_arrived(),
            Command::StopTree => {
                self.held = true;
                self.retry = None;
                self.hold_queue();
                self.stop(STOP_TIMEOUT);
            }
            Command::SetGoal { text, checks, sink } => self.set_goal(&text, &checks, &sink),
            Command::ResumeGoal { sink } => self.resume_goal(&sink),
            Command::ClearGoal { sink } => self.clear_goal(&sink),
            Command::Review { text } => self.start_review(text),
            Command::RecordReview {
                review_conversation_id,
                memory,
                skills,
            } => {
                let closed = self.recorder.close();
                self.report_store(closed);
                self.emit(Event::ReviewApplied {
                    review_conversation_id,
                    memory,
                    skills,
                });
            }
            Command::ShutDown { done, patience } => self.shut_down(done, patience),
        }
    }

    /// Applies a person's change of the bot's memory, all or none, with the
    /// event that records it, after the text still in memory.
    fn change_memory(&mut self, operations: &[MemoryOperation], sink: &Sink) {
        let closed = self.recorder.close();
        self.report_store(closed);
        let writer = MemoryWriter {
            author: MemoryAuthor::User,
            bot_id: self.bot_id,
            default_source: None,
        };
        let id = self.id;
        match self
            .store
            .with(|store| store.record_memory_change(id, &writer, operations))
        {
            Ok(event) => {
                let changes = match &event {
                    Some(Event::MemoryChanged { changes, .. }) => changes.clone(),
                    _ => Vec::new(),
                };
                if let Some(event) = event {
                    self.broadcast(ServerMessage::ConversationEvent {
                        conversation_id: self.id,
                        event,
                        at_ms: at_ms(),
                    });
                }
                self.daemon.publish_memory(self.bot_id, &changes);
            }
            Err(error) => report(sink, error.to_string()),
        }
    }

    /// Applies a proposal of a review that a person accepted, whole, with
    /// the event that records it, after the text still in memory. A refusal
    /// goes back to the person, and every client gets the proposals left.
    fn accept_proposal(&mut self, proposal_id: i64, sink: &Sink) {
        let closed = self.recorder.close();
        self.report_store(closed);
        let writer = MemoryWriter {
            author: MemoryAuthor::Review,
            bot_id: self.bot_id,
            default_source: None,
        };
        let id = self.id;
        let accepted = self
            .store
            .with(|store| store.accept_proposal(id, &writer, proposal_id));
        let changes = match accepted {
            Ok(Some(event)) => {
                let changes = match &event {
                    Event::MemoryChanged { changes, .. } => changes.clone(),
                    _ => Vec::new(),
                };
                self.broadcast(ServerMessage::ConversationEvent {
                    conversation_id: self.id,
                    event,
                    at_ms: at_ms(),
                });
                changes
            }
            Ok(None) => Vec::new(),
            Err(error) => {
                report(sink, error.to_string());
                Vec::new()
            }
        };
        self.daemon.publish_memory(self.bot_id, &changes);
    }

    /// Applies a change of the bot's skills by a person or the curator, all
    /// or none, with the event that records it, after the text still in
    /// memory.
    fn change_skills(&mut self, plans: &[SkillPlan], author: SkillAuthor, sink: &Sink) {
        let closed = self.recorder.close();
        self.report_store(closed);
        let writer = SkillWriter {
            author,
            bot_id: self.bot_id,
            conversation_id: Some(self.id),
        };
        let id = self.id;
        match self
            .store
            .with(|store| store.record_skill_change(id, &writer, plans))
        {
            Ok(event) => {
                if let Some(event) = event {
                    self.broadcast(ServerMessage::ConversationEvent {
                        conversation_id: self.id,
                        event,
                        at_ms: at_ms(),
                    });
                    self.daemon.skills_changed(self.bot_id);
                } else {
                    // Nothing changed: the client still gets the skills.
                    self.daemon.publish_skills(self.bot_id);
                }
            }
            Err(error) => report(sink, error.to_string()),
        }
    }

    fn mark_read(&mut self, connection: u64, following: bool, sink: &Sink) {
        let subscribed = self
            .subscribers
            .iter()
            .any(|subscriber| subscriber.connection == connection);
        if following && subscribed {
            self.followers.insert(connection);
        } else {
            self.followers.remove(&connection);
        }
        match self.store.with(|store| store.mark_read(self.id)) {
            Ok(_) => self.daemon.publish_bot(self.bot_id),
            Err(error) => report(sink, error.to_string()),
        }
    }

    /// Tells the daemon what this conversation is doing, for the bot's state.
    fn sync(&self) {
        self.daemon.report_activity(
            self.id,
            self.bot_id,
            self.turn_active || self.checking.is_some(),
            !self.approvals.is_empty(),
        );
    }

    /// The level and the rules come from the bot's record and from nowhere
    /// else: no prompt, tool result, or file reaches them. A record that
    /// cannot be read is `None`, and nothing is then allowed without a person.
    fn standing(&self) -> Option<Standing> {
        self.store
            .with(|store| {
                let Some(row) = store.bot(self.bot_id)? else {
                    return Ok::<_, StoreError>(None);
                };
                Ok(Some(Standing {
                    level: row.bot.permission_level,
                    folder: PathBuf::from(row.bot.workspace),
                    rules: store.approval_rules(self.bot_id)?,
                }))
            })
            .ok()
            .flatten()
    }

    /// Answers again each approval that waits, from the sources as they
    /// stand now: a request that was cut, or that a source could not read,
    /// keeps waiting for a person.
    fn review_approvals(&mut self) {
        if self.stop_due.is_some() || self.approvals.is_empty() {
            return;
        }
        let standing = self.standing();
        self.running.last_activity = Instant::now();
        for approval in std::mem::take(&mut self.approvals) {
            match approval::answer(&approval.request, standing.as_ref(), self.daemon.floors()) {
                Answer::Wait => self.approvals.push(approval),
                Answer::Allow(reason) => {
                    self.allow(
                        Some(approval.id),
                        approval.tool_call_id,
                        approval.title,
                        approval.reply,
                        Some(reason),
                    );
                }
                Answer::Decline(reason) => self.decline(
                    Some(approval.id),
                    approval.tool_call_id,
                    approval.title,
                    approval.reply,
                    reason,
                ),
            }
        }
        self.sync();
    }

    /// Allows a request once its answer is in the database, so the history
    /// never misses an action that ran. An answer that cannot be stored
    /// declines the request, and the turn then ends as failed. Returns
    /// whether the agent still waited for the answer.
    fn allow(
        &mut self,
        id: Option<String>,
        tool_call_id: String,
        title: Option<String>,
        reply: oneshot::Sender<ApprovalAnswer>,
        reason: Option<ApprovalReason>,
    ) -> bool {
        if reply.is_closed() {
            return false;
        }
        let allowed = Event::ApprovalResolved {
            id: id.clone(),
            tool_call_id: tool_call_id.clone(),
            title: title.clone(),
            decision: ApprovalDecision::Allowed,
            reason,
        };
        match self.record(&allowed) {
            Ok(_) => {
                reply.send(ApprovalAnswer::Allow).ok();
                self.send_event(allowed);
            }
            Err(error) => {
                reply.send(ApprovalAnswer::Decline).ok();
                self.running.not_recorded = Some(error.to_string());
                self.emit(Event::ApprovalResolved {
                    id,
                    tool_call_id,
                    title,
                    decision: ApprovalDecision::Declined,
                    reason: Some(ApprovalReason::NotRecorded),
                });
            }
        }
        true
    }

    fn decline(
        &mut self,
        id: Option<String>,
        tool_call_id: String,
        title: Option<String>,
        reply: oneshot::Sender<ApprovalAnswer>,
        reason: ApprovalReason,
    ) {
        if reply.send(ApprovalAnswer::Decline).is_ok() {
            self.emit(Event::ApprovalResolved {
                id,
                tool_call_id,
                title,
                decision: ApprovalDecision::Declined,
                reason: Some(reason),
            });
        }
    }

    fn shut_down(&mut self, done: oneshot::Sender<()>, patience: Duration) {
        self.closing = Some(done);
        self.next_after_stop = false;
        self.stop(patience);
        self.finish_closing();
    }

    /// Ends this task once no turn runs: the provider process closes with it.
    fn finish_closing(&mut self) {
        if self.turn_active {
            return;
        }
        if let Some(done) = self.closing.take() {
            self.close_session();
            self.finished = true;
            done.send(()).ok();
        }
    }

    /// The first message of a conversation gives it its title.
    fn give_title(&mut self, first_message: &str) {
        if std::mem::replace(&mut self.titled, true) {
            return;
        }
        match self
            .store
            .with(|store| store.set_title(self.id, first_message))
        {
            Ok(true) => self.daemon.publish_conversation(self.id),
            Ok(false) => {}
            Err(error) => self.report_store(Err::<(), _>(error)),
        }
    }

    fn subscribe(&mut self, connection: u64, sink: Sink) {
        match self.snapshot() {
            Ok(snapshot) => {
                sink.send(ServerMessage::ConversationOpened(snapshot)).ok();
                self.subscribers
                    .retain(|subscriber| subscriber.connection != connection);
                self.subscribers.push(Subscriber { connection, sink });
            }
            Err(message) => report(&sink, message),
        }
    }

    fn snapshot(&mut self) -> Result<ConversationSnapshot, String> {
        self.recorder.save().map_err(|error| error.to_string())?;
        let (conversation, page, draft, queue, usage, goal) = self
            .store
            .with(|store| {
                Ok((
                    store.summary(self.id)?,
                    store.events_page(self.id, None, PAGE_EVENTS)?,
                    store.draft(self.id)?,
                    store.queue(self.id)?,
                    store.last_usage(self.id)?,
                    store.goal(self.id)?,
                ))
            })
            .map_err(|error: StoreError| error.to_string())?;
        let conversation =
            conversation.ok_or_else(|| format!("conversation {} does not exist", self.id))?;
        Ok(ConversationSnapshot {
            conversation,
            events: page.events,
            older: page.older,
            draft,
            turn_active: self.turn_active,
            pending_approvals: self
                .approvals
                .iter()
                .map(|approval| approval.id.clone())
                .collect(),
            queue,
            turn_model: self
                .session
                .as_ref()
                .filter(|_| self.turn_active)
                .map(|session| session.bot.model.clone()),
            usage,
            goal: goal.map(|row| row.goal),
        })
    }

    fn send_older(&self, page: Result<EventsPage, StoreError>, sink: &Sink) {
        let answer = match page {
            Ok(page) => ServerMessage::OlderEvents {
                conversation_id: self.id,
                events: page.events,
                older: page.older,
            },
            Err(error) => ServerMessage::OlderEventsFailed {
                conversation_id: self.id,
                message: error.to_string(),
            },
        };
        sink.send(answer).ok();
    }

    fn refuse_message(&self, sink: &Sink, message: impl Into<String>) {
        sink.send(ServerMessage::MessageRefused {
            conversation_id: self.id,
            message: message.into(),
        })
        .ok();
    }

    fn accept_message(&mut self, sink: &Sink) {
        sink.send(ServerMessage::MessageAccepted {
            conversation_id: self.id,
        })
        .ok();
        let cleared = self.store.with(|store| store.set_draft(self.id, ""));
        self.report_store(cleared);
    }

    fn prompt(&mut self, text: String, sink: &Sink) {
        if self.closing.is_some() {
            return self.refuse_message(sink, "This bot is being deleted.");
        }
        if self.review.is_some() {
            return self.refuse_message(
                sink,
                "A review takes no message. Write in another conversation of the bot.",
            );
        }
        if text.trim().is_empty() {
            return self.refuse_message(sink, "A message needs some text.");
        }
        if text.len() > MESSAGE_LENGTH && text.chars().count() > MESSAGE_LENGTH {
            return self.refuse_message(sink, "A message can hold 100,000 characters at most.");
        }
        self.held = false;
        // The conversation a person writes in is the one the bot opens on.
        match self.store.with(|store| store.make_current(self.id)) {
            Ok(true) => self.daemon.publish_bot(self.bot_id),
            Ok(false) => {}
            Err(error) => return self.refuse_message(sink, error.to_string()),
        }
        let queue = match self.queue() {
            Ok(queue) => queue,
            Err(error) => return self.refuse_message(sink, error.to_string()),
        };
        // A message never overtakes the ones that already wait, nor the
        // checks of a goal.
        if self.turn_active || self.checking.is_some() || !queue.messages.is_empty() {
            match self.store.with(|store| store.enqueue(self.id, &text)) {
                Ok(()) => {
                    // The person wrote again: the failed turn is not sent again.
                    self.retry = None;
                    self.accept_message(sink);
                    self.broadcast_queue();
                    // A person wrote: a review of the bot's work gives way.
                    self.daemon.person_wrote(self.bot_id);
                }
                Err(error) => self.refuse_message(sink, error.to_string()),
            }
            return;
        }
        self.accept_message(sink);
        self.start_turn(text, TurnOrigin::User, 0);
    }

    /// Starts a turn with a message that is not in the queue: a person's, or
    /// one the daemon sends on its own. `retries` counts the retries sent
    /// before it, set before delivery, which can end the turn at once.
    fn start_turn(&mut self, text: String, origin: TurnOrigin, retries: usize) {
        self.begin_turn(&text, origin);
        self.running.retries = retries;
        let delivery = self.prepare(&text, origin);
        let note = delivery.as_ref().ok().and_then(Delivery::note);
        let started = self.emit_id(Event::UserText(
            UserMessage::new(text.clone())
                .with_note(note)
                .with_origin(origin),
        ));
        self.give_title(&text);
        self.sync();
        if origin == TurnOrigin::User {
            // The turn shows as working: a review of the bot's work gives way.
            self.daemon.person_wrote(self.bot_id);
        }
        if delivery.is_ok() {
            self.record_before(started);
        }
        self.deliver(delivery, text);
    }

    /// Records the bot's folder before the prompt reaches the agent, tied to
    /// the turn's `UserText`. A review, whose agent writes no file, is not
    /// recorded.
    fn record_before(&mut self, started: Option<i64>) {
        let Some(started) = started.filter(|_| self.review.is_none()) else {
            return;
        };
        let workspace = match self.store.with(|store| store.bot(self.bot_id)) {
            Ok(Some(row)) => row.bot.workspace,
            Ok(None) | Err(_) => return,
        };
        match self.record_folder(&workspace, started, started, CheckpointMoment::BeforeTurn) {
            None => self.running.checkpoint = Some((started, workspace)),
            Some(skipped) => self.emit(skipped),
        }
    }

    /// Records the bot's folder once the end of the turn is stored, tied to
    /// that end, when the turn was recorded before it. The event that tells
    /// why the record failed, to record after the end.
    fn record_after(&mut self, ended: Option<i64>) -> Option<Event> {
        let (Some((started, workspace)), Some(ended)) = (self.running.checkpoint.take(), ended)
        else {
            return None;
        };
        // A daemon that stops does not wait on a record: the next turn's
        // record covers the folder.
        if self.closing.is_some() {
            return None;
        }
        self.record_folder(&workspace, started, ended, CheckpointMoment::AfterTurn)
    }

    /// Records the folder. The event that tells why the record could not
    /// be taken, when it could not.
    fn record_folder(
        &self,
        workspace: &str,
        turn_event_id: i64,
        event_id: i64,
        moment: CheckpointMoment,
    ) -> Option<Event> {
        let at = Moment {
            conversation_id: self.id,
            bot_id: self.bot_id,
            workspace,
            turn_event_id: Some(turn_event_id),
            event_id: Some(event_id),
            moment,
        };
        let recorded = self.daemon.checkpoints().record(&self.store, &at);
        let skip = recorded.err()?;
        eprintln!(
            "[crowbotd] conversation {}: the folder was not recorded: {}",
            self.id, skip.message
        );
        Some(Event::CheckpointSkipped {
            moment,
            cause: skip.cause,
            path: skip.path,
            message: skip.message,
        })
    }

    /// Puts files of the bot's folder back as the record taken before a
    /// turn holds them, while no turn of a bot of that folder runs.
    fn restore(&mut self, event_id: i64, paths: Option<&[String]>, confirm: bool, sink: &Sink) {
        let refuse = |cause, message: String| {
            sink.send(ServerMessage::RestoreRefused {
                conversation_id: self.id,
                event_id,
                cause,
                message,
                conflicts: Vec::new(),
            })
            .ok();
        };
        if self.turn_active || self.checking.is_some() || self.closing.is_some() {
            return refuse(
                RestoreRefusal::TurnRunning,
                "A turn runs in this conversation. Stop it, or wait for its end, then restore."
                    .to_owned(),
            );
        }
        let workspace = match self.store.with(|store| store.bot(self.bot_id)) {
            Ok(Some(row)) => row.bot.workspace,
            Ok(None) => {
                return refuse(
                    RestoreRefusal::Other,
                    format!("bot {} does not exist", self.bot_id),
                );
            }
            Err(error) => {
                return refuse(RestoreRefusal::Other, error.to_string());
            }
        };
        let closed = self.recorder.close();
        self.report_store(closed);
        let request = RestoreRequest {
            conversation_id: self.id,
            bot_id: self.bot_id,
            workspace: &workspace,
            turn_event_id: event_id,
            paths,
            confirm,
        };
        let daemon = self.daemon.clone();
        let store = self.store.clone();
        let id = self.id;
        let key = checkpoints::folder_key(&workspace);
        let mut recorded = None;
        let restored = daemon.checkpoints().restore(
            &store,
            &request,
            || key.as_deref().is_none_or(|key| daemon.folder_busy(key)),
            |event| {
                let appended = store
                    .with(|store| store.append(id, &event))
                    .map_err(|error| error.to_string());
                recorded = Some(event);
                appended
            },
        );
        match restored {
            Ok(restore_event_id) => {
                if let Some(event) = recorded {
                    self.send_event(event);
                }
                sink.send(ServerMessage::RestoreApplied {
                    conversation_id: self.id,
                    event_id,
                    restore_event_id,
                })
                .ok();
            }
            Err(refused) => {
                sink.send(ServerMessage::RestoreRefused {
                    conversation_id: self.id,
                    event_id,
                    cause: refused.cause,
                    message: refused.message,
                    conflicts: refused.conflicts,
                })
                .ok();
            }
        }
    }

    /// Starts a turn of origin `origin` that the daemon sends on its own,
    /// when `Daemon::admit` lets it, holding the admission from the check to
    /// the record of its start. `false` when it did not start.
    fn start_admitted(&mut self, text: String, origin: TurnOrigin, retries: usize) -> bool {
        let daemon = self.daemon.clone();
        let _admission = daemon.admission();
        if !self.admit(origin) {
            return false;
        }
        self.start_turn(text, origin, retries);
        true
    }

    /// Starts the review this conversation holds, which the daemon reserved
    /// for the bot. One that cannot start gives the reservation back.
    fn start_review(&mut self, text: String) {
        let Some(reviewed) = self
            .review
            .as_ref()
            .map(|review| review.reviewed_conversation_id)
        else {
            return;
        };
        if self.turn_active
            || self.closing.is_some()
            || !self.start_admitted(text, TurnOrigin::Review, 0)
        {
            self.daemon
                .review_ended(self.bot_id, self.id, reviewed, ReviewChanges::default());
        }
    }

    /// A turn starts: the daemon's tools may run, with permits of this turn,
    /// and the guards watch it from its first event. A retry that waited is
    /// dropped: another turn took its place.
    fn begin_turn(&mut self, text: &str, origin: TurnOrigin) {
        self.turn_active = true;
        self.turn += 1;
        self.gate.open(self.turn);
        self.retry = None;
        let goal = self.active_goal().map(|row| row.id);
        if let Some(goal_id) = goal {
            // A verdict speaks of the turn that gives it: one a turn gave
            // before this one began, under no goal of its own, is not read.
            let cleared = self
                .store
                .with(|store| store.take_goal_verdict(goal_id).map(|_| ()));
            self.report_store(cleared);
        }
        self.running = RunningTurn {
            origin,
            text: text.to_owned(),
            indexed: self.indexed_skills(),
            run: self.next_run.take(),
            goal,
            ..RunningTurn::default()
        };
    }

    /// Starts a queued run of this conversation's routine, in a new provider
    /// session, when the bot's switch and limits allow it. A run that finds
    /// a turn of the conversation running does not start.
    fn start_run(&mut self, run_id: i64, text: String) {
        // A run of another conversation's routine never starts here.
        let routine_id = self
            .store
            .with(|store| store.run(run_id))
            .ok()
            .flatten()
            .filter(|run| run.conversation_id == self.id)
            .map(|run| run.routine_id);
        let Some(routine_id) = routine_id else {
            return;
        };
        let not_started = |this: &mut Self, outcome: RunOutcome, end: RunEnd| {
            this.daemon.end_run(run_id, routine_id, outcome, &end);
        };
        if self.turn_active || self.closing.is_some() {
            return not_started(
                self,
                RunOutcome::Skipped,
                RunEnd {
                    refusal: None,
                    detail: Some("A turn of the routine's conversation was running.".to_owned()),
                },
            );
        }
        // Each run starts clean: no session, and no memory of earlier runs
        // but what the database gives it.
        self.close_session();
        let forgot = self
            .store
            .with(|store| store.forget_provider_sessions(self.id));
        self.report_store(forgot);
        let daemon = self.daemon.clone();
        let _admission = daemon.admission();
        if let Err(cause) = self.admit_cause(TurnOrigin::Routine) {
            return not_started(
                self,
                RunOutcome::NotStarted,
                RunEnd {
                    refusal: Some(cause),
                    detail: None,
                },
            );
        }
        match self.store.with(|store| store.run_started(run_id)) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => return self.report_store(Err::<(), _>(error)),
        }
        self.next_run = Some(run_id);
        self.start_turn(text, TurnOrigin::Routine, 0);
        self.daemon.publish_routine(routine_id);
    }

    /// The active skills of the bot, which its index lists. A review's
    /// turns are not counted in the figures of skills.
    fn indexed_skills(&self) -> u32 {
        if self.review.is_some() {
            return 0;
        }
        self.store
            .with(|store| store.active_skills(self.bot_id))
            .map_or(0, |skills| u32::try_from(skills.len()).unwrap_or(u32::MAX))
    }

    /// Whether a turn of `origin` may start now (`Daemon::admit`). One that
    /// may not is recorded with its cause; a pause or a limit is also told
    /// here, while a switch that is off is the person's own choice.
    fn admit(&mut self, origin: TurnOrigin) -> bool {
        self.admit_cause(origin).is_ok()
    }

    /// `admit`, with the cause of a refusal.
    fn admit_cause(&mut self, origin: TurnOrigin) -> Result<(), TurnRefusal> {
        let Err(cause) = self.daemon.admit(self.bot_id, origin) else {
            return Ok(());
        };
        self.daemon
            .record_refusal(self.bot_id, Some(self.id), origin, cause, false);
        if cause != TurnRefusal::SwitchOff {
            let closed = self.recorder.close();
            self.report_store(closed);
            self.emit(Event::TurnNotStarted { origin, cause });
        }
        Err(cause)
    }

    /// Sends again the message of a turn that failed before it said
    /// anything, unless a turn runs, the conversation closes, or the daemon
    /// is paused: a paused daemon starts no turn of its own.
    fn send_retry(&mut self) {
        let Some(retry) = self.retry.take() else {
            return;
        };
        if self.turn_active || self.closing.is_some() {
            return;
        }
        // A paused daemon, a switch that is off, or a daily limit reached
        // keeps the failed turn from being sent again.
        if !self.start_admitted(retry.text, TurnOrigin::Retry, retry.retries) {
            self.consider_review();
        }
    }

    /// Stops the running turn for a reason of the daemon's guards, which is
    /// recorded as the turn's end.
    fn guard_stop(&mut self, cause: Interruption) {
        if !self.turn_active || self.stop_due.is_some() || self.running.stop_cause.is_some() {
            return;
        }
        eprintln!(
            "[crowbotd] conversation {}: the turn is stopped ({cause:?})",
            self.id
        );
        let note = match cause {
            Interruption::NoProgress => Some(StopNote::Repeated(
                self.running
                    .progress
                    .repeated()
                    .unwrap_or_default()
                    .to_vec(),
            )),
            Interruption::BudgetExhausted if self.running.origin == TurnOrigin::Budget => {
                Some(StopNote::Summary)
            }
            Interruption::BudgetExhausted => self.tool_call_limit().map(StopNote::Budget),
            Interruption::Inactive => Some(StopNote::Silent(self.inactivity_limit())),
            Interruption::DaemonRestarted | Interruption::AgentUnresponsive => None,
        };
        // A daemon tool called from here on is told why it does not run.
        let refusal = match &note {
            Some(StopNote::Summary) => Some(SUMMARY_REFUSAL.to_owned()),
            Some(StopNote::Budget(limit)) => Some(guard::budget_refusal(*limit)),
            _ => None,
        };
        self.running.stop_cause = Some(cause);
        self.running.stop_note = note;
        // Closed before the stop: a stop that ends the turn at once may start
        // the next one, whose gate this refusal must not close.
        if let Some(refusal) = refusal {
            self.gate.close_with(refusal);
        }
        self.stop(STOP_TIMEOUT);
    }

    /// Whether the turn's guards let a daemon tool call run: a turn that
    /// asks for a summary runs none, and a turn runs none past its bot's
    /// limit. A call refused stops the turn.
    fn admit_tool(&mut self, tool_call_id: Option<&str>) -> Result<(), String> {
        if self.running.origin == TurnOrigin::Budget {
            self.guard_stop(Interruption::BudgetExhausted);
            return Err(SUMMARY_REFUSAL.to_owned());
        }
        let calls = self.running.progress.admit(tool_call_id);
        match self.tool_call_limit() {
            Some(limit) if calls > limit => {
                self.guard_stop(Interruption::BudgetExhausted);
                Err(guard::budget_refusal(limit))
            }
            _ => Ok(()),
        }
    }

    /// What an event of the agent tells the guards: a turn that repeats
    /// itself, or one that asks for more tool calls than its bot allows,
    /// stops.
    fn watch(&mut self, event: &Event) {
        if !self.turn_active {
            return;
        }
        self.running.edits.observe(event);
        let seen = self.running.progress.observe(event);
        if seen.no_progress {
            return self.guard_stop(Interruption::NoProgress);
        }
        // A turn that asks for a summary calls no tool: the text it sent
        // before stays.
        if seen.new_call && self.running.origin == TurnOrigin::Budget {
            return self.guard_stop(Interruption::BudgetExhausted);
        }
        if seen.new_call
            && self
                .tool_call_limit()
                .is_some_and(|limit| self.running.progress.calls() > limit)
        {
            self.guard_stop(Interruption::BudgetExhausted);
        }
    }

    /// The bot's limit of tool calls per turn, read from its record at each
    /// call, so that a lower limit stops a turn that already runs.
    fn tool_call_limit(&self) -> Option<usize> {
        let limit = match self.store.with(|store| store.bot(self.bot_id)) {
            Ok(Some(row)) => row.bot.tool_call_limit,
            Ok(None) | Err(_) => None,
        };
        limit.and_then(|limit| usize::try_from(limit).ok())
    }

    /// Keeps what the agent reports the running turn consumed.
    fn record_usage(&mut self, report: impl FnOnce(&mut Reported)) {
        if !self.turn_active {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let source = (
            session.bot.provider.clone(),
            session.provider_session_id.clone(),
        );
        let usage = self
            .running
            .usage
            .get_or_insert_with(|| (source.0, source.1, Reported::default()));
        report(&mut usage.2);
    }

    /// The turn `turn` runs and no stop is asked: a daemon tool of that turn
    /// may still act.
    fn turn_open(&self, generation: u64, turn: u64) -> bool {
        self.is_current(generation)
            && self.turn_active
            && self.stop_due.is_none()
            && self.turn == turn
    }

    fn deliver(&mut self, delivery: Result<Delivery, TurnFailure>, text: String) {
        match delivery.and_then(|delivery| self.try_deliver(delivery, text)) {
            Ok(()) => {
                if let Some(model) = self
                    .session
                    .as_ref()
                    .map(|session| session.bot.model.clone())
                {
                    self.broadcast(ServerMessage::TurnModel {
                        conversation_id: self.id,
                        model,
                    });
                }
            }
            Err(failure) => self.end_turn(failure.into_event()),
        }
    }

    /// Reads how the next message reaches an agent, and what changed since
    /// that session saw the sections of its system prompt, followed by the
    /// memory the message recalls. Only the words of a person, or of a
    /// routine's prompt a person wrote, recall memory: a message the daemon
    /// writes itself (a goal's, a delegation's, a review's, a budget's)
    /// recalls nothing. Another provider, new instructions, a new model, a
    /// new reasoning level, or a new folder take a new provider session: the
    /// one that runs keeps the old ones.
    fn prepare(&mut self, text: &str, origin: TurnOrigin) -> Result<Delivery, TurnFailure> {
        let recalled = crate::memory::recalls(origin)
            .then(|| crate::memory::recall(&self.store, self.bot_id, text))
            .flatten();
        let mut delivery = self.prepare_session()?;
        // Why the guards stopped the last turn comes first, once.
        let stopped = self.stop_note.take().map(|stop| stop.text());
        let note = match &mut delivery {
            Delivery::Live { note, .. } => note,
            Delivery::Start(plan) => &mut plan.note,
        };
        let parts: Vec<String> = [stopped, note.take(), recalled]
            .into_iter()
            .flatten()
            .collect();
        *note = (!parts.is_empty()).then(|| parts.join("\n\n"));
        Ok(delivery)
    }

    fn prepare_session(&mut self) -> Result<Delivery, TurnFailure> {
        let (conversation, bot) = self
            .store
            .with(|store| {
                Ok::<_, StoreError>((store.conversation(self.id)?, store.bot(self.bot_id)?))
            })
            .map_err(|error| TurnFailure::before_session(error.to_string()))?;
        conversation.ok_or_else(|| {
            TurnFailure::before_session(format!("conversation {} does not exist", self.id))
        })?;
        let bot = bot.ok_or_else(|| {
            TurnFailure::before_session(format!("bot {} does not exist", self.bot_id))
        })?;
        if !Path::new(&bot.bot.workspace).is_dir() {
            self.close_session();
            return Err(TurnFailure::before_session(format!(
                "The folder {} does not exist. Choose another one in the bot's settings.",
                bot.bot.workspace
            )));
        }
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.revision != bot.session_revision)
        {
            self.close_session();
        }
        if let Some(session) = &mut self.session {
            // A context that shrank was compacted: the sections it may have
            // lost come again in this note.
            let renew = std::mem::take(&mut session.compacted);
            let (note, seen) = self.daemon.sections().note(
                self.bot_id,
                &session.audience,
                &session.sections,
                renew,
            );
            return Ok(Delivery::Live { note, seen });
        }
        let provider = bot.bot.provider.clone();
        self.plan_session(bot)
            .map(|plan| Delivery::Start(Box::new(plan)))
            .map_err(|message| TurnFailure::of_provider(&provider, message))
    }

    fn try_deliver(&mut self, delivery: Delivery, text: String) -> Result<(), TurnFailure> {
        let (note, seen) = match delivery {
            Delivery::Start(plan) => {
                let provider = plan.bot.provider.clone();
                return self.start_session(*plan, text, &provider);
            }
            Delivery::Live { note, seen } => (note, seen),
        };
        let Some(session) = &mut self.session else {
            return Err(TurnFailure::before_session(
                "the agent stopped before it received the message",
            ));
        };
        let provider = session.bot.provider.clone();
        // A session started ahead that opened meanwhile is stored now, with
        // the message that makes it one to resume.
        let opened_ahead =
            session.waiting_since.take().is_some() && session.provider_session_id.is_some();
        if opened_ahead {
            self.store_session();
        }
        let Some(session) = &mut self.session else {
            return Err(TurnFailure::before_session(
                "the agent stopped before it received the message",
            ));
        };
        let prompt = SessionCommand::Prompt {
            text,
            handoff: None,
            note: note.clone(),
        };
        match session.commands.send(prompt) {
            Ok(()) => {
                if note.is_some() {
                    // The versions the stored note told, and not the ones of
                    // now: a change since then reaches the next note.
                    session.sections = seen.clone();
                    let saved = self
                        .store
                        .with(|store| store.set_session_sections(self.id, &provider, &seen));
                    self.report_store(saved);
                }
                Ok(())
            }
            Err(mpsc::error::SendError(SessionCommand::Prompt { text, .. })) => {
                // The agent ended meanwhile: a new session runs the message,
                // with what it needs to read first.
                self.close_session();
                let failed = || {
                    TurnFailure::of_provider(
                        &provider,
                        "the agent stopped before it received the message",
                    )
                };
                let bot = self
                    .store
                    .with(|store| store.bot(self.bot_id))
                    .ok()
                    .flatten()
                    .ok_or_else(failed)?;
                let plan = self
                    .plan_session(bot)
                    .map_err(|message| TurnFailure::of_provider(&provider, message))?;
                self.start_session(plan, text, &provider)
            }
            Err(_) => Err(TurnFailure::of_provider(
                &provider,
                "the agent stopped before it received the message",
            )),
        }
    }

    /// Reads the provider session that runs the next message: the one the
    /// provider holds for this conversation when it was started with the
    /// settings the bot has now, and a new one otherwise. A resumed session
    /// gets in a note what changed in the sections since it last saw them; a
    /// new one gets them in its system prompt.
    fn plan_session(&mut self, bot: BotRow) -> Result<Plan, String> {
        let revision = bot.session_revision;
        let bot = bot.bot;
        let provider = bot.provider.clone();
        let fingerprint = session_fingerprint(&bot);
        let (held, last) = self
            .store
            .with(|store| {
                Ok::<_, StoreError>((
                    store.provider_session(self.id, &provider)?,
                    store.last_provider_session(self.id)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        let resumed = held.filter(|session| session.fingerprint == fingerprint);
        let moved_from = last
            .map(|session| session.provider)
            .filter(|last| *last != provider);
        let clock = StartClock::begin(&provider, self.id, resumed.is_some());
        // The skills the session is given are on disk, checked by hash,
        // before the agent starts; one that cannot be written is left out of
        // its index, and the conversation says why.
        for (name, message) in self.daemon.skills().project(self.bot_id) {
            self.emit(Event::SkillUnavailable { name, message });
        }
        clock.enter(Phase::Plan);
        self.generation += 1;
        let generation = self.generation;
        let tools = self.open_tools(generation, &provider);
        let audience = Audience {
            kind: self.session_kind(),
            tools: tools.is_some(),
        };
        let snapshot = self.daemon.sections().snapshot(self.bot_id, &audience);
        let system_prompt = Sections::system_prompt(&bot.instructions, &snapshot);
        let held_sections = resumed.as_ref().map(|session| session.sections.clone());
        let (note, sections) = match &resumed {
            Some(session) => {
                self.daemon
                    .sections()
                    .note(self.bot_id, &audience, &session.sections, false)
            }
            None => (None, snapshot.versions),
        };
        Ok(Plan {
            revision,
            bot,
            resumed,
            moved_from,
            system_prompt,
            sections,
            audience,
            note,
            generation,
            tools,
            clock,
            held_sections,
        })
    }

    /// Starts the provider session that runs the message. When another
    /// provider ran the conversation last, the message comes after what the
    /// session has not seen of it.
    fn start_session(
        &mut self,
        plan: Plan,
        text: String,
        provider: &str,
    ) -> Result<(), TurnFailure> {
        let clock = plan.clock.clone();
        let session = self.launch(plan, Some(text)).map_err(|message| {
            clock.fail();
            TurnFailure::of_provider(provider, message)
        })?;
        self.session = Some(session);
        Ok(())
    }

    /// Starts the agent of a session. With no text, the session opens and
    /// waits for its first message (`warm`): the note of the plan is left
    /// for that message, which computes it again from the sections the
    /// provider session saw.
    fn launch(&mut self, plan: Plan, text: Option<String>) -> Result<Session, String> {
        let Plan {
            revision,
            bot,
            resumed,
            moved_from,
            system_prompt,
            sections,
            audience,
            note,
            generation,
            tools: session_tools,
            clock,
            held_sections,
        } = plan;
        let warm = text.is_none();
        let sections = match held_sections {
            Some(held) if warm => held,
            _ => sections,
        };
        self.recorder.save().map_err(|error| error.to_string())?;
        // What the conversation said before the message the session gets
        // first: the message is stored already, unless the session opens
        // ahead of it.
        let history_end = self
            .store
            .with(|store| store.history_end(self.id, !warm))
            .map_err(|error| error.to_string())?;
        let handoff = match &moved_from {
            Some(from) => {
                let seen = resumed.as_ref().map_or(0, |session| session.last_event_id);
                let events = self
                    .store
                    .with(|store| {
                        store.handoff_events(self.id, seen, history_end, HANDOFF_CHARACTERS)
                    })
                    .map_err(|error| error.to_string())?;
                handoff::build(&events, &self.daemon.provider_name(from))
            }
            None => None,
        };
        let mut first: Vec<SessionCommand> = text
            .map(|text| SessionCommand::Prompt {
                text,
                handoff,
                note,
            })
            .into_iter()
            .collect();
        // A session the agent refuses to resume is replaced by a new one,
        // which reads the whole conversation: read only then.
        let resume = resumed.map(|session| {
            let store = self.store.clone();
            let id = self.id;
            let handoff: LostSessionHandoff = Box::new(move || {
                let events = store.with(|store| {
                    store.handoff_events(id, 0, history_end, HANDOFF_CHARACTERS)
                });
                match events {
                    Ok(events) => handoff::after_lost_session(&events),
                    Err(error) => {
                        eprintln!(
                            "[crowbotd] conversation {id}: the handoff of a lost session could not be read: {error}"
                        );
                        None
                    }
                }
            });
            (session.session_id, handoff)
        });
        let settings = bot.clone();

        let mcp = session_tools.as_ref().and_then(SessionTools::command);
        let dynamic = session_tools.as_ref().and_then(SessionTools::direct);
        let tools = self.daemon.tools().clone();
        let (commands, mut command_receiver) = mpsc::unbounded_channel();
        let (events, mut event_receiver) = mpsc::unbounded_channel();
        let inputs = self.inputs.clone();
        let daemon = self.daemon.clone();
        let failed = clock.clone();
        let task = tokio::spawn(async move {
            let forwarding = inputs.clone();
            let forward = async move {
                while let Some(event) = event_receiver.recv().await {
                    if forwarding.send(Input::Agent { generation, event }).is_err() {
                        break;
                    }
                }
            };
            let session = async move {
                // A runtime that is not installed downloads here: the turn
                // waits for it, and a stop ends the wait.
                let mut sent = Vec::new();
                let host = tokio::select! {
                    host = daemon.session_host(&settings.provider, &clock) => host?,
                    () = stopped(&mut command_receiver, &mut sent) => {
                        events
                            .send(AgentEvent::Event(Event::TurnEnded(TurnEnd::Cancelled)))
                            .ok();
                        return Ok(());
                    }
                };
                let config = SessionConfig {
                    cwd: PathBuf::from(settings.workspace),
                    resume,
                    system_prompt,
                    mcp,
                    tools,
                    dynamic,
                    model: settings.model,
                    effort: settings.effort,
                    clock: clock.clone(),
                };
                first.append(&mut sent);
                provider::run_session(host, config, first, command_receiver, events).await
            };
            let (result, ()) = tokio::join!(session, forward);
            if result.is_err() {
                failed.fail();
            }
            inputs
                .send(Input::SessionClosed { generation, result })
                .ok();
        });
        Ok(Session {
            generation,
            revision,
            bot,
            moved_from,
            commands,
            task: task.abort_handle(),
            sections,
            audience,
            _tools: session_tools,
            provider_session_id: None,
            context_used: None,
            compacted: false,
            waiting_since: warm.then(Instant::now),
        })
    }

    /// Starts the provider session of a conversation a client opened, ahead
    /// of its first message, so that the message finds its agent running
    /// (EP-011 of the parity PRD). Only a person's conversation, with no
    /// session and no turn, of a bot whose provider is signed in and whose
    /// program needs no download, and that ran last on the same provider:
    /// the handoff of a provider change goes with the message. A start that
    /// fails says nothing: the message starts the session again, as when
    /// none was started.
    fn warm(&mut self) {
        if self.session.is_some()
            || self.turn_active
            || self.checking.is_some()
            || self.closing.is_some()
            || self.finished
            || self.session_kind() != SessionKind::Conversation
        {
            return;
        }
        let Ok((Some(bot), last)) = self.store.with(|store| {
            Ok::<_, StoreError>((
                store.bot(self.bot_id)?,
                store.last_provider_session(self.id)?,
            ))
        }) else {
            return;
        };
        if last.is_some_and(|last| last.provider != bot.bot.provider)
            || !Path::new(&bot.bot.workspace).is_dir()
            || !self.daemon.starts_at_once(&bot.bot.provider)
        {
            return;
        }
        let Ok(plan) = self.plan_session(bot) else {
            return;
        };
        let clock = plan.clock.clone();
        match self.launch(plan, None) {
            Ok(session) => self.session = Some(session),
            Err(_) => clock.fail(),
        }
    }

    /// What the conversation's sessions are for, which sets their tools.
    fn session_kind(&self) -> SessionKind {
        if self.review.is_some() {
            SessionKind::Review
        } else if self.routine.is_some() {
            SessionKind::Routine
        } else if self.delegated {
            SessionKind::Delegated
        } else {
            SessionKind::Conversation
        }
    }

    /// How the session reaches the daemon's tools: answered in the daemon
    /// for a provider whose host calls them as its own requests (Codex,
    /// EP-004 of the provider hosts PRD), else through the endpoint of a
    /// bridge. A session whose endpoint cannot be made runs without them.
    fn open_tools(&self, generation: u64, provider: &str) -> Option<SessionTools> {
        let (signals, mut received) = mpsc::unbounded_channel();
        let inputs = self.inputs.clone();
        tokio::spawn(async move {
            while let Some(signal) = received.recv().await {
                if inputs.send(Input::Tool { generation, signal }).is_err() {
                    break;
                }
            }
        });
        let context = ToolContext {
            bot_id: self.bot_id,
            conversation_id: self.id,
            kind: self.session_kind(),
            outputs: Outputs::default(),
            uses: self.uses.clone(),
        };
        if self.daemon.speaks_app_server(provider) {
            return Some(SessionTools::Direct(DirectTools::open(
                self.daemon.tools().clone(),
                context,
                self.gate.clone(),
                signals,
            )));
        }
        match SessionEndpoint::open(
            self.daemon.tools().clone(),
            context,
            self.gate.clone(),
            signals,
        ) {
            Ok(endpoint) => Some(SessionTools::Bridge(endpoint)),
            Err(error) => {
                eprintln!(
                    "[crowbotd] conversation {}: the session runs without the daemon's tools: {error}",
                    self.id
                );
                None
            }
        }
    }

    /// A call to a daemon tool: a refusal is recorded, an `External` tool
    /// asks as any other request does, and a change to the bot's state is
    /// applied. Each is answered as cancelled unless the turn its permit was
    /// given in still runs with no stop asked: the check and the write happen
    /// here, in one step of the conversation's loop and one transaction.
    fn tool_signal(&mut self, generation: u64, signal: ToolSignal) {
        match signal {
            ToolSignal::Refused { tool, message } => {
                if self.is_current(generation) {
                    self.emit(Event::ToolRefused { tool, message });
                }
            }
            ToolSignal::Admit {
                turn,
                tool_call_id,
                reply,
            } => {
                let admitted = if self.turn_open(generation, turn) {
                    self.admit_tool(tool_call_id.as_deref())
                } else {
                    Err(
                        "No turn of this conversation runs, or it is being stopped, so the tool did not run."
                            .to_owned(),
                    )
                };
                reply.send(admitted).ok();
            }
            ToolSignal::Approval {
                turn,
                tool_call_id,
                title,
                target,
                cut,
                person,
                reply,
            } => {
                if !self.turn_open(generation, turn) {
                    reply.send(ApprovalAnswer::Cancel).ok();
                    return;
                }
                let tool_call_id = tool_call_id.unwrap_or_else(|| self.new_approval_id());
                let request = Request {
                    target,
                    cut,
                    command: false,
                    folder: None,
                    person,
                    edits: None,
                };
                self.ask_approval(tool_call_id, Some(title), request, reply);
            }
            ToolSignal::Apply { mutation, reply } => {
                if !self.turn_open(generation, mutation.turn()) {
                    reply
                        .send(Err(
                            "The turn was stopped before this change was applied, so nothing was changed."
                                .to_owned(),
                        ))
                        .ok();
                    return;
                }
                // Text still in memory reaches the database first, so that
                // the change's event keeps its place in the conversation.
                let closed = self.recorder.close();
                self.report_store(closed);
                match self
                    .store
                    .with(|store| store.apply_mutation(self.id, mutation))
                {
                    Ok(applied) => {
                        if let Some(event) = applied.event {
                            let memory = match &event {
                                Event::MemoryChanged { changes, .. } => Some(changes.clone()),
                                // A proposal waits on the memory page.
                                Event::MemoryChangeProposed { .. } => Some(Vec::new()),
                                _ => None,
                            };
                            let skills = matches!(event, Event::SkillChanged { .. });
                            let routines = matches!(event, Event::RoutineChanged { .. });
                            let delegated = match &event {
                                Event::DelegationStarted {
                                    child_conversation_id,
                                    ..
                                } => Some(*child_conversation_id),
                                _ => None,
                            };
                            self.broadcast(ServerMessage::ConversationEvent {
                                conversation_id: self.id,
                                event,
                                at_ms: at_ms(),
                            });
                            if let Some(changes) = memory {
                                self.daemon.publish_memory(self.bot_id, &changes);
                            }
                            if skills {
                                self.daemon.skills_changed(self.bot_id);
                            }
                            if routines {
                                self.daemon.routines_changed(self.bot_id);
                            }
                            if let Some(child) = delegated {
                                self.daemon.delegation_started(self.bot_id, child);
                            }
                        }
                        reply.send(Ok(applied.output)).ok();
                    }
                    Err(StoreError::Refused(message)) => {
                        reply.send(Err(message)).ok();
                    }
                    Err(error) => {
                        reply
                            .send(Err(format!(
                                "The change could not be stored, so nothing was changed: {error}"
                            )))
                            .ok();
                        self.report_store(Err::<(), _>(error));
                    }
                }
            }
        }
    }

    /// Closes the provider session at once: the agent's host is asked to
    /// close it, and goes on for its other sessions. Events it already sent
    /// are ignored, and the next message starts a session that resumes the
    /// provider's own.
    fn close_session(&mut self) {
        if let Some(session) = self.session.take() {
            session.task.abort();
        }
    }

    /// Stores the provider session that runs, for the next start to resume
    /// it, with the sections it has seen.
    fn store_session(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let Some(provider_session_id) = session.provider_session_id.clone() else {
            return;
        };
        let provider = session.bot.provider.clone();
        let fingerprint = session_fingerprint(&session.bot);
        let sections = session.sections.clone();
        let saved = self.recorder.save().and_then(|()| {
            self.store.with(|store| {
                store.set_provider_session(
                    self.id,
                    &provider,
                    &provider_session_id,
                    &fingerprint,
                )?;
                store.set_session_sections(self.id, &provider, &sections)
            })
        });
        self.report_store(saved);
    }

    fn handle_agent(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Started {
                provider_session_id,
            } => {
                let Some(session) = self.session.as_mut() else {
                    return;
                };
                session.provider_session_id = Some(provider_session_id);
                let provider = session.bot.provider.clone();
                if let Some(from) = session.moved_from.take() {
                    self.emit(Event::ProviderChanged {
                        from,
                        to: provider.clone(),
                    });
                }
                // A session started ahead waits for its message to be stored.
                if self
                    .session
                    .as_ref()
                    .is_some_and(|session| session.waiting_since.is_none())
                {
                    self.store_session();
                }
            }
            AgentEvent::Offer(offer) => {
                if let Some(session) = &self.session {
                    self.daemon.record_offer(&session.bot.provider, offer);
                }
            }
            AgentEvent::ModelUnavailable { model } => {
                let Some(session) = self.session.as_mut() else {
                    return;
                };
                // The session runs on the provider's default model, and so
                // does the bot from now on.
                session.bot.model = None;
                let provider = session.bot.provider.clone();
                self.emit(Event::ModelUnavailable {
                    model: model.clone(),
                    provider: Some(provider),
                });
                let cleared = self
                    .store
                    .with(|store| store.clear_bot_model(self.bot_id, &model));
                self.report_store(cleared);
                self.daemon.publish_bot(self.bot_id);
                self.broadcast(ServerMessage::TurnModel {
                    conversation_id: self.id,
                    model: None,
                });
            }
            AgentEvent::Usage { used, size, cost } => {
                if let Some(session) = self.session.as_mut() {
                    if session.context_used.is_some_and(|last| used < last) {
                        session.compacted = true;
                    }
                    session.context_used = Some(used);
                }
                self.record_usage(|reported| {
                    reported.context = Some((used, size));
                    // Claude sends the cost on the last update of a turn only.
                    if cost.is_some() {
                        reported.session_cost = cost;
                    }
                });
            }
            AgentEvent::TurnTokens {
                input,
                output,
                total,
            } => self.record_usage(|reported| {
                reported.tokens = Some(Tokens {
                    input,
                    output,
                    total,
                });
            }),
            AgentEvent::Event(event) => {
                if event.ends_turn() {
                    // A turn ends once: an end that arrives after the turn was
                    // already closed is dropped.
                    if self.turn_active {
                        self.end_turn(event);
                    }
                } else {
                    self.emit(event.clone());
                    self.watch(&event);
                }
            }
            AgentEvent::ApprovalNeeded {
                tool_call_id,
                title,
                request,
                reply,
            } => self.ask_approval(tool_call_id, title, request, reply),
            AgentEvent::ApprovalRefused {
                tool_call_id,
                title,
            } => self.emit(Event::ApprovalResolved {
                id: None,
                tool_call_id,
                title,
                decision: ApprovalDecision::Declined,
                reason: Some(ApprovalReason::NoAllowOnce),
            }),
            AgentEvent::DaemonToolRequested {
                tool_call_id,
                title,
                reply,
            } => {
                let id = self.new_approval_id();
                if self.summary_turn() {
                    return self.decline(
                        Some(id),
                        tool_call_id,
                        title,
                        reply,
                        ApprovalReason::SummaryTurn,
                    );
                }
                // The daemon allows its own tool only within a turn that is
                // not being stopped: the tool's gate would refuse it anyway.
                if !self.turn_active || self.stop_due.is_some() {
                    reply.send(ApprovalAnswer::Cancel).ok();
                    self.emit(Event::ApprovalClosed {
                        id,
                        tool_call_id,
                        title,
                        reason: ApprovalClosure::Cancelled,
                    });
                    return;
                }
                self.allow(
                    Some(id),
                    tool_call_id,
                    title,
                    reply,
                    Some(ApprovalReason::DaemonTool),
                );
            }
        }
    }

    /// A turn of origin `Budget` runs: it asks for a summary, with no tool.
    fn summary_turn(&self) -> bool {
        self.turn_active && self.running.origin == TurnOrigin::Budget
    }

    /// A request that the floors, the bot's rules, or its level answer, or
    /// that waits for a person. A stop that is under way cancels it.
    fn ask_approval(
        &mut self,
        tool_call_id: String,
        title: Option<String>,
        request: Request,
        reply: oneshot::Sender<ApprovalAnswer>,
    ) {
        let id = self.new_approval_id();
        if self.summary_turn() {
            // A turn that asks for a summary runs no tool, whether its start
            // stopped the turn already or not.
            return self.decline(
                Some(id),
                tool_call_id,
                title,
                reply,
                ApprovalReason::SummaryTurn,
            );
        }
        if self.review.is_some() && self.stop_due.is_none() {
            // A review may use the daemon's tools only, which it asks for
            // apart (`DaemonToolRequested`).
            return self.decline(
                Some(id),
                tool_call_id,
                title,
                reply,
                ApprovalReason::ReviewSession,
            );
        }
        if self.stop_due.is_some() {
            reply.send(ApprovalAnswer::Cancel).ok();
            self.emit(Event::ApprovalClosed {
                id,
                tool_call_id,
                title,
                reason: ApprovalClosure::Cancelled,
            });
            return;
        }
        let standing = self.standing();
        match approval::answer(&request, standing.as_ref(), self.daemon.floors()) {
            Answer::Allow(reason) => {
                self.allow(Some(id), tool_call_id, title, reply, Some(reason));
            }
            Answer::Decline(reason) => self.decline(Some(id), tool_call_id, title, reply, reason),
            Answer::Wait => {
                let command =
                    approval::rule_command(&request, standing.as_ref(), self.daemon.floors());
                let event = Event::ApprovalRequested {
                    id: id.clone(),
                    tool_call_id: tool_call_id.clone(),
                    title: title.clone(),
                    target: request.target.clone(),
                    folder: standing.map(|standing| standing.folder.display().to_string()),
                    cut: request.cut,
                    command,
                };
                self.approvals.push(PendingApproval {
                    id,
                    tool_call_id,
                    title,
                    request,
                    reply,
                });
                self.emit(event);
                self.sync();
            }
        }
    }

    fn new_approval_id(&mut self) -> String {
        self.next_approval += 1;
        format!("approval-{}", self.next_approval)
    }

    fn resolve_approval(&mut self, approval_id: &str, decision: ApprovalDecision, sink: &Sink) {
        let conversation_id = self.id;
        let refuse = |message: &str| {
            sink.send(ServerMessage::ApprovalNotResolved {
                conversation_id,
                approval_id: approval_id.to_owned(),
                message: message.to_owned(),
            })
            .ok();
        };
        let Some(index) = self
            .approvals
            .iter()
            .position(|approval| approval.id == approval_id)
        else {
            return refuse("This approval is no longer waiting for an answer.");
        };
        if self.approvals[index].request.cut && decision == ApprovalDecision::Allowed {
            return refuse("This request is too long to show in full, so it can only be declined.");
        }
        let approval = self.approvals.remove(index);
        let answered = match decision {
            ApprovalDecision::Allowed => {
                // The rules are read again: one added while the request
                // waited refuses it, whatever the person answered.
                let standing = self.standing();
                match approval::refusal(&approval.request, standing.as_ref(), self.daemon.floors())
                {
                    Some(reason) => {
                        let open = !approval.reply.is_closed();
                        self.decline(
                            Some(approval.id),
                            approval.tool_call_id,
                            approval.title,
                            approval.reply,
                            reason,
                        );
                        open
                    }
                    None => self.allow(
                        Some(approval.id),
                        approval.tool_call_id,
                        approval.title,
                        approval.reply,
                        None,
                    ),
                }
            }
            ApprovalDecision::Declined => {
                let sent = approval.reply.send(ApprovalAnswer::Decline).is_ok();
                if sent {
                    self.emit(Event::ApprovalResolved {
                        id: Some(approval.id),
                        tool_call_id: approval.tool_call_id,
                        title: approval.title,
                        decision,
                        reason: None,
                    });
                }
                sent
            }
        };
        if !answered {
            self.sync();
            return refuse("The agent stopped waiting for this approval.");
        }
        // The time a person took to answer is not the agent's silence.
        self.running.last_activity = Instant::now();
        self.sync();
    }

    /// Records every waiting approval as cancelled, and returns the channels
    /// that carry the answer to the agent.
    fn close_approvals(&mut self) -> Vec<oneshot::Sender<ApprovalAnswer>> {
        let mut replies = Vec::new();
        for approval in std::mem::take(&mut self.approvals) {
            replies.push(approval.reply);
            self.emit(Event::ApprovalClosed {
                id: approval.id,
                tool_call_id: approval.tool_call_id,
                title: approval.title,
                reason: ApprovalClosure::Cancelled,
            });
        }
        replies
    }

    /// Stops the running turn. An agent that has not ended it after
    /// `patience` is closed, and the turn is recorded as interrupted.
    fn stop(&mut self, patience: Duration) {
        self.stop_checks();
        if !self.turn_active {
            return;
        }
        // From here no daemon tool starts, and no change of one is applied.
        self.gate.close();
        if let Some(due) = self.stop_due {
            // A shorter patience, the one of a daemon that stops, wins.
            self.stop_due = Some(due.min(Instant::now() + patience));
            return;
        }
        let approvals = self.close_approvals();
        self.sync();
        let asked = self.session.as_ref().is_some_and(|session| {
            session
                .commands
                .send(SessionCommand::Cancel { approvals })
                .is_ok()
        });
        if asked {
            self.stop_due = Some(Instant::now() + patience);
        } else {
            self.close_session();
            self.end_turn(Event::TurnInterrupted {
                cause: Interruption::AgentUnresponsive,
            });
        }
    }

    fn session_closed(&mut self, generation: u64, result: Result<(), SessionFailure>) {
        if !self.is_current(generation) {
            return;
        }
        let provider = self.session.take().map(|session| session.bot.provider);
        if self.turn_active {
            let failure = match result {
                Err(failure) => TurnFailure {
                    message: failure.message,
                    cause: failure.cause,
                    provider,
                },
                Ok(()) => TurnFailure {
                    message: "the agent stopped before the turn ended".to_owned(),
                    cause: None,
                    provider,
                },
            };
            self.end_turn(failure.into_event());
        }
    }

    /// Records the end of the running turn, then starts the next queued message
    /// or pauses the queue, and tells the daemon where the bot stands.
    fn end_turn(&mut self, end: Event) {
        self.finish_turn(end);
        self.sync();
        self.finish_closing();
        self.consider_review();
    }

    /// Once no turn of the bot runs or waits here, not even a failed one
    /// about to be sent again, its work may be due for a review.
    fn consider_review(&self) {
        if self.review.is_none()
            && !self.turn_active
            && self.checking.is_none()
            && self.retry.is_none()
            && self.closing.is_none()
        {
            self.daemon.consider_review(self.bot_id, self.id);
        }
    }

    fn finish_turn(&mut self, end: Event) {
        for reply in self.close_approvals() {
            reply.send(ApprovalAnswer::Cancel).ok();
        }
        // A turn the daemon's guards stopped ends for their reason, whatever
        // the agent answered to the stop, and a turn whose approval could
        // not be stored fails for that.
        let end = match (
            self.running.not_recorded.take(),
            self.running.stop_cause.take(),
        ) {
            (Some(error), _) => Event::TurnFailed {
                message: format!(
                    "The daemon could not store an answer to an approval, so it declined the request: {error}"
                ),
                cause: None,
                provider: self
                    .session
                    .as_ref()
                    .map(|session| session.bot.provider.clone()),
            },
            (None, Some(cause)) => Event::TurnInterrupted { cause },
            (None, None) => end,
        };
        // The guards' stop is told in the note of the next message: only a
        // turn that ends for their reason holds one.
        if matches!(end, Event::TurnInterrupted { .. })
            && let Some(note) = self.running.stop_note.take()
        {
            self.stop_note = Some(note);
        }
        let completed = matches!(end, Event::TurnEnded(_));
        // A stop was asked: an agent that completed the turn before the
        // cancel reached it still ends a turn a person stopped.
        let stop_asked = self.stop_due.is_some();
        let retry = self.retry_after(&end);
        let summary_due = matches!(
            end,
            Event::TurnInterrupted {
                cause: Interruption::BudgetExhausted
            }
        ) && self.running.origin != TurnOrigin::Budget
            // A review ends where its budget ends: the next one reads on.
            && self.review.is_none();
        let ended = end_kind(&end);
        if let Some((provider, session_id, reported)) = self.running.usage.take() {
            let closed = self.recorder.close();
            self.report_store(closed);
            let stored = self.store.with(|store| {
                store.record_usage(self.id, &provider, session_id.as_deref(), &reported)
            });
            self.report_store(stored);
        }
        let uses = self.uses.take(self.turn);
        if self.review.is_none() {
            let indexed = self.running.indexed;
            let figured = self
                .store
                .with(|store| store.record_skill_turn(self.id, indexed, ended, &uses));
            self.report_store(figured);
        }
        let last_end = end.clone();
        // The folder is recorded once the end is stored, and before a client
        // hears of the end: what a client does at the end of a turn finds
        // the turn's work done.
        let recorded = self.record(&end);
        let ended = recorded.as_ref().ok().copied().flatten();
        self.report_store(recorded);
        let skipped = self.record_after(ended);
        self.send_event(end);
        if let Some(skipped) = skipped {
            self.emit(skipped);
        }
        if !self.followers.is_empty() {
            // A client has the end of the conversation on screen: the turn
            // that just ended is read before the bot's state is told.
            let marked = self.store.with(|store| store.mark_read(self.id));
            self.report_store(marked);
        }
        self.turn_active = false;
        self.gate.close();
        self.stop_due = None;
        let closed = self.recorder.close();
        self.report_store(closed);
        // The session that ran the turn knows the conversation up to here.
        if let Some(provider) = self
            .session
            .as_ref()
            .map(|session| session.bot.provider.clone())
        {
            let known = self
                .store
                .with(|store| store.touch_provider_session(self.id, &provider));
            self.report_store(known);
        }

        let send_now = std::mem::take(&mut self.next_after_stop);
        if let Some(reviewed) = self
            .review
            .as_ref()
            .map(|review| review.reviewed_conversation_id)
        {
            // A review is read in the conversation it reviewed, which tells
            // what it changed: its own end leaves the bot unread for nothing.
            let marked = self.store.with(|store| store.mark_read(self.id));
            self.report_store(marked);
            match self.store.with(|store| store.review_changes(self.id)) {
                Ok(changes) => {
                    self.daemon
                        .review_ended(self.bot_id, self.id, reviewed, changes);
                }
                Err(error) => {
                    self.daemon.review_ended(
                        self.bot_id,
                        self.id,
                        reviewed,
                        ReviewChanges::default(),
                    );
                    self.report_store(Err::<(), _>(error));
                }
            }
        }
        if let Some(run) = self.running.run.take() {
            self.end_run(run, &last_end);
        }
        if self.delegation_turn() {
            self.end_delegation(&last_end);
        }
        if self.closing.is_some() {
            return;
        }
        // A turn of a goal is read for its goal: the checks that run now
        // hold the queue until they end. Another turn may be reminded to
        // verify its edits.
        match self.running.goal.take() {
            Some(goal_id) => {
                if self.end_goal_turn(goal_id, &last_end, stop_asked) {
                    return;
                }
            }
            None if !stop_asked && matches!(last_end, Event::TurnEnded(TurnEnd::Completed)) => {
                self.remind();
            }
            None => {}
        }
        // A turn that used its tool calls asks, once, for a summary of the
        // work done, ahead of the queue, when the person allowed it.
        if summary_due {
            self.start_admitted(BUDGET_SUMMARY.to_owned(), TurnOrigin::Budget, 0);
        }
        if let Some(wait) = retry {
            self.retry = Some(Retry {
                text: std::mem::take(&mut self.running.text),
                retries: self.running.retries + 1,
                due: Instant::now() + guard::scaled(wait),
            });
        }
        let queue = match self.queue() {
            Ok(queue) => queue,
            Err(error) => return self.report_store(Err::<(), _>(error)),
        };
        if queue.messages.is_empty() {
            return;
        }
        if send_now || (completed && !queue.paused) {
            self.start_next_queued();
        } else if !queue.paused {
            let paused = self
                .store
                .with(|store| store.set_queue_paused(self.id, true));
            self.report_store(paused);
            self.broadcast_queue();
        }
    }

    /// The wait before the turn that ends with `end` is sent again: a turn
    /// that failed for no cause the agent named, before it said anything or
    /// started a tool call, while retries are left. A sign-in or a usage
    /// limit does not pass with a wait, and a failure before any provider
    /// ran (a missing folder) would fail the same way.
    fn retry_after(&self, end: &Event) -> Option<std::time::Duration> {
        let Event::TurnFailed {
            cause: None | Some(FailureCause::Other),
            provider: Some(_),
            ..
        } = end
        else {
            return None;
        };
        // A review is not sent again: the next one reads the same work. A
        // run of a routine has its own retries, by the clock of routines.
        // A delegated task returns how it ended: the conversation that
        // delegated decides what follows.
        // A turn of a goal pauses it: a person decides what follows.
        if self.running.said
            || self.review.is_some()
            || self.running.run.is_some()
            || self.delegation_turn()
            || self.running.origin == TurnOrigin::Goal
        {
            return None;
        }
        RETRY_DELAYS.get(self.running.retries).copied()
    }

    /// The turn of a run of this conversation's routine ended: the run
    /// records how. A run that said it had nothing to tell leaves the
    /// conversation read; a sign-in that is needed pauses the routine; a
    /// usage limit is told once while it repeats; and a run that failed
    /// before its agent sent anything is tried again after each of
    /// `RUN_RETRY_DELAYS`, and no further (US-034).
    fn end_run(&mut self, run_id: i64, end: &Event) {
        let now = crate::clock::now_ms();
        let outcome = match end {
            Event::TurnEnded(TurnEnd::Cancelled) => RunOutcome::Stopped,
            Event::TurnEnded(_) => RunOutcome::Completed,
            Event::TurnInterrupted { .. } => RunOutcome::Interrupted,
            _ => RunOutcome::Failed,
        };
        let read = self.store.with(|store| {
            store.end_run(run_id, outcome, &RunEnd::default(), now)?;
            let Some(run) = store.run(run_id)? else {
                return Ok(None);
            };
            Ok::<_, StoreError>(store.routine(run.routine_id)?.map(|row| (run, row.routine)))
        });
        let (run, routine) = match read {
            Ok(Some(found)) => found,
            Ok(None) => return,
            Err(error) => return self.report_store(Err::<(), _>(error)),
        };
        let mut read_it = false;
        let heard = self.running.heard;
        let changed = self.store.with(|store| match end {
            Event::TurnEnded(_) if outcome == RunOutcome::Completed => {
                read_it = run.silent;
                store.routine_succeeded(routine.id)
            }
            Event::TurnFailed {
                cause: Some(FailureCause::SignInRequired),
                ..
            } => store
                .set_routine_state(routine.id, RoutineState::Paused, routine.next_ms)
                .map(|_| ()),
            Event::TurnFailed {
                cause: Some(FailureCause::UsageLimit),
                message,
                ..
            } => {
                // A limit that names its wait holds the routine until it
                // resets (US-031); one that names none changes nothing.
                if let Some(until) = crate::routines::hold_until(message, now) {
                    store.set_hold(routine.id, Some(until))?;
                }
                let incident = match &routine.incident {
                    Some(incident) if incident.cause == FailureCause::UsageLimit => {
                        // Told when it began: a repeat asks for no one,
                        // and leaves unread what a person has not read.
                        read_it = !store.unread_before_last_turn(self.id)?;
                        RoutineIncident {
                            runs: incident.runs + 1,
                            ..incident.clone()
                        }
                    }
                    _ => RoutineIncident {
                        cause: FailureCause::UsageLimit,
                        since_ms: now,
                        runs: 1,
                    },
                };
                store.set_incident(routine.id, Some(&incident))
            }
            Event::TurnFailed {
                cause: None | Some(FailureCause::Other),
                ..
            } if !heard => match RUN_RETRY_DELAYS.get(run.attempt as usize) {
                Some(wait) => {
                    let wait = i64::try_from(wait.as_millis()).unwrap_or(i64::MAX);
                    store.set_retry(routine.id, now.saturating_add(wait), run.attempt + 1)
                }
                None => Ok(()),
            },
            _ => Ok(()),
        });
        self.report_store(changed);
        if matches!(
            end,
            Event::TurnFailed {
                cause: Some(FailureCause::SignInRequired),
                ..
            }
        ) {
            self.emit(Event::RoutinePaused {
                routine_id: routine.id,
                cause: RoutinePause::SignInRequired,
            });
        }
        if read_it {
            let marked = self.store.with(|store| store.mark_read(self.id));
            self.report_store(marked);
        }
        self.daemon.publish_routine(routine.id);
        self.daemon.wake_routines();
    }

    fn start_next_queued(&mut self) {
        if self.turn_active || self.checking.is_some() {
            return;
        }
        let Some(next) = self
            .queue()
            .ok()
            .and_then(|queue| queue.messages.into_iter().next())
        else {
            return;
        };
        // A message the daemon queued starts a turn of its own origin, which
        // needs the bot's switch and room under its limits, held from the
        // check to the record of its start.
        let daemon = self.daemon.clone();
        let _admission = (next.origin != TurnOrigin::User).then(|| daemon.admission());
        if next.origin != TurnOrigin::User
            && let Err(cause) = self.admit_cause(next.origin)
        {
            return self.queued_not_started(next.origin, cause);
        }
        let delivery = self.prepare(&next.text, next.origin);
        let note = delivery.as_ref().ok().and_then(Delivery::note);
        match self
            .store
            .with(|store| store.start_queued(self.id, note.clone()))
        {
            Ok(Some((text, started, origin))) => {
                self.begin_turn(&text, origin);
                self.broadcast(ServerMessage::ConversationEvent {
                    conversation_id: self.id,
                    event: Event::UserText(
                        UserMessage::new(text.clone())
                            .with_note(note)
                            .with_origin(origin),
                    ),
                    at_ms: at_ms(),
                });
                self.broadcast_queue();
                self.give_title(&text);
                self.sync();
                if origin == TurnOrigin::User {
                    // A person's turn works: a review of the bot's work gives way.
                    self.daemon.person_wrote(self.bot_id);
                }
                if delivery.is_ok() {
                    self.record_before(Some(started));
                }
                self.deliver(delivery, text);
            }
            Ok(None) => {}
            Err(error) => self.report_store(Err::<(), _>(error)),
        }
    }

    /// A message the daemon queued did not start: the queue pauses, so that
    /// a person decides, and a delegated goal returns that end.
    fn queued_not_started(&mut self, origin: TurnOrigin, cause: TurnRefusal) {
        // A goal's message that cannot start pauses the goal, whose
        // messages leave the queue: the person's own may still run.
        if origin == TurnOrigin::Goal {
            return self.goal_not_started();
        }
        let paused = self
            .store
            .with(|store| store.set_queue_paused(self.id, true));
        self.report_store(paused);
        self.broadcast_queue();
        if self.delegated && origin == TurnOrigin::Delegation {
            self.daemon
                .return_delegation(self.id, &Outcome::NotStarted(cause));
        }
    }

    /// A message the daemon wrote arrived in the queue. It starts when no
    /// turn runs or waits to be sent again, and the queue is not paused;
    /// after a person stopped the conversation with what it delegated, the
    /// queue pauses for them instead.
    fn queue_arrived(&mut self) {
        if self.held {
            return self.hold_queue();
        }
        let queue = match self.queue() {
            Ok(queue) => queue,
            Err(error) => return self.report_store(Err::<(), _>(error)),
        };
        self.broadcast_queue();
        if !queue.paused && self.retry.is_none() && self.closing.is_none() {
            self.start_next_queued();
        }
    }

    /// Pauses a queue that holds messages, for a person to resume.
    fn hold_queue(&mut self) {
        let held = self.store.with(|store| {
            if store.queue(self.id)?.messages.is_empty() {
                return Ok(false);
            }
            store.set_queue_paused(self.id, true)?;
            Ok(true)
        });
        match held {
            Ok(true) => self.broadcast_queue(),
            Ok(false) => {}
            Err(error) => self.report_store(Err::<(), _>(error)),
        }
    }

    /// The turn that runs, or that ran last, is this delegated
    /// conversation's work on its goal.
    fn delegation_turn(&self) -> bool {
        self.delegated && self.running.origin == TurnOrigin::Delegation
    }

    /// The turn of a delegated goal ended: the delegation returns how, or,
    /// when its value does not fit the schema of the call, the child is told
    /// why once and may give another (US-039).
    fn end_delegation(&mut self, end: &Event) {
        let row = match self.store.with(|store| store.delegation(self.id)) {
            Ok(Some(row)) if row.running => row,
            Ok(_) => return,
            Err(error) => return self.report_store(Err::<(), _>(error)),
        };
        // A turn this conversation's close ended is no stop a person asked
        // for: a daemon told to stop tells its parent of a restart, and a
        // bot or a history being removed tells it once its delegations are
        // read (`Daemon::return_removed`).
        if self.closing.is_some() {
            if !self.daemon.stopping() {
                return;
            }
            return self.daemon.return_delegation(
                self.id,
                &Outcome::Interrupted(Interruption::DaemonRestarted),
            );
        }
        let outcome = match end {
            Event::TurnEnded(TurnEnd::Cancelled) => Outcome::Stopped,
            Event::TurnEnded(_) => match self.delegated_value(&row) {
                Some(outcome) => outcome,
                None => return,
            },
            Event::TurnFailed { message, cause, .. } => Outcome::Failed {
                message: message.clone(),
                cause: *cause,
            },
            Event::TurnInterrupted { cause } => Outcome::Interrupted(*cause),
            _ => Outcome::Stopped,
        };
        self.daemon.return_delegation(self.id, &outcome);
    }

    /// What a delegated turn that completed gives back: its value, checked
    /// against the schema, or its last message. `None` when the child was
    /// told its value does not fit, and works on another.
    fn delegated_value(&mut self, row: &DelegationRow) -> Option<Outcome> {
        let Some(value) = row.value.clone() else {
            let mut reply = self
                .store
                .with(|store| store.turn_reply(self.id))
                .unwrap_or_default();
            if reply.chars().count() > REPLY_CHARACTERS {
                reply = reply.chars().take(REPLY_CHARACTERS).collect();
                reply.push_str("\n[Cut: the message was longer.]");
            }
            return Some(Outcome::Unstructured(reply));
        };
        let Some(schema) = row.schema.as_deref() else {
            return Some(Outcome::Value(value));
        };
        // The schema was read when the call was made: one this daemon can no
        // longer read fails the value rather than pass it.
        let schema = match serde_json::from_str(schema)
            .map_err(|error| error.to_string())
            .and_then(Schema::parse)
        {
            Ok(schema) => schema,
            Err(error) => {
                return Some(Outcome::Invalid {
                    value,
                    errors: vec![format!("Crow Bot can no longer read the schema: {error}")],
                });
            }
        };
        let errors = match serde_json::from_str(&value) {
            Ok(parsed) => schema.errors(&parsed),
            Err(error) => vec![format!("`/`: the value is not JSON: {error}.")],
        };
        if errors.is_empty() {
            return Some(Outcome::Value(value));
        }
        if row.corrections < CORRECTIONS && self.closing.is_none() && !self.held {
            let counted = self.store.with(|store| store.count_correction(self.id));
            self.report_store(counted);
            let text = delegation::correction_text(&errors, &schema);
            if self.start_admitted(text, TurnOrigin::Delegation, 0) {
                return None;
            }
        }
        Some(Outcome::Invalid { value, errors })
    }

    /// The goal of this conversation, when it is active.
    fn active_goal(&mut self) -> Option<GoalRow> {
        match self.store.with(|store| store.goal(self.id)) {
            Ok(row) => row.filter(|row| row.goal.state == GoalState::Active),
            Err(error) => {
                self.report_store(Err::<(), _>(error));
                None
            }
        }
    }

    /// Tells the clients of this conversation where its goal stands.
    fn broadcast_goal(&mut self) {
        match self.store.with(|store| store.goal(self.id)) {
            Ok(row) => self.broadcast(ServerMessage::GoalChanged {
                conversation_id: self.id,
                goal: row.map(|row| row.goal),
            }),
            Err(error) => self.report_store(Err::<(), _>(error)),
        }
    }

    fn refuse_goal(&self, sink: &Sink, message: impl Into<String>) {
        sink.send(ServerMessage::GoalRefused {
            conversation_id: self.id,
            message: message.into(),
        })
        .ok();
    }

    /// Why a person may not set or resume a goal here, when they may not:
    /// a review, a routine's conversation, and a delegated one each have
    /// their own work, and every turn that continues a goal needs the daily
    /// limit of turns.
    fn goal_refusal(&mut self) -> Option<String> {
        if self.closing.is_some() {
            return Some("This bot is being deleted.".to_owned());
        }
        if self.review.is_some() {
            return Some(
                "A review takes no goal. Set it in another conversation of the bot.".to_owned(),
            );
        }
        if self.routine.is_some() {
            return Some("A routine's conversation runs its routine. Set the goal in another conversation of the bot.".to_owned());
        }
        if self.delegated {
            return Some("A delegated conversation works on the task it was given, and returns it. Set the goal in another conversation of the bot.".to_owned());
        }
        match self.store.with(|store| store.harness_settings(self.bot_id)) {
            Ok(settings) if settings.daily_turn_limit.is_none() => Some(
                "Set how many turns Crow Bot may start on its own each day before you set a goal: each turn that continues it is one.".to_owned(),
            ),
            Ok(_) => None,
            Err(error) => Some(error.to_string()),
        }
    }

    /// Sets the goal a person gave, in place of the one this conversation
    /// had, turns the bot's `goal` switch on, and queues the message that
    /// starts the work on it.
    fn set_goal(&mut self, text: &str, checks: &[String], sink: &Sink) {
        if let Some(refused) = self.goal_refusal() {
            return self.refuse_goal(sink, refused);
        }
        let (text, checks) = match goals::read_draft(text, checks) {
            Ok(read) => read,
            Err(message) => return self.refuse_goal(sink, message),
        };
        // The checks of the goal this one replaces end, with nothing read.
        self.drop_checks();
        let bot_id = self.bot_id;
        let switched = match self
            .store
            .with(|store| store.set_goal(self.id, bot_id, &text, &checks))
        {
            Ok(switched) => switched,
            Err(error) => return self.refuse_goal(sink, error.to_string()),
        };
        self.held = false;
        let closed = self.recorder.close();
        self.report_store(closed);
        self.emit(Event::GoalSet {
            text: text.clone(),
            checks: checks.clone(),
        });
        self.broadcast_goal();
        if switched {
            self.daemon.publish_harness_settings(self.bot_id);
        }
        self.queue_goal_message(&goals::opening_text(&text, &checks, false));
        self.after_checks();
    }

    /// Makes the paused goal active again, with its count of turns at zero,
    /// and queues the message that starts the work on it again.
    fn resume_goal(&mut self, sink: &Sink) {
        if let Some(refused) = self.goal_refusal() {
            return self.refuse_goal(sink, refused);
        }
        let bot_id = self.bot_id;
        let resumed = self.store.with(|store| {
            if !store.resume_goal(self.id)? {
                return Ok(None);
            }
            let switched = store.turn_goal_switch_on(bot_id)?;
            Ok::<_, StoreError>(store.goal(self.id)?.map(|row| (row, switched)))
        });
        let (row, switched) = match resumed {
            Ok(Some(resumed)) => resumed,
            Ok(None) => return self.refuse_goal(sink, "This conversation has no paused goal."),
            Err(error) => return self.refuse_goal(sink, error.to_string()),
        };
        self.held = false;
        let closed = self.recorder.close();
        self.report_store(closed);
        self.emit(Event::GoalResumed);
        self.broadcast_goal();
        if switched {
            self.daemon.publish_harness_settings(self.bot_id);
        }
        self.queue_goal_message(&goals::opening_text(&row.goal.text, &row.goal.checks, true));
        self.after_checks();
    }

    /// Takes the goal away, with its checks and what the daemon queued for
    /// it. A turn that runs ends as any other.
    fn clear_goal(&mut self, sink: &Sink) {
        let turns = match self.store.with(|store| store.goal(self.id)) {
            Ok(Some(row)) => row.goal.turns,
            Ok(None) => return self.refuse_goal(sink, "This conversation has no goal."),
            Err(error) => return self.refuse_goal(sink, error.to_string()),
        };
        let checked = self.drop_checks();
        match self.store.with(|store| store.delete_goal(self.id)) {
            Ok(_) => {}
            Err(error) => return self.refuse_goal(sink, error.to_string()),
        }
        let closed = self.recorder.close();
        self.report_store(closed);
        self.emit(Event::GoalEnded {
            end: GoalEnd::Cleared,
            turns,
        });
        self.broadcast_goal();
        self.broadcast_queue();
        if checked {
            self.after_checks();
        }
    }

    /// Queues a message of the goal, last.
    fn queue_goal_message(&mut self, text: &str) {
        let queued = self
            .store
            .with(|store| store.enqueue_from(self.id, text, TurnOrigin::Goal, None));
        self.report_store(queued);
        self.broadcast_queue();
    }

    /// The turn that began under the goal `goal_id` ended. A turn that did
    /// not complete pauses the goal; one that completed with `not_met`
    /// continues it with no check run; any other starts its checks, or,
    /// with none, lets the bot's verdict decide. `true` while checks run:
    /// they hold the queue.
    fn end_goal_turn(&mut self, goal_id: i64, end: &Event, stop_asked: bool) -> bool {
        let Some(row) = self.active_goal().filter(|row| row.id == goal_id) else {
            return false;
        };
        let turns = match self.store.with(|store| store.count_goal_turn(goal_id)) {
            Ok(turns) => turns,
            Err(error) => {
                self.report_store(Err::<(), _>(error));
                row.goal.turns.saturating_add(1)
            }
        };
        let paused = match end {
            Event::TurnEnded(TurnEnd::Cancelled) => Some(GoalPause::Stopped),
            Event::TurnEnded(TurnEnd::Completed) if stop_asked => Some(GoalPause::Stopped),
            Event::TurnEnded(TurnEnd::Completed) => None,
            Event::TurnInterrupted { .. } => Some(GoalPause::TurnInterrupted),
            _ => Some(GoalPause::TurnFailed),
        };
        if let Some(cause) = paused {
            self.pause_goal(goal_id, cause, turns);
            return false;
        }
        // The verdict speaks of this turn only, so it is taken now; a store
        // that cannot give it reads as no verdict.
        let verdict = match self.store.with(|store| store.take_goal_verdict(goal_id)) {
            Ok(verdict) => verdict,
            Err(error) => {
                self.report_store(Err::<(), _>(error));
                None
            }
        };
        let GoalRow { goal, .. } = row;
        // The bot says work is left: its checks would tell what it knows,
        // at the price of their approvals.
        let not_met = matches!(verdict, Some(Verdict::NotMet(_)));
        if not_met || goal.checks.is_empty() {
            let skipped = !goal.checks.is_empty();
            self.decide_goal(goal_id, &goal.text, verdict, skipped, turns);
            return false;
        }
        self.checking = Some(Checking {
            goal_id,
            text: goal.text,
            checks: goal.checks,
            next: 0,
            turns,
            verdict,
            run: 0,
            _cancel: None,
        });
        self.sync();
        self.next_check();
        self.checking.is_some()
    }

    /// Every check passed, the goal has none, or the bot said it is not
    /// met (`skipped` when its checks did not run then): the bot's verdict
    /// for the turn decides.
    fn decide_goal(
        &mut self,
        goal_id: i64,
        text: &str,
        verdict: Option<Verdict>,
        skipped: bool,
        turns: u32,
    ) {
        match verdict {
            Some(Verdict::Met) => {
                let met = self
                    .store
                    .with(|store| store.set_goal_state(goal_id, GoalState::Met));
                self.report_store(met);
                self.emit(Event::GoalEnded {
                    end: GoalEnd::Met,
                    turns,
                });
                self.broadcast_goal();
                self.broadcast_queue();
            }
            Some(Verdict::NotMet(reason)) => {
                self.continue_goal(
                    goal_id,
                    turns,
                    &goals::not_met_text(text, &reason, skipped, turns),
                );
            }
            None => self.pause_goal(goal_id, GoalPause::NoVerdict, turns),
        }
    }

    /// Queues the message that continues the goal, unless it worked
    /// through its turns: it pauses then.
    fn continue_goal(&mut self, goal_id: i64, turns: u32, text: &str) {
        if turns >= GOAL_TURN_LIMIT {
            return self.pause_goal(goal_id, GoalPause::TurnLimit, turns);
        }
        self.queue_goal_message(text);
    }

    fn pause_goal(&mut self, goal_id: i64, cause: GoalPause, turns: u32) {
        self.pause_goal_at(goal_id, cause, turns, None);
    }

    /// Pauses the goal, naming the check that caused it when one did.
    fn pause_goal_at(&mut self, goal_id: i64, cause: GoalPause, turns: u32, check: Option<String>) {
        let paused = self
            .store
            .with(|store| store.set_goal_state(goal_id, GoalState::Paused));
        self.report_store(paused);
        self.emit(Event::GoalPaused {
            cause,
            turns,
            check,
        });
        self.broadcast_goal();
        self.broadcast_queue();
    }

    /// Asks to run the next check of the goal in the bot's folder, as an
    /// approval request of this conversation; once every check passed, the
    /// bot's verdict decides.
    fn next_check(&mut self) {
        let Some(checking) = &self.checking else {
            return;
        };
        let Some(command) = checking.checks.get(checking.next).cloned() else {
            let Some(done) = self.checking.take() else {
                return;
            };
            self.sync();
            self.decide_goal(done.goal_id, &done.text, done.verdict, false, done.turns);
            return self.after_checks();
        };
        let workspace = match self.store.with(|store| store.bot(self.bot_id)) {
            Ok(Some(row)) => PathBuf::from(row.bot.workspace),
            Ok(None) | Err(_) => return self.drop_checks_quietly(),
        };
        self.check_runs += 1;
        let run = self.check_runs;
        let (reply, answer) = oneshot::channel();
        let (cancel, cancelled) = oneshot::channel();
        if let Some(checking) = &mut self.checking {
            checking.run = run;
            checking._cancel = Some(cancel);
        }
        let inputs = self.inputs.clone();
        let folder = workspace.clone();
        let shown = command.clone();
        tokio::spawn(async move {
            let result = match answer.await {
                Ok(ApprovalAnswer::Allow) => {
                    match goals::run_check(&shown, &folder, cancelled).await {
                        Some(end) => CheckResult::Ended(end),
                        None => CheckResult::Cancelled,
                    }
                }
                Ok(ApprovalAnswer::Decline) => CheckResult::Declined,
                Ok(ApprovalAnswer::Cancel) | Err(_) => CheckResult::Cancelled,
            };
            inputs.send(Input::Check { run, result }).ok();
        });
        let request = Request {
            target: Some(command.clone()),
            cut: false,
            command: true,
            folder: Some(workspace),
            person: false,
            edits: None,
        };
        self.ask_approval(
            format!("goal-check-{run}"),
            Some(format!("Check of the goal: {command}")),
            request,
            reply,
        );
    }

    /// A check ended: one that passed leads to the next, one that failed
    /// continues the goal with its output, or pauses it when that check
    /// failed `GOAL_CHECK_FAILURES` times in a row before, and one that was
    /// declined pauses the goal.
    fn check_ended(&mut self, run: u64, result: CheckResult) {
        let Some(checking) = self
            .checking
            .as_mut()
            .filter(|checking| checking.run == run)
        else {
            return;
        };
        let (goal_id, index) = (checking.goal_id, checking.next);
        let command = checking.checks.get(index).cloned().unwrap_or_default();
        let end = match result {
            CheckResult::Ended(end) => end,
            CheckResult::Declined => {
                let Some(done) = self.checking.take() else {
                    return;
                };
                self.sync();
                self.emit(Event::GoalChecked {
                    command,
                    outcome: GoalCheckOutcome::Declined,
                    exit_code: None,
                });
                self.pause_goal(done.goal_id, GoalPause::CheckDeclined, done.turns);
                return self.after_checks();
            }
            // A stop takes the checks first, so a cancel of the check that
            // runs comes from nowhere else: the goal pauses rather than
            // hold the queue.
            CheckResult::Cancelled => {
                let Some(done) = self.checking.take() else {
                    return;
                };
                self.sync();
                self.pause_goal(done.goal_id, GoalPause::Stopped, done.turns);
                return self.after_checks();
            }
        };
        let (outcome, exit_code) = match &end {
            CheckEnd::Passed { .. } => (GoalCheckOutcome::Passed, Some(0)),
            CheckEnd::Failed { exit_code, .. } => (GoalCheckOutcome::Failed, *exit_code),
            CheckEnd::TimedOut { .. } => (GoalCheckOutcome::TimedOut, None),
            CheckEnd::NotRun { .. } => (GoalCheckOutcome::NotRun, None),
        };
        self.emit(Event::GoalChecked {
            command: command.clone(),
            outcome,
            exit_code,
        });
        let passed = outcome == GoalCheckOutcome::Passed;
        let failures = match self
            .store
            .with(|store| store.record_check(goal_id, index, passed))
        {
            Ok(failures) => failures,
            Err(error) => {
                self.report_store(Err::<(), _>(error));
                u32::from(!passed)
            }
        };
        if passed {
            if let Some(checking) = &mut self.checking {
                checking.next += 1;
                checking._cancel = None;
            }
            return self.next_check();
        }
        let Some(done) = self.checking.take() else {
            return;
        };
        self.sync();
        // What the bot said of a turn whose check failed is not read: it
        // goes with `done`.
        if failures > GOAL_CHECK_FAILURES {
            self.pause_goal_at(
                done.goal_id,
                GoalPause::CheckFailing,
                done.turns,
                Some(command),
            );
        } else {
            self.continue_goal(
                done.goal_id,
                done.turns,
                &goals::failed_check_text(&done.text, &command, &end, done.turns, failures),
            );
        }
        self.after_checks();
    }

    /// Ends the checks that run, with their waiting request, and reads
    /// nothing of them. `true` when checks ran.
    fn drop_checks(&mut self) -> bool {
        if self.checking.take().is_none() {
            return false;
        }
        for reply in self.close_approvals() {
            reply.send(ApprovalAnswer::Cancel).ok();
        }
        self.sync();
        true
    }

    /// The checks cannot go on (the bot is gone): they end, and so does the
    /// wait they held.
    fn drop_checks_quietly(&mut self) {
        if self.drop_checks() {
            self.after_checks();
        }
    }

    /// A person stopped the conversation while the goal's checks ran: they
    /// end, the goal pauses, and the queue waits for the person. A daemon
    /// that stops pauses every goal when it starts again.
    fn stop_checks(&mut self) {
        if self.end_checks() {
            self.hold_queue();
            self.consider_review();
        }
    }

    /// Ends the checks that run, and pauses their goal as stopped by a
    /// person. `true` when checks ran and the bot is not being deleted.
    fn end_checks(&mut self) -> bool {
        let Some((goal_id, turns)) = self
            .checking
            .as_ref()
            .map(|checking| (checking.goal_id, checking.turns))
        else {
            return false;
        };
        self.drop_checks();
        if self.closing.is_some() {
            return false;
        }
        self.pause_goal(goal_id, GoalPause::Stopped, turns);
        true
    }

    /// The checks ended, or a goal's message was queued with no turn
    /// running: the queue starts its next message, unless it is paused.
    fn after_checks(&mut self) {
        if self.closing.is_some() || self.turn_active || self.checking.is_some() {
            return;
        }
        if self.held {
            self.hold_queue();
            return;
        }
        match self.queue() {
            Ok(queue) if !queue.messages.is_empty() && !queue.paused && self.retry.is_none() => {
                self.start_next_queued();
            }
            Ok(_) => {}
            Err(error) => self.report_store(Err::<(), _>(error)),
        }
        self.consider_review();
    }

    /// The goal's message at the head of the queue cannot start: the goal
    /// pauses, its messages leave the queue, and what a person queued
    /// after them starts.
    fn goal_not_started(&mut self) {
        match self.active_goal() {
            Some(row) => self.pause_goal(row.id, GoalPause::NotStarted, row.goal.turns),
            None => {
                let dropped = self.store.with(|store| store.drop_goal_messages(self.id));
                self.report_store(dropped);
                self.broadcast_queue();
            }
        }
        match self.queue() {
            Ok(queue) if !queue.messages.is_empty() && !queue.paused => self.start_next_queued(),
            Ok(_) => {}
            Err(error) => self.report_store(Err::<(), _>(error)),
        }
    }

    /// A person's turn that completed after it edited a file other than
    /// prose, and ran no command after its last edit, is reminded once to
    /// verify its work, when the bot's settings ask for it and its `goal`
    /// switch is on (US-042). The reminder's own turn, of origin `Goal`, is
    /// never reminded.
    fn remind(&mut self) {
        if !matches!(self.running.origin, TurnOrigin::User | TurnOrigin::Retry)
            || self.review.is_some()
            || !self.running.edits.unverified()
        {
            return;
        }
        let settings = match self.store.with(|store| store.harness_settings(self.bot_id)) {
            Ok(settings) => settings,
            Err(error) => return self.report_store(Err::<(), _>(error)),
        };
        if !settings.verification_reminder || !settings.switches.goal {
            return;
        }
        // A goal under way sends its own messages.
        if self.active_goal().is_some() {
            return;
        }
        self.queue_goal_message(&goals::reminder_text());
    }

    fn edit_queued(&mut self, queue_id: i64, text: &str, sink: &Sink) {
        if text.trim().is_empty() {
            return report(sink, "A message needs some text.");
        }
        let edited = self
            .store
            .with(|store| store.edit_queued(self.id, queue_id, text));
        self.queue_changed(edited, sink);
    }

    fn delete_queued(&mut self, queue_id: i64, sink: &Sink) {
        let deleted = self
            .store
            .with(|store| store.delete_queued(self.id, queue_id));
        self.queue_changed(deleted, sink);
    }

    fn send_queued_now(&mut self, queue_id: i64, sink: &Sink) {
        self.held = false;
        let moved = self.store.with(|store| {
            let moved = store.move_queued_first(self.id, queue_id)?;
            if moved {
                store.set_queue_paused(self.id, false)?;
            }
            Ok(moved)
        });
        if !self.queue_changed(moved, sink) {
            return;
        }
        if self.turn_active {
            self.next_after_stop = true;
            self.stop(STOP_TIMEOUT);
        } else {
            // A message sent now does not wait for the checks of a goal:
            // they end, and the goal pauses as if the person stopped them.
            self.end_checks();
            self.start_next_queued();
        }
    }

    fn resume_queue(&mut self, sink: &Sink) {
        self.held = false;
        match self
            .store
            .with(|store| store.set_queue_paused(self.id, false))
        {
            Ok(()) => {
                self.broadcast_queue();
                self.start_next_queued();
            }
            Err(error) => report(sink, error.to_string()),
        }
    }

    /// Tells every client about a queue change, or tells the one that asked why
    /// nothing changed.
    fn queue_changed(&mut self, changed: Result<bool, StoreError>, sink: &Sink) -> bool {
        match changed {
            Ok(true) => {
                self.broadcast_queue();
                true
            }
            Ok(false) => {
                report(sink, "This message is no longer in the queue.");
                false
            }
            Err(error) => {
                report(sink, error.to_string());
                false
            }
        }
    }

    fn queue(&self) -> Result<QueueState, StoreError> {
        self.store.with(|store| store.queue(self.id))
    }

    fn broadcast_queue(&mut self) {
        match self.queue() {
            Ok(queue) => self.broadcast(ServerMessage::QueueChanged {
                conversation_id: self.id,
                queue,
            }),
            Err(error) => self.report_store(Err::<(), _>(error)),
        }
    }

    fn emit(&mut self, event: Event) {
        self.emit_id(event);
    }

    /// `emit`, with the id of the stored event; `None` for text, which may
    /// wait in memory, and for an event that could not be stored.
    fn emit_id(&mut self, event: Event) -> Option<i64> {
        let recorded = self.record(&event);
        let id = recorded.as_ref().ok().copied().flatten();
        self.report_store(recorded);
        self.send_event(event);
        id
    }

    /// Writes an event to the database. Text may wait in memory; any other
    /// event is committed when this returns, and its id is returned.
    fn record(&mut self, event: &Event) -> Result<Option<i64>, StoreError> {
        // A turn that answered, ran a tool, or asked to run one is not sent
        // again: a retry could run twice what a person already allowed.
        if matches!(
            event,
            Event::MessageText(_)
                | Event::ToolCallStarted { .. }
                | Event::ApprovalRequested { .. }
                | Event::ApprovalResolved { .. }
        ) {
            self.running.said = true;
        }
        if self.turn_active
            && matches!(
                event,
                Event::MessageText(_)
                    | Event::ThoughtText(_)
                    | Event::ToolCallStarted { .. }
                    | Event::ToolCallUpdated { .. }
                    | Event::ApprovalRequested { .. }
            )
        {
            self.running.heard = true;
        }
        self.recorder.record_id(event.clone())
    }

    fn send_event(&mut self, event: Event) {
        self.broadcast(ServerMessage::ConversationEvent {
            conversation_id: self.id,
            event,
            at_ms: at_ms(),
        });
    }

    fn report_store<T>(&mut self, result: Result<T, StoreError>) {
        if let Err(error) = result {
            self.broadcast(ServerMessage::Error {
                message: error.to_string(),
            });
        }
    }

    fn broadcast(&mut self, message: ServerMessage) {
        let attached = self.subscribers.len();
        self.subscribers
            .retain(|subscriber| subscriber.sink.send(message.clone()).is_ok());
        if self.subscribers.len() < attached {
            // A client that is gone no longer follows the conversation.
            let subscribers = &self.subscribers;
            self.followers.retain(|connection| {
                subscribers
                    .iter()
                    .any(|subscriber| subscriber.connection == *connection)
            });
        }
    }
}

/// How a turn ended, for the figures of the skills it loaded.
fn end_kind(end: &Event) -> TurnEndKind {
    match end {
        Event::TurnEnded(TurnEnd::Completed) => TurnEndKind::Completed,
        Event::TurnEnded(TurnEnd::Cancelled) => TurnEndKind::Stopped,
        Event::TurnInterrupted { .. } => TurnEndKind::Interrupted,
        _ => TurnEndKind::Failed,
    }
}

fn report(sink: &Sink, message: impl Into<String>) {
    sink.send(ServerMessage::Error {
        message: message.into(),
    })
    .ok();
}

fn at_ms() -> i64 {
    i64::try_from(now_ms()).unwrap_or(i64::MAX)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}
