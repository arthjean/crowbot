//! One agent process per provider and generation, a host, which holds every
//! session of that provider (EP-002 of `tasks/prd-crow-bot-provider-hosts.md`).
//!
//! A host starts when a session needs it, from the program and the files its
//! profile names, and runs `initialize` once; every later session of the
//! provider opens inside it. What the agent reads only at its start (its
//! program, arguments, environment, the files the profile writes, the
//! sign-in it was started with) is its generation: a session that needs
//! another generation starts a new host, and the old one drains, ending once
//! its last session closes. A host with no session ends `HOST_IDLE_LIMIT`
//! after its last one closed. Each session's updates and requests reach it
//! by the session id the agent names; one the host does not hold is dropped
//! (a request is cancelled).

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    InitializeRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SessionCapabilities, SessionConfigOption, SessionNotification,
    SessionUpdate,
};
use agent_client_protocol::{Agent, Client};
use crowbot_protocol::{Cost, Event, FailureCause};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{oneshot, watch};

use super::{
    AgentEvent, AgentProfile, ApprovalAnswer, CommandFolder, Launch, Printed, SessionFailure,
    accept_sign_in, allow_once_outcome, approval_request, client_info, daemon_tool,
    decline_outcome, failure, translate,
};
use crate::provider::codex::app_server::{self, AccountWatch};
use crate::provider::start_clock::{Phase, StartClock};
use crate::tools::Registry;

/// What a host's agent reads only at its start: two sessions share a host
/// only when they agree on all of it.
pub fn generation(provider: &str, profile: &AgentProfile, launch: &Launch, signed_in: bool) -> u64 {
    let mut hasher = DefaultHasher::new();
    provider.hash(&mut hasher);
    launch.program.hash(&mut hasher);
    launch.args.hash(&mut hasher);
    launch.env.hash(&mut hasher);
    profile.files.hash(&mut hasher);
    profile.removed.hash(&mut hasher);
    profile.folders.hash(&mut hasher);
    profile.session_auth.hash(&mut hasher);
    signed_in.hash(&mut hasher);
    hasher.finish()
}

/// What a host starts from.
pub struct HostStart {
    pub profile: AgentProfile,
    pub launch: Launch,
    pub signed_in: bool,
    pub protocol: HostProtocol,
}

/// The protocol the daemon speaks to a host's agent.
pub enum HostProtocol {
    /// The Agent Client Protocol: Claude, Grok, and a custom agent.
    Acp,
    /// Codex's own `app-server` protocol (`provider/codex/app_server.rs`),
    /// with what the host tells the daemon of the provider's account.
    AppServer(AccountWatch),
}

/// The running agent of a host, as its sessions reach it.
#[derive(Clone)]
pub enum HostAgent {
    Acp(Arc<Live>),
    AppServer(Arc<app_server::Live>),
}

/// The running agent of a host, shared by its sessions.
pub struct Live {
    pub(super) connection: ConnectionTo<Agent>,
    pub(super) capabilities: SessionCapabilities,
    pub(super) profile: AgentProfile,
    pub(super) routes: Routes,
    /// The config options a new session starts with, read once with
    /// `session/options` when the agent offers it.
    pub(super) options: tokio::sync::Mutex<Option<Vec<SessionConfigOption>>>,
    /// Turns true once the agent connection ended, however it ended: a
    /// clean end of the agent's output, or an agent that exited with an
    /// error, which the connection reports as terminated.
    ended: watch::Receiver<bool>,
}

impl Live {
    /// Returns once the host's agent connection ended.
    pub(super) async fn ended(&self) {
        let mut ended = self.ended.clone();
        // A sender that is gone ended the connection too.
        ended.wait_for(|ended| *ended).await.ok();
    }
}

pub(super) type Routes = Arc<Mutex<HashMap<String, Arc<Route>>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the updates and the requests of one session go.
pub(super) struct Route {
    pub(super) events: UnboundedSender<AgentEvent>,
    pub(super) tools: Arc<Registry>,
    pub(super) printed: Option<Mutex<Printed>>,
    /// The tool calls that name a daemon tool, by their id: ChatGPT's
    /// permission request names only the id (`docs/harness-providers.md`).
    pub(super) daemon_calls: Mutex<HashMap<String, String>>,
    /// The mode in which the agent asks first, and where a report that the
    /// session left it goes.
    pub(super) guarded_mode: Option<&'static str>,
    pub(super) left_mode: UnboundedSender<String>,
    pub(super) clock: StartClock,
    pub(super) command_folder: CommandFolder,
}

