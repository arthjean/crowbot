use std::rc::Rc;
use std::time::Instant;

use chrono::{DateTime, Datelike, Local, TimeZone};
use crowbot_protocol::{
    ApprovalDecision, ApprovalReason, CheckpointMoment, FailureCause, GoalCheckOutcome, GoalEnd,
    GoalPause, LeftCause, LeftFile, MemoryAuthor, MemoryChange, MemoryChangeKind, MemoryOperation,
    ProviderState, RoutineChangeKind, RoutinePause, RuleKind, SkillAuthor, SkillChange,
    SkillChangeKind, TurnOrigin, TurnRefusal,
};
use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, FontWeight, Hsla, Role, SharedString,
    Stateful, Window, div, prelude::*,
};

use super::bot_pages;
use super::{Copied, HEAD, OpenConversation, RowText, Workspace};
use crate::assets::Icon;
use crate::markdown::{self, Actions, Block, Document};
use crate::reveal::Reveal;
use crate::theme::{
    Theme, control, duration, font, icon as icon_size, layout, opacity, radius, size, space, text,
};
use crate::transcript::{Approval, ApprovalState, Notice, Row, RowKind, Status, local_day};
use crate::ui::{self, ButtonKind};

const MESSAGE_GROUP: &str = "message";

fn prepare(
    open: &mut OpenConversation,
    index: usize,
    now: Instant,
    window: &mut Window,
) -> Option<Vec<Rc<Block>>> {
    let row = open.transcript.rows().get(index)?;
    match &row.kind {
        RowKind::Answer { text, streaming } => {
            let shown = open.texts.entry(row.key).or_insert_with(|| RowText {
                document: Document::default(),
                reveal: Reveal::shown_from(text.len(), now),
            });
            let length = shown.reveal.advance(text, now);
            shown
                .document
                .set(&text[..length], *streaming || length < text.len());
            if !shown.reveal.done() {
                window.request_animation_frame();
            }
            Some(shown.document.blocks())
        }
        RowKind::User { text, .. } | RowKind::Thought { text } => {
            let shown = open.texts.entry(row.key).or_insert_with(|| RowText {
                document: Document::plain(text),
                reveal: Reveal::shown_from(text.len(), now),
            });
            Some(shown.document.blocks())
        }
        RowKind::Steps { live, .. } => {
            let list = open.step_lists.entry(row.key).or_default();
            if *live {
                list.scroll_to_bottom();
            }
            None
        }
        _ => None,
    }
}

pub(super) fn day_label(at_ms: i64, now: DateTime<Local>) -> String {
    let Some(day) = local_day(at_ms) else {
        return String::new();
    };
    let today = now.date_naive();
    if day == today {
        "Today".to_owned()
    } else if Some(day) == today.pred_opt() {
        "Yesterday".to_owned()
    } else if day.year() == today.year() {
        day.format("%a, %b %-d").to_string()
    } else {
        day.format("%b %-d, %Y").to_string()
    }
}

fn time_label(at_ms: i64) -> SharedString {
    Local
        .timestamp_millis_opt(at_ms)
        .single()
        .map(|time| time.format("%-I:%M %p").to_string())
        .unwrap_or_default()
        .into()
}

pub(super) fn provider_name(provider: Option<&str>) -> &str {
    match provider {
        Some("claude") => "Claude",
        Some("codex") => "ChatGPT",
        Some("grok") => "Grok",
        Some(other) if !other.is_empty() => other,
        _ => "the provider",
    }
}

/// Who started a turn, for the turns a person did not start.
pub(super) fn origin_label(origin: TurnOrigin) -> Option<&'static str> {
    match origin {
        TurnOrigin::User => None,
        TurnOrigin::Retry => Some("Sent again by Crow Bot after a failure"),
        TurnOrigin::Routine => Some("Started by a routine"),
        TurnOrigin::Review => Some("Started by a review"),
        TurnOrigin::Goal => Some("Started for a goal"),
        TurnOrigin::Delegation => Some("Started by a delegation"),
        TurnOrigin::Budget => Some("Started by a budget check"),
    }
}

pub(super) fn status_text(status: &Status) -> (&'static str, String) {
    match status {
        Status::Stopped => ("Stopped", String::new()),
        Status::DaemonRestarted => (
            "Interrupted",
            "The daemon restarted before the bot finished.".to_owned(),
        ),
        Status::Unresponsive => (
            "Interrupted",
            "The agent stopped answering, so the turn was ended.".to_owned(),
        ),
        Status::NoProgress => (
            "Stopped",
            "The bot repeated the same steps with the same results, so Crow Bot stopped the turn."
                .to_owned(),
        ),
        Status::Inactive => (
            "Stopped",
            "The agent sent nothing for too long, so Crow Bot stopped the turn.".to_owned(),
        ),
        Status::ToolCallLimit => (
            "Stopped",
            "The turn reached the bot's limit of tool calls.".to_owned(),
        ),
        Status::LengthLimit => (
            "Stopped",
            "The answer reached the length limit of the model.".to_owned(),
        ),
        Status::RequestLimit => (
            "Stopped",
            "The turn reached the limit of requests to the model.".to_owned(),
        ),
        Status::Refused => ("Declined", "The model declined to answer.".to_owned()),
        Status::Unfinished => (
            "Unfinished",
            "The turn ended before the bot finished.".to_owned(),
        ),
        Status::Failed {
            message,
            cause,
            provider,
        } => {
            let name = provider_name(provider.as_deref());
            match cause {
                Some(FailureCause::SignInRequired) => (
                    "Sign-in needed",
                    format!("Sign in to {name}, then send your message again."),
                ),
                Some(FailureCause::UsageLimit) => (
                    "Usage limit reached",
                    format!(
                        "Your {name} plan reached its usage limit. Wait until the limit resets or raise it at {name}, then send your message again."
                    ),
                ),
                _ => ("Error", message.clone()),
            }
        }
    }
}

