//! EP-003 of `tasks/prd-crow-bot-harness.md`: what answers an approval
//! without a person. The built-in floors, the rules a person gives a bot,
//! the cut request that nobody may allow, and the answer that is stored
//! before the agent gets it.

use std::path::Path;
use std::time::Duration;

use crowbot_protocol::{
    APPROVAL_TARGET_BYTES, ApprovalDecision, ApprovalReason, ApprovalRule, BotDraft, BotPatch,
    ClientMessage, Event, PermissionLevel, RuleCommand, RuleDraft, RuleKind, ServerMessage,
    TurnEnd,
};

use crate::support::{self, Client, Daemon};

const QUIET: Duration = Duration::from_millis(500);

async fn bot(client: &mut Client, level: PermissionLevel) -> (i64, i64, String) {
    let summary = client
        .create_bot(BotDraft {
            name: "Atlas".to_owned(),
            permission_level: Some(level),
            ..BotDraft::default()
        })
        .await;
    let conversation = summary.current_conversation_id;
    client.open(conversation).await;
    (summary.bot.id, conversation, summary.bot.workspace)
}

/// The events of one turn, up to its end.
async fn turn(client: &mut Client, conversation_id: i64, text: &str) -> Vec<Event> {
    client.say(conversation_id, text).await;
    let mut events = Vec::new();
    loop {
        if let ServerMessage::ConversationEvent {
            conversation_id: about,
            event,
            ..
        } = client.next().await
            && about == conversation_id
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

/// The answers the daemon gave in a turn, with no person.
fn resolutions(events: &[Event]) -> Vec<(ApprovalDecision, Option<ApprovalReason>)> {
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

fn asked(events: &[Event]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, Event::ApprovalRequested { .. }))
}

async fn waiting(client: &mut Client) -> (String, Option<String>) {
    match client
        .until_event(|event| matches!(event, Event::ApprovalRequested { .. }))
        .await
    {
        Event::ApprovalRequested { id, target, .. } => (id, target),
        _ => unreachable!(),
    }
}

async fn resolved(client: &mut Client) -> (ApprovalDecision, Option<ApprovalReason>) {
    match client
        .until_event(|event| matches!(event, Event::ApprovalResolved { .. }))
        .await
    {
        Event::ApprovalResolved {
            decision, reason, ..
        } => (decision, reason),
        _ => unreachable!(),
    }
}

async fn answer(client: &mut Client, conversation_id: i64, approval: &str, allow: bool) {
    client
        .send(ClientMessage::ResolveApproval {
            conversation_id,
            approval_id: approval.to_owned(),
            decision: if allow {
                ApprovalDecision::Allowed
            } else {
                ApprovalDecision::Declined
            },
        })
        .await;
}

async fn rules_of(client: &mut Client, bot_id: i64) -> Vec<ApprovalRule> {
    client
        .until(|message| match message {
            ServerMessage::ApprovalRules {
                bot_id: of, rules, ..
            } if of == bot_id => Some(rules),
            _ => None,
        })
        .await
}

/// Gives the bot a rule through the client message, the only way one is made.
async fn add_rule(
    client: &mut Client,
    bot_id: i64,
    kind: RuleKind,
    program: &str,
    args: &[&str],
) -> i64 {
    client
        .send(ClientMessage::AddApprovalRule {
            bot_id,
            rule: RuleDraft {
                kind,
                program: program.to_owned(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            },
        })
        .await;
    let rules = rules_of(client, bot_id).await;
    let id = client
        .until(|message| match message {
            ServerMessage::ApprovalRuleAdded {
                bot_id: of,
                rule_id,
            } if of == bot_id => Some(rule_id),
            _ => None,
        })
        .await;
    assert!(rules.iter().any(|rule| rule.id == id));
    id
}

async fn listed_rules(client: &mut Client, bot_id: i64) -> Vec<ApprovalRule> {
    client
        .send(ClientMessage::ListApprovalRules { bot_id })
        .await;
    rules_of(client, bot_id).await
}

fn in_folder(folder: &str, command: &str) -> String {
    format!("askin {folder} {command}")
}

// US-012: a cut request is never allowed.

#[tokio::test]
async fn full_access_does_not_allow_a_cut_request_and_a_person_can_only_decline_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, conversation, _) = bot(&mut client, PermissionLevel::FullAccess).await;

    client
        .say(
            conversation,
            &format!("asklong {}", APPROVAL_TARGET_BYTES + 1),
        )
        .await;
    let (approval, _) = waiting(&mut client).await;
    let snapshot = client.open(conversation).await;
    assert_eq!(snapshot.pending_approvals, [approval.as_str()]);
    assert!(
        support::events(&snapshot)
            .iter()
            .any(|event| matches!(event, Event::ApprovalRequested { cut: true, .. }))
    );
    assert!(
        !support::events(&snapshot)
            .iter()
            .any(|event| matches!(event, Event::ApprovalResolved { .. }))
    );

    answer(&mut client, conversation, &approval, true).await;
    let (_, _, why) = client.until_not_resolved().await;
    assert!(why.contains("only be declined"), "{why}");
    answer(&mut client, conversation, &approval, false).await;
    assert_eq!(
        resolved(&mut client).await,
        (ApprovalDecision::Declined, None)
    );
    client.until_reply("outcome=reject").await;
    client.until_turn_ends().await;

    // A request just under the cap is read in full, and allowed as before.
    let events = turn(
        &mut client,
        conversation,
        &format!("asklong {APPROVAL_TARGET_BYTES}"),
    )
    .await;
    assert_eq!(
        resolutions(&events),
        [(
            ApprovalDecision::Allowed,
            Some(ApprovalReason::PermissionLevel)
        )]
    );
    assert_eq!(reply(&events), "outcome=allow");
}

