//! A provider session the agent refuses to resume is replaced, once, by a
//! new session that reads the conversation (EP-003 of the provider hosts
//! PRD).

use crowbot_protocol::Event;

use crate::support::{Client, Daemon};

const LOST: &str = "The earlier session of this conversation could not be resumed";

/// The lines of the journal after the first `from` that open a session.
fn opened(daemon: &Daemon, from: usize) -> Vec<String> {
    daemon
        .journal()
        .into_iter()
        .skip(from)
        .filter(|line| line.starts_with("session/new ") || line.starts_with("session/resume "))
        .map(|line| {
            line.rsplit_once(' ')
                .map_or(line.clone(), |(entry, _)| entry.to_owned())
        })
        .collect()
}

/// The provider session the database holds for the conversation.
fn stored_session(daemon: &Daemon, conversation: i64) -> String {
    let connection = rusqlite::Connection::open(daemon.database()).unwrap();
    connection
        .query_row(
            "SELECT session_id FROM provider_sessions WHERE conversation_id = ?1",
            [conversation],
            |row| row.get(0),
        )
        .unwrap()
}

/// The session id the agent reports for the conversation's session.
async fn session_id(client: &mut Client, conversation: i64) -> String {
    let reply = client.ask(conversation, "session").await;
    reply
        .strip_prefix("session=")
        .and_then(|rest| rest.split_once(' '))
        .map(|(id, _)| id.to_owned())
        .unwrap_or_else(|| panic!("{reply}"))
}

/// A conversation that said one exchange and whose session the agent then
/// closed: its stored session is resumed by the next message.
async fn conversation_to_resume(daemon: &Daemon, client: &mut Client) -> (i64, String) {
    let bot = client.new_bot("Ada").await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    assert_eq!(client.ask(conversation, "say one").await, "one");
    let first = session_id(client, conversation).await;
    assert_eq!(stored_session(daemon, conversation), first);
    // A prompt the agent fails closes the session, which the agent drops.
    client.say(conversation, "fail other").await;
    let end = client.until_turn_ends().await;
    assert!(matches!(end, Event::TurnFailed { .. }), "{end:?}");
    daemon.until_journal(0, |line| line.starts_with("session/close "));
    (conversation, first)
}

/// The handoff the agent read before the message, among the parts of the
/// prompt that `config` reports before it, or an empty text.
fn handoff_of(reply: &str) -> &str {
    let preface = reply
        .split_once("preface=[")
        .and_then(|(_, rest)| rest.rsplit_once("] model="))
        .map_or_else(|| panic!("{reply}"), |(preface, _)| preface);
    preface
        .split('|')
        .find(|part| part.starts_with(LOST))
        .unwrap_or_default()
}

#[tokio::test]
async fn a_refused_resume_starts_one_new_session_that_reads_the_conversation() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (conversation, first) = conversation_to_resume(&daemon, &mut client).await;
    std::fs::write(daemon.harness_file("resume"), "refuse").unwrap();
    let mark = daemon.journal().len();

    let reply = client.ask(conversation, "config").await;
    assert_eq!(opened(&daemon, mark), ["session/resume", "session/new"]);
    // The first prompt of the new session carries what was said before it,
    // and not the message it runs.
    let preface = handoff_of(&reply);
    assert!(preface.ends_with("The next message follows.]"), "{reply}");
    assert!(
        preface.contains("User:\nsay one\n\nAssistant:\none\n\nUser:\nsession"),
        "{preface}"
    );
    assert!(preface.contains("User:\nfail other"), "{preface}");
    assert!(!preface.contains("User:\nconfig"), "{preface}");

    // The new session is the one stored, and the next message runs on it.
    let second = session_id(&mut client, conversation).await;
    assert_ne!(second, first);
    assert_eq!(stored_session(&daemon, conversation), second);
    let reply = client.ask(conversation, "config").await;
    assert_eq!(handoff_of(&reply), "", "{reply}");
    assert_eq!(opened(&daemon, mark), ["session/resume", "session/new"]);
}

#[tokio::test]
async fn a_new_session_that_fails_after_a_refused_resume_fails_the_turn_with_its_error() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (conversation, first) = conversation_to_resume(&daemon, &mut client).await;
    std::fs::write(daemon.harness_file("resume"), "refuse-all").unwrap();
    let mark = daemon.journal().len();

    client.say(conversation, "say two").await;
    let Event::TurnFailed { message, .. } = client.until_turn_ends().await else {
        panic!("the turn did not fail");
    };
    assert!(message.contains("no room for a new session"), "{message}");
    assert_eq!(opened(&daemon, mark), ["session/resume", "session/new"]);
    // The stored session stays the one the agent refused.
    assert_eq!(stored_session(&daemon, conversation), first);
}

#[tokio::test]
async fn a_resume_during_which_the_agent_ends_starts_no_new_session() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (conversation, first) = conversation_to_resume(&daemon, &mut client).await;
    std::fs::write(daemon.harness_file("resume"), "crash").unwrap();
    let mark = daemon.journal().len();

    client.say(conversation, "say two").await;
    let Event::TurnFailed { message, .. } = client.until_turn_ends().await else {
        panic!("the turn did not fail");
    };
    assert!(
        message.contains("The agent process of Custom agent ended"),
        "{message}"
    );
    assert_eq!(opened(&daemon, mark), ["session/resume"]);
    assert_eq!(stored_session(&daemon, conversation), first);

    // The next message resumes the session on a new host.
    std::fs::remove_file(daemon.harness_file("resume")).unwrap();
    let mark = daemon.journal().len();
    assert_eq!(client.ask(conversation, "say three").await, "three");
    assert_eq!(opened(&daemon, mark), ["session/resume"]);
}

#[tokio::test]
async fn a_session_opened_ahead_in_place_of_a_refused_one_reads_the_conversation_with_its_first_message()
 {
    let mut daemon = Daemon::start();
    let mut client = daemon.client().await;
    crate::warm::signed_in(&daemon, &mut client).await;
    let bot = client.new_bot("Ada").await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    assert_eq!(client.ask(conversation, "say one").await, "one");
    let first = session_id(&mut client, conversation).await;
    drop(client);
    daemon.kill();

    std::fs::write(daemon.harness_file("resume"), "refuse").unwrap();
    let mark = daemon.journal().len();
    daemon.spawn();
    let mut client = daemon.client().await;
    crate::warm::signed_in(&daemon, &mut client).await;
    // The open starts the session ahead of the message.
    client.open(conversation).await;
    daemon.until_journal(mark, |line| line.starts_with("session/new "));
    assert_eq!(opened(&daemon, mark), ["session/resume", "session/new"]);

    let reply = client.ask(conversation, "config").await;
    let preface = handoff_of(&reply);
    assert!(preface.ends_with("The next message follows.]"), "{reply}");
    assert!(
        preface.contains("User:\nsay one\n\nAssistant:\none\n\nUser:\nsession"),
        "{preface}"
    );
    assert!(!preface.contains("User:\nconfig"), "{preface}");
    assert_eq!(opened(&daemon, mark), ["session/resume", "session/new"]);
    let second = session_id(&mut client, conversation).await;
    assert_ne!(second, first);
    assert_eq!(stored_session(&daemon, conversation), second);
}
