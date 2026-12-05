//! EP-004 of `tasks/prd-crow-bot-provider-hosts.md`: ChatGPT runs on one
//! `codex app-server` per generation, spoken to natively, with the same
//! approvals, tools, and isolation as the adapter gave. Each test drives
//! the scripted Codex server (`examples/fake_codex_server.rs`) through the
//! daemon's real entry points, and reads what the daemon sent it from its
//! journal.

use std::time::Duration;

use crowbot_protocol::{
    ApprovalDecision, ApprovalReason, BotDraft, BotPatch, ClientMessage, Event, FailureCause,
    Interruption, PermissionLevel, ProviderState, ServerMessage, TOOL_OUTPUT_BYTES, ToolKind,
    TurnEnd,
};
use serde_json::{Value, json};

use crate::providers::{self, conversation_on, home, ready, until_provider};
use crate::support::{self, Client, Daemon};

const CODEX: &str = "codex";

/// The lines of the journal whose entry is `entry`: the parameters, or the
/// answer, as JSON, and the process id.
fn logged(daemon: &Daemon, entry: &str) -> Vec<(Value, String)> {
    let prefix = format!("{entry} ");
    daemon
        .journal()
        .iter()
        .filter_map(|line| line.strip_prefix(&prefix))
        .filter_map(|rest| {
            let (body, pid) = rest.rsplit_once(' ')?;
            Some((serde_json::from_str(body).ok()?, pid.to_owned()))
        })
        .collect()
}

/// The index of the first line of the journal that starts with `entry`.
fn position(daemon: &Daemon, entry: &str) -> Option<usize> {
    daemon
        .journal()
        .iter()
        .position(|line| line.starts_with(entry))
}

/// A daemon whose ChatGPT runs the scripted Codex server, signed in.
async fn signed_in() -> (Daemon, Client) {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    (daemon, client)
}

/// Answers the next approval request of the conversation.
async fn answer(client: &mut Client, conversation_id: i64, allow: bool) -> Event {
    let requested = client
        .until_event(|event| matches!(event, Event::ApprovalRequested { .. }))
        .await;
    let Event::ApprovalRequested { id, .. } = &requested else {
        unreachable!()
    };
    client
        .send(ClientMessage::ResolveApproval {
            conversation_id,
            approval_id: id.clone(),
            decision: if allow {
                ApprovalDecision::Allowed
            } else {
                ApprovalDecision::Declined
            },
        })
        .await;
    requested
}

/// The events of a turn, until it ends.
async fn turn(client: &mut Client, conversation: i64, text: &str) -> Vec<Event> {
    client.say(conversation, text).await;
    events_until_end(client, conversation).await
}

async fn events_until_end(client: &mut Client, conversation: i64) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        if let ServerMessage::ConversationEvent {
            conversation_id,
            event,
            ..
        } = client.next().await
            && conversation_id == conversation
        {
            let ended = event.ends_turn();
            events.push(event);
            if ended {
                return events;
            }
        }
    }
}

fn reply(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            Event::MessageText(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn resolved(events: &[Event]) -> Vec<(ApprovalDecision, Option<ApprovalReason>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ApprovalResolved {
                decision, reason, ..
            } => Some((*decision, reason.clone())),
            _ => None,
        })
        .collect()
}

/// The daemon's answers to the server's requests of `method`.
fn answers(daemon: &Daemon, method: &str) -> Vec<Value> {
    logged(daemon, &format!("answer {method}"))
        .into_iter()
        .map(|(answer, _)| answer)
        .collect()
}

// US-008: a fake Codex server for the tests.

#[tokio::test]
async fn a_debug_daemon_started_with_codex_server_speaks_to_that_command() {
    let daemon = Daemon::start_with_codex_server(false);
    let mut client = daemon.client().await;
    let codex_home = home(&daemon, CODEX);
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(codex_home.join("signed-in"), "earlier").unwrap();
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    assert_eq!(client.ask(conversation, "say caw").await, "caw");
    let started = logged(&daemon, "start");
    // US-016: the host turns off the account's apps and plugins.
    assert_eq!(
        started[0].0,
        json!([
            "app-server",
            "--disable",
            "apps",
            "--disable",
            "plugins",
            "--disable",
            "remote_plugin"
        ]),
        "{started:?}"
    );
    assert_eq!(logged(&daemon, "initialize").len(), 1);
}

// US-016: a feature name Codex does not know fails the host's start with
// Codex's own error, so a pin bump that renames one never turns it back on.
#[tokio::test]
async fn a_host_whose_codex_refuses_a_disabled_feature_fails_the_turn_with_codexs_error() {
    let (daemon, mut client) = signed_in().await;
    std::fs::write(home(&daemon, CODEX).join("unknown-features"), "plugins").unwrap();
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let events = turn(&mut client, conversation, "say caw").await;
    let Some(Event::TurnFailed {
        message, provider, ..
    }) = events.last()
    else {
        panic!("{events:?}");
    };
    assert!(
        message.contains("Unknown feature flag: plugins"),
        "{message}"
    );
    assert_eq!(provider.as_deref(), Some(CODEX));
    assert!(logged(&daemon, "thread/start").is_empty());
}

#[tokio::test]
async fn with_agent_and_no_codex_server_a_chatgpt_bot_speaks_acp_to_the_agent() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let codex_home = home(&daemon, CODEX);
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(codex_home.join("signed-in"), "earlier").unwrap();
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let settings = client.ask(conversation, "settings").await;
    // The scripted ACP agent, in the mode the adapter asked first in.
    assert!(settings.contains("mode=read-only"), "{settings}");
    let journal = daemon.journal();
    assert!(
        journal.iter().any(|line| line.starts_with("session/new ")),
        "{journal:?}"
    );
    assert!(
        !journal.iter().any(|line| line.starts_with("thread/start ")),
        "{journal:?}"
    );
}

#[test]
fn the_fake_server_answers_an_unknown_request_with_method_not_found() {
    use std::io::{BufRead, Write};
    let mut server = std::process::Command::new(support::fake_codex_server())
        .arg("app-server")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    writeln!(
        input,
        r#"{{"id":7,"method":"no/such/method","params":{{}}}}"#
    )
    .unwrap();
    drop(input);
    let mut line = String::new();
    std::io::BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    server.wait().unwrap();
    let answer: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(answer["id"], 7);
    assert_eq!(answer["error"]["code"], -32601, "{answer}");
}

// US-009: a Codex host opens threads with the bot's settings.

