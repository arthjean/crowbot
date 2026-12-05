//! EP-009 of the harness PRD: delegation, through the real daemon and the
//! scripted agent. A bot hands a goal to a conversation of its own or of
//! another bot, which only a person allows; the child runs under its own
//! bot's level, without `delegate`, `schedule`, or `memory`; its result, a
//! value checked against the schema of the call, its last message, or how
//! it ended, comes back to the parent's queue; and one message stops the
//! parent with every child.

use std::time::{Duration, Instant};

use crowbot_protocol::{
    ApprovalClosure, ApprovalDecision, ApprovalReason, BotPatch, BotState, ClientMessage,
    ConversationSnapshot, Event, HarnessSettings, Interruption, PermissionLevel, QueueState,
    ServerMessage, TurnEnd, TurnOrigin, UserMessage,
};
use serde_json::{Value, json};

use crate::support::{Client, Daemon, NO_SKILL_SECTION};

#[allow(dead_code)]
#[path = "../../src/delegation/limits.rs"]
mod limits;

use limits::{
    CORRECTIONS, DELEGATION_CORRECTION, DELEGATION_DEPTH, DELEGATION_OPENING, DELEGATION_RETURN,
    RUNNING_CHILDREN,
};

/// How long a test waits for something that must not happen.
const QUIET: Duration = Duration::from_millis(1_500);

async fn bot(client: &mut Client, name: &str) -> (i64, i64) {
    let bot = client.new_bot(name).await;
    client.open(bot.current_conversation_id).await;
    (bot.bot.id, bot.current_conversation_id)
}

async fn until_settings(client: &mut Client, bot_id: i64) -> HarnessSettings {
    client
        .until(|message| match message {
            ServerMessage::HarnessSettings {
                bot_id: about,
                settings,
            } if about == bot_id => Some(settings),
            ServerMessage::Error { message } => panic!("refused: {message}"),
            _ => None,
        })
        .await
}

async fn settings(client: &mut Client, bot_id: i64) -> HarnessSettings {
    client
        .send(ClientMessage::GetHarnessSettings { bot_id })
        .await;
    until_settings(client, bot_id).await
}

/// Sets the bot's daily limit of turns, or takes it away.
async fn limit(client: &mut Client, bot_id: i64, daily: Option<u32>) {
    let settings = HarnessSettings {
        daily_turn_limit: daily,
        ..settings(client, bot_id).await
    };
    client
        .send(ClientMessage::SetHarnessSettings { bot_id, settings })
        .await;
    assert_eq!(until_settings(client, bot_id).await, settings);
}

/// Turns the bot's switch of delegated turns off, as its owner may.
async fn delegation_off(client: &mut Client, bot_id: i64) {
    let mut settings = settings(client, bot_id).await;
    settings.switches.delegation = false;
    client
        .send(ClientMessage::SetHarnessSettings { bot_id, settings })
        .await;
    assert_eq!(until_settings(client, bot_id).await, settings);
}

async fn level(client: &mut Client, bot_id: i64, level: PermissionLevel) {
    client
        .update_bot(
            bot_id,
            BotPatch {
                permission_level: Some(level),
                ..BotPatch::default()
            },
        )
        .await;
}

fn event_of(message: ServerMessage, conversation: i64) -> Option<Event> {
    match message {
        ServerMessage::ConversationEvent {
            conversation_id,
            event,
            ..
        } if conversation_id == conversation => Some(event),
        _ => None,
    }
}

async fn until_request(client: &mut Client, conversation: i64) -> (String, String) {
    client
        .until(|message| match event_of(message, conversation) {
            Some(Event::ApprovalRequested { id, target, .. }) => {
                Some((id, target.unwrap_or_default()))
            }
            _ => None,
        })
        .await
}

async fn answer(client: &mut Client, conversation: i64, approval_id: String) {
    client
        .send(ClientMessage::ResolveApproval {
            conversation_id: conversation,
            approval_id,
            decision: ApprovalDecision::Allowed,
        })
        .await;
}