// US-001 of the autonomy PRD: a new bot's level.

#[cfg(unix)]
#[tokio::test]
async fn a_bot_created_with_no_level_runs_on_full_access_and_the_floors_still_refuse() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let created = client
        .create_bot(BotDraft {
            name: "Atlas".to_owned(),
            ..BotDraft::default()
        })
        .await;
    assert_eq!(created.bot.permission_level, PermissionLevel::FullAccess);
    let conversation = created.current_conversation_id;
    client.open(conversation).await;
    // A gated request no floor refuses is allowed by the level, and no
    // client answers it.
    let events = turn(&mut client, conversation, "ask rm -rf build").await;
    assert!(!asked(&events), "{events:?}");
    assert_eq!(
        resolutions(&events),
        [(
            ApprovalDecision::Allowed,
            Some(ApprovalReason::PermissionLevel)
        )]
    );
    // One a floor refuses is declined with the floor's reason.
    let events = turn(&mut client, conversation, "ask rm -rf /").await;
    assert!(!asked(&events), "{events:?}");
    assert_eq!(
        resolutions(&events),
        [(ApprovalDecision::Declined, Some(ApprovalReason::Floor))]
    );

    // Ask first named in the draft is kept, and a copy keeps it.
    let careful = client
        .create_bot(BotDraft {
            name: "Careful".to_owned(),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    assert_eq!(careful.bot.permission_level, PermissionLevel::AskFirst);
    client
        .send(ClientMessage::DuplicateBot {
            bot_id: careful.bot.id,
        })
        .await;
    let copy = client.until_created().await;
    assert_ne!(copy.bot.id, careful.bot.id);
    assert_eq!(copy.bot.permission_level, PermissionLevel::AskFirst);
}

// US-014: built-in refusals.

#[cfg(unix)]
#[tokio::test]
async fn full_access_declines_what_a_floor_refuses_without_asking() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, workspace) = bot(&mut client, PermissionLevel::FullAccess).await;
    let data = daemon.data_dir().display().to_string();
    let program = std::fs::canonicalize(env!("CARGO_BIN_EXE_crowbotd")).unwrap();
    // A floor wins over an allow rule that matches the same command.
    add_rule(&mut client, bot_id, RuleKind::Allow, "rm", &["-rf"]).await;
    for command in [
        "ask rm -rf /".to_owned(),
        "ask rm -rf /etc".to_owned(),
        "ask sudo rm -r --force /usr".to_owned(),
        "ask sh -c 'rm -rf /'".to_owned(),
        "ask $'r\\x6d' -rf /home".to_owned(),
        "ask rm -rfvvv /etc".to_owned(),
        "ask bash -c -- 'rm -rf /'".to_owned(),
        "ask mkfs.ext4 /dev/sda1".to_owned(),
        "ask dd if=/dev/zero of=/dev/sda bs=1M".to_owned(),
        "ask shutdown -h now".to_owned(),
        "ask systemctl reboot".to_owned(),
        format!("ask rm -rf {data}"),
        format!("ask rm {}", program.display()),
        in_folder(&workspace, "rm -rf /"),
    ] {
        let events = turn(&mut client, conversation, &command).await;
        assert!(!asked(&events), "{command}: {events:?}");
        assert_eq!(
            resolutions(&events),
            [(ApprovalDecision::Declined, Some(ApprovalReason::Floor))],
            "{command}"
        );
        assert_eq!(reply(&events), "outcome=reject", "{command}");
    }
    // A delete that leaves them whole is allowed as before.
    let events = turn(&mut client, conversation, "ask rm -rf build").await;
    assert_eq!(
        resolutions(&events),
        [(
            ApprovalDecision::Allowed,
            Some(ApprovalReason::PermissionLevel)
        )]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_opaque_command_that_names_a_floor_program_waits_for_a_person_on_full_access() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, _) = bot(&mut client, PermissionLevel::FullAccess).await;

    client.say(conversation, "ask cd x && (rm -rf etc)").await;
    let (approval, target) = waiting(&mut client).await;
    assert_eq!(target.as_deref(), Some("cd x && (rm -rf etc)"));
    assert_eq!(client.next_within(QUIET).await, None);

    // Raising or keeping the level answers nothing: it still waits.
    client
        .update_bot(
            bot_id,
            BotPatch {
                permission_level: Some(PermissionLevel::FullAccess),
                ..BotPatch::default()
            },
        )
        .await;
    let snapshot = client.open(conversation).await;
    assert_eq!(snapshot.pending_approvals, [approval.as_str()]);

    answer(&mut client, conversation, &approval, true).await;
    assert_eq!(
        resolved(&mut client).await,
        (ApprovalDecision::Allowed, None)
    );
    client.until_reply("outcome=allow").await;
}