impl Route {
    /// The daemon tool a call names, when the daemon serves it: a name that
    /// merely starts like one, from a server whose name starts like the
    /// daemon's, is another server's tool and asks like any other.
    fn served(
        &self,
        raw_input: Option<&serde_json::Value>,
        meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Option<String> {
        daemon_tool(raw_input, meta).filter(|name| self.tools.get(name).is_some())
    }

    fn update(&self, notification: SessionNotification) {
        if let SessionUpdate::CurrentModeUpdate(update) = &notification.update
            && self
                .guarded_mode
                .is_some_and(|mode| update.current_mode_id.0.as_ref() != mode)
        {
            self.left_mode
                .send(update.current_mode_id.0.to_string())
                .ok();
        }
        let named = match &notification.update {
            SessionUpdate::ToolCall(call) => Some((
                call.tool_call_id.0.to_string(),
                self.served(call.raw_input.as_ref(), call.meta.as_ref()),
            )),
            SessionUpdate::ToolCallUpdate(update) => Some((
                update.tool_call_id.0.to_string(),
                self.served(update.fields.raw_input.as_ref(), update.meta.as_ref()),
            )),
            _ => None,
        };
        let mut tool = None;
        if let Some((id, Some(name))) = named {
            lock(&self.daemon_calls).insert(id, name.clone());
            tool = Some(name);
        }
        if let SessionUpdate::UsageUpdate(usage) = &notification.update {
            self.events
                .send(AgentEvent::Usage {
                    used: usage.used,
                    size: usage.size,
                    cost: usage.cost.as_ref().map(|cost| Cost {
                        amount: cost.amount,
                        currency: cost.currency.clone(),
                    }),
                })
                .ok();
        }
        let shown = self
            .printed
            .as_ref()
            .and_then(|printed| lock(printed).read(&notification.update));
        if let Some(mut event) = translate(notification.update) {
            self.clock.agent_event();
            if let (Event::ToolCallStarted { effect, .. }, Some(tool)) = (&mut event, &tool) {
                *effect = self.tools.effect(tool);
            }
            if let (Event::ToolCallUpdated { output, .. }, Some(shown)) = (&mut event, shown) {
                *output = Some(shown);
            }
            self.events.send(AgentEvent::Event(event)).ok();
        }
    }

    /// Hands a permission request to the conversation, and the answer back
    /// to the agent once it comes.
    fn permission(
        &self,
        request: &RequestPermissionRequest,
    ) -> Result<oneshot::Receiver<ApprovalAnswer>, RequestPermissionOutcome> {
        self.clock.agent_event();
        let tool_call_id = request.tool_call.tool_call_id.0.to_string();
        let title = request.tool_call.fields.title.clone();
        if allow_once_outcome(request).is_none() {
            self.events
                .send(AgentEvent::ApprovalRefused {
                    tool_call_id,
                    title,
                })
                .ok();
            return Err(decline_outcome(request));
        }
        let target = approval_request(&request.tool_call.fields, self.command_folder);
        let daemon_call = self
            .served(
                request.tool_call.fields.raw_input.as_ref(),
                request.tool_call.meta.as_ref(),
            )
            .or_else(|| lock(&self.daemon_calls).get(&tool_call_id).cloned());
        let (reply, decision) = oneshot::channel();
        let event = if daemon_call.is_some() {
            AgentEvent::DaemonToolRequested {
                tool_call_id,
                title,
                reply,
            }
        } else {
            AgentEvent::ApprovalNeeded {
                tool_call_id,
                title,
                request: target,
                reply,
            }
        };
        self.events.send(event).ok();
        Ok(decision)
    }
}

/// How a host stands, as its sessions read it.
#[derive(Clone)]
enum Status {
    Starting,
    Ready(HostAgent),
    /// The host ended, or never started: the message and the cause.
    Ended(String, Option<FailureCause>),
    /// The session that was to start the host stopped first: a session that
    /// waited for it tries again.
    Abandoned,
}

struct Slot {
    id: u64,
    provider: String,
    key: u64,
    /// The places taken on the host: the sessions that run on it or wait
    /// for it to start.
    places: usize,
    /// A newer generation exists: no session joins this host any more.
    draining: bool,
    /// Counts the times the host became idle, so that an idle wait that a
    /// session interrupted ends nothing.
    idle_epoch: u64,
    status: watch::Sender<Status>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Default)]