/// Reads until a turn of the conversation ends: its reply and its end.
async fn until_turn(client: &mut Client, conversation: i64) -> (String, Event) {
    let mut reply = String::new();
    loop {
        match event_of(client.next().await, conversation) {
            Some(Event::MessageText(text)) => reply.push_str(&text),
            Some(event) if event.ends_turn() => return (reply, event),
            _ => {}
        }
    }
}

fn delegate_call(arguments: &Value) -> String {
    format!("mcpcall delegate {arguments}")
}

/// The parent calls `delegate`, a person allows it, and the parent's turn
/// ends: the child's id, and the approval's target.
async fn delegate(client: &mut Client, parent: i64, arguments: Value) -> (i64, String) {
    client.say(parent, &delegate_call(&arguments)).await;
    let (approval, target) = until_request(client, parent).await;
    answer(client, parent, approval).await;
    let mut child = None;
    let mut reply = String::new();
    loop {
        match event_of(client.next().await, parent) {
            Some(Event::DelegationStarted {
                child_conversation_id,
                ..
            }) => child = Some(child_conversation_id),
            Some(Event::MessageText(text)) => reply.push_str(&text),
            Some(event) if event.ends_turn() => break,
            _ => {}
        }
    }
    assert!(reply.contains("call=Done: the conversation"), "{reply}");
    (child.expect("the delegation started"), target)
}

/// The parent, on Full access, calls `delegate`, which the level allows
/// with no client answering; the parent's turn ends: the child's id.
async fn delegate_at_once(client: &mut Client, parent: i64, arguments: Value) -> i64 {
    client.say(parent, &delegate_call(&arguments)).await;
    let mut child = None;
    let mut reply = String::new();
    let mut resolved = None;
    loop {
        match event_of(client.next().await, parent) {
            Some(Event::ApprovalRequested { .. }) => {}
            Some(Event::ApprovalResolved {
                decision, reason, ..
            }) => resolved = Some((decision, reason)),
            Some(Event::DelegationStarted {
                child_conversation_id,
                ..
            }) => child = Some(child_conversation_id),
            Some(Event::MessageText(text)) => reply.push_str(&text),
            Some(event) if event.ends_turn() => break,
            _ => {}
        }
    }
    assert_eq!(
        resolved,
        Some((
            ApprovalDecision::Allowed,
            Some(ApprovalReason::PermissionLevel)
        ))
    );
    assert!(reply.contains("call=Done: the conversation"), "{reply}");
    assert!(!reply.contains("The user allowed"), "{reply}");
    child.expect("the delegation started")
}

/// Reads until the parent starts the turn a delegation's result is, and
/// returns its text.
async fn until_result(client: &mut Client, parent: i64) -> String {
    client
        .until(|message| match event_of(message, parent) {
            Some(Event::UserText(UserMessage {
                text,
                origin: TurnOrigin::Delegation,
                ..
            })) => Some(text),
            _ => None,
        })
        .await
}