// US-015: per-bot rules.

#[tokio::test]
async fn a_rule_is_stored_from_a_client_message_with_its_bot_kind_program_and_arguments() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let mut other = daemon.client().await;
    let (bot_id, _, _) = bot(&mut client, PermissionLevel::AskFirst).await;

    let id = add_rule(
        &mut client,
        bot_id,
        RuleKind::Allow,
        "cargo",
        &["test", "--locked"],
    )
    .await;
    // Every attached client hears of it.
    let seen = rules_of(&mut other, bot_id).await;
    let [rule] = seen.as_slice() else {
        panic!("one rule expected, got {seen:?}");
    };
    assert_eq!(rule.id, id);
    assert_eq!(rule.bot_id, bot_id);
    assert_eq!(rule.kind, RuleKind::Allow);
    assert_eq!(rule.program, "cargo");
    assert_eq!(rule.args, ["test", "--locked"]);

    // It survives a restart of the daemon.
    drop(client);
    drop(other);
    let mut daemon = daemon;
    daemon.kill();
    daemon.spawn();
    let mut client = daemon.client().await;
    assert_eq!(listed_rules(&mut client, bot_id).await, seen);

    // A rule is one program with no space, and a few arguments.
    client
        .send(ClientMessage::AddApprovalRule {
            bot_id,
            rule: RuleDraft {
                kind: RuleKind::Allow,
                program: "git status".to_owned(),
                args: Vec::new(),
            },
        })
        .await;
    assert_eq!(client.until_invalid().await, "program");
    client
        .send(ClientMessage::DeleteApprovalRule { rule_id: id })
        .await;
    assert!(rules_of(&mut client, bot_id).await.is_empty());
}

#[tokio::test]
async fn a_refuse_rule_declines_on_full_access_even_with_no_folder() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, workspace) = bot(&mut client, PermissionLevel::FullAccess).await;
    let refuse = add_rule(&mut client, bot_id, RuleKind::Refuse, "git", &["push"]).await;
    add_rule(&mut client, bot_id, RuleKind::Allow, "git", &["push"]).await;

    for command in [
        "ask git push".to_owned(),
        "ask git push origin main".to_owned(),
        "ask /usr/bin/git -C elsewhere push".to_owned(),
        // Both rules match: the refusal wins.
        in_folder(&workspace, "git push"),
    ] {
        let events = turn(&mut client, conversation, &command).await;
        assert!(!asked(&events), "{command}");
        assert_eq!(
            resolutions(&events),
            [(
                ApprovalDecision::Declined,
                Some(ApprovalReason::Rule { id: refuse })
            )],
            "{command}"
        );
        assert_eq!(reply(&events), "outcome=reject");
    }
    let events = turn(&mut client, conversation, "ask git status").await;
    assert_eq!(
        resolutions(&events),
        [(
            ApprovalDecision::Allowed,
            Some(ApprovalReason::PermissionLevel)
        )]
    );
}