struct Book {
    next: u64,
    slots: Vec<Slot>,
    /// The daemon stops: no host starts any more.
    closed: bool,
}

/// The hosts of a daemon.
pub struct Hosts {
    registry: Mutex<Book>,
    idle_limit: Duration,
}

/// A place on a host whose agent another session starts.
pub struct Waiting {
    place: Place,
    status: watch::Receiver<Status>,
}

/// A place on a host that this session must start.
pub struct Starter {
    /// Taken when the start begins.
    place: Option<Place>,
    status: watch::Receiver<Status>,
}

pub enum Acquired {
    Running(Waiting),
    Start(Starter),
    /// The daemon stops.
    Closed,
}

/// Why waiting for a host gave no host.
pub enum NotReady {
    /// Ask again: the session that was starting it stopped.
    Again,
    Failed(SessionFailure),
}

/// A session's place on a host: the host does not end on its own while one
/// is held.
struct Place {
    hosts: Arc<Hosts>,
    slot: u64,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.hosts.release(self.slot);
    }
}

/// A session's hold on a running host.
pub struct HostLease {
    pub(crate) agent: HostAgent,
    _place: Place,
}

impl Hosts {
    pub fn new(idle_limit: Duration) -> Arc<Self> {
        Arc::new(Self {
            registry: Mutex::new(Book::default()),
            idle_limit,
        })
    }

    /// Takes a place on the host of the provider for this generation: the
    /// running one, or the one this session must start. A host of another
    /// generation drains, and ends at once when it holds no session.
    pub fn acquire(self: &Arc<Self>, provider: &str, key: u64) -> Acquired {
        let mut registry = lock(&self.registry);
        if registry.closed {
            return Acquired::Closed;
        }
        let current = registry.slots.iter_mut().find(|slot| {
            slot.provider == provider
                && slot.key == key
                && !slot.draining
                && !matches!(*slot.status.borrow(), Status::Ended(..) | Status::Abandoned)
        });
        if let Some(slot) = current {
            slot.places += 1;
            slot.idle_epoch += 1;
            return Acquired::Running(Waiting {
                status: slot.status.subscribe(),
                place: Place {
                    hosts: self.clone(),
                    slot: slot.id,
                },
            });
        }
        let mut ended = Vec::new();
        for slot in registry
            .slots
            .iter_mut()
            .filter(|slot| slot.provider == provider && !slot.draining)
        {
            slot.draining = true;
            if slot.places == 0 {
                ended.push(slot.id);
            }
        }
        for id in ended {
            Self::end_slot(&mut registry, id);
        }
        registry.next += 1;
        let id = registry.next;
        let (status, receiver) = watch::channel(Status::Starting);
        registry.slots.push(Slot {
            id,
            provider: provider.to_owned(),
            key,
            places: 1,
            draining: false,
            idle_epoch: 0,
            status,
            stop: None,
            task: None,
        });
        Acquired::Start(Starter {
            place: Some(Place {
                hosts: self.clone(),
                slot: id,
            }),
            status: receiver,
        })
    }

    /// The hosts of the provider take no new session: the next one starts
    /// a new host. Used once a sign-in changed what an agent holds.
    pub fn retire(&self, provider: &str) {
        let mut registry = lock(&self.registry);
        let mut ended = Vec::new();
        for slot in registry
            .slots
            .iter_mut()
            .filter(|slot| slot.provider == provider)
        {
            slot.draining = true;
            if slot.places == 0 {
                ended.push(slot.id);
            }
        }
        for id in ended {
            Self::end_slot(&mut registry, id);
        }
    }