/// What a notice of the daemon says, with the names of the providers.
pub(super) fn notice_text(notice: &Notice) -> String {
    match notice {
        Notice::ModelUnavailable { model, provider } => {
            let name = match provider.as_deref() {
                None | Some("custom") => "The agent",
                known => provider_name(known),
            };
            format!(
                "{name} no longer offers the model {model}. The bot now runs on the default model."
            )
        }
        Notice::ProviderChanged { from, to } => {
            let (from, to) = (provider_name(Some(from)), provider_name(Some(to)));
            format!("The bot moved from {from} to {to}. {to} received what was said before.")
        }
        Notice::ToolRefused { tool, message } => {
            format!("Crow Bot did not run the tool {tool}: {message}")
        }
        Notice::MemoryChanged { author, changes } => memory_text(*author, changes),
        Notice::SkillChanged { author, changes } => skill_text(*author, changes),
        Notice::SkillUnavailable { name, message } => {
            format!("The bot started without its skill {name}: {message}.")
        }
        Notice::TurnNotStarted { origin, cause } => not_started_text(*origin, *cause),
        Notice::ReviewApplied { memory, skills, .. } => review_text(memory, skills),
        Notice::MemoryChangeProposed { operations, .. } => proposal_text(operations),
        Notice::RoutineChanged { name, kind, .. } => routine_changed_text(name, *kind),
        Notice::RoutineMissed {
            missed, caught_up, ..
        } => routine_missed_text(*missed, *caught_up),
        Notice::RoutinePaused { cause, .. } => routine_paused_text(*cause),
        Notice::RoutineScriptRecorded {
            previous_hash,
            hash,
            ..
        } => routine_script_recorded_text(previous_hash, hash),
        Notice::CheckpointSkipped {
            moment, message, ..
        } => checkpoint_skipped_text(*moment, message),
        Notice::CheckpointRestored {
            restored,
            removed,
            left,
            ..
        } => checkpoint_restored_text(restored, removed, left),
        Notice::DelegationStarted { bot_name, goal, .. } => delegation_text(bot_name, goal),
        Notice::GoalSet { text, checks } => goal_set_text(text, checks),
        Notice::GoalChecked {
            command,
            outcome,
            exit_code,
        } => goal_checked_text(command, *outcome, *exit_code),
        Notice::GoalEnded { end, turns } => goal_ended_text(*end, *turns),
        Notice::GoalPaused {
            cause,
            turns,
            check,
        } => goal_paused_text(*cause, *turns, check.as_deref()),
        Notice::GoalResumed => {
            "You resumed the goal. The bot works toward it again, with its count of turns at zero."
                .to_owned()
        }
        Notice::Unsupported { kind } => {
            format!("This version of Crow Bot does not support this event ({kind}).")
        }
    }
}

/// The first line of a text that holds one, for a sentence.
fn first_line(text: &str) -> &str {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim()
}

fn turns_text(turns: u32) -> String {
    if turns == 1 {
        "1 turn".to_owned()
    } else {
        format!("{turns} turns")
    }
}

/// The goal a person set, and what must pass before it is met.
fn goal_set_text(text: &str, checks: &[String]) -> String {
    let checked = match checks.len() {
        0 => "The bot says when it is met.".to_owned(),
        1 => "It is met once the bot says so and its check passes.".to_owned(),
        count => format!("It is met once the bot says so and its {count} checks pass."),
    };
    format!(
        "You set a goal: \u{201c}{}\u{201d}. {checked}",
        first_line(text)
    )
}

/// How a check of the goal ended.
fn goal_checked_text(command: &str, outcome: GoalCheckOutcome, exit_code: Option<i32>) -> String {
    let how = match (outcome, exit_code) {
        (GoalCheckOutcome::Passed, _) => "passed".to_owned(),
        (GoalCheckOutcome::Failed, Some(code)) => {
            format!("failed with exit code {code}. Its output went back to the bot")
        }
        (GoalCheckOutcome::Failed, None) => "failed. Its output went back to the bot".to_owned(),
        (GoalCheckOutcome::TimedOut, _) => {
            "ran too long, so Crow Bot ended it. The bot was told".to_owned()
        }
        (GoalCheckOutcome::NotRun, _) => "could not run. The bot was told why".to_owned(),
        (GoalCheckOutcome::Declined, _) => "was not allowed to run".to_owned(),
        (GoalCheckOutcome::Other, _) => "ended".to_owned(),
    };
    format!("The check {command} {how}.")
}

/// How the goal ended.
fn goal_ended_text(end: GoalEnd, turns: u32) -> String {
    match end {
        GoalEnd::Met => format!("The goal is met, after {}.", turns_text(turns)),
        GoalEnd::Cleared => "You took the goal away.".to_owned(),
        GoalEnd::Other => "The goal ended.".to_owned(),
    }
}

/// Why Crow Bot paused the goal, and what a person may do.
fn goal_paused_text(cause: GoalPause, turns: u32, check: Option<&str>) -> String {
    let why = match cause {
        GoalPause::TurnLimit => format!("it worked through its {}", turns_text(turns)),
        GoalPause::TurnFailed => "a turn of it failed".to_owned(),
        GoalPause::Stopped => "you stopped it".to_owned(),
        GoalPause::TurnInterrupted => "a turn of it was interrupted".to_owned(),
        GoalPause::NoVerdict => "the bot ended a turn without saying whether it is met".to_owned(),
        GoalPause::CheckDeclined => "a check was not allowed to run".to_owned(),
        GoalPause::CheckFailing => match check {
            Some(check) => format!("the check {check} kept failing, turn after turn"),
            None => "a check kept failing, turn after turn".to_owned(),
        },
        GoalPause::NotStarted => "the turn that would continue it did not start".to_owned(),
        GoalPause::DaemonRestarted => "Crow Bot restarted".to_owned(),
        GoalPause::Other => "this version of Crow Bot does not know the reason".to_owned(),
    };
    format!("Crow Bot paused the goal: {why}. Resume it to go on.")
}

/// This conversation delegated: another conversation works on a goal, and
/// its result comes back here.
fn delegation_text(bot_name: &str, goal: &str) -> String {
    let line = goal
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();
    format!(
        "This conversation delegated to \u{201c}{bot_name}\u{201d}: \u{201c}{line}\u{201d}. Its result comes back here once it ends."
    )
}

/// Why Crow Bot could not record the bot's folder, and what it costs.
fn checkpoint_skipped_text(moment: CheckpointMoment, message: &str) -> String {
    let lost = match moment {
        CheckpointMoment::BeforeTurn => {
            "Crow Bot could not record the bot's folder before this turn, so what it changes cannot be put back from here."
        }
        CheckpointMoment::AfterTurn => {
            "Crow Bot could not record the bot's folder after this turn, so what it changed cannot be listed."
        }
        _ => "Crow Bot could not record the bot's folder.",
    };
    format!("{lost} {message}")
}

