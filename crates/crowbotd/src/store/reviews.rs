//! The reviews of a bot's work (US-027): each one is a conversation of the
//! bot, with a row that names the conversation it reviewed and the last
//! event the review counts from. What counts toward the next review is read
//! from the stored events, so it survives a restart.

use crowbot_protocol::{Event, MemoryAuthor, MemoryChange, SkillAuthor, SkillChange};
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeSet;

use super::{Store, StoreError, now_ms};

/// What has run since the last review of each kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReviewDue {
    /// The tool calls since the last review of skills, or the last change
    /// of a skill the bot made.
    pub tool_calls: u32,
    /// The turns of a person since the last review of memory, or the last
    /// change of memory the bot made.
    pub user_turns: u32,
}

/// One review, as its row stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRow {
    pub reviewed_conversation_id: i64,
    /// The last event stored when the review started: the work it reads
    /// ends there.
    pub after_event_id: i64,
    pub skills: bool,
    pub memory: bool,
}

/// The conversations of a bot that are not reviews: the ones whose work a
/// review reads.
const WORK: &str =
    "c.bot_id = ?1 AND NOT EXISTS (SELECT 1 FROM reviews r WHERE r.conversation_id = c.id)";

/// A review `r` that ran its course: its turn completed, or a guard ended
/// it. A review a person's message stopped, or that failed, read nothing,
/// so the work it was given counts toward the next one, which reads it.
const RAN: &str = "EXISTS (SELECT 1 FROM events e WHERE e.conversation_id = r.conversation_id
    AND (e.kind = 'turn_interrupted' OR (e.kind = 'turn_ended' AND json_valid(e.payload)
        AND json_extract(e.payload, '$.data') = 'completed')))";

/// The reviews that count for one kind of review (`skills`, `memory`), or
/// every review.
fn of_kind(kind: Option<&str>) -> String {
    kind.map_or_else(String::new, |kind| format!("AND r.{kind} = 1"))
}

/// The mark of each work conversation `c` of the bot `?1`: the end of the
/// last span from 0 that a review of `kind` which ran read of it, or the
/// event `floor`, whichever is later. Every event of `c` up to its mark was
/// read; a later one was read only when a span holds it (`unread`).
fn marks(kind: Option<&str>, floor: &str) -> String {
    let kind = of_kind(kind);
    format!(
        "SELECT c.id AS conversation_id, MAX(COALESCE((SELECT MAX(m.until_event_id)
            FROM review_marks m JOIN reviews r ON r.conversation_id = m.review_id
            WHERE m.conversation_id = c.id AND m.from_event_id = 0 {kind} AND {RAN}), 0),
            {floor}) AS mark
         FROM conversations c WHERE {WORK}"
    )
}

/// The event `e`, past its conversation's mark `k`, is in no span that a
/// review of `kind` which ran read: a review left it out.
fn unread(kind: Option<&str>) -> String {
    let kind = of_kind(kind);
    format!(
        "e.id > k.mark AND NOT EXISTS (SELECT 1 FROM review_marks m
            JOIN reviews r ON r.conversation_id = m.review_id
            WHERE m.conversation_id = e.conversation_id AND m.from_event_id > 0
                AND e.id > m.from_event_id AND e.id <= m.until_event_id {kind} AND {RAN})"
    )
}

/// The events of a conversation a review read: every work event `e` with
/// `from_event_id < e <= until_event_id`. A span from 0 holds all the work
/// of the conversation up to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewMark {
    pub conversation_id: i64,
    pub from_event_id: i64,
    pub until_event_id: i64,
}

/// What a review changed, and the `MemoryChangeProposed` events of what it
/// proposed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReviewChanges {
    pub memory: Vec<MemoryChange>,
    pub skills: Vec<SkillChange>,
    pub proposals: Vec<Event>,
}

/// One event of the work a review reads.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkEvent {
    pub conversation_id: i64,
    pub event_id: i64,
    pub event: Event,
}

/// The work a review reads, oldest first, whether older work was left out
/// to fit, and the conversations that hold some of it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Work {
    pub events: Vec<WorkEvent>,
    pub left_out: bool,
    /// The conversations whose unread work goes back past `events`.
    pub cut: BTreeSet<i64>,
}

