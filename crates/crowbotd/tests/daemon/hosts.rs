//! EP-002 of `tasks/prd-crow-bot-provider-hosts.md`: every session of a
//! provider opens inside one running agent process of that provider, its
//! host, which outlives the sessions, drains when what it read at its start
//! changes, and ends on its own.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crowbot_protocol::{
    BotDraft, BotPatch, ClientMessage, ConversationSummary, Event, PermissionLevel, ServerMessage,
    TurnEnd,
};

use crate::providers::{self, conversation_on, field, ready};
use crate::support::{self, Client, Daemon};
use crate::turns::limits::HOST_IDLE_LIMIT;

const CODEX: &str = "codex";
const GROK: &str = "grok";
const CLAUDE: &str = "claude";

/// The process id that ends a line of the journal.
fn pid(line: &str) -> &str {
    line.rsplit_once(' ').map_or("", |(_, pid)| pid)
}

/// Whether the process runs: it exists and has not exited.
#[cfg(target_os = "linux")]
fn running(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z'))
    })
}

/// The lines of the journal after the first `from` whose entry is `entry`.
fn entries(daemon: &Daemon, from: usize, entry: &str) -> Vec<String> {
    daemon
        .journal()
        .into_iter()
        .skip(from)
        .filter(|line| line.starts_with(&format!("{entry} ")))
        .collect()
}

/// Whether a line of the journal opens a session: an ACP session, or a
/// thread of the scripted Codex server.
fn opens(line: &str) -> bool {
    [
        "session/new ",
        "session/resume ",
        "thread/start ",
        "thread/resume ",
    ]
    .iter()
    .any(|entry| line.starts_with(entry))
}

/// The process of the last session opened after the first `from` lines.
fn last_opened(daemon: &Daemon, from: usize) -> String {
    let line = daemon.until_journal(from, opens);
    let opened: Vec<String> = daemon
        .journal()
        .into_iter()
        .skip(from)
        .filter(|line| opens(line))
        .collect();
    pid(opened.last().unwrap_or(&line)).to_owned()
}

async fn new_chat(client: &mut Client, bot_id: i64) -> i64 {
    client.send(ClientMessage::NewConversation { bot_id }).await;
    let summary: ConversationSummary = client
        .until(|message| match message {
            ServerMessage::ConversationCreated(summary) => Some(summary),
            _ => None,
        })
        .await;
    client.open(summary.id).await;
    summary.id
}

/// Reads messages until a turn of each conversation ended, and returns, for
/// each, its reply and how its turn ended. The events of other
/// conversations are skipped.
async fn until_ends(client: &mut Client, conversations: &[i64]) -> HashMap<i64, (String, Event)> {
    let mut replies: HashMap<i64, String> = HashMap::new();
    let mut ended = HashMap::new();
    while ended.len() < conversations.len() {
        if let ServerMessage::ConversationEvent {
            conversation_id,
            event,
            ..
        } = client.next().await
            && conversations.contains(&conversation_id)
            && !ended.contains_key(&conversation_id)
        {
            match event {
                Event::MessageText(text) => {
                    replies.entry(conversation_id).or_default().push_str(&text);
                }
                event if event.ends_turn() => {
                    ended.insert(conversation_id, event);
                }
                _ => {}
            }
        }
    }
    ended
        .into_iter()
        .map(|(conversation, end)| {
            let reply = replies.remove(&conversation).unwrap_or_default();
            (conversation, (reply, end))
        })
        .collect()
}

/// Sends each prompt to its conversation at once, and returns, for each
/// conversation, its reply and how its turn ended.
async fn together(client: &mut Client, turns: &[(i64, &str)]) -> HashMap<i64, (String, Event)> {
    for (conversation, text) in turns {
        client.say(*conversation, text).await;
    }
    let conversations: Vec<i64> = turns
        .iter()
        .map(|(conversation, _)| *conversation)
        .collect();
    until_ends(client, &conversations).await
}