/// The text of each turn of origin `Delegation` of a snapshot.
fn delegated_texts(snapshot: &ConversationSnapshot) -> Vec<String> {
    snapshot
        .events
        .iter()
        .filter_map(|timed| match &timed.event {
            Event::UserText(UserMessage {
                text,
                origin: TurnOrigin::Delegation,
                ..
            }) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// Opens the conversation until it holds no running turn.
async fn settled(client: &mut Client, conversation: i64) -> ConversationSnapshot {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let snapshot = client.open(conversation).await;
        if !snapshot.turn_active || Instant::now() > deadline {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Opens the conversation and waits until its agent thinks: the thought
/// may come before the client opens it, in its snapshot, or after.
async fn until_thinking(client: &mut Client, conversation: i64) {
    let snapshot = client.open(conversation).await;
    if snapshot
        .events
        .iter()
        .any(|timed| matches!(timed.event, Event::ThoughtText(_)))
    {
        return;
    }
    client
        .until(|message| match event_of(message, conversation) {
            Some(Event::ThoughtText(_)) => Some(()),
            _ => None,
        })
        .await;
}

/// Whether a message that matches arrives within `patience`.
async fn arrives_within<T>(
    client: &mut Client,
    patience: Duration,
    mut pick: impl FnMut(ServerMessage) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + patience;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match client.next_within(left).await {
            Some(message) => {
                if let Some(found) = pick(message) {
                    return Some(found);
                }
            }
            None => return None,
        }
    }
    None
}

#[tokio::test]
async fn a_person_allows_a_delegation_whose_value_comes_back_to_the_parent() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let before = settings(&mut client, bot_id).await;
    let goal = r#"mcpcall delegation_result {"value":{"count":3}}"#;
    let arguments = json!({ "task": goal, "context": "The folder holds notes." });
    client.say(parent, &delegate_call(&arguments)).await;
    let (approval, target) = until_request(&mut client, parent).await;
    assert!(
        target.starts_with("Delegate a task to a new conversation of this bot."),
        "{target}"
    );
    assert!(target.contains("permission level: Ask first"), "{target}");
    assert!(!target.contains("start delegated turns"), "{target}");
    assert!(
        target.contains("Context:\nThe folder holds notes."),
        "{target}"
    );
    assert!(target.ends_with(&format!("Goal:\n{goal}")), "{target}");
    assert_eq!(client.conversations(bot_id).await.len(), 1);
    answer(&mut client, parent, approval).await;
    let child = client
        .until(|message| match event_of(message, parent) {
            Some(Event::DelegationStarted {
                child_conversation_id,
                bot_id: of,
                ..
            }) if of == bot_id => Some(child_conversation_id),
            _ => None,
        })
        .await;
    let (reply, _) = until_turn(&mut client, parent).await;
    assert!(reply.contains("call=Done: the conversation"), "{reply}");
    assert!(!reply.contains("The user allowed"), "{reply}");
    // The value comes back as a message of origin `Delegation`.
    let result = until_result(&mut client, parent).await;
    assert!(result.starts_with(DELEGATION_RETURN), "{result}");
    assert!(
        result.contains(&format!(
            "<delegation-result conversation=\"{child}\" status=\"value\">"
        )),
        "{result}"
    );
    assert!(result.contains(r#"{"count":3}"#), "{result}");
    until_turn(&mut client, parent).await;
    let snapshot = client.open(parent).await;
    assert_eq!(delegated_texts(&snapshot).len(), 1);
    // Allowing it changed no switch.
    assert_eq!(settings(&mut client, bot_id).await, before);
    let listed = client.conversations(bot_id).await;
    let summary = listed.iter().find(|summary| summary.id == child).unwrap();
    assert_eq!(summary.parent_conversation_id, Some(parent));
    assert_eq!(client.bot(bot_id).await.current_conversation_id, parent);
    // The child's goal was a message of origin `Delegation`, with the context.
    let child_snapshot = settled(&mut client, child).await;
    let tasks = delegated_texts(&child_snapshot);
    assert_eq!(tasks.len(), 1, "{tasks:?}");
    assert!(tasks[0].starts_with(DELEGATION_OPENING), "{}", tasks[0]);
    assert!(tasks[0].contains("The folder holds notes."), "{}", tasks[0]);
    assert!(tasks[0].ends_with(goal), "{}", tasks[0]);
}

#[tokio::test]
async fn a_goal_that_cannot_start_waits_in_the_child_s_queue_with_its_origin() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    client.send(ClientMessage::PauseDaemon).await;
    let (child, _) = delegate(&mut client, parent, json!({ "task": "say done" })).await;
    let child_snapshot = settled(&mut client, child).await;
    assert!(child_snapshot.queue.paused);
    let queued = &child_snapshot.queue.messages;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].origin, TurnOrigin::Delegation);
    assert!(queued[0].text.ends_with("say done"), "{}", queued[0].text);
    // The parent hears that the goal did not start, in its own queue: a
    // paused daemon starts no turn of its own there either.
    let parent_snapshot = client.open(parent).await;
    let returned = &parent_snapshot.queue.messages;
    assert_eq!(returned.len(), 1, "{returned:?}");
    assert_eq!(returned[0].origin, TurnOrigin::Delegation);
    assert_eq!(returned[0].child_conversation_id, Some(child));
    assert!(
        returned[0]
            .text
            .contains("It did not start: Crow Bot is paused."),
        "{}",
        returned[0].text
    );
}

#[tokio::test]
async fn two_bots_with_no_daily_limit_delegate() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (ada, parent) = bot(&mut client, "Ada").await;
    let bea = client.new_bot("Bea").await.bot.id;
    for bot_id in [ada, bea] {
        assert_eq!(settings(&mut client, bot_id).await.daily_turn_limit, None);
    }
    let (child, target) = delegate(
        &mut client,
        parent,
        json!({ "task": "say done", "bot": "bea" }),
    )
    .await;
    assert!(
        target.contains("new conversation of the bot \u{201c}Bea\u{201d}"),
        "{target}"
    );
    assert!(target.contains("permission level: Ask first"), "{target}");
    assert!(
        client
            .conversations(bea)
            .await
            .iter()
            .any(|summary| summary.id == child)
    );
}

#[tokio::test]
async fn a_child_of_another_bot_runs_on_that_bot_s_level_and_asks_its_clients() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (ada, parent) = bot(&mut client, "Ada").await;
    let bea = client.new_bot("Bea").await.bot.id;
    for bot_id in [ada, bea] {
        limit(&mut client, bot_id, Some(50)).await;
    }
    // Bea asks first; Ada, the bot that delegates, has Full access, so
    // her call needs no person.
    level(&mut client, ada, PermissionLevel::FullAccess).await;
    let before = [
        settings(&mut client, ada).await,
        settings(&mut client, bea).await,
    ];
    let child = delegate_at_once(
        &mut client,
        parent,
        json!({ "task": "ask echo hi", "bot": "bea" }),
    )
    .await;
    let after = [
        settings(&mut client, ada).await,
        settings(&mut client, bea).await,
    ];
    assert_eq!(after, before);
    let summary = client
        .conversations(bea)
        .await
        .into_iter()
        .find(|summary| summary.id == child)
        .expect("the child is Bea's");
    assert_eq!(summary.parent_conversation_id, Some(parent));
    // The child's request waits for a person, as a request of the child's
    // conversation, whatever the parent's level.
    let snapshot = client.open(child).await;
    let approval = match snapshot.pending_approvals.first() {
        Some(approval) => approval.clone(),
        None => until_request(&mut client, child).await.0,
    };
    assert_eq!(client.bot(bea).await.state, BotState::Waiting);
    answer(&mut client, child, approval).await;
    let result = until_result(&mut client, parent).await;
    assert!(
        result.contains("of the bot \u{201c}Bea\u{201d}"),
        "{result}"
    );
}

