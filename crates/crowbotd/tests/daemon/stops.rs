//! EP-007 of the parity PRD: the guard holds where it can and tells the
//! agent why it stopped. A daemon tool over a turn's budget does not run, a
//! turn that asks for a summary runs no tool, a running tool call keeps a
//! routine's turn alive, and the note of the next message tells why the last
//! turn was stopped. The scripted agent plays the summary with the command
//! of the file `budget` (`FAKE_AGENT_BUDGET`).

use std::time::{Duration, Instant};

use crowbot_protocol::{
    ApprovalDecision, ApprovalReason, BotPatch, ClientMessage, Event, HarnessSettings,
    Interruption, MemoryEntry, RoutineDraft, Schedule, ServerMessage, TurnEnd, TurnOrigin,
    TurnSwitches, UserMessage,
};
use serde_json::json;

use crate::support::{Client, Daemon};

use crate::turns::limits::{INACTIVITY_LIMIT, INACTIVITY_TOOL_LIMIT, NO_PROGRESS_REPEATS};

/// A daemon whose guards wait two hundred times less: a silent turn is
/// stopped after 3 seconds, or 9 while a tool call runs.
const FAST: u32 = 200;

const STOPPED: &str = "Your last turn was stopped";

async fn bot(client: &mut Client, name: &str) -> (i64, i64) {
    let bot = client.new_bot(name).await;
    client.open(bot.current_conversation_id).await;
    (bot.bot.id, bot.current_conversation_id)
}

async fn tool_call_limit(client: &mut Client, bot_id: i64, limit: Option<u32>) {
    client
        .update_bot(
            bot_id,
            BotPatch {
                tool_call_limit: Some(limit),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| summary.bot.id == bot_id && summary.bot.tool_call_limit == limit)
        .await;
}

/// Gives the bot a daily limit, with the switches of `origins` on.
async fn allow(client: &mut Client, bot_id: i64, origins: &[TurnOrigin]) {
    let settings = HarnessSettings {
        switches: TurnSwitches {
            budget: origins.contains(&TurnOrigin::Budget),
            routine: origins.contains(&TurnOrigin::Routine),
            ..TurnSwitches::default()
        },
        daily_turn_limit: Some(50),
        ..HarnessSettings::default()
    };
    client
        .send(ClientMessage::SetHarnessSettings { bot_id, settings })
        .await;
    let set = client
        .until(|message| match message {
            ServerMessage::HarnessSettings {
                bot_id: about,
                settings: set,
            } if about == bot_id => Some(set),
            ServerMessage::Error { message } => panic!("refused: {message}"),
            _ => None,
        })
        .await;
    assert_eq!(set, settings);
}

async fn memory(client: &mut Client, bot_id: i64) -> Vec<MemoryEntry> {
    client.send(ClientMessage::ListMemory { bot_id }).await;
    client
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

fn remember(text: &str) -> String {
    let operations = json!({ "operations": [
        { "op": "add", "scope": "bot", "text": text, "core": false }
    ] });
    format!("memory {operations}")
}

/// The next message of the conversation that starts a turn.
async fn next_message(client: &mut Client, conversation: i64) -> UserMessage {
    client
        .until(|message| match message {
            ServerMessage::ConversationEvent {
                conversation_id,
                event: Event::UserText(message),
                ..
            } if conversation_id == conversation => Some(message),
            _ => None,
        })
        .await
}

/// Sends a message and returns the note it was stored with.
async fn note_of(client: &mut Client, conversation: i64, text: &str) -> String {
    client.say(conversation, text).await;
    let note = next_message(client, conversation).await.note;
    client.until_turn_ends().await;
    note.unwrap_or_default()
}

/// Whether the turn ends within `patience`, and how.
async fn ends_within(client: &mut Client, conversation: i64, patience: Duration) -> Option<Event> {
    let deadline = Instant::now() + patience;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match client.next_within(left).await? {
            ServerMessage::ConversationEvent {
                conversation_id,
                event,
                ..
            } if conversation_id == conversation && event.ends_turn() => return Some(event),
            _ => {}
        }
    }
    None
}

// US-021: the budget holds before a daemon tool runs, and a summary turn
// calls no tool.

#[tokio::test]
async fn a_daemon_tool_over_the_budget_is_refused_before_it_runs() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, id) = bot(&mut client, "Saver").await;
    // No summary follows the stopped turn: this test reads the tool alone.
    client.quiet(bot_id).await;
    tool_call_limit(&mut client, bot_id, Some(2)).await;

    // The agent calls the tool before it reports the call: the turn's two
    // calls are its limit, so the tool's call is one too many.
    client
        .say(id, &format!("mcpdirect 2 {}", remember("Over the budget.")))
        .await;
    let refused = client
        .until_event(|event| matches!(event, Event::ToolRefused { .. }))
        .await;
    let Event::ToolRefused { tool, message } = refused else {
        unreachable!()
    };
    assert_eq!(tool, "memory");
    assert!(message.contains("limit of 2 tool calls"), "{message}");
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnInterrupted {
            cause: Interruption::BudgetExhausted
        }
    );
    assert!(memory(&mut client, bot_id).await.is_empty());

    // Below its limit, the tool runs as before.
    tool_call_limit(&mut client, bot_id, Some(5)).await;
    let reply = client
        .ask(
            id,
            &format!("mcpdirect 2 {}", remember("Within the budget.")),
        )
        .await;
    assert!(reply.contains("failed=false"), "{reply}");
    let kept: Vec<String> = memory(&mut client, bot_id)
        .await
        .into_iter()
        .map(|entry| entry.text)
        .collect();
    assert_eq!(kept, ["Within the budget."]);
}