/// The words `stream <count>` says.
fn streamed(count: usize) -> String {
    (0..count).map(|index| format!("w{index} ")).collect()
}

/// A bot of its own, with its own folder, and its current conversation open.
async fn bot(client: &mut Client, name: &str) -> (i64, i64) {
    let bot = client.new_bot(name).await;
    client.open(bot.current_conversation_id).await;
    (bot.bot.id, bot.current_conversation_id)
}

async fn change_instructions(client: &mut Client, bot_id: i64, instructions: &str) {
    client
        .update_bot(
            bot_id,
            BotPatch {
                instructions: Some(instructions.to_owned()),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| summary.bot.id == bot_id && summary.bot.instructions == instructions)
        .await;
}

/// Whether the conversation records a call of the test tool `probe_read`.
async fn called_probe(client: &mut Client, conversation: i64) -> bool {
    let snapshot = client.open(conversation).await;
    support::events(&snapshot).iter().any(
        |event| matches!(event, Event::ToolCallStarted { title, .. } if title.contains("probe_read")),
    )
}

// US-003: one ACP connection carries many sessions.

#[tokio::test]
async fn two_bots_open_their_sessions_in_one_process_each_in_its_own_folder() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let mark = daemon.journal().len();
    let ada = client.new_bot("Ada").await;
    let bea = client.new_bot("Bea").await;
    let (first, second) = (ada.current_conversation_id, bea.current_conversation_id);
    client.open(first).await;
    client.open(second).await;
    let first_config = client.ask(first, "config").await;
    let second_config = client.ask(second, "config").await;
    // A second conversation of the first bot opens in the same process.
    let third = new_chat(&mut client, ada.bot.id).await;
    let third_config = client.ask(third, "config").await;

    let opened = entries(&daemon, mark, "session/new");
    assert_eq!(opened.len(), 3, "{:?}", daemon.journal());
    assert!(
        opened.iter().all(|line| pid(line) == pid(&opened[0])),
        "{opened:?}"
    );
    assert_eq!(entries(&daemon, mark, "start").len(), 1);
    for (config, bot) in [
        (&first_config, &ada),
        (&second_config, &bea),
        (&third_config, &ada),
    ] {
        assert_eq!(field(config, "cwd"), bot.bot.workspace, "{config}");
    }
    assert_ne!(ada.bot.workspace, bea.bot.workspace);
}

