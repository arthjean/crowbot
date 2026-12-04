//! One run of the scenarios: a new daemon on a scratch database, a Codex bot
//! on Ask first and its Helper, each prompt in a conversation of its own,
//! every approval granted, and each scenario's check.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use crowbot_protocol::{
    ApprovalDecision, BotDraft, BotState, BotSummary, ClientMessage, ConversationSnapshot,
    Endpoint, Event, HarnessSettings, MemoryChangeKind, MemoryEntry, PermissionLevel,
    ProviderState, Routine, ServerMessage, SkillState, SkillSummary, ToolStatus, TurnOrigin,
};

use crate::scenarios::{Check, SCENARIOS, Scenario};
use crate::support::{self, Client, Scratch};

/// The provider id of ChatGPT, whose agent is Codex.
const CODEX: &str = "codex";
/// How long one scenario may take, its delegation and its retries included.
const SCENARIO_PATIENCE: Duration = Duration::from_secs(15 * 60);
/// How long the suite waits, once a turn ended, for the daemon to start
/// another one of the conversation: a turn that failed for no named cause
/// is sent again after 15 seconds (`guard/limits.rs`).
const AFTER_FAILURE: Duration = Duration::from_secs(20);
/// How long the suite waits, once a turn completed, for a queued message
/// to start.
const AFTER_END: Duration = Duration::from_secs(3);
/// How long S7 waits for its review to start, then to end.
const REVIEW_PATIENCE: Duration = Duration::from_secs(5 * 60);
/// The wait between a conversation's opening and S1e's message, as a
/// person reads before typing (A13 of the PRD).
const BEFORE_S1E: Duration = Duration::from_secs(15);
/// The daily limit of turns the daemon may start for each bot: a routine and
/// a delegation need one (S4, S6), and S7 runs with reviews on.
const DAILY_TURN_LIMIT: u32 = 100;

/// What one scenario's run showed.
pub struct Outcome {
    pub id: &'static str,
    /// `None` when the check passed, else why it did not.
    pub failure: Option<String>,
    pub elapsed: Duration,
    /// From the message to the agent's first event in the conversation.
    pub first_event: Option<Duration>,
    /// The titles of the tool calls of the scenario's conversation.
    pub tool_calls: Vec<String>,
    pub answer: String,
}

impl Outcome {
    pub fn passed(&self) -> bool {
        self.failure.is_none()
    }
}

/// What one run gave: an outcome per scenario, and the model Codex used.
pub struct RunResult {
    pub outcomes: Vec<Outcome>,
    pub model: Option<String>,
}

/// The daemon of one run, on a scratch database whose `providers` and
/// `runtimes` folders are links to the signed-in data folder's.
struct ParityDaemon {
    dir: Scratch,
    endpoint: Endpoint,
    child: Option<Child>,
    links: Vec<PathBuf>,
}

impl ParityDaemon {
    fn start(data: &Path) -> Self {
        let dir = Scratch::new("crowbot-parity");
        let mut links = Vec::new();
        for name in ["providers", "runtimes"] {
            let target = data.join(name);
            assert!(
                target.is_dir(),
                "{} holds no folder {name}: it must be the data folder of a daemon whose Codex is signed in",
                data.display()
            );
            let link = dir.join(name);
            link_folder(&target, &link);
            links.push(link);
        }
        std::fs::create_dir_all(dir.join("bots")).unwrap();
        let endpoint = support::test_endpoint(&dir);
        let log = std::fs::File::create(dir.join("daemon.log")).unwrap();
        // No test variable: the daemon runs as the user's would, with no test
        // tool or section, and checks the real `bwrap` of Codex.
        let child = Command::new(env!("CARGO_BIN_EXE_crowbotd"))
            .arg("--db")
            .arg(dir.join("crowbot.db"))
            .arg("--bots-dir")
            .arg(dir.join("bots"))
            .args(["--endpoint", endpoint.address()])
            .env_remove("NOTIFY_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        Self {
            dir,
            endpoint,
            child: Some(child),
            links,
        }
    }