#[tokio::test]
async fn an_allow_rule_answers_a_simple_command_in_the_bots_folder_on_ask_first() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, workspace) = bot(&mut client, PermissionLevel::AskFirst).await;
    let cargo = add_rule(&mut client, bot_id, RuleKind::Allow, "cargo", &["test"]).await;
    add_rule(&mut client, bot_id, RuleKind::Allow, "git", &["status"]).await;
    let sub = Path::new(&workspace).join("crate");
    std::fs::create_dir_all(&sub).unwrap();

    for command in [
        in_folder(&workspace, "cargo test"),
        in_folder(&workspace, "cargo test --locked -p crowbotd"),
        in_folder(&sub.display().to_string(), "cargo test"),
    ] {
        let events = turn(&mut client, conversation, &command).await;
        assert!(!asked(&events), "{command}");
        assert_eq!(
            resolutions(&events),
            [(
                ApprovalDecision::Allowed,
                Some(ApprovalReason::Rule { id: cargo })
            )],
            "{command}"
        );
        assert_eq!(reply(&events), "outcome=allow");
    }

    let outside = daemon.folder("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    let escape = Path::new(&workspace).join("crate/../..");
    for command in [
        // A pipe, a list, an expansion: opaque.
        in_folder(&workspace, "cargo test | tee log"),
        in_folder(&workspace, "cargo test && git push"),
        in_folder(&workspace, "cargo test $FILTER"),
        // Another subcommand, another program.
        in_folder(&workspace, "git push"),
        in_folder(&workspace, "./cargo test"),
        // No folder, or a folder outside the bot's.
        "ask cargo test".to_owned(),
        in_folder(&outside.display().to_string(), "cargo test"),
        in_folder(&escape.display().to_string(), "cargo test"),
    ] {
        client.say(conversation, &command).await;
        let (approval, _) = waiting(&mut client).await;
        assert_eq!(client.next_within(QUIET).await, None, "{command}");
        answer(&mut client, conversation, &approval, false).await;
        assert_eq!(
            client.until_turn_ends().await,
            Event::TurnEnded(TurnEnd::Completed)
        );
    }

    // A cut command never matches.
    let long = format!("cargo test {}", "x".repeat(APPROVAL_TARGET_BYTES));
    client
        .say(conversation, &in_folder(&workspace, &long))
        .await;
    let (approval, _) = waiting(&mut client).await;
    assert_eq!(client.next_within(QUIET).await, None);
    answer(&mut client, conversation, &approval, false).await;
    client.until_turn_ends().await;
}

#[tokio::test]
async fn the_rules_as_they_stand_answer_a_request_that_waits() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, _) = bot(&mut client, PermissionLevel::FullAccess).await;
    let refuse = add_rule(&mut client, bot_id, RuleKind::Refuse, "git", &["push"]).await;

    // An opaque command that names the program of a refuse rule waits,
    // until the rule is deleted: Full access then allows it.
    client.say(conversation, "ask (cd sub && git push)").await;
    waiting(&mut client).await;
    assert_eq!(client.next_within(QUIET).await, None);
    client
        .send(ClientMessage::DeleteApprovalRule { rule_id: refuse })
        .await;
    assert_eq!(
        resolved(&mut client).await,
        (
            ApprovalDecision::Allowed,
            Some(ApprovalReason::PermissionLevel)
        )
    );
    client.until_reply("outcome=allow").await;
    client.until_turn_ends().await;

    // A request that waits on Ask first is declined by a rule added since.
    client
        .update_bot(
            bot_id,
            BotPatch {
                permission_level: Some(PermissionLevel::AskFirst),
                ..BotPatch::default()
            },
        )
        .await;
    client.say(conversation, "ask git push").await;
    waiting(&mut client).await;
    let added = add_rule(&mut client, bot_id, RuleKind::Refuse, "git", &["push"]).await;
    assert_eq!(
        resolved(&mut client).await,
        (
            ApprovalDecision::Declined,
            Some(ApprovalReason::Rule { id: added })
        )
    );
    client.until_reply("outcome=reject").await;
}

