//! EP-011 of the parity PRD: the daemon times the start of a provider
//! session phase by phase, and logs one line for each start
//! (`src/provider/start_clock.rs`).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crowbot_protocol::{
    ApprovalDecision, BotDraft, ClientMessage, Event, PermissionLevel, ServerMessage,
};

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
    /// What the line says of the host: `host started` or `host reused`.
    pub host: String,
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
            let (total, host) = total.split_once(", ").unwrap_or((total, ""));
            Some(StartLine {
                provider: provider.to_owned(),
                resumed: kind == "resumed",
                host: host.to_owned(),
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
    assert_eq!(line.host, "host started", "{log}");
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

// US-015 of the provider hosts PRD: the start log names the host.

/// The phases of a session that opens in a host that runs: no runtime
/// check, spawn, or `initialize`.
const REUSED_PHASES: [&str; 6] = [
    "skills projection",
    "plan",
    "prepare",
    "session/new",
    "settings",
    "prompt to first event",
];

#[tokio::test]
async fn a_session_on_a_running_host_logs_the_host_as_reused_with_none_of_its_phases() {
    let daemon = Daemon::start();
    let mut client = daemon.client().await;
    let first = client.new_conversation().await;
    client.ask(first, "hello").await;
    let second = client.new_conversation().await;
    client.ask(second, "hello").await;
    assert!(eventually(Duration::from_secs(10), || {
        !start_lines(&daemon.log(), Some(second)).is_empty()
    }));
    let log = daemon.log();
    let started = &start_lines(&log, Some(first))[0];
    assert_eq!(started.host, "host started", "{log}");
    let names: Vec<&str> = started
        .phases
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    for phase in ["runtime check", "spawn to initialize"] {
        assert_eq!(
            names.iter().filter(|name| **name == phase).count(),
            1,
            "{log}"
        );
    }
    let reused = &start_lines(&log, Some(second))[0];
    assert_eq!(reused.host, "host reused", "{log}");
    let names: Vec<&str> = reused
        .phases
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, REUSED_PHASES, "{log}");
    // One agent process held both sessions.
    let processes: std::collections::BTreeSet<String> = daemon
        .journal()
        .iter()
        .filter(|line| line.starts_with("session/new "))
        .filter_map(|line| line.rsplit_once(' ').map(|(_, pid)| pid.to_owned()))
        .collect();
    assert_eq!(processes.len(), 1, "{:?}", daemon.journal());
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
    // The phase is the host's: the session was starting it.
    assert!(line.contains(" ms in all), host started: "), "{line}");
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

/// A daemon on the user's real providers, its client once every provider was
/// checked, and the one provider `CROWBOT_REAL_PROVIDER` names; `None` (said
/// once) when `CROWBOT_REAL_PROVIDERS` is not set.
async fn real_daemon() -> Option<(Daemon, Client, Option<String>)> {
    if std::env::var_os(support::REAL_PROVIDERS).is_none() {
        eprintln!("skipped: {} is not set", support::REAL_PROVIDERS);
        return None;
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
    Some((daemon, client, only))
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
    let Some((daemon, mut client, only)) = real_daemon().await else {
        return;
    };
    for provider in ["claude", "codex", "grok"] {
        if only.as_deref().is_some_and(|only| only != provider) {
            continue;
        }
        let bot = client
            .create_bot(BotDraft {
                name: format!("Timed {provider}"),
                provider: Some(provider.to_owned()),
                permission_level: Some(PermissionLevel::AskFirst),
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

// US-017 of the provider hosts PRD: the first message of a conversation
// opened 15 seconds before, against a message to a live session.

/// The message both sides of a pair send.
const ZOE: &str = "Who is Zoé? Answer in a few words from what you know, without any tool.";
/// Pairs per round; a run adds a round while the interval is too wide.
const PAIRS_PER_ROUND: usize = 20;
/// The most pairs of a run (A3 of the PRD).
const MOST_PAIRS: usize = 60;
/// The target of the local overhead: the upper bound of the interval of
/// the difference of its medians, a first message against a live one, in
/// milliseconds; also the widest interval that ends a run early (A3).
const TARGET_MS: f64 = 100.0;
/// The most failed pairs a run may hold.
const FAILED_PAIRS: usize = 2;
/// The most pairs a run sends, measured or not: a Claude turn that starts
/// with text leaves its pair unmeasured (`claude_wait`).
const MOST_SENT: usize = 2 * MOST_PAIRS;
/// The resamples of the bootstrap.
const RESAMPLES: usize = 10_000;
/// How long a provider may take to write its record of a turn.
const RECORD_PATIENCE: Duration = Duration::from_secs(15);

fn median_of(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let count = values.len();
    if count == 0 {
        return f64::NAN;
    }
    if count % 2 == 1 {
        values[count / 2]
    } else {
        (values[count / 2 - 1] + values[count / 2]) / 2.0
    }
}

/// `statistic` of `pairs`, and its 95% percentile bootstrap interval: the
/// pairs are drawn again with replacement `RESAMPLES` times, as pairs, since
/// the two sides of a pair ran one after the other. The draws come from a
/// fixed seed, so the same pairs give the same interval.
fn bootstrap<T: Copy>(pairs: &[T], statistic: &dyn Fn(&[T]) -> f64) -> (f64, f64, f64) {
    let point = statistic(pairs);
    // xorshift64*: enough to draw indexes, and no dependency.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut draw = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    let count = pairs.len() as u64;
    let mut drawn = Vec::with_capacity(pairs.len());
    let mut values: Vec<f64> = (0..RESAMPLES)
        .map(|_| {
            drawn.clear();
            drawn.extend(
                (0..pairs.len())
                    .map(|_| pairs[usize::try_from(draw() % count).unwrap_or_default()]),
            );
            statistic(&drawn)
        })
        .collect();
    values.sort_by(f64::total_cmp);
    let at = |share: f64| {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let index = ((RESAMPLES - 1) as f64 * share).round() as usize;
        values[index]
    };
    (point, at(0.025), at(0.975))
}

/// One side of a pair: the time from the message to its first agent event
/// as the client saw it, and the provider's own wait from its model request
/// to its first output, read in its record of the turn, in milliseconds.
#[derive(Debug, Clone, Copy)]
struct Side {
    first_event: u64,
    provider_wait: u64,
}

impl Side {
    /// What ran on this computer: the first event less the provider's wait.
    #[allow(clippy::cast_precision_loss)]
    fn local(self) -> f64 {
        self.first_event as f64 - self.provider_wait as f64
    }
}

/// The median of `value` over the first sides of `pairs`, and over the
/// second ones.
fn medians(pairs: &[(Side, Side)], value: impl Fn(Side) -> f64) -> (f64, f64) {
    let mut first: Vec<f64> = pairs.iter().map(|pair| value(pair.0)).collect();
    let mut second: Vec<f64> = pairs.iter().map(|pair| value(pair.1)).collect();
    (median_of(&mut first), median_of(&mut second))
}

/// The difference of the medians of the local overheads, a first message
/// less a live one, with its 95% interval.
fn overhead_interval(pairs: &[(Side, Side)]) -> (f64, f64, f64) {
    bootstrap(pairs, &|pairs| {
        let (first, live) = medians(pairs, Side::local);
        first - live
    })
}

/// The ratio of the medians of the times to the first event, a first
/// message against a live one, with its 95% interval.
#[allow(clippy::cast_precision_loss)]
fn ratio_interval(pairs: &[(Side, Side)]) -> (f64, f64, f64) {
    bootstrap(pairs, &|pairs| {
        let (first, live) = medians(pairs, |side| side.first_event as f64);
        first / live
    })
}

/// What an interval of the difference of local overheads says of the
/// target after `measured` pairs, of `sent` in all (A3 of the PRD).
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Met,
    Missed,
    /// The interval holds the target and is wider than it: 20 more pairs.
    MorePairs,
    /// The same after `MOST_PAIRS`: the run decides nothing.
    Undecided,
}

fn verdict(low: f64, high: f64, measured: usize, sent: usize) -> Verdict {
    if high <= TARGET_MS {
        Verdict::Met
    } else if low > TARGET_MS {
        // Wholly above the target: missed, however wide.
        Verdict::Missed
    } else if high - low > TARGET_MS {
        if measured < MOST_PAIRS && sent < MOST_SENT {
            Verdict::MorePairs
        } else {
            Verdict::Undecided
        }
    } else {
        Verdict::Missed
    }
}

#[test]
fn a_run_decides_by_the_interval_of_the_difference_of_local_overheads() {
    // Steady pairs whose first side spends 50 ms more on this computer and
    // waits 200 ms more on the provider.
    let side = |first_event, provider_wait| Side {
        first_event,
        provider_wait,
    };
    let steady: Vec<(Side, Side)> = (0..20)
        .map(|index| {
            (
                side(1_250 + index, 900 + index),
                side(1_000 + index, 700 + index),
            )
        })
        .collect();
    let (difference, low, high) = overhead_interval(&steady);
    assert!((difference - 50.0).abs() < 1.0, "{difference}");
    assert!(low <= difference && difference <= high, "{low} {high}");
    assert!(high - low < 5.0, "{low} {high}");
    assert_eq!(verdict(low, high, 20, 20), Verdict::Met);
    let (ratio, _, _) = ratio_interval(&steady);
    assert!((ratio - 1.25).abs() < 0.01, "{ratio}");
    // The same pairs give the same interval.
    assert_eq!(overhead_interval(&steady), (difference, low, high));

    assert_eq!(verdict(120.0, 400.0, 20, 20), Verdict::Missed);
    assert_eq!(verdict(20.0, 160.0, 20, 20), Verdict::MorePairs);
    assert_eq!(verdict(20.0, 160.0, 40, 70), Verdict::MorePairs);
    assert_eq!(verdict(20.0, 160.0, 60, 60), Verdict::Undecided);
    // A run that left many pairs unmeasured stops at `MOST_SENT`.
    assert_eq!(verdict(20.0, 160.0, 45, MOST_SENT), Verdict::Undecided);
    assert_eq!(verdict(60.0, 140.0, 20, 20), Verdict::Missed);
    assert_eq!(verdict(-300.0, 99.0, 20, 20), Verdict::Met);

    // Noisy pairs give a wide interval.
    let noisy: Vec<(Side, Side)> = (0..20u64)
        .map(|index| {
            (
                side(1_000 + (index * 7_919) % 1_500, 700),
                side(1_000 + (index * 104_729) % 1_500, 700),
            )
        })
        .collect();
    let (_, low, high) = overhead_interval(&noisy);
    assert!(high - low > TARGET_MS, "{low} {high}");
}

/// Nanoseconds since the epoch.
fn wall_nanos() -> i128 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i128::try_from(since.as_nanos()).unwrap_or(i128::MAX)
}

/// An RFC 3339 time of a provider's record, in nanoseconds since the epoch.
fn record_time(text: &str) -> Option<i128> {
    Some(text.parse::<jiff::Timestamp>().ok()?.as_nanosecond())
}

/// What a provider's record says of a turn.
#[derive(Debug, PartialEq, Eq)]
enum Record {
    /// The wait from the model request to the first output, in milliseconds.
    Wait(u64),
    /// The record holds the request, but not when the first output came.
    NoFirstOutput,
}

/// The milliseconds from `from` to `to`, in nanoseconds since the epoch.
fn record_millis(from: i128, to: i128) -> Option<u64> {
    u64::try_from((to - from) / 1_000_000).ok()
}

/// A Claude transcript's wait for the first request at or after `since`:
/// from its `api-request` entry to the first output the client is shown.
/// The transcript writes an `assistant` entry when its block ends. A
/// thinking block (its text empty, shown as `updates`) shows the client
/// nothing, so its end is when the visible text starts: the wait ends at
/// that entry. A turn whose first block is text gives no time for its
/// start, only for its end: `NoFirstOutput`.
fn claude_wait(transcript: &str, since: i128) -> Option<Record> {
    let entries: Vec<(i128, serde_json::Value)> = transcript
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|entry| Some((record_time(entry["timestamp"].as_str()?)?, entry)))
        .filter(|(at, _)| *at >= since)
        .collect();
    let request = entries
        .iter()
        .find(|(_, entry)| entry["type"] == "api-request")?
        .0;
    let (output, first) = entries.iter().find(|(at, entry)| {
        *at >= request && entry["type"] == "assistant" && entry["isSidechain"] != true
    })?;
    if first["message"]["content"][0]["type"] != "thinking" {
        return Some(Record::NoFirstOutput);
    }
    record_millis(request, *output).map(Record::Wait)
}

/// A Grok session's wait for the first request at or after `since`: from
/// its phase `waiting_for_model` to the `first_token` after it.
fn grok_wait(events: &str, since: i128) -> Option<Record> {
    let entries: Vec<(i128, serde_json::Value)> = events
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|entry| Some((record_time(entry["ts"].as_str()?)?, entry)))
        .filter(|(at, _)| *at >= since)
        .collect();
    let request = entries
        .iter()
        .find(|(_, entry)| {
            entry["type"] == "phase_changed" && entry["phase"] == "waiting_for_model"
        })?
        .0;
    let output = entries
        .iter()
        .find(|(at, entry)| *at >= request && entry["type"] == "first_token")?
        .0;
    record_millis(request, output).map(Record::Wait)
}

/// Codex's wait for the first request of `thread` at or after `since`, from
/// its log (`<home>/logs_2.sqlite`): from the turn's model request (not the
/// startup prewarm) to the first output item it logs.
fn codex_wait(home: &std::path::Path, thread: &str, since: i128) -> Option<Record> {
    let request = crate::codex_contract::log_rows(
        home,
        since,
        &[
            thread,
            "stream_responses_websocket",
            "websocket.warmup=false",
        ],
    )
    .first()?
    .0;
    let output =
        crate::codex_contract::log_rows(home, request, &[thread, "Output item item_type="])
            .first()?
            .0;
    record_millis(request, output).map(Record::Wait)
}

#[test]
fn the_providers_records_give_the_wait_from_the_request_to_the_first_output() {
    let at = |text: &str| record_time(text).unwrap();
    let thinking = r#""message":{"content":[{"type":"thinking","thinking":""}]}"#;
    let text = r#""message":{"content":[{"type":"text","text":"A name."}]}"#;
    let transcript = [
        r#"{"type":"queue-operation","operation":"dequeue","timestamp":"2026-12-04T08:29:18.879Z"}"#.to_owned(),
        r#"{"type":"api-request","querySource":"sdk","timestamp":"2026-12-04T08:29:18.942Z"}"#.to_owned(),
        r#"{"type":"ai-title","aiTitle":"Zoé"}"#.to_owned(),
        format!(r#"{{"type":"assistant","isSidechain":false,"timestamp":"2026-12-04T08:29:19.850Z",{thinking}}}"#),
        format!(r#"{{"type":"assistant","isSidechain":false,"timestamp":"2026-12-04T08:29:20.145Z",{text}}}"#),
        r#"{"type":"api-request","querySource":"sdk","timestamp":"2026-12-04T08:29:38.084Z"}"#.to_owned(),
        format!(r#"{{"type":"assistant","isSidechain":false,"timestamp":"2026-12-04T08:29:39.258Z",{text}}}"#),
    ]
    .join("\n");
    // A turn that thought first: its thinking block ends as the text starts.
    assert_eq!(
        claude_wait(&transcript, at("2026-12-04T08:29:18.800Z")),
        Some(Record::Wait(908))
    );
    // A turn whose first block is text: the transcript holds only its end.
    assert_eq!(
        claude_wait(&transcript, at("2026-12-04T08:29:30.000Z")),
        Some(Record::NoFirstOutput)
    );
    assert_eq!(
        claude_wait(&transcript, at("2026-12-04T08:30:00.000Z")),
        None
    );

    let events = [
        r#"{"ts":"2026-12-04T08:05:40.574Z","type":"turn_started","turn_number":0}"#,
        r#"{"ts":"2026-12-04T08:05:40.783Z","type":"phase_changed","phase":"waiting_for_model"}"#,
        r#"{"ts":"2026-12-04T08:05:42.894Z","type":"first_token"}"#,
        r#"{"ts":"2026-12-04T08:05:42.894Z","type":"phase_changed","phase":"streaming_reasoning"}"#,
        r#"{"ts":"2026-12-04T08:05:50.100Z","type":"phase_changed","phase":"waiting_for_model"}"#,
    ]
    .join("\n");
    assert_eq!(
        grok_wait(&events, at("2026-12-04T08:05:40.500Z")),
        Some(Record::Wait(2_111))
    );
    // A request with no first token yet holds no pair of times.
    assert_eq!(grok_wait(&events, at("2026-12-04T08:05:45.000Z")), None);
}

/// The provider session a conversation stored for `provider`.
fn stored_session(daemon: &Daemon, conversation: i64, provider: &str) -> Option<String> {
    let database = rusqlite::Connection::open_with_flags(
        daemon.database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    database
        .query_row(
            "SELECT session_id FROM provider_sessions WHERE conversation_id = ?1 AND provider = ?2",
            rusqlite::params![conversation, provider],
            |row| row.get(0),
        )
        .ok()
}

/// The file `name` of the first folder of `parent` that holds one.
fn file_in_subfolder(
    parent: &std::path::Path,
    name: &std::path::Path,
) -> Option<std::path::PathBuf> {
    std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(name))
        .find(|path| path.is_file())
}

/// The provider's wait for the first request of `session` at or after
/// `since`, read in the provider's own record of the session, waiting for
/// the record up to `RECORD_PATIENCE`.
async fn provider_wait(provider: &str, session: &str, since: i128) -> Option<Record> {
    let data = std::path::PathBuf::from(std::env::var_os(support::REAL_PROVIDERS)?);
    let home = |id: &str| data.join("providers").join(id).join("home");
    let read = || match provider {
        "codex" => codex_wait(&home("codex"), session, since),
        "grok" => {
            let file = file_in_subfolder(
                &home("grok").join("sessions"),
                &std::path::Path::new(session).join("events.jsonl"),
            )?;
            grok_wait(&std::fs::read_to_string(file).ok()?, since)
        }
        "claude" => {
            let config = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".claude"))
                })?;
            let file = file_in_subfolder(
                &config.join("projects"),
                std::path::Path::new(&format!("{session}.jsonl")),
            )?;
            claude_wait(&std::fs::read_to_string(file).ok()?, since)
        }
        _ => None,
    };
    let deadline = Instant::now() + RECORD_PATIENCE;
    loop {
        if let Some(wait) = read() {
            return Some(wait);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Opens a new conversation of `bot` and returns it once the client shows it.
async fn opened_conversation(client: &mut Client, bot: i64) -> i64 {
    client
        .send(ClientMessage::NewConversation { bot_id: bot })
        .await;
    let opened = client
        .until(|message| match message {
            ServerMessage::ConversationCreated(summary) => Some(summary.id),
            _ => None,
        })
        .await;
    client.open(opened).await;
    opened
}

/// How one side of a pair went.
enum Outcome {
    Measured(Side),
    /// The turn ran, but the provider's record does not say when its first
    /// output came (a Claude turn that starts with text): left out of the
    /// figures, not counted as failed.
    Unmeasured,
    /// The turn failed, showed no agent event, or left no record of its
    /// request and first output.
    Failed,
}

/// One side of a pair, its outcome said when it is not measured.
async fn pair_side(
    daemon: &Daemon,
    client: &mut Client,
    provider: &str,
    conversation: i64,
    side: &str,
) -> Outcome {
    let since = wall_nanos();
    let (first, end) = timed_turn(daemon, client, conversation, ZOE).await;
    let first_event = match (&end, first) {
        (Event::TurnFailed { message, .. }, _) => {
            println!("  {side} failed: {message}");
            return Outcome::Failed;
        }
        (_, None) => {
            println!("  {side} showed no agent event: {end:?}");
            return Outcome::Failed;
        }
        (_, Some(first)) => first,
    };
    let Some(session) = stored_session(daemon, conversation, provider) else {
        println!("  {side}: conversation {conversation} stored no {provider} session");
        return Outcome::Failed;
    };
    match provider_wait(provider, &session, since).await {
        Some(Record::Wait(provider_wait)) => Outcome::Measured(Side {
            first_event,
            provider_wait,
        }),
        Some(Record::NoFirstOutput) => {
            println!(
                "  {side}: the {provider} record of session {session} does not say when the first output came (first event {first_event} ms)"
            );
            Outcome::Unmeasured
        }
        None => {
            println!(
                "  {side}: the {provider} record of session {session} holds no request and first output"
            );
            Outcome::Failed
        }
    }
}

/// US-017 on real providers: pairs, alternated, of a new conversation opened
/// 15 seconds before its message and of a message to a live session of the
/// same bot: the conversation the pair before opened, whose session has had
/// one turn. Each side is timed from the message to its first agent
/// event as the client sees it, and its provider's own wait from its model
/// request to its first output is read in the provider's record of the turn
/// (Codex's log, the Claude transcript, Grok's session events); their
/// difference is the side's local overhead. Prints, for both sides, the
/// medians of the three, the 95% bootstrap interval of the difference of
/// the local overheads' medians, and the end-to-end ratio; adds 20 measured
/// pairs while that interval holds 100 ms and is wider than 100 ms, up to
/// 60 (A3), sending 120 pairs at most, since a Claude turn that starts with
/// text leaves its pair unmeasured; fails with more than 2 failed pairs, or when a new conversation
/// did not start its session ahead in a running host. It spends the user's
/// own usage, so it runs only on request:
/// `CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot CROWBOT_REAL_PROVIDER=codex
/// cargo test --release -p crowbotd --test daemon real_first_message_against_live -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "runs real turns on each signed-in provider, with the user's own sign-ins"]
async fn real_first_message_against_live() {
    let Some((daemon, mut client, only)) = real_daemon().await else {
        return;
    };
    let mut failures = Vec::new();
    for provider in ["claude", "codex", "grok"] {
        if only.as_deref().is_some_and(|only| only != provider) {
            continue;
        }
        let bot = client
            .create_bot(BotDraft {
                name: format!("Measured {provider}"),
                provider: Some(provider.to_owned()),
                permission_level: Some(PermissionLevel::AskFirst),
                ..BotDraft::default()
            })
            .await;
        // The first live session: the bot's conversation, which has had a
        // turn. Each pair then sends its live message to the conversation
        // the pair before opened, whose session has had one turn: a session
        // asked the same question over and over stops thinking before its
        // answer, which Claude's transcript cannot time (`claude_wait`).
        let mut live = bot.current_conversation_id;
        client.open(live).await;
        let started = pair_side(
            &daemon,
            &mut client,
            provider,
            live,
            "live session's first turn",
        )
        .await;
        if matches!(started, Outcome::Failed) {
            println!("{provider}: not measured, its live session did not start");
            failures.push(format!("{provider}: its live session did not start"));
            continue;
        }
        let mut pairs: Vec<(Side, Side)> = Vec::new();
        let mut opened_ids = Vec::new();
        let mut failed = 0;
        let mut unmeasured = 0;
        let mut sent = 0;
        let decided = loop {
            // A round ends with `PAIRS_PER_ROUND` more pairs measured, or
            // at `MOST_SENT` pairs sent.
            let wanted = pairs.len() + PAIRS_PER_ROUND;
            while pairs.len() < wanted && sent < MOST_SENT {
                sent += 1;
                let opened = opened_conversation(&mut client, bot.bot.id).await;
                opened_ids.push(opened);
                tokio::time::sleep(Duration::from_secs(15)).await;
                let new = pair_side(&daemon, &mut client, provider, opened, "new").await;
                client.open(live).await;
                let live_side = pair_side(&daemon, &mut client, provider, live, "live").await;
                if !matches!(new, Outcome::Failed) {
                    live = opened;
                }
                match (new, live_side) {
                    (Outcome::Measured(new), Outcome::Measured(live)) => {
                        println!(
                            "{provider} pair #{sent}: new {} ms (provider {} ms, local {} ms), live {} ms (provider {} ms, local {} ms)",
                            new.first_event,
                            new.provider_wait,
                            new.local(),
                            live.first_event,
                            live.provider_wait,
                            live.local()
                        );
                        pairs.push((new, live));
                    }
                    (Outcome::Failed, _) | (_, Outcome::Failed) => {
                        failed += 1;
                        println!("{provider} pair #{sent}: failed, left out");
                    }
                    _ => {
                        unmeasured += 1;
                        println!("{provider} pair #{sent}: unmeasured, left out");
                    }
                }
            }
            if pairs.is_empty() {
                break None;
            }
            let (difference, low, high) = overhead_interval(&pairs);
            match verdict(low, high, pairs.len(), sent) {
                Verdict::MorePairs => println!(
                    "{provider}: interval of the difference [{low:.0}, {high:.0}] ms after {} measured pairs holds {TARGET_MS} ms and is wider: {PAIRS_PER_ROUND} more",
                    pairs.len()
                ),
                decided => break Some((difference, low, high, decided)),
            }
        };
        println!(
            "{provider}: {sent} pairs sent, {} measured, {unmeasured} unmeasured, {failed} failed",
            pairs.len()
        );
        match decided {
            Some((difference, low, high, decided)) => {
                #[allow(clippy::cast_precision_loss)]
                let (first_new, first_live) = medians(&pairs, |side| side.first_event as f64);
                #[allow(clippy::cast_precision_loss)]
                let (wait_new, wait_live) = medians(&pairs, |side| side.provider_wait as f64);
                let (local_new, local_live) = medians(&pairs, Side::local);
                let (ratio, ratio_low, ratio_high) = ratio_interval(&pairs);
                println!(
                    "{provider}: medians, new against live: first event {first_new:.0} against {first_live:.0} ms; provider's wait {wait_new:.0} against {wait_live:.0} ms; local overhead {local_new:.0} against {local_live:.0} ms"
                );
                println!(
                    "{provider}: difference of the local overheads {difference:.0} ms, 95% interval [{low:.0}, {high:.0}] ms (width {:.0}); end-to-end ratio {ratio:.3} [{ratio_low:.3}, {ratio_high:.3}]",
                    high - low
                );
                println!(
                    "{provider}: target, upper bound at most {TARGET_MS} ms: {}",
                    match decided {
                        Verdict::Met => "met",
                        Verdict::Missed => "missed",
                        _ =>
                            "undecided: the interval holds the target and is still wider after 60 measured pairs, or 120 sent",
                    }
                );
            }
            None => println!("{provider}: no pair measured"),
        }
        // The measurement holds only if the new conversations' sessions
        // started ahead of their message, in the running host.
        let log = daemon.log();
        let ahead = |id: &i64| {
            log.lines()
                .find(|line| {
                    line.contains(&format!("session start of conversation {id} ({provider}, "))
                        && line.contains(" ready ahead in ")
                })
                .map(str::to_owned)
        };
        let lines: Vec<String> = opened_ids.iter().filter_map(ahead).collect();
        let reused = lines
            .iter()
            .filter(|line| line.contains(", host reused:"))
            .count();
        println!(
            "{provider}: {reused} of {} new conversations started their session ahead in a running host ({} ahead in all)",
            opened_ids.len(),
            lines.len()
        );
        if reused < opened_ids.len() {
            failures.push(format!(
                "{provider}: {} of {} new conversations did not start ahead in a running host",
                opened_ids.len() - reused,
                opened_ids.len()
            ));
        }
        if failed > FAILED_PAIRS {
            failures.push(format!(
                "{provider}: {failed} failed pairs, more than {FAILED_PAIRS}"
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