#[tokio::test]
async fn a_child_lists_no_delegate_schedule_or_memory_and_cannot_delegate() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let listing = client.ask(parent, "mcp tools/list").await;
    assert!(listing.contains("\"delegate\""), "{listing}");
    assert!(!listing.contains("\"delegation_result\""), "{listing}");
    delegate(&mut client, parent, json!({ "task": "mcp tools/list" })).await;
    let tools = until_result(&mut client, parent).await;
    assert!(tools.contains("\"delegation_result\""), "{tools}");
    for absent in ["\"delegate\"", "\"schedule\"", "\"memory\""] {
        assert!(!tools.contains(absent), "{absent}: {tools}");
    }
    until_turn(&mut client, parent).await;
    let nested = delegate_call(&json!({ "task": "say deeper" }));
    delegate(&mut client, parent, json!({ "task": nested })).await;
    let refused = until_result(&mut client, parent).await;
    assert!(
        refused.contains(&format!(
            "the depth limit of delegation is {DELEGATION_DEPTH}"
        )),
        "{refused}"
    );
    assert_eq!(client.conversations(bot_id).await.len(), 3);
}

#[tokio::test]
async fn a_child_of_a_bot_with_no_skill_gets_no_skills_section() {
    let daemon = Daemon::start_with_system_prompt();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    // The parent's session, of kind `Conversation`, has the section.
    let config = client.ask(parent, "config").await;
    assert!(config.contains(NO_SKILL_SECTION), "{config}");
    delegate(&mut client, parent, json!({ "task": "config" })).await;
    let reported = until_result(&mut client, parent).await;
    assert!(reported.contains("system=["), "{reported}");
    assert!(!reported.contains("## Skills"), "{reported}");
}