    /// Ends every host, for a daemon that stops: each agent connection ends,
    /// which ends its process group, and the daemon waits for every guard to
    /// be gone until `deadline`. An agent that still runs then ends with the
    /// daemon, through its guard.
    pub async fn stop_all(&self, deadline: tokio::time::Instant) {
        let tasks: Vec<_> = {
            let mut registry = lock(&self.registry);
            registry.closed = true;
            registry
                .slots
                .drain(..)
                .filter_map(|mut slot| {
                    if let Some(stop) = slot.stop.take() {
                        stop.send(()).ok();
                    }
                    slot.task.take()
                })
                .collect()
        };
        for mut task in tasks {
            if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
                task.abort();
                task.await.ok();
            }
        }
        if !crate::lifetime::guards_ended(deadline).await {
            eprintln!("[crowbotd] an agent still ran at the stop's deadline: its guard ends it");
        }
    }

    /// Removes a slot and ends its agent: its stdin closes, which ends an
    /// agent that reads it.
    fn end_slot(registry: &mut Book, id: u64) {
        if let Some(index) = registry.slots.iter().position(|slot| slot.id == id) {
            let mut slot = registry.slots.swap_remove(index);
            if let Some(stop) = slot.stop.take() {
                stop.send(()).ok();
            }
        }
    }

    fn release(self: &Arc<Self>, id: u64) {
        let mut registry = lock(&self.registry);
        let Some(slot) = registry.slots.iter_mut().find(|slot| slot.id == id) else {
            return;
        };
        slot.places = slot.places.saturating_sub(1);
        if slot.places > 0 {
            return;
        }
        let gone = matches!(*slot.status.borrow(), Status::Ended(..) | Status::Abandoned);
        if slot.draining || gone {
            Self::end_slot(&mut registry, id);
            return;
        }
        slot.idle_epoch += 1;
        let epoch = slot.idle_epoch;
        let hosts = self.clone();
        let limit = self.idle_limit;
        tokio::spawn(async move {
            tokio::time::sleep(limit).await;
            let mut registry = lock(&hosts.registry);
            let idle = registry
                .slots
                .iter()
                .any(|slot| slot.id == id && slot.places == 0 && slot.idle_epoch == epoch);
            if idle {
                Self::end_slot(&mut registry, id);
            }
        });
    }

    /// Records how a host ended, and forgets it.
    fn ended(&self, id: u64, failure: &SessionFailure) {
        let mut registry = lock(&self.registry);
        if let Some(index) = registry.slots.iter().position(|slot| slot.id == id) {
            let slot = registry.slots.swap_remove(index);
            slot.status
                .send_replace(Status::Ended(failure.message.clone(), failure.cause));
        }
    }

    fn set_status(&self, id: u64, status: Status) {
        if let Some(slot) = lock(&self.registry).slots.iter().find(|slot| slot.id == id) {
            slot.status.send_replace(status);
        }
    }
}

/// Waits until the host stands, and gives the session its lease.
async fn ready(place: Place, mut status: watch::Receiver<Status>) -> Result<HostLease, NotReady> {
    loop {
        let now = status.borrow_and_update().clone();
        match now {
            Status::Ready(agent) => {
                return Ok(HostLease {
                    agent,
                    _place: place,
                });
            }
            Status::Ended(message, cause) => {
                return Err(NotReady::Failed(SessionFailure { message, cause }));
            }
            Status::Abandoned => return Err(NotReady::Again),
            Status::Starting => {}
        }
        if status.changed().await.is_err() {
            // The slot was dropped with no word: its host is gone.
            return Err(NotReady::Again);
        }
    }
}

impl Waiting {
    pub async fn ready(self) -> Result<HostLease, NotReady> {
        ready(self.place, self.status).await
    }
}

impl Drop for Starter {
    fn drop(&mut self) {
        if let Some(place) = &self.place {
            place.hosts.set_status(place.slot, Status::Abandoned);
        }
    }
}