/// A few names of a list, and how many more it holds.
fn some_names(names: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = names
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > SHOWN {
        text.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    text
}

/// What a restore of the bot's folder did.
fn checkpoint_restored_text(restored: &[String], removed: &[String], left: &[LeftFile]) -> String {
    let mut done = Vec::new();
    if !restored.is_empty() {
        done.push(format!("restored {}", some_names(restored)));
    }
    if !removed.is_empty() {
        done.push(format!("removed {}", some_names(removed)));
    }
    let mut text = if done.is_empty() {
        "You put the folder back as it was before an earlier turn: nothing differed.".to_owned()
    } else {
        format!(
            "You put the folder back as it was before an earlier turn: {}.",
            done.join("; ")
        )
    };
    if !left.is_empty() {
        let why = |file: &LeftFile| match file.cause {
            LeftCause::NotKept => format!("{} (too large to keep a copy)", file.path),
            LeftCause::ContentLost => format!("{} (its copy is gone)", file.path),
            LeftCause::Ignored => format!("{} (git ignored it before that turn)", file.path),
            LeftCause::Failed | LeftCause::Other => match &file.message {
                Some(message) => format!("{} ({message})", file.path),
                None => file.path.clone(),
            },
        };
        let names: Vec<String> = left.iter().map(why).collect();
        text.push_str(&format!(" Left as they are: {}.", some_names(&names)));
    }
    text
}

/// What became of a routine: created or changed by the bot, as its level
/// or a person allowed, or paused, resumed, or deleted.
fn routine_changed_text(name: &str, kind: RoutineChangeKind) -> String {
    let name = format!("\u{201c}{name}\u{201d}");
    match kind {
        RoutineChangeKind::Created => {
            format!("The routine {name} was created. Each run is a conversation turn of its own.")
        }
        RoutineChangeKind::Changed => format!("The routine {name} was changed."),
        RoutineChangeKind::Paused => format!("The routine {name} is paused."),
        RoutineChangeKind::Resumed => format!("The routine {name} runs again."),
        RoutineChangeKind::Deleted => format!("The routine {name} was deleted."),
        RoutineChangeKind::Other => format!("The routine {name} changed."),
    }
}

/// What Crow Bot did about the occurrences it could not run.
fn routine_missed_text(missed: u32, caught_up: bool) -> String {
    let what = if missed == 1 {
        "an occurrence".to_owned()
    } else {
        format!("{missed} occurrences")
    };
    if caught_up {
        format!("Crow Bot was not running for {what} of this routine: it runs once to catch up.")
    } else {
        format!("Crow Bot was not running for {what} of this routine: they were skipped.")
    }
}

/// The guard script of a routine changed, and Crow Bot recorded it: each
/// hash shown by its first 12 characters.
fn routine_script_recorded_text(previous_hash: &str, hash: &str) -> String {
    let short = |hash: &str| hash.chars().take(12).collect::<String>();
    format!(
        "The guard script of this routine changed, and Crow Bot recorded its new content (SHA-256 now {}, before {}) and runs it.",
        short(hash),
        short(previous_hash)
    )
}

/// Why Crow Bot paused a routine on its own.
fn routine_paused_text(cause: RoutinePause) -> String {
    match cause {
        RoutinePause::SignInRequired => {
            "Crow Bot paused this routine: its provider needs a sign-in. Sign in, then resume it."
        }
        RoutinePause::ScriptChanged => {
            "Crow Bot paused this routine: its guard script changed since it was recorded."
        }
        RoutinePause::NoDailyLimit => {
            "Crow Bot paused this routine: the bot has no daily limit of turns."
        }
        RoutinePause::Other => "Crow Bot paused this routine.",
    }
    .to_owned()
}

/// Why a turn the daemon would have started did not start.
fn not_started_text(origin: TurnOrigin, cause: TurnRefusal) -> String {
    let what = match origin {
        TurnOrigin::Retry => "Crow Bot did not send the message again",
        TurnOrigin::Budget => "Crow Bot did not ask for a summary",
        TurnOrigin::Review => "Crow Bot did not review the bot's work",
        TurnOrigin::Routine => "Crow Bot did not run the routine",
        TurnOrigin::Goal => "Crow Bot did not continue toward the goal",
        TurnOrigin::Delegation => "Crow Bot did not run the delegated task",
        TurnOrigin::User => "The turn did not start",
    };
    let why = match cause {
        TurnRefusal::Paused => "Crow Bot is paused",
        TurnRefusal::SwitchOff => "this kind of turn is off for the bot",
        TurnRefusal::TurnLimit => "the bot reached its daily limit of turns",
        TurnRefusal::TokenLimit => "the bot reached its daily limit of tokens",
        TurnRefusal::Other => "its settings could not be read",
    };
    format!("{what}: {why}.")
}

/// What a review changed, in the words of the person who reads it.
fn review_text(memory: &[MemoryChange], skills: &[SkillChange]) -> String {
    let mut parts = Vec::new();
    if !memory.is_empty() {
        parts.push(memory_text(MemoryAuthor::Review, memory));
    }
    if !skills.is_empty() {
        parts.push(skill_text(SkillAuthor::Review, skills));
    }
    format!(
        "{} The review is a conversation of the bot.",
        parts.join(" ")
    )
}

/// What a review proposed to change in memory, in the words of the person
/// who decides it.
fn proposal_text(operations: &[MemoryOperation]) -> String {
    format!(
        "The bot's review proposed a change of its memory that waits for you: {}. Accept or decline it on the bot's Memory page.",
        operations_text(operations)
    )
}

/// The operations of a change of memory, as one clause.
fn operations_text(operations: &[MemoryOperation]) -> String {
    operations
        .iter()
        .map(|operation| match operation {
            MemoryOperation::Add { text, .. } => format!("keep \u{201c}{text}\u{201d}"),
            MemoryOperation::Correct { id, text, core } => match (text, core) {
                (Some(text), _) => format!("correct #{id} to \u{201c}{text}\u{201d}"),
                (None, Some(true)) => format!("put #{id} in the core"),
                (None, _) => format!("take #{id} out of the core"),
            },
            MemoryOperation::Retire { id } => format!("retire #{id}"),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// What a change of memory did, in the words of the person who reads it.
fn memory_text(author: MemoryAuthor, changes: &[MemoryChange]) -> String {
    let who = match author {
        MemoryAuthor::Bot => "The bot changed its memory",
        MemoryAuthor::Review => "The bot's review changed its memory",
        MemoryAuthor::User => "You changed the bot's memory",
    };
    let parts: Vec<String> = changes
        .iter()
        .map(|change| match change.kind {
            MemoryChangeKind::Added => format!("kept \u{201c}{}\u{201d}", change.text),
            MemoryChangeKind::Corrected => format!(
                "corrected #{} to \u{201c}{}\u{201d}",
                change.replaced_id.unwrap_or_default(),
                change.text
            ),
            MemoryChangeKind::Retired => format!("retired \u{201c}{}\u{201d}", change.text),
        })
        .collect();
    format!("{who}: {}.", parts.join("; "))
}

/// What a change of skills did, in the words of the person who reads it.
fn skill_text(author: SkillAuthor, changes: &[SkillChange]) -> String {
    let who = match author {
        SkillAuthor::Bot => "The bot changed its skills",
        SkillAuthor::Review => "The bot's review changed its skills",
        SkillAuthor::User => "You changed the bot's skills",
        SkillAuthor::Curator => "Crow Bot set aside skills nobody used",
    };
    let parts: Vec<String> = changes
        .iter()
        .map(|change| {
            let name = &change.name;
            match change.kind {
                SkillChangeKind::Created => format!("wrote {name}"),
                SkillChangeKind::Corrected => format!("corrected {name}"),
                SkillChangeKind::Archived => format!("archived {name}"),
                SkillChangeKind::Restored => format!("restored {name}"),
                SkillChangeKind::RolledBack => format!("put back an earlier version of {name}"),
                SkillChangeKind::Imported => format!("imported {name}"),
                SkillChangeKind::Pinned => format!("pinned {name}"),
                SkillChangeKind::Unpinned => format!("unpinned {name}"),
                SkillChangeKind::Stale => format!("marked {name} stale"),
                SkillChangeKind::Other => format!("changed {name}"),
            }
        })
        .collect();
    format!("{who}: {}.", parts.join("; "))
}

fn column(key: i64, top: gpui::Pixels, last: bool, body: impl IntoElement) -> AnyElement {
    div()
        .w_full()
        .flex()
        .justify_center()
        .child(
            div()
                .id(("row", key.cast_unsigned()))
                .w_full()
                .max_w(layout::COLUMN_WIDTH)
                .px(space::S6)
                .pt(top)
                .when(last, |column| column.pb(space::S6))
                .child(body),
        )
        .into_any_element()
}

impl Workspace {
    pub(super) fn render_item(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx);
        let Some(index) = index.checked_sub(HEAD) else {
            return self.render_head(&theme, cx);
        };
        // The last row of a part of the history comes on screen: the events
        // that follow it are asked for.
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.newer.is_some() && index + 1 == open.transcript.rows().len())
        {
            self.load_newer();
        }
        let now = (self.clock)();
        let blocks = self
            .open
            .as_mut()
            .and_then(|open| prepare(open, index, now, window));
        let row = self.render_message_row(index, blocks.unwrap_or_default(), &theme, cx);
        let flashed = self.open.as_mut().and_then(|open| {
            let key = open.transcript.rows().get(index)?.key;
            let (flashed, started) = open.flash?;
            if now.duration_since(started) >= duration::FLASH {
                open.flash = None;
            }
            (flashed == key && open.flash.is_some()).then_some(key)
        });
        match flashed {
            Some(key) => {
                let wash = Hsla::from(theme.accent_soft);
                div()
                    .debug_selector(|| "revealed-message".into())
                    .w_full()
                    .child(row)
                    .with_animation(
                        ("revealed", key.cast_unsigned()),
                        Animation::new(duration::FLASH),
                        move |row, elapsed| row.bg(wash.opacity(opacity::SHOWN - elapsed)),
                    )
                    .into_any_element()
            }
            None => row,
        }
    }

    fn text_actions(&self, key: i64, cx: &mut Context<Self>) -> Actions {
        let (links, codes) = (cx.weak_entity(), cx.weak_entity());
        Actions {
            open_link: Rc::new(move |target, _, cx| {
                links.update(cx, |this, cx| this.open_link(target, cx)).ok();
            }),
            copy_code: Rc::new(move |index, code, _, cx| {
                codes
                    .update(cx, |this, cx| {
                        this.copy(Copied::Code(key, index), code.to_owned(), cx);
                    })
                    .ok();
            }),
            copied_code: match self.copied {
                Some(Copied::Code(row, index)) if row == key => Some(index),
                _ => None,
            },
        }
    }

    fn message_text(
        &self,
        key: i64,
        blocks: &[Rc<Block>],
        color: impl Into<Hsla>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let actions = self.text_actions(key, cx);
        div()
            .min_w_0()
            .text_size(text::LG.size)
            .line_height(text::LG.leading)
            .child(markdown::message(
                key,
                blocks,
                color.into(),
                &self.selection,
                &actions,
                theme,
            ))
    }

    fn message_actions(&self, row: &Row, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let key = row.key;
        let copied = self.copied == Some(Copied::Message(key));
        div()
            .flex_none()
            .h(layout::ACTION_ROW)
            .flex()
            .items_center()
            .gap(space::S1_5)
            .opacity(if copied {
                opacity::SHOWN
            } else {
                opacity::HIDDEN
            })
            .group_hover(MESSAGE_GROUP, |style| style.opacity(opacity::SHOWN))
            .child(
                div()
                    .text_size(text::SM.size)
                    .line_height(text::SM.leading)
                    .text_color(theme.text_muted)
                    .child(time_label(row.at_ms)),
            )
            .child(
                ui::small_icon_button(
                    "copy-message",
                    if copied { Icon::Check } else { Icon::Copy },
                    if copied { "Copied" } else { "Copy message" },
                    theme,
                )
                .debug_selector(move || format!("copy-message-{key}"))
                .on_click(cx.listener(move |this, _, _, cx| this.copy_message(key, cx))),
            )
    }

    /// The note the daemon put before a message: a disclosure under the
    /// bubble, closed until a person opens it.
    fn render_note(
        &self,
        open: &OpenConversation,
        key: i64,
        note: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shown = open.opened_notes.contains(&key);
        let (hover, focus) = (theme.hover, theme.border_focus);
        let toggle = div()
            .id("note")
            .debug_selector(move || format!("note-{key}"))
            .focusable()
            .tab_stop(true)
            .role(Role::Button)
            .aria_label(if shown {
                "Hide the note from Crow Bot"
            } else {
                "Show the note from Crow Bot"
            })
            .h(control::XS)
            .px(space::S1)
            .flex()
            .items_center()
            .gap(space::S1_5)
            .rounded(radius::SM)
            .border_1()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .focus_visible(move |style| style.border_color(focus))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_note(key, cx)))
            .text_size(text::SM.size)
            .line_height(text::SM.leading)
            .text_color(theme.text_muted)
            .child(ui::icon(
                if shown {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                icon_size::XS,
                theme.text_muted,
            ))
            .child("Note from Crow Bot");
        div()
            .max_w(layout::BUBBLE_MAX_WIDTH)
            .flex()
            .flex_col()
            .items_end()
            .gap(space::S1)
            .child(toggle)
            .children(shown.then(|| {
                div()
                    .debug_selector(move || format!("note-text-{key}"))
                    .w_full()
                    .border_l(size::QUOTE_BAR)
                    .border_color(theme.border_focus)
                    .pl(space::S3)
                    .text_size(text::SM.size)
                    .line_height(text::SM.leading)
                    .text_color(theme.text_secondary)
                    .child(SharedString::from(note.to_owned()))
            }))
    }

    fn render_message_row(
        &self,
        index: usize,
        blocks: Vec<Rc<Block>>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(open) = self.open.as_ref() else {
            return div().into_any_element();
        };
        let rows = open.transcript.rows();
        let Some(row) = rows.get(index) else {
            return div().into_any_element();
        };
        let key = row.key;
        let last = index + 1 == rows.len();
        let starts = open.transcript.starts_group(index);
        let top = if starts {
            layout::ROW_GAP
        } else {
            layout::ROW_GAP_GROUPED
        };
        let body = match &row.kind {
            RowKind::Day => {
                let label = SharedString::from(day_label(row.at_ms, Local::now()));
                let day = div()
                    .debug_selector(move || format!("day-{key}"))
                    .h(layout::DAY_ROW)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(text::SM.size)
                    .line_height(text::SM.leading)
                    .text_color(theme.text_muted)
                    .child(label);
                return column(key, layout::ROW_GAP, last, day);
            }
            RowKind::Notice(notice) => {
                let text = SharedString::from(notice_text(notice));
                let note = div()
                    .id("notice")
                    .debug_selector(move || format!("notice-{key}"))
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .w_full()
                    .px(space::S6)
                    .py(space::S1)
                    .text_center()
                    .text_size(text::SM.size)
                    .line_height(text::SM.leading)
                    .text_color(theme.text_muted)
                    .child(text);
                return column(key, layout::ROW_GAP, last, note);
            }
            RowKind::User { origin, note, .. } => {
                let bubble = self
                    .message_text(key, &blocks, theme.text, theme, cx)
                    .debug_selector(move || format!("bubble-{key}"))
                    .max_w(layout::BUBBLE_MAX_WIDTH)
                    .px(layout::BUBBLE_PADDING_X)
                    .py(layout::BUBBLE_PADDING_Y)
                    .rounded(radius::BUBBLE)
                    .bg(theme.surface_raised);
                let line = div()
                    .group(MESSAGE_GROUP)
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(space::S2)
                    .child(self.message_actions(row, theme, cx))
                    .child(bubble);
                // A turn the daemon started says so above its message, and
                // what the daemon told the session first sits under it,
                // closed until it is opened.
                let label = origin_label(*origin);
                if label.is_none() && note.is_none() {
                    return column(key, top, last, line);
                }
                let message = div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(space::S1)
                    .children(label.map(|label| {
                        div()
                            .debug_selector(move || format!("origin-{key}"))
                            .text_size(text::SM.size)
                            .line_height(text::SM.leading)
                            .text_color(theme.text_muted)
                            .child(label)
                    }))
                    .child(line)
                    .children(
                        note.as_ref()
                            .map(|note| self.render_note(open, key, note, theme, cx)),
                    );
                return column(key, top, last, message);
            }
            RowKind::Answer { .. } => {
                let ghost = blocks
                    .iter()
                    .any(|block| matches!(**block, Block::Code { .. } | Block::Table { .. }));
                let bubble = self
                    .message_text(key, &blocks, theme.text, theme, cx)
                    .debug_selector(move || format!("bubble-{key}"))
                    .max_w_full()
                    .when(ghost, |bubble| bubble.w_full())
                    .when(!ghost && !blocks.is_empty(), |bubble| {
                        bubble
                            .px(layout::BUBBLE_PADDING_X)
                            .py(layout::BUBBLE_PADDING_Y)
                            .rounded(radius::BUBBLE)
                            .bg(theme.surface)
                    });
                div()
                    .group(MESSAGE_GROUP)
                    .flex()
                    .flex_col()
                    .items_start()
                    .child(bubble)
                    .child(self.message_actions(row, theme, cx))
                    .into_any_element()
            }
            RowKind::Thought { .. } => div()
                .debug_selector(move || format!("thought-{key}"))
                .flex()
                .flex_col()
                .gap(space::S1)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S1_5)
                        .text_size(text::SM.size)
                        .line_height(text::SM.leading)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_muted)
                        .child(ui::icon(Icon::Lightbulb, icon_size::XS, theme.text_muted))
                        .child("Thinking"),
                )
                .child(
                    self.message_text(key, &blocks, theme.text_secondary, theme, cx)
                        .border_l(size::QUOTE_BAR)
                        .border_color(theme.border_focus)
                        .pl(space::S3),
                )
                .into_any_element(),
            RowKind::Steps { .. } => self.render_steps(open, row, theme, cx),
            RowKind::Approval(approval) => self.render_approval(open, key, approval, theme, cx),
            RowKind::Status(status) => {
                let controls = self.status_controls(status, last, theme, cx);
                render_status(key, status, controls, theme)
            }
        };
        let bot = self.selected_bot().map(|summary| &summary.bot);
        let avatar = bot.filter(|_| starts).map(|bot| {
            ui::avatar(bot, size::AVATAR_MESSAGE, theme)
                .debug_selector(move || format!("row-avatar-{key}"))
        });
        let name = bot.filter(|_| starts).map(|bot| {
            div()
                .debug_selector(move || format!("row-name-{key}"))
                .flex()
                .items_baseline()
                .gap(space::S2)
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(bot.name.clone())),
                )
                .child(
                    div()
                        .text_size(text::SM.size)
                        .line_height(text::SM.leading)
                        .text_color(theme.text_muted)
                        .child(time_label(row.at_ms)),
                )
        });
        let line = div()
            .debug_selector(move || format!("row-{key}"))
            .flex()
            .gap(space::S2)
            .child(div().flex_none().w(layout::AVATAR_GUTTER).children(avatar))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(space::S1)
                    .children(name)
                    .child(body),
            );
        column(key, top, last, line)
    }

    fn render_approval(
        &self,
        open: &OpenConversation,
        key: i64,
        approval: &Approval,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = SharedString::from(
            approval
                .title
                .clone()
                .unwrap_or_else(|| "Use a tool".to_owned()),
        );
        let waiting = approval.state == ApprovalState::Waiting;
        let outcome =
            approval_outcome(approval.state, approval.automatic.as_ref()).map(|(label, tone)| {
                let color = match tone {
                    Tone::Allowed => theme.success_text,
                    Tone::Denied => theme.danger_text,
                    Tone::Closed => theme.text_muted,
                };
                (label, color)
            });
        let target = approval
            .target
            .as_ref()
            .map(|target| SharedString::from(target.clone()));
        let folder = approval
            .folder
            .as_ref()
            .map(|folder| SharedString::from(folder.clone()));
        let details = (target.is_some() || folder.is_some()).then(|| {
            div()
                .id("approval-target")
                .debug_selector(move || format!("approval-target-{key}"))
                .max_h(layout::APPROVAL_TARGET_MAX_HEIGHT)
                .overflow_y_scroll()
                .p(space::S3)
                .rounded(radius::MD)
                .bg(theme.canvas)
                .border_1()
                .border_color(theme.border_strong)
                .font(font::mono())
                .text_size(text::CODE.size)
                .line_height(text::CODE.leading)
                .flex()
                .flex_col()
                .gap(space::S1)
                .children(folder.map(|folder| {
                    div()
                        .debug_selector(move || format!("approval-folder-{key}"))
                        .text_color(theme.text_muted)
                        .child(folder)
                }))
                .children(target.map(|target| div().child(target)))
        });
        let buttons = approval.id.clone().filter(|_| waiting).map(|id| {
            let sending = open.answering.contains(&id);
            let kind = |kind| if sending { ButtonKind::Disabled } else { kind };
            let button = |name: &'static str, label: &'static str, kind| {
                ui::button(name, label, kind, theme).debug_selector(move || format!("{name}-{key}"))
            };
            let deny = button("deny", "Deny", kind(ButtonKind::Outline));
            let always = button("always-allow", "Always allow", kind(ButtonKind::Outline));
            let allow = button("allow", "Allow", kind(ButtonKind::Primary));
            let (deny_id, always_id, allow_id) = (id.clone(), id.clone(), id);
            div()
                .flex()
                .justify_end()
                .gap(space::S2)
                .child(deny.when(!sending, |deny| {
                    deny.on_click(cx.listener(move |this, _, window, cx| {
                        this.resolve_approval(deny_id.clone(), ApprovalDecision::Declined);
                        this.focus_composer(window, cx);
                        cx.notify();
                    }))
                }))
                .children((!approval.cut).then(|| {
                    always.when(!sending, |always| {
                        always.on_click(cx.listener(move |this, _, window, cx| {
                            this.ask_full_access(always_id.clone(), window, cx);
                        }))
                    })
                }))
                .children((!approval.cut).then(|| {
                    allow.when(!sending, |allow| {
                        allow.on_click(cx.listener(move |this, _, window, cx| {
                            this.resolve_approval(allow_id.clone(), ApprovalDecision::Allowed);
                            this.focus_composer(window, cx);
                            cx.notify();
                        }))
                    })
                }))
        });
        // A rule of the command answers this request and the next ones. The
        // daemon offers none for a request that is opaque or cut, and an
        // allow rule only where it would answer the request.
        let rules = approval
            .id
            .clone()
            .zip(approval.command.clone())
            .filter(|_| waiting && !approval.cut)
            .map(|(id, command)| {
                let sending = open.answering.contains(&id);
                let kind = if sending {
                    ButtonKind::Disabled
                } else {
                    ButtonKind::Raised
                };
                let shown =
                    SharedString::from(bot_pages::command_text(&command.program, &command.args));
                let refuse = ui::button(
                    "always-refuse-rule",
                    "Always refuse this command",
                    kind,
                    theme,
                )
                .debug_selector(move || format!("always-refuse-rule-{key}"));
                let allow = ui::button(
                    "always-allow-rule",
                    "Always allow this command",
                    kind,
                    theme,
                )
                .debug_selector(move || format!("always-allow-rule-{key}"));
                let (refuse_id, refuse_command) = (id.clone(), command.clone());
                let allowable = command.allowable;
                div()
                    .debug_selector(move || format!("approval-rules-{key}"))
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(
                        div()
                            .text_size(text::SM.size)
                            .line_height(text::SM.leading)
                            .text_color(theme.text_muted)
                            .flex()
                            .flex_wrap()
                            .gap(space::S1)
                            .child("For this bot, every time it runs")
                            .child(
                                div()
                                    .font(font::mono())
                                    .text_color(theme.text_secondary)
                                    .child(shown),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .gap(space::S2)
                            .child(refuse.when(!sending, |refuse| {
                                refuse.on_click(cx.listener(move |this, _, window, cx| {
                                    this.rule_from_request(
                                        refuse_id.clone(),
                                        RuleKind::Refuse,
                                        refuse_command.clone(),
                                    );
                                    this.focus_composer(window, cx);
                                    cx.notify();
                                }))
                            }))
                            .children(allowable.then(|| {
                                allow.when(!sending, |allow| {
                                    allow.on_click(cx.listener(move |this, _, window, cx| {
                                        this.rule_from_request(
                                            id.clone(),
                                            RuleKind::Allow,
                                            command.clone(),
                                        );
                                        this.focus_composer(window, cx);
                                        cx.notify();
                                    }))
                                })
                            })),
                    )
            });
        let heading = if waiting {
            "The bot asks for your approval"
        } else {
            "Approval request"
        };
        let card: Stateful<Div> = div()
            .id("approval")
            .debug_selector(move || format!("approval-{key}"))
            .role(Role::Group)
            .aria_label(SharedString::from(format!("{heading}: {title}")))
            .w_full()
            .max_w(layout::APPROVAL_WIDTH)
            .px(space::S4)
            .pt(space::S4)
            .pb(space::S3)
            .rounded(radius::CARD)
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border_strong)
            .flex()
            .flex_col()
            .gap(space::S3);
        card.child(
            div()
                .flex()
                .flex_col()
                .gap(space::S0_5)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S1_5)
                        .text_size(text::SM.size)
                        .line_height(text::SM.leading)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if waiting {
                            theme.warning_text
                        } else {
                            theme.text_muted
                        })
                        .child(ui::icon(
                            Icon::ShieldCheck,
                            icon_size::SM,
                            if waiting {
                                theme.warning_text
                            } else {
                                theme.text_muted
                            },
                        ))
                        .child(heading),
                )
                .child(
                    div()
                        .debug_selector(move || format!("approval-title-{key}"))
                        .text_size(text::LG.size)
                        .line_height(text::LG.leading)
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                ),
        )
        .children(details)
        .children((waiting && approval.cut).then(|| {
            div()
                .debug_selector(move || format!("approval-cut-{key}"))
                .text_size(text::SM.size)
                .line_height(text::SM.leading)
                .text_color(theme.warning_text)
                .child("This request is too long to show in full, so it can only be denied.")
        }))
        .children(outcome.map(|(label, color)| {
            div()
                .debug_selector(move || format!("approval-outcome-{key}"))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .child(label)
        }))
        .children(buttons)
        .children(rules)
        .into_any_element()
    }
}

