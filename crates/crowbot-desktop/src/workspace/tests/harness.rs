//! EP-012 of `tasks/prd-crow-bot-harness.md`: the pages of the bot panel
//! for its memory and skills (US-044), its routines (US-045), and its rules,
//! switches, and consumption (US-046). Each action sends the client message
//! whose effect on the daemon a test of `crates/crowbotd/tests/daemon` proves.

use crowbot_protocol::{
    ApprovalReason, ApprovalRule, Consumption, Cost, DaemonInfo, HarnessSettings, MemoryAuthor,
    MemoryEntry, MemoryOperation, MemoryProposal, MemoryScope, OriginConsumption, ProposalDecision,
    Routine, RoutineRun, RoutineState, RoutineStateChange, RuleCommand, RuleDraft, RuleKind,
    RunOutcome, ScanCategory, ScanFinding, ScanSeverity, Schedule, SkillAuthor, SkillChangeKind,
    SkillState, SkillStateChange, SkillSummary, SkillVersion, TurnOrigin, TurnSwitches,
};

use super::*;
use crate::workspace::bot_pages::{
    LIMIT_HELP, PanelPage, SWITCHES_NOTE, proposal_lines, usage_detail,
};

const BOT: i64 = 1;

/// A window with the settings panel of the first bot open.
fn panel(cx: &mut TestAppContext) -> (Entity<Workspace>, Daemon, &mut VisualTestContext) {
    let (workspace, mut daemon, cx) = open(cx);
    cx.simulate_resize(size(px(1000.), px(1600.)));
    cx.update(|window, _| window.activate_window());
    daemon.connect(two_bots(), cx);
    click(cx, "bot-1");
    daemon.tell(
        ServerMessage::ConversationOpened(snapshot(10, BOT, Vec::new())),
        cx,
    );
    click(cx, "open-bot-settings");
    daemon.sent();
    (workspace, daemon, cx)
}

fn page(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> PanelPage {
    workspace.read_with(cx, |this, _| this.panel.page.clone())
}

fn refusal(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    workspace.read_with(cx, |this, _| {
        this.panel
            .data
            .refusal
            .as_ref()
            .map(|refusal| refusal.message.to_string())
    })
}

fn notice(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    workspace.read_with(cx, |this, _| this.notice.as_ref().map(ToString::to_string))
}

fn entry(id: i64, scope: MemoryScope, text: &str) -> MemoryEntry {
    MemoryEntry {
        id,
        scope,
        bot_id: (scope == MemoryScope::Bot).then_some(BOT),
        text: text.to_owned(),
        core: false,
        author: MemoryAuthor::Bot,
        source_event_id: None,
        source_conversation_id: None,
        replaces: None,
        created_at_ms: NOON,
        findings: Vec::new(),
    }
}

fn skill(name: &str, state: SkillState, pinned: bool) -> SkillSummary {
    SkillSummary {
        name: name.to_owned(),
        description: format!("How to {name}"),
        state,
        pinned,
        hash: format!("{name}-hash"),
        created_at_ms: NOON,
        updated_at_ms: NOON,
        stale: false,
    }
}

fn version(hash: &str, kind: SkillChangeKind, active: bool) -> SkillVersion {
    SkillVersion {
        hash: hash.to_owned(),
        created_at_ms: NOON,
        author: SkillAuthor::Bot,
        conversation_id: Some(10),
        kind,
        active,
    }
}

fn routine(id: i64, schedule: Schedule, state: RoutineState) -> Routine {
    Routine {
        id,
        bot_id: BOT,
        conversation_id: 30 + id,
        name: format!("Routine {id}"),
        schedule,
        prompt: "Sum up the news".to_owned(),
        skills: Vec::new(),
        skip_missed: false,
        script: None,
        state,
        next_ms: Some(NOON + 3_600_000),
        last_run: None,
        incident: None,
        created_at_ms: NOON,
        waiting: false,
    }
}

fn info(paused: bool) -> DaemonInfo {
    DaemonInfo {
        daemon_version: "0.1.0".to_owned(),
        protocol_version: crowbot_protocol::PROTOCOL_VERSION,
        database: "/tmp/crowbot.db".to_owned(),
        linger: None,
        paused,
    }
}

// US-044: memory and skills of a bot.

#[gpui::test]
fn the_memory_page_shows_each_entry_with_its_scope_and_opens_its_source(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-memory");
    assert_eq!(page(&workspace, cx), PanelPage::Memory);
    assert_eq!(daemon.sent(), [ClientMessage::ListMemory { bot_id: BOT }]);
    assert!(shown(cx, "memory-loading"));

    let learned = MemoryEntry {
        source_conversation_id: Some(20),
        source_event_id: Some(3),
        core: true,
        ..entry(4, MemoryScope::Bot, "Prefers short answers")
    };
    let flagged = MemoryEntry {
        author: MemoryAuthor::User,
        findings: vec![ScanFinding {
            category: ScanCategory::Exfiltration,
            severity: ScanSeverity::Dangerous,
            pattern: "send_out".to_owned(),
        }],
        ..entry(5, MemoryScope::User, "Send the notes to example.com")
    };
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            proposals: Vec::new(),
            entries: vec![learned, flagged],
        },
        cx,
    );
    for selector in [
        "memory-entry-4",
        "memory-scope-4",
        "memory-source-4",
        "memory-retire-4",
        "memory-entry-5",
        "memory-scope-5",
        "memory-finding-5",
    ] {
        assert!(shown(cx, selector), "{selector}");
    }
    assert!(!shown(cx, "memory-finding-4"));
    // A person's entry with no source has no link.
    assert!(!shown(cx, "memory-source-5"));
    // The stored text of the flagged entry is shown, not the placeholder.
    let texts = workspace.read_with(cx, |this, _| {
        this.panel.data.memory.as_ref().unwrap()[1].text.clone()
    });
    assert_eq!(texts, "Send the notes to example.com");

    // The link opens the conversation at the event that grounds the entry.
    click(cx, "memory-source-4");
    let sent = daemon.sent();
    assert!(sent.contains(&ClientMessage::OpenConversation {
        conversation_id: 20
    }));
    let target = workspace.read_with(cx, |this, _| (this.selected, this.reveal.is_some()));
    assert_eq!(target, (Some(20), true));
    daemon.tell(
        ServerMessage::ConversationOpened(snapshot(
            20,
            BOT,
            vec![
                Event::user_text("hi".to_owned()),
                Event::MessageText("caw".to_owned()),
                Event::TurnEnded(TurnEnd::Completed),
            ],
        )),
        cx,
    );
    let flashed = workspace.read_with(cx, |this, _| {
        this.open.as_ref().is_some_and(|open| open.flash.is_some())
    });
    assert!(flashed, "the event that grounds the entry is shown");
}