#[tokio::test]
async fn a_parent_with_its_limit_of_children_running_delegates_no_more() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    for _ in 0..RUNNING_CHILDREN {
        delegate(&mut client, parent, json!({ "task": "ponder working" })).await;
    }
    client
        .say(parent, &delegate_call(&json!({ "task": "say one more" })))
        .await;
    let mut asked = false;
    let reply = loop {
        match event_of(client.next().await, parent) {
            Some(Event::ApprovalRequested { .. }) => asked = true,
            Some(Event::MessageText(text)) => break text,
            _ => {}
        }
    };
    assert!(!asked);
    assert!(
        reply.contains(&format!("the limit of {RUNNING_CHILDREN}")),
        "{reply}"
    );
}

#[tokio::test]
async fn a_bot_that_does_not_exist_fails_before_any_request() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    client
        .say(
            parent,
            &delegate_call(&json!({ "task": "say hi", "bot": "Nobody" })),
        )
        .await;
    let mut asked = false;
    let reply = loop {
        match event_of(client.next().await, parent) {
            Some(Event::ApprovalRequested { .. }) => asked = true,
            Some(Event::MessageText(text)) => break text,
            _ => {}
        }
    };
    assert!(!asked);
    assert!(
        reply.contains("No bot is named \u{201c}Nobody\u{201d}"),
        "{reply}"
    );
}

#[tokio::test]
async fn a_result_waits_for_the_parent_s_running_turn_to_end() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let (child, _) = delegate(&mut client, parent, json!({ "task": "stream 10 100" })).await;
    client.say(parent, "stream 80 100").await;
    let mut ended = false;
    let queued: QueueState = client
        .until(|message| match message {
            ServerMessage::QueueChanged {
                conversation_id,
                queue,
            } if conversation_id == parent && !queue.messages.is_empty() => Some(queue),
            message => {
                match event_of(message, parent) {
                    Some(Event::UserText(UserMessage {
                        origin: TurnOrigin::Delegation,
                        ..
                    })) => panic!("the result started a turn beside the running one"),
                    Some(event) if event.ends_turn() => ended = true,
                    _ => {}
                }
                None
            }
        })
        .await;
    assert!(!ended, "the parent's turn ended before the result arrived");
    assert_eq!(queued.messages.len(), 1);
    assert_eq!(queued.messages[0].origin, TurnOrigin::Delegation);
    assert_eq!(queued.messages[0].child_conversation_id, Some(child));
    assert!(
        queued.messages[0].text.contains("unstructured"),
        "{}",
        queued.messages[0].text
    );
    let (_, end) = until_turn(&mut client, parent).await;
    assert_eq!(end, Event::TurnEnded(TurnEnd::Completed));
    let result = until_result(&mut client, parent).await;
    assert!(
        result.contains(&format!("conversation=\"{child}\"")),
        "{result}"
    );
}

const SCHEMA: &str =
    r#"{"type":"object","properties":{"count":{"type":"integer"}},"required":["count"]}"#;

async fn delegate_with_schema(daemon: &Daemon, correction: &str) -> (Client, i64, i64) {
    std::fs::write(daemon.harness_file("correction"), correction).unwrap();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    let (child, target) = delegate(
        &mut client,
        parent,
        json!({
            "task": r#"mcpcall delegation_result {"value":{"count":"three"}}"#,
            "schema": schema,
        }),
    )
    .await;
    assert!(target.contains(&format!("must fit: {SCHEMA}")), "{target}");
    (client, parent, child)
}