impl Workspace {
    /// The sign-in of the provider, under the last turn that failed for the
    /// lack of one, until the provider is signed in.
    fn status_controls(
        &self,
        status: &Status,
        last: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Status::Failed {
            cause: Some(FailureCause::SignInRequired),
            provider: Some(provider),
            ..
        } = status
        else {
            return Vec::new();
        };
        match self.providers.iter().find(|known| known.id == *provider) {
            Some(known) if last && known.state != ProviderState::Ready => {
                self.provider_controls(known, "turn", theme, cx)
            }
            _ => Vec::new(),
        }
    }
}

fn render_status(
    key: i64,
    status: &Status,
    controls: Vec<AnyElement>,
    theme: &Theme,
) -> AnyElement {
    let (label, detail) = status_text(status);
    let failed = matches!(status, Status::Failed { .. });
    let provider_message = match status {
        Status::Failed {
            message,
            cause: Some(FailureCause::SignInRequired | FailureCause::UsageLimit),
            ..
        } if !message.is_empty() => Some(SharedString::from(message.clone())),
        _ => None,
    };
    let (glyph, color) = match status {
        Status::Failed { .. } => (Icon::CircleAlert, theme.danger_text),
        Status::Stopped => (Icon::Square, theme.text_muted),
        _ => (Icon::TriangleAlert, theme.warning_text),
    };
    let spoken = if detail.is_empty() {
        label.to_owned()
    } else {
        format!("{label}: {detail}")
    };
    div()
        .id("status")
        .debug_selector(move || format!("status-{key}"))
        .role(if failed { Role::Alert } else { Role::Status })
        .aria_label(SharedString::from(spoken))
        .flex()
        .flex_col()
        .gap(space::S1)
        .when(failed, |row| {
            row.p(space::S3)
                .rounded(radius::LG)
                .bg(theme.danger_soft)
                .max_w(layout::BUBBLE_MAX_WIDTH)
        })
        .child(
            div()
                .debug_selector(move || format!("status-label-{key}"))
                .flex()
                .items_center()
                .gap(space::S1_5)
                .text_size(text::SM.size)
                .line_height(text::SM.leading)
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .child(ui::icon(glyph, icon_size::XS, color))
                .child(label),
        )
        .children((!detail.is_empty()).then(|| {
            div()
                .when(!failed, |detail| detail.text_color(theme.text_muted))
                .child(SharedString::from(detail))
        }))
        .children(provider_message.map(|message| {
            div()
                .text_size(text::SM.size)
                .line_height(text::SM.leading)
                .text_color(theme.text_secondary)
                .child(message)
        }))
        .children((!controls.is_empty()).then(|| {
            div()
                .debug_selector(move || format!("status-controls-{key}"))
                .pt(space::S1)
                .flex()
                .flex_wrap()
                .items_center()
                .gap(space::S2)
                .children(controls)
        }))
        .into_any_element()
}

