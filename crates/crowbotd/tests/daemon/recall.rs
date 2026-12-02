//! EP-004 of `tasks/prd-crow-bot-hermes-parity.md`: a bot finds what it
//! kept. Through the real daemon, the recall corpus (Appendix B) recalls
//! each entry from a person's question, short words and names included, and
//! only a person's words recall memory: a message the daemon writes itself
//! (a budget's, a goal's, a delegation's) gets no fence, while a retry and
//! a routine's prompt do.

use std::time::{Duration, Instant};

use crowbot_protocol::{
    ApprovalDecision, BotPatch, ClientMessage, Event, HarnessSettings, MemoryOperation,
    MemoryScope, RoutineDraft, Schedule, ServerMessage, TurnOrigin, TurnSwitches, UserMessage,
};
use serde_json::json;

use crate::support::{Client, Daemon};

/// A daemon whose guards wait a hundred times less: a retry waits 150 ms.
const FAST: u32 = 100;

async fn bot(client: &mut Client, name: &str) -> (i64, i64) {
    let bot = client.new_bot(name).await;
    client.open(bot.current_conversation_id).await;
    (bot.bot.id, bot.current_conversation_id)
}

async fn another_conversation(client: &mut Client, bot_id: i64) -> i64 {
    client.send(ClientMessage::NewConversation { bot_id }).await;
    let id = client
        .until(|message| match message {
            ServerMessage::ConversationCreated(summary) => Some(summary.id),
            _ => None,
        })
        .await;
    client.open(id).await;
    id
}

/// A person keeps these facts, none of them core; their ids, in order.
async fn keep(client: &mut Client, bot_id: i64, texts: &[&str]) -> Vec<i64> {
    let operations = texts
        .iter()
        .map(|text| MemoryOperation::Add {
            scope: MemoryScope::Bot,
            text: (*text).to_owned(),
            core: false,
            source_event_id: None,
        })
        .collect();
    client
        .send(ClientMessage::ChangeMemory { bot_id, operations })
        .await;
    let entries = client
        .until(|message| match message {
            ServerMessage::Memory {
                bot_id: about,
                entries,
                ..
            } if about == bot_id => Some(entries),
            ServerMessage::Error { message } => panic!("the change was refused: {message}"),
            _ => None,
        })
        .await;
    texts
        .iter()
        .map(|text| entries.iter().find(|entry| entry.text == *text).unwrap().id)
        .collect()
}

/// The fence of recalled memory in the note the agent was given before a
/// message, as the scripted agent reports it with `config`.
fn fence_of(config: &str) -> Option<String> {
    let preface = config.split("] preface=[").nth(1)?;
    let start = preface.find("<recalled-memory>")?;
    let end = preface.find("</recalled-memory>")?;
    Some(preface[start..end].to_owned())
}