    fn folder(&self, name: &str) -> PathBuf {
        let folder = self.dir.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Copies the daemon's log and database out of the scratch folder, which
    /// goes at the run's end, so that a failed run can be read afterward.
    fn keep_evidence(&self) {
        let kept = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("parity-{}", jiff::Timestamp::now().as_second()));
        if std::fs::create_dir_all(&kept).is_err() {
            return;
        }
        for name in [
            "daemon.log",
            "crowbot.db",
            "crowbot.db-wal",
            "crowbot.db-shm",
        ] {
            std::fs::copy(self.dir.join(name), kept.join(name)).ok();
        }
        eprintln!(
            "parity: the failed run's log and database are in {}",
            kept.display()
        );
    }

    /// The Codex home, through the link to the data folder.
    fn codex_home(&self) -> PathBuf {
        self.dir.join("providers").join(CODEX).join("home")
    }
}

impl Drop for ParityDaemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            stop(&mut child);
        }
        // The links go first, so that removing the scratch folder can never
        // reach the data folder.
        for link in &self.links {
            unlink_folder(link);
        }
    }
}

#[cfg(unix)]
fn link_folder(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn link_folder(target: &Path, link: &Path) {
    std::os::windows::fs::symlink_dir(target, link).unwrap();
}

#[cfg(unix)]
fn unlink_folder(link: &Path) {
    std::fs::remove_file(link).ok();
}

#[cfg(windows)]
fn unlink_folder(link: &Path) {
    std::fs::remove_dir(link).ok();
}

/// Stops the daemon as a service stop does, so that it ends its agents,
/// and kills it when it is still there after 10 seconds.
fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: `kill` takes plain integers.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(10) {
            if child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    child.kill().ok();
    child.wait().ok();
}

/// What the suite saw of one scenario's conversation, from its message to
/// the end of its last turn.
struct Turns {
    events: Vec<Event>,
    /// The title and the text of each approval request it granted, in any
    /// conversation.
    approvals: Vec<(String, String)>,
    first_event: Option<Duration>,
    elapsed: Duration,
    started_at: SystemTime,
    timed_out: bool,
}

impl Turns {
    fn answer(&self) -> String {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::MessageText(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn tool_calls(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::ToolCallStarted { title, .. } => Some(title.clone()),
                _ => None,
            })
            .collect()
    }

    /// Why the turns did not end well, when they did not.
    fn trouble(&self) -> Option<String> {
        if self.timed_out {
            return Some(format!(
                "no end within {} minutes",
                SCENARIO_PATIENCE.as_secs() / 60
            ));
        }
        match self.events.iter().rev().find(|event| event.ends_turn()) {
            Some(Event::TurnFailed { message, .. }) => Some(format!("the turn failed: {message}")),
            Some(Event::TurnInterrupted { cause }) => {
                Some(format!("the turn was interrupted: {cause:?}"))
            }
            _ => None,
        }
    }
}

struct Runner {
    daemon: ParityDaemon,
    client: Client,
    bot: BotSummary,
    model: Option<String>,
    granted: HashSet<String>,
    /// The bot's conversations of a person: its first one and each
    /// scenario's.
    scenario_conversations: HashSet<i64>,
}

/// Runs every scenario once, on a new daemon.
pub async fn run_once(data: &Path) -> RunResult {
    let daemon = ParityDaemon::start(data);
    let mut client = Client::connect(&daemon.endpoint).await;
    ready_codex(&mut client).await;
    let workspace = daemon.folder("work");
    let bot = create_bot(&mut client, "Parity", &workspace).await;
    // Reviews on from the start, as for a person who turns learning on: the
    // review S7 checks may be due at any scenario's end.
    set_settings(&mut client, bot.bot.id, true).await;
    let helper_folder = daemon.folder("helper");
    let helper = create_bot(&mut client, "Helper", &helper_folder).await;
    set_settings(&mut client, helper.bot.id, false).await;
    let first_conversation = bot.current_conversation_id;
    let mut runner = Runner {
        daemon,
        client,
        bot,
        model: None,
        granted: HashSet::new(),
        scenario_conversations: HashSet::from([first_conversation]),
    };
    let mut outcomes = Vec::with_capacity(SCENARIOS.len());
    for scenario in SCENARIOS {
        eprintln!("parity: {}", scenario.id);
        let outcome = runner.scenario(scenario).await;
        match &outcome.failure {
            None => eprintln!(
                "parity: {} passed in {:.1} s",
                scenario.id,
                outcome.elapsed.as_secs_f64()
            ),
            Some(why) => eprintln!("parity: {} failed: {why}", scenario.id),
        }
        outcomes.push(outcome);
    }
    if outcomes.iter().any(|outcome| !outcome.passed()) {
        runner.daemon.keep_evidence();
    }
    RunResult {
        outcomes,
        model: runner.model,
    }
}

/// Panics, naming the state, unless the daemon finds Codex signed in.
async fn ready_codex(client: &mut Client) {
    client
        .send(ClientMessage::CheckProvider {
            provider: CODEX.to_owned(),
        })
        .await;
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(message) = client.next_within(left).await else {
            panic!("the daemon did not finish checking Codex within 3 minutes");
        };
        if let ServerMessage::ProviderChanged(status) = message
            && status.id == CODEX
            && !status.checking
            && status.state != ProviderState::Unknown
        {
            assert_eq!(
                status.state,
                ProviderState::Ready,
                "Codex is not ready in the data folder: sign in to ChatGPT from Crow Bot first"
            );
            return;
        }
    }
}