/// How an outcome of an approval reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Allowed,
    Denied,
    Closed,
}

/// The line that says how an approval ended, and who ended it when the
/// daemon did. A reason this client does not know is shown by its name.
fn approval_outcome(
    state: ApprovalState,
    automatic: Option<&ApprovalReason>,
) -> Option<(SharedString, Tone)> {
    let (label, tone) = match (state, automatic) {
        (ApprovalState::Waiting, _) => return None,
        (ApprovalState::Allowed, Some(ApprovalReason::Unsupported(name))) => {
            return Some((format!("Allowed by Crow Bot: {name}").into(), Tone::Allowed));
        }
        (ApprovalState::Declined, Some(ApprovalReason::Unsupported(name))) => {
            return Some((format!("Denied by Crow Bot: {name}").into(), Tone::Denied));
        }
        (ApprovalState::Allowed, Some(ApprovalReason::PermissionLevel)) => {
            ("Allowed by Full access", Tone::Allowed)
        }
        (ApprovalState::Allowed, Some(ApprovalReason::DaemonTool)) => {
            ("Allowed: a Crow Bot tool", Tone::Allowed)
        }
        (ApprovalState::Allowed, Some(ApprovalReason::Rule { .. })) => {
            ("Allowed by a rule of this bot", Tone::Allowed)
        }
        (ApprovalState::Allowed, _) => ("Allowed", Tone::Allowed),
        (ApprovalState::Declined, Some(ApprovalReason::NoAllowOnce)) => {
            ("Denied: it could not be allowed once", Tone::Denied)
        }
        (ApprovalState::Declined, Some(ApprovalReason::Floor)) => {
            ("Denied: Crow Bot never allows this", Tone::Denied)
        }
        (ApprovalState::Declined, Some(ApprovalReason::Rule { .. })) => {
            ("Denied by a rule of this bot", Tone::Denied)
        }
        (ApprovalState::Declined, Some(ApprovalReason::NotRecorded)) => {
            ("Denied: the answer could not be saved", Tone::Denied)
        }
        (ApprovalState::Declined, Some(ApprovalReason::ReviewSession)) => {
            ("Denied: a review uses Crow Bot's tools only", Tone::Denied)
        }
        (ApprovalState::Declined, Some(ApprovalReason::SummaryTurn)) => {
            ("Denied: a summary turn runs no tool", Tone::Denied)
        }
        (ApprovalState::Declined, _) => ("Denied", Tone::Denied),
        (ApprovalState::Cancelled, _) => ("Cancelled", Tone::Closed),
        (ApprovalState::Expired, _) => ("Not answered", Tone::Closed),
    };
    Some((label.into(), tone))
}

