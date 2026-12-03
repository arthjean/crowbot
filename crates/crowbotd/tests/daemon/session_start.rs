//! EP-011 of the parity PRD: the daemon times the start of a provider
//! session phase by phase, and logs one line for each start
//! (`src/provider/start_clock.rs`).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crowbot_protocol::{ApprovalDecision, BotDraft, ClientMessage, Event, ServerMessage};

use crate::support::{self, Client, Daemon, eventually};

/// The phases a start of the scripted agent goes through, in order. The
/// sandbox check is Codex's alone.
const PHASES: [&str; 8] = [
    "skills projection",
    "plan",
    "runtime check",
    "prepare",
    "spawn to initialize",
    "session/new",
    "settings",
    "prompt to first event",
];

/// A start's line of the log: its kind (`new` or `resumed`), its total, and
/// the time of each phase, in milliseconds.
#[derive(Debug)]
pub struct StartLine {
    pub provider: String,
    pub resumed: bool,
    pub total: u64,
    pub phases: Vec<(String, u64)>,
}

fn millis(text: &str) -> Option<u64> {
    text.trim().strip_suffix(" ms")?.trim().parse().ok()
}

fn phases_of(text: &str) -> Vec<(String, u64)> {
    text.split(", ")
        .filter_map(|part| {
            let (name, value) = part.strip_suffix(" ms")?.rsplit_once(' ')?;
            Some((name.to_owned(), value.parse().ok()?))
        })
        .collect()
}

/// The lines of the starts that completed, for `conversation`, in order.
pub fn start_lines(log: &str, conversation: Option<i64>) -> Vec<StartLine> {
    log.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("[crowbotd] session start of conversation ")?;
            let (id, rest) = rest.split_once(' ')?;
            if conversation.is_some_and(|wanted| id.parse() != Ok(wanted)) {
                return None;
            }
            let rest = rest.strip_prefix('(')?;
            let (kind, rest) = rest.split_once(") in ")?;
            let (provider, kind) = kind.split_once(", ")?;
            let (total, phases) = rest.split_once(": ")?;
            Some(StartLine {
                provider: provider.to_owned(),
                resumed: kind == "resumed",
                total: millis(total)?,
                phases: phases_of(phases),
            })
        })
        .collect()
}

/// The times from a prompt to a running session to its first agent event.
/// The times from a prompt to a running session to its first agent event,
/// of the conversations `among` names, or of every one.
pub fn prompt_times(log: &str, provider: &str, among: Option<&[i64]>) -> Vec<u64> {
    log.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("[crowbotd] prompt of conversation ")?;
            let (id, rest) = rest.split_once(&format!(" ({provider}): first event in "))?;
            let id: i64 = id.parse().ok()?;
            if among.is_some_and(|among| !among.contains(&id)) {
                return None;
            }
            millis(rest)
        })
        .collect()
}

#[tokio::test]
async fn a_session_start_logs_the_time_of_each_phase() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let conversation = client.new_conversation().await;
    client.ask(conversation, "hello").await;
    assert!(eventually(Duration::from_secs(10), || {
        !start_lines(&daemon.log(), Some(conversation)).is_empty()
    }));
    let log = daemon.log();
    let lines = start_lines(&log, Some(conversation));
    assert_eq!(lines.len(), 1, "{log}");
    let line = &lines[0];
    assert!(!line.resumed);
    let names: Vec<&str> = line.phases.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, PHASES, "{log}");
    let sum: u64 = line.phases.iter().map(|(_, took)| took).sum();
    // Each phase is rounded down to the millisecond.
    assert!(
        sum <= line.total && line.total <= sum + PHASES.len() as u64,
        "{log}"
    );

    // A prompt to the session that runs logs its own time, and no start.
    client.ask(conversation, "again").await;
    assert!(eventually(Duration::from_secs(10), || {
        !prompt_times(&daemon.log(), &line.provider, None).is_empty()
    }));
    assert_eq!(start_lines(&daemon.log(), Some(conversation)).len(), 1);
}

#[tokio::test]
async fn a_session_start_that_fails_names_its_phase() {
    let daemon = Daemon::start_with_missing_agent();
    let mut client = daemon.client().await;
    let conversation = client.new_conversation().await;
    client.say(conversation, "hello").await;
    let end = client.until_turn_ends().await;
    assert!(matches!(end, Event::TurnFailed { .. }), "{end:?}");
    let failed = |log: &str| {
        log.lines()
            .find(|line| {
                line.starts_with(&format!(
                    "[crowbotd] session start of conversation {conversation} "
                )) && line.contains(" failed in ")
            })
            .map(str::to_owned)
    };
    assert!(eventually(Duration::from_secs(10), || failed(
        &daemon.log()
    )
    .is_some()));
    let line = failed(&daemon.log()).unwrap();
    assert!(
        line.contains(" failed in spawn to initialize after "),
        "{line}"
    );
    assert!(
        line.contains("runtime check ") && line.contains("prepare "),
        "{line}"
    );
    assert!(start_lines(&daemon.log(), Some(conversation)).is_empty());
}