#[tokio::test]
async fn a_summary_turn_stops_at_its_first_tool_call_and_runs_no_tool() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, id) = bot(&mut client, "Summer").await;
    tool_call_limit(&mut client, bot_id, Some(2)).await;
    allow(&mut client, bot_id, &[TurnOrigin::Budget]).await;
    let script = daemon.harness_file("budget");

    // The summary says something, then starts a tool call: the turn stops
    // there, its text stays, and the request is declined.
    std::fs::write(&script, "sayask The work so far.").unwrap();
    client.say(id, "calls 4 a,b,c,d 1,2,3,4").await;
    let asked = next_message(&mut client, id).await;
    assert_eq!(asked.origin, TurnOrigin::User);
    let summary = next_message(&mut client, id).await;
    assert_eq!(summary.origin, TurnOrigin::Budget);
    let mut text = String::new();
    let mut declined = None;
    let end = loop {
        match client.next().await {
            ServerMessage::ConversationEvent {
                conversation_id,
                event,
                ..
            } if conversation_id == id => match event {
                Event::MessageText(said) => text.push_str(&said),
                Event::ApprovalResolved {
                    decision, reason, ..
                } => declined = Some((decision, reason)),
                event if event.ends_turn() => break event,
                _ => {}
            },
            _ => {}
        }
    };
    assert_eq!(
        end,
        Event::TurnInterrupted {
            cause: Interruption::BudgetExhausted
        }
    );
    assert!(text.starts_with("The work so far."), "{text}");
    assert_eq!(
        declined,
        Some((
            ApprovalDecision::Declined,
            Some(ApprovalReason::SummaryTurn)
        ))
    );

    // A daemon tool in a summary turn does not run.
    std::fs::write(&script, format!("mcpdirect 0 {}", remember("A summary."))).unwrap();
    client.say(id, "calls 4 a,b,c,d 1,2,3,4").await;
    let refused = client
        .until_event(|event| matches!(event, Event::ToolRefused { .. }))
        .await;
    let Event::ToolRefused { message, .. } = refused else {
        unreachable!()
    };
    assert!(message.contains("runs no tool"), "{message}");
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnInterrupted {
            cause: Interruption::BudgetExhausted
        }
    );
    assert!(memory(&mut client, bot_id).await.is_empty());

    // A summary that calls no tool ends as before.
    std::fs::remove_file(&script).unwrap();
    client.say(id, "calls 4 a,b,c,d 1,2,3,4").await;
    loop {
        let message = next_message(&mut client, id).await;
        if message.origin == TurnOrigin::Budget {
            break;
        }
    }
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnEnded(TurnEnd::Completed)
    );
}

// US-022: a running tool call keeps a turn alive.

async fn routine_conversation(client: &mut Client, bot_id: i64, prompt: &str) -> (i64, i64) {
    client
        .send(ClientMessage::CreateRoutine {
            bot_id,
            draft: RoutineDraft {
                name: "Build".to_owned(),
                schedule: Schedule::Every { seconds: 86_400 },
                prompt: prompt.to_owned(),
                skills: Vec::new(),
                skip_missed: false,
                script: None,
            },
        })
        .await;
    let routine_id = client
        .until(|message| match message {
            ServerMessage::RoutineCreated { routine_id } => Some(routine_id),
            ServerMessage::Error { message } => panic!("refused: {message}"),
            _ => None,
        })
        .await;
    client.send(ClientMessage::ListRoutines { bot_id }).await;
    let conversation = client
        .until(|message| match message {
            ServerMessage::Routines { routines, .. } => routines
                .into_iter()
                .find(|routine| routine.id == routine_id)
                .map(|routine| routine.conversation_id),
            _ => None,
        })
        .await;
    client.open(conversation).await;
    (routine_id, conversation)
}

