//! The time each phase of a provider session's start takes, written to the
//! daemon's log as one line once the agent answers the first prompt, or once
//! the start fails or stops (`docs/harness-providers.md`, "Session start").
//! A prompt sent to a session that already runs logs the time to its first
//! agent event alone. Each line says whether the session started its host
//! (`host started`: its runtime check, spawn, and `initialize` are among the
//! phases) or opened in one that ran (`host reused`: they are not).

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// A phase of a session's start, in the order they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The bot's skills written and checked under `<data>/skills`.
    Projection,
    /// The rest of the plan: the tools' endpoint, the system prompt, the
    /// handoff, until the task that starts the agent runs.
    Plan,
    /// The provider's program found and its installed runtime checked (or
    /// downloaded).
    Runtime,
    /// The profile's home and config written.
    Prepare,
    /// The `bwrap` Codex picks, started once (Codex on Linux only).
    Sandbox,
    /// The agent's process started, until it answers `initialize`.
    Initialize,
    /// `session/new` or `session/resume`, until it answers.
    Open,
    /// A `session/resume` the agent refused, before a new session replaces
    /// it (`Open` then times the `session/new`).
    Refused,
    /// The frozen sections of the system prompt injected into a new Codex
    /// thread (`thread/inject_items`), which builds its context then.
    Inject,
    /// The session mode, the model, and the reasoning level set.
    Settings,
    /// The first prompt sent, until the first agent event.
    FirstEvent,
}

impl Phase {
    fn label(self, resumed: bool) -> &'static str {
        match self {
            Self::Projection => "skills projection",
            Self::Plan => "plan",
            Self::Runtime => "runtime check",
            Self::Prepare => "prepare",
            Self::Sandbox => "sandbox check",
            Self::Initialize => "spawn to initialize",
            Self::Open if resumed => "session/resume",
            Self::Open => "session/new",
            Self::Refused => "refused session/resume",
            Self::Inject => "thread/inject_items",
            Self::Settings => "settings",
            Self::FirstEvent => "prompt to first event",
        }
    }
}

#[derive(Debug)]
struct State {
    provider: String,
    conversation: i64,
    resumed: bool,
    started: Instant,
    phase: Phase,
    since: Instant,
    done: Vec<(Phase, Duration)>,
    /// The start's line is written: later prompts are timed alone.
    finished: bool,
    /// When a prompt to the running session was sent, until its first event.
    prompt: Option<Instant>,
    /// Whether the session started its host (`Some(true)`) or opened in one
    /// that ran (`Some(false)`); `None` until the host is known.
    host_started: Option<bool>,
}

impl State {
    fn close_phase(&mut self, now: Instant) {
        self.done.push((self.phase, now - self.since));
        self.since = now;
    }

    fn phases(&self) -> String {
        let mut text = String::new();
        for (phase, took) in &self.done {
            if !text.is_empty() {
                text.push_str(", ");
            }
            write!(
                text,
                "{} {} ms",
                phase.label(self.resumed),
                took.as_millis()
            )
            .ok();
        }
        text
    }

    fn head(&self) -> String {
        let kind = if self.resumed { "resumed" } else { "new" };
        format!(
            "[crowbotd] session start of conversation {} ({}, {kind})",
            self.conversation, self.provider
        )
    }

    /// What the line says of the host, after the total.
    fn host(&self) -> &'static str {
        match self.host_started {
            Some(true) => ", host started",
            Some(false) => ", host reused",
            None => "",
        }
    }

    /// Writes the line of a start that did not reach its first event.
    fn end(&mut self, how: &str) {
        if self.finished {
            return;
        }
        self.finished = true;
        let now = Instant::now();
        let spent = now - self.since;
        let phase = self.phase.label(self.resumed);
        let before = self.phases();
        eprintln!(
            "{} {how} in {phase} after {} ms ({} ms in all){}: {}",
            self.head(),
            spent.as_millis(),
            (now - self.started).as_millis(),
            self.host(),
            if before.is_empty() { "-" } else { &before }
        );
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.end("stopped");
    }
}

/// Times the start of one provider session; clones share it.
#[derive(Debug, Clone)]
pub struct StartClock(Arc<Mutex<State>>);

impl StartClock {
    /// Starts the clock at the skills projection.
    pub fn begin(provider: &str, conversation: i64, resumed: bool) -> Self {
        let now = Instant::now();
        Self(Arc::new(Mutex::new(State {
            provider: provider.to_owned(),
            conversation,
            resumed,
            started: now,
            phase: Phase::Projection,
            since: now,
            done: Vec::new(),
            finished: false,
            prompt: None,
            host_started: None,
        })))
    }