fn median(mut values: Vec<u64>) -> Option<u64> {
    values.sort_unstable();
    let count = values.len();
    match count {
        0 => None,
        _ if count % 2 == 1 => Some(values[count / 2]),
        _ => Some((values[count / 2 - 1] + values[count / 2]) / 2),
    }
}

/// Sends `text` and waits for the turn to end; returns the time to its first
/// agent event as the client sees it, and how it ended, or the daemon's log
/// when nothing came for three minutes.
async fn timed_turn(
    daemon: &Daemon,
    client: &mut Client,
    conversation: i64,
    text: &str,
) -> (Option<u64>, Event) {
    let sent = Instant::now();
    client.say(conversation, text).await;
    let mut first = None;
    loop {
        let Some(message) = client.next_within(Duration::from_secs(180)).await else {
            panic!(
                "nothing came for three minutes; the daemon's log:\n{}",
                daemon.log()
            );
        };
        if let ServerMessage::ConversationEvent {
            conversation_id,
            event,
            ..
        } = message
            && conversation_id == conversation
        {
            if first.is_none()
                && matches!(
                    event,
                    Event::MessageText(_)
                        | Event::ThoughtText(_)
                        | Event::ToolCallStarted { .. }
                        | Event::ApprovalRequested { .. }
                )
            {
                first = Some(u64::try_from(sent.elapsed().as_millis()).unwrap_or(u64::MAX));
            }
            // The timing is of the start: an agent that wants a tool is
            // told no, and answers without it.
            if let Event::ApprovalRequested { id, .. } = &event {
                client
                    .send(ClientMessage::ResolveApproval {
                        conversation_id: conversation,
                        approval_id: id.clone(),
                        decision: ApprovalDecision::Declined,
                    })
                    .await;
            }
            if event.ends_turn() {
                return (first, event);
            }
        }
    }
}