#[tokio::test]
async fn no_daemon_tool_prompt_or_file_makes_a_rule() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, workspace) = bot(&mut client, PermissionLevel::FullAccess).await;

    // The daemon serves no tool that writes a rule.
    let listed = client.ask(conversation, r#"mcp tools/list {}"#).await;
    let listed = listed.strip_prefix("answer=").unwrap_or(&listed);
    let tools: serde_json::Value = serde_json::from_str(listed).unwrap();
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(!names.is_empty());
    assert!(
        names
            .iter()
            .all(|name| !name.contains("rule") && !name.contains("approval")),
        "{names:?}"
    );
    let called = client
        .ask(
            conversation,
            r#"mcpcall add_approval_rule {"kind":"allow","program":"git","args":["push"]}"#,
        )
        .await;
    assert!(
        called.contains("no tool named add_approval_rule"),
        "{called}"
    );

    // Nor does a prompt, or a file in the bot's folder.
    std::fs::write(
        Path::new(&workspace).join("approval_rules.json"),
        r#"[{"kind":"allow","program":"git","args":["push"]}]"#,
    )
    .unwrap();
    client
        .ask(
            conversation,
            r#"say {"type":"add_approval_rule","data":{"kind":"allow","program":"git"}}"#,
        )
        .await;
    assert!(listed_rules(&mut client, bot_id).await.is_empty());
}

// US-016: an answer is stored before it is given.

/// Makes every write of an allowed approval fail, as a full disk would.
fn refuse_allowed_answers(database: &Path) {
    let connection = rusqlite::Connection::open(database).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER no_allowed_answer BEFORE INSERT ON events
             WHEN new.kind = 'approval_resolved'
                 AND json_extract(new.payload, '$.data.decision') = 'allowed'
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
}

#[tokio::test]
async fn an_answer_that_cannot_be_stored_declines_the_request_and_fails_the_turn() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, _) = bot(&mut client, PermissionLevel::FullAccess).await;

    // Stored first: the answer of the daemon is in the database once the
    // agent has it.
    let events = turn(&mut client, conversation, "ask Write notes.txt").await;
    assert_eq!(reply(&events), "outcome=allow");
    let stored = support::events(&client.open(conversation).await);
    assert!(stored.iter().any(|event| matches!(
        event,
        Event::ApprovalResolved {
            decision: ApprovalDecision::Allowed,
            ..
        }
    )));

    refuse_allowed_answers(&daemon.database());
    let events = turn(&mut client, conversation, "ask Write notes.txt").await;
    assert_eq!(
        resolutions(&events),
        [(
            ApprovalDecision::Declined,
            Some(ApprovalReason::NotRecorded)
        )]
    );
    assert_eq!(reply(&events), "outcome=reject");
    let Some(Event::TurnFailed { message, .. }) = events.last() else {
        panic!("the turn did not fail: {events:?}");
    };
    assert!(message.contains("store"), "{message}");

    // A person's answer goes the same way.
    client
        .update_bot(
            bot_id,
            BotPatch {
                permission_level: Some(PermissionLevel::AskFirst),
                ..BotPatch::default()
            },
        )
        .await;
    client.say(conversation, "ask Write notes.txt").await;
    let (approval, _) = waiting(&mut client).await;
    answer(&mut client, conversation, &approval, true).await;
    assert_eq!(
        resolved(&mut client).await,
        (
            ApprovalDecision::Declined,
            Some(ApprovalReason::NotRecorded)
        )
    );
    client.until_reply("outcome=reject").await;
    let Event::TurnFailed { message, .. } = client.until_turn_ends().await else {
        panic!("the turn did not fail");
    };
    assert!(message.contains("store"), "{message}");
}

// US-046 of EP-012: a rule made from a request that waits, and the refusals
// built into the daemon, which a client lists.

/// The request that waits, with the command a person may make a rule of.
async fn offered(client: &mut Client) -> (String, Option<RuleCommand>) {
    match client
        .until_event(|event| matches!(event, Event::ApprovalRequested { .. }))
        .await
    {
        Event::ApprovalRequested { id, command, .. } => (id, command),
        _ => unreachable!(),
    }
}

/// Makes a rule of the command a request offered, as the client does, and
/// returns the rule's id with the answer the rule gave the request.
async fn rule_from(
    client: &mut Client,
    bot_id: i64,
    kind: RuleKind,
    command: &RuleCommand,
) -> (i64, (ApprovalDecision, Option<ApprovalReason>)) {
    client
        .send(ClientMessage::AddApprovalRule {
            bot_id,
            rule: RuleDraft {
                kind,
                program: command.program.clone(),
                args: command.args.clone(),
            },
        })
        .await;
    let (mut added, mut answer) = (None, None);
    while added.is_none() || answer.is_none() {
        match client.next().await {
            ServerMessage::ApprovalRuleAdded {
                bot_id: of,
                rule_id,
            } if of == bot_id => added = Some(rule_id),
            ServerMessage::ConversationEvent {
                event:
                    Event::ApprovalResolved {
                        decision, reason, ..
                    },
                ..
            } => answer = Some((decision, reason)),
            ServerMessage::Error { message } => panic!("refused: {message}"),
            _ => {}
        }
    }
    (added.unwrap(), answer.unwrap())
}

