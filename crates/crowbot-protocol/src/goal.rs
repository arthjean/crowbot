//! Goals (EP-010 of the harness PRD): an objective a person sets on a
//! conversation, toward which the bot keeps working over several turns,
//! until it says the goal is met with the checks passing, or the daemon
//! pauses it.

use serde::{Deserialize, Serialize};

/// The goal of a conversation, as clients read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    /// What the bot works toward, in the person's words.
    pub text: String,
    /// The commands that must pass, in order, in the bot's folder, before
    /// the bot's word that the goal is met counts.
    #[serde(default)]
    pub checks: Vec<String>,
    pub state: GoalState,
    /// The turns that worked on the goal since it was set or resumed.
    #[serde(default)]
    pub turns: u32,
    /// The turns after which the daemon pauses it.
    #[serde(default)]
    pub turn_limit: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalState {
    /// Each turn that ends is checked, and a goal not met continues.
    Active,
    /// Nothing continues until a person resumes it.
    Paused,
    /// The bot said it is met, with every check passing.
    Met,
    #[serde(other)]
    Other,
}

/// Why the daemon paused a goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalPause {
    /// The goal worked through its limit of turns.
    TurnLimit,
    /// A turn of the goal failed.
    TurnFailed,
    /// A person stopped a turn of the goal, or its checks.
    Stopped,
    /// A turn of the goal was interrupted.
    TurnInterrupted,
    /// A turn ended with no verdict of the bot, and no check failed.
    NoVerdict,
    /// A person declined to run a check, or a rule refused it.
    CheckDeclined,
    /// The same check failed at the end of too many turns in a row.
    CheckFailing,
    /// The turn that would continue the goal did not start: the daemon was
    /// paused, the `goal` switch was off, or a daily limit was reached.
    NotStarted,
    /// The daemon restarted: no goal continues on its own after it.
    DaemonRestarted,
    #[serde(other)]
    Other,
}

/// How a goal ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalEnd {
    /// The bot said it is met, with every check passing.
    Met,
    /// A person took the goal away.
    Cleared,
    #[serde(other)]
    Other,
}

/// How one check of a goal ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalCheckOutcome {
    /// It exited with status 0.
    Passed,
    /// It exited with another status, or was ended by a signal.
    Failed,
    /// It ran longer than the daemon lets a check run.
    TimedOut,
    /// It could not start.
    NotRun,
    /// A person declined it, or a rule refused it.
    Declined,
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_of_a_later_daemon_reads_as_other() {
        let state: GoalState = serde_json::from_str(r#""abandoned""#).unwrap();
        assert_eq!(state, GoalState::Other);
        let pause: GoalPause = serde_json::from_str(r#""weather""#).unwrap();
        assert_eq!(pause, GoalPause::Other);
        let end: GoalEnd = serde_json::from_str(r#""merged""#).unwrap();
        assert_eq!(end, GoalEnd::Other);
        let outcome: GoalCheckOutcome = serde_json::from_str(r#""skipped""#).unwrap();
        assert_eq!(outcome, GoalCheckOutcome::Other);
        assert_eq!(
            serde_json::to_string(&GoalPause::TurnLimit).unwrap(),
            r#""turn_limit""#
        );
    }

    #[test]
    fn a_pause_stored_before_it_named_a_check_reads_with_none() {
        let event: crate::Event = serde_json::from_str(
            r#"{"type":"goal_paused","data":{"cause":"no_verdict","turns":2}}"#,
        )
        .unwrap();
        assert_eq!(
            event,
            crate::Event::GoalPaused {
                cause: GoalPause::NoVerdict,
                turns: 2,
                check: None,
            }
        );
        let failing = crate::Event::GoalPaused {
            cause: GoalPause::CheckFailing,
            turns: 4,
            check: Some("cargo test".to_owned()),
        };
        let text = serde_json::to_string(&failing).unwrap();
        assert!(text.contains(r#""cause":"check_failing""#), "{text}");
        assert_eq!(
            serde_json::from_str::<crate::Event>(&text).unwrap(),
            failing
        );
    }

    #[test]
    fn a_goal_of_an_earlier_daemon_reads_with_no_checks() {
        let goal: Goal = serde_json::from_str(r#"{"text":"ship","state":"active"}"#).unwrap();
        assert!(goal.checks.is_empty());
        assert_eq!(goal.turns, 0);
    }
}