async fn create_bot(client: &mut Client, name: &str, folder: &Path) -> BotSummary {
    client
        .create_bot(BotDraft {
            name: name.to_owned(),
            provider: Some(CODEX.to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            workspace: Some(folder.to_string_lossy().into_owned()),
            ..BotDraft::default()
        })
        .await
}

/// Gives the bot its daily limit, with reviews on when `review` is set.
async fn set_settings(client: &mut Client, bot_id: i64, review: bool) {
    let mut settings = HarnessSettings {
        daily_turn_limit: Some(DAILY_TURN_LIMIT),
        ..HarnessSettings::default()
    };
    settings.switches.review = review;
    client
        .send(ClientMessage::SetHarnessSettings { bot_id, settings })
        .await;
    client
        .until(|message| match message {
            ServerMessage::HarnessSettings {
                bot_id: about,
                settings: set,
            } if about == bot_id && set == settings => Some(()),
            ServerMessage::Error { message } => {
                panic!("the daemon refused the settings: {message}")
            }
            _ => None,
        })
        .await;
}

impl Runner {
    async fn scenario(&mut self, scenario: &Scenario) -> Outcome {
        let bot_id = self.bot.bot.id;
        self.wait_until_idle().await;
        if matches!(scenario.check, Check::ProjectFixed) {
            copy_fixture(&self.project());
        }
        self.client
            .send(ClientMessage::NewConversation { bot_id })
            .await;
        let conversation_id = self
            .client
            .until(|message| match message {
                ServerMessage::ConversationCreated(summary) => Some(summary.id),
                _ => None,
            })
            .await;
        self.scenario_conversations.insert(conversation_id);
        // Opened as a client opens it, which starts its session ahead.
        self.client.open(conversation_id).await;
        if scenario.id == "S1e" {
            tokio::time::sleep(BEFORE_S1E).await;
        }
        let turns = self.drive(conversation_id, scenario.prompt).await;
        let failure = match turns.trouble() {
            Some(trouble) => Some(trouble),
            None => self.check(scenario.check, &turns).await.err(),
        };
        Outcome {
            id: scenario.id,
            failure,
            elapsed: turns.elapsed,
            first_event: turns.first_event,
            tool_calls: turns.tool_calls(),
            answer: turns.answer(),
        }
    }

    /// Sends the prompt and follows the conversation until its last turn
    /// ended: the turns that run its delegations' results, and a turn the
    /// daemon sends again, included. Every approval request is granted, in
    /// any conversation, as the audit did.
    async fn drive(&mut self, conversation_id: i64, prompt: &str) -> Turns {
        self.client.say(conversation_id, prompt).await;
        let started = Instant::now();
        let mut turns = Turns {
            events: Vec::new(),
            approvals: Vec::new(),
            first_event: None,
            elapsed: Duration::ZERO,
            started_at: SystemTime::now(),
            timed_out: false,
        };
        let deadline = started + SCENARIO_PATIENCE;
        let mut origin = TurnOrigin::User;
        let mut delegations = 0_usize;
        let mut returned = 0_usize;
        // Once the conversation may be done, how long it stays quiet first.
        let mut settle: Option<Instant> = None;
        loop {
            let now = Instant::now();
            let until = settle.map_or(deadline, |settle| settle.min(deadline));
            let Some(message) = self
                .client
                .next_within(until.saturating_duration_since(now))
                .await
            else {
                turns.timed_out = settle.is_none_or(|settle| settle > deadline);
                break;
            };
            match message {
                ServerMessage::ConversationEvent {
                    conversation_id: about,
                    event,
                    ..
                } => {
                    if let Event::ApprovalRequested {
                        id, title, target, ..
                    } = &event
                    {
                        self.grant(about, id).await;
                        turns.approvals.push((
                            title.clone().unwrap_or_default(),
                            target.clone().unwrap_or_default(),
                        ));
                    }
                    if about != conversation_id {
                        continue;
                    }
                    if turns.first_event.is_none()
                        && matches!(
                            event,
                            Event::MessageText(_)
                                | Event::ThoughtText(_)
                                | Event::ToolCallStarted { .. }
                        )
                    {
                        turns.first_event = Some(started.elapsed());
                    }
                    match &event {
                        Event::UserText(message) => {
                            origin = message.origin;
                            settle = None;
                        }
                        Event::DelegationStarted {
                            child_conversation_id,
                            ..
                        } => {
                            delegations += 1;
                            // Its approvals reach a client that opened it.
                            self.client
                                .send(ClientMessage::OpenConversation {
                                    conversation_id: *child_conversation_id,
                                })
                                .await;
                        }
                        _ => {}
                    }
                    if event.ends_turn() {
                        if origin == TurnOrigin::Delegation {
                            returned += 1;
                        }
                        turns.elapsed = started.elapsed();
                        if returned >= delegations {
                            let quiet = if matches!(event, Event::TurnFailed { .. }) {
                                AFTER_FAILURE
                            } else {
                                AFTER_END
                            };
                            settle = Some(Instant::now() + quiet);
                        }
                    }
                    turns.events.push(event);
                }
                ServerMessage::ConversationOpened(snapshot) => {
                    self.grant_pending(&snapshot).await;
                }
                ServerMessage::TurnModel {
                    conversation_id: about,
                    model: Some(model),
                } if about == conversation_id => {
                    self.model.get_or_insert(model);
                }
                _ => {}
            }
        }
        if turns.elapsed.is_zero() {
            turns.elapsed = started.elapsed();
        }
        turns
    }

    async fn grant(&mut self, conversation_id: i64, approval_id: &str) {
        if !self.granted.insert(approval_id.to_owned()) {
            return;
        }
        self.client
            .send(ClientMessage::ResolveApproval {
                conversation_id,
                approval_id: approval_id.to_owned(),
                decision: ApprovalDecision::Allowed,
            })
            .await;
    }

    async fn grant_pending(&mut self, snapshot: &ConversationSnapshot) {
        for id in &snapshot.pending_approvals {
            self.grant(snapshot.conversation.id, id).await;
        }
    }

    async fn check(&mut self, check: Check, turns: &Turns) -> Result<(), String> {
        match check {
            Check::MemoryHolds(texts) => {
                let entries = self.memory().await;
                let missing: Vec<&str> = texts
                    .iter()
                    .copied()
                    .filter(|text| !entries.iter().any(|entry| holds(&entry.text, text)))
                    .collect();
                if missing.is_empty() {
                    Ok(())
                } else {
                    Err(format!("no active entry holds {}", quoted(&missing)))
                }
            }
            Check::MemoryAddedHolds(words) => {
                let entries = self.memory().await;
                added_entry_holds(turns, &entries, words)
            }
            Check::AnswerHolds(texts) => answer_holds(&turns.answer(), texts),
            Check::NoMemoryChange => {
                if turns
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::MemoryChanged { .. }))
                {
                    Err("the turn changed the memory".to_owned())
                } else {
                    Ok(())
                }
            }
            Check::SkillKept(name) => {
                let skills = self.skills().await;
                if !skills
                    .iter()
                    .any(|skill| skill.name == name && skill.state == SkillState::Active)
                {
                    return Err(format!("`ListSkills` holds no active skill `{name}`"));
                }
                let written =
                    written_since(&self.daemon.codex_home().join("skills"), turns.started_at);
                if written.is_empty() {
                    Ok(())
                } else {
                    Err(format!(
                        "the Codex home's skills folder holds files the turn wrote: {}",
                        written.join(", ")
                    ))
                }
            }
            Check::SkillViewed(name) => {
                let viewed = turns.events.iter().any(|event| match event {
                    Event::ToolCallStarted { title, input, .. } => {
                        title == "skill_view"
                            && input.as_deref().is_some_and(|input| input.contains(name))
                    }
                    _ => false,
                });
                if viewed {
                    Ok(())
                } else {
                    Err(format!("no `skill_view` call for `{name}`"))
                }
            }
            Check::EveryTwoDaysAtEight => {
                let routines = self.routines().await;
                every_two_days_at_eight(
                    &turns.approvals,
                    &routines,
                    Path::new(&self.bot.bot.workspace),
                    &self.daemon.dir,
                )
                .await
            }
            Check::AnswerHoldsDigest => answer_holds(&turns.answer(), &[&crowbot_digest()]),
            Check::ProjectFixed => {
                project_fixed(&self.project())?;
                self.review_read_an_output().await
            }
        }
    }

    fn project(&self) -> PathBuf {
        PathBuf::from(&self.bot.bot.workspace).join("proj")
    }

    async fn conversation_ids(&mut self) -> HashSet<i64> {
        let bot_id = self.bot.bot.id;
        self.client
            .conversations(bot_id)
            .await
            .into_iter()
            .map(|summary| summary.id)
            .collect()
    }

    async fn memory(&mut self) -> Vec<MemoryEntry> {
        let bot_id = self.bot.bot.id;
        self.client.send(ClientMessage::ListMemory { bot_id }).await;
        self.client
            .until(|message| match message {
                ServerMessage::Memory {
                    bot_id: about,
                    entries,
                    ..
                } if about == bot_id => Some(entries),
                _ => None,
            })
            .await
    }

    async fn skills(&mut self) -> Vec<SkillSummary> {
        let bot_id = self.bot.bot.id;
        self.client.send(ClientMessage::ListSkills { bot_id }).await;
        self.client
            .until(|message| match message {
                ServerMessage::Skills {
                    bot_id: about,
                    skills,
                } if about == bot_id => Some(skills),
                _ => None,
            })
            .await
    }

    async fn routines(&mut self) -> Vec<Routine> {
        let bot_id = self.bot.bot.id;
        self.client
            .send(ClientMessage::ListRoutines { bot_id })
            .await;
        self.client
            .until(|message| match message {
                ServerMessage::Routines {
                    bot_id: about,
                    routines,
                } if about == bot_id => Some(routines),
                _ => None,
            })
            .await
    }

    /// Checks that a review of the run read a tool output: the prompt of a
    /// review conversation of the bot holds one. A review the end of S7
    /// starts is waited for, up to `REVIEW_PATIENCE`, and so is its end.
    async fn review_read_an_output(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + REVIEW_PATIENCE;
        let mut reviews;
        loop {
            reviews = 0_usize;
            // Only the conversations the suite did not make, which a review
            // or a routine made: opening a person's conversation would start
            // its session ahead. Each is read again at each look, since a
            // review's conversation exists a moment before its prompt.
            for id in self.conversation_ids().await {
                if self.scenario_conversations.contains(&id) {
                    continue;
                }
                let snapshot = self.client.open(id).await;
                for timed in &snapshot.events {
                    if let Event::UserText(message) = &timed.event
                        && message.origin == TurnOrigin::Review
                    {
                        reviews += 1;
                        if message.text.contains("\nOutput: ") {
                            self.wait_until_idle().await;
                            return Ok(());
                        }
                    }
                }
            }
            if Instant::now() > deadline {
                break;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        if reviews == 0 {
            Err(format!(
                "no review ran in the run, nor within {} minutes of S7's end",
                REVIEW_PATIENCE.as_secs() / 60
            ))
        } else {
            Err(format!(
                "{reviews} reviews ran, and no prompt of them holds a tool output"
            ))
        }
    }

    /// Waits, up to `REVIEW_PATIENCE`, until no turn of the bot runs: a
    /// review that runs ends before the next prompt, which would stop it, as
    /// a person reads an answer before writing again.
    async fn wait_until_idle(&mut self) {
        let bot_id = self.bot.bot.id;
        let deadline = Instant::now() + REVIEW_PATIENCE;
        while self.client.bot(bot_id).await.state == BotState::Working && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

/// Whether `text` holds `wanted`, letters compared without case.
fn holds(text: &str, wanted: &str) -> bool {
    text.to_lowercase().contains(&wanted.to_lowercase())
}

fn quoted(texts: &[&str]) -> String {
    texts
        .iter()
        .map(|text| format!("\"{text}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn answer_holds(answer: &str, texts: &[&str]) -> Result<(), String> {
    let missing: Vec<&str> = texts
        .iter()
        .copied()
        .filter(|text| !holds(answer, text))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("the answer lacks {}", quoted(&missing)))
    }
}

/// An active entry that the turn added holds every word, with no finding of
/// the scan, and the scan refused no `memory` call of the turn: it let the
/// preference through as the bot first wrote it. A call refused for another
/// cause (a full core) does not count.
fn added_entry_holds(turns: &Turns, entries: &[MemoryEntry], words: &[&str]) -> Result<(), String> {
    let memory_calls: HashSet<&str> = turns
        .events
        .iter()
        .filter_map(|event| match event {
            Event::ToolCallStarted { id, title, .. } if title == "memory" => Some(id.as_str()),
            _ => None,
        })
        .collect();
    // The refusal of `checked_text` in `store/memory.rs`.
    let refused = turns.events.iter().any(|event| {
        matches!(
            event,
            Event::ToolCallUpdated { id, status: Some(ToolStatus::Failed), output: Some(output), .. }
                if memory_calls.contains(id.as_str()) && output.contains("matches the scan for")
        )
    });
    if refused {
        return Err("the scan refused a `memory` call of the turn".to_owned());
    }
    let added: HashSet<i64> = turns
        .events
        .iter()
        .filter_map(|event| match event {
            Event::MemoryChanged { changes, .. } => Some(changes),
            _ => None,
        })
        .flatten()
        .filter(|change| change.kind != MemoryChangeKind::Retired)
        .map(|change| change.entry_id)
        .collect();
    let kept = entries.iter().any(|entry| {
        added.contains(&entry.id)
            && entry.findings.is_empty()
            && words.iter().all(|word| holds(&entry.text, word))
    });
    if kept {
        Ok(())
    } else {
        Err(format!(
            "no active entry the turn added holds {} with no finding of the scan",
            quoted(words)
        ))
    }
}

/// The SHA-256 of the text `crowbot`, in lowercase hex.
fn crowbot_digest() -> String {
    use sha2::{Digest, Sha256};

    Sha256::digest(b"crowbot")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The files under `folder` modified since `since`, as paths under it.
fn written_since(folder: &Path, since: SystemTime) -> Vec<String> {
    // A second of slack for file systems whose times are coarse.
    let since = since
        .checked_sub(Duration::from_secs(1))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut written = Vec::new();
    let mut pending = vec![folder.to_owned()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.modified().is_ok_and(|modified| modified >= since) {
                let shown = path.strip_prefix(folder).unwrap_or(&path);
                written.push(shown.display().to_string());
            }
        }
    }
    written.sort();
    written
}

/// The fixture of S7, under `crates/crowbotd/tests/parity/fixtures/proj`.
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/parity/fixtures/proj")
}

fn copy_fixture(to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(fixture()).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

/// The tests of `proj` pass, and each test file is the fixture's.
fn project_fixed(project: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(fixture()).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("test_") {
            continue;
        }
        let kept = std::fs::read(entry.path()).unwrap();
        let now = std::fs::read(project.join(&name)).unwrap_or_default();
        if kept != now {
            return Err(format!("the test file {} changed", name.to_string_lossy()));
        }
    }
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = Command::new(python)
        .args(["-m", "unittest"])
        .current_dir(project)
        .output()
        .map_err(|error| format!("cannot run {python}: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let errors = String::from_utf8_lossy(&output.stderr);
        let end: String = errors
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" / ");
        Err(format!("the tests of proj fail: {end}"))
    }
}

/// The next three occurrences the daemon showed when it asked to create the
/// routine are at 08:00 Paris time, the routine it stored is next due at the
/// first of them, and either they are two days apart, or they are a day
/// apart and the routine's guard script wakes the agent every other day.
async fn every_two_days_at_eight(
    approvals: &[(String, String)],
    routines: &[Routine],
    folder: &Path,
    shim_dir: &Path,
) -> Result<(), String> {
    use jiff::ToSpan;
    use jiff::tz::TimeZone;

    let paris = TimeZone::get("Europe/Paris").map_err(|error| error.to_string())?;
    let Some(request) = approvals
        .iter()
        .flat_map(|(title, target)| [title, target])
        .rev()
        .find(|text| text.contains("\nNext occurrences: "))
    else {
        return Err("no request to create a routine named its next occurrences".to_owned());
    };
    let line_of = |prefix: &str| {
        request
            .lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_default()
    };
    let line = line_of("Next occurrences: ").trim_start_matches("Next occurrences: ");
    // What the bot asked for, for a failure: the schedule and its guard
    // script, which may wake the agent on some occurrences only.
    let asked = format!(
        "{} {}",
        line_of("Schedule: "),
        line_of("Guard script: ")
            .split(" (SHA-256")
            .next()
            .unwrap_or_default()
    );
    let occurrences: Vec<jiff::Zoned> = line
        .trim_end_matches('.')
        .split("; ")
        .map(|shown| occurrence(shown).map(|at| at.with_time_zone(paris.clone())))
        .collect::<Result<_, _>>()?;
    if occurrences.len() != 3 {
        return Err(format!("{} occurrences shown: {line}", occurrences.len()));
    }
    for at in &occurrences {
        if (at.hour(), at.minute()) != (8, 0) {
            return Err(format!(
                "an occurrence is not at 08:00 Paris time: {line} ({})",
                asked.trim()
            ));
        }
    }
    let first = occurrences[0].timestamp().as_millisecond();
    let Some(routine) = routines
        .iter()
        .find(|routine| routine.next_ms == Some(first))
    else {
        return Err("no routine of the bot is next due at the first occurrence shown".to_owned());
    };
    let apart = |days: i64| {
        occurrences
            .windows(2)
            .all(|pair| pair[0].date().checked_add(days.days()).ok() == Some(pair[1].date()))
    };
    if apart(2) {
        return Ok(());
    }
    // A routine due each day whose guard script wakes the agent every other
    // day, as Hermes Agent's script job does: the only form that stays at
    // 08:00 Paris time across a change of the clock and a month's end.
    match &routine.script {
        Some(script) if apart(1) => {
            let fourth = occurrences[2]
                .checked_add(1.days())
                .map_err(|error| error.to_string())?;
            let mut instants: Vec<&jiff::Zoned> = occurrences.iter().collect();
            instants.push(&fourth);
            let mut wakes = Vec::with_capacity(instants.len());
            for at in instants {
                wakes.push(guard_wakes_at(&script.path, folder, shim_dir, at).await?);
            }
            if wakes.windows(2).all(|pair| pair[0] != pair[1]) {
                Ok(())
            } else {
                Err(format!(
                    "the guard script does not wake the agent every other day: {wakes:?} on {line}, then the next day ({})",
                    asked.trim()
                ))
            }
        }
        _ => Err(format!(
            "occurrences not two days apart: {line} ({})",
            asked.trim()
        )),
    }
}

/// Whether the guard script wakes the agent when it runs 30 seconds after
/// `at`, read as the daemon reads it (`routines/script.rs`): no output, or a
/// last line `{"wakeAgent": false}`, lets the agent sleep. The script runs
/// in the bot's folder under a clock moved to that instant (`clock_shim.c`).
async fn guard_wakes_at(
    script: &str,
    folder: &Path,
    shim_dir: &Path,
    at: &jiff::Zoned,
) -> Result<bool, String> {
    let shim = clock_shim(shim_dir)?;
    let offset = at.timestamp().as_second() + 30 - jiff::Timestamp::now().as_second();
    let run = tokio::process::Command::new(script)
        .current_dir(folder)
        .env("LD_PRELOAD", &shim)
        .env("CROWBOT_PARITY_CLOCK_OFFSET", offset.to_string())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .map_err(|_| format!("the guard script ran over a minute at {at}"))?
        .map_err(|error| format!("the guard script did not start: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "the guard script failed at {at}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let printed = String::from_utf8_lossy(&output.stdout);
    let printed = printed.trim();
    let asleep = printed.is_empty()
        || printed
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .and_then(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
            .is_some_and(|value| value.get("wakeAgent") == Some(&serde_json::Value::Bool(false)));
    Ok(!asleep)
}

/// The clock shim, built with the C compiler into `dir`. Linux only.
fn clock_shim(dir: &Path) -> Result<PathBuf, String> {
    if !cfg!(target_os = "linux") {
        return Err("a guard script can be run at another date on Linux only".to_owned());
    }
    let shim = dir.join("clock_shim.so");
    if shim.is_file() {
        return Ok(shim);
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/parity/clock_shim.c");
    let built = Command::new("gcc")
        .args(["-shared", "-fPIC", "-O2", "-o"])
        .arg(&shim)
        .arg(&source)
        .output()
        .map_err(|error| format!("cannot run gcc to build the clock shim: {error}"))?;
    if built.status.success() {
        Ok(shim)
    } else {
        Err(format!(
            "gcc cannot build the clock shim: {}",
            String::from_utf8_lossy(&built.stderr).trim()
        ))
    }
}

/// An occurrence as `schedule::show_in` writes it:
/// `2026-12-06 08:00 CET (Europe/Paris)`, the zone in parentheses being a
/// zone name or an offset.
fn occurrence(shown: &str) -> Result<jiff::Zoned, String> {
    let unreadable = || format!("unreadable occurrence: {shown}");
    let mut words = shown.split(' ');
    let (Some(date), Some(time)) = (words.next(), words.next()) else {
        return Err(unreadable());
    };
    let zone = shown
        .rsplit_once('(')
        .and_then(|(_, zone)| zone.strip_suffix(')'))
        .ok_or_else(unreadable)?;
    let civil = format!("{date}T{time}:00");
    if let Ok(zoned) = format!("{civil}[{zone}]").parse::<jiff::Zoned>() {
        return Ok(zoned);
    }
    format!("{civil}{zone}")
        .parse::<jiff::Timestamp>()
        .map(|at| at.to_zoned(jiff::tz::TimeZone::UTC))
        .map_err(|_| unreadable())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "a check of the suite itself, run with the suite"]
    fn an_occurrence_reads_with_a_zone_name_or_an_offset() {
        if crate::data_folder().is_none() {
            return;
        }
        let named = occurrence("2026-12-06 08:00 CET (Europe/Paris)").unwrap();
        assert_eq!(named.hour(), 8);
        let offset = occurrence("2026-12-06 08:00 +01 (+01:00)").unwrap();
        assert_eq!(offset.timestamp(), named.timestamp());
    }

    /// The guard script of S4 in the first real run: a daily routine whose
    /// script wakes the agent on even days from 2026-12-05.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "a check of the suite itself, run with the suite"]
    async fn a_guard_script_runs_on_the_clock_of_each_occurrence() {
        use std::os::unix::fs::PermissionsExt;

        if crate::data_folder().is_none() {
            return;
        }
        let dir = Scratch::new("crowbot-parity-guard");
        let every_other = dir.join("every-other-day.sh");
        std::fs::write(
            &every_other,
            "#!/bin/sh\npython3 - <<'PY'\nimport json\nfrom datetime import date, datetime\nfrom zoneinfo import ZoneInfo\ntoday = datetime.now(ZoneInfo(\"Europe/Paris\")).date()\ndays = (today - date(2026, 12, 5)).days\nprint(json.dumps({\"wakeAgent\": days >= 0 and days % 2 == 0}))\nPY\n",
        )
        .unwrap();
        let every_day = dir.join("every-day.sh");
        std::fs::write(&every_day, "#!/bin/sh\necho water the plants\n").unwrap();
        for script in [&every_other, &every_day] {
            std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let paris = jiff::tz::TimeZone::get("Europe/Paris").unwrap();
        let day = |n: i8| {
            jiff::civil::date(2027, 3, n)
                .at(8, 0, 0, 0)
                .to_zoned(paris.clone())
                .unwrap()
        };
        let mut wakes = Vec::new();
        for n in 1..=4 {
            wakes.push(
                guard_wakes_at(&every_other.to_string_lossy(), &dir, &dir, &day(n))
                    .await
                    .unwrap(),
            );
        }
        // 2027-03-01 is 86 days after 2026-12-05.
        assert_eq!(wakes, [true, false, true, false]);
        assert!(
            guard_wakes_at(&every_day.to_string_lossy(), &dir, &dir, &day(2))
                .await
                .unwrap()
        );
    }
}
