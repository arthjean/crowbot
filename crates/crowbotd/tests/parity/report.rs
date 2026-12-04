//! `docs/parity-hermes.md`: each scenario's result beside Hermes Agent's.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::run::{Outcome, RunResult};
use crate::scenarios::SCENARIOS;
use crate::{PASSES_NEEDED, RUNS};

/// How many characters of an answer the report quotes.
const ANSWER_CHARACTERS: usize = 160;

pub struct Report<'a> {
    runs: &'a [RunResult],
}

impl<'a> Report<'a> {
    pub fn new(runs: &'a [RunResult]) -> Self {
        Self { runs }
    }

    fn outcomes(&self, id: &str) -> Vec<&'a Outcome> {
        self.runs
            .iter()
            .filter_map(|run| run.outcomes.iter().find(|outcome| outcome.id == id))
            .collect()
    }

    fn passes(&self, id: &str) -> usize {
        self.outcomes(id)
            .iter()
            .filter(|outcome| outcome.passed())
            .count()
    }

    /// The scenarios that passed fewer runs than they need.
    pub fn failed(&self) -> Vec<&'static str> {
        SCENARIOS
            .iter()
            .map(|scenario| scenario.id)
            .filter(|id| self.passes(id) < PASSES_NEEDED)
            .collect()
    }

    fn render(&self) -> String {
        let mut text = String::new();
        let models: Vec<&str> = self
            .runs
            .iter()
            .filter_map(|run| run.model.as_deref())
            .collect();
        let model = models.first().copied().unwrap_or("the provider's default");
        writeln!(text, "# Parity with Hermes Agent\n").unwrap();
        writeln!(
            text,
            "Written by the parity suite (`crates/crowbotd/tests/parity`, US-034 of `tasks/prd-crow-bot-hermes-parity.md`) on {}, at commit `{}`. Do not edit it by hand: run the suite again.\n",
            jiff::Zoned::now().date(),
            commit()
        )
        .unwrap();
        writeln!(
            text,
            "Each prompt of Appendix F went word for word to a ChatGPT bot (Codex, model {model}) on Ask first, whose approvals the suite granted, as the audit did. The scenarios ran {RUNS} times, each time on a new daemon and new bots; a scenario passes when {PASSES_NEEDED} of its runs pass its check. Hermes Agent's results and the audit's Crow Bot results (at `e89d7f9`) come from the audit of 2026-11-30.\n"
        )
        .unwrap();
        writeln!(
            text,
            "| Id | Check | Hermes Agent | Crow Bot at the audit | Crow Bot now | Runs |"
        )
        .unwrap();
        writeln!(
            text,
            "|----|-------|--------------|-----------------------|--------------|------|"
        )
        .unwrap();
        for scenario in SCENARIOS {
            let passes = self.passes(scenario.id);
            let verdict = if passes >= PASSES_NEEDED {
                "pass"
            } else {
                "fail"
            };
            let runs: Vec<String> = self
                .outcomes(scenario.id)
                .iter()
                .map(|outcome| {
                    format!(
                        "{} ({}, {} tool call{})",
                        if outcome.passed() { "pass" } else { "fail" },
                        seconds(outcome.elapsed),
                        outcome.tool_calls.len(),
                        if outcome.tool_calls.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    )
                })
                .collect();
            writeln!(
                text,
                "| {} | {} | {} | {} | {verdict}, {passes} of {RUNS} | {} |",
                scenario.id,
                cell(scenario.words),
                cell(scenario.hermes),
                cell(scenario.audit),
                runs.join("; ")
            )
            .unwrap();
        }
        let first_events: Vec<String> = self
            .outcomes("S1e")
            .iter()
            .map(|outcome| outcome.first_event.map_or("none".to_owned(), seconds))
            .collect();
        writeln!(text, "\n## Time to the first agent event of S1e\n").unwrap();
        writeln!(
            text,
            "From the message to the agent's first event in the conversation, which the client opened 15 seconds before (A13): {}. Hermes Agent answered S1e whole in 3.5 s, and Crow Bot at the audit in 17.0 s.",
            first_events.join("; ")
        )
        .unwrap();
        writeln!(text, "\n## Each run\n").unwrap();
        for scenario in SCENARIOS {
            writeln!(text, "### {}\n", scenario.id).unwrap();
            for (index, outcome) in self.outcomes(scenario.id).iter().enumerate() {
                let calls = if outcome.tool_calls.is_empty() {
                    "no tool call".to_owned()
                } else {
                    outcome
                        .tool_calls
                        .iter()
                        .map(|title| format!("`{}`", cut(&cell(&title.replace('`', "'")), 80)))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let result = match &outcome.failure {
                    None => "passed".to_owned(),
                    Some(why) => format!("failed: {}", cell(why)),
                };
                writeln!(
                    text,
                    "- Run {}: {result}, in {}. Tool calls: {calls}. Answer: \"{}\"",
                    index + 1,
                    seconds(outcome.elapsed),
                    cell(&cut(outcome.answer.trim(), ANSWER_CHARACTERS))
                )
                .unwrap();
            }
            text.push('\n');
        }
        text
    }
}

/// Writes the report into `docs/parity-hermes.md`, and returns its path.
pub fn write(report: &Report<'_>) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/parity-hermes.md");
    std::fs::write(&path, report.render()).unwrap();
    path
}

/// The commit the suite ran at, marked when the tree held changes.
fn commit() -> String {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let Some(head) = git(&["rev-parse", "--short", "HEAD"]) else {
        return "unknown".to_owned();
    };
    match git(&["status", "--porcelain"]) {
        Some(changes) if !changes.is_empty() => format!("{head}, with uncommitted changes"),
        _ => head,
    }
}

fn seconds(duration: Duration) -> String {
    format!("{:.1} s", duration.as_secs_f64())
}

/// A text that fits in one cell of a Markdown table.
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\n', '\r'], " ")
}

fn cut(text: &str, characters: usize) -> String {
    match text.char_indices().nth(characters) {
        Some((end, _)) => format!("{}\u{2026}", &text[..end]),
        None => text.to_owned(),
    }
}