    fn with<T>(&self, act: impl FnOnce(&mut State) -> T) -> T {
        act(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The session starts the host it opens in.
    pub fn host_started(&self) {
        self.with(|state| state.host_started = Some(true));
    }

    /// The session opens in a host that runs, or that another session
    /// starts.
    pub fn host_reused(&self) {
        self.with(|state| state.host_started = Some(false));
    }

    /// Ends the current phase and starts `phase`.
    pub fn enter(&self, phase: Phase) {
        self.with(|state| {
            if state.finished || state.phase == phase {
                return;
            }
            state.close_phase(Instant::now());
            state.phase = phase;
        });
    }

    /// A prompt goes to the agent: the first one starts the last phase of the
    /// start, a later one starts its own timing.
    pub fn prompt_sent(&self) {
        let now = Instant::now();
        self.with(|state| {
            if state.finished {
                state.prompt = Some(now);
            } else if state.phase != Phase::FirstEvent {
                state.close_phase(now);
                state.phase = Phase::FirstEvent;
            }
        });
    }

    /// The agent sent an event a client sees, asked for an approval, or
    /// answered the prompt.
    pub fn agent_event(&self) {
        let now = Instant::now();
        self.with(|state| {
            if !state.finished {
                if state.phase != Phase::FirstEvent {
                    return;
                }
                state.close_phase(now);
                state.finished = true;
                eprintln!(
                    "{} in {} ms{}: {}",
                    state.head(),
                    (now - state.started).as_millis(),
                    state.host(),
                    state.phases()
                );
            } else if let Some(sent) = state.prompt.take() {
                eprintln!(
                    "[crowbotd] prompt of conversation {} ({}): first event in {} ms",
                    state.conversation,
                    state.provider,
                    (now - sent).as_millis()
                );
            }
        });
    }

    /// The session is open and no prompt waits: it was started ahead of its
    /// first message. The start's line is written now, and the message, when
    /// it comes, is timed as a prompt to a running session.
    pub fn ready_ahead(&self) {
        let now = Instant::now();
        self.with(|state| {
            if state.finished {
                return;
            }
            state.close_phase(now);
            state.finished = true;
            eprintln!(
                "{} ready ahead in {} ms{}: {}",
                state.head(),
                (now - state.started).as_millis(),
                state.host(),
                state.phases()
            );
        });
    }

    /// The agent refused the session's resume: the time spent so far in
    /// `Open` is the refused resume's, and the start goes on as a new
    /// session's.
    pub fn replaced(&self) {
        self.with(|state| {
            if state.finished || state.phase != Phase::Open {
                return;
            }
            state.phase = Phase::Refused;
            state.close_phase(Instant::now());
            state.phase = Phase::Open;
            state.resumed = false;
        });
    }

    /// The start failed in its current phase.
    pub fn fail(&self) {
        self.with(|state| state.end("failed"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_close_in_order_and_the_start_finishes_once() {
        let clock = StartClock::begin("codex", 7, false);
        for phase in [
            Phase::Plan,
            Phase::Runtime,
            Phase::Prepare,
            Phase::Initialize,
            Phase::Open,
            Phase::Settings,
        ] {
            clock.enter(phase);
        }
        // An event before the prompt is not the first event of the start.
        clock.agent_event();
        assert!(!clock.with(|state| state.finished));
        clock.prompt_sent();
        clock.agent_event();
        let (finished, phases) = clock.with(|state| (state.finished, state.phases()));
        assert!(finished);
        assert!(phases.starts_with("skills projection "), "{phases}");
        assert!(phases.contains("session/new "), "{phases}");
        assert!(phases.ends_with(" ms") && phases.contains("prompt to first event "));
        assert!(!phases.contains("sandbox check"), "{phases}");
        // A failure after the start changes nothing.
        clock.fail();
        clock.enter(Phase::Runtime);
        assert_eq!(clock.with(|state| state.phases()), phases);
    }

    #[test]
    fn the_line_names_the_host_once_it_is_known() {
        let clock = StartClock::begin("codex", 7, false);
        assert_eq!(clock.with(|state| state.host()), "");
        clock.host_reused();
        assert_eq!(clock.with(|state| state.host()), ", host reused");
        clock.host_started();
        assert_eq!(clock.with(|state| state.host()), ", host started");
    }

    #[test]
    fn a_resumed_session_names_its_resume() {
        assert_eq!(Phase::Open.label(true), "session/resume");
    }

    #[test]
    fn a_refused_resume_is_timed_apart_from_the_new_session_that_replaces_it() {
        let clock = StartClock::begin("grok", 7, true);
        clock.enter(Phase::Open);
        clock.replaced();
        clock.enter(Phase::Settings);
        let (head, phases) = clock.with(|state| (state.head(), state.phases()));
        assert!(head.ends_with("(grok, new)"), "{head}");
        assert!(phases.contains("refused session/resume "), "{phases}");
        assert!(phases.contains(", session/new "), "{phases}");
        // Outside the open phase, nothing changes.
        let clock = StartClock::begin("grok", 7, true);
        clock.replaced();
        assert!(clock.with(|state| state.resumed));
    }
}
