//! The pages of the bot panel for what the harness keeps for a bot (EP-012
//! of `tasks/prd-crow-bot-harness.md`): its memory and its skills (US-044),
//! its routines (US-045), its approval rules, what the daemon may start on
//! its own, and what its turns consumed today (US-046).
//!
//! A page shows what the daemon last told about the bot and changes nothing
//! before the daemon answers: an action the daemon refuses leaves the list as
//! it was, with the daemon's message over it.

use chrono::{DateTime, Local, TimeZone};
use crowbot_protocol::{
    ApprovalRule, ClientMessage, Consumption, Cost, HarnessSettings, MemoryAuthor, MemoryEntry,
    MemoryOperation, MemoryProposal, MemoryScope, OriginConsumption, ProposalDecision, Routine,
    RoutineRun, RoutineState, RoutineStateChange, RuleCommand, RuleDraft, RuleKind, RunOutcome,
    Schedule, ServerMessage, SkillAuthor, SkillChangeKind, SkillState, SkillStateChange,
    SkillSummary, SkillVersion, TurnOrigin, TurnSwitches,
};
use gpui::{
    AnyElement, Context, Div, Focusable, FontWeight, Hsla, Role, SharedString, Stateful, Styled,
    Window, div, prelude::*,
};

use super::forms;
use super::palette::RevealTarget;
use super::{Confirm, Workspace, grouped};
use crate::assets::Icon;
use crate::theme::{Theme, font, icon as icon_size, layout, radius, size, space, text};
use crate::ui::{self, ButtonKind};

const UNREACHABLE: &str = "The daemon cannot be reached.";
/// The field of a refusal that belongs to the daily limit of turns.
const LIMIT_FIELD: &str = "daily_turn_limit";
/// What the field of the daily limit of turns is for: a cap, optional.
pub(super) const LIMIT_HELP: &str =
    "The most turns Crow Bot may start on its own for this bot each day. Empty means no limit.";
/// What the switches start, read under them.
pub(super) const SWITCHES_NOTE: &str = "A message you send always starts a turn. The daily limit is optional: it only caps the turns these switches start.";
/// The origins whose switch a person sets, in the order the page lists them.
const SWITCHED: [TurnOrigin; 6] = [
    TurnOrigin::Routine,
    TurnOrigin::Review,
    TurnOrigin::Goal,
    TurnOrigin::Delegation,
    TurnOrigin::Retry,
    TurnOrigin::Budget,
];

/// What the bot panel shows: the bot's settings, or one of its pages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum PanelPage {
    #[default]
    Main,
    Memory,
    Skills,
    /// One skill and its versions.
    Skill(String),
    Routines,
    Rules,
    Autonomy,
    Usage,
}

impl PanelPage {
    pub(super) fn title(&self) -> SharedString {
        match self {
            Self::Main => "Bot settings".into(),
            Self::Memory => "Memory".into(),
            Self::Skills => "Skills".into(),
            Self::Skill(name) => name.clone().into(),
            Self::Routines => "Routines".into(),
            Self::Rules => "Approval rules".into(),
            Self::Autonomy => "Switches".into(),
            Self::Usage => "Usage today".into(),
        }
    }

    /// The page the Back button goes to.
    fn parent(&self) -> Self {
        match self {
            Self::Skill(_) => Self::Skills,
            _ => Self::Main,
        }
    }
}

/// What answers an action of a page: the daemon tells it once the action
/// was applied, and refuses with an error otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Awaited {
    Memory,
    Skills,
    Routine(i64),
    RoutineGone(i64),
    /// The list of routines asked right after the action: an error that the
    /// daemon sent before it belongs to the action.
    Routines,
    Harness,
    Rules,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PageRefusal {
    pub message: SharedString,
    /// The field the daemon named, when it named one.
    pub field: Option<String>,
}

/// What the daemon last told about the bot of the panel.
#[derive(Default)]
pub(super) struct PageData {
    pub memory: Option<Vec<MemoryEntry>>,
    /// The changes of memory reviews proposed, which wait for the person.
    pub proposals: Vec<MemoryProposal>,
    pub skills: Option<Vec<SkillSummary>>,
    /// The versions of one skill, the oldest first.
    pub history: Option<(String, Vec<SkillVersion>)>,
    pub routines: Option<Vec<Routine>>,
    pub rules: Option<Vec<ApprovalRule>>,
    pub built_in: Vec<String>,
    pub harness: Option<HarnessSettings>,
    pub usage: Option<Consumption>,
    awaited: Option<Awaited>,
    pub refusal: Option<PageRefusal>,
    /// What the field of the daily limit holds is not a number of turns.
    pub limit_error: Option<SharedString>,
    /// The daily limit the field was last set to from the daemon.
    limit_shown: Option<Option<u32>>,
    /// A rule typed on the rules page waits for the daemon.
    rule_sent: bool,
    /// The rule field empties at the next frame.
    clear_rule: bool,
}

impl PageData {
    /// An answer arrived: the action it answers is done.
    fn answered(&mut self, awaited: &Awaited) {
        if self.awaited.as_ref() == Some(awaited) {
            self.awaited = None;
            self.refusal = None;
        }
    }
}

fn switch_of(switches: &mut TurnSwitches, origin: TurnOrigin) -> Option<&mut bool> {
    Some(match origin {
        TurnOrigin::User => return None,
        TurnOrigin::Routine => &mut switches.routine,
        TurnOrigin::Review => &mut switches.review,
        TurnOrigin::Goal => &mut switches.goal,
        TurnOrigin::Delegation => &mut switches.delegation,
        TurnOrigin::Retry => &mut switches.retry,
        TurnOrigin::Budget => &mut switches.budget,
    })
}

fn origin_key(origin: TurnOrigin) -> &'static str {
    match origin {
        TurnOrigin::User => "user",
        TurnOrigin::Routine => "routine",
        TurnOrigin::Review => "review",
        TurnOrigin::Goal => "goal",
        TurnOrigin::Delegation => "delegation",
        TurnOrigin::Retry => "retry",
        TurnOrigin::Budget => "budget",
    }
}

/// The switch of an origin: its title and what it lets Crow Bot do.
fn switch_text(origin: TurnOrigin) -> (&'static str, &'static str) {
    match origin {
        TurnOrigin::User => ("Your messages", "A message you send always starts a turn."),
        TurnOrigin::Routine => ("Routines", "Runs its routines on their schedule."),
        TurnOrigin::Review => (
            "Reviews",
            "Looks back on its recent work to update its memory and its skills.",
        ),
        TurnOrigin::Goal => (
            "Goals",
            "Keeps working toward a goal you set, one turn after another.",
        ),
        TurnOrigin::Delegation => (
            "Delegations",
            "Hands tasks to other bots, and takes the tasks they hand it.",
        ),
        TurnOrigin::Retry => (
            "Retries",
            "Sends a message again when its turn failed before saying anything.",
        ),
        TurnOrigin::Budget => (
            "Summaries",
            "Writes a summary when a turn reaches its limit of tool calls.",
        ),
    }
}

/// How the usage page names the turns of an origin.
fn usage_label(origin: TurnOrigin) -> &'static str {
    match origin {
        TurnOrigin::User => "Your messages",
        other => switch_text(other).0,
    }
}

pub(super) fn turns(count: u32) -> String {
    let count = usize::try_from(count).unwrap_or(usize::MAX);
    match count {
        1 => "1 turn".to_owned(),
        _ => format!("{} turns", grouped(count)),
    }
}

/// What the agents reported of the turns of an origin, or that they
/// reported nothing.
pub(super) fn usage_detail(usage: &OriginConsumption) -> String {
    if usage.turns_with_tokens == 0 {
        return "Tokens unknown".to_owned();
    }
    let total = usize::try_from(usage.total_tokens).unwrap_or(usize::MAX);
    let mut detail = format!("{} tokens", grouped(total));
    if usage.turns_with_tokens < usage.turns {
        detail.push_str(&format!(
            " from {} of {}",
            usage.turns_with_tokens,
            turns(usage.turns)
        ));
    }
    for cost in &usage.costs {
        detail.push_str(" · ");
        detail.push_str(&cost_text(cost));
    }
    detail
}

pub(super) fn cost_text(cost: &Cost) -> String {
    match cost.currency.as_str() {
        "USD" => format!("${:.2}", cost.amount),
        "EUR" => format!("€{:.2}", cost.amount),
        currency => format!("{:.2} {currency}", cost.amount),
    }
}

/// A period in the largest unit that divides it.
pub(super) fn period(seconds: u64) -> String {
    let (count, unit) = [(86_400, "day"), (3_600, "hour"), (60, "minute")]
        .into_iter()
        .find(|(unit, _)| seconds.is_multiple_of(*unit))
        .map_or((seconds, "second"), |(length, unit)| {
            (seconds / length, unit)
        });
    if count == 1 {
        format!("Every {unit}")
    } else {
        format!("Every {count} {unit}s")
    }
}

