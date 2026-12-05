//! Goals (EP-010). A conversation has one goal at most: a row with the
//! person's text, the checks that must pass, how far it went, and the
//! verdict the bot gave in the turn that runs, which the daemon reads once
//! that turn's checks passed.

use crowbot_protocol::{Event, Goal, GoalPause, GoalState, HarnessSettings, TurnOrigin};
use rusqlite::{OptionalExtension, Row, params};

use super::{Store, StoreError, harness, now_ms};
use crate::goals::GOAL_TURN_LIMIT;

/// What the bot said of its goal with `goal_verdict`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Met,
    NotMet(String),
}

/// A goal as the store keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalRow {
    /// A new id for each goal set, so that a turn that began under one goal
    /// is never read as a turn of the next.
    pub id: i64,
    pub conversation_id: i64,
    pub goal: Goal,
}

const COLUMNS: &str = "id, conversation_id, text, checks, state, turns";

fn state_name(state: GoalState) -> &'static str {
    match state {
        GoalState::Active => "active",
        GoalState::Paused => "paused",
        GoalState::Met => "met",
        GoalState::Other => "other",
    }
}

fn state_of(name: &str) -> GoalState {
    serde_json::from_value(serde_json::Value::String(name.to_owned())).unwrap_or(GoalState::Other)
}