#[tokio::test]
async fn a_running_tool_call_keeps_a_routine_turn_alive_up_to_its_own_limit() {
    let daemon = Daemon::start_scaled(FAST);
    let mut client = daemon.client().await;
    let (bot_id, _) = bot(&mut client, "Builder").await;
    allow(&mut client, bot_id, &[TurnOrigin::Routine]).await;
    let (routine_id, conversation) =
        routine_conversation(&mut client, bot_id, "hang make release").await;

    client
        .send(ClientMessage::RunRoutineNow { routine_id })
        .await;
    let started = next_message(&mut client, conversation).await;
    assert_eq!(started.origin, TurnOrigin::Routine);
    let began = Instant::now();
    let silent = daemon.scaled(INACTIVITY_LIMIT) + Duration::from_secs(1);
    assert_eq!(
        ends_within(&mut client, conversation, silent).await,
        None,
        "a turn whose tool call runs was stopped at the limit of a silent one"
    );
    let end = ends_within(
        &mut client,
        conversation,
        daemon.scaled(INACTIVITY_TOOL_LIMIT),
    )
    .await;
    assert_eq!(
        end,
        Some(Event::TurnInterrupted {
            cause: Interruption::Inactive
        })
    );
    let waited = began.elapsed();
    assert!(
        waited >= daemon.scaled(INACTIVITY_TOOL_LIMIT) - Duration::from_millis(200),
        "{waited:?}"
    );
}

#[tokio::test]
async fn a_routine_turn_whose_calls_all_completed_stops_at_the_silent_limit() {
    let daemon = Daemon::start_scaled(FAST);
    let mut client = daemon.client().await;
    let (bot_id, _) = bot(&mut client, "Idler").await;
    allow(&mut client, bot_id, &[TurnOrigin::Routine]).await;
    let (routine_id, conversation) = routine_conversation(&mut client, bot_id, "quiet 2").await;

    client
        .send(ClientMessage::RunRoutineNow { routine_id })
        .await;
    next_message(&mut client, conversation).await;
    let began = Instant::now();
    let end = ends_within(
        &mut client,
        conversation,
        daemon.scaled(INACTIVITY_TOOL_LIMIT),
    )
    .await;
    assert_eq!(
        end,
        Some(Event::TurnInterrupted {
            cause: Interruption::Inactive
        })
    );
    let waited = began.elapsed();
    assert!(
        waited >= daemon.scaled(INACTIVITY_LIMIT) - Duration::from_millis(200)
            && waited < daemon.scaled(INACTIVITY_TOOL_LIMIT),
        "{waited:?}"
    );

    // The next run learns why the last one stopped, by the silent limit.
    client
        .send(ClientMessage::RunRoutineNow { routine_id })
        .await;
    let next = next_message(&mut client, conversation).await;
    let note = next.note.unwrap_or_default();
    let told = format!(
        "{STOPPED}: it sent nothing for {} seconds.",
        INACTIVITY_LIMIT.as_secs()
    );
    assert!(note.starts_with(&told), "{note}");
}

// US-023: the agent learns why its last turn stopped.

#[tokio::test]
async fn the_next_note_tells_once_why_the_guards_stopped_the_last_turn() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, id) = bot(&mut client, "Learner").await;

    // A turn that repeats itself.
    client.say(id, "calls 20 notes.txt same").await;
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnInterrupted {
            cause: Interruption::NoProgress
        }
    );
    let note = note_of(&mut client, id, "say after").await;
    let told = format!(
        "{STOPPED}: it called `Read` {NO_PROGRESS_REPEATS} times with the same input and output."
    );
    assert!(note.starts_with(&told), "{note}");
    // Told once.
    let note = note_of(&mut client, id, "say again").await;
    assert!(!note.contains(STOPPED), "{note}");

    // A turn over its bot's limit of tool calls.
    tool_call_limit(&mut client, bot_id, Some(2)).await;
    client.say(id, "calls 4 a,b,c,d 1,2,3,4").await;
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnInterrupted {
            cause: Interruption::BudgetExhausted
        }
    );
    let note = note_of(&mut client, id, "say after").await;
    assert!(
        note.starts_with(&format!("{STOPPED}: it reached the limit of 2 tool calls.")),
        "{note}"
    );

    // A turn a person stopped tells nothing.
    client.say(id, "ponder slowly").await;
    client
        .until_event(|event| matches!(event, Event::ThoughtText(_)))
        .await;
    client
        .send(ClientMessage::StopTurn {
            conversation_id: id,
        })
        .await;
    client.until_turn_ends().await;
    let note = note_of(&mut client, id, "say after").await;
    assert!(!note.contains(STOPPED), "{note}");
}