impl Store {
    /// What counts toward the next review of a bot.
    pub fn review_due(&self, bot_id: i64) -> Result<ReviewDue, StoreError> {
        let change_mark = |kind: &str| -> Result<i64, StoreError> {
            let mark = self.connection.query_row(
                "SELECT COALESCE(MAX(e.id), 0) FROM events e
                 JOIN conversations c ON c.id = e.conversation_id
                 WHERE c.bot_id = ?1 AND e.kind = ?2 AND json_valid(e.payload)
                    AND json_extract(e.payload, '$.data.author') IN ('bot', 'review')",
                params![bot_id, kind],
                |row| row.get(0),
            )?;
            Ok(mark)
        };
        let skills_change = change_mark("skill_changed")?;
        let memory_change = change_mark("memory_changed")?;
        // A tool call is counted once, however many events it started with.
        let tool_calls: i64 = self.connection.query_row(
            &format!(
                "WITH marks AS ({})
                 SELECT COUNT(DISTINCT e.conversation_id || ':' ||
                    COALESCE(json_extract(e.payload, '$.data.id'), e.id))
                 FROM events e JOIN marks k ON k.conversation_id = e.conversation_id
                 WHERE e.kind = 'tool_call_started' AND {} AND json_valid(e.payload)",
                marks(Some("skills"), "?2"),
                unread(Some("skills"))
            ),
            params![bot_id, skills_change],
            |row| row.get(0),
        )?;
        let user_turns: i64 = self.connection.query_row(
            &format!(
                "WITH marks AS ({})
                 SELECT COUNT(*) FROM events e JOIN marks k ON k.conversation_id = e.conversation_id
                 WHERE e.kind = 'user_text' AND {} AND json_valid(e.payload)
                    AND (json_type(e.payload, '$.data') != 'object'
                        OR COALESCE(json_extract(e.payload, '$.data.origin'), 'user') = 'user')",
                marks(Some("memory"), "?2"),
                unread(Some("memory"))
            ),
            params![bot_id, memory_change],
            |row| row.get(0),
        )?;
        Ok(ReviewDue {
            tool_calls: u32::try_from(tool_calls).unwrap_or(u32::MAX),
            user_turns: u32::try_from(user_turns).unwrap_or(u32::MAX),
        })
    }

