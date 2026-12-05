//! US-033 of the parity PRD: the provider session of a conversation a client
//! opens starts before its first message, so that the message goes to an
//! agent that already runs.

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crowbot_protocol::{
    BotDraft, BotPatch, ClientMessage, Event, FailureCause, MemoryOperation, MemoryScope,
    PermissionLevel, ProviderState, ServerMessage,
};
use serde_json::json;

use crate::support::{Client, Daemon, eventually};

use crate::turns::limits;

/// What the scripted agent did so far (`FAKE_AGENT_JOURNAL`), one entry and
/// its process id per line.
fn journal(daemon: &Daemon) -> Vec<String> {
    std::fs::read_to_string(daemon.harness_file("journal"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn opens_session(line: &str) -> bool {
    line.starts_with("session/new ") || line.starts_with("session/resume ")
}

/// Waits until an agent opened a session after the first `from` lines of the
/// journal, and returns the line.
fn until_opened(daemon: &Daemon, from: usize) -> String {
    let mut opened = None;
    assert!(
        eventually(Duration::from_secs(10), || {
            opened = journal(daemon)
                .into_iter()
                .skip(from)
                .find(|line| opens_session(line));
            opened.is_some()
        }),
        "no session opened: {:?}",
        journal(daemon)
    );
    opened.unwrap()
}

/// Signs the scripted agent in and waits for the daemon's check of it.
pub async fn signed_in(daemon: &Daemon, client: &mut Client) {
    std::fs::write(daemon.auth_file(""), "authenticated").unwrap();
    check(client, ProviderState::Ready).await;
}

async fn check(client: &mut Client, wanted: ProviderState) {
    client.send(ClientMessage::ListProviders).await;
    client
        .until(|message| match message {
            ServerMessage::ProviderChanged(status)
                if !status.checking && !status.signing_in && status.state == wanted =>
            {
                Some(())
            }
            ServerMessage::Providers(providers)
                if providers
                    .iter()
                    .all(|status| !status.checking && status.state == wanted) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
}

/// Creates a bot and opens its conversation, and returns the bot and the
/// conversation, with the length of the journal before the opening.
async fn open_new(daemon: &Daemon, client: &mut Client) -> (i64, i64, usize) {
    let bot = client.new_bot("Crow").await;
    let before = journal(daemon).len();
    client.open(bot.current_conversation_id).await;
    (bot.bot.id, bot.current_conversation_id, before)
}

/// The entries of the journal after the first `from`.
fn since(daemon: &Daemon, from: usize) -> Vec<String> {
    journal(daemon).into_iter().skip(from).collect()
}

#[tokio::test]
async fn the_first_message_goes_to_the_session_started_when_the_conversation_opened() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    let (_, conversation, before) = open_new(&daemon, &mut client).await;
    let opened = until_opened(&daemon, before);
    assert!(opened.starts_with("session/new "), "{opened}");
    let pid = opened.rsplit_once(' ').unwrap().1.to_owned();
    let mark = journal(&daemon).len();
    assert!(
        eventually(Duration::from_secs(10), || daemon.log().contains(&format!(
            "session start of conversation {conversation} (custom, new) ready ahead in "
        ))),
        "{}",
        daemon.log()
    );

    assert_eq!(client.ask(conversation, "say hello").await, "hello");
    // No process started and no session opened after the message: the
    // message went to the agent that already ran.
    assert_eq!(since(&daemon, mark), [format!("prompt {pid}")]);
    assert!(
        eventually(Duration::from_secs(10), || daemon.log().contains(&format!(
            "prompt of conversation {conversation} (custom): first event in "
        ))),
        "{}",
        daemon.log()
    );
}

#[tokio::test]
async fn a_settings_change_before_the_first_message_starts_a_new_session() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    let (bot_id, conversation, before) = open_new(&daemon, &mut client).await;
    let opened = until_opened(&daemon, before);
    let mark = journal(&daemon).len();
    client
        .update_bot(
            bot_id,
            BotPatch {
                instructions: Some("Answer like a crow.".to_owned()),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| summary.bot.instructions == "Answer like a crow.")
        .await;
    let reply = client.ask(conversation, "config").await;
    assert!(reply.contains("Answer like a crow."), "{reply}");
    // The session started ahead is closed, and the new one opens in the same
    // agent process, the provider's host; the close and the opening race.
    let pid = opened.rsplit_once(' ').unwrap().1;
    let mut after = since(&daemon, mark);
    assert_eq!(after.pop(), Some(format!("prompt {pid}")));
    after.sort();
    assert_eq!(
        after,
        [format!("session/close {pid}"), format!("session/new {pid}")]
    );
}

#[tokio::test]
async fn a_session_the_agent_opens_after_its_start_stopped_is_closed() {
    // The agent answers `session/new` after the message that follows a
    // settings change closed the session it was opening ahead.
    let daemon = Daemon::start_with_agent_variables(&[("FAKE_AGENT_SLOW_NEW", "1500")]);
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    let (bot_id, conversation, before) = open_new(&daemon, &mut client).await;
    let opened = until_opened(&daemon, before);
    assert!(opened.starts_with("session/new "), "{opened}");
    let mark = journal(&daemon).len();
    client
        .update_bot(
            bot_id,
            BotPatch {
                instructions: Some("Answer like a crow.".to_owned()),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| summary.bot.instructions == "Answer like a crow.")
        .await;
    let reply = client.ask(conversation, "config").await;
    assert!(reply.contains("Answer like a crow."), "{reply}");
    // The session opened ahead is closed once the agent names it.
    let pid = opened.rsplit_once(' ').unwrap().1;
    assert!(
        eventually(Duration::from_secs(10), || since(&daemon, mark)
            .contains(&format!("session/close {pid}"))),
        "{:?}",
        since(&daemon, mark)
    );
    assert!(
        !daemon.log().contains("ready ahead"),
        "the session opened ahead was not stopped: {}",
        daemon.log()
    );
}

#[tokio::test]
async fn a_core_memory_change_before_the_first_message_travels_in_its_note() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    let (bot_id, conversation, before) = open_new(&daemon, &mut client).await;
    until_opened(&daemon, before);
    let mark = journal(&daemon).len();
    client
        .send(ClientMessage::ChangeMemory {
            bot_id,
            operations: vec![MemoryOperation::Add {
                scope: MemoryScope::Bot,
                text: "Zoé is the co-founder and handles sales.".to_owned(),
                core: true,
                source_event_id: None,
            }],
        })
        .await;
    client
        .until(|message| match message {
            ServerMessage::Memory { bot_id: about, .. } if about == bot_id => Some(()),
            ServerMessage::Error { message } => panic!("the change was refused: {message}"),
            _ => None,
        })
        .await;
    let reply = client.ask(conversation, "config").await;
    assert!(reply.contains("Zoé is the co-founder"), "{reply}");
    assert!(
        !since(&daemon, mark).iter().any(|line| opens_session(line)),
        "{:?}",
        since(&daemon, mark)
    );
}

#[tokio::test]
async fn a_session_started_ahead_is_resumed_only_once_a_message_went_to_it() {
    let mut daemon = Daemon::start();
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    let (_, conversation, before) = open_new(&daemon, &mut client).await;
    until_opened(&daemon, before);
    assert!(
        eventually(Duration::from_secs(10), || daemon.log().contains(&format!(
            "session start of conversation {conversation} (custom, new) ready ahead in "
        ))),
        "{}",
        daemon.log()
    );
    // The daemon stops before any message: the next start does not resume
    // that session, which an agent may refuse (Codex 0.166.0 does).
    drop(client);
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    let mark = journal(&daemon).len();
    client.open(conversation).await;
    let opened = until_opened(&daemon, mark);
    assert!(opened.starts_with("session/new "), "{opened}");
    assert_eq!(client.ask(conversation, "say hello").await, "hello");

    // Once a message went to it, the session is the one to resume.
    drop(client);
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    let mark = journal(&daemon).len();
    client.open(conversation).await;
    let opened = until_opened(&daemon, mark);
    assert!(opened.starts_with("session/resume "), "{opened}");
}

#[tokio::test]
async fn no_agent_starts_for_a_provider_that_is_not_signed_in() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    std::fs::write(daemon.auth_file(""), "signed out").unwrap();
    check(&mut client, ProviderState::SignedOut).await;
    let (_, conversation, before) = open_new(&daemon, &mut client).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(since(&daemon, before), Vec::<String>::new());
    assert!(
        !daemon
            .log()
            .contains(&format!("session start of conversation {conversation} "))
    );
}

#[tokio::test]
async fn opening_a_conversation_downloads_no_runtime() {
    // A publisher that counts the connections made to it.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = connections.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            counted.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    let manifest = json!({
        "claude": {
            "name": "claude-agent-acp",
            "version": "1.0.0",
            "artifacts": [{
                "url": format!("http://127.0.0.1:{port}/agent"),
                "sha256": "0".repeat(64),
                "bytes": 4,
                "unpack": "file",
                "file": "agent"
            }],
            "program": "agent"
        }
    });
    let daemon = Daemon::start_with_providers(&manifest, &[]);
    let mut client = daemon.client().await;
    client.send(ClientMessage::ListProviders).await;
    client
        .until(|message| match message {
            ServerMessage::ProviderChanged(status)
                if status.id == "claude" && status.state == ProviderState::NotInstalled =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    let bot = client
        .create_bot(BotDraft {
            name: "Crow".to_owned(),
            provider: Some("claude".to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    client.open(bot.current_conversation_id).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(connections.load(Ordering::SeqCst), 0);
    assert!(
        !daemon
            .data_dir()
            .join("runtimes")
            .join("claude")
            .join("1.0.0")
            .exists()
    );
    assert!(!daemon.log().contains("session start of conversation"));
}

#[tokio::test]
async fn a_start_that_fails_ahead_leaves_the_message_to_start_and_fail_as_before() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    // The agent refuses every session from now on, as one whose sign-in
    // ended since the check.
    std::fs::write(daemon.auth_file(""), "refuse-sessions").unwrap();
    let (_, conversation, before) = open_new(&daemon, &mut client).await;
    until_opened(&daemon, before);
    assert!(
        eventually(Duration::from_secs(10), || daemon.log().contains(&format!(
            "session start of conversation {conversation} (custom, new) failed in session/new"
        ))),
        "{}",
        daemon.log()
    );
    // The conversation says nothing of it.
    let snapshot = client.open(conversation).await;
    assert!(snapshot.events.is_empty(), "{:?}", snapshot.events);
    let mark = journal(&daemon).len();

    client.say(conversation, "say hello").await;
    let end = client.until_turn_ends().await;
    let Event::TurnFailed { cause, .. } = end else {
        panic!("{end:?}");
    };
    assert_eq!(cause, Some(FailureCause::SignInRequired));
    // The message started a session again, in the provider's host.
    let after = since(&daemon, mark);
    assert!(
        after.iter().any(|line| line.starts_with("session/new ")),
        "{after:?}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_session_started_ahead_closes_after_waiting_ten_minutes() {
    // Ten minutes of the daemon's guards last 0.6 seconds here.
    let daemon = Daemon::start_scaled(1000);
    let mut client = daemon.client().await;
    signed_in(&daemon, &mut client).await;
    let (_, conversation, before) = open_new(&daemon, &mut client).await;
    let opened = until_opened(&daemon, before);
    let pid: u32 = opened.rsplit_once(' ').unwrap().1.parse().unwrap();
    assert!(limits::SESSION_IDLE_LIMIT >= Duration::from_secs(600));
    assert!(
        eventually(Duration::from_secs(10), || !process_runs(pid)),
        "the agent {pid} still runs"
    );
    // The next message starts a session again.
    let mark = journal(&daemon).len();
    assert_eq!(client.ask(conversation, "say hello").await, "hello");
    assert!(
        since(&daemon, mark)
            .iter()
            .any(|line| line.starts_with("start "))
    );
}

/// Whether the process runs: an agent whose session closed ends with it,
/// and a process that ended but was not reaped yet counts as ended.
#[cfg(target_os = "linux")]
fn process_runs(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit(')')
            .next()
            .and_then(|rest| rest.split_whitespace().next())
            != Some("Z")
    })
}

/// Signs the scripted agent in, opens `conversation`, and checks that no
/// agent starts for it: the conversation is not a person's.
pub async fn opens_without_a_session(daemon: &Daemon, client: &mut Client, conversation: i64) {
    signed_in(daemon, client).await;
    let before = journal(daemon).len();
    let logged = daemon.log().len();
    client.open(conversation).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(since(daemon, before), Vec::<String>::new());
    let log = daemon.log();
    assert!(
        !log[logged..].contains(&format!("session start of conversation {conversation} ")),
        "{log}"
    );
}