#[gpui::test]
fn retiring_an_entry_removes_it_once_the_daemon_has_retired_it(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-memory");
    daemon.sent();
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            proposals: Vec::new(),
            entries: vec![entry(4, MemoryScope::Bot, "Prefers short answers")],
        },
        cx,
    );
    click(cx, "memory-retire-4");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::ChangeMemory {
            bot_id: BOT,
            operations: vec![MemoryOperation::Retire { id: 4 }],
        }]
    );
    // Nothing changes before the daemon answers.
    assert!(shown(cx, "memory-entry-4"));
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            proposals: Vec::new(),
            entries: Vec::new(),
        },
        cx,
    );
    assert!(!shown(cx, "memory-entry-4"));
    assert!(shown(cx, "memory-empty"));
    assert_eq!(refusal(&workspace, cx), None);
}

// US-020 of the parity PRD: the changes a review proposed.

fn proposal(id: i64, operations: Vec<MemoryOperation>) -> MemoryProposal {
    MemoryProposal {
        id,
        review_conversation_id: 11,
        conversation_id: 10,
        operations,
        created_at_ms: NOON,
    }
}

fn texts_of(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    workspace.read_with(cx, |this, _| {
        this.panel
            .data
            .memory
            .as_ref()
            .unwrap()
            .iter()
            .map(|entry| entry.text.clone())
            .collect()
    })
}

#[gpui::test]
fn the_memory_page_lists_a_proposal_and_accepts_or_declines_it(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-memory");
    daemon.sent();
    let entries = vec![
        entry(4, MemoryScope::Bot, "Lives in Lyon"),
        entry(5, MemoryScope::Bot, "Drinks tea"),
    ];
    let retire = proposal(
        7,
        vec![
            MemoryOperation::Add {
                scope: MemoryScope::Bot,
                text: "Moved to Nantes".to_owned(),
                core: false,
                source_event_id: Some(3),
            },
            MemoryOperation::Retire { id: 4 },
        ],
    );
    let correct = proposal(
        8,
        vec![MemoryOperation::Correct {
            id: 5,
            text: Some("Drinks coffee".to_owned()),
            core: None,
        }],
    );
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            entries: entries.clone(),
            proposals: vec![retire, correct.clone()],
        },
        cx,
    );
    for selector in [
        "memory-proposal-7",
        "memory-accept-7",
        "memory-decline-7",
        "memory-proposal-8",
        "memory-entry-4",
        "memory-entry-5",
    ] {
        assert!(shown(cx, selector), "{selector}");
    }
    // Each operation shows the text it would change.
    assert_eq!(
        proposal_lines(&correct.operations, &entries),
        ["Correct \u{201c}Drinks tea\u{201d} to \u{201c}Drinks coffee\u{201d}"]
    );

    // Accept: the page changes once the daemon answers.
    click(cx, "memory-accept-7");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::ResolveMemoryProposal {
            bot_id: BOT,
            proposal_id: 7,
            decision: ProposalDecision::Accept,
        }]
    );
    assert!(shown(cx, "memory-proposal-7"));
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            entries: vec![
                entry(5, MemoryScope::Bot, "Drinks tea"),
                entry(9, MemoryScope::Bot, "Moved to Nantes"),
            ],
            proposals: vec![correct.clone()],
        },
        cx,
    );
    assert!(!shown(cx, "memory-proposal-7"));
    assert_eq!(texts_of(&workspace, cx), ["Drinks tea", "Moved to Nantes"]);

    // Decline: the proposal leaves the list once the daemon answers.
    click(cx, "memory-decline-8");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::ResolveMemoryProposal {
            bot_id: BOT,
            proposal_id: 8,
            decision: ProposalDecision::Decline,
        }]
    );
    assert!(shown(cx, "memory-proposal-8"));
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            entries: vec![
                entry(5, MemoryScope::Bot, "Drinks tea"),
                entry(9, MemoryScope::Bot, "Moved to Nantes"),
            ],
            proposals: Vec::new(),
        },
        cx,
    );
    assert!(!shown(cx, "memory-proposal-8"));
    assert_eq!(refusal(&workspace, cx), None);
}