#[tokio::test]
async fn a_value_that_does_not_fit_gets_one_message_and_a_second_chance() {
    let daemon = Daemon::start();
    let (mut client, parent, child) = delegate_with_schema(
        &daemon,
        r#"mcpcall delegation_result {"value":{"count":3}}"#,
    )
    .await;
    let result = until_result(&mut client, parent).await;
    assert!(result.contains("which fits your schema"), "{result}");
    assert!(result.contains(r#"{"count":3}"#), "{result}");
    let child_snapshot = settled(&mut client, child).await;
    let turns = delegated_texts(&child_snapshot);
    assert_eq!(turns.len(), 1 + CORRECTIONS as usize, "{turns:?}");
    assert!(turns[1].starts_with(DELEGATION_CORRECTION), "{}", turns[1]);
    assert!(
        turns[1].contains("`/count`: expected integer, found string."),
        "{}",
        turns[1]
    );
}

#[tokio::test]
async fn a_second_value_that_does_not_fit_comes_back_marked_invalid() {
    let daemon = Daemon::start();
    let (mut client, parent, child) = delegate_with_schema(
        &daemon,
        r#"mcpcall delegation_result {"value":{"total":3}}"#,
    )
    .await;
    let result = until_result(&mut client, parent).await;
    assert!(result.contains("status=\"invalid\""), "{result}");
    assert!(result.contains("does not fit your schema"), "{result}");
    assert!(result.contains("the field `count` is missing"), "{result}");
    assert!(result.contains(r#"{"total":3}"#), "{result}");
    let child_snapshot = settled(&mut client, child).await;
    assert_eq!(
        delegated_texts(&child_snapshot).len(),
        1 + CORRECTIONS as usize
    );
}

#[tokio::test]
async fn a_child_that_gives_no_value_returns_its_last_message() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    delegate(&mut client, parent, json!({ "task": "say three files" })).await;
    let result = until_result(&mut client, parent).await;
    assert!(result.contains("status=\"unstructured\""), "{result}");
    assert!(
        result.contains("without calling delegation_result"),
        "{result}"
    );
    assert!(
        result.contains("\nthree files\n</delegation-result>"),
        "{result}"
    );
}

#[tokio::test]
async fn a_child_that_fails_or_is_stopped_returns_that_end() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    delegate(&mut client, parent, json!({ "task": "fail auth" })).await;
    let failed = until_result(&mut client, parent).await;
    assert!(
        failed.contains("It failed: its provider needs a sign-in"),
        "{failed}"
    );
    until_turn(&mut client, parent).await;
    let (child, _) = delegate(&mut client, parent, json!({ "task": "ponder slowly" })).await;
    until_thinking(&mut client, child).await;
    client
        .send(ClientMessage::StopTurn {
            conversation_id: child,
        })
        .await;
    let stopped = until_result(&mut client, parent).await;
    assert!(
        stopped.contains("It was stopped before it ended."),
        "{stopped}"
    );
}

#[tokio::test]
async fn a_stop_of_the_parent_s_turn_leaves_its_children_running() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let (child, _) = delegate(&mut client, parent, json!({ "task": "ponder working" })).await;
    client.say(parent, "ponder waiting").await;
    client
        .until(|message| match event_of(message, parent) {
            Some(Event::ThoughtText(_)) => Some(()),
            _ => None,
        })
        .await;
    client
        .send(ClientMessage::StopTurn {
            conversation_id: parent,
        })
        .await;
    let (_, end) = until_turn(&mut client, parent).await;
    assert_eq!(end, Event::TurnEnded(TurnEnd::Cancelled));
    tokio::time::sleep(QUIET).await;
    assert!(client.open(child).await.turn_active);
}

#[tokio::test]
async fn one_message_stops_the_parent_and_every_child() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let mut children = Vec::new();
    for _ in 0..2 {
        let (child, _) = delegate(&mut client, parent, json!({ "task": "ask echo hi" })).await;
        children.push(child);
    }
    for child in &children {
        let snapshot = client.open(*child).await;
        if snapshot.pending_approvals.is_empty() {
            until_request(&mut client, *child).await;
        }
    }
    client.say(parent, "ponder waiting").await;
    client
        .until(|message| match event_of(message, parent) {
            Some(Event::ThoughtText(_)) => Some(()),
            _ => None,
        })
        .await;
    client
        .send(ClientMessage::StopTree {
            conversation_id: parent,
        })
        .await;
    let mut parent_ended = false;
    let mut closed = Vec::new();
    let mut ended = Vec::new();
    while !parent_ended || closed.len() < 2 || ended.len() < 2 {
        let ServerMessage::ConversationEvent {
            conversation_id,
            event,
            ..
        } = client.next().await
        else {
            continue;
        };
        match event {
            Event::ApprovalClosed { reason, .. } if children.contains(&conversation_id) => {
                assert_eq!(reason, ApprovalClosure::Cancelled);
                closed.push(conversation_id);
            }
            event if event.ends_turn() && conversation_id == parent => parent_ended = true,
            event if event.ends_turn() && children.contains(&conversation_id) => {
                ended.push(conversation_id);
            }
            _ => {}
        }
    }
    // What the children return waits for a person: the parent starts no
    // turn of it.
    let deadline = Instant::now() + Duration::from_secs(20);
    let held = loop {
        let snapshot = client.open(parent).await;
        if snapshot.queue.messages.len() == 2 || Instant::now() > deadline {
            break snapshot;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(held.queue.paused);
    assert!(
        held.queue
            .messages
            .iter()
            .all(|message| message.text.contains("It was stopped before it ended.")),
        "{:?}",
        held.queue.messages
    );
    let started = arrives_within(&mut client, QUIET, |message| {
        match event_of(message, parent) {
            Some(Event::UserText(UserMessage {
                origin: TurnOrigin::Delegation,
                ..
            })) => Some(()),
            _ => None,
        }
    })
    .await;
    assert!(started.is_none());
}

#[tokio::test]
async fn a_child_running_when_the_daemon_restarts_returns_as_interrupted() {
    let mut daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let (child, _) = delegate(&mut client, parent, json!({ "task": "ponder working" })).await;
    until_thinking(&mut client, child).await;
    drop(client);
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    let child_snapshot = client.open(child).await;
    assert_eq!(
        child_snapshot.events.last().map(|timed| &timed.event),
        Some(&Event::TurnInterrupted {
            cause: Interruption::DaemonRestarted
        })
    );
    let parent_snapshot = client.open(parent).await;
    let returned = &parent_snapshot.queue.messages;
    assert_eq!(returned.len(), 1, "{returned:?}");
    assert_eq!(returned[0].origin, TurnOrigin::Delegation);
    assert_eq!(returned[0].child_conversation_id, Some(child));
    assert!(
        returned[0].text.contains("Crow Bot restarted while it ran"),
        "{}",
        returned[0].text
    );
    // A restart starts nothing on its own: the queue waits for a person.
    assert!(parent_snapshot.queue.paused);
}

/// A daemon told to stop, as a service restart does, ends the child's turn
/// itself: the parent reads a restart, not a stop a person asked for.
#[cfg(unix)]
#[tokio::test]
async fn a_child_running_when_the_daemon_is_told_to_stop_returns_as_interrupted() {
    let mut daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let (child, _) = delegate(&mut client, parent, json!({ "task": "ponder working" })).await;
    until_thinking(&mut client, child).await;
    drop(client);
    daemon.signal(libc::SIGTERM);
    daemon
        .wait_exit(Duration::from_secs(10))
        .expect("the daemon stops");
    daemon.spawn();
    let mut client = daemon.client().await;
    let parent_snapshot = client.open(parent).await;
    let returned = &parent_snapshot.queue.messages;
    assert_eq!(returned.len(), 1, "{returned:?}");
    assert_eq!(returned[0].child_conversation_id, Some(child));
    assert!(
        returned[0].text.contains("Crow Bot restarted while it ran"),
        "{}",
        returned[0].text
    );
    assert!(parent_snapshot.queue.paused);
}

#[tokio::test]
async fn the_children_of_a_deleted_parent_remain_with_no_parent() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (ada, parent) = bot(&mut client, "Ada").await;
    let bea = client.new_bot("Bea").await.bot.id;
    for bot_id in [ada, bea] {
        limit(&mut client, bot_id, Some(50)).await;
    }
    let (child, _) = delegate(
        &mut client,
        parent,
        json!({ "task": "say done", "bot": "Bea" }),
    )
    .await;
    until_result(&mut client, parent).await;
    until_turn(&mut client, parent).await;
    client.send(ClientMessage::DeleteBot { bot_id: ada }).await;
    client
        .until(|message| match message {
            ServerMessage::BotDeleted { bot_id } if bot_id == ada => Some(()),
            _ => None,
        })
        .await;
    let summary = client
        .conversations(bea)
        .await
        .into_iter()
        .find(|summary| summary.id == child)
        .expect("the child remains");
    assert_eq!(summary.parent_conversation_id, None);
    let snapshot = client.open(child).await;
    assert_eq!(delegated_texts(&snapshot).len(), 1);
}

#[tokio::test]
async fn a_child_whose_bot_is_deleted_tells_its_parent() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (ada, parent) = bot(&mut client, "Ada").await;
    let bea = client.new_bot("Bea").await.bot.id;
    for bot_id in [ada, bea] {
        limit(&mut client, bot_id, Some(50)).await;
    }
    let (child, _) = delegate(
        &mut client,
        parent,
        json!({ "task": "ponder working", "bot": "Bea" }),
    )
    .await;
    until_thinking(&mut client, child).await;
    client.send(ClientMessage::DeleteBot { bot_id: bea }).await;
    let result = until_result(&mut client, parent).await;
    // The child ends because its bot goes: the parent reads that, not a
    // stop a person asked for.
    assert!(
        result.contains("It failed: its bot was deleted."),
        "{result}"
    );
}