fn goal_row(row: &Row<'_>) -> rusqlite::Result<(i64, i64, String, String, String, u32)> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

impl Store {
    /// The goal of the conversation, active, paused, or met.
    pub fn goal(&self, conversation_id: i64) -> Result<Option<GoalRow>, StoreError> {
        let row = self
            .connection
            .query_row(
                &format!("SELECT {COLUMNS} FROM goals WHERE conversation_id = ?1"),
                params![conversation_id],
                goal_row,
            )
            .optional()?;
        let Some((id, conversation_id, text, checks, state, turns)) = row else {
            return Ok(None);
        };
        Ok(Some(GoalRow {
            id,
            conversation_id,
            goal: Goal {
                text,
                checks: serde_json::from_str(&checks)?,
                state: state_of(&state),
                turns,
                turn_limit: GOAL_TURN_LIMIT,
            },
        }))
    }

    /// Sets the goal a person gave, in place of the one the conversation
    /// had, active and with no turn yet; the messages the daemon queued for
    /// the goal before go, and the bot's `goal` switch is turned on, as the
    /// person's own act (decision D4). Returns whether the switch was off.
    pub fn set_goal(
        &self,
        conversation_id: i64,
        bot_id: i64,
        text: &str,
        checks: &[String],
    ) -> Result<bool, StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "DELETE FROM goals WHERE conversation_id = ?1",
            params![conversation_id],
        )?;
        transaction.execute(
            "INSERT INTO goals (conversation_id, text, checks, state, turns, created_at_ms)
             VALUES (?1, ?2, ?3, 'active', 0, ?4)",
            params![
                conversation_id,
                text,
                serde_json::to_string(checks)?,
                now_ms()
            ],
        )?;
        self.drop_goal_messages(conversation_id)?;
        let switched = self.turn_goal_switch_on(bot_id)?;
        transaction.commit()?;
        Ok(switched)
    }

    /// Turns the bot's `goal` switch on, as a person's act. Returns whether
    /// it was off.
    pub fn turn_goal_switch_on(&self, bot_id: i64) -> Result<bool, StoreError> {
        let mut settings: HarnessSettings = self.harness_settings(bot_id)?;
        if settings.switches.goal {
            return Ok(false);
        }
        settings.switches.goal = true;
        self.set_harness_settings(bot_id, &settings)?;
        Ok(true)
    }

    /// Moves the goal to `state`, and drops the messages the daemon queued
    /// for it unless it stays active.
    pub fn set_goal_state(&self, goal_id: i64, state: GoalState) -> Result<(), StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "UPDATE goals SET state = ?2, verdict = NULL, reason = NULL WHERE id = ?1",
            params![goal_id, state_name(state)],
        )?;
        if state != GoalState::Active {
            let conversation_id: Option<i64> = transaction
                .query_row(
                    "SELECT conversation_id FROM goals WHERE id = ?1",
                    params![goal_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(conversation_id) = conversation_id {
                self.drop_goal_messages(conversation_id)?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Counts one more turn of the goal, and returns the count.
    pub fn count_goal_turn(&self, goal_id: i64) -> Result<u32, StoreError> {
        self.connection.execute(
            "UPDATE goals SET turns = turns + 1 WHERE id = ?1",
            params![goal_id],
        )?;
        let turns = self.connection.query_row(
            "SELECT turns FROM goals WHERE id = ?1",
            params![goal_id],
            |row| row.get(0),
        )?;
        Ok(turns)
    }

    /// Records how the check at `index` of the goal ended, and returns how
    /// many times in a row it failed: 0 when it passed. A pass ends the
    /// streak of that check; a failure of another check starts its own.
    /// A turn whose checks did not run leaves the streak as it was.
    pub fn record_check(
        &self,
        goal_id: i64,
        index: usize,
        passed: bool,
    ) -> Result<u32, StoreError> {
        let index = i64::try_from(index).unwrap_or(i64::MAX);
        if passed {
            self.connection.execute(
                "UPDATE goals SET failing_check = NULL, check_failures = 0
                 WHERE id = ?1 AND failing_check = ?2",
                params![goal_id, index],
            )?;
            return Ok(0);
        }
        self.connection.execute(
            "UPDATE goals SET
                 check_failures = CASE WHEN failing_check = ?2 THEN check_failures + 1 ELSE 1 END,
                 failing_check = ?2
             WHERE id = ?1",
            params![goal_id, index],
        )?;
        let failures = self
            .connection
            .query_row(
                "SELECT check_failures FROM goals WHERE id = ?1",
                params![goal_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(failures.unwrap_or(1))
    }

    /// Keeps what the bot said of the conversation's active goal; a later
    /// call of the same turn replaces it. `false` when no goal is active.
    pub fn set_goal_verdict(
        &self,
        conversation_id: i64,
        verdict: &Verdict,
    ) -> Result<bool, StoreError> {
        let (name, reason) = match verdict {
            Verdict::Met => ("met", None),
            Verdict::NotMet(reason) => ("not_met", Some(reason.as_str())),
        };
        let changed = self.connection.execute(
            "UPDATE goals SET verdict = ?2, reason = ?3
             WHERE conversation_id = ?1 AND state = 'active'",
            params![conversation_id, name, reason],
        )?;
        Ok(changed > 0)
    }

    /// The verdict the bot gave since it was last read, which this read
    /// clears: a verdict speaks of one turn only.
    pub fn take_goal_verdict(&self, goal_id: i64) -> Result<Option<Verdict>, StoreError> {
        let read: Option<(Option<String>, Option<String>)> = self
            .connection
            .query_row(
                "SELECT verdict, reason FROM goals WHERE id = ?1",
                params![goal_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        self.connection.execute(
            "UPDATE goals SET verdict = NULL, reason = NULL WHERE id = ?1",
            params![goal_id],
        )?;
        Ok(match read {
            Some((Some(verdict), _)) if verdict == "met" => Some(Verdict::Met),
            Some((Some(_), reason)) => Some(Verdict::NotMet(reason.unwrap_or_default())),
            _ => None,
        })
    }

    /// Takes the conversation's goal away, with what the daemon queued for
    /// it. `false` when it had none.
    pub fn delete_goal(&self, conversation_id: i64) -> Result<bool, StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        let deleted = transaction.execute(
            "DELETE FROM goals WHERE conversation_id = ?1",
            params![conversation_id],
        )?;
        self.drop_goal_messages(conversation_id)?;
        transaction.commit()?;
        Ok(deleted > 0)
    }

    /// Makes a paused goal active again, with its count of turns and the
    /// failures of its checks at zero.
    /// `false` when the conversation has no paused goal.
    pub fn resume_goal(&self, conversation_id: i64) -> Result<bool, StoreError> {
        let changed = self.connection.execute(
            "UPDATE goals SET state = 'active', turns = 0, verdict = NULL, reason = NULL,
                 failing_check = NULL, check_failures = 0
             WHERE conversation_id = ?1 AND state = 'paused'",
            params![conversation_id],
        )?;
        Ok(changed > 0)
    }

    /// Removes the messages the daemon queued for the goal: its own words,
    /// which no person wrote, and which a goal no longer active must not
    /// start.
    pub fn drop_goal_messages(&self, conversation_id: i64) -> Result<(), StoreError> {
        self.connection.execute(
            "DELETE FROM queue WHERE conversation_id = ?1 AND origin = ?2",
            params![conversation_id, harness::origin_name(TurnOrigin::Goal)],
        )?;
        self.connection.execute(
            "UPDATE conversations SET queue_paused = 0
             WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM queue WHERE conversation_id = ?1)",
            params![conversation_id],
        )?;
        Ok(())
    }

    /// Pauses every active goal at the start of the daemon, with the event
    /// that says why: no goal continues on its own after a restart, and a
    /// turn or a check that ran then is not read.
    pub(super) fn pause_active_goals(&self) -> Result<(), StoreError> {
        let active = {
            let mut statement = self.connection.prepare(
                "SELECT id, conversation_id, turns FROM goals WHERE state = 'active' ORDER BY id",
            )?;
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, u32>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        for (id, conversation_id, turns) in active {
            self.connection.execute(
                "UPDATE goals SET state = 'paused', verdict = NULL, reason = NULL WHERE id = ?1",
                params![id],
            )?;
            self.drop_goal_messages(conversation_id)?;
            self.append(
                conversation_id,
                &Event::GoalPaused {
                    cause: GoalPause::DaemonRestarted,
                    turns,
                    check: None,
                },
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_conversation() -> (Store, i64, i64) {
        let store =
            Store::from_connection(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let bot = store
            .create_bot(&crate::store::NewBot {
                name: "Ada".to_owned(),
                title: String::new(),
                instructions: String::new(),
                avatar: crowbot_protocol::Avatar {
                    color: "#3b82f6".to_owned(),
                    shape: crowbot_protocol::MascotShape::Smooth,
                },
                provider: "claude".to_owned(),
                model: None,
                effort: None,
                permission_level: crowbot_protocol::PermissionLevel::AskFirst,
                tool_call_limit: None,
                workspace: "/".to_owned(),
            })
            .unwrap();
        (store, bot.bot.id, bot.current_conversation_id)
    }

    #[test]
    fn a_goal_set_again_is_a_new_goal_and_turns_its_switch_on() {
        let (store, bot, conversation) = store_with_conversation();
        let mut settings = store.harness_settings(bot).unwrap();
        settings.switches.goal = false;
        store.set_harness_settings(bot, &settings).unwrap();
        assert!(store.set_goal(conversation, bot, "ship", &[]).unwrap());
        let first = store.goal(conversation).unwrap().unwrap();
        assert_eq!(first.goal.state, GoalState::Active);
        assert_eq!(first.goal.turn_limit, GOAL_TURN_LIMIT);
        assert!(store.harness_settings(bot).unwrap().switches.goal);
        assert_eq!(store.count_goal_turn(first.id).unwrap(), 1);
        let checks = vec!["cargo test".to_owned()];
        assert!(
            !store
                .set_goal(conversation, bot, "ship it", &checks)
                .unwrap()
        );
        let second = store.goal(conversation).unwrap().unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(second.goal.turns, 0);
        assert_eq!(second.goal.checks, checks);
    }

    #[test]
    fn a_verdict_is_read_once_and_only_for_an_active_goal() {
        let (store, bot, conversation) = store_with_conversation();
        assert!(!store.set_goal_verdict(conversation, &Verdict::Met).unwrap());
        store.set_goal(conversation, bot, "ship", &[]).unwrap();
        let id = store.goal(conversation).unwrap().unwrap().id;
        let not_met = Verdict::NotMet("tests fail".to_owned());
        assert!(store.set_goal_verdict(conversation, &not_met).unwrap());
        assert_eq!(store.take_goal_verdict(id).unwrap(), Some(not_met));
        assert_eq!(store.take_goal_verdict(id).unwrap(), None);
        store.set_goal_state(id, GoalState::Paused).unwrap();
        assert!(!store.set_goal_verdict(conversation, &Verdict::Met).unwrap());
        assert!(store.resume_goal(conversation).unwrap());
        assert!(!store.resume_goal(conversation).unwrap());
    }

    #[test]
    fn a_check_s_failures_count_in_a_row_until_it_passes_or_the_goal_resumes() {
        let (store, bot, conversation) = store_with_conversation();
        store.set_goal(conversation, bot, "ship", &[]).unwrap();
        let id = store.goal(conversation).unwrap().unwrap().id;
        assert_eq!(store.record_check(id, 0, false).unwrap(), 1);
        assert_eq!(store.record_check(id, 0, false).unwrap(), 2);
        // A pass of another check leaves the streak as it was.
        assert_eq!(store.record_check(id, 1, true).unwrap(), 0);
        assert_eq!(store.record_check(id, 0, false).unwrap(), 3);
        assert_eq!(store.record_check(id, 0, true).unwrap(), 0);
        assert_eq!(store.record_check(id, 0, false).unwrap(), 1);
        // Another check that fails starts its own streak.
        assert_eq!(store.record_check(id, 1, false).unwrap(), 1);
        assert_eq!(store.record_check(id, 1, false).unwrap(), 2);
        store.set_goal_state(id, GoalState::Paused).unwrap();
        assert!(store.resume_goal(conversation).unwrap());
        assert_eq!(store.record_check(id, 1, false).unwrap(), 1);
    }

    #[test]
    fn a_goal_that_stops_takes_its_queued_messages_and_leaves_a_person_s() {
        let (store, bot, conversation) = store_with_conversation();
        store.set_goal(conversation, bot, "ship", &[]).unwrap();
        let id = store.goal(conversation).unwrap().unwrap().id;
        store
            .enqueue_from(conversation, "continue", TurnOrigin::Goal, None)
            .unwrap();
        store.enqueue(conversation, "mine").unwrap();
        store.set_goal_state(id, GoalState::Paused).unwrap();
        let queue = store.queue(conversation).unwrap();
        assert_eq!(queue.messages.len(), 1);
        assert_eq!(queue.messages[0].text, "mine");
        store.recover().unwrap();
        assert!(store.delete_goal(conversation).unwrap());
        assert!(store.goal(conversation).unwrap().is_none());
    }

    #[test]
    fn a_restart_pauses_an_active_goal_and_says_why() {
        let (store, bot, conversation) = store_with_conversation();
        store.set_goal(conversation, bot, "ship", &[]).unwrap();
        let id = store.goal(conversation).unwrap().unwrap().id;
        store.count_goal_turn(id).unwrap();
        store
            .enqueue_from(conversation, "continue", TurnOrigin::Goal, None)
            .unwrap();
        store.recover().unwrap();
        let goal = store.goal(conversation).unwrap().unwrap().goal;
        assert_eq!(goal.state, GoalState::Paused);
        assert!(store.queue(conversation).unwrap().messages.is_empty());
        let events = store.events_page(conversation, None, 10).unwrap().events;
        assert!(events.iter().any(|timed| timed.event
            == Event::GoalPaused {
                cause: GoalPause::DaemonRestarted,
                turns: 1,
                check: None,
            }));
    }
}