#[cfg(test)]
mod tests {

    use chrono::Duration;
    use crowbot_protocol::MemoryScope;

    use super::*;

    #[test]
    fn a_stored_pause_for_want_of_a_daily_limit_reads_as_before() {
        let stored =
            r#"{"type":"routine_paused","data":{"routine_id":4,"cause":"no_daily_limit"}}"#;
        let Ok(crowbot_protocol::Event::RoutinePaused { cause, .. }) = serde_json::from_str(stored)
        else {
            panic!("the stored event does not read");
        };
        assert_eq!(cause, RoutinePause::NoDailyLimit);
        assert_eq!(
            routine_paused_text(cause),
            "Crow Bot paused this routine: the bot has no daily limit of turns."
        );
    }

    #[test]
    fn a_day_reads_as_today_yesterday_or_its_date() {
        let now = Local
            .with_ymd_and_hms(2026, 11, 14, 15, 0, 0)
            .single()
            .unwrap();
        let at = |days: i64| (now - Duration::days(days)).timestamp_millis();
        assert_eq!(day_label(at(0), now), "Today");
        assert_eq!(day_label(at(1), now), "Yesterday");
        assert_eq!(day_label(at(3), now), "Wed, Nov 11");
        assert_eq!(day_label(at(400), now), "Oct 10, 2025");
    }

