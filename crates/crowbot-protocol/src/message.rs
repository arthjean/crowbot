use serde::{Deserialize, Serialize};

use crate::bot::{BotDraft, BotPatch, BotSummary, present};
use crate::checkpoint::{RestoreRefusal, TurnChanges};
use crate::event::{ApprovalDecision, Event, TurnOrigin, TurnUsage};
use crate::goal::Goal;
use crate::harness::{BotSkillFigures, Consumption, HarnessSettings, SkillFigures};
use crate::memory::{MemoryEntry, MemoryOperation, MemoryProposal, ProposalDecision};
use crate::preferences::{Preferences, PreferencesPatch};
use crate::provider::{DaemonInfo, ProviderModels, ProviderStatus};
use crate::routine::{Routine, RoutineDraft, RoutineStateChange};
use crate::rules::{ApprovalRule, RuleDraft};
use crate::search::SearchResults;
use crate::skill::{SkillFinding, SkillStateChange, SkillSummary, SkillVersion};

pub const PROTOCOL_VERSION: u32 = 21;

pub const MESSAGE_LENGTH: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello {
        protocol_version: u32,
    },
    ListBots,
    CreateBot {
        draft: BotDraft,
    },
    UpdateBot {
        bot_id: i64,
        patch: BotPatch,
    },
    /// Creates a bot with the settings of another one and no conversation of it.
    DuplicateBot {
        bot_id: i64,
    },
    /// Stops the bot's running turns, then removes it and its conversations.
    DeleteBot {
        bot_id: i64,
    },
    /// Asks for the conversations of a bot, the most recently active first.
    ListConversations {
        bot_id: i64,
    },
    /// Starts a conversation and makes it the bot's current one.
    NewConversation {
        bot_id: i64,
    },
    OpenConversation {
        conversation_id: i64,
    },
    CloseConversation {
        conversation_id: i64,
    },
    SendMessage {
        conversation_id: i64,
        text: String,
    },
    LoadOlderEvents {
        conversation_id: i64,
        before: i64,
    },
    SetDraft {
        conversation_id: i64,
        text: String,
    },
    ResolveApproval {
        conversation_id: i64,
        approval_id: String,
        decision: ApprovalDecision,
    },
    StopTurn {
        conversation_id: i64,
    },
    /// Stops the running turn of the conversation and of every conversation
    /// it delegated to, and pauses its queue, so that what the delegated
    /// conversations return starts no turn of it.
    StopTree {
        conversation_id: i64,
    },
    /// Sets the goal of a conversation, as a person, in place of the one it
    /// had, and starts working toward it. Refused while the bot has no daily
    /// limit of turns; once set, the bot's `goal` switch is on.
    SetGoal {
        conversation_id: i64,
        text: String,
        /// Commands that must pass in the bot's folder, in order, each run as
        /// an approval request of the conversation after a turn of the goal.
        #[serde(default)]
        checks: Vec<String>,
    },
    /// Resumes a paused goal, with its count of turns at zero.
    ResumeGoal {
        conversation_id: i64,
    },
    /// Takes the goal of a conversation away.
    ClearGoal {
        conversation_id: i64,
    },
    EditQueuedMessage {
        conversation_id: i64,
        queue_id: i64,
        text: String,
    },
    DeleteQueuedMessage {
        conversation_id: i64,
        queue_id: i64,
    },
    SendQueuedMessageNow {
        conversation_id: i64,
        queue_id: i64,
    },
    ResumeQueue {
        conversation_id: i64,
    },
    /// The client shows the conversation up to its end: all of it is read.
    MarkRead {
        conversation_id: i64,
        /// The client keeps the end on screen: what arrives next is read
        /// too, until it sends a mark that says otherwise or closes the
        /// conversation.
        #[serde(default)]
        following: bool,
    },
    MarkBotRead {
        bot_id: i64,
    },
    /// Moves the read mark back, before the last turn that ended.
    MarkBotUnread {
        bot_id: i64,
    },
    GetPreferences,
    SetPreferences {
        patch: PreferencesPatch,
    },
    DeleteHistory {
        bot_id: i64,
    },
    RevealEvent {
        conversation_id: i64,
        before: i64,
        event_id: i64,
    },
    /// Asks for the events after `after`, up to the event `until`, which the
    /// client already holds.
    LoadNewerEvents {
        conversation_id: i64,
        after: i64,
        until: i64,
    },
    ListProviders,
    CheckProvider {
        provider: String,
    },
    /// Starts a sign-in of the provider. `method` names one of the methods
    /// of its status; with none, the daemon starts the first one.
    SignIn {
        provider: String,
        #[serde(default)]
        method: Option<String>,
    },
    CancelSignIn {
        provider: String,
    },
    /// Downloads the runtime of the provider now, instead of at the first turn.
    InstallRuntime {
        provider: String,
    },
    /// Sets the executable the daemon starts for the provider, in place of
    /// the runtime it installs. `None` goes back to that runtime.
    SetProviderExecutable {
        provider: String,
        path: Option<String>,
    },
    /// Asks for the models and the reasoning levels the provider offers.
    ListModels {
        provider: String,
    },
    GetDaemonInfo,
    /// Stops every new turn the daemon would start on its own; the turns
    /// that run go on. Every attached client receives the daemon's info.
    PauseDaemon,
    /// Lets the daemon start its own turns again.
    ResumeDaemon,
    Search {
        request: u64,
        query: String,
    },
    /// Asks for the approval rules of a bot.
    ListApprovalRules {
        bot_id: i64,
    },
    /// Gives a bot a rule. This message is the only way a rule is made: no
    /// daemon tool, prompt, or file makes one.
    AddApprovalRule {
        bot_id: i64,
        rule: RuleDraft,
    },
    DeleteApprovalRule {
        rule_id: i64,
    },
    /// Asks for the active memory of a bot: its own entries and the user's.
    ListMemory {
        bot_id: i64,
    },
    /// Adds, corrects, or retires memory entries as a person, all or none.
    /// The change is recorded in the bot's current conversation.
    ChangeMemory {
        bot_id: i64,
        operations: Vec<MemoryOperation>,
    },
    /// Accepts or declines a change of memory a review proposed. An accepted
    /// one applies whole, recorded in the bot's current conversation; a
    /// proposal that names an entry retired or corrected since is refused
    /// and stays stale.
    ResolveMemoryProposal {
        bot_id: i64,
        proposal_id: i64,
        decision: ProposalDecision,
    },
    /// Asks for the skills of a bot, active and archived.
    ListSkills {
        bot_id: i64,
    },
    /// Asks for the versions a skill of a bot had, the oldest first.
    ListSkillHistory {
        bot_id: i64,
        name: String,
    },
    /// Makes an earlier version of a skill the active one, as a person. The
    /// change is recorded in the bot's current conversation.
    RollBackSkill {
        bot_id: i64,
        name: String,
        hash: String,
    },
    /// Gives a bot the skill a folder of this computer holds, as a person. A
    /// skill the scan finds dangerous is imported only when `confirm` is set.
    ImportSkill {
        bot_id: i64,
        folder: String,
        #[serde(default)]
        confirm: bool,
    },
    /// Pins, unpins, archives, or restores a skill, as a person.
    SetSkillState {
        bot_id: i64,
        name: String,
        change: SkillStateChange,
    },
    /// Asks for what the daemon may start on its own for a bot.
    GetHarnessSettings {
        bot_id: i64,
    },
    /// Sets what the daemon may start on its own for a bot, and how much of
    /// it a day. This message is the only way they change: no daemon tool,
    /// prompt, or file changes them. A switch other than `retry` is refused
    /// while no daily limit of turns is set.
    SetHarnessSettings {
        bot_id: i64,
        settings: HarnessSettings,
    },
    /// Asks what a bot's turns consumed during the day, per origin.
    GetConsumption {
        bot_id: i64,
    },
    /// Asks how the turns that loaded a skill went, per version.
    GetSkillFigures {
        bot_id: i64,
        name: String,
    },
    /// Asks how often a bot loads the skills its index lists.
    GetBotSkillFigures {
        bot_id: i64,
    },
    /// Asks for the routines of a bot.
    ListRoutines {
        bot_id: i64,
    },
    /// Creates a routine, as a person, in a conversation of its own. It is
    /// refused while the bot has no daily limit of turns; once created, the
    /// bot's `routine` switch is on.
    CreateRoutine {
        bot_id: i64,
        draft: RoutineDraft,
    },
    /// Pauses or resumes a routine. A routine resumed is next due at its
    /// first occurrence after now: what it missed while paused does not run.
    SetRoutineState {
        routine_id: i64,
        change: RoutineStateChange,
    },
    /// Removes a routine. Its conversation stays.
    DeleteRoutine {
        routine_id: i64,
    },
    /// Runs a routine once now. Its next occurrence does not move.
    RunRoutineNow {
        routine_id: i64,
    },
    /// Asks what the turn that the `UserText` event `event_id` started
    /// changed in the bot's folder.
    GetTurnChanges {
        conversation_id: i64,
        event_id: i64,
    },
    /// Puts files of the bot's folder back as they were before the turn that
    /// the `UserText` event `event_id` started. With no `paths`, every file
    /// that differs is covered; a path that names a folder covers what it
    /// holds. A file changed since the last record of the folder is written
    /// over only when `confirm` is set.
    RestoreCheckpoint {
        conversation_id: i64,
        event_id: i64,
        #[serde(default)]
        paths: Option<Vec<String>>,
        #[serde(default)]
        confirm: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ServerMessage {
    Welcome {
        protocol_version: u32,
        daemon_version: String,
    },
    Bots(Vec<BotSummary>),
    /// A bot was created or changed. Every attached client receives it.
    BotChanged(BotSummary),
    /// Answers the client that created or duplicated a bot, after `BotChanged`.
    BotCreated {
        bot_id: i64,
    },
    /// A bot and its conversations are gone. Every attached client receives it.
    BotDeleted {
        bot_id: i64,
    },
    Conversations {
        bot_id: i64,
        conversations: Vec<ConversationSummary>,
    },
    /// Answers the client that started a conversation.
    ConversationCreated(ConversationSummary),
    /// A conversation was created or got its title. Every attached client receives it.
    ConversationChanged(ConversationSummary),
    ConversationOpened(ConversationSnapshot),
    ConversationEvent {
        conversation_id: i64,
        event: Event,
        #[serde(default)]
        at_ms: i64,
    },
    OlderEvents {
        conversation_id: i64,
        events: Vec<TimedEvent>,
        older: Option<i64>,
    },
    OlderEventsFailed {
        conversation_id: i64,
        message: String,
    },
    /// Answers `RevealEvent` when too many events lie between the event and
    /// the ones the client holds: a part of the history around the event.
    /// `newer` names its last event when later ones exist before the client's.
    EventsWindow {
        conversation_id: i64,
        events: Vec<TimedEvent>,
        older: Option<i64>,
        newer: Option<i64>,
    },
    NewerEvents {
        conversation_id: i64,
        events: Vec<TimedEvent>,
        newer: Option<i64>,
    },
    NewerEventsFailed {
        conversation_id: i64,
        message: String,
    },
    MessageAccepted {
        conversation_id: i64,
    },
    MessageRefused {
        conversation_id: i64,
        message: String,
    },
    ApprovalNotResolved {
        conversation_id: i64,
        approval_id: String,
        message: String,
    },
    QueueChanged {
        conversation_id: i64,
        queue: QueueState,
    },
    Error {
        message: String,
    },
    /// A request was refused because of one of its fields, and nothing was stored.
    InvalidField {
        field: String,
        message: String,
    },
    Preferences(Preferences),
    Incompatible {
        protocol_version: u32,
        daemon_version: String,
    },
    /// The daemon was told to stop and closes every connection next. A client
    /// shows it as stopped and does not start it again on its own.
    Stopping,
    TurnModel {
        conversation_id: i64,
        model: Option<String>,
    },
    BotUpdated {
        bot_id: i64,
    },
    HistoryDeleted {
        bot_id: i64,
        current_conversation_id: i64,
    },
    Providers(Vec<ProviderStatus>),
    ProviderChanged(ProviderStatus),
    /// Answers `ListModels`, and follows every change of what a provider offers.
    ProviderModels(ProviderModels),
    DaemonInfo(DaemonInfo),
    SearchResults(SearchResults),
    /// The approval rules of a bot, the oldest first. Answers
    /// `ListApprovalRules`, and every attached client receives it after a
    /// rule of the bot is added or deleted.
    ApprovalRules {
        bot_id: i64,
        rules: Vec<ApprovalRule>,
        /// The refusals built into the daemon, which apply to every bot on
        /// every level before its rules, in the words a person reads.
        #[serde(default)]
        built_in: Vec<String>,
    },
    /// Answers the client that added a rule, after `ApprovalRules`.
    ApprovalRuleAdded {
        bot_id: i64,
        rule_id: i64,
    },
    /// The active memory of a bot, the oldest first. Answers `ListMemory`,
    /// and every attached client receives it after the memory changes.
    Memory {
        bot_id: i64,
        entries: Vec<MemoryEntry>,
        /// The changes reviews proposed that wait for a person, the oldest
        /// first.
        #[serde(default)]
        proposals: Vec<MemoryProposal>,
    },
    /// The skills of a bot, by name. Answers `ListSkills`, and every
    /// attached client receives it after the skills change.
    Skills {
        bot_id: i64,
        skills: Vec<SkillSummary>,
    },
    /// Answers `ListSkillHistory`.
    SkillHistory {
        bot_id: i64,
        name: String,
        versions: Vec<SkillVersion>,
    },
    /// Answers an `ImportSkill` that was not applied: why, and what the scan
    /// found when that is the reason.
    SkillNotImported {
        bot_id: i64,
        folder: String,
        message: String,
        findings: Vec<SkillFinding>,
    },
    /// What the daemon may start on its own for a bot. Answers
    /// `GetHarnessSettings`, and every attached client receives it after
    /// the settings change.
    HarnessSettings {
        bot_id: i64,
        settings: HarnessSettings,
    },
    /// Answers `GetConsumption`.
    Consumption(Consumption),
    /// Answers `GetSkillFigures`.
    SkillFigures(SkillFigures),
    /// Answers `GetBotSkillFigures`.
    BotSkillFigures(BotSkillFigures),
    /// The routines of a bot, the oldest first. Answers `ListRoutines`.
    Routines {
        bot_id: i64,
        routines: Vec<Routine>,
    },
    /// A routine was created or changed, or one of its runs started or
    /// ended. Every attached client receives it.
    RoutineChanged(Routine),
    /// Answers the client that created a routine, after `RoutineChanged`.
    RoutineCreated {
        routine_id: i64,
    },
    /// A routine is gone. Every attached client receives it.
    RoutineDeleted {
        bot_id: i64,
        routine_id: i64,
    },
    /// Answers `GetTurnChanges`.
    TurnChanges(TurnChanges),
    /// Answers the client whose restore was applied, after the
    /// `CheckpointRestored` event `restore_event_id`.
    RestoreApplied {
        conversation_id: i64,
        event_id: i64,
        restore_event_id: i64,
    },
    /// Answers a `RestoreCheckpoint` that was not applied. `conflicts` lists
    /// the files changed since the last record of the folder.
    RestoreRefused {
        conversation_id: i64,
        event_id: i64,
        cause: RestoreRefusal,
        message: String,
        #[serde(default)]
        conflicts: Vec<String>,
    },
    /// The goal of a conversation changed: every client attached to the
    /// conversation receives it. `None` once it was taken away.
    GoalChanged {
        conversation_id: i64,
        goal: Option<Goal>,
    },
    /// Answers a `SetGoal`, `ResumeGoal`, or `ClearGoal` that was not applied.
    GoalRefused {
        conversation_id: i64,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSummary {
    pub id: i64,
    pub bot_id: i64,
    pub title: Option<String>,
    pub created_at_ms: i64,
    pub last_activity_ms: i64,
    /// The conversation that delegated to this one, while it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_conversation_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedEvent {
    #[serde(default)]
    pub id: i64,
    pub at_ms: i64,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSnapshot {
    pub conversation: ConversationSummary,
    pub events: Vec<TimedEvent>,
    #[serde(default)]
    pub older: Option<i64>,
    #[serde(default)]
    pub draft: String,
    pub turn_active: bool,
    pub pending_approvals: Vec<String>,
    #[serde(default)]
    pub queue: QueueState,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub turn_model: Option<Option<String>>,
    /// What the agent reported the last turn that ended consumed. `None`
    /// when it reported nothing, or when no turn ended yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsage>,
    /// The goal of the conversation, active, paused, or met.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<Goal>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueState {
    pub messages: Vec<QueuedMessage>,
    pub paused: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: i64,
    pub text: String,
    /// Who wrote the message: a person, or the daemon on its own.
    #[serde(default)]
    pub origin: TurnOrigin,
    /// The delegated conversation whose end this message tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_conversation_id: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(turn_model: Option<Option<String>>) -> ConversationSnapshot {
        ConversationSnapshot {
            conversation: ConversationSummary {
                id: 1,
                bot_id: 1,
                title: None,
                created_at_ms: 0,
                last_activity_ms: 0,
                parent_conversation_id: None,
            },
            events: Vec::new(),
            older: None,
            draft: String::new(),
            turn_active: turn_model.is_some(),
            pending_approvals: Vec::new(),
            queue: QueueState::default(),
            turn_model,
            usage: None,
            goal: None,
        }
    }

    #[test]
    fn a_snapshot_tells_the_default_model_of_a_turn_from_no_turn() {
        for turn_model in [None, Some(None), Some(Some("opus".to_owned()))] {
            let sent = snapshot(turn_model);
            let wire = serde_json::to_string(&sent).unwrap();
            assert_eq!(
                serde_json::from_str::<ConversationSnapshot>(&wire).unwrap(),
                sent
            );
        }
    }

    #[test]
    fn a_snapshot_from_an_older_daemon_has_no_turn_model() {
        let wire = r#"{"conversation":{"id":1,"bot_id":1,"title":null,"created_at_ms":0,
            "last_activity_ms":0},"events":[],"turn_active":true,"pending_approvals":[]}"#;
        let read: ConversationSnapshot = serde_json::from_str(wire).unwrap();
        assert_eq!(read.turn_model, None);
        assert!(read.turn_active);
        assert_eq!(read.older, None);
        assert_eq!(read.draft, "");
    }

    #[test]
    fn a_sign_in_from_an_older_client_names_no_method() {
        let read: ClientMessage =
            serde_json::from_str(r#"{"type":"sign_in","data":{"provider":"claude"}}"#).unwrap();
        assert_eq!(
            read,
            ClientMessage::SignIn {
                provider: "claude".to_owned(),
                method: None,
            }
        );
    }

    #[test]
    fn a_page_of_events_carries_the_time_of_each_and_where_older_ones_start() {
        let sent = ServerMessage::OlderEvents {
            conversation_id: 3,
            events: vec![TimedEvent {
                id: 40,
                at_ms: 1_700_000_000_000,
                event: Event::user_text("hi".to_owned()),
            }],
            older: Some(41),
        };
        let wire = serde_json::to_string(&sent).unwrap();
        assert_eq!(
            wire,
            r#"{"type":"older_events","data":{"conversation_id":3,"events":[{"id":40,"at_ms":1700000000000,"event":{"type":"user_text","data":"hi"}}],"older":41}}"#
        );
        assert_eq!(serde_json::from_str::<ServerMessage>(&wire).unwrap(), sent);
    }
}