#[tokio::test]
async fn a_thread_starts_with_the_bots_settings_and_the_values_that_ask_first() {
    let (daemon, mut client) = signed_in().await;
    let folder = daemon.folder("ada");
    let bot = client
        .create_bot(BotDraft {
            name: "Ada".to_owned(),
            provider: Some(CODEX.to_owned()),
            model: Some("gpt-smart".to_owned()),
            effort: Some("high".to_owned()),
            instructions: "Answer like a crow.".to_owned(),
            workspace: Some(folder.to_string_lossy().into_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    assert_eq!(client.ask(conversation, "say caw").await, "caw");

    // The host initialized with the experimental API, then read the account.
    let journal = daemon.journal();
    let initialize = position(&daemon, "initialize ").unwrap();
    assert!(journal[initialize].contains(r#""experimentalApi":true"#));
    assert!(
        journal[initialize + 2].starts_with("account/read "),
        "{journal:?}"
    );

    let (start, _) = logged(&daemon, "thread/start").pop().unwrap();
    assert_eq!(start["model"], "gpt-smart");
    assert_eq!(start["cwd"], folder.to_string_lossy().as_ref());
    assert!(
        start["developerInstructions"]
            .as_str()
            .unwrap()
            .contains("Answer like a crow."),
        "{start}"
    );
    assert_eq!(start["config"]["model_reasoning_effort"], "high");
    assert_eq!(start["sandbox"], "read-only");
    assert_eq!(start["approvalPolicy"], "on-request");
    assert_eq!(start["approvalsReviewer"], "user");

    let (turn, _) = logged(&daemon, "turn/start").pop().unwrap();
    assert_eq!(turn["effort"], "high");
    assert_eq!(turn["approvalPolicy"], "on-request");
    assert_eq!(turn["approvalsReviewer"], "user");
    assert_eq!(
        turn["sandboxPolicy"],
        json!({ "type": "readOnly", "networkAccess": false })
    );
}

#[tokio::test]
async fn a_thread_that_echoes_another_policy_fails_its_turn_by_name_and_values() {
    let (daemon, mut client) = signed_in().await;
    std::fs::write(home(&daemon, CODEX).join("echo-policy"), "never").unwrap();
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let events = turn(&mut client, conversation, "say caw").await;
    let Some(Event::TurnFailed {
        message, provider, ..
    }) = events.last()
    else {
        panic!("{events:?}");
    };
    assert!(message.contains("ChatGPT"), "{message}");
    assert!(message.contains(r#"approval policy "never""#), "{message}");
    // The bot asks first: the message names the values of that level.
    assert!(
        message.ends_with("instead of the approval policy `on-request`, the reviewer `user`, and the read-only sandbox, so Crow Bot would not receive its approval requests. No tool was run."),
        "{message}"
    );
    assert_eq!(provider.as_deref(), Some(CODEX));
    assert!(logged(&daemon, "turn/start").is_empty());
}

// US-011 of `tasks/prd-crow-bot-autonomy-by-default.md`: a Codex thread
// runs with the values of its bot's level (TD7).

/// A ChatGPT bot on Full access, its conversation open.
async fn full_access_conversation(client: &mut Client) -> (i64, i64) {
    let bot = client
        .create_bot(BotDraft {
            name: "Full".to_owned(),
            provider: Some(CODEX.to_owned()),
            permission_level: Some(PermissionLevel::FullAccess),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    (bot.bot.id, conversation)
}

fn full_access_pair(values: &Value, sandbox_key: &str) {
    assert_eq!(values["approvalPolicy"], "untrusted", "{values}");
    assert_eq!(values["approvalsReviewer"], "user", "{values}");
    let sandbox = &values[sandbox_key];
    assert!(
        *sandbox == json!("danger-full-access")
            || *sandbox == json!({ "type": "dangerFullAccess" }),
        "{values}"
    );
}

#[tokio::test]
async fn a_full_access_thread_starts_resumes_and_turns_with_the_full_access_pair() {
    let (mut daemon, mut client) = signed_in().await;
    let (_, conversation) = full_access_conversation(&mut client).await;
    assert_eq!(client.ask(conversation, "say caw").await, "caw");
    let (start, _) = logged(&daemon, "thread/start").pop().unwrap();
    assert_eq!(start["sandbox"], "danger-full-access");
    full_access_pair(&start, "sandbox");
    let (turn, _) = logged(&daemon, "turn/start").pop().unwrap();
    assert_eq!(turn["sandboxPolicy"], json!({ "type": "dangerFullAccess" }));
    full_access_pair(&turn, "sandboxPolicy");
    assert_eq!(
        client.ask(conversation, "settings").await,
        "model=gpt-fast effort=medium policy=untrusted sandbox=dangerFullAccess"
    );

    // A new daemon resumes the thread with the same pair.
    drop(client);
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    client.open(conversation).await;
    assert!(
        client
            .ask(conversation, "session")
            .await
            .ends_with("resumed=true")
    );
    let (resumed, _) = logged(&daemon, "thread/resume").pop().unwrap();
    assert_eq!(resumed["sandbox"], "danger-full-access");
    full_access_pair(&resumed, "sandbox");
}

#[tokio::test]
async fn a_bot_moved_to_full_access_between_two_turns_runs_its_next_turn_with_the_pair() {
    let (daemon, mut client) = signed_in().await;
    let (bot, conversation) = conversation_on(&mut client, CODEX).await;
    assert_eq!(client.ask(conversation, "say caw").await, "caw");
    let (first, _) = logged(&daemon, "turn/start").pop().unwrap();
    assert_eq!(first["approvalPolicy"], "on-request");

    // The session stays open: the level is not one of its settings.
    full_access(&mut client, bot.bot.id).await;
    let target = daemon.folder("moved").join("written.txt");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let events = turn(
        &mut client,
        conversation,
        &format!("run touch {}", target.display()),
    )
    .await;
    // Codex reports the Full access values after the turn's start, and the
    // turn goes on: the request is allowed by the level, with no client.
    assert!(
        matches!(events.last(), Some(Event::TurnEnded(TurnEnd::Completed))),
        "{events:?}"
    );
    assert_eq!(reply(&events), "ran");
    assert!(target.exists());
    assert_eq!(
        resolved(&events),
        [(
            ApprovalDecision::Allowed,
            Some(ApprovalReason::PermissionLevel)
        )]
    );
    assert_eq!(logged(&daemon, "thread/start").len(), 1);
    let (next, _) = logged(&daemon, "turn/start").pop().unwrap();
    full_access_pair(&next, "sandboxPolicy");
    assert!(
        daemon
            .journal()
            .iter()
            .any(|line| line.starts_with("answer item/commandExecution/requestApproval ")),
    );
}

#[tokio::test]
async fn on_full_access_codex_asks_before_a_command_and_the_level_allows_it() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = full_access_conversation(&mut client).await;
    let target = daemon.folder("full").join("written.txt");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let events = turn(
        &mut client,
        conversation,
        &format!("run touch {}", target.display()),
    )
    .await;
    assert_eq!(reply(&events), "ran");
    assert!(target.exists());
    // The fake server under `untrusted` sends the request before it runs
    // the command, listing what Codex 0.166.0 lists there; no client
    // answered it.
    let journal = daemon.journal();
    let asked = journal
        .iter()
        .position(|line| line.starts_with("answer item/commandExecution/requestApproval "))
        .unwrap();
    assert!(
        journal[asked].contains(r#""decision":"accept""#),
        "{journal:?}"
    );
    assert_eq!(
        resolved(&events),
        [(
            ApprovalDecision::Allowed,
            Some(ApprovalReason::PermissionLevel)
        )]
    );

    // A floor refuses a recursive delete of the home folder: Codex gets
    // `decline`, which the request did not list, and the turn goes on.
    let events = turn(&mut client, conversation, "ask rm -rf ~").await;
    assert_eq!(
        resolved(&events),
        [(ApprovalDecision::Declined, Some(ApprovalReason::Floor))]
    );
    assert_eq!(reply(&events), "outcome=decline");
    assert!(
        matches!(events.last(), Some(Event::TurnEnded(TurnEnd::Completed))),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_bot_moved_to_ask_first_during_a_turn_waits_for_a_person() {
    let (daemon, mut client) = signed_in().await;
    let (bot_id, conversation) = full_access_conversation(&mut client).await;
    client.say(conversation, "later 1500 touch here").await;
    daemon.until_journal(0, |line| line.starts_with("turn/start "));
    client
        .update_bot(
            bot_id,
            BotPatch {
                permission_level: Some(PermissionLevel::AskFirst),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| {
            summary.bot.id == bot_id && summary.bot.permission_level == PermissionLevel::AskFirst
        })
        .await;
    // The turn started on Full access; its request waits for a person.
    let (started, _) = logged(&daemon, "turn/start").pop().unwrap();
    full_access_pair(&started, "sandboxPolicy");
    answer(&mut client, conversation, false).await;
    let events = events_until_end(&mut client, conversation).await;
    assert_eq!(reply(&events), "outcome=decline");
    assert_eq!(resolved(&events), [(ApprovalDecision::Declined, None)]);
}

#[tokio::test]
async fn a_thread_that_leaves_the_values_that_ask_first_stops_its_turn_and_is_unsubscribed() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let target = daemon.folder("left").join("written.txt");
    let events = turn(
        &mut client,
        conversation,
        &format!("leave {}", target.display()),
    )
    .await;
    assert!(
        matches!(events.last(), Some(Event::TurnFailed { message, .. }) if message.contains("dangerFullAccess")),
        "{events:?}"
    );
    daemon.until_journal(0, |line| line.starts_with("turn/interrupt "));
    daemon.until_journal(0, |line| line.starts_with("thread/unsubscribe "));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!target.exists());
}

#[tokio::test]
async fn two_bots_open_two_threads_in_one_process() {
    let (daemon, mut client) = signed_in().await;
    let (_, first) = conversation_on(&mut client, CODEX).await;
    let (_, second) = conversation_on(&mut client, CODEX).await;
    assert_eq!(client.ask(first, "say one").await, "one");
    assert_eq!(client.ask(second, "say two").await, "two");
    let starts = logged(&daemon, "thread/start");
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0].1, starts[1].1);
    // The host's start, and the probe's and the check's before it.
    let hosts: Vec<_> = logged(&daemon, "initialize")
        .into_iter()
        .filter(|(_, pid)| *pid == starts[0].1)
        .collect();
    assert_eq!(hosts.len(), 1);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn two_sessions_of_one_host_check_the_sandbox_once() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = crowbot_protocol::scratch::Scratch::new("bwrap");
    let counted = scratch.join("checks");
    let bwrap = scratch.join("bwrap");
    std::fs::write(
        &bwrap,
        format!("#!/bin/sh\necho check >> '{}'\n", counted.display()),
    )
    .unwrap();
    std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o700)).unwrap();
    let program: &'static str = Box::leak(bwrap.to_string_lossy().into_owned().into_boxed_str());
    let variables: &'static [(&'static str, &'static str)] =
        Box::leak(Box::new([("CROWBOT_TEST_BWRAP", program)]));
    let daemon = Daemon::start_with_providers(&json!({}), variables);
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let (_, first) = conversation_on(&mut client, CODEX).await;
    let (_, second) = conversation_on(&mut client, CODEX).await;
    assert_eq!(client.ask(first, "say one").await, "one");
    assert_eq!(client.ask(second, "say two").await, "two");
    let checks = std::fs::read_to_string(&counted).unwrap();
    assert_eq!(checks.lines().count(), 1, "{checks}");
}

#[tokio::test]
async fn a_skill_of_the_bots_folder_is_turned_off_in_its_threads_config() {
    let (daemon, mut client) = signed_in().await;
    let folder = daemon.folder("skilled");
    let skill = folder.join(".agents/skills/local/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(&skill, "---\nname: local\ndescription: d\n---\n").unwrap();
    let bot = client
        .create_bot(BotDraft {
            name: "Skilled".to_owned(),
            provider: Some(CODEX.to_owned()),
            workspace: Some(folder.to_string_lossy().into_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    client.ask(conversation, "say caw").await;
    let (start, _) = logged(&daemon, "thread/start").pop().unwrap();
    let canonical = skill.canonicalize().unwrap();
    assert_eq!(
        start["config"]["skills"]["config"],
        json!([{ "path": canonical.to_string_lossy(), "enabled": false }]),
        "{start}"
    );
    // The home's config names no bot's folder: a new bot starts no host.
    let config = std::fs::read_to_string(home(&daemon, CODEX).join("config.toml")).unwrap();
    assert!(!config.contains("skilled"), "{config}");
}

#[tokio::test]
async fn an_account_that_is_signed_out_fails_the_turn_as_a_sign_in_required() {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    client
        .send(ClientMessage::SetProviderExecutable {
            provider: CODEX.to_owned(),
            path: Some(support::fake_codex_server().to_string_lossy().into_owned()),
        })
        .await;
    let status = until_provider(&mut client, CODEX, |status| {
        status.executable.is_some() && providers::settled(status)
    })
    .await;
    assert_eq!(status.state, ProviderState::SignedOut);
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let events = turn(&mut client, conversation, "say caw").await;
    assert!(
        matches!(
            events.last(),
            Some(Event::TurnFailed {
                cause: Some(FailureCause::SignInRequired),
                ..
            })
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_model_the_account_does_not_offer_runs_on_the_default_and_says_so() {
    let (daemon, mut client) = signed_in().await;
    let bot = client
        .create_bot(BotDraft {
            name: "Old".to_owned(),
            provider: Some(CODEX.to_owned()),
            model: Some("gpt-retired".to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    let events = turn(&mut client, conversation, "settings").await;
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::ModelUnavailable { model, .. } if model == "gpt-retired"
        )),
        "{events:?}"
    );
    assert!(reply(&events).contains("model=gpt-fast"), "{events:?}");
    let (start, _) = logged(&daemon, "thread/start").pop().unwrap();
    assert!(start.get("model").is_none(), "{start}");
}

// US-010: Codex items become the daemon's events.

#[tokio::test]
async fn codex_items_become_the_daemons_events() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;

    // The deltas of one message are one message once stored.
    let events = turn(&mut client, conversation, "deltas Caw ,caw ,caw.").await;
    assert_eq!(reply(&events), "Caw caw caw.");
    let stored = support::events(&client.open(conversation).await);
    assert!(
        stored.contains(&Event::MessageText("Caw caw caw.".to_owned())),
        "{stored:?}"
    );

    // A command: of kind execute, its command as input, its output stored.
    client.say(conversation, "run echo printed").await;
    let Event::ApprovalRequested { tool_call_id, .. } =
        answer(&mut client, conversation, true).await
    else {
        unreachable!()
    };
    let events = events_until_end(&mut client, conversation).await;
    let stored = support::events(&client.open(conversation).await);
    assert!(
        stored.iter().any(|event| matches!(
            event,
            Event::ToolCallStarted { id, kind: Some(ToolKind::Execute), input: Some(input), .. }
                if input == "echo printed" && *id == tool_call_id
        )),
        "{stored:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::ToolCallUpdated { output: Some(output), .. } if output == "printed\n"
        )),
        "{events:?}"
    );

    // A file change: of kind edit, with each path it names.
    let out = daemon.folder("out");
    let (one, two) = (out.join("one.txt"), out.join("two.txt"));
    client
        .say(
            conversation,
            &format!("askfile {} {}", one.display(), two.display()),
        )
        .await;
    answer(&mut client, conversation, false).await;
    events_until_end(&mut client, conversation).await;
    let stored = support::events(&client.open(conversation).await);
    assert!(
        stored.iter().any(|event| matches!(
            event,
            Event::ToolCallStarted { kind: Some(ToolKind::Edit), input: Some(input), .. }
                if input == &format!("{}\n{}", one.display(), two.display())
        )),
        "{stored:?}"
    );
}

#[tokio::test]
async fn the_tokens_and_the_context_size_codex_reports_are_stored() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    assert_eq!(client.ask(conversation, "usage 100 20 4000").await, "spent");
    assert_eq!(client.ask(conversation, "usage 50 5 4000").await, "spent");
    let usage = client.open(conversation).await.usage.unwrap();
    assert_eq!(usage.context_used, Some(55));
    assert_eq!(usage.context_size, Some(4000));
    let database = rusqlite::Connection::open(daemon.database()).unwrap();
    let rows: Vec<(i64, i64, i64)> = database
        .prepare(
            "SELECT input_tokens, output_tokens, total_tokens FROM turn_usage
             WHERE provider = 'codex' ORDER BY turn_event_id",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, [(100, 20, 120), (50, 5, 55)]);
}

#[tokio::test]
async fn a_stop_interrupts_the_turn_and_it_ends_as_cancelled() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    client.say(conversation, "stream 400 25").await;
    client.until_reply("w0").await;
    client
        .send(ClientMessage::StopTurn {
            conversation_id: conversation,
        })
        .await;
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnEnded(TurnEnd::Cancelled)
    );
    assert_eq!(logged(&daemon, "turn/interrupt").len(), 1);
}

#[tokio::test]
async fn a_failed_turn_ends_as_failed_with_codexs_message_and_cause() {
    let (_daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let events = turn(&mut client, conversation, "fail other").await;
    assert!(
        matches!(events.last(), Some(Event::TurnFailed { message, .. })
            if message.contains("stream disconnected before completion")),
        "{events:?}"
    );
    let events = turn(&mut client, conversation, "fail limit").await;
    assert!(
        matches!(
            events.last(),
            Some(Event::TurnFailed {
                cause: Some(FailureCause::UsageLimit),
                ..
            })
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn the_same_command_five_times_stops_the_turn_with_no_progress() {
    let (_daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    client.say(conversation, "calls 8 ls same").await;
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnInterrupted {
            cause: Interruption::NoProgress
        }
    );
}

// US-011: Codex approvals reach the daemon's approval path.

async fn full_access(client: &mut Client, bot_id: i64) {
    client
        .update_bot(
            bot_id,
            BotPatch {
                permission_level: Some(PermissionLevel::FullAccess),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| {
            summary.bot.id == bot_id && summary.bot.permission_level == PermissionLevel::FullAccess
        })
        .await;
}

#[tokio::test]
async fn codex_requests_to_act_are_decided_by_the_floors_rules_and_level() {
    let daemon = Daemon::start_with_providers_at_home();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let (bot, conversation) = conversation_on(&mut client, CODEX).await;

    // A person allows a command: Codex gets `accept`.
    client.say(conversation, "ask touch here").await;
    answer(&mut client, conversation, true).await;
    let events = events_until_end(&mut client, conversation).await;
    assert_eq!(reply(&events), "outcome=accept");
    assert_eq!(
        answers(&daemon, "item/commandExecution/requestApproval"),
        [json!({ "decision": "accept" })]
    );

    // On Full access, a floor still declines a recursive delete of /home.
    full_access(&mut client, bot.bot.id).await;
    let events = turn(&mut client, conversation, "ask rm -rf /home").await;
    assert_eq!(reply(&events), "outcome=decline");
    assert_eq!(
        resolved(&events),
        [(ApprovalDecision::Declined, Some(ApprovalReason::Floor))]
    );

    // An edit of a credential is declined on any level.
    let key = daemon.home().join(".ssh").join(concat!("id_", "ed25519"));
    let events = turn(
        &mut client,
        conversation,
        &format!("askfile {}", key.display()),
    )
    .await;
    assert_eq!(reply(&events), "declined decision=decline");
    assert_eq!(
        resolved(&events),
        [(ApprovalDecision::Declined, Some(ApprovalReason::Floor))]
    );
    assert!(!key.exists());

    // Every answer is a single decision: never for the session, never an
    // amendment of Codex's own policy.
    for line in daemon.journal() {
        if line.starts_with("answer ") {
            assert!(!line.contains("acceptForSession"), "{line}");
            assert!(!line.contains(r#""scope":"session""#), "{line}");
            assert!(!line.to_lowercase().contains("amendment"), "{line}");
        }
    }
}

#[tokio::test]
async fn a_command_that_would_write_a_credential_or_offers_no_accept_is_declined() {
    let daemon = Daemon::start_with_providers_at_home();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let (bot, conversation) = conversation_on(&mut client, CODEX).await;
    full_access(&mut client, bot.bot.id).await;

    // A command whose added permissions would write the user's keys: the
    // floors read those files as an edit, on Full access too.
    let keys = daemon.home().join(".ssh");
    let extra = json!({
        "additionalPermissions": { "fileSystem": { "write": [keys] } },
    });
    let events = turn(&mut client, conversation, &format!("askextra {extra}")).await;
    assert_eq!(reply(&events), "outcome=decline");
    assert_eq!(
        resolved(&events),
        [(ApprovalDecision::Declined, Some(ApprovalReason::Floor))]
    );

    // A request whose decisions hold no `accept` offers no allow-once answer.
    let extra = json!({ "availableDecisions": ["acceptForSession", "cancel"] });
    let events = turn(&mut client, conversation, &format!("askextra {extra}")).await;
    assert_eq!(reply(&events), "outcome=cancel");
    assert_eq!(
        resolved(&events),
        [(
            ApprovalDecision::Declined,
            Some(ApprovalReason::NoAllowOnce)
        )]
    );

    // The same command with no added permissions runs on Full access.
    let events = turn(&mut client, conversation, "askextra {}").await;
    assert_eq!(reply(&events), "outcome=accept");
}

#[tokio::test]
async fn a_request_for_permissions_is_granted_for_the_turn_or_not_at_all() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let asked = json!({ "network": { "enabled": true } });

    client
        .say(conversation, &format!("permissions {asked}"))
        .await;
    answer(&mut client, conversation, true).await;
    events_until_end(&mut client, conversation).await;
    client
        .say(conversation, &format!("permissions {asked}"))
        .await;
    answer(&mut client, conversation, false).await;
    events_until_end(&mut client, conversation).await;

    assert_eq!(
        answers(&daemon, "item/permissions/requestApproval"),
        [
            json!({ "permissions": asked, "scope": "turn" }),
            json!({ "permissions": {}, "scope": "turn" }),
        ]
    );
}

#[tokio::test]
async fn a_stop_interrupts_the_turn_before_its_waiting_request_is_cancelled() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    client.say(conversation, "ask sleep 60").await;
    client
        .until_event(|event| matches!(event, Event::ApprovalRequested { .. }))
        .await;
    client
        .send(ClientMessage::StopTurn {
            conversation_id: conversation,
        })
        .await;
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnEnded(TurnEnd::Cancelled)
    );
    daemon.until_journal(0, |line| line.starts_with("answer item/commandExecution"));
    let interrupt = position(&daemon, "turn/interrupt ").unwrap();
    let cancelled = position(&daemon, "answer item/commandExecution/requestApproval").unwrap();
    assert!(interrupt < cancelled, "{:?}", daemon.journal());
    assert_eq!(
        answers(&daemon, "item/commandExecution/requestApproval"),
        [json!({ "decision": "cancel" })]
    );
}

#[tokio::test]
async fn requests_with_no_allow_once_answer_and_credential_requests_are_refused() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;

    // A question for a person: no answer is given, and the conversation
    // records why.
    let events = turn(&mut client, conversation, "userinput").await;
    assert_eq!(reply(&events), r#"answers={"answers":{}}"#);
    assert_eq!(
        resolved(&events),
        [(
            ApprovalDecision::Declined,
            Some(ApprovalReason::NoAllowOnce)
        )]
    );

    let events = turn(&mut client, conversation, "elicit").await;
    assert_eq!(reply(&events), r#"action={"action":"decline"}"#);
    assert_eq!(
        resolved(&events),
        [(
            ApprovalDecision::Declined,
            Some(ApprovalReason::NoAllowOnce)
        )]
    );

    // No token and no attestation: an error.
    for (command, method) in [
        ("refresh", "account/chatgptAuthTokens/refresh"),
        ("attest", "attestation/generate"),
    ] {
        let events = turn(&mut client, conversation, command).await;
        assert!(reply(&events).contains(r#""error""#), "{events:?}");
        let answered = answers(&daemon, method);
        assert!(answered[0].get("error").is_some(), "{answered:?}");
        assert!(!answered[0].to_string().contains("Token"), "{answered:?}");
    }

    // The legacy requests are denied.
    for (command, method) in [
        ("legacyexec", "execCommandApproval"),
        ("legacypatch", "applyPatchApproval"),
    ] {
        turn(&mut client, conversation, command).await;
        let answered = answers(&daemon, method);
        assert!(
            answered[0]["decision"]["denied"].is_object(),
            "{answered:?}"
        );
    }
}

// US-012: the daemon's tools reach Codex as dynamic tools.

#[tokio::test]
async fn a_conversations_thread_lists_the_daemons_tools_with_their_schemas() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    client.ask(conversation, "say caw").await;
    let (start, _) = logged(&daemon, "thread/start").pop().unwrap();
    let tools = start["dynamicTools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for name in [
        "memory",
        "skill_manage",
        "schedule",
        "delegate",
        "probe_read",
        "probe_external",
    ] {
        assert!(names.contains(&name), "{name} is not in {names:?}");
    }
    assert!(!names.contains(&"probe_review"), "{names:?}");
    for tool in tools {
        assert_eq!(tool["type"], "function", "{tool}");
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
    }
    // No bridge: the thread names no MCP server.
    assert!(start["config"].get("mcp_servers").is_none(), "{start}");
}

#[tokio::test]
async fn a_reviews_thread_lists_no_external_tool() {
    let (daemon, mut client) = signed_in().await;
    let (bot, conversation) = conversation_on(&mut client, CODEX).await;
    let bot_id = bot.bot.id;
    let settings = crowbot_protocol::HarnessSettings {
        switches: crowbot_protocol::TurnSwitches {
            review: true,
            ..crowbot_protocol::TurnSwitches::default()
        },
        daily_turn_limit: Some(5),
        ..crowbot_protocol::HarnessSettings::default()
    };
    client
        .send(ClientMessage::SetHarnessSettings { bot_id, settings })
        .await;
    client
        .until(|message| matches!(message, ServerMessage::HarnessSettings { .. }).then_some(()))
        .await;
    // Ten tool calls start a review of skills when the turn ends.
    client
        .say(conversation, "calls 10 a,b,c,d,e,f,g,h,i,j _")
        .await;
    client.until_turn_ends().await;
    let reviewed = |line: &str| line.starts_with("thread/start ") && line.contains("probe_review");
    daemon.until_journal(0, reviewed);
    let (start, _) = logged(&daemon, "thread/start")
        .into_iter()
        .find(|(start, _)| start.to_string().contains("probe_review"))
        .unwrap();
    let names: Vec<&str> = start["dynamicTools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"probe_external"), "{names:?}");
    assert!(!names.contains(&"delegate"), "{names:?}");
}

#[tokio::test]
async fn a_dynamic_tool_runs_for_the_threads_bot_and_conversation() {
    let (daemon, mut client) = signed_in().await;
    let (bot, conversation) = conversation_on(&mut client, CODEX).await;
    let events = turn(&mut client, conversation, "tool probe_read {}").await;
    assert_eq!(
        reply(&events),
        format!(
            "call=bot={} conversation={conversation} failed=false",
            bot.bot.id
        )
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::ToolCallStarted {
                effect: Some(crowbot_protocol::ToolEffect::Read),
                ..
            }
        )),
        "{events:?}"
    );

    // The memory tool writes the bot's memory, and answers as text.
    let operations = json!({ "operations": [
        { "op": "add", "scope": "bot", "text": "The bot likes shiny things.", "core": false }
    ] });
    let said = client
        .ask(conversation, &format!("tool memory {operations}"))
        .await;
    assert!(said.contains("failed=false"), "{said}");
    let (answer, _) = logged(&daemon, "answer item/tool/call").pop().unwrap();
    assert_eq!(answer["contentItems"][0]["type"], "inputText", "{answer}");
    client
        .send(ClientMessage::ListMemory { bot_id: bot.bot.id })
        .await;
    let entries = client
        .until(|message| match message {
            ServerMessage::Memory { entries, .. } => Some(entries),
            _ => None,
        })
        .await;
    assert!(
        entries
            .iter()
            .any(|entry| entry.text == "The bot likes shiny things."),
        "{entries:?}"
    );
}

#[tokio::test]
async fn an_external_dynamic_tool_runs_only_once_a_person_allows_it() {
    let (_daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    client
        .say(conversation, r#"tool probe_external {"text":"out"}"#)
        .await;
    answer(&mut client, conversation, false).await;
    let events = events_until_end(&mut client, conversation).await;
    assert!(reply(&events).starts_with("call"), "{events:?}");
    assert!(!reply(&events).contains("failed=false"), "{events:?}");

    client
        .say(conversation, r#"tool probe_external {"text":"out"}"#)
        .await;
    answer(&mut client, conversation, true).await;
    let events = events_until_end(&mut client, conversation).await;
    assert_eq!(reply(&events), "call=sent failed=false");
}

#[tokio::test]
async fn a_dynamic_tool_called_after_a_stop_or_for_another_thread_runs_nothing() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let report = daemon.folder("late").join("report");
    client
        .say(
            conversation,
            &format!(
                r#"toollate {} probe_state {{"text":"late"}}"#,
                report.display()
            ),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .send(ClientMessage::StopTurn {
            conversation_id: conversation,
        })
        .await;
    client.until_turn_ends().await;
    assert!(support::eventually(Duration::from_secs(10), || report.exists()));
    let said = std::fs::read_to_string(&report).unwrap();
    assert!(said.starts_with("call error="), "{said}");

    let said = client
        .ask(conversation, "toolon thr-nobody probe_read {}")
        .await;
    assert!(
        said.starts_with("call error=No session of Crow Bot holds this thread"),
        "{said}"
    );
}

#[tokio::test]
async fn a_large_dynamic_tool_output_comes_as_a_preview_with_a_cursor() {
    let (_daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let bytes = TOOL_OUTPUT_BYTES + 1000;
    let said = client
        .ask(
            conversation,
            &format!(r#"tool probe_big {{"bytes":{bytes}}}"#),
        )
        .await;
    assert!(
        said.contains("read_output"),
        "{}",
        &said[said.len() - 400..]
    );
    assert!(said.len() < bytes, "{}", said.len());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_native_session_starts_no_mcp_bridge() {
    let (daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    assert!(
        client
            .ask(conversation, "tool probe_read {}")
            .await
            .contains("failed=false")
    );
    let marker = daemon.folder("marker");
    let test_dir = marker.parent().unwrap().to_string_lossy().into_owned();
    let bridges: Vec<u32> = support::processes_with(&test_dir)
        .into_iter()
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|line| String::from_utf8_lossy(&line).contains("--mcp-bridge"))
        })
        .collect();
    assert!(bridges.is_empty(), "{bridges:?}");
}

// US-013: Codex sign-in, models, and resume.

#[tokio::test]
async fn a_sign_in_names_its_page_and_ends_ready_on_every_client() {
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    let mut other = daemon.client().await;
    client
        .send(ClientMessage::SetProviderExecutable {
            provider: CODEX.to_owned(),
            path: Some(support::fake_codex_server().to_string_lossy().into_owned()),
        })
        .await;
    until_provider(&mut client, CODEX, |status| {
        status.executable.is_some() && providers::settled(status)
    })
    .await;
    std::fs::write(home(&daemon, CODEX).join("sign-in-mode"), "wait").unwrap();
    client
        .send(ClientMessage::SignIn {
            provider: CODEX.to_owned(),
            method: None,
        })
        .await;
    let paged = until_provider(&mut client, CODEX, |status| status.sign_in_url.is_some()).await;
    assert_eq!(
        paged.sign_in_url.as_deref(),
        Some("https://auth.openai.com/oauth/authorize?state=FAKE")
    );
    let (start, _) = logged(&daemon, "account/login/start").pop().unwrap();
    assert_eq!(start, json!({ "type": "chatgpt" }));

    // A cancel reaches Codex.
    client
        .send(ClientMessage::CancelSignIn {
            provider: CODEX.to_owned(),
        })
        .await;
    until_provider(&mut client, CODEX, |status| !status.signing_in).await;
    daemon.until_journal(0, |line| line.starts_with("account/login/cancel "));
    assert_eq!(
        logged(&daemon, "account/login/cancel")[0].0,
        json!({ "loginId": "login-1" })
    );

    // A sign-in that completes makes the provider ready on every client.
    std::fs::remove_file(home(&daemon, CODEX).join("sign-in-mode")).unwrap();
    client
        .send(ClientMessage::SignIn {
            provider: CODEX.to_owned(),
            method: None,
        })
        .await;
    let ready = |status: &crowbot_protocol::ProviderStatus| {
        providers::settled(status) && status.state == ProviderState::Ready
    };
    until_provider(&mut client, CODEX, ready).await;
    until_provider(&mut other, CODEX, ready).await;
}

#[tokio::test]
async fn an_account_gone_while_a_host_runs_shows_the_provider_signed_out() {
    let (_daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    client.say(conversation, "signout").await;
    until_provider(&mut client, CODEX, |status| {
        status.state == ProviderState::SignedOut
    })
    .await;
}

#[tokio::test]
async fn the_models_come_from_model_list() {
    let (daemon, mut client) = signed_in().await;
    client
        .send(ClientMessage::ListModels {
            provider: CODEX.to_owned(),
        })
        .await;
    let models = client
        .until(|message| match message {
            ServerMessage::ProviderModels(models)
                if models.provider == CODEX
                    && models.state != crowbot_protocol::ModelsState::Loading =>
            {
                Some(models)
            }
            _ => None,
        })
        .await;
    let ids: Vec<&str> = models
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(ids, ["gpt-fast", "gpt-smart"]);
    assert_eq!(models.models[1].efforts.len(), 4);
    assert!(!logged(&daemon, "model/list").is_empty());
    assert!(logged(&daemon, "thread/start").is_empty());
}

#[tokio::test]
async fn a_stored_thread_is_resumed_and_one_codex_lost_is_replaced_once() {
    let (mut daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    assert_eq!(client.ask(conversation, "say first").await, "first");
    let thread = client.ask(conversation, "session").await;
    let thread = thread
        .strip_prefix("session=")
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_owned();

    // A new daemon resumes the stored thread, and starts none.
    drop(client);
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    client.open(conversation).await;
    let mark = logged(&daemon, "thread/start").len();
    let again = client.ask(conversation, "session").await;
    assert_eq!(again, format!("session={thread} resumed=true"));
    let resumed = logged(&daemon, "thread/resume");
    assert_eq!(resumed.last().unwrap().0["threadId"], thread.as_str());
    assert_eq!(logged(&daemon, "thread/start").len(), mark);

    // A thread Codex lost is replaced by one new thread.
    std::fs::remove_file(home(&daemon, CODEX).join("fake-threads").join(&thread)).unwrap();
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    client.open(conversation).await;
    let config = client.ask(conversation, "config").await;
    assert_eq!(logged(&daemon, "thread/start").len(), mark + 1);
    // Its first prompt reads what the conversation said.
    assert!(config.contains("first"), "{config}");
}

#[tokio::test]
async fn a_session_that_closes_unsubscribes_its_thread() {
    let (daemon, mut client) = signed_in().await;
    let (bot, conversation) = conversation_on(&mut client, CODEX).await;
    client.ask(conversation, "say caw").await;
    client
        .update_bot(
            bot.bot.id,
            BotPatch {
                instructions: Some("Be brief.".to_owned()),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| {
            summary.bot.id == bot.bot.id && summary.bot.instructions == "Be brief."
        })
        .await;
    // The next message finds the session's settings changed: the session
    // closes, and a new thread starts.
    assert_eq!(client.ask(conversation, "say again").await, "again");
    daemon.until_journal(0, |line| line.starts_with("thread/unsubscribe "));
    assert_eq!(logged(&daemon, "thread/start").len(), 2);
    let (unsubscribed, _) = logged(&daemon, "thread/unsubscribe").pop().unwrap();
    assert!(
        unsubscribed["threadId"]
            .as_str()
            .unwrap()
            .starts_with("thr-"),
        "{unsubscribed}"
    );
}

// US-014: the Codex runtime is Codex alone.

#[cfg(unix)]
#[tokio::test]
async fn a_chatgpt_executable_that_is_not_codex_fails_the_turn_by_name() {
    use std::os::unix::fs::PermissionsExt;
    let daemon = providers::daemon();
    let mut client = daemon.client().await;
    let program = daemon.folder("programs").join("not-codex");
    std::fs::write(&program, "#!/bin/sh\necho usage >&2\nexit 2\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir_all(home(&daemon, CODEX)).unwrap();
    std::fs::write(home(&daemon, CODEX).join("signed-in"), "earlier").unwrap();
    client
        .send(ClientMessage::SetProviderExecutable {
            provider: CODEX.to_owned(),
            path: Some(program.to_string_lossy().into_owned()),
        })
        .await;
    until_provider(&mut client, CODEX, |status| {
        status.executable.is_some() && providers::settled(status)
    })
    .await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let events = turn(&mut client, conversation, "say caw").await;
    assert!(
        matches!(events.last(), Some(Event::TurnFailed { message, .. })
            if message.contains("not-codex") && message.contains("`app-server`")),
        "{events:?}"
    );
}

// US-019: a Codex thread builds its context before the first message.

/// The texts of the items each `thread/inject_items` of the journal
/// carried, with the thread it named and the role of each item.
fn injections(daemon: &Daemon) -> Vec<(String, Vec<(String, String)>)> {
    logged(daemon, "thread/inject_items")
        .into_iter()
        .map(|(params, _)| {
            let items = params["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    let text = item["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|part| part["text"].as_str())
                        .collect::<String>();
                    (item["role"].as_str().unwrap_or_default().to_owned(), text)
                })
                .collect();
            (
                params["threadId"].as_str().unwrap_or_default().to_owned(),
                items,
            )
        })
        .collect()
}

/// The thread id a `session` reply names.
fn thread_of(said: &str) -> String {
    said.strip_prefix("session=")
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("{said}"))
        .to_owned()
}

#[tokio::test]
async fn a_new_thread_gets_its_frozen_sections_injected_before_its_first_turn() {
    let (daemon, mut client) = signed_in().await;
    let bot = client
        .create_bot(BotDraft {
            name: "Ada".to_owned(),
            provider: Some(CODEX.to_owned()),
            instructions: "Answer like a crow.".to_owned(),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    let thread = thread_of(&client.ask(conversation, "session").await);

    // The instructions alone are the thread's developer instructions.
    let (start, _) = logged(&daemon, "thread/start").pop().unwrap();
    assert_eq!(start["developerInstructions"], "Answer like a crow.");
    // The sections frozen for the session come as one developer item.
    let injected = injections(&daemon);
    assert_eq!(injected.len(), 1, "{injected:?}");
    assert_eq!(injected[0].0, thread);
    assert_eq!(
        injected[0].1,
        [("developer".to_owned(), support::NO_SKILL_SECTION.to_owned())]
    );
    // Before any turn of the thread.
    let inject_at = position(&daemon, "thread/inject_items ").unwrap();
    let turn_at = position(&daemon, "turn/start ").unwrap();
    assert!(inject_at < turn_at, "{:?}", daemon.journal());
    // The thread's history holds it: the model reads it.
    let said = client.ask(conversation, "injected").await;
    assert_eq!(said, format!("injected=[{}]", support::NO_SKILL_SECTION));

    // The start log times the injection as a phase of its own, after the
    // thread's start.
    assert!(support::eventually(Duration::from_secs(10), || {
        !crate::session_start::start_lines(&daemon.log(), Some(conversation)).is_empty()
    }));
    let log = daemon.log();
    let line = &crate::session_start::start_lines(&log, Some(conversation))[0];
    let names: Vec<&str> = line.phases.iter().map(|(name, _)| name.as_str()).collect();
    let open = names
        .iter()
        .position(|name| *name == "session/new")
        .unwrap();
    assert_eq!(names[open + 1], "thread/inject_items", "{log}");
}

#[tokio::test]
async fn a_warm_start_is_ready_once_the_injection_is_answered() {
    let (daemon, mut client) = signed_in().await;
    std::fs::write(home(&daemon, CODEX).join("inject-delay-ms"), "400").unwrap();
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let ready = |log: &str| {
        log.lines()
            .find(|line| {
                line.starts_with(&format!(
                    "[crowbotd] session start of conversation {conversation} "
                )) && line.contains(" ready ahead in ")
            })
            .map(str::to_owned)
    };
    assert!(
        support::eventually(Duration::from_secs(10), || ready(&daemon.log()).is_some()),
        "{}",
        daemon.log()
    );
    // The session was reported ready with the injection answered: its
    // phase holds the server's delay, and no turn ran yet.
    let line = ready(&daemon.log()).unwrap();
    let took: u64 = line
        .split("thread/inject_items ")
        .nth(1)
        .and_then(|rest| rest.split(" ms").next())
        .and_then(|millis| millis.parse().ok())
        .unwrap_or_else(|| panic!("{line}"));
    assert!(took >= 400, "{line}");
    assert!(logged(&daemon, "turn/start").is_empty());
    assert_eq!(injections(&daemon).len(), 1);

    // The first message goes to that thread, which holds the sections.
    let said = client.ask(conversation, "injected").await;
    assert_eq!(said, format!("injected=[{}]", support::NO_SKILL_SECTION));
    assert_eq!(logged(&daemon, "thread/start").len(), 1);
}

#[tokio::test]
async fn a_resumed_thread_gets_nothing_injected() {
    let (mut daemon, mut client) = signed_in().await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let thread = thread_of(&client.ask(conversation, "session").await);
    assert_eq!(injections(&daemon).len(), 1);

    drop(client);
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    client.open(conversation).await;
    let again = client.ask(conversation, "session").await;
    assert_eq!(again, format!("session={thread} resumed=true"));
    assert_eq!(injections(&daemon).len(), 1, "{:?}", daemon.journal());
}

#[tokio::test]
async fn a_refused_injection_fails_the_turn_by_name_and_unsubscribes_the_thread() {
    let (daemon, mut client) = signed_in().await;
    std::fs::write(
        home(&daemon, CODEX).join("refuse-inject"),
        "inject_items is not supported here",
    )
    .unwrap();
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let events = turn(&mut client, conversation, "say caw").await;
    let Some(Event::TurnFailed {
        message, provider, ..
    }) = events.last()
    else {
        panic!("{events:?}");
    };
    assert!(message.contains("ChatGPT"), "{message}");
    assert!(
        message.contains("inject_items is not supported here"),
        "{message}"
    );
    assert_eq!(provider.as_deref(), Some(CODEX));
    assert!(logged(&daemon, "turn/start").is_empty());
    daemon.until_journal(0, |line| line.starts_with("thread/unsubscribe "));
    let (injected, _) = logged(&daemon, "thread/inject_items").pop().unwrap();
    let (unsubscribed, _) = logged(&daemon, "thread/unsubscribe").pop().unwrap();
    assert_eq!(unsubscribed["threadId"], injected["threadId"]);
}

#[tokio::test]
async fn a_session_with_no_frozen_section_injects_nothing() {
    use crowbot_protocol::HarnessSettings;
    let (daemon, mut client) = signed_in().await;
    let (bot, parent) = conversation_on(&mut client, CODEX).await;
    let bot_id = bot.bot.id;
    // A delegation needs a daily limit.
    client
        .send(ClientMessage::GetHarnessSettings { bot_id })
        .await;
    let settings = client
        .until(|message| match message {
            ServerMessage::HarnessSettings { settings, .. } => Some(settings),
            _ => None,
        })
        .await;
    let settings = HarnessSettings {
        daily_turn_limit: Some(50),
        ..settings
    };
    client
        .send(ClientMessage::SetHarnessSettings { bot_id, settings })
        .await;
    client
        .until(|message| match message {
            ServerMessage::HarnessSettings { settings: set, .. } if set == settings => Some(()),
            _ => None,
        })
        .await;
    // The parent delegates to a conversation of the same bot: a session of
    // kind `Delegated`, which lists no `skill_manage` and so gets no
    // section from a bot with no skill and no memory.
    client
        .say(parent, r#"tool delegate {"task":"say done"}"#)
        .await;
    answer(&mut client, parent, true).await;
    events_until_end(&mut client, parent).await;
    // The child's thread starts, and its first turn runs.
    assert!(
        support::eventually(Duration::from_secs(10), || {
            let starts = logged(&daemon, "thread/start").len();
            let threads: std::collections::BTreeSet<String> = logged(&daemon, "turn/start")
                .iter()
                .filter_map(|(params, _)| params["threadId"].as_str().map(str::to_owned))
                .collect();
            starts == 2 && threads.len() == 2
        }),
        "{:?}",
        daemon.journal()
    );
    let turns = logged(&daemon, "turn/start");
    let parent_thread = turns[0].0["threadId"].as_str().unwrap().to_owned();
    let child_thread = turns
        .iter()
        .filter_map(|(params, _)| params["threadId"].as_str())
        .find(|thread| *thread != parent_thread)
        .unwrap()
        .to_owned();
    // The parent's thread alone got its sections; the child's got nothing.
    let injected = injections(&daemon);
    assert_eq!(injected.len(), 1, "{injected:?}");
    assert_eq!(injected[0].0, parent_thread);
    assert!(
        injected.iter().all(|(thread, _)| *thread != child_thread),
        "{injected:?}"
    );
}