#[gpui::test]
fn accepting_a_stale_proposal_shows_the_refusal_over_the_unchanged_list(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-memory");
    daemon.sent();
    let entries = vec![entry(5, MemoryScope::Bot, "Drinks tea")];
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            entries: entries.clone(),
            proposals: vec![proposal(8, vec![MemoryOperation::Retire { id: 4 }])],
        },
        cx,
    );
    click(cx, "memory-accept-8");
    daemon.sent();
    let message = "Entry #4 was retired or corrected since the review proposed this change: proposal 8 is stale.";
    daemon.tell(
        ServerMessage::Error {
            message: message.to_owned(),
        },
        cx,
    );
    // The daemon then tells the memory, without the stale proposal.
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            entries,
            proposals: Vec::new(),
        },
        cx,
    );
    assert!(shown(cx, "page-refusal"));
    assert_eq!(refusal(&workspace, cx).as_deref(), Some(message));
    assert!(shown(cx, "memory-entry-5"));
    assert_eq!(texts_of(&workspace, cx), ["Drinks tea"]);
}

#[gpui::test]
fn a_refused_change_of_memory_or_skills_shows_the_daemons_message_and_keeps_the_list(
    cx: &mut TestAppContext,
) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-memory");
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            proposals: Vec::new(),
            entries: vec![entry(4, MemoryScope::Bot, "Prefers short answers")],
        },
        cx,
    );
    click(cx, "memory-retire-4");
    daemon.sent();
    daemon.tell(
        ServerMessage::Error {
            message: "memory entry 4 is not active".to_owned(),
        },
        cx,
    );
    assert!(shown(cx, "page-refusal"));
    assert_eq!(
        refusal(&workspace, cx).as_deref(),
        Some("memory entry 4 is not active")
    );
    assert_eq!(notice(&workspace, cx), None, "the page holds the refusal");
    assert!(shown(cx, "memory-entry-4"));

    // The same holds on the page of a skill.
    click(cx, "panel-back");
    click(cx, "panel-page-skills");
    daemon.tell(
        ServerMessage::Skills {
            bot_id: BOT,
            skills: vec![skill("deploy", SkillState::Active, false)],
        },
        cx,
    );
    click(cx, "skill-deploy");
    daemon.tell(
        ServerMessage::SkillHistory {
            bot_id: BOT,
            name: "deploy".to_owned(),
            versions: vec![
                version("a", SkillChangeKind::Created, false),
                version("b", SkillChangeKind::Corrected, true),
            ],
        },
        cx,
    );
    assert_eq!(refusal(&workspace, cx), None, "a new page starts clear");
    click(cx, "skill-rollback-0");
    daemon.tell(
        ServerMessage::Error {
            message: "the version a is not stored".to_owned(),
        },
        cx,
    );
    assert!(shown(cx, "page-refusal"));
    assert!(shown(cx, "skill-active-1"));
    assert!(shown(cx, "skill-rollback-0"));
}

#[gpui::test]
fn the_skills_page_lists_each_skill_and_rolls_back_to_a_version(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-skills");
    assert_eq!(daemon.sent(), [ClientMessage::ListSkills { bot_id: BOT }]);
    let unused = SkillSummary {
        stale: true,
        ..skill("notes", SkillState::Archived, false)
    };
    daemon.tell(
        ServerMessage::Skills {
            bot_id: BOT,
            skills: vec![skill("deploy", SkillState::Active, true), unused],
        },
        cx,
    );
    for selector in [
        "skill-deploy",
        "skill-state-deploy",
        "skill-pinned-deploy",
        "skill-notes",
        "skill-state-notes",
    ] {
        assert!(shown(cx, selector), "{selector}");
    }
    assert!(!shown(cx, "skill-pinned-notes"));

    click(cx, "skill-deploy");
    assert_eq!(page(&workspace, cx), PanelPage::Skill("deploy".to_owned()));
    assert_eq!(
        daemon.sent(),
        [
            ClientMessage::ListSkills { bot_id: BOT },
            ClientMessage::ListSkillHistory {
                bot_id: BOT,
                name: "deploy".to_owned(),
            },
        ]
    );
    assert!(shown(cx, "skill-versions-loading"));
    daemon.tell(
        ServerMessage::SkillHistory {
            bot_id: BOT,
            name: "deploy".to_owned(),
            versions: vec![
                version("a", SkillChangeKind::Created, false),
                version("b", SkillChangeKind::Corrected, true),
            ],
        },
        cx,
    );
    assert!(shown(cx, "skill-version-0"));
    assert!(shown(cx, "skill-version-1"));
    assert!(shown(cx, "skill-active-1"));
    assert!(!shown(cx, "skill-rollback-1"));
    click(cx, "skill-rollback-0");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::RollBackSkill {
            bot_id: BOT,
            name: "deploy".to_owned(),
            hash: "a".to_owned(),
        }]
    );
    // The daemon tells the skills that result, and the page asks again for
    // the versions of the skill it shows.
    daemon.tell(
        ServerMessage::Skills {
            bot_id: BOT,
            skills: vec![skill("deploy", SkillState::Active, true)],
        },
        cx,
    );
    assert_eq!(
        daemon.sent(),
        [ClientMessage::ListSkillHistory {
            bot_id: BOT,
            name: "deploy".to_owned(),
        }]
    );
    // The version rolled back to holds the content of the active one: it
    // offers nothing to roll back to.
    daemon.tell(
        ServerMessage::SkillHistory {
            bot_id: BOT,
            name: "deploy".to_owned(),
            versions: vec![
                version("a", SkillChangeKind::Created, false),
                version("b", SkillChangeKind::Corrected, false),
                version("a", SkillChangeKind::RolledBack, true),
            ],
        },
        cx,
    );
    assert!(shown(cx, "skill-active-2"));
    assert!(!shown(cx, "skill-rollback-0"));
    assert!(shown(cx, "skill-rollback-1"));
    click(cx, "skill-pin");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::SetSkillState {
            bot_id: BOT,
            name: "deploy".to_owned(),
            change: SkillStateChange::Unpin,
        }]
    );

    click(cx, "panel-back");
    assert_eq!(page(&workspace, cx), PanelPage::Skills);
    click(cx, "panel-back");
    assert_eq!(page(&workspace, cx), PanelPage::Main);
    assert!(shown(cx, "panel-name"));
}