    #[test]
    fn a_provider_error_names_the_action_and_the_provider() {
        let failed = |cause, provider: &str| Status::Failed {
            message: "401".to_owned(),
            cause,
            provider: Some(provider.to_owned()),
        };
        let (label, detail) = status_text(&failed(Some(FailureCause::SignInRequired), "claude"));
        assert_eq!(label, "Sign-in needed");
        assert!(detail.starts_with("Sign in to Claude"), "{detail}");
        let (label, detail) = status_text(&failed(Some(FailureCause::UsageLimit), "codex"));
        assert_eq!(label, "Usage limit reached");
        assert!(detail.contains("ChatGPT"), "{detail}");
        assert_eq!(
            notice_text(&Notice::ProviderChanged {
                from: "claude".to_owned(),
                to: "codex".to_owned(),
            }),
            "The bot moved from Claude to ChatGPT. ChatGPT received what was said before."
        );
        assert_eq!(
            notice_text(&Notice::SkillChanged {
                author: SkillAuthor::User,
                changes: vec![
                    SkillChange {
                        name: "deploy".to_owned(),
                        kind: SkillChangeKind::RolledBack,
                        old_hash: Some("b".to_owned()),
                        new_hash: Some("a".to_owned()),
                    },
                    SkillChange {
                        name: "tidy".to_owned(),
                        kind: SkillChangeKind::Archived,
                        old_hash: Some("c".to_owned()),
                        new_hash: Some("c".to_owned()),
                    },
                ],
            }),
            "You changed the bot's skills: put back an earlier version of deploy; archived tidy."
        );
        assert_eq!(
            notice_text(&Notice::SkillUnavailable {
                name: "deploy".to_owned(),
                message: "cannot create /data/skills/1: Permission denied".to_owned(),
            }),
            "The bot started without its skill deploy: cannot create /data/skills/1: Permission denied."
        );
        assert_eq!(
            notice_text(&Notice::MemoryChanged {
                author: MemoryAuthor::Bot,
                changes: vec![
                    MemoryChange {
                        kind: MemoryChangeKind::Added,
                        entry_id: 3,
                        replaced_id: None,
                        scope: MemoryScope::User,
                        text: "Lives in Lyon".to_owned(),
                        core: true,
                    },
                    MemoryChange {
                        kind: MemoryChangeKind::Corrected,
                        entry_id: 4,
                        replaced_id: Some(1),
                        scope: MemoryScope::Bot,
                        text: "Uses bun".to_owned(),
                        core: false,
                    },
                ],
            }),
            "The bot changed its memory: kept \u{201c}Lives in Lyon\u{201d}; corrected #1 to \u{201c}Uses bun\u{201d}."
        );
        assert_eq!(
            notice_text(&Notice::TurnNotStarted {
                origin: TurnOrigin::Retry,
                cause: TurnRefusal::TurnLimit,
            }),
            "Crow Bot did not send the message again: the bot reached its daily limit of turns."
        );
        assert_eq!(
            notice_text(&Notice::ReviewApplied {
                review_conversation_id: 9,
                memory: Vec::new(),
                skills: vec![SkillChange {
                    name: "deploy".to_owned(),
                    kind: SkillChangeKind::Created,
                    old_hash: None,
                    new_hash: Some("a".to_owned()),
                }],
            }),
            "The bot's review changed its skills: wrote deploy. The review is a conversation of the bot."
        );
        assert_eq!(
            notice_text(&Notice::MemoryChangeProposed {
                proposal_id: 4,
                review_conversation_id: 9,
                operations: vec![
                    MemoryOperation::Add {
                        scope: MemoryScope::Bot,
                        text: "Moved to Nantes".to_owned(),
                        core: false,
                        source_event_id: Some(3),
                    },
                    MemoryOperation::Retire { id: 2 },
                ],
            }),
            "The bot's review proposed a change of its memory that waits for you: keep \u{201c}Moved to Nantes\u{201d}; retire #2. Accept or decline it on the bot's Memory page."
        );
        assert_eq!(
            notice_text(&Notice::RoutineMissed {
                routine_id: 1,
                missed: 3,
                caught_up: true,
            }),
            "Crow Bot was not running for 3 occurrences of this routine: it runs once to catch up."
        );
        assert_eq!(
            notice_text(&Notice::RoutinePaused {
                routine_id: 1,
                cause: RoutinePause::SignInRequired,
            }),
            "Crow Bot paused this routine: its provider needs a sign-in. Sign in, then resume it."
        );
        assert_eq!(
            notice_text(&Notice::RoutineScriptRecorded {
                routine_id: 1,
                previous_hash: "0123456789abcdef0123".to_owned(),
                hash: "fedcba9876543210fedc".to_owned(),
            }),
            "The guard script of this routine changed, and Crow Bot recorded its new content (SHA-256 now fedcba987654, before 0123456789ab) and runs it."
        );
        assert_eq!(
            notice_text(&Notice::RoutineChanged {
                routine_id: 1,
                name: "Morning".to_owned(),
                kind: RoutineChangeKind::Created,
            }),
            "The routine \u{201c}Morning\u{201d} was created. Each run is a conversation turn of its own."
        );
        assert_eq!(
            notice_text(&Notice::SkillChanged {
                author: SkillAuthor::Curator,
                changes: vec![SkillChange {
                    name: "deploy".to_owned(),
                    kind: SkillChangeKind::Stale,
                    old_hash: Some("a".to_owned()),
                    new_hash: Some("a".to_owned()),
                }],
            }),
            "Crow Bot set aside skills nobody used: marked deploy stale."
        );
        assert_eq!(
            notice_text(&Notice::CheckpointSkipped {
                moment: CheckpointMoment::BeforeTurn,
                cause: crowbot_protocol::CheckpointCause::Unreadable,
                path: Some("locked.txt".to_owned()),
                message: "The daemon could not read locked.txt: permission denied".to_owned(),
            }),
            "Crow Bot could not record the bot's folder before this turn, so what it changes cannot be put back from here. The daemon could not read locked.txt: permission denied"
        );
        assert_eq!(
            notice_text(&Notice::CheckpointRestored {
                turn_event_id: 4,
                restored: vec!["a.txt".to_owned(), "b.txt".to_owned()],
                removed: vec!["c.txt".to_owned()],
                left: vec![LeftFile {
                    path: "big.bin".to_owned(),
                    cause: LeftCause::NotKept,
                    message: None,
                }],
            }),
            "You put the folder back as it was before an earlier turn: restored a.txt, b.txt; removed c.txt. Left as they are: big.bin (too large to keep a copy)."
        );
        assert_eq!(
            notice_text(&Notice::GoalSet {
                text: "Make the tests pass\nthen stop".to_owned(),
                checks: vec!["cargo test".to_owned()],
            }),
            "You set a goal: \u{201c}Make the tests pass\u{201d}. It is met once the bot says so and its check passes."
        );
        assert_eq!(
            notice_text(&Notice::GoalChecked {
                command: "cargo test".to_owned(),
                outcome: GoalCheckOutcome::Failed,
                exit_code: Some(101),
            }),
            "The check cargo test failed with exit code 101. Its output went back to the bot."
        );
        assert_eq!(
            notice_text(&Notice::GoalEnded {
                end: GoalEnd::Met,
                turns: 2,
            }),
            "The goal is met, after 2 turns."
        );
        assert_eq!(
            notice_text(&Notice::GoalPaused {
                cause: GoalPause::TurnLimit,
                turns: 20,
                check: None,
            }),
            "Crow Bot paused the goal: it worked through its 20 turns. Resume it to go on."
        );
        assert_eq!(
            notice_text(&Notice::GoalPaused {
                cause: GoalPause::CheckFailing,
                turns: 4,
                check: Some("cargo test".to_owned()),
            }),
            "Crow Bot paused the goal: the check cargo test kept failing, turn after turn. Resume it to go on."
        );
        assert_eq!(
            notice_text(&Notice::GoalResumed),
            "You resumed the goal. The bot works toward it again, with its count of turns at zero."
        );
        assert_eq!(
            notice_text(&Notice::DelegationStarted {
                child_conversation_id: 9,
                bot_name: "Ada".to_owned(),
                goal: "Count the files\nthen stop".to_owned(),
            }),
            "This conversation delegated to \u{201c}Ada\u{201d}: \u{201c}Count the files\u{201d}. Its result comes back here once it ends."
        );
        assert_eq!(
            notice_text(&Notice::ModelUnavailable {
                model: "opus".to_owned(),
                provider: Some("claude".to_owned()),
            }),
            "Claude no longer offers the model opus. The bot now runs on the default model."
        );
        assert_eq!(
            status_text(&failed(None, "claude")),
            ("Error", "401".to_owned())
        );
        assert_eq!(status_text(&Status::Stopped).0, "Stopped");
        assert!(
            status_text(&Status::DaemonRestarted)
                .1
                .contains("daemon restarted")
        );
    }