/// Opens the conversation until it holds a message of that origin, and
/// returns the first one.
async fn until_origin(client: &mut Client, conversation: i64, origin: TurnOrigin) -> UserMessage {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let snapshot = client.open(conversation).await;
        let found = snapshot
            .events
            .into_iter()
            .find_map(|timed| match timed.event {
                Event::UserText(message) if message.origin == origin => Some(message),
                _ => None,
            });
        if let Some(message) = found {
            return message;
        }
        assert!(
            Instant::now() < deadline,
            "no message of origin {origin:?} in conversation {conversation}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Opens the conversation until no turn of it runs.
async fn settled(client: &mut Client, conversation: i64) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while client.open(conversation).await.turn_active {
        assert!(
            Instant::now() < deadline,
            "conversation {conversation} still runs"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn recalled(message: &UserMessage) -> bool {
    message
        .note
        .as_deref()
        .is_some_and(|note| note.contains("<recalled-memory>"))
}

/// The recall corpus of the parity PRD (Appendix B).
#[derive(serde::Deserialize)]
struct RecallFixture {
    entries: Vec<String>,
    questions: Vec<RecallCase>,
}

#[derive(serde::Deserialize)]
struct RecallCase {
    question: String,
    entry: usize,
}

#[tokio::test]
async fn each_question_of_the_recall_corpus_recalls_its_entry_in_the_fence() {
    let fixture: RecallFixture =
        serde_json::from_str(include_str!("../../src/memory/recall_fixture.json")).unwrap();
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation) = bot(&mut client, "Recaller").await;
    let texts: Vec<&str> = fixture.entries.iter().map(String::as_str).collect();
    let ids = keep(&mut client, bot_id, &texts).await;
    for case in &fixture.questions {
        let config = client
            .ask(conversation, &format!("config {}", case.question))
            .await;
        let fence =
            fence_of(&config).unwrap_or_else(|| panic!("{}: no fence in {config}", case.question));
        let id = ids[case.entry - 1];
        assert!(
            fence.contains(&format!("[#{id}] {}", fixture.entries[case.entry - 1])),
            "{}: {fence}",
            case.question
        );
    }
}

#[tokio::test]
async fn a_name_is_recalled_and_a_message_of_common_words_recalls_nothing() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation) = bot(&mut client, "Namer").await;
    let ids = keep(
        &mut client,
        bot_id,
        &["Zoé is the user's co-founder and handles sales."],
    )
    .await;
    let config = client.ask(conversation, "config Who is Zoé?").await;
    let fence = fence_of(&config).unwrap_or_else(|| panic!("no fence in {config}"));
    assert!(
        fence.contains(&format!(
            "[#{}] Zoé is the user's co-founder and handles sales.",
            ids[0]
        )),
        "{fence}"
    );
    // "config" is the scripted agent's command; every other word is common
    // or of one character.
    let config = client.ask(conversation, "config Who is it? I am a").await;
    assert_eq!(fence_of(&config), None, "{config}");
    // A core entry that matches is in the system prompt, never in the fence.
    client
        .send(ClientMessage::ChangeMemory {
            bot_id,
            operations: vec![MemoryOperation::Correct {
                id: ids[0],
                text: None,
                core: Some(true),
            }],
        })
        .await;
    client
        .until(|message| match message {
            ServerMessage::Memory { bot_id: about, .. } if about == bot_id => Some(()),
            _ => None,
        })
        .await;
    let config = client.ask(conversation, "config Who is Zoé?").await;
    assert_eq!(fence_of(&config), None, "{config}");
}

#[tokio::test]
async fn only_the_words_of_a_person_a_retry_or_a_routine_recall_memory() {
    let daemon = Daemon::start_scaled(FAST);
    let mut client = daemon.client().await;
    let (bot_id, work) = bot(&mut client, "Keeper").await;
    keep(
        &mut client,
        bot_id,
        &["The tool shed holds the spare oars."],
    )
    .await;
    let settings = HarnessSettings {
        switches: TurnSwitches {
            routine: true,
            goal: true,
            delegation: true,
            budget: true,
            ..TurnSwitches::default()
        },
        daily_turn_limit: Some(50),
        ..HarnessSettings::default()
    };
    client
        .send(ClientMessage::SetHarnessSettings { bot_id, settings })
        .await;
    client
        .until(|message| match message {
            ServerMessage::HarnessSettings { bot_id: about, .. } if about == bot_id => Some(()),
            ServerMessage::Error { message } => panic!("refused: {message}"),
            _ => None,
        })
        .await;

    // A retry sends the person's words again, with their recall.
    let marker = daemon.folder("markers").join("retry");
    client
        .say(
            work,
            &format!("failfirst 1 {} say tool shed", marker.display()),
        )
        .await;
    let first = until_origin(&mut client, work, TurnOrigin::User).await;
    assert!(recalled(&first), "{first:?}");
    let retry = until_origin(&mut client, work, TurnOrigin::Retry).await;
    assert!(recalled(&retry), "{retry:?}");
    settled(&mut client, work).await;

    // The summary a budget asks for names the tools: it recalls nothing.
    client
        .update_bot(
            bot_id,
            BotPatch {
                tool_call_limit: Some(Some(2)),
                ..BotPatch::default()
            },
        )
        .await;
    let budgeted = another_conversation(&mut client, bot_id).await;
    client.say(budgeted, "calls 4 a,b,c,d,e 1,2,3,4").await;
    let budget = until_origin(&mut client, budgeted, TurnOrigin::Budget).await;
    assert!(budget.text.contains("tool"), "{}", budget.text);
    assert!(!recalled(&budget), "{budget:?}");
    settled(&mut client, budgeted).await;
    client
        .update_bot(
            bot_id,
            BotPatch {
                tool_call_limit: Some(None),
                ..BotPatch::default()
            },
        )
        .await;

    // A goal's opening quotes the goal: it recalls nothing.
    let goaled = another_conversation(&mut client, bot_id).await;
    client
        .send(ClientMessage::SetGoal {
            conversation_id: goaled,
            text: "say tool shed".to_owned(),
            checks: vec!["true".to_owned()],
        })
        .await;
    let goal = until_origin(&mut client, goaled, TurnOrigin::Goal).await;
    assert!(goal.text.contains("tool shed"), "{}", goal.text);
    assert!(!recalled(&goal), "{goal:?}");
    client
        .send(ClientMessage::ClearGoal {
            conversation_id: goaled,
        })
        .await;

    // A routine's prompt is a person's words: it recalls.
    client
        .send(ClientMessage::CreateRoutine {
            bot_id,
            draft: RoutineDraft {
                name: "Shed".to_owned(),
                schedule: Schedule::Every { seconds: 3600 },
                prompt: "say tool shed".to_owned(),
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
    let routine_conversation = client
        .until(|message| match message {
            ServerMessage::Routines { routines, .. } => routines
                .into_iter()
                .find(|routine| routine.id == routine_id)
                .map(|routine| routine.conversation_id),
            _ => None,
        })
        .await;
    client
        .send(ClientMessage::RunRoutineNow { routine_id })
        .await;
    let run = until_origin(&mut client, routine_conversation, TurnOrigin::Routine).await;
    assert!(recalled(&run), "{run:?}");

    // A delegated goal and the result it returns are the daemon's words.
    let parent = another_conversation(&mut client, bot_id).await;
    let arguments = json!({ "task": "say tool shed", "context": "The shed is out back." });
    client
        .say(parent, &format!("mcpcall delegate {arguments}"))
        .await;
    let approval = client
        .until(|message| match message {
            ServerMessage::ConversationEvent {
                conversation_id,
                event: Event::ApprovalRequested { id, .. },
                ..
            } if conversation_id == parent => Some(id),
            _ => None,
        })
        .await;
    client
        .send(ClientMessage::ResolveApproval {
            conversation_id: parent,
            approval_id: approval,
            decision: ApprovalDecision::Allowed,
        })
        .await;
    let child = client
        .until(|message| match message {
            ServerMessage::ConversationEvent {
                conversation_id,
                event:
                    Event::DelegationStarted {
                        child_conversation_id,
                        ..
                    },
                ..
            } if conversation_id == parent => Some(child_conversation_id),
            _ => None,
        })
        .await;
    let task = until_origin(&mut client, child, TurnOrigin::Delegation).await;
    assert!(task.text.contains("tool shed"), "{}", task.text);
    assert!(!recalled(&task), "{task:?}");
    let result = until_origin(&mut client, parent, TurnOrigin::Delegation).await;
    assert!(result.text.contains("tool shed"), "{}", result.text);
    assert!(!recalled(&result), "{result:?}");
}