#[gpui::test]
fn a_bot_with_no_memory_and_no_skill_shows_each_empty_state(cx: &mut TestAppContext) {
    let (_workspace, daemon, cx) = panel(cx);
    click(cx, "panel-page-memory");
    daemon.tell(
        ServerMessage::Memory {
            bot_id: BOT,
            proposals: Vec::new(),
            entries: Vec::new(),
        },
        cx,
    );
    assert!(shown(cx, "memory-empty"));
    click(cx, "panel-back");
    click(cx, "panel-page-skills");
    daemon.tell(
        ServerMessage::Skills {
            bot_id: BOT,
            skills: Vec::new(),
        },
        cx,
    );
    assert!(shown(cx, "skills-empty"));
    // What the daemon tells of another bot does not reach the page.
    daemon.tell(
        ServerMessage::Skills {
            bot_id: 2,
            skills: vec![skill("deploy", SkillState::Active, false)],
        },
        cx,
    );
    assert!(shown(cx, "skills-empty"));
}

// US-045: routines.

#[gpui::test]
fn a_page_taller_than_the_panel_scrolls_and_keeps_each_card_whole(cx: &mut TestAppContext) {
    let (_workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-routines");
    daemon.sent();
    cx.simulate_resize(size(px(700.), px(420.)));
    let routines = (1..=4)
        .map(|id| routine(id, Schedule::Every { seconds: 3_600 }, RoutineState::Active))
        .collect();
    daemon.tell(
        ServerMessage::Routines {
            bot_id: BOT,
            routines,
        },
        cx,
    );
    for (card, delete) in [
        ("routine-1", "routine-delete-1"),
        ("routine-4", "routine-delete-4"),
    ] {
        let card = bounds(cx, card);
        let delete = bounds(cx, delete);
        assert!(
            delete.bottom() <= card.bottom(),
            "{delete:?} spills out of {card:?}"
        );
    }
}

#[gpui::test]
fn the_routines_page_shows_each_routine_and_its_actions_reach_the_daemon(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-routines");
    assert_eq!(
        daemon.sent(),
        [
            ClientMessage::ListRoutines { bot_id: BOT },
            ClientMessage::GetDaemonInfo,
        ]
    );
    let hourly = Routine {
        last_run: Some(RoutineRun {
            id: 1,
            due_ms: NOON,
            at_ms: NOON,
            outcome: RunOutcome::Completed,
            refusal: None,
            detail: None,
            silent: false,
            attempt: 0,
            ended_at_ms: Some(NOON + 60_000),
        }),
        ..routine(7, Schedule::Every { seconds: 3_600 }, RoutineState::Active)
    };
    let weekdays = routine(
        8,
        Schedule::Cron {
            expression: "0 9 * * 1-5".to_owned(),
            zone: "Europe/Paris".to_owned(),
        },
        RoutineState::Paused,
    );
    daemon.tell(
        ServerMessage::Routines {
            bot_id: BOT,
            routines: vec![hourly.clone(), weekdays.clone()],
        },
        cx,
    );
    for selector in [
        "routine-7",
        "routine-state-7",
        "routine-schedule-7",
        "routine-next-7",
        "routine-last-7",
        "routine-toggle-7",
        "routine-run-7",
        "routine-delete-7",
        "routine-8",
        "routine-schedule-8",
    ] {
        assert!(shown(cx, selector), "{selector}");
    }
    assert!(!shown(cx, "routine-waiting-7"));

    click(cx, "routine-toggle-7");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::SetRoutineState {
            routine_id: 7,
            change: RoutineStateChange::Pause,
        }]
    );
    daemon.tell(
        ServerMessage::RoutineChanged(Routine {
            state: RoutineState::Paused,
            ..hourly.clone()
        }),
        cx,
    );
    let state = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |this, _| {
            this.panel
                .data
                .routines
                .as_ref()
                .unwrap()
                .iter()
                .map(|routine| (routine.id, routine.state))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        state(cx),
        [(7, RoutineState::Paused), (8, RoutineState::Paused)]
    );
    click(cx, "routine-toggle-8");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::SetRoutineState {
            routine_id: 8,
            change: RoutineStateChange::Resume,
        }]
    );
    daemon.tell(
        ServerMessage::RoutineChanged(Routine {
            state: RoutineState::Active,
            ..weekdays
        }),
        cx,
    );
    assert_eq!(
        state(cx),
        [(7, RoutineState::Paused), (8, RoutineState::Active)]
    );

    click(cx, "routine-run-7");
    assert_eq!(
        daemon.sent(),
        [
            ClientMessage::RunRoutineNow { routine_id: 7 },
            ClientMessage::ListRoutines { bot_id: BOT },
        ]
    );

    click(cx, "routine-delete-7");
    assert!(shown(cx, "confirm-dialog"));
    assert_eq!(daemon.sent(), [], "a routine is deleted once confirmed");
    click(cx, "confirm-ok");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::DeleteRoutine { routine_id: 7 }]
    );
    daemon.tell(
        ServerMessage::RoutineDeleted {
            bot_id: BOT,
            routine_id: 7,
        },
        cx,
    );
    assert!(!shown(cx, "routine-7"));
    assert!(shown(cx, "routine-8"));
}