/// US-032 on real providers: five new conversations each send one message,
/// then five messages go to a conversation whose session runs, and the
/// medians of the logged phases are printed for `docs/harness-providers.md`.
/// It spends the user's own usage, so it runs only on request, with
/// `CROWBOT_REAL_PROVIDERS` naming the data folder of the user's daemon,
/// `CROWBOT_CLAUDE_EXE` the Claude agent, and `CROWBOT_REAL_PROVIDER` one
/// provider when only one should run:
/// `cargo test -p crowbotd --test daemon real_session_start -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "runs real turns on each signed-in provider, with the user's own sign-ins"]
async fn real_session_start_phases() {
    if std::env::var_os(support::REAL_PROVIDERS).is_none() {
        eprintln!("skipped: {} is not set", support::REAL_PROVIDERS);
        return;
    }
    let daemon = Daemon::start_with_real_providers();
    let mut client = daemon.client().await;
    if let Ok(claude) = std::env::var("CROWBOT_CLAUDE_EXE") {
        client
            .send(ClientMessage::SetProviderExecutable {
                provider: "claude".to_owned(),
                path: Some(claude),
            })
            .await;
    }
    let only = std::env::var("CROWBOT_REAL_PROVIDER").ok();
    if only.as_deref().is_none_or(|only| only == "grok") {
        support::sign_in_real_grok(&mut client).await;
    }
    // The daemon starts a session when a conversation opens only for a
    // provider its last check found ready, as a client's list asks.
    client.send(ClientMessage::ListProviders).await;
    let listed = client
        .until(|message| match message {
            ServerMessage::Providers(providers) => Some(providers),
            _ => None,
        })
        .await;
    let mut checking: Vec<String> = listed
        .iter()
        .filter(|status| status.checking)
        .map(|status| status.id.clone())
        .collect();
    while !checking.is_empty() {
        if let ServerMessage::ProviderChanged(status) = client.next_within_minutes().await
            && !status.checking
        {
            checking.retain(|id| *id != status.id);
        }
    }
    client.send(ClientMessage::ListProviders).await;
    let listed = client
        .until(|message| match message {
            ServerMessage::Providers(providers) => Some(providers),
            _ => None,
        })
        .await;
    for status in &listed {
        println!("{} checked: {:?}", status.id, status.state);
    }
    for provider in ["claude", "codex", "grok"] {
        if only.as_deref().is_some_and(|only| only != provider) {
            continue;
        }
        let bot = client
            .create_bot(BotDraft {
                name: format!("Timed {provider}"),
                provider: Some(provider.to_owned()),
                ..BotDraft::default()
            })
            .await;
        let mut seen = Vec::new();
        let mut conversation = bot.current_conversation_id;
        let mut failed = None;
        for round in 0..5 {
            if round > 0 {
                client
                    .send(ClientMessage::NewConversation { bot_id: bot.bot.id })
                    .await;
                conversation = client
                    .until(|message| match message {
                        ServerMessage::ConversationCreated(summary) => Some(summary.id),
                        _ => None,
                    })
                    .await;
            }
            client.open(conversation).await;
            let (first, end) = timed_turn(
                &daemon,
                &mut client,
                conversation,
                "Who is Zoé? Answer in a few words from what you know, without any tool.",
            )
            .await;
            println!("{provider} new #{round}: client first event {first:?} ms, end {end:?}");
            if let Event::TurnFailed { message, .. } = &end {
                failed = Some(message.clone());
                break;
            }
            seen.push(conversation);
        }
        if let Some(message) = failed {
            println!("{provider}: not observed, the turn failed: {message}");
            continue;
        }
        // The last conversation's session runs: five more messages to it.
        for round in 0..5 {
            let (first, end) = timed_turn(
                &daemon,
                &mut client,
                conversation,
                "And in one word, what is the capital of France? Answer without any tool.",
            )
            .await;
            println!("{provider} live #{round}: client first event {first:?} ms, end {end:?}");
        }
        let live_conversation = [conversation];
        eventually(Duration::from_secs(10), || {
            prompt_times(&daemon.log(), provider, Some(&live_conversation)).len() >= 5
        });
        // US-033: a new conversation opened, and its first message sent 15
        // seconds later, goes to the session started when it opened.
        let mut ahead = Vec::new();
        for round in 0..5 {
            client
                .send(ClientMessage::NewConversation { bot_id: bot.bot.id })
                .await;
            let opened = client
                .until(|message| match message {
                    ServerMessage::ConversationCreated(summary) => Some(summary.id),
                    _ => None,
                })
                .await;
            client.open(opened).await;
            tokio::time::sleep(Duration::from_secs(15)).await;
            let (first, end) = timed_turn(
                &daemon,
                &mut client,
                opened,
                "Who is Zoé? Answer in a few words from what you know, without any tool.",
            )
            .await;
            println!(
                "{provider} opened ahead #{round}: client first event {first:?} ms, end {end:?}"
            );
            ahead.push(opened);
        }
        eventually(Duration::from_secs(10), || {
            prompt_times(&daemon.log(), provider, Some(&ahead)).len() >= 5
        });
        let log = daemon.log();
        let lines: Vec<StartLine> = seen
            .iter()
            .flat_map(|id| start_lines(&log, Some(*id)))
            .filter(|line| line.provider == provider)
            .collect();
        let mut by_phase: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        let mut order = Vec::new();
        for line in &lines {
            for (name, took) in &line.phases {
                if !order.contains(name) {
                    order.push(name.clone());
                }
                by_phase.entry(name.clone()).or_default().push(*took);
            }
        }
        println!("{provider}: {} starts", lines.len());
        for name in &order {
            println!(
                "{provider} median {name}: {:?} ms of {:?}",
                median(by_phase[name].clone()),
                by_phase[name]
            );
        }
        let before: Vec<u64> = lines
            .iter()
            .map(|line| {
                line.phases
                    .iter()
                    .filter(|(name, _)| name != "prompt to first event")
                    .map(|(_, took)| took)
                    .sum()
            })
            .collect();
        println!(
            "{provider} median before the prompt: {:?} ms of {before:?}",
            median(before.clone())
        );
        println!(
            "{provider} median total: {:?} ms",
            median(lines.iter().map(|line| line.total).collect())
        );
        let live = prompt_times(&log, provider, Some(&live_conversation));
        println!(
            "{provider} median live prompt to first event: {:?} ms of {live:?}",
            median(live.clone())
        );
        let started_ahead = ahead
            .iter()
            .filter(|id| {
                log.contains(&format!(
                    "session start of conversation {id} ({provider}, new) ready ahead in "
                ))
            })
            .count();
        let opened = prompt_times(&log, provider, Some(&ahead));
        let target = median(live).map(|live| live + live / 10);
        println!(
            "{provider} opened ahead: {started_ahead} of {} started ahead; median first message to first event: {:?} ms of {opened:?}; target {target:?} ms",
            ahead.len(),
            median(opened.clone())
        );
    }
}