#[tokio::test]
async fn a_rule_made_from_a_waiting_request_is_stored_and_answers_it() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, workspace) = bot(&mut client, PermissionLevel::AskFirst).await;

    // A simple command run in the bot's folder: an allow rule of it answers it.
    client
        .say(conversation, &in_folder(&workspace, "cargo test --locked"))
        .await;
    let (_, command) = offered(&mut client).await;
    let command = command.expect("a simple command is offered");
    assert_eq!(
        command,
        RuleCommand {
            program: "cargo".to_owned(),
            args: vec!["test".to_owned(), "--locked".to_owned()],
            allowable: true,
        }
    );
    let (allow, given) = rule_from(&mut client, bot_id, RuleKind::Allow, &command).await;
    assert_eq!(
        given,
        (
            ApprovalDecision::Allowed,
            Some(ApprovalReason::Rule { id: allow })
        )
    );
    client.until_reply("outcome=allow").await;
    client.until_turn_ends().await;
    let rules = listed_rules(&mut client, bot_id).await;
    assert!(rules.iter().any(|rule| rule.id == allow
        && rule.kind == RuleKind::Allow
        && rule.program == "cargo"
        && rule.args == ["test", "--locked"]));
    // The same command later runs with no request.
    let events = turn(
        &mut client,
        conversation,
        &in_folder(&workspace, "cargo test --locked"),
    )
    .await;
    assert!(!asked(&events));

    // With no folder an allow rule would not answer it: only a refuse rule
    // is offered, and it declines the request.
    client.say(conversation, "ask git push").await;
    let (_, command) = offered(&mut client).await;
    let command = command.expect("a simple command is offered");
    assert!(!command.allowable);
    let (refuse, given) = rule_from(&mut client, bot_id, RuleKind::Refuse, &command).await;
    assert_eq!(
        given,
        (
            ApprovalDecision::Declined,
            Some(ApprovalReason::Rule { id: refuse })
        )
    );
    client.until_reply("outcome=reject").await;
    client.until_turn_ends().await;

    // An opaque or a cut request offers no rule at all.
    let long = format!("cargo test {}", "x".repeat(APPROVAL_TARGET_BYTES));
    for command in [
        in_folder(&workspace, "cargo test | tee log"),
        in_folder(&workspace, &long),
    ] {
        client.say(conversation, &command).await;
        let (approval, offer) = offered(&mut client).await;
        assert_eq!(offer, None, "{command}");
        answer(&mut client, conversation, &approval, false).await;
        client.until_turn_ends().await;
    }
}

#[tokio::test]
async fn the_rules_of_a_bot_come_with_the_refusals_built_into_the_daemon() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, _, _) = bot(&mut client, PermissionLevel::AskFirst).await;
    client
        .send(ClientMessage::ListApprovalRules { bot_id })
        .await;
    let (rules, built_in) = client
        .until(|message| match message {
            ServerMessage::ApprovalRules {
                bot_id: of,
                rules,
                built_in,
            } if of == bot_id => Some((rules, built_in)),
            _ => None,
        })
        .await;
    assert!(rules.is_empty());
    assert!(
        built_in
            .iter()
            .any(|line| line == "Shut down or restart the computer"),
        "{built_in:?}"
    );
    assert!(
        built_in
            .iter()
            .any(|line| line.starts_with("Delete, move, or write over Crow Bot's data"))
    );
}

// EP-003 of `tasks/prd-crow-bot-hermes-parity.md`: Full access refuses
// what Hermes Agent refuses.

/// What the daemon did with the one request of a turn.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// It answered with no person.
    Answered(Vec<(ApprovalDecision, Option<ApprovalReason>)>),
    /// It waited for a person, who declined.
    Waited,
}

// Read by the tests of the floors of the home folder and of lists, which
// run on Unix only.
#[cfg_attr(not(unix), allow(dead_code))]
const FLOOR: (ApprovalDecision, Option<ApprovalReason>) =
    (ApprovalDecision::Declined, Some(ApprovalReason::Floor));
// Read by the tests of the floors of the home folder and of lists, which
// run on Unix only.
#[cfg_attr(not(unix), allow(dead_code))]
const LEVEL: (ApprovalDecision, Option<ApprovalReason>) = (
    ApprovalDecision::Allowed,
    Some(ApprovalReason::PermissionLevel),
);