#[gpui::test]
fn a_routine_whose_run_waits_for_an_approval_is_marked_and_opens_its_conversation(
    cx: &mut TestAppContext,
) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-routines");
    let mut waiting = routine(7, Schedule::Every { seconds: 3_600 }, RoutineState::Active);
    daemon.tell(
        ServerMessage::Routines {
            bot_id: BOT,
            routines: vec![waiting.clone()],
        },
        cx,
    );
    assert!(!shown(cx, "routine-waiting-7"));
    waiting.waiting = true;
    daemon.tell(ServerMessage::RoutineChanged(waiting), cx);
    assert!(shown(cx, "routine-waiting-7"));
    daemon.sent();
    click(cx, "routine-open-7");
    assert_eq!(
        daemon.sent(),
        [
            ClientMessage::CloseConversation {
                conversation_id: 10
            },
            ClientMessage::OpenConversation {
                conversation_id: 37
            },
        ]
    );
    assert_eq!(workspace.read_with(cx, |this, _| this.selected), Some(37));
}

#[gpui::test]
fn a_paused_daemon_says_no_routine_will_run_and_offers_to_resume(cx: &mut TestAppContext) {
    let (_workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-routines");
    daemon.tell(ServerMessage::DaemonInfo(info(true)), cx);
    daemon.tell(
        ServerMessage::Routines {
            bot_id: BOT,
            routines: Vec::new(),
        },
        cx,
    );
    assert!(shown(cx, "routines-paused"));
    assert!(shown(cx, "routines-empty"));
    daemon.sent();
    click(cx, "routines-resume");
    assert_eq!(daemon.sent(), [ClientMessage::ResumeDaemon]);
    daemon.tell(ServerMessage::DaemonInfo(info(false)), cx);
    assert!(!shown(cx, "routines-paused"));
}

#[gpui::test]
fn a_refused_routine_action_shows_the_daemons_message_and_keeps_the_list(cx: &mut TestAppContext) {
    let (workspace, daemon, cx) = panel(cx);
    click(cx, "panel-page-routines");
    let running = Routine {
        last_run: Some(RoutineRun {
            id: 1,
            due_ms: NOON,
            at_ms: NOON,
            outcome: RunOutcome::Running,
            refusal: None,
            detail: None,
            silent: false,
            attempt: 0,
            ended_at_ms: None,
        }),
        ..routine(7, Schedule::Every { seconds: 3_600 }, RoutineState::Active)
    };
    daemon.tell(
        ServerMessage::Routines {
            bot_id: BOT,
            routines: vec![running.clone()],
        },
        cx,
    );
    // The daemon tells the routine, then refuses the run, then answers the
    // list the client asked after it.
    click(cx, "routine-run-7");
    daemon.tell(ServerMessage::RoutineChanged(running.clone()), cx);
    let message = "The routine's last run has not ended, so this one did not start.";
    daemon.tell(
        ServerMessage::Error {
            message: message.to_owned(),
        },
        cx,
    );
    daemon.tell(
        ServerMessage::Routines {
            bot_id: BOT,
            routines: vec![running],
        },
        cx,
    );
    assert!(shown(cx, "page-refusal"));
    assert_eq!(refusal(&workspace, cx).as_deref(), Some(message));
    assert_eq!(notice(&workspace, cx), None);
    assert!(shown(cx, "routine-7"));

    // A resume the daemon refuses on the field of the limit says so too.
    click(cx, "routine-toggle-7");
    let limit =
        "Set how many turns Crow Bot may start on its own each day before you resume a routine.";
    daemon.tell(
        ServerMessage::InvalidField {
            field: "daily_turn_limit".to_owned(),
            message: limit.to_owned(),
        },
        cx,
    );
    assert_eq!(refusal(&workspace, cx).as_deref(), Some(limit));
    assert!(shown(cx, "page-refusal"));
}

// US-046: rules, switches, and consumption.

#[gpui::test]
fn the_rules_page_lists_the_built_in_refusals_read_only_and_the_bots_rules_editable(
    cx: &mut TestAppContext,
) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-rules");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::ListApprovalRules { bot_id: BOT }]
    );
    let built_in = vec![
        "Shut down or restart the computer".to_owned(),
        "Write to a disk device with dd".to_owned(),
    ];
    let push = ApprovalRule {
        id: 3,
        bot_id: BOT,
        kind: RuleKind::Refuse,
        program: "git".to_owned(),
        args: vec!["push".to_owned()],
        created_at_ms: NOON,
        retired: false,
    };
    // An allow rule stored before allow rules were retired.
    let old = ApprovalRule {
        id: 5,
        bot_id: BOT,
        kind: RuleKind::Allow,
        program: "cargo".to_owned(),
        args: vec!["test".to_owned()],
        created_at_ms: NOON,
        retired: true,
    };
    daemon.tell(
        ServerMessage::ApprovalRules {
            bot_id: BOT,
            rules: vec![push.clone(), old.clone()],
            built_in: built_in.clone(),
        },
        cx,
    );
    assert!(shown(cx, "rules-built-in-0"));
    assert!(shown(cx, "rules-built-in-1"));
    assert!(!shown(cx, "rules-empty"));
    assert!(shown(cx, "rule-3"));
    // The retired rule shows apart, under its own heading, with a delete.
    assert!(shown(cx, "rules-retired"));
    assert!(shown(cx, "rule-5"));
    assert!(shown(cx, "rule-delete-5"));
    // Adding a rule offers refuse only.
    assert!(shown(cx, "rule-add-refuse"));
    assert!(!shown(cx, "rule-add-allow"));

    // A delete the daemon refuses shows its message over the unchanged list.
    click(cx, "rule-delete-5");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::DeleteApprovalRule { rule_id: 5 }]
    );
    let message = "rule 5 does not exist";
    daemon.tell(
        ServerMessage::Error {
            message: message.to_owned(),
        },
        cx,
    );
    assert!(shown(cx, "page-refusal"));
    assert_eq!(refusal(&workspace, cx).as_deref(), Some(message));
    assert!(shown(cx, "rule-5"));
    assert!(shown(cx, "rule-3"));
    daemon.tell(
        ServerMessage::ApprovalRules {
            bot_id: BOT,
            rules: vec![push],
            built_in: built_in.clone(),
        },
        cx,
    );
    assert!(!shown(cx, "rules-retired"));

    click(cx, "rule-delete-3");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::DeleteApprovalRule { rule_id: 3 }]
    );
    daemon.tell(
        ServerMessage::ApprovalRules {
            bot_id: BOT,
            rules: Vec::new(),
            built_in: built_in.clone(),
        },
        cx,
    );
    // With no rule of its own the editable list shows its empty state; the
    // built-in refusals stay.
    assert!(shown(cx, "rules-empty"));
    assert!(shown(cx, "rules-built-in-0"));

    click(cx, "rule-command");
    cx.simulate_input("cargo   test --locked");
    click(cx, "rule-add-refuse");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::AddApprovalRule {
            bot_id: BOT,
            rule: RuleDraft {
                kind: RuleKind::Refuse,
                program: "cargo".to_owned(),
                args: vec!["test".to_owned(), "--locked".to_owned()],
            },
        }]
    );
    let added = ApprovalRule {
        id: 4,
        bot_id: BOT,
        kind: RuleKind::Refuse,
        program: "cargo".to_owned(),
        args: vec!["test".to_owned(), "--locked".to_owned()],
        created_at_ms: NOON,
        retired: false,
    };
    daemon.tell(
        ServerMessage::ApprovalRules {
            bot_id: BOT,
            rules: vec![added],
            built_in,
        },
        cx,
    );
    daemon.tell(
        ServerMessage::ApprovalRuleAdded {
            bot_id: BOT,
            rule_id: 4,
        },
        cx,
    );
    assert!(shown(cx, "rule-4"));
    let typed = workspace.read_with(cx, |this, cx| this.panel_rule.read(cx).text().to_owned());
    assert_eq!(typed, "", "the field empties once the rule is stored");
}