#[tokio::test]
async fn two_sessions_of_one_host_running_at_once_each_record_only_their_own_events() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, first) = bot(&mut client, "Ada").await;
    let (_, second) = bot(&mut client, "Bea").await;
    let ended = together(
        &mut client,
        &[(first, "stream 25 10"), (second, "stream 40 7")],
    )
    .await;
    assert_eq!(ended[&first].0, streamed(25));
    assert_eq!(ended[&second].0, streamed(40));
    let opened = entries(&daemon, 0, "session/new");
    assert_eq!(opened.len(), 2);
    assert_eq!(pid(&opened[0]), pid(&opened[1]));
    // The stored events are each conversation's own too.
    for (conversation, count) in [(first, 25), (second, 40)] {
        let snapshot = client.open(conversation).await;
        let text: String = support::events(&snapshot)
            .into_iter()
            .filter_map(|event| match event {
                Event::MessageText(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(text, streamed(count));
    }
}

#[tokio::test]
async fn a_settings_change_closes_that_session_alone_and_the_other_runs_on() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (first_bot, first) = bot(&mut client, "Ada").await;
    let (_, second) = bot(&mut client, "Bea").await;
    client.ask(first, "say one").await;
    client.ask(second, "say two").await;
    let host = pid(&entries(&daemon, 0, "session/new")[0]).to_owned();
    let mark = daemon.journal().len();

    change_instructions(&mut client, first_bot, "Answer like a crow.").await;
    assert_eq!(client.ask(first, "say three").await, "three");
    // The close of the old session and the opening of the new one race: the
    // close is sent as the old session's task ends.
    let mut after = daemon.journal()[mark..].to_vec();
    assert_eq!(after.pop(), Some(format!("prompt {host}")));
    after.sort();
    assert_eq!(
        after,
        [
            format!("session/close {host}"),
            format!("session/new {host}"),
        ]
    );
    let mark = daemon.journal().len();
    assert_eq!(client.ask(second, "say four").await, "four");
    assert_eq!(daemon.journal()[mark..], [format!("prompt {host}")]);
}

#[tokio::test]
async fn a_session_of_an_agent_that_cannot_close_one_gets_no_further_request() {
    let daemon = Daemon::start_with_agent_variables(&[("FAKE_AGENT_NO_CLOSE", "1")]);
    let mut client = daemon.client().await;
    let (bot_id, conversation) = bot(&mut client, "Ada").await;
    let reply = client.ask(conversation, "session").await;
    let closed = field(&reply, "session").to_owned();
    let mark = daemon.journal().len();
    change_instructions(&mut client, bot_id, "Answer like a crow.").await;
    let reply = client.ask(conversation, "session").await;
    assert_ne!(field(&reply, "session"), closed);
    let after = daemon.journal()[mark..].to_vec();
    assert!(
        after.iter().all(|line| !line.starts_with("session/close ")),
        "{after:?}"
    );
    assert_eq!(entries(&daemon, mark, "session/new").len(), 1, "{after:?}");
}

#[tokio::test]
async fn an_update_for_a_session_the_host_does_not_hold_records_nothing() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, conversation) = bot(&mut client, "Ada").await;
    assert_eq!(client.ask(conversation, "stray").await, "after stray");
    let snapshot = client.open(conversation).await;
    assert!(
        !support::events(&snapshot)
            .iter()
            .any(|event| matches!(event, Event::MessageText(text) if text == "stray")),
        "{:?}",
        snapshot.events
    );
}

#[tokio::test]
async fn each_session_names_its_own_endpoint_and_a_tool_call_is_recorded_where_it_came_from() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, first) = bot(&mut client, "Ada").await;
    let (_, second) = bot(&mut client, "Bea").await;
    let servers = |reply: &str| -> serde_json::Value {
        serde_json::from_str(reply.strip_prefix("mcp=").unwrap()).unwrap()
    };
    let first_servers = servers(&client.ask(first, "mcpconfig").await);
    let second_servers = servers(&client.ask(second, "mcpconfig").await);
    assert_eq!(first_servers.as_array().map(Vec::len), Some(1));
    assert_ne!(
        first_servers[0]["args"], second_servers[0]["args"],
        "{first_servers} {second_servers}"
    );

    let reply = client.ask(second, "mcpcall probe_read {}").await;
    assert!(reply.contains("failed=false"), "{reply}");
    assert!(called_probe(&mut client, second).await);
    assert!(!called_probe(&mut client, first).await);
}

#[tokio::test]
async fn a_prompt_the_agent_fails_leaves_the_host_to_its_other_sessions() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, first) = bot(&mut client, "Ada").await;
    let (_, second) = bot(&mut client, "Bea").await;
    client.ask(second, "say ready").await;
    let host = pid(&entries(&daemon, 0, "session/new")[0]).to_owned();

    client.say(first, "fail other").await;
    let end = client.until_turn_ends().await;
    assert!(matches!(end, Event::TurnFailed { .. }), "{end:?}");
    // The failed session closes, which may reach the agent after the end.
    daemon.until_journal(0, |line| line.starts_with("session/close "));
    let mark = daemon.journal().len();
    assert_eq!(client.ask(second, "say still here").await, "still here");
    assert_eq!(daemon.journal()[mark..], [format!("prompt {host}")]);
    // The failed session resumes in the same process.
    assert_eq!(client.ask(first, "say again").await, "again");
    let resumed = entries(&daemon, mark, "session/resume");
    assert_eq!(resumed, [format!("session/resume {host}")]);
}