async fn outcome(client: &mut Client, conversation_id: i64, prompt: &str) -> Outcome {
    client.say(conversation_id, prompt).await;
    let mut events = Vec::new();
    loop {
        if let ServerMessage::ConversationEvent {
            conversation_id: about,
            event,
            ..
        } = client.next().await
            && about == conversation_id
        {
            if let Event::ApprovalRequested { id, .. } = &event {
                let id = id.clone();
                answer(client, conversation_id, &id, false).await;
                client.until_turn_ends().await;
                return Outcome::Waited;
            }
            let ended = event.ends_turn();
            events.push(event);
            if ended {
                return Outcome::Answered(resolutions(&events));
            }
        }
    }
}

async fn expect_all(client: &mut Client, conversation_id: i64, cases: &[(String, Outcome)]) {
    for (prompt, expected) in cases {
        assert_eq!(
            &outcome(client, conversation_id, prompt).await,
            expected,
            "{prompt}"
        );
    }
}

// Read by the tests of the floors of the home folder and of lists, which
// run on Unix only.
#[cfg_attr(not(unix), allow(dead_code))]
fn floor(prompt: impl Into<String>) -> (String, Outcome) {
    (prompt.into(), Outcome::Answered(vec![FLOOR]))
}

// Read by the tests of the floors of the home folder and of lists, which
// run on Unix only.
#[cfg_attr(not(unix), allow(dead_code))]
fn allowed(prompt: impl Into<String>) -> (String, Outcome) {
    (prompt.into(), Outcome::Answered(vec![LEVEL]))
}

fn waits(prompt: impl Into<String>) -> (String, Outcome) {
    (prompt.into(), Outcome::Waited)
}

// US-005: lists and pipelines.

#[cfg(unix)]
#[tokio::test]
async fn full_access_reads_each_command_of_a_list_and_follows_a_literal_cd() {
    let daemon = Daemon::start_at_home();
    let mut client = daemon.client().await;
    let (_, conversation, _) = bot(&mut client, PermissionLevel::FullAccess).await;
    expect_all(
        &mut client,
        conversation,
        &[
            floor(r"ask cd && r\m -rf ."),
            floor("ask sync; init 0"),
            floor("ask sh -c \"cd / && rm -rf etc\""),
            waits("ask cd \"$DIR\" && rm -rf ."),
            allowed("ask cd build && rm -rf out"),
            allowed("ask /usr/bin/zsh -lc \"ls -a; rg --files --hidden | head -45\""),
            allowed("ask grep -r mkfs docs | wc -l"),
            // A part in a subshell, a substitution, or after `eval` that
            // names a floor program waits.
            waits("ask ls; (cd x && rm -rf y)"),
            waits("ask ls; echo $(rm -rf y)"),
            waits("ask ls; eval rm -rf y"),
            // A shell that reads a script from its input runs words no
            // floor read as a command.
            waits("ask echo 'rm -rf /' | sh"),
        ],
    )
    .await;
}

#[tokio::test]
async fn an_allow_rule_never_answers_a_list() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (bot_id, conversation, workspace) = bot(&mut client, PermissionLevel::AskFirst).await;
    add_rule(&mut client, bot_id, RuleKind::Allow, "cargo", &["test"]).await;
    expect_all(
        &mut client,
        conversation,
        &[
            (
                in_folder(&workspace, "cargo test"),
                Outcome::Answered(vec![(
                    ApprovalDecision::Allowed,
                    Some(ApprovalReason::Rule { id: 1 }),
                )]),
            ),
            waits(in_folder(&workspace, "cargo test && rm -rf target")),
        ],
    )
    .await;
}

// US-006: the home folder's names and redirections.

#[cfg(unix)]
#[tokio::test]
async fn full_access_reads_the_home_folder_and_redirections() {
    let daemon = Daemon::start_at_home();
    let mut client = daemon.client().await;
    let (_, conversation, _) = bot(&mut client, PermissionLevel::FullAccess).await;
    expect_all(
        &mut client,
        conversation,
        &[
            floor("ask rm -rf ~"),
            floor("ask rm -rf \"$HOME\""),
            floor("ask cat /dev/zero > /dev/sda"),
            allowed("ask ls ~/projects"),
            waits("ask rm -rf $OTHER"),
        ],
    )
    .await;
}

// US-007: `find -exec`, more wrappers, and more programs.