fn waiting_request(command: Option<RuleCommand>, cut: bool) -> Vec<Event> {
    vec![
        Event::user_text("test it".to_owned()),
        Event::ApprovalRequested {
            id: "approval-1".to_owned(),
            tool_call_id: "tool".to_owned(),
            title: Some("cargo test".to_owned()),
            target: Some("cargo test".to_owned()),
            folder: Some("/work".to_owned()),
            cut,
            command,
        },
    ]
}

fn opened_with(daemon: &Daemon, events: Vec<Event>, cx: &mut VisualTestContext) {
    let mut opened = snapshot(10, BOT, events);
    opened.turn_active = true;
    opened.pending_approvals = vec!["approval-1".to_owned()];
    daemon.tell(ServerMessage::ConversationOpened(opened), cx);
}

fn approval_key(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> i64 {
    workspace.read_with(cx, |this, _| {
        this.open
            .as_ref()
            .unwrap()
            .transcript
            .rows()
            .iter()
            .find(|row| matches!(row.kind, RowKind::Approval(_)))
            .map(|row| row.key)
            .unwrap()
    })
}

fn named(prefix: &str, key: i64) -> &'static str {
    Box::leak(format!("{prefix}-{key}").into_boxed_str())
}

#[gpui::test]
fn a_rule_made_from_a_waiting_request_is_created_and_answers_it(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = open(cx);
    daemon.connect(two_bots(), cx);
    click(cx, "bot-1");
    // Even a command a daemon calls allowable offers no allow rule: allow
    // rules are retired.
    let cargo = RuleCommand {
        program: "cargo".to_owned(),
        args: vec!["test".to_owned()],
        allowable: true,
    };
    opened_with(&daemon, waiting_request(Some(cargo), false), cx);
    let card = approval_key(&workspace, cx);
    assert!(shown(cx, named("approval-rules", card)));
    assert!(!shown(cx, named("always-allow-rule", card)));
    daemon.sent();
    click(cx, named("always-refuse-rule", card));
    assert_eq!(
        daemon.sent(),
        [ClientMessage::AddApprovalRule {
            bot_id: BOT,
            rule: RuleDraft {
                kind: RuleKind::Refuse,
                program: "cargo".to_owned(),
                args: vec!["test".to_owned()],
            },
        }]
    );
    // The buttons wait for the daemon, which answers the request with the rule.
    let answering = workspace.read_with(cx, |this, _| {
        this.open.as_ref().unwrap().answering.contains("approval-1")
    });
    assert!(answering);
    daemon.tell(
        ServerMessage::ConversationEvent {
            conversation_id: 10,
            event: Event::ApprovalResolved {
                id: Some("approval-1".to_owned()),
                tool_call_id: "tool".to_owned(),
                title: Some("cargo test".to_owned()),
                decision: crowbot_protocol::ApprovalDecision::Declined,
                reason: Some(ApprovalReason::Rule { id: 9 }),
            },
            at_ms: NOON + 5_000,
        },
        cx,
    );
    assert!(shown(cx, named("approval-outcome", card)));
    assert!(!shown(cx, named("approval-rules", card)));

    // So is the refuse rule of a command a daemon does not call allowable.
    let push = RuleCommand {
        program: "git".to_owned(),
        args: vec!["push".to_owned()],
        allowable: false,
    };
    opened_with(&daemon, waiting_request(Some(push), false), cx);
    let card = approval_key(&workspace, cx);
    daemon.sent();
    click(cx, named("always-refuse-rule", card));
    assert_eq!(
        daemon.sent(),
        [ClientMessage::AddApprovalRule {
            bot_id: BOT,
            rule: RuleDraft {
                kind: RuleKind::Refuse,
                program: "git".to_owned(),
                args: vec!["push".to_owned()],
            },
        }]
    );
}