#[tokio::test]
async fn opening_a_delegated_conversation_starts_no_session() {
    let mut daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, parent) = bot(&mut client, "Ada").await;
    limit(&mut client, bot_id, Some(50)).await;
    let arguments = json!({ "task": "say done", "context": "" });
    let (child, _) = delegate(&mut client, parent, arguments).await;
    until_result(&mut client, parent).await;
    until_turn(&mut client, parent).await;
    // A daemon that starts again holds no session of the child.
    drop(client);
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    crate::warm::opens_without_a_session(&daemon, &mut client, child).await;
}

/// US-007 of the autonomy PRD: a Delegation switch its owner turned off,
/// the caller's or the target's, refuses `delegate` before any request,
/// naming that bot; no tool turns it on.
#[tokio::test]
async fn a_delegation_switch_turned_off_refuses_the_call_before_any_request() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (ada, parent) = bot(&mut client, "Ada").await;
    let bea = client.new_bot("Bea").await.bot.id;
    level(&mut client, ada, PermissionLevel::FullAccess).await;
    for (off, named) in [(bea, "Bea"), (ada, "Ada")] {
        delegation_off(&mut client, off).await;
        let before = settings(&mut client, off).await;
        client
            .say(
                parent,
                &delegate_call(&json!({ "task": "say done", "bot": "bea" })),
            )
            .await;
        let mut asked = false;
        let mut reply = String::new();
        loop {
            match event_of(client.next().await, parent) {
                Some(Event::ApprovalRequested { .. }) => asked = true,
                Some(Event::MessageText(text)) => reply.push_str(&text),
                Some(event) if event.ends_turn() => break,
                _ => {}
            }
        }
        assert!(!asked, "{named}");
        assert!(
            reply.contains(&format!(
                "Delegation is off for {named}: its owner turned the Delegation switch off. Tell the user, who can turn it on in that bot's Autonomy page."
            )),
            "{reply}"
        );
        assert!(reply.contains("failed=true"), "{reply}");
        assert_eq!(settings(&mut client, off).await, before);
    }
    assert_eq!(client.conversations(bea).await.len(), 1);
}

/// US-006 and US-007 of the autonomy PRD: the descriptions of `schedule`
/// and `delegate` say the level answers them, not that the user must allow
/// the call.
#[tokio::test]
async fn schedule_and_delegate_say_the_level_answers_them() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, conversation) = bot(&mut client, "Ada").await;
    let listing = client.ask(conversation, "mcp tools/list").await;
    let start = listing.find('{').unwrap_or_default();
    let tools: Value = serde_json::from_str(&listing[start..]).unwrap();
    for name in ["schedule", "delegate"] {
        let description = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .and_then(|tool| tool["description"].as_str())
            .unwrap_or_else(|| panic!("no {name} in {listing}"));
        assert!(
            description.contains(
                "On Full access it applies at once; on Ask first it waits until a person allows it."
            ),
            "{description}"
        );
        for gone in ["the user allows", "The user reads", "wait until the user"] {
            assert!(!description.contains(gone), "{description}");
        }
    }
}