impl Starter {
    /// Starts the host's agent and waits until it answered `initialize`. The
    /// agent runs on its own task: a session that stops meanwhile leaves the
    /// host starting for the others.
    pub async fn start(
        mut self,
        start: HostStart,
        clock: &StartClock,
    ) -> Result<HostLease, NotReady> {
        let Some(place) = self.place.take() else {
            return Err(NotReady::Again);
        };
        let status = self.status.clone();
        let hosts = place.hosts.clone();
        let id = place.slot;
        let (stop, stopped) = oneshot::channel();
        let clock = clock.clone();
        let running = hosts.clone();
        let task = tokio::spawn(async move {
            let ready = running.clone();
            let on_ready = move |agent| {
                ready.set_status(id, Status::Ready(agent));
            };
            let result = match start.protocol {
                HostProtocol::Acp => {
                    run_host(
                        start.profile,
                        start.launch,
                        start.signed_in,
                        clock,
                        stopped,
                        move |live| on_ready(HostAgent::Acp(live)),
                    )
                    .await
                }
                HostProtocol::AppServer(account) => {
                    app_server::run_host(&start.profile, &start.launch, account, clock, stopped, {
                        move |live| on_ready(HostAgent::AppServer(live))
                    })
                    .await
                }
            };
            let failure = match result {
                Ok(()) => SessionFailure::plain("the agent was stopped"),
                Err(failure) => failure,
            };
            running.ended(id, &failure);
        });
        {
            let mut registry = lock(&hosts.registry);
            match registry.slots.iter_mut().find(|slot| slot.id == id) {
                Some(slot) => {
                    slot.stop = Some(stop);
                    slot.task = Some(task);
                }
                // The daemon stops: the host ends with it.
                None => task.abort(),
            }
        }
        ready(place, status).await
    }
}

/// Runs the agent of a host until it ends, or until `stopped` fires. Once it
/// answered `initialize` (and accepted its sign-in, for an agent that wants
/// it named), `on_ready` gets what its sessions share.
async fn run_host(
    profile: AgentProfile,
    launch: Launch,
    signed_in: bool,
    clock: StartClock,
    stopped: oneshot::Receiver<()>,
    on_ready: impl FnOnce(Arc<Live>) + Send + 'static,
) -> Result<(), SessionFailure> {
    let routes: Routes = Arc::default();
    let (ended, ended_receiver) = watch::channel(false);
    let updates = routes.clone();
    let requests = routes.clone();
    let result = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _connection| {
                let route = lock(&updates)
                    .get(notification.session_id.0.as_ref())
                    .cloned();
                if let Some(route) = route {
                    route.update(notification);
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest,
                        responder,
                        connection: ConnectionTo<Agent>| {
                let route = lock(&requests).get(request.session_id.0.as_ref()).cloned();
                // A request of a session the host does not hold runs nothing.
                let Some(route) = route else {
                    return responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                };
                let decline = decline_outcome(&request);
                let allow = allow_once_outcome(&request);
                let decision = match route.permission(&request) {
                    Ok(decision) => decision,
                    Err(outcome) => {
                        return responder.respond(RequestPermissionResponse::new(outcome));
                    }
                };
                connection.spawn(async move {
                    let outcome = match (decision.await, allow) {
                        (Ok(ApprovalAnswer::Allow), Some(allow)) => allow,
                        (Ok(ApprovalAnswer::Cancel), _) => RequestPermissionOutcome::Cancelled,
                        _ => decline,
                    };
                    responder.respond(RequestPermissionResponse::new(outcome))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(
            launch.agent(),
            async move |connection: ConnectionTo<Agent>| {
                clock.enter(Phase::Initialize);
                let initialized = connection
                    .send_request(
                        InitializeRequest::new(ProtocolVersion::V1).client_info(client_info()),
                    )
                    .block_task()
                    .await?;
                accept_sign_in(&connection, &profile, signed_in).await?;
                let live = Arc::new(Live {
                    connection: connection.clone(),
                    capabilities: initialized.agent_capabilities.session_capabilities,
                    profile,
                    routes,
                    options: tokio::sync::Mutex::new(None),
                    ended: ended_receiver,
                });
                on_ready(live);
                tokio::select! {
                    _ = stopped => Ok(()),
                    () = connection.incoming_closed() => Err(failure("the agent process ended")),
                }
            },
        )
        .await;
    ended.send_replace(true);
    result.map_err(SessionFailure::from)
}

/// The error of a session whose host's agent ended under it.
pub(crate) fn agent_ended(provider: &str) -> SessionFailure {
    SessionFailure::plain(format!("The agent process of {provider} ended."))
}

/// How long a session whose request failed waits to learn whether the agent
/// itself ended.
pub(super) const ENDED_PATIENCE: Duration = Duration::from_millis(200);
