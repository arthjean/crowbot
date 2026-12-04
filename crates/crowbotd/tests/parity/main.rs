//! US-034 of `tasks/prd-crow-bot-hermes-parity.md`: the sessions of the
//! parity audit with Hermes Agent, replayed on a real Codex bot. Each prompt
//! of Appendix F goes verbatim to a Codex bot on Ask first whose approvals
//! the suite grants, as the audit did. The suite runs the scenarios 3 times,
//! each time on a new daemon and new bots, and a scenario passes when 2 of
//! its runs pass its check. At the end it writes `docs/parity-hermes.md`.
//!
//! It spends the model usage of the sign-in it is given, so it runs only on
//! request, with the data folder of a daemon whose Codex is signed in:
//!
//! ```sh
//! CROWBOT_PARITY_DATA=~/.local/share/crowbot \
//!   cargo test -p crowbotd --test parity -- --ignored --nocapture
//! ```
//!
//! The daemon of each run has a scratch database; its `providers` and
//! `runtimes` folders are links to the data folder's, so it uses that
//! folder's sign-in and runtimes and writes nothing else there. Like any
//! daemon, it rewrites the config of the Codex home before it starts Codex.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod report;
mod run;
mod scenarios;
#[allow(dead_code)]
#[path = "../daemon/support.rs"]
mod support;

use std::path::PathBuf;

/// The variable that names the data folder of a daemon whose Codex is
/// signed in.
pub const DATA: &str = "CROWBOT_PARITY_DATA";

/// How many times each scenario runs, and how many runs must pass.
pub const RUNS: usize = 3;
pub const PASSES_NEEDED: usize = 2;

/// The data folder `DATA` names, or `None` after saying that it is missing:
/// every test of the suite runs only with it, and passes without it.
pub fn data_folder() -> Option<PathBuf> {
    let data = std::env::var_os(DATA).filter(|data| !data.is_empty());
    if data.is_none() {
        eprintln!(
            "skipped: {DATA} is missing; it names the data folder of a daemon whose Codex is signed in"
        );
    }
    data.map(PathBuf::from)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "spends the model usage of the Codex sign-in that CROWBOT_PARITY_DATA names"]
async fn the_audits_sessions_reach_hermes_agents_outcome() {
    let Some(data) = data_folder() else {
        return;
    };
    let mut runs = Vec::with_capacity(RUNS);
    for index in 0..RUNS {
        eprintln!("parity: run {} of {RUNS}", index + 1);
        runs.push(run::run_once(&data).await);
    }
    let report = report::Report::new(&runs);
    let path = report::write(&report);
    eprintln!("parity: written to {}", path.display());
    let failed = report.failed();
    assert!(
        failed.is_empty(),
        "scenarios that passed fewer than {PASSES_NEEDED} of {RUNS} runs: {}",
        failed.join(", ")
    );
}