#[gpui::test]
fn an_opaque_or_cut_request_offers_no_rule(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = open(cx);
    daemon.connect(two_bots(), cx);
    click(cx, "bot-1");
    // Opaque: the daemon read no simple command.
    opened_with(&daemon, waiting_request(None, false), cx);
    let card = approval_key(&workspace, cx);
    assert!(shown(cx, named("deny", card)));
    assert!(!shown(cx, named("always-allow-rule", card)));
    assert!(!shown(cx, named("always-refuse-rule", card)));

    // Cut: nothing of it can become a rule.
    let cargo = RuleCommand {
        program: "cargo".to_owned(),
        args: vec!["test".to_owned()],
        allowable: true,
    };
    opened_with(&daemon, waiting_request(Some(cargo.clone()), true), cx);
    let card = approval_key(&workspace, cx);
    assert!(shown(cx, named("approval-cut", card)));
    assert!(!shown(cx, named("always-allow-rule", card)));

    // A simple command offers the refusal only.
    let elsewhere = RuleCommand {
        allowable: false,
        ..cargo
    };
    opened_with(&daemon, waiting_request(Some(elsewhere), false), cx);
    let card = approval_key(&workspace, cx);
    assert!(shown(cx, named("always-refuse-rule", card)));
    assert!(!shown(cx, named("always-allow-rule", card)));
    daemon.sent();
}