    /// Whether a person's messages or a review wait in the queue of one of
    /// the bot's conversations.
    pub fn bot_has_queued(&self, bot_id: i64) -> Result<bool, StoreError> {
        let queued = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM queue q
                JOIN conversations c ON c.id = q.conversation_id WHERE c.bot_id = ?1)",
            params![bot_id],
            |row| row.get(0),
        )?;
        Ok(queued)
    }

    /// Starts the conversation of a review of `reviewed`, with its title. It
    /// is not the bot's current one. `None` means the conversation reviewed
    /// is gone.
    pub fn create_review(
        &self,
        reviewed: i64,
        skills: bool,
        memory: bool,
        title: &str,
    ) -> Result<Option<i64>, StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        let inserted = transaction.execute(
            "INSERT INTO conversations (bot_id, provider, cwd, title, created_at_ms)
             SELECT b.id, b.provider, b.workspace, ?2, ?3
             FROM conversations c JOIN bots b ON b.id = c.bot_id WHERE c.id = ?1",
            params![reviewed, title, now_ms()],
        )?;
        if inserted == 0 {
            return Ok(None);
        }
        let id = transaction.last_insert_rowid();
        transaction.execute(
            "INSERT INTO reviews (conversation_id, bot_id, reviewed_conversation_id,
                after_event_id, skills, memory, created_at_ms)
             SELECT ?1, bot_id, ?2, COALESCE((SELECT MAX(id) FROM events), 0), ?3, ?4, ?5
             FROM conversations WHERE id = ?1",
            params![id, reviewed, skills, memory, now_ms()],
        )?;
        transaction.commit()?;
        Ok(Some(id))
    }

    /// The last event stored, in any conversation.
    #[cfg(test)]
    pub fn max_event_id(&self) -> Result<i64, StoreError> {
        let id =
            self.connection
                .query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |row| {
                    row.get(0)
                })?;
        Ok(id)
    }

    /// The review a conversation holds, when it is one.
    pub fn review(&self, conversation_id: i64) -> Result<Option<ReviewRow>, StoreError> {
        let review = self
            .connection
            .query_row(
                "SELECT reviewed_conversation_id, after_event_id, skills, memory
                 FROM reviews WHERE conversation_id = ?1",
                params![conversation_id],
                |row| {
                    Ok(ReviewRow {
                        reviewed_conversation_id: row.get(0)?,
                        after_event_id: row.get(1)?,
                        skills: row.get(2)?,
                        memory: row.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(review)
    }

    /// The work a review reads: the messages and the tool calls of every
    /// work conversation of the bot, up to `until`, that no review which ran
    /// read. The newest are kept, up to the one whose `weight` brings their
    /// sum past `characters`; `left_out` says that older work remained, and
    /// `cut` names the conversations it belongs to.
    pub fn review_work(
        &self,
        bot_id: i64,
        until: i64,
        characters: usize,
        weight: impl Fn(&Event) -> usize,
    ) -> Result<Work, StoreError> {
        let mut statement = self.connection.prepare(&format!(
            "WITH marks AS ({})
             SELECT e.conversation_id, e.id, e.payload FROM events e
             JOIN marks k ON k.conversation_id = e.conversation_id
             WHERE {} AND e.id <= ?2
                AND e.kind IN ('user_text', 'message_text', 'tool_call_started', 'tool_call_updated')
             ORDER BY e.id DESC",
            marks(None, "0"),
            unread(None)
        ))?;
        let mut rows = statement.query(params![bot_id, until])?;
        let mut work = Work::default();
        let mut kept = 0;
        while let Some(row) = rows.next()? {
            if kept >= characters {
                // The rest is left out: only its conversation is read.
                work.left_out = true;
                work.cut.insert(row.get(0)?);
                continue;
            }
            let event: Event = serde_json::from_str(&row.get::<_, String>(2)?)?;
            kept += weight(&event);
            work.events.push(WorkEvent {
                conversation_id: row.get(0)?,
                event_id: row.get(1)?,
                event,
            });
        }
        work.events.reverse();
        Ok(work)
    }

    /// Records, for a review, the spans it read of each conversation.
    pub fn mark_review(&self, review: i64, marks: &[ReviewMark]) -> Result<(), StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        for mark in marks {
            transaction.execute(
                "INSERT OR REPLACE INTO review_marks
                    (review_id, conversation_id, from_event_id, until_event_id)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    review,
                    mark.conversation_id,
                    mark.from_event_id,
                    mark.until_event_id
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// The spans a review recorded, by conversation.
    #[cfg(test)]
    pub fn review_marks(&self, review: i64) -> Result<Vec<ReviewMark>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT conversation_id, from_event_id, until_event_id FROM review_marks
             WHERE review_id = ?1 ORDER BY conversation_id, from_event_id",
        )?;
        let marks = statement
            .query_map(params![review], |row| {
                Ok(ReviewMark {
                    conversation_id: row.get(0)?,
                    from_event_id: row.get(1)?,
                    until_event_id: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(marks)
    }

    /// What a review changed: the memory and the skills its agent changed,
    /// in its own conversation, and the changes of memory it proposed.
    pub fn review_changes(&self, review: i64) -> Result<ReviewChanges, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT payload FROM events
             WHERE conversation_id = ?1
                AND kind IN ('memory_changed', 'skill_changed', 'memory_change_proposed')
             ORDER BY id",
        )?;
        let payloads = statement
            .query_map(params![review], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut changes = ReviewChanges::default();
        for payload in payloads {
            match serde_json::from_str(&payload)? {
                Event::MemoryChanged {
                    author: MemoryAuthor::Review,
                    changes: memory,
                } => changes.memory.extend(memory),
                Event::SkillChanged {
                    author: SkillAuthor::Review,
                    changes: skills,
                } => changes.skills.extend(skills),
                proposed @ Event::MemoryChangeProposed { .. } => changes.proposals.push(proposed),
                _ => {}
            }
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crowbot_protocol::{SkillChangeKind, ToolStatus, TurnEnd, TurnOrigin, UserMessage};

    use super::*;
    use crate::review::{self, Focus};
    use crate::store::NewBot;

    fn new_bot(store: &Store, name: &str) -> (i64, i64) {
        let bot = store
            .create_bot(&NewBot {
                name: name.to_owned(),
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
        (bot.bot.id, bot.current_conversation_id)
    }

    fn store() -> (Store, i64, i64) {
        let store =
            Store::from_connection(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let (bot, work) = new_bot(&store, "Atlas");
        (store, bot, work)
    }

    fn call(store: &Store, conversation: i64, id: &str) {
        for status in [ToolStatus::InProgress, ToolStatus::Completed] {
            store
                .append(
                    conversation,
                    &Event::ToolCallStarted {
                        id: id.to_owned(),
                        title: "Read".to_owned(),
                        status: Some(status),
                        kind: None,
                        input: None,
                        effect: None,
                    },
                )
                .unwrap();
        }
    }

    fn skill_change(author: SkillAuthor) -> Event {
        Event::SkillChanged {
            author,
            changes: vec![SkillChange {
                name: "deploy".to_owned(),
                kind: SkillChangeKind::Created,
                old_hash: None,
                new_hash: Some("ab".to_owned()),
            }],
        }
    }

    /// Starts a review of the bot's work as the daemon does: its row, then
    /// its prompt read within `characters`, with the marks it holds stored.
    fn start_review(
        store: &Store,
        bot: i64,
        reviewed: i64,
        characters: usize,
    ) -> (i64, review::Reviewed) {
        let review = store
            .create_review(reviewed, true, true, "Review")
            .unwrap()
            .unwrap();
        let until = store.review(review).unwrap().unwrap().after_event_id;
        let work = store
            .review_work(bot, until, characters, review::weight)
            .unwrap();
        let focus = Focus {
            skills: true,
            memory: true,
        };
        let reviewed = review::prompt(focus, &HashMap::new(), &work);
        store.mark_review(review, &reviewed.marks).unwrap();
        (review, reviewed)
    }

    fn whole(conversation_id: i64, until_event_id: i64) -> ReviewMark {
        ReviewMark {
            conversation_id,
            from_event_id: 0,
            until_event_id,
        }
    }

    fn ran(store: &Store, review: i64) {
        store.append(review, &Event::user_text("review")).unwrap();
        store
            .append(review, &Event::TurnEnded(TurnEnd::Completed))
            .unwrap();
    }

    #[test]
    fn calls_and_turns_count_from_the_last_review_or_change_of_the_bot() {
        let (store, bot, work) = store();
        store.append(work, &Event::user_text("go")).unwrap();
        store
            .append(
                work,
                &Event::UserText(UserMessage::new("again").with_origin(TurnOrigin::Retry)),
            )
            .unwrap();
        call(&store, work, "a");
        call(&store, work, "b");
        assert_eq!(
            store.review_due(bot).unwrap(),
            ReviewDue {
                tool_calls: 2,
                user_turns: 1
            }
        );
        // A person's change of a skill is not a call of skill_manage.
        store
            .append(work, &skill_change(SkillAuthor::User))
            .unwrap();
        assert_eq!(store.review_due(bot).unwrap().tool_calls, 2);
        store.append(work, &skill_change(SkillAuthor::Bot)).unwrap();
        call(&store, work, "c");
        assert_eq!(store.review_due(bot).unwrap().tool_calls, 1);

        let review = store
            .create_review(work, true, false, "Review")
            .unwrap()
            .unwrap();
        assert_eq!(
            store.bot(bot).unwrap().unwrap().current_conversation_id,
            work
        );
        // What a review does is not work to review.
        call(&store, review, "d");
        store
            .append(review, &skill_change(SkillAuthor::Review))
            .unwrap();
        store
            .append(review, &Event::TurnEnded(TurnEnd::Completed))
            .unwrap();
        assert_eq!(
            store.review_due(bot).unwrap(),
            ReviewDue {
                tool_calls: 0,
                user_turns: 1
            }
        );
        let row = store.review(review).unwrap().unwrap();
        assert_eq!(row.reviewed_conversation_id, work);
        assert!(row.skills && !row.memory);
        assert_eq!(store.review(work).unwrap(), None);
        let changes = store.review_changes(review).unwrap();
        assert!(changes.memory.is_empty() && changes.proposals.is_empty());
        assert_eq!(changes.skills[0].name, "deploy");
    }

    #[test]
    fn a_review_stopped_or_failed_leaves_its_work_to_the_next_one() {
        let (store, bot, work) = store();
        for id in ["a", "b", "c"] {
            call(&store, work, id);
        }
        let ends = [
            Event::TurnEnded(TurnEnd::Cancelled),
            Event::TurnFailed {
                message: "gone".to_owned(),
                cause: None,
                provider: Some("claude".to_owned()),
            },
        ];
        for end in ends {
            let (review, reviewed) = start_review(&store, bot, work, 10_000);
            assert!(reviewed.text.contains("Tool call: Read"), "{end:?}");
            store.append(review, &Event::user_text("review")).unwrap();
            store.append(review, &end).unwrap();
            assert_eq!(
                store.review_due(bot).unwrap().tool_calls,
                3,
                "after {end:?}"
            );
        }
        // A review that ran to its end, even one a guard ended, read it.
        let (review, reviewed) = start_review(&store, bot, work, 10_000);
        assert!(reviewed.text.contains("Tool call: Read"));
        store.append(review, &Event::user_text("review")).unwrap();
        store
            .append(
                review,
                &Event::TurnInterrupted {
                    cause: crowbot_protocol::Interruption::BudgetExhausted,
                },
            )
            .unwrap();
        assert_eq!(store.review_due(bot).unwrap(), ReviewDue::default());
        let (_, next) = start_review(&store, bot, work, 10_000);
        assert!(!next.text.contains("Tool call: Read"), "{}", next.text);
    }

    #[test]
    fn the_work_a_review_reads_ends_where_it_started() {
        let (store, bot, work) = store();
        store.append(work, &Event::user_text("first")).unwrap();
        store
            .append(work, &Event::MessageText("done".to_owned()))
            .unwrap();
        let until = store.max_event_id().unwrap();
        store.append(work, &Event::user_text("later")).unwrap();
        let read = store
            .review_work(bot, until, 1_000, review::weight)
            .unwrap();
        assert_eq!(read.events.len(), 2);
        assert!(!read.left_out);
        let none = store.review_work(bot, 0, 1_000, review::weight).unwrap();
        assert_eq!(none, Work::default());
    }

    // US-016 of the parity PRD: a mark per conversation.

    #[test]
    fn a_review_reads_every_conversation_and_marks_each_at_the_last_event_it_held() {
        let (store, bot, first) = store();
        let second = store.new_conversation(bot).unwrap().unwrap().id;
        store.append(first, &Event::user_text("deploy")).unwrap();
        call(&store, first, "a");
        store.append(second, &Event::user_text("billing")).unwrap();
        call(&store, second, "b");
        let first_last = store.max_event_id().unwrap() - 3;
        let second_last = store.max_event_id().unwrap();
        assert_eq!(store.review_due(bot).unwrap().tool_calls, 2);

        let (review, reviewed) = start_review(&store, bot, second, 10_000);
        assert!(reviewed.text.contains("User:\ndeploy"), "{}", reviewed.text);
        assert!(
            reviewed.text.contains("User:\nbilling"),
            "{}",
            reviewed.text
        );
        assert_eq!(
            store.review_marks(review).unwrap(),
            [whole(first, first_last), whole(second, second_last)]
        );

        // Another bot's work while the review runs moves no mark of this one.
        let (_, other) = new_bot(&store, "Other");
        call(&store, other, "x");
        ran(&store, review);
        assert_eq!(store.review_due(bot).unwrap(), ReviewDue::default());
        assert_eq!(
            store.review_marks(review).unwrap(),
            [whole(first, first_last), whole(second, second_last)]
        );
        call(&store, first, "c");
        assert_eq!(store.review_due(bot).unwrap().tool_calls, 1);
    }

    #[test]
    fn work_left_out_of_a_review_is_in_the_next_one() {
        let (store, bot, first) = store();
        let second = store.new_conversation(bot).unwrap().unwrap().id;
        store
            .append(first, &Event::user_text(format!("old {}", "o".repeat(300))))
            .unwrap();
        call(&store, first, "a");
        store
            .append(
                second,
                &Event::user_text(format!("new {}", "n".repeat(300))),
            )
            .unwrap();
        call(&store, second, "b");

        // Room for the newest conversation alone.
        let (review, reviewed) = start_review(&store, bot, second, 300);
        assert!(reviewed.text.contains("User:\nnew"), "{}", reviewed.text);
        assert!(!reviewed.text.contains("User:\nold"));
        assert!(reviewed.text.contains("[Older work is left out.]"));
        assert_eq!(store.review_marks(review).unwrap().len(), 1);
        ran(&store, review);
        assert_eq!(store.review_due(bot).unwrap().tool_calls, 1);

        let (_, next) = start_review(&store, bot, second, 10_000);
        assert!(next.text.contains("User:\nold"), "{}", next.text);
        assert!(!next.text.contains("User:\nnew"));
    }

    #[test]
    fn older_work_left_out_of_a_conversation_read_in_part_is_in_the_next_review() {
        let (store, bot, first) = store();
        let second = store.new_conversation(bot).unwrap().unwrap().id;
        let text = |word: &str| Event::user_text(format!("{word} {}", "w".repeat(300)));
        store.append(first, &text("old-first")).unwrap();
        call(&store, first, "a");
        store.append(second, &text("second")).unwrap();
        store.append(first, &text("new-first")).unwrap();
        call(&store, first, "b");

        // Room for the two newest messages: the first conversation is read
        // in part, its oldest message left out.
        let (review, reviewed) = start_review(&store, bot, first, 600);
        assert!(
            reviewed.text.contains("User:\nnew-first"),
            "{}",
            reviewed.text
        );
        assert!(reviewed.text.contains("User:\nsecond"));
        assert!(!reviewed.text.contains("User:\nold-first"));
        let read_first: Vec<ReviewMark> = reviewed
            .marks
            .iter()
            .filter(|mark| mark.conversation_id == first)
            .copied()
            .collect();
        assert!(
            read_first.len() == 1 && read_first[0].from_event_id > 0,
            "{read_first:?}"
        );
        ran(&store, review);
        // The call left out still counts toward the next review.
        assert_eq!(store.review_due(bot).unwrap().tool_calls, 1);

        let (review, next) = start_review(&store, bot, first, 10_000);
        assert!(next.text.contains("User:\nold-first"), "{}", next.text);
        assert!(next.text.contains("Tool call: Read"));
        assert!(!next.text.contains("User:\nnew-first"), "{}", next.text);
        assert!(!next.text.contains("User:\nsecond"));
        ran(&store, review);
        assert_eq!(store.review_due(bot).unwrap(), ReviewDue::default());
        let (_, last) = start_review(&store, bot, first, 10_000);
        assert!(last.marks.is_empty(), "{}", last.text);
    }

    #[test]
    fn a_version_19_database_keeps_the_marks_of_its_reviews() {
        let (store, bot, first) = store();
        let second = store.new_conversation(bot).unwrap().unwrap().id;
        call(&store, first, "a");
        call(&store, second, "b");
        for kinds in [(true, false), (false, true)] {
            let review = store
                .create_review(first, kinds.0, kinds.1, "Review")
                .unwrap()
                .unwrap();
            ran(&store, review);
        }
        store.append(first, &Event::user_text("after")).unwrap();
        call(&store, second, "c");
        call(&store, first, "d");
        // As a daemon of schema 19 counted: from the last event stored when
        // each review started, in every conversation.
        let due = ReviewDue {
            tool_calls: 2,
            user_turns: 1,
        };
        // The database as a daemon of schema 19 left it.
        store
            .connection
            .execute_batch(
                "DROP TABLE review_marks; DROP TABLE memory_proposals;
                 ALTER TABLE goals DROP COLUMN failing_check;
                 ALTER TABLE goals DROP COLUMN check_failures;
                 DROP TABLE checkpoint_pruned;
                 ALTER TABLE routines DROP COLUMN hold_until_ms;
                 PRAGMA user_version = 19;",
            )
            .unwrap();
        assert_eq!(store.review_due(bot).ok(), None);
        store.migrate().unwrap();
        assert_eq!(store.review_due(bot).unwrap(), due);
    }
}