    #[test]
    fn an_answer_of_a_rule_a_floor_or_a_failed_save_names_who_gave_it() {
        let outcome = |state, reason: ApprovalReason| {
            approval_outcome(state, Some(&reason)).map(|(label, tone)| (label.to_string(), tone))
        };
        let expected = |label: &str, tone| Some((label.to_owned(), tone));
        assert_eq!(
            outcome(ApprovalState::Declined, ApprovalReason::Floor),
            expected("Denied: Crow Bot never allows this", Tone::Denied)
        );
        assert_eq!(
            outcome(ApprovalState::Declined, ApprovalReason::Rule { id: 4 }),
            expected("Denied by a rule of this bot", Tone::Denied)
        );
        assert_eq!(
            outcome(ApprovalState::Allowed, ApprovalReason::Rule { id: 4 }),
            expected("Allowed by a rule of this bot", Tone::Allowed)
        );
        assert_eq!(
            outcome(ApprovalState::Declined, ApprovalReason::NotRecorded),
            expected("Denied: the answer could not be saved", Tone::Denied)
        );
        let unknown = || ApprovalReason::Unsupported("asked_twice".to_owned());
        assert_eq!(
            outcome(ApprovalState::Declined, unknown()),
            expected("Denied by Crow Bot: asked_twice", Tone::Denied)
        );
        assert_eq!(
            outcome(ApprovalState::Allowed, unknown()),
            expected("Allowed by Crow Bot: asked_twice", Tone::Allowed)
        );
        assert_eq!(
            outcome(ApprovalState::Cancelled, unknown()),
            expected("Cancelled", Tone::Closed)
        );
        assert_eq!(approval_outcome(ApprovalState::Waiting, None), None);
    }
}