/// An instant on the wall clock of `now`: the day is named when it is today
/// or tomorrow, and the year when it is not this one.
pub(super) fn moment<Tz: TimeZone>(at_ms: i64, now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let Some(at) = now.timezone().timestamp_millis_opt(at_ms).single() else {
        return String::new();
    };
    let time = at.format("%-I:%M %p");
    let (day, today) = (at.date_naive(), now.date_naive());
    if day == today {
        format!("Today, {time}")
    } else if today.succ_opt() == Some(day) {
        format!("Tomorrow, {time}")
    } else if today.pred_opt() == Some(day) {
        format!("Yesterday, {time}")
    } else if at.format("%Y").to_string() == now.format("%Y").to_string() {
        format!("{}, {time}", at.format("%a, %b %-d"))
    } else {
        format!("{}, {time}", at.format("%b %-d, %Y"))
    }
}

/// The kind of a schedule and its fields, as a person reads them.
pub(super) fn schedule_text<Tz: TimeZone>(schedule: &Schedule, now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match schedule {
        Schedule::Once { at_ms } => format!("Once, {}", moment(*at_ms, now)),
        Schedule::Every { seconds } => period(*seconds),
        Schedule::Cron { expression, zone } => format!("Cron {expression}, in {zone}"),
    }
}

fn outcome_label(outcome: RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Queued => "Queued",
        RunOutcome::Running => "Running",
        RunOutcome::Completed => "Completed",
        RunOutcome::Failed => "Failed",
        RunOutcome::Interrupted => "Interrupted",
        RunOutcome::Stopped => "Stopped",
        RunOutcome::Skipped => "Skipped",
        RunOutcome::NotStarted => "Not started",
        RunOutcome::Missed => "Missed",
        RunOutcome::Silent => "Nothing new",
        RunOutcome::Blocked => "Blocked by the scan",
        RunOutcome::ScriptFailed => "Guard script failed",
        RunOutcome::Other => "Ended",
    }
}

/// How the last run of a routine ended, and when.
pub(super) fn last_run_text<Tz: TimeZone>(run: Option<&RoutineRun>, now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let Some(run) = run else {
        return "Not run yet".to_owned();
    };
    let label = outcome_label(run.outcome);
    let mut line = match run.ended_at_ms {
        Some(ended) => format!("Last run: {label}, {}", moment(ended, now)),
        None if run.outcome.unfinished() => {
            format!("Last run: {label} since {}", moment(run.at_ms, now))
        }
        None => format!("Last run: {label}, {}", moment(run.at_ms, now)),
    };
    if let Some(detail) = run.detail.as_deref().filter(|detail| !detail.is_empty()) {
        line.push_str(": ");
        line.push_str(detail);
    }
    line
}

fn skill_change_label(kind: SkillChangeKind) -> &'static str {
    match kind {
        SkillChangeKind::Created => "Created",
        SkillChangeKind::Corrected => "Corrected",
        SkillChangeKind::Archived => "Archived",
        SkillChangeKind::Restored => "Restored",
        SkillChangeKind::RolledBack => "Rolled back",
        SkillChangeKind::Imported => "Imported",
        SkillChangeKind::Pinned => "Pinned",
        SkillChangeKind::Unpinned => "Unpinned",
        SkillChangeKind::Stale => "Marked unused",
        SkillChangeKind::Other => "Changed",
    }
}

fn skill_author(author: SkillAuthor) -> &'static str {
    match author {
        SkillAuthor::Bot => "by the bot",
        SkillAuthor::Review => "by a review",
        SkillAuthor::User => "by you",
        SkillAuthor::Curator => "by Crow Bot",
    }
}

fn memory_author(author: MemoryAuthor) -> &'static str {
    match author {
        MemoryAuthor::Bot => "Learned by the bot",
        MemoryAuthor::Review => "Kept by a review",
        MemoryAuthor::User => "Written by you",
    }
}

/// The words of a command, as a rule holds them: the program, then its
/// arguments.
pub(super) fn rule_words(typed: &str) -> Option<(String, Vec<String>)> {
    let mut words = typed.split_whitespace().map(str::to_owned);
    let program = words.next()?;
    Some((program, words.collect()))
}