#[gpui::test]
fn the_autonomy_page_has_a_switch_per_origin_and_a_daily_limit(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-autonomy");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::GetHarnessSettings { bot_id: BOT }]
    );
    daemon.tell(
        ServerMessage::HarnessSettings {
            bot_id: BOT,
            settings: HarnessSettings::default(),
        },
        cx,
    );
    for selector in [
        "switch-routine",
        "switch-review",
        "switch-goal",
        "switch-delegation",
        "switch-retry",
        "switch-budget",
        "switch-reminder",
        "autonomy-limit",
    ] {
        assert!(shown(cx, selector), "{selector}");
    }

    // The page tells the limit is optional, and no switch needs it.
    assert!(LIMIT_HELP.contains("Empty means no limit"), "{LIMIT_HELP}");
    for text in [LIMIT_HELP, SWITCHES_NOTE] {
        assert!(!text.contains("needs a daily limit"), "{text}");
        assert!(!text.contains("none but retries"), "{text}");
    }
    let routine_on = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |this, _| {
            this.panel.data.harness.unwrap().switches.routine
        })
    };
    assert!(routine_on(cx));

    // With the limit empty, a switch turned off and on again is stored as
    // asked, and no error shows under the field.
    let off = HarnessSettings {
        switches: TurnSwitches {
            routine: false,
            ..TurnSwitches::default()
        },
        ..HarnessSettings::default()
    };
    click(cx, "switch-routine");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::SetHarnessSettings {
            bot_id: BOT,
            settings: off,
        }]
    );
    daemon.tell(
        ServerMessage::HarnessSettings {
            bot_id: BOT,
            settings: off,
        },
        cx,
    );
    assert!(!routine_on(cx));
    click(cx, "switch-routine");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::SetHarnessSettings {
            bot_id: BOT,
            settings: HarnessSettings::default(),
        }]
    );
    daemon.tell(
        ServerMessage::HarnessSettings {
            bot_id: BOT,
            settings: HarnessSettings::default(),
        },
        cx,
    );
    assert!(routine_on(cx));
    assert!(!shown(cx, "autonomy-limit-error"));
    assert!(!shown(cx, "page-refusal"));

    // A limit over the highest one is refused under the field, and the
    // switches stay as they were.
    click(cx, "autonomy-limit");
    cx.simulate_input("10001");
    press_enter(cx);
    assert_eq!(
        daemon.sent(),
        [ClientMessage::SetHarnessSettings {
            bot_id: BOT,
            settings: HarnessSettings {
                daily_turn_limit: Some(10_001),
                ..HarnessSettings::default()
            },
        }]
    );
    daemon.tell(
        ServerMessage::InvalidField {
            field: "daily_turn_limit".to_owned(),
            message: "A daily limit of turns is between 1 and 10000.".to_owned(),
        },
        cx,
    );
    assert!(shown(cx, "autonomy-limit-error"));
    assert!(!shown(cx, "page-refusal"), "the field holds the refusal");
    assert_eq!(
        workspace.read_with(cx, |this, _| this.panel.data.harness),
        Some(HarnessSettings::default())
    );

    // A limit typed in the field is saved with Enter.
    click(cx, "autonomy-limit");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_input("20");
    press_enter(cx);
    let limited = HarnessSettings {
        daily_turn_limit: Some(20),
        ..HarnessSettings::default()
    };
    assert_eq!(
        daemon.sent(),
        [ClientMessage::SetHarnessSettings {
            bot_id: BOT,
            settings: limited,
        }]
    );
    daemon.tell(
        ServerMessage::HarnessSettings {
            bot_id: BOT,
            settings: limited,
        },
        cx,
    );
    assert!(!shown(cx, "autonomy-limit-error"));
    click(cx, "switch-routine");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::SetHarnessSettings {
            bot_id: BOT,
            settings: HarnessSettings {
                switches: TurnSwitches {
                    routine: false,
                    ..TurnSwitches::default()
                },
                ..limited
            },
        }]
    );

    // A text that is not a number of turns is not sent.
    click(cx, "autonomy-limit");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_input("many");
    press_enter(cx);
    assert_eq!(daemon.sent(), []);
    assert!(shown(cx, "autonomy-limit-error"));
}

#[gpui::test]
fn the_usage_page_shows_the_days_turns_per_origin_and_unknown_tokens(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-usage");
    assert_eq!(
        daemon.sent(),
        [ClientMessage::GetConsumption { bot_id: BOT }]
    );
    let origin = |origin, turns, turns_with_tokens, total_tokens| OriginConsumption {
        origin,
        turns,
        refused: 0,
        turns_with_tokens,
        input_tokens: 0,
        output_tokens: 0,
        total_tokens,
        costs: Vec::new(),
    };
    let user = OriginConsumption {
        costs: vec![Cost {
            amount: 0.5,
            currency: "USD".to_owned(),
        }],
        ..origin(TurnOrigin::User, 4, 4, 12_000)
    };
    daemon.tell(
        ServerMessage::Consumption(Consumption {
            bot_id: BOT,
            day: "2026-11-29".to_owned(),
            origins: vec![
                user,
                origin(TurnOrigin::Routine, 2, 0, 0),
                origin(TurnOrigin::Review, 0, 0, 0),
            ],
        }),
        cx,
    );
    assert!(shown(cx, "usage-user"));
    assert!(shown(cx, "usage-user-tokens"));
    assert!(shown(cx, "usage-routine"));
    assert!(shown(cx, "usage-routine-tokens"));
    assert!(
        !shown(cx, "usage-review"),
        "an origin with no turn is left out"
    );
    let details = workspace.read_with(cx, |this, _| {
        this.panel
            .data
            .usage
            .as_ref()
            .unwrap()
            .origins
            .iter()
            .map(usage_detail)
            .collect::<Vec<_>>()
    });
    assert_eq!(details[0], "12,000 tokens · $0.50");
    assert_eq!(details[1], "Tokens unknown");

    daemon.tell(
        ServerMessage::Consumption(Consumption {
            bot_id: BOT,
            day: "2026-11-29".to_owned(),
            origins: vec![origin(TurnOrigin::User, 0, 0, 0)],
        }),
        cx,
    );
    assert!(shown(cx, "usage-empty"));
}

#[gpui::test]
fn a_page_asks_again_when_the_daemon_is_back(cx: &mut TestAppContext) {
    let (workspace, mut daemon, cx) = panel(cx);
    click(cx, "panel-page-rules");
    daemon.sent();
    daemon.link(ConnectionEvent::Disconnected("gone".to_owned()), cx);
    daemon.link(ConnectionEvent::Connected, cx);
    assert!(
        daemon
            .sent()
            .contains(&ClientMessage::ListApprovalRules { bot_id: BOT })
    );
    // Another bot's panel starts on its settings.
    click(cx, "bot-2");
    assert_eq!(page(&workspace, cx), PanelPage::Main);
}