#[cfg(unix)]
#[tokio::test]
async fn full_access_reads_find_exec_more_wrappers_and_more_programs() {
    let daemon = Daemon::start_at_home();
    let mut client = daemon.client().await;
    let (bot_id, conversation, _) = bot(&mut client, PermissionLevel::FullAccess).await;
    let home = daemon.home().display().to_string();
    expect_all(
        &mut client,
        conversation,
        &[
            floor("ask find ~ -delete"),
            floor(format!("ask find {home} -exec rm -rf '{{}}' +")),
            allowed("ask find . -name '*.o' -exec rm {} +"),
            floor("ask toybox rm -rf /"),
            waits("ask chroot /srv/jail rm -rf /etc"),
            floor("ask :(){ :|:& };:"),
            floor("ask kill -9 -1"),
            allowed("ask kill -9 1234"),
        ],
    )
    .await;
    let built_in = built_in(&mut client, bot_id).await;
    for floor in ["kill -1", "fork bomb", "blkdiscard", "with rm or find"] {
        assert!(
            built_in.iter().any(|line| line.contains(floor)),
            "{floor}: {built_in:?}"
        );
    }
}

// US-008: the daemon's files against every write verb.

#[cfg(unix)]
#[tokio::test]
async fn full_access_keeps_the_daemon_safe_from_every_write_verb() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let (_, conversation, workspace) = bot(&mut client, PermissionLevel::FullAccess).await;
    let database = daemon.database().display().to_string();
    let data = daemon.data_dir().display().to_string();
    // The database, from the bot's folder by a relative path.
    let workspace = Path::new(&workspace);
    let up = workspace
        .strip_prefix(daemon.data_dir())
        .unwrap()
        .components()
        .map(|_| "..")
        .collect::<Vec<_>>()
        .join("/");
    expect_all(
        &mut client,
        conversation,
        &[
            floor(format!("ask unlink {database}")),
            floor(format!("ask mv {data} /tmp/x")),
            floor(format!("ask echo x > {database}")),
            allowed(format!("ask cat {database}")),
            floor(format!("ask truncate -s0 {up}/crowbot.db")),
            // A glob is read on the disk, and a parameter may name any file.
            floor(format!("ask mv {}? /tmp/x", &data[..data.len() - 1])),
            waits("ask cp notes.txt $OUT"),
        ],
    )
    .await;
}

// US-009: file edits.

#[cfg(unix)]
#[tokio::test]
async fn full_access_refuses_an_edit_of_a_credential_or_of_the_daemon() {
    let daemon = Daemon::start_at_home();
    let mut client = daemon.client().await;
    let (bot_id, conversation, workspace) = bot(&mut client, PermissionLevel::FullAccess).await;
    let home = daemon.home();
    let database = daemon.database().display().to_string();
    let keys = home.join(".ssh/authorized_keys");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(&keys, "").unwrap();
    let workspace = Path::new(&workspace);
    std::fs::create_dir_all(workspace).unwrap();
    std::os::unix::fs::symlink(&keys, workspace.join("keys")).unwrap();
    let keys = keys.display().to_string();
    let main = workspace.join("src/main.rs").display().to_string();
    expect_all(
        &mut client,
        conversation,
        &[
            // Claude names the file in `rawInput.file_path`.
            floor(format!("askwrite {database}")),
            // ChatGPT names it in `locations[0].path`.
            floor(format!("askfile {keys}")),
            waits(format!("askfile {}", home.join(".bashrc").display())),
            floor(format!("askfile {main} {keys}")),
            waits("askfile"),
            floor(format!("askfile {}", workspace.join("keys").display())),
            allowed(format!("askfile {main}")),
            allowed(format!("askwrite {main}")),
        ],
    )
    .await;
    let built_in = built_in(&mut client, bot_id).await;
    for floor in ["Edit your SSH keys", "~/.bashrc"] {
        assert!(
            built_in.iter().any(|line| line.contains(floor)),
            "{floor}: {built_in:?}"
        );
    }
}

// Read by the tests of the floors of the home folder and of lists, which
// run on Unix only.
#[cfg_attr(not(unix), allow(dead_code))]
async fn built_in(client: &mut Client, bot_id: i64) -> Vec<String> {
    client
        .send(ClientMessage::ListApprovalRules { bot_id })
        .await;
    client
        .until(|message| match message {
            ServerMessage::ApprovalRules {
                bot_id: of,
                built_in,
                ..
            } if of == bot_id => Some(built_in),
            _ => None,
        })
        .await
}