pub(super) fn command_text(program: &str, args: &[String]) -> String {
    std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A small label: a state, a scope, a kind.
fn pill(label: impl Into<SharedString>, color: impl Into<Hsla>, fill: impl Into<Hsla>) -> Div {
    div()
        .flex_none()
        .h(size::CHIP_HEIGHT)
        .px(space::S1_5)
        .flex()
        .items_center()
        .rounded_full()
        .bg(fill.into())
        .text_color(color.into())
        .text_size(text::SM.size)
        .line_height(text::SM.leading)
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

/// Keeps the curve of the card on the ends of its first and last rows, so
/// that the fill of a row under the pointer never paints a square corner.
fn ends<E: Styled>(row: E, index: usize, count: usize) -> E {
    let row = if index == 0 {
        row.rounded_t(radius::MD_INSET)
    } else {
        row
    };
    if index + 1 == count {
        row.rounded_b(radius::MD_INSET)
    } else {
        row
    }
}

/// What each operation of a proposal would do, with the text of the entry
/// it changes; an entry no longer in memory is named by its number.
pub(super) fn proposal_lines(
    operations: &[MemoryOperation],
    entries: &[MemoryEntry],
) -> Vec<String> {
    let text_of = |id: i64| {
        entries
            .iter()
            .find(|entry| entry.id == id)
            .map_or_else(|| format!("#{id}"), |entry| quoted(&entry.text))
    };
    operations
        .iter()
        .map(|operation| match operation {
            MemoryOperation::Add { text, .. } => format!("Keep {}", quoted(text)),
            MemoryOperation::Correct { id, text, core } => match (text, core) {
                (Some(text), _) => format!("Correct {} to {}", text_of(*id), quoted(text)),
                (None, Some(true)) => format!("Put {} in every session", text_of(*id)),
                (None, _) => format!("Take {} out of every session", text_of(*id)),
            },
            MemoryOperation::Retire { id } => format!("Forget {}", text_of(*id)),
        })
        .collect()
}

/// A text a person wrote or a bot kept, between quotation marks.
fn quoted(text: &str) -> String {
    format!("\u{201c}{}\u{201d}", text.trim())
}

fn group(heading: &'static str, body: impl IntoElement, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(space::S1_5)
        .child(forms::group_heading(heading, theme))
        .child(body)
}

/// A card of rows with a hairline between two of them.
fn rows_card(rows: Vec<AnyElement>, theme: &Theme) -> Div {
    let mut card = forms::card(theme);
    for (index, row) in rows.into_iter().enumerate() {
        if index > 0 {
            card = card.child(div().flex_none().h(size::HAIRLINE).bg(theme.border_strong));
        }
        card = card.child(row);
    }
    card
}

/// What a list shows while it holds nothing.
fn empty_state(
    id: &'static str,
    glyph: Icon,
    title: &'static str,
    detail: &'static str,
    theme: &Theme,
) -> Div {
    forms::card(theme).child(
        div()
            .debug_selector(move || id.into())
            .p(space::S6)
            .flex()
            .flex_col()
            .items_center()
            .gap(space::S2)
            .text_center()
            .child(ui::icon(glyph, icon_size::LG, theme.text_muted))
            .child(
                div()
                    .text_size(text::LG.size)
                    .line_height(text::LG.leading)
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                div()
                    .text_size(text::MD.size)
                    .line_height(text::MD.leading)
                    .text_color(theme.text_muted)
                    .child(detail),
            ),
    )
}

fn loading(id: &'static str, theme: &Theme) -> Div {
    div()
        .debug_selector(move || id.into())
        .py(space::S6)
        .flex()
        .justify_center()
        .gap(space::S2)
        .text_color(theme.text_muted)
        .child(ui::spinner(id, icon_size::MD, theme.text_muted))
        .child("Loading…")
}

/// A box over a page: what the daemon refused, or a state that stops work.
fn notice_box(
    id: &'static str,
    glyph: Icon,
    message: SharedString,
    color: Hsla,
    fill: Hsla,
) -> Div {
    div()
        .debug_selector(move || id.into())
        .p(space::S3)
        .flex()
        .gap(space::S2)
        .rounded(radius::MD)
        .bg(fill)
        .text_size(text::SM.size)
        .line_height(text::SM.leading)
        .text_color(color)
        .child(
            div()
                .flex_none()
                .h(text::SM.leading)
                .flex()
                .items_center()
                .child(ui::icon(glyph, icon_size::SM, color)),
        )
        .child(div().flex_1().min_w_0().child(message))
}

fn secondary(line: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(text::SM.size)
        .line_height(text::SM.leading)
        .text_color(theme.text_muted)
        .child(line.into())
}

/// A switch: a track that the knob crosses, in an edge that the keyboard
/// focus lights.
fn switch(id: String, label: &'static str, on: bool, theme: &Theme) -> Stateful<Div> {
    let (track, knob, edge) = if on {
        (theme.accent, theme.on_accent, theme.accent)
    } else {
        (theme.control_active, theme.text_muted, theme.border_strong)
    };
    let gap = size::SWITCH_INSET - size::HAIRLINE;
    let left = if on {
        size::SWITCH_WIDTH - size::HAIRLINE - size::HAIRLINE - size::SWITCH_KNOB - gap
    } else {
        gap
    };
    let focus = theme.border_focus;
    let state = if on { "on" } else { "off" };
    let selector = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector.clone())
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(SharedString::from(format!("{label}: {state}")))
        .flex_none()
        .p(size::HAIRLINE)
        .rounded_full()
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .focus_visible(move |style| style.border_color(focus))
        .child(
            div()
                .relative()
                .w(size::SWITCH_WIDTH)
                .h(size::SWITCH_HEIGHT)
                .rounded_full()
                .bg(track)
                .border_1()
                .border_color(edge)
                .child(
                    div()
                        .absolute()
                        .top(gap)
                        .left(left)
                        .size(size::SWITCH_KNOB)
                        .rounded_full()
                        .bg(knob),
                ),
        )
}

impl Workspace {
    /// Shows a page of the bot panel and asks the daemon what it holds.
    pub(super) fn open_page(&mut self, page: PanelPage, cx: &mut Context<Self>) {
        self.panel.page = page;
        self.panel.data.refusal = None;
        self.panel.data.limit_error = None;
        self.ask_page();
        cx.notify();
    }

    fn page_back(&mut self, cx: &mut Context<Self>) {
        let parent = self.panel.page.parent();
        self.open_page(parent, cx);
    }

    /// Asks for what the page on screen shows, when it opens and when the
    /// daemon is back.
    pub(super) fn ask_page(&mut self) {
        let (Some(bot_id), true) = (self.panel.bot_id, self.live()) else {
            return;
        };
        let asks = match &self.panel.page {
            PanelPage::Main => Vec::new(),
            PanelPage::Memory => vec![ClientMessage::ListMemory { bot_id }],
            PanelPage::Skills => vec![ClientMessage::ListSkills { bot_id }],
            PanelPage::Skill(name) => vec![
                ClientMessage::ListSkills { bot_id },
                ClientMessage::ListSkillHistory {
                    bot_id,
                    name: name.clone(),
                },
            ],
            PanelPage::Routines => vec![
                ClientMessage::ListRoutines { bot_id },
                ClientMessage::GetDaemonInfo,
            ],
            PanelPage::Rules => vec![ClientMessage::ListApprovalRules { bot_id }],
            PanelPage::Autonomy => vec![ClientMessage::GetHarnessSettings { bot_id }],
            PanelPage::Usage => vec![ClientMessage::GetConsumption { bot_id }],
        };
        for ask in asks {
            self.connection.send(ask);
        }
    }

    /// Sends an action of a page. The page changes once the daemon answers.
    fn page_action(&mut self, messages: Vec<ClientMessage>, awaited: Awaited) -> bool {
        if !self.live() {
            self.panel.data.refusal = Some(PageRefusal {
                message: UNREACHABLE.into(),
                field: None,
            });
            return false;
        }
        self.panel.data.refusal = None;
        self.panel.data.awaited = Some(awaited);
        for message in messages {
            self.connection.send(message);
        }
        true
    }

    /// The daemon refused what was asked. The refusal goes to the page that
    /// waits for an answer, when one does.
    pub(super) fn page_refused(&mut self, field: Option<&str>, message: &str) -> bool {
        let data = &mut self.panel.data;
        if data.awaited.take().is_none() {
            return false;
        }
        data.rule_sent = false;
        data.refusal = Some(PageRefusal {
            message: message.to_owned().into(),
            field: field.map(str::to_owned),
        });
        true
    }

    pub(super) fn page_link_lost(&mut self) {
        if self.panel.data.awaited.take().is_some() {
            self.panel.data.rule_sent = false;
            self.panel.data.refusal = Some(PageRefusal {
                message: UNREACHABLE.into(),
                field: None,
            });
        }
    }

    /// What the daemon tells about a bot: the panel keeps it while it shows
    /// that bot.
    pub(super) fn page_told(&mut self, message: ServerMessage) {
        let shown = self.panel.bot_id;
        let ours = |bot_id: i64| shown == Some(bot_id);
        let skill_shown = match &self.panel.page {
            PanelPage::Skill(name) => Some(name.clone()),
            _ => None,
        };
        let live = self.live();
        let data = &mut self.panel.data;
        let mut ask = None;
        match message {
            ServerMessage::Memory {
                bot_id,
                entries,
                proposals,
            } if ours(bot_id) => {
                data.memory = Some(entries);
                data.proposals = proposals;
                data.answered(&Awaited::Memory);
            }
            ServerMessage::Skills { bot_id, skills } if ours(bot_id) => {
                data.skills = Some(skills);
                data.answered(&Awaited::Skills);
                // The versions of the skill on screen moved with it.
                if let (Some(name), true) = (skill_shown, live) {
                    ask = Some(ClientMessage::ListSkillHistory { bot_id, name });
                }
            }
            ServerMessage::SkillHistory {
                bot_id,
                name,
                versions,
            } if ours(bot_id) => data.history = Some((name, versions)),
            ServerMessage::Routines { bot_id, routines } if ours(bot_id) => {
                data.routines = Some(routines);
                data.answered(&Awaited::Routines);
            }
            ServerMessage::RoutineChanged(routine) if ours(routine.bot_id) => {
                let id = routine.id;
                if let Some(routines) = data.routines.as_mut() {
                    match routines.iter_mut().find(|known| known.id == id) {
                        Some(known) => *known = routine,
                        None => routines.push(routine),
                    }
                }
                data.answered(&Awaited::Routine(id));
            }
            ServerMessage::RoutineDeleted { bot_id, routine_id } if ours(bot_id) => {
                if let Some(routines) = data.routines.as_mut() {
                    routines.retain(|routine| routine.id != routine_id);
                }
                data.answered(&Awaited::RoutineGone(routine_id));
            }
            ServerMessage::ApprovalRules {
                bot_id,
                rules,
                built_in,
            } if ours(bot_id) => {
                data.rules = Some(rules);
                data.built_in = built_in;
                data.answered(&Awaited::Rules);
            }
            ServerMessage::ApprovalRuleAdded { bot_id, .. } if ours(bot_id) => {
                if std::mem::take(&mut data.rule_sent) {
                    data.clear_rule = true;
                }
            }
            ServerMessage::HarnessSettings { bot_id, settings } if ours(bot_id) => {
                data.harness = Some(settings);
                data.answered(&Awaited::Harness);
            }
            ServerMessage::Consumption(usage) if ours(usage.bot_id) => data.usage = Some(usage),
            _ => {}
        }
        if let Some(ask) = ask {
            self.connection.send(ask);
        }
    }

    /// Brings the fields of the pages in line with what the daemon holds.
    pub(super) fn sync_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.panel.data.clear_rule) {
            self.panel_rule
                .update(cx, |input, cx| input.set_text("", window, cx));
        }
        let Some(settings) = self.panel.data.harness else {
            if self.panel.data.limit_shown.take().is_some() {
                self.panel_limit
                    .update(cx, |input, cx| input.set_text("", window, cx));
            }
            return;
        };
        let focused = self.panel_limit.focus_handle(cx).is_focused(window);
        if self.panel.data.limit_shown != Some(settings.daily_turn_limit) && !focused {
            self.panel.data.limit_shown = Some(settings.daily_turn_limit);
            let shown = settings
                .daily_turn_limit
                .map(|limit| limit.to_string())
                .unwrap_or_default();
            self.panel_limit
                .update(cx, |input, cx| input.set_text(&shown, window, cx));
        }
    }

    fn retire_memory(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(bot_id) = self.panel.bot_id else {
            return;
        };
        self.page_action(
            vec![ClientMessage::ChangeMemory {
                bot_id,
                operations: vec![MemoryOperation::Retire { id }],
            }],
            Awaited::Memory,
        );
        cx.notify();
    }

    fn resolve_proposal(
        &mut self,
        proposal_id: i64,
        decision: ProposalDecision,
        cx: &mut Context<Self>,
    ) {
        let Some(bot_id) = self.panel.bot_id else {
            return;
        };
        self.page_action(
            vec![ClientMessage::ResolveMemoryProposal {
                bot_id,
                proposal_id,
                decision,
            }],
            Awaited::Memory,
        );
        cx.notify();
    }

    /// Opens the conversation at the event that grounds a memory entry.
    fn open_source(
        &mut self,
        conversation_id: i64,
        event_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.live() {
            return;
        }
        self.reveal = Some(RevealTarget::event(conversation_id, event_id));
        self.history = None;
        if self.selected == Some(conversation_id) {
            // A new snapshot gives every stored event its id.
            self.open = None;
            self.connection
                .send(ClientMessage::OpenConversation { conversation_id });
        }
        self.select(conversation_id);
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn open_routine_conversation(
        &mut self,
        conversation_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history = None;
        self.select(conversation_id);
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn set_skill_state(&mut self, name: String, change: SkillStateChange, cx: &mut Context<Self>) {
        let Some(bot_id) = self.panel.bot_id else {
            return;
        };
        self.page_action(
            vec![ClientMessage::SetSkillState {
                bot_id,
                name,
                change,
            }],
            Awaited::Skills,
        );
        cx.notify();
    }

    fn roll_back_skill(&mut self, name: String, hash: String, cx: &mut Context<Self>) {
        let Some(bot_id) = self.panel.bot_id else {
            return;
        };
        self.page_action(
            vec![ClientMessage::RollBackSkill { bot_id, name, hash }],
            Awaited::Skills,
        );
        cx.notify();
    }

    fn set_routine_state(
        &mut self,
        routine_id: i64,
        change: RoutineStateChange,
        cx: &mut Context<Self>,
    ) {
        self.page_action(
            vec![ClientMessage::SetRoutineState { routine_id, change }],
            Awaited::Routine(routine_id),
        );
        cx.notify();
    }

    fn run_routine_now(&mut self, routine_id: i64, cx: &mut Context<Self>) {
        let Some(bot_id) = self.panel.bot_id else {
            return;
        };
        // The daemon tells the routine before it refuses a run: the list
        // asked after the run tells which answer came last.
        self.page_action(
            vec![
                ClientMessage::RunRoutineNow { routine_id },
                ClientMessage::ListRoutines { bot_id },
            ],
            Awaited::Routines,
        );
        cx.notify();
    }

    fn ask_delete_routine(&mut self, routine_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(bot_id), true) = (self.panel.bot_id, self.live()) {
            self.confirm = Some(Confirm::DeleteRoutine(bot_id, routine_id));
            window.focus(&self.confirm_focus, cx);
            cx.notify();
        }
    }

    pub(super) fn delete_routine(&mut self, routine_id: i64) {
        self.page_action(
            vec![ClientMessage::DeleteRoutine { routine_id }],
            Awaited::RoutineGone(routine_id),
        );
    }

    /// The name of a routine of the panel's bot, for the dialog that asks
    /// before it is deleted.
    pub(super) fn routine_name(&self, routine_id: i64) -> Option<String> {
        self.panel
            .data
            .routines
            .as_ref()?
            .iter()
            .find(|routine| routine.id == routine_id)
            .map(|routine| routine.name.clone())
    }

    fn resume_daemon(&mut self, cx: &mut Context<Self>) {
        if self.live() {
            self.connection.send(ClientMessage::ResumeDaemon);
        }
        cx.notify();
    }

    fn delete_rule(&mut self, rule_id: i64, cx: &mut Context<Self>) {
        self.page_action(
            vec![ClientMessage::DeleteApprovalRule { rule_id }],
            Awaited::Rules,
        );
        cx.notify();
    }

    /// Gives the bot a refuse rule of the typed command: the only kind a
    /// person adds, since allow rules are retired.
    fn add_typed_rule(&mut self, cx: &mut Context<Self>) {
        let Some(bot_id) = self.panel.bot_id else {
            return;
        };
        let Some((program, args)) = rule_words(self.panel_rule.read(cx).text()) else {
            self.panel.data.refusal = Some(PageRefusal {
                message: "Type a command, such as cargo test.".into(),
                field: None,
            });
            cx.notify();
            return;
        };
        if self.page_action(
            vec![ClientMessage::AddApprovalRule {
                bot_id,
                rule: RuleDraft {
                    kind: RuleKind::Refuse,
                    program,
                    args,
                },
            }],
            Awaited::Rules,
        ) {
            self.panel.data.rule_sent = true;
        }
        cx.notify();
    }

    /// Makes a refuse rule of the command a waiting request names: the
    /// daemon then declines the request with it. Allow rules are retired.
    pub(super) fn refuse_rule_from_request(&mut self, approval_id: String, command: RuleCommand) {
        let (Some(bot_id), true) = (self.selected_bot, self.live()) else {
            return;
        };
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if open.answering.insert(approval_id) {
            open.list.remeasure();
            self.connection.send(ClientMessage::AddApprovalRule {
                bot_id,
                rule: RuleDraft {
                    kind: RuleKind::Refuse,
                    program: command.program,
                    args: command.args,
                },
            });
        }
    }

    fn set_harness(&mut self, settings: HarnessSettings, cx: &mut Context<Self>) {
        let Some(bot_id) = self.panel.bot_id else {
            return;
        };
        self.page_action(
            vec![ClientMessage::SetHarnessSettings { bot_id, settings }],
            Awaited::Harness,
        );
        cx.notify();
    }

    fn toggle_origin(&mut self, origin: TurnOrigin, cx: &mut Context<Self>) {
        let Some(mut settings) = self.panel.data.harness else {
            return;
        };
        if let Some(switch) = switch_of(&mut settings.switches, origin) {
            *switch = !*switch;
            self.set_harness(settings, cx);
        }
    }

    fn toggle_reminder(&mut self, cx: &mut Context<Self>) {
        let Some(mut settings) = self.panel.data.harness else {
            return;
        };
        settings.verification_reminder = !settings.verification_reminder;
        self.set_harness(settings, cx);
    }

    /// Saves the daily limit the field holds, when it changed. An empty
    /// field takes the limit away.
    pub(super) fn save_limit(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = self.panel.data.harness else {
            return;
        };
        let typed = self.panel_limit.read(cx).text().trim().replace(',', "");
        let limit = if typed.is_empty() {
            None
        } else if let Ok(limit) = typed.parse::<u32>() {
            Some(limit)
        } else {
            self.panel.data.limit_error = Some("Type a whole number of turns, such as 20.".into());
            cx.notify();
            return;
        };
        self.panel.data.limit_error = None;
        if limit != settings.daily_turn_limit {
            self.set_harness(
                HarnessSettings {
                    daily_turn_limit: limit,
                    ..settings
                },
                cx,
            );
        }
        cx.notify();
    }

    /// A row of the panel that opens one of its pages.
    fn page_row(
        &self,
        page: PanelPage,
        glyph: Icon,
        (index, count): (usize, usize),
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = page.title();
        let id: &'static str = match page {
            PanelPage::Memory => "panel-page-memory",
            PanelPage::Skills => "panel-page-skills",
            PanelPage::Routines => "panel-page-routines",
            PanelPage::Rules => "panel-page-rules",
            PanelPage::Autonomy => "panel-page-autonomy",
            PanelPage::Usage => "panel-page-usage",
            PanelPage::Main | PanelPage::Skill(_) => "panel-page",
        };
        let (hover, focus) = (theme.control_hover, theme.border_focus);
        ends(
            div()
                .id(id)
                .debug_selector(move || id.into())
                .focusable()
                .tab_stop(true)
                .role(Role::Button)
                .aria_label(title.clone())
                .min_h(layout::PANEL_ROW)
                .px(space::S3)
                .flex()
                .items_center()
                .gap(space::S2)
                .border_1()
                .border_color(gpui::transparent_black())
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .focus_visible(move |style| style.border_color(focus))
                .on_click(cx.listener(move |this, _, _, cx| this.open_page(page.clone(), cx)))
                .child(ui::icon(glyph, icon_size::MD, theme.text_muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .child(ui::icon(
                    Icon::ChevronRight,
                    icon_size::SM,
                    theme.text_muted,
                )),
            index,
            count,
        )
        .into_any_element()
    }

    /// The groups of the bot's settings that open its pages.
    pub(super) fn render_page_links(&self, theme: &Theme, cx: &mut Context<Self>) -> (Div, Div) {
        let knowledge = group(
            "Knowledge",
            rows_card(
                vec![
                    self.page_row(PanelPage::Memory, Icon::Brain, (0, 2), theme, cx),
                    self.page_row(PanelPage::Skills, Icon::Wrench, (1, 2), theme, cx),
                ],
                theme,
            ),
            theme,
        );
        let autonomy = group(
            "Autonomy",
            rows_card(
                vec![
                    self.page_row(PanelPage::Rules, Icon::ShieldCheck, (0, 4), theme, cx),
                    self.page_row(PanelPage::Routines, Icon::Clock, (1, 4), theme, cx),
                    self.page_row(PanelPage::Autonomy, Icon::Sliders, (2, 4), theme, cx),
                    self.page_row(PanelPage::Usage, Icon::Gauge, (3, 4), theme, cx),
                ],
                theme,
            ),
            theme,
        );
        (knowledge, autonomy)
    }

    /// The Back button of a page, in the header of the panel.
    pub(super) fn render_page_back(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        ui::icon_button("panel-back", Icon::ArrowLeft, "Back", theme)
            .on_click(cx.listener(|this, _, _, cx| this.page_back(cx)))
            .into_any_element()
    }

    /// The body of the page on screen.
    pub(super) fn render_page(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let refusal = self
            .panel
            .data
            .refusal
            .as_ref()
            // On the autonomy page the field of the daily limit holds it.
            .filter(|refusal| {
                self.panel.page != PanelPage::Autonomy
                    || refusal.field.as_deref() != Some(LIMIT_FIELD)
            })
            .map(|refusal| {
                notice_box(
                    "page-refusal",
                    Icon::CircleAlert,
                    refusal.message.clone(),
                    theme.danger_text.into(),
                    theme.danger_soft.into(),
                )
                .id("page-refusal")
                .role(Role::Alert)
                .into_any_element()
            });
        let mut body: Vec<AnyElement> = refusal.into_iter().collect();
        match self.panel.page.clone() {
            PanelPage::Main => {}
            PanelPage::Memory => body.push(self.render_memory(theme, cx)),
            PanelPage::Skills => body.push(self.render_skills(theme, cx)),
            PanelPage::Skill(name) => body.extend(self.render_skill(&name, theme, cx)),
            PanelPage::Routines => body.extend(self.render_routines(theme, cx)),
            PanelPage::Rules => body.extend(self.render_rules(theme, window, cx)),
            PanelPage::Autonomy => body.extend(self.render_autonomy(theme, window, cx)),
            PanelPage::Usage => body.push(self.render_usage(theme)),
        }
        body
    }

    fn render_memory(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(entries) = self.panel.data.memory.as_ref() else {
            return loading("memory-loading", theme).into_any_element();
        };
        let proposals = &self.panel.data.proposals;
        if proposals.is_empty() {
            return self.render_entries(entries, theme, cx);
        }
        div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .child(group(
                "Waiting for you",
                self.render_proposals(proposals, entries, theme, cx),
                theme,
            ))
            .when(!entries.is_empty(), |page| {
                page.child(group(
                    "Remembered",
                    self.render_entries(entries, theme, cx),
                    theme,
                ))
            })
            .into_any_element()
    }

    /// The changes reviews proposed: each operation with the text it would
    /// change, who proposed it and when, and Accept and Decline.
    fn render_proposals(
        &self,
        proposals: &[MemoryProposal],
        entries: &[MemoryEntry],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let live = self.live();
        let kind = |kind: ButtonKind| if live { kind } else { ButtonKind::Disabled };
        let rows = proposals
            .iter()
            .enumerate()
            .map(|(index, proposal)| {
                let id = proposal.id;
                let lines = proposal_lines(&proposal.operations, entries)
                    .into_iter()
                    .map(|line| {
                        div()
                            .text_size(text::MD.size)
                            .line_height(text::MD.leading)
                            .child(SharedString::from(line))
                    });
                let proposed = Local
                    .timestamp_millis_opt(proposal.created_at_ms)
                    .single()
                    .map(|at| at.format("%b %-d").to_string())
                    .unwrap_or_default();
                div()
                    .debug_selector(move || format!("memory-proposal-{id}"))
                    .p(space::S3)
                    .flex()
                    .flex_col()
                    .gap(space::S1_5)
                    .children(lines)
                    .child(secondary(
                        format!("Proposed by a review · {proposed}"),
                        theme,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(space::S2)
                            .child(
                                ui::button(
                                    ("memory-accept", index),
                                    "Accept",
                                    kind(ButtonKind::Raised),
                                    theme,
                                )
                                .debug_selector(move || format!("memory-accept-{id}"))
                                .when(live, |button| {
                                    button.on_click(cx.listener(move |this, _, _, cx| {
                                        this.resolve_proposal(id, ProposalDecision::Accept, cx);
                                    }))
                                }),
                            )
                            .child(
                                ui::button(
                                    ("memory-decline", index),
                                    "Decline",
                                    kind(ButtonKind::Raised),
                                    theme,
                                )
                                .debug_selector(move || format!("memory-decline-{id}"))
                                .when(live, |button| {
                                    button.on_click(cx.listener(move |this, _, _, cx| {
                                        this.resolve_proposal(id, ProposalDecision::Decline, cx);
                                    }))
                                }),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        rows_card(rows, theme).into_any_element()
    }

    fn render_entries(
        &self,
        entries: &[MemoryEntry],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if entries.is_empty() {
            return empty_state(
                "memory-empty",
                Icon::Brain,
                "Nothing remembered yet",
                "What the bot learns, and what you ask it to keep, shows here.",
                theme,
            )
            .into_any_element();
        }
        let live = self.live();
        let rows = entries
            .iter()
            .map(|entry| {
                let id = entry.id;
                let (scope, scope_detail) = match entry.scope {
                    MemoryScope::Bot => ("This bot", "Only this bot reads it."),
                    MemoryScope::User => ("All bots", "Every bot reads it."),
                };
                let finding = entry.findings.first().map(|finding| {
                    pill(
                        format!("Left out of the prompt: {}", finding.category.label()),
                        theme.warning_text,
                        theme.warning_soft,
                    )
                    .debug_selector(move || format!("memory-finding-{id}"))
                });
                let added = Local
                    .timestamp_millis_opt(entry.created_at_ms)
                    .single()
                    .map(|at| at.format("%b %-d").to_string())
                    .unwrap_or_default();
                let source = entry.source_conversation_id.zip(entry.source_event_id).map(
                    |(conversation_id, event_id)| {
                        let (accent, focus) = (theme.accent_text, theme.border_focus);
                        div()
                            .id(("memory-source", usize::try_from(id).unwrap_or_default()))
                            .debug_selector(move || format!("memory-source-{id}"))
                            .focusable()
                            .tab_stop(true)
                            .role(Role::Link)
                            .aria_label("Open the conversation where it was learned")
                            .flex_none()
                            .rounded(radius::SM)
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .text_size(text::SM.size)
                            .line_height(text::SM.leading)
                            .text_color(accent)
                            .cursor_pointer()
                            .hover(|style| style.underline())
                            .focus_visible(move |style| style.border_color(focus))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_source(conversation_id, event_id, window, cx);
                            }))
                            .child("Open the conversation")
                    },
                );
                let retire = live.then(|| {
                    ui::small_icon_button(
                        ("memory-retire", usize::try_from(id).unwrap_or_default()),
                        Icon::Trash,
                        "Forget",
                        theme,
                    )
                    .debug_selector(move || format!("memory-retire-{id}"))
                    .on_click(cx.listener(move |this, _, _, cx| this.retire_memory(id, cx)))
                });
                div()
                    .debug_selector(move || format!("memory-entry-{id}"))
                    .p(space::S3)
                    .flex()
                    .flex_col()
                    .gap(space::S1_5)
                    .child(
                        div()
                            .text_size(text::MD.size)
                            .line_height(text::MD.leading)
                            .child(SharedString::from(entry.text.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(space::S1)
                            .child(
                                pill(scope, theme.text_secondary, theme.badge)
                                    .id(("memory-scope", usize::try_from(id).unwrap_or_default()))
                                    .debug_selector(move || format!("memory-scope-{id}"))
                                    .tooltip(ui::tooltip(scope_detail)),
                            )
                            .children(entry.core.then(|| {
                                pill("In every session", theme.text_secondary, theme.badge)
                            }))
                            .children(finding),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S2)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_wrap()
                                    .gap(space::S2)
                                    .child(secondary(
                                        format!("{} · {added}", memory_author(entry.author)),
                                        theme,
                                    ))
                                    .children(source),
                            )
                            .children(retire),
                    )
                    .into_any_element()
            })
            .collect();
        rows_card(rows, theme).into_any_element()
    }

    fn skill_pills(&self, skill: &SkillSummary, theme: &Theme) -> Div {
        let name = skill.name.clone();
        let (state, color, fill) = match skill.state {
            SkillState::Active => ("Active", theme.success_text, theme.success_soft),
            SkillState::Archived => ("Archived", theme.text_secondary, theme.badge),
        };
        div()
            .flex()
            .flex_wrap()
            .gap(space::S1)
            .child(pill(state, color, fill).debug_selector(move || format!("skill-state-{name}")))
            .children(skill.pinned.then(|| {
                let name = skill.name.clone();
                div()
                    .debug_selector(move || format!("skill-pinned-{name}"))
                    .flex()
                    .items_center()
                    .gap(space::S1)
                    .child(ui::icon(Icon::Pin, icon_size::XS, theme.text_muted))
                    .child(secondary("Pinned", theme))
            }))
            .children(
                skill
                    .stale
                    .then(|| pill("Unused", theme.warning_text, theme.warning_soft)),
            )
    }

    fn render_skills(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(skills) = self.panel.data.skills.as_ref() else {
            return loading("skills-loading", theme).into_any_element();
        };
        if skills.is_empty() {
            return empty_state(
                "skills-empty",
                Icon::Wrench,
                "No skill yet",
                "When the bot learns how to do a task, it writes a skill it can use again.",
                theme,
            )
            .into_any_element();
        }
        let count = skills.len();
        let (hover, focus) = (theme.control_hover, theme.border_focus);
        let rows = skills
            .iter()
            .enumerate()
            .map(|(index, skill)| {
                let name = skill.name.clone();
                let selector = format!("skill-{name}");
                ends(
                    div()
                        .id(("skill", index))
                        .debug_selector(move || selector.clone())
                        .focusable()
                        .tab_stop(true)
                        .role(Role::Button)
                        .aria_label(SharedString::from(format!("{name}: {}", skill.description)))
                        .p(space::S3)
                        .flex()
                        .items_center()
                        .gap(space::S2)
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .focus_visible(move |style| style.border_color(focus))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.panel.data.history = None;
                            this.open_page(PanelPage::Skill(name.clone()), cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(space::S1)
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(crate::truncated::truncated(skill.name.clone())),
                                )
                                .child(secondary(skill.description.clone(), theme).line_clamp(2))
                                .child(self.skill_pills(skill, theme)),
                        )
                        .child(ui::icon(
                            Icon::ChevronRight,
                            icon_size::SM,
                            theme.text_muted,
                        )),
                    index,
                    count,
                )
                .into_any_element()
            })
            .collect();
        rows_card(rows, theme).into_any_element()
    }

    fn render_skill(&self, name: &str, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let skill = self
            .panel
            .data
            .skills
            .as_ref()
            .and_then(|skills| skills.iter().find(|skill| skill.name == name));
        let Some(skill) = skill else {
            return vec![loading("skill-loading", theme).into_any_element()];
        };
        let live = self.live();
        let button = |id: &'static str, label: &'static str| {
            ui::button(
                id,
                label,
                if live {
                    ButtonKind::Raised
                } else {
                    ButtonKind::Disabled
                },
                theme,
            )
        };
        let (pin, pin_change) = if skill.pinned {
            ("Unpin", SkillStateChange::Unpin)
        } else {
            ("Pin", SkillStateChange::Pin)
        };
        let (archive, archive_change) = match skill.state {
            SkillState::Active => ("Archive", SkillStateChange::Archive),
            SkillState::Archived => ("Restore", SkillStateChange::Restore),
        };
        let (pin_name, archive_name) = (skill.name.clone(), skill.name.clone());
        let summary = div()
            .flex()
            .flex_col()
            .gap(space::S2)
            .child(
                div()
                    .text_size(text::XL.size)
                    .line_height(text::XL.leading)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(skill.name.clone())),
            )
            .child(
                div()
                    .text_size(text::MD.size)
                    .line_height(text::MD.leading)
                    .text_color(theme.text_secondary)
                    .child(SharedString::from(skill.description.clone())),
            )
            .child(self.skill_pills(skill, theme))
            .child(
                div()
                    .flex()
                    .gap(space::S2)
                    .child(button("skill-pin", pin).when(live, |button| {
                        button.on_click(cx.listener(move |this, _, _, cx| {
                            this.set_skill_state(pin_name.clone(), pin_change, cx);
                        }))
                    }))
                    .child(button("skill-archive", archive).when(live, |button| {
                        button.on_click(cx.listener(move |this, _, _, cx| {
                            this.set_skill_state(archive_name.clone(), archive_change, cx);
                        }))
                    })),
            );
        let history = self
            .panel
            .data
            .history
            .as_ref()
            .filter(|(of, _)| of == name)
            .map(|(_, versions)| versions);
        let versions = match history {
            None => loading("skill-versions-loading", theme).into_any_element(),
            Some(versions) => {
                let local = Local::now();
                // A version with the content of the active one has nothing to
                // roll back to.
                let active_hash = versions
                    .iter()
                    .find(|version| version.active)
                    .map(|version| version.hash.as_str());
                let rows = versions
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, version)| {
                        let short: String = version.hash.chars().take(8).collect();
                        let trailing = if version.active {
                            pill("Active", theme.success_text, theme.success_soft)
                                .debug_selector(move || format!("skill-active-{index}"))
                                .into_any_element()
                        } else if active_hash == Some(version.hash.as_str()) {
                            div().into_any_element()
                        } else {
                            let (skill, hash) = (name.to_owned(), version.hash.clone());
                            ui::button(
                                ("skill-rollback", index),
                                "Roll back",
                                if live {
                                    ButtonKind::Raised
                                } else {
                                    ButtonKind::Disabled
                                },
                                theme,
                            )
                            .debug_selector(move || format!("skill-rollback-{index}"))
                            .when(live, |button| {
                                button.on_click(cx.listener(move |this, _, _, cx| {
                                    this.roll_back_skill(skill.clone(), hash.clone(), cx);
                                }))
                            })
                            .into_any_element()
                        };
                        div()
                            .debug_selector(move || format!("skill-version-{index}"))
                            .min_h(layout::PANEL_ROW)
                            .px(space::S3)
                            .py(space::S2)
                            .flex()
                            .items_center()
                            .gap(space::S2)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().font_weight(FontWeight::MEDIUM).child(format!(
                                        "{} {}",
                                        skill_change_label(version.kind),
                                        skill_author(version.author)
                                    )))
                                    .child(
                                        div()
                                            .flex()
                                            .gap(space::S2)
                                            .child(secondary(
                                                moment(version.created_at_ms, &local),
                                                theme,
                                            ))
                                            .child(secondary(short, theme).font(font::mono())),
                                    ),
                            )
                            .child(trailing)
                            .into_any_element()
                    })
                    .collect();
                rows_card(rows, theme).into_any_element()
            }
        };
        vec![
            summary.into_any_element(),
            group("Versions", versions, theme).into_any_element(),
        ]
    }

    fn render_routines(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut body = Vec::new();
        if self.daemon_info.as_ref().is_some_and(|info| info.paused) {
            let live = self.live();
            body.push(
                div()
                    .id("routines-paused")
                    .debug_selector(|| "routines-paused".into())
                    .role(Role::Status)
                    .p(space::S3)
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .rounded(radius::MD)
                    .bg(theme.warning_soft)
                    .text_size(text::SM.size)
                    .line_height(text::SM.leading)
                    .text_color(theme.warning_text)
                    .child(
                        div()
                            .flex()
                            .gap(space::S2)
                            .child(ui::icon(Icon::Pause, icon_size::SM, theme.warning_text))
                            .child(
                                div().flex_1().min_w_0().child(
                                    "Crow Bot is paused: no routine runs until you resume it.",
                                ),
                            ),
                    )
                    .child(
                        div().flex().child(
                            ui::button(
                                "routines-resume",
                                "Resume",
                                if live {
                                    ButtonKind::Raised
                                } else {
                                    ButtonKind::Disabled
                                },
                                theme,
                            )
                            .when(live, |button| {
                                button
                                    .on_click(cx.listener(|this, _, _, cx| this.resume_daemon(cx)))
                            }),
                        ),
                    )
                    .into_any_element(),
            );
        }
        let Some(routines) = self.panel.data.routines.as_ref() else {
            body.push(loading("routines-loading", theme).into_any_element());
            return body;
        };
        if routines.is_empty() {
            body.push(
                empty_state(
                    "routines-empty",
                    Icon::Clock,
                    "No routine",
                    "Ask the bot to do something on a schedule, such as each morning: it proposes a routine for you to allow.",
                    theme,
                )
                .into_any_element(),
            );
            return body;
        }
        let now = Local::now();
        for routine in routines {
            body.push(self.render_routine(routine, &now, theme, cx));
        }
        body
    }

    fn render_routine(
        &self,
        routine: &Routine,
        now: &DateTime<Local>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = routine.id;
        let index = usize::try_from(id).unwrap_or_default();
        let live = self.live();
        let (state, color, fill) = match routine.state {
            RoutineState::Active => ("Active", theme.success_text, theme.success_soft),
            RoutineState::Paused => ("Paused", theme.text_secondary, theme.badge),
            RoutineState::Finished => ("Finished", theme.text_secondary, theme.badge),
            RoutineState::Missed => ("Missed", theme.warning_text, theme.warning_soft),
        };
        let next = match (routine.state, routine.next_ms) {
            (RoutineState::Active, Some(next)) => format!("Next run: {}", moment(next, now)),
            (RoutineState::Paused, Some(next)) => {
                format!("Next run if resumed now: {}", moment(next, now))
            }
            _ => "No next run".to_owned(),
        };
        let kind = |kind: ButtonKind| if live { kind } else { ButtonKind::Disabled };
        let toggle = match routine.state {
            RoutineState::Active => Some(("Pause", RoutineStateChange::Pause)),
            RoutineState::Paused => Some(("Resume", RoutineStateChange::Resume)),
            RoutineState::Finished | RoutineState::Missed => None,
        };
        let waiting = routine.waiting.then(|| {
            let conversation = routine.conversation_id;
            div()
                .debug_selector(move || format!("routine-waiting-{id}"))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(space::S2)
                .child(pill(
                    "Waiting for your approval",
                    theme.warning_text,
                    theme.warning_soft,
                ))
                .child(
                    ui::button(
                        ("routine-open", index),
                        "Open the conversation",
                        ButtonKind::Raised,
                        theme,
                    )
                    .debug_selector(move || format!("routine-open-{id}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_routine_conversation(conversation, window, cx);
                    })),
                )
        });
        forms::card(theme)
            .debug_selector(move || format!("routine-{id}"))
            .p(space::S3)
            .gap(space::S2)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S2)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(text::TITLE.size)
                            .line_height(text::TITLE.leading)
                            .font_weight(FontWeight::MEDIUM)
                            .child(crate::truncated::truncated(routine.name.clone())),
                    )
                    .child(
                        pill(state, color, fill)
                            .debug_selector(move || format!("routine-state-{id}")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S0_5)
                    .child(
                        secondary(schedule_text(&routine.schedule, now), theme)
                            .debug_selector(move || format!("routine-schedule-{id}")),
                    )
                    .child(
                        secondary(next, theme).debug_selector(move || format!("routine-next-{id}")),
                    )
                    .child(
                        secondary(last_run_text(routine.last_run.as_ref(), now), theme)
                            .debug_selector(move || format!("routine-last-{id}")),
                    ),
            )
            .children(waiting)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(space::S2)
                    .children(toggle.map(|(label, change)| {
                        ui::button(
                            ("routine-toggle", index),
                            label,
                            kind(ButtonKind::Raised),
                            theme,
                        )
                        .debug_selector(move || format!("routine-toggle-{id}"))
                        .when(live, |button| {
                            button.on_click(cx.listener(move |this, _, _, cx| {
                                this.set_routine_state(id, change, cx);
                            }))
                        })
                    }))
                    .child(
                        ui::button(
                            ("routine-run", index),
                            "Run now",
                            kind(ButtonKind::Raised),
                            theme,
                        )
                        .debug_selector(move || format!("routine-run-{id}"))
                        .when(live, |button| {
                            button.on_click(
                                cx.listener(move |this, _, _, cx| this.run_routine_now(id, cx)),
                            )
                        }),
                    )
                    .child(
                        ui::button(
                            ("routine-delete", index),
                            "Delete",
                            kind(ButtonKind::Danger),
                            theme,
                        )
                        .debug_selector(move || format!("routine-delete-{id}"))
                        .when(live, |button| {
                            button.on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_delete_routine(id, window, cx);
                            }))
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_rules(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(rules) = self.panel.data.rules.as_ref() else {
            return vec![loading("rules-loading", theme).into_any_element()];
        };
        let live = self.live();
        let built_in = self
            .panel
            .data
            .built_in
            .iter()
            .enumerate()
            .map(|(index, line)| {
                div()
                    .debug_selector(move || format!("rules-built-in-{index}"))
                    .px(space::S3)
                    .py(space::S2)
                    .flex()
                    .gap(space::S2)
                    .child(
                        div()
                            .flex_none()
                            .h(text::SM.leading)
                            .flex()
                            .items_center()
                            .child(ui::icon(Icon::Lock, icon_size::SM, theme.text_muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(text::SM.size)
                            .line_height(text::SM.leading)
                            .text_color(theme.text_secondary)
                            .child(SharedString::from(line.clone())),
                    )
                    .into_any_element()
            })
            .collect();
        let row = |rule: &ApprovalRule, cx: &mut Context<Self>| {
            let id = rule.id;
            // A retired rule is an allow rule kept as its owner's data: the
            // daemon reads it no more (TD8).
            let (kind, color, fill) = match (rule.retired, rule.kind) {
                (true, _) | (false, RuleKind::Allow) => {
                    ("Allow", theme.text_secondary, theme.badge)
                }
                (false, RuleKind::Refuse) => ("Refuse", theme.danger_text, theme.danger_soft),
            };
            div()
                .debug_selector(move || format!("rule-{id}"))
                .min_h(layout::PANEL_ROW)
                .px(space::S3)
                .py(space::S2)
                .flex()
                .items_center()
                .gap(space::S2)
                .child(pill(kind, color, fill))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font(font::mono())
                        .text_size(text::SM.size)
                        .line_height(text::SM.leading)
                        .when(rule.retired, |text| text.text_color(theme.text_muted))
                        .child(SharedString::from(command_text(&rule.program, &rule.args))),
                )
                .children(live.then(|| {
                    ui::small_icon_button(
                        ("rule-delete", usize::try_from(id).unwrap_or_default()),
                        Icon::Trash,
                        "Delete the rule",
                        theme,
                    )
                    .debug_selector(move || format!("rule-delete-{id}"))
                    .on_click(cx.listener(move |this, _, _, cx| this.delete_rule(id, cx)))
                }))
                .into_any_element()
        };
        let (retired, active): (Vec<&ApprovalRule>, Vec<&ApprovalRule>) =
            rules.iter().partition(|rule| rule.retired);
        let own = if active.is_empty() {
            empty_state(
                "rules-empty",
                Icon::ShieldCheck,
                "No rule of its own",
                "Choose to always refuse a command when the bot asks, or add one below.",
                theme,
            )
            .into_any_element()
        } else {
            let rows = active.into_iter().map(|rule| row(rule, cx)).collect();
            rows_card(rows, theme).into_any_element()
        };
        let retired = (!retired.is_empty()).then(|| {
            let rows = retired.into_iter().map(|rule| row(rule, cx)).collect();
            group(
                "Allow rules, no longer applied",
                rows_card(rows, theme).debug_selector(|| "rules-retired".into()),
                theme,
            )
            .child(secondary(
                "Allow rules no longer exist: put the bot on Full access and add a refuse rule for what it must never run. Delete these when you no longer need them.",
                theme,
            ))
            .into_any_element()
        });
        let kind = |kind: ButtonKind| if live { kind } else { ButtonKind::Disabled };
        let add = div()
            .flex()
            .flex_col()
            .gap(space::S2)
            .child(self.input_box("rule-command", &self.panel_rule, false, theme, window, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(space::S2)
                    .child(
                        ui::button("rule-add-refuse", "Always refuse", kind(ButtonKind::Raised), theme)
                            .when(live, |button| {
                                button.on_click(cx.listener(|this, _, _, cx| {
                                    this.add_typed_rule(cx);
                                }))
                            }),
                    ),
            )
            .child(secondary(
                "A refuse rule declines the command at once, on every level, whatever folder it runs in.",
                theme,
            ));
        let mut page = vec![
            group("Built in", rows_card(built_in, theme), theme)
                .child(secondary(
                    "Crow Bot refuses these for every bot, on every level. They cannot be changed.",
                    theme,
                ))
                .into_any_element(),
            group("Rules of this bot", own, theme).into_any_element(),
        ];
        page.extend(retired);
        page.push(group("Add a rule", add, theme).into_any_element());
        page
    }

    /// A row with a switch at its trailing edge, which `toggle` flips.
    fn switch_row(
        &self,
        id: String,
        (title, detail): (&'static str, &'static str),
        on: bool,
        toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let live = self.live();
        let toggle = switch(id, title, on, theme).map(|switch| {
            if live {
                switch.on_click(cx.listener(move |this, _, _, cx| toggle(this, cx)))
            } else {
                switch.opacity(crate::theme::opacity::DISABLED)
            }
        });
        div()
            .min_h(layout::PANEL_ROW)
            .px(space::S3)
            .py(space::S2)
            .flex()
            .items_center()
            .gap(space::S3)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(secondary(detail, theme)),
            )
            .child(toggle)
    }

    fn render_autonomy(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(settings) = self.panel.data.harness else {
            return vec![loading("autonomy-loading", theme).into_any_element()];
        };
        let refused_limit = self
            .panel
            .data
            .refusal
            .as_ref()
            .filter(|refusal| refusal.field.as_deref() == Some(LIMIT_FIELD))
            .map(|refusal| refusal.message.clone());
        let limit_error = self.panel.data.limit_error.clone().or(refused_limit);
        let limit = div()
            .flex()
            .flex_col()
            .gap(space::S1_5)
            .child(
                forms::card(theme).child(
                    div()
                        .min_h(layout::PANEL_ROW)
                        .px(space::S3)
                        .py(space::S2)
                        .flex()
                        .items_center()
                        .gap(space::S3)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().font_weight(FontWeight::MEDIUM).child("Turns a day"))
                                .child(secondary(LIMIT_HELP, theme)),
                        )
                        .child(div().flex_none().w(layout::PANEL_NUMBER_FIELD).child(
                            self.input_box(
                                "autonomy-limit",
                                &self.panel_limit,
                                limit_error.is_some(),
                                theme,
                                window,
                                cx,
                            ),
                        )),
                ),
            )
            .children(limit_error.map(|message| {
                forms::note("autonomy-limit-error", message, theme.danger_text)
                    .id("autonomy-limit-error")
                    .role(Role::Alert)
            }));
        let mut switches = settings.switches;
        let rows: Vec<AnyElement> = SWITCHED
            .into_iter()
            .map(|origin| {
                let on = switch_of(&mut switches, origin).is_some_and(|on| *on);
                let id = format!("switch-{}", origin_key(origin));
                self.switch_row(
                    id,
                    switch_text(origin),
                    on,
                    move |this, cx| this.toggle_origin(origin, cx),
                    theme,
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let reminder = self
            .switch_row(
                "switch-reminder".to_owned(),
                (
                    "Verification reminder",
                    "After a turn edits files and runs nothing, asks the bot once to check its work.",
                ),
                settings.verification_reminder,
                |this, cx| this.toggle_reminder(cx),
                theme,
                cx,
            )
            .into_any_element();
        vec![
            group("Daily limit", limit, theme).into_any_element(),
            group("Crow Bot may start", rows_card(rows, theme), theme)
                .child(secondary(SWITCHES_NOTE, theme))
                .into_any_element(),
            group("Goals", rows_card(vec![reminder], theme), theme).into_any_element(),
        ]
    }

    fn render_usage(&self, theme: &Theme) -> AnyElement {
        let Some(usage) = self.panel.data.usage.as_ref() else {
            return loading("usage-loading", theme).into_any_element();
        };
        let origins: Vec<&OriginConsumption> = usage
            .origins
            .iter()
            .filter(|origin| origin.turns > 0 || origin.refused > 0)
            .collect();
        let day = SharedString::from(format!(
            "Counted for {}, in this computer's time zone.",
            usage.day
        ));
        if origins.is_empty() {
            return group(
                "By origin",
                empty_state(
                    "usage-empty",
                    Icon::Gauge,
                    "No turn today",
                    "The turns of this bot show here, with what their agents reported.",
                    theme,
                ),
                theme,
            )
            .into_any_element();
        }
        let rows = origins
            .into_iter()
            .map(|origin| {
                let key = origin_key(origin.origin);
                let mut count = turns(origin.turns);
                if origin.refused > 0 {
                    count.push_str(&format!(", {} not started", origin.refused));
                }
                let detail = (origin.turns > 0).then(|| usage_detail(origin));
                div()
                    .debug_selector(move || format!("usage-{key}"))
                    .min_h(layout::PANEL_ROW)
                    .px(space::S3)
                    .py(space::S2)
                    .flex()
                    .flex_col()
                    .gap(space::S0_5)
                    .child(
                        div()
                            .flex()
                            .gap(space::S2)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(usage_label(origin.origin)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme.text_secondary)
                                    .child(count),
                            ),
                    )
                    .children(detail.map(|detail| {
                        secondary(detail, theme)
                            .debug_selector(move || format!("usage-{key}-tokens"))
                    }))
                    .into_any_element()
            })
            .collect();
        group("By origin", rows_card(rows, theme), theme)
            .child(secondary(day, theme).debug_selector(|| "usage-day".into()))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    const HOUR: i64 = 3_600_000;

    fn paris() -> DateTime<FixedOffset> {
        // Sunday, November 29, 2026, 10:00 in UTC+1.
        FixedOffset::east_opt(3_600)
            .unwrap()
            .with_ymd_and_hms(2026, 11, 29, 10, 0, 0)
            .unwrap()
    }

    #[test]
    fn an_instant_names_its_day_on_the_wall_clock_of_the_user() {
        let now = paris();
        let at = now.timestamp_millis();
        assert_eq!(moment(at, &now), "Today, 10:00 AM");
        assert_eq!(moment(at + 24 * HOUR, &now), "Tomorrow, 10:00 AM");
        assert_eq!(moment(at - 24 * HOUR, &now), "Yesterday, 10:00 AM");
        assert_eq!(moment(at + 3 * 24 * HOUR, &now), "Wed, Dec 2, 10:00 AM");
        assert_eq!(moment(at + 40 * 24 * HOUR, &now), "Jan 8, 2027, 10:00 AM");
        // 23:30 in UTC is already tomorrow in Paris.
        let late = FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(2026, 11, 29, 23, 30, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(moment(late, &now), "Tomorrow, 12:30 AM");
    }

    #[test]
    fn a_schedule_reads_as_its_kind_and_its_fields() {
        let now = paris();
        assert_eq!(
            schedule_text(&Schedule::Every { seconds: 7_200 }, &now),
            "Every 2 hours"
        );
        assert_eq!(
            schedule_text(&Schedule::Every { seconds: 86_400 }, &now),
            "Every day"
        );
        assert_eq!(period(90), "Every 90 seconds");
        assert_eq!(period(60), "Every minute");
        assert_eq!(
            schedule_text(
                &Schedule::Cron {
                    expression: "0 9 * * 1-5".to_owned(),
                    zone: "Europe/Paris".to_owned(),
                },
                &now
            ),
            "Cron 0 9 * * 1-5, in Europe/Paris"
        );
        assert_eq!(
            schedule_text(
                &Schedule::Once {
                    at_ms: now.timestamp_millis() + HOUR
                },
                &now
            ),
            "Once, Today, 11:00 AM"
        );
    }

    #[test]
    fn a_last_run_says_how_it_ended_and_when() {
        let now = paris();
        let at = now.timestamp_millis();
        let run = |outcome, ended_at_ms, detail: Option<&str>| RoutineRun {
            id: 1,
            due_ms: at,
            at_ms: at,
            outcome,
            refusal: None,
            detail: detail.map(str::to_owned),
            silent: false,
            attempt: 0,
            ended_at_ms,
        };
        assert_eq!(last_run_text(None, &now), "Not run yet");
        assert_eq!(
            last_run_text(
                Some(&run(RunOutcome::Completed, Some(at + HOUR), None)),
                &now
            ),
            "Last run: Completed, Today, 11:00 AM"
        );
        assert_eq!(
            last_run_text(Some(&run(RunOutcome::Running, None, None)), &now),
            "Last run: Running since Today, 10:00 AM"
        );
        assert_eq!(
            last_run_text(
                Some(&run(
                    RunOutcome::ScriptFailed,
                    Some(at),
                    Some("exit status 2")
                )),
                &now
            ),
            "Last run: Guard script failed, Today, 10:00 AM: exit status 2"
        );
    }

    #[test]
    fn usage_says_the_tokens_are_unknown_when_no_agent_reported_them() {
        let usage = |turns, turns_with_tokens, total_tokens, costs| OriginConsumption {
            origin: TurnOrigin::User,
            turns,
            refused: 0,
            turns_with_tokens,
            input_tokens: 0,
            output_tokens: 0,
            total_tokens,
            costs,
        };
        assert_eq!(usage_detail(&usage(3, 0, 0, Vec::new())), "Tokens unknown");
        assert_eq!(
            usage_detail(&usage(
                3,
                3,
                12_345,
                vec![Cost {
                    amount: 0.12,
                    currency: "USD".to_owned()
                }]
            )),
            "12,345 tokens · $0.12"
        );
        assert_eq!(
            usage_detail(&usage(3, 2, 900, Vec::new())),
            "900 tokens from 2 of 3 turns"
        );
        assert_eq!(turns(1), "1 turn");
        assert_eq!(turns(1_200), "1,200 turns");
    }

    #[test]
    fn a_typed_command_splits_into_its_program_and_arguments() {
        assert_eq!(
            rule_words("  git   push --force "),
            Some((
                "git".to_owned(),
                vec!["push".to_owned(), "--force".to_owned()]
            ))
        );
        assert_eq!(rule_words("   "), None);
        assert_eq!(command_text("cargo", &["test".to_owned()]), "cargo test");
    }
}