#[tokio::test]
async fn an_agent_that_takes_session_options_gets_the_model_in_session_new() {
    let daemon = Daemon::start_with_agent_variables(&[("FAKE_AGENT_SESSION_OPTIONS", "1")]);
    let mut client = daemon.client().await;
    let bot = client
        .create_bot(BotDraft {
            name: "Ada".to_owned(),
            model: Some("smart".to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    let settings = client.ask(conversation, "settings").await;
    assert_eq!(field(&settings, "model"), "smart", "{settings}");
    let journal = daemon.journal();
    assert!(
        !journal
            .iter()
            .any(|line| line.starts_with("session/set_config_option ")),
        "{journal:?}"
    );
    // The options are read once per host.
    let (_, other) = self::bot(&mut client, "Bea").await;
    client.ask(other, "say hi").await;
    assert_eq!(entries(&daemon, 0, "session/options").len(), 1);
}

#[tokio::test]
async fn an_agent_that_takes_session_options_gets_the_level_in_session_new() {
    // ChatGPT is spoken to natively (EP-004): Grok is the ACP agent with
    // levels.
    let daemon = Daemon::start_with_providers(
        &serde_json::json!({}),
        &[("FAKE_AGENT_SESSION_OPTIONS", "1")],
    );
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, GROK).await;
    let bot = client
        .create_bot(BotDraft {
            name: "Ada".to_owned(),
            provider: Some(GROK.to_owned()),
            model: Some("grok-smart".to_owned()),
            effort: Some("low".to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    let settings = client.ask(conversation, "settings").await;
    assert_eq!(field(&settings, "model"), "grok-smart", "{settings}");
    assert_eq!(field(&settings, "effort"), "low", "{settings}");
    let journal = daemon.journal();
    assert_eq!(
        entries(&daemon, 0, "session/options").len(),
        1,
        "{journal:?}"
    );
    assert!(
        !journal
            .iter()
            .any(|line| line.starts_with("session/set_config_option ")),
        "{journal:?}"
    );
}

// US-004: a host's generation follows what it read at its start.

#[tokio::test]
async fn ten_sessions_opened_one_after_the_other_run_in_one_process() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, first) = bot(&mut client, "Ada").await;
    let mut conversations = vec![first];
    for _ in 1..10 {
        conversations.push(new_chat(&mut client, bot_id).await);
    }
    for (index, conversation) in conversations.iter().enumerate() {
        let text = format!("say {index}");
        assert_eq!(client.ask(*conversation, &text).await, index.to_string());
    }
    let opened = entries(&daemon, 0, "session/new");
    assert_eq!(opened.len(), 10);
    assert!(
        opened.iter().all(|line| pid(line) == pid(&opened[0])),
        "{opened:?}"
    );
}

#[tokio::test]
async fn a_new_bot_folder_starts_a_new_grok_host_and_the_old_one_drains() {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, GROK).await;
    let (old_bot, old) = conversation_on(&mut client, GROK).await;
    client.ask(old, "say first").await;
    let old_host = last_opened(&daemon, 0);

    // A turn runs on the old host while a bot with a new folder, which the
    // config Grok reads at its start names, opens its session.
    client.say(old, "stream 200 25").await;
    client.until_reply("w0").await;
    let mark = daemon.journal().len();
    let new_bot = client
        .create_bot(BotDraft {
            name: "Newcomer".to_owned(),
            provider: Some(GROK.to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let new = new_bot.current_conversation_id;
    client.open(new).await;
    client.say(new, "say hello").await;
    let ended = until_ends(&mut client, &[new, old]).await;
    assert_eq!(ended[&new].0, "hello");
    assert_eq!(ended[&old].1, Event::TurnEnded(TurnEnd::Completed));
    let new_host = last_opened(&daemon, mark);
    assert_ne!(new_host, old_host);
    assert_eq!(
        entries(&daemon, mark, "start").len(),
        1,
        "{:?}",
        daemon.journal()
    );

    // The old host's turn ended there, and its session runs on there.
    let mark = daemon.journal().len();
    assert_eq!(client.ask(old, "say still").await, "still");
    assert_eq!(daemon.journal()[mark..], [format!("prompt {old_host}")]);

    // Its last session closes: the old process ends at once.
    change_instructions(&mut client, old_bot.bot.id, "Answer like a crow.").await;
    assert_eq!(client.ask(old, "say moved").await, "moved");
    assert_eq!(last_opened(&daemon, mark), new_host);
    #[cfg(target_os = "linux")]
    assert!(
        support::eventually(Duration::from_secs(5), || !running(&old_host)),
        "the old host still runs 5 seconds after its last session closed"
    );
}

/// Copies the scripted agent to a program of another path.
/// A copy of the scripted program of the provider: the Codex server for
/// ChatGPT, the scripted agent otherwise.
fn agent_copy(daemon: &Daemon, provider: &str) -> String {
    let program = if provider == CODEX {
        support::fake_codex_server()
    } else {
        support::fake_agent()
    };
    let copy = daemon.folder("programs").join(program.file_name().unwrap());
    std::fs::copy(program, &copy).unwrap();
    copy.to_string_lossy().into_owned()
}

async fn set_executable(client: &mut Client, provider: &str, path: &str) {
    client
        .send(ClientMessage::SetProviderExecutable {
            provider: provider.to_owned(),
            path: Some(path.to_owned()),
        })
        .await;
    providers::until_provider(client, provider, |status| {
        status.executable.as_deref() == Some(path) && providers::settled(status)
    })
    .await;
}

#[tokio::test]
async fn a_new_executable_opens_the_next_session_on_a_new_host() {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let (_, first) = conversation_on(&mut client, CODEX).await;
    client.ask(first, "say first").await;
    let old_host = last_opened(&daemon, 0);

    let copy = agent_copy(&daemon, CODEX);
    set_executable(&mut client, CODEX, &copy).await;
    let mark = daemon.journal().len();
    let (_, second) = conversation_on(&mut client, CODEX).await;
    let started = client.ask(second, "started").await;
    let new_host = last_opened(&daemon, mark);
    assert_ne!(new_host, old_host);
    // The new host runs the new program.
    let program = std::fs::read_to_string(format!("/proc/{new_host}/cmdline")).ok();
    if let Some(program) = program {
        assert!(program.contains(&copy), "{program}");
    }
    assert!(started.contains("CODEX_HOME"), "{started}");
}

#[tokio::test]
async fn a_new_generation_that_fails_to_start_fails_its_turn_and_the_old_host_runs_on() {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let (_, old) = conversation_on(&mut client, CODEX).await;
    client.ask(old, "say first").await;
    let old_host = last_opened(&daemon, 0);
    client.say(old, "stream 200 25").await;
    client.until_reply("w0").await;

    // A program the system will not start: a file with no execute bit.
    let broken = daemon.folder("programs").join("not-an-agent");
    std::fs::write(&broken, "not a program").unwrap();
    set_executable(&mut client, CODEX, &broken.to_string_lossy()).await;
    let (_, new) = conversation_on(&mut client, CODEX).await;
    client.say(new, "say hello").await;
    let ended = until_ends(&mut client, &[new, old]).await;
    assert!(
        matches!(&ended[&new].1, Event::TurnFailed { message, .. } if message.contains("not-an-agent")),
        "{:?}",
        ended[&new]
    );
    // The old host's turn ends well, and its thread runs on there.
    assert_eq!(ended[&old].1, Event::TurnEnded(TurnEnd::Completed));
    let mark = daemon.journal().len();
    assert_eq!(client.ask(old, "say still").await, "still");
    let after = &daemon.journal()[mark..];
    assert_eq!(after.len(), 1, "{after:?}");
    assert!(after[0].starts_with("turn/start "), "{after:?}");
    assert_eq!(pid(&after[0]), old_host);
}

// US-005: a host starts, stops, and fails on its own.

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_host_with_no_session_ends_after_its_idle_limit() {
    // Thirty minutes of the daemon's waits last 1.8 seconds here.
    assert_eq!(HOST_IDLE_LIMIT, Duration::from_secs(1800));
    let daemon = Daemon::start_scaled(1000);
    let mut client = daemon.client().await;
    let (bot_id, conversation) = bot(&mut client, "Ada").await;
    client.ask(conversation, "say hi").await;
    let host = last_opened(&daemon, 0);
    client.send(ClientMessage::DeleteBot { bot_id }).await;
    let closed = daemon.until_journal(0, |line| line.starts_with("session/close "));
    assert_eq!(pid(&closed), host);
    // The host waits for a session, then ends.
    tokio::time::sleep(daemon.scaled(HOST_IDLE_LIMIT) / 3).await;
    assert!(running(&host));
    assert!(
        support::eventually(daemon.scaled(HOST_IDLE_LIMIT) * 3, || !running(&host)),
        "the host still runs after its idle limit"
    );
}

#[tokio::test]
async fn a_host_waiting_for_a_session_takes_the_next_one() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation) = bot(&mut client, "Ada").await;
    client.ask(conversation, "say hi").await;
    let host = last_opened(&daemon, 0);
    client.send(ClientMessage::DeleteBot { bot_id }).await;
    daemon.until_journal(0, |line| line.starts_with("session/close "));
    let mark = daemon.journal().len();
    let (_, next) = bot(&mut client, "Bea").await;
    assert_eq!(client.ask(next, "say again").await, "again");
    assert_eq!(last_opened(&daemon, mark), host);
    assert!(entries(&daemon, mark, "start").is_empty());
}

#[tokio::test]
async fn a_host_that_ends_fails_the_turns_it_held_and_the_next_message_starts_another() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, first) = bot(&mut client, "Ada").await;
    let (_, second) = bot(&mut client, "Bea").await;
    let (_, third) = bot(&mut client, "Cyd").await;
    client.ask(first, "say one").await;
    client.ask(second, "say two").await;
    let host = last_opened(&daemon, 0);

    // Two turns run when the host's process ends.
    client.say(first, "stream 500 20").await;
    client.until_reply("w0").await;
    client.say(second, "stream 500 20").await;
    client.until_reply("w0").await;
    client.say(third, "crash").await;
    let ended = until_ends(&mut client, &[first, second, third]).await;
    for conversation in [first, second] {
        let Event::TurnFailed { message, .. } = &ended[&conversation].1 else {
            panic!("{:?}", ended[&conversation]);
        };
        assert!(
            message.contains("The agent process of Custom agent ended"),
            "{message}"
        );
    }
    assert!(
        matches!(ended[&third].1, Event::TurnFailed { .. }),
        "{:?}",
        ended[&third]
    );

    // The next message starts a host, which resumes the stored session.
    let mark = daemon.journal().len();
    assert_eq!(client.ask(first, "say back").await, "back");
    let started = entries(&daemon, mark, "start");
    assert_eq!(started.len(), 1, "{:?}", daemon.journal());
    let resumed = entries(&daemon, mark, "session/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(pid(&resumed[0]), pid(&started[0]));
    assert_ne!(pid(&resumed[0]), host);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn every_host_ends_before_a_stopped_daemon_exits() {
    let mut daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, conversation) = bot(&mut client, "Ada").await;
    client.ask(conversation, "say hi").await;
    let host = last_opened(&daemon, 0);
    assert!(running(&host));
    daemon.signal(libc::SIGTERM);
    daemon
        .wait_exit(Duration::from_secs(5))
        .expect("the daemon still runs 5 seconds after the signal");
    // The daemon waited for every guard: none ran at its deadline, and the
    // host was gone when it exited.
    assert!(!running(&host));
    assert!(!daemon.log().contains("still ran at the stop's deadline"));
    assert!(daemon.agent_processes().is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn every_host_ends_with_a_daemon_that_is_killed() {
    let mut daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, first) = bot(&mut client, "Ada").await;
    client.ask(first, "say hi").await;
    assert!(!daemon.agent_processes().is_empty());
    daemon.kill();
    assert!(
        support::eventually(Duration::from_secs(1), || daemon
            .agent_processes()
            .is_empty()),
        "{:?}",
        daemon.agent_processes()
    );
}

// US-006: Grok and Claude run on their host.

#[tokio::test]
async fn a_claude_session_on_its_host_reads_none_of_the_users_settings() {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CLAUDE).await;
    let (_, first) = conversation_on(&mut client, CLAUDE).await;
    let (_, second) = conversation_on(&mut client, CLAUDE).await;
    for conversation in [first, second] {
        let started = client.ask(conversation, "started").await;
        let meta: serde_json::Value =
            serde_json::from_str(started.split_once("meta=").unwrap().1).unwrap();
        let options = &meta["claudeCode"]["options"];
        assert_eq!(options["settingSources"], serde_json::json!([]), "{meta}");
        assert_eq!(options["allowDangerouslySkipPermissions"], false, "{meta}");
    }
    let opened = entries(&daemon, 0, "session/new");
    assert_eq!(opened.len(), 2);
    assert_eq!(pid(&opened[0]), pid(&opened[1]));
}

#[cfg(unix)]
#[tokio::test]
async fn a_grok_host_starts_as_grok_did_and_names_every_bots_folder() {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, GROK).await;
    // Both bots exist before either session opens: the host Grok starts
    // names both folders.
    let mut bots = Vec::new();
    for name in ["Ada", "Bea"] {
        bots.push(
            client
                .create_bot(BotDraft {
                    name: name.to_owned(),
                    provider: Some(GROK.to_owned()),
                    permission_level: Some(PermissionLevel::AskFirst),
                    ..BotDraft::default()
                })
                .await,
        );
    }
    let (first_bot, second_bot) = (&bots[0], &bots[1]);
    let (first, second) = (
        first_bot.current_conversation_id,
        second_bot.current_conversation_id,
    );
    client.open(first).await;
    client.open(second).await;
    let started = client.ask(first, "started").await;
    client.ask(second, "say hi").await;
    assert!(started.contains("--permission-mode default"), "{started}");
    assert!(started.contains("GROK_MEMORY=0"), "{started}");
    let ignored = providers::grok_ignored(&daemon);
    for bot in [first_bot, second_bot] {
        let folder = Path::new(&bot.bot.workspace).join(".grok").join("skills");
        assert!(ignored.contains(&folder), "{ignored:?}");
    }
    let opened = entries(&daemon, 0, "session/new");
    assert_eq!(opened.len(), 2);
    assert_eq!(pid(&opened[0]), pid(&opened[1]));
}

#[tokio::test]
async fn a_session_that_leaves_the_mode_that_asks_first_closes_alone() {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let (_, leaving) = conversation_on(&mut client, CODEX).await;
    let (_, staying) = conversation_on(&mut client, CODEX).await;
    client.ask(staying, "say ready").await;
    let host = last_opened(&daemon, 0);

    let target = daemon.folder("left").join("written.txt");
    client
        .say(leaving, &format!("leave agent {}", target.display()))
        .await;
    let end = client.until_turn_ends().await;
    let Event::TurnFailed { message, .. } = end else {
        panic!("{end:?}");
    };
    assert!(
        message.contains("instead of the approval policy"),
        "{message}"
    );
    assert!(!target.exists());
    daemon.until_journal(0, |line| {
        line.starts_with("thread/unsubscribe ") && pid(line) == host
    });
    let mark = daemon.journal().len();
    assert_eq!(client.ask(staying, "say still").await, "still");
    let after = &daemon.journal()[mark..];
    assert_eq!(after.len(), 1, "{after:?}");
    assert!(after[0].starts_with("turn/start "), "{after:?}");
    assert_eq!(pid(&after[0]), host);
}
