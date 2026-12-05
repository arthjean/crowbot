//! The changes of memory a review proposed (EP-006 of the parity PRD): a
//! batch of the `memory` tool that corrected or retired an entry was checked
//! as if it applied, then kept whole as a row of `memory_proposals` until a
//! person accepted or declined it. A review now applies such a batch itself
//! (EP-003 of the autonomy PRD), so no proposal is made any more; the ones
//! stored before stay listed and resolvable (TD9). A proposal that names an
//! entry retired or corrected since is stale.

use crowbot_protocol::{Event, MemoryOperation, MemoryProposal};
use rusqlite::{OptionalExtension, params};

use super::{MemoryWriter, Store, StoreError, now_ms};

const PENDING: &str = "pending";
const ACCEPTED: &str = "accepted";
const DECLINED: &str = "declined";
const STALE: &str = "stale";

impl Store {
    /// Keeps a batch of a review as a proposal, once it would apply as it
    /// stands: a batch that would be refused is refused now, and nothing is
    /// kept. An added entry with no source is grounded by the writer's.
    /// Only the tests make one now, standing for a proposal stored before.
    #[cfg(test)]
    pub fn propose_memory(
        &self,
        writer: &MemoryWriter,
        review_id: i64,
        conversation_id: i64,
        operations: &[MemoryOperation],
    ) -> Result<MemoryProposal, StoreError> {
        let operations: Vec<MemoryOperation> = operations
            .iter()
            .cloned()
            .map(|operation| match operation {
                MemoryOperation::Add {
                    scope,
                    text,
                    core,
                    source_event_id: None,
                } => MemoryOperation::Add {
                    scope,
                    text,
                    core,
                    source_event_id: writer.default_source,
                },
                other => other,
            })
            .collect();
        self.connection.execute_batch("SAVEPOINT propose_memory")?;
        let tried = self.change_memory(writer, &operations);
        self.connection
            .execute_batch("ROLLBACK TO propose_memory; RELEASE propose_memory")?;
        tried?;
        let created_at_ms = now_ms();
        self.connection.execute(
            "INSERT INTO memory_proposals
                (bot_id, review_id, conversation_id, operations, state, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                writer.bot_id,
                review_id,
                conversation_id,
                serde_json::to_string(&operations)?,
                PENDING,
                created_at_ms
            ],
        )?;
        Ok(MemoryProposal {
            id: self.connection.last_insert_rowid(),
            review_conversation_id: review_id,
            conversation_id,
            operations,
            created_at_ms,
        })
    }

    /// The proposals of a bot that wait for a person, the oldest first.
    pub fn memory_proposals(&self, bot_id: i64) -> Result<Vec<MemoryProposal>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT id, review_id, conversation_id, operations, created_at_ms
             FROM memory_proposals WHERE bot_id = ?1 AND state = ?2 ORDER BY id",
        )?;
        let rows = statement
            .query_map(params![bot_id, PENDING], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(
                |(id, review_conversation_id, conversation_id, operations, created_at_ms)| {
                    Ok(MemoryProposal {
                        id,
                        review_conversation_id,
                        conversation_id,
                        operations: serde_json::from_str(&operations)?,
                        created_at_ms,
                    })
                },
            )
            .collect()
    }

    /// The operations of a proposal of the bot that waits for a person, or
    /// the refusal that names why it cannot be resolved.
    fn pending_proposal(
        &self,
        bot_id: i64,
        proposal_id: i64,
    ) -> Result<Vec<MemoryOperation>, StoreError> {
        let row: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT state, operations FROM memory_proposals WHERE id = ?1 AND bot_id = ?2",
                params![proposal_id, bot_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match row {
            None => Err(StoreError::Refused(format!(
                "Proposal {proposal_id} does not exist."
            ))),
            Some((state, _)) if state != PENDING => Err(StoreError::Refused(format!(
                "Proposal {proposal_id} was already resolved: it is {state}."
            ))),
            Some((_, operations)) => Ok(serde_json::from_str(&operations)?),
        }
    }

    fn resolve_proposal(&self, proposal_id: i64, state: &str) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE memory_proposals SET state = ?2, resolved_at_ms = ?3 WHERE id = ?1",
            params![proposal_id, state, now_ms()],
        )?;
        Ok(())
    }

    /// Applies a proposal whole, with the event that records it in the
    /// conversation, and resolves it, in one transaction. A proposal that
    /// names an entry no longer active is refused, with the entry named, and
    /// marked stale.
    pub fn accept_proposal(
        &self,
        conversation_id: i64,
        writer: &MemoryWriter,
        proposal_id: i64,
    ) -> Result<Option<Event>, StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        let operations = self.pending_proposal(writer.bot_id, proposal_id)?;
        for operation in &operations {
            let (MemoryOperation::Correct { id, .. } | MemoryOperation::Retire { id }) = operation
            else {
                continue;
            };
            let active = self
                .connection
                .query_row(
                    "SELECT 1 FROM memory WHERE id = ?1 AND retired_at_ms IS NULL",
                    params![id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !active {
                self.resolve_proposal(proposal_id, STALE)?;
                transaction.commit()?;
                return Err(StoreError::Refused(format!(
                    "Entry #{id} was retired or corrected since the review proposed this change: proposal {proposal_id} is stale."
                )));
            }
        }
        let results = self.change_memory(writer, &operations)?;
        let event = crate::memory::changed(writer.author, &results);
        if let Some(event) = &event {
            self.append(conversation_id, event)?;
        }
        self.resolve_proposal(proposal_id, ACCEPTED)?;
        transaction.commit()?;
        Ok(event)
    }

    /// Declines a proposal of the bot: no entry changes.
    pub fn decline_proposal(&self, bot_id: i64, proposal_id: i64) -> Result<(), StoreError> {
        self.pending_proposal(bot_id, proposal_id)?;
        self.resolve_proposal(proposal_id, DECLINED)
    }
}

#[cfg(test)]
mod tests {
    use crowbot_protocol::{MemoryAuthor, MemoryChangeKind, MemoryScope};

    use super::*;
    use crate::store::NewBot;

    fn store() -> (Store, i64, i64) {
        let store =
            Store::from_connection(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let bot = store
            .create_bot(&NewBot {
                name: "Atlas".to_owned(),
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

    fn writer(bot_id: i64, author: MemoryAuthor) -> MemoryWriter {
        MemoryWriter {
            author,
            bot_id,
            default_source: None,
        }
    }

    fn add(text: &str) -> MemoryOperation {
        MemoryOperation::Add {
            scope: MemoryScope::Bot,
            text: text.to_owned(),
            core: false,
            source_event_id: None,
        }
    }

    fn entry_ids(store: &Store, bot: i64) -> Vec<i64> {
        store
            .memory(bot)
            .unwrap()
            .iter()
            .map(|entry| entry.id)
            .collect()
    }

    #[test]
    fn a_proposal_changes_nothing_until_a_person_accepts_it() {
        let (store, bot, work) = store();
        store
            .change_memory(
                &writer(bot, MemoryAuthor::User),
                &[add("Deploys on Friday.")],
            )
            .unwrap();
        let kept = entry_ids(&store, bot)[0];
        let review = writer(bot, MemoryAuthor::Review);
        let batch = [add("Uses fish."), MemoryOperation::Retire { id: kept }];
        let proposal = store.propose_memory(&review, 99, work, &batch).unwrap();
        assert_eq!(entry_ids(&store, bot), [kept]);
        assert_eq!(
            store.memory_proposals(bot).unwrap(),
            std::slice::from_ref(&proposal)
        );

        let event = store
            .accept_proposal(work, &review, proposal.id)
            .unwrap()
            .unwrap();
        let Event::MemoryChanged { author, changes } = event else {
            panic!()
        };
        assert_eq!(author, MemoryAuthor::Review);
        assert_eq!(changes[1].kind, MemoryChangeKind::Retired);
        assert_eq!(store.memory(bot).unwrap()[0].text, "Uses fish.");
        assert!(store.memory_proposals(bot).unwrap().is_empty());
        let again = store.accept_proposal(work, &review, proposal.id);
        assert!(
            matches!(&again, Err(StoreError::Refused(message)) if message.contains("already resolved")),
            "{again:?}"
        );
    }

    #[test]
    fn a_batch_that_would_be_refused_is_not_kept() {
        let (store, bot, work) = store();
        let review = writer(bot, MemoryAuthor::Review);
        let refused =
            store.propose_memory(&review, 99, work, &[MemoryOperation::Retire { id: 404 }]);
        assert!(
            matches!(refused, Err(StoreError::Refused(_))),
            "{refused:?}"
        );
        assert!(store.memory_proposals(bot).unwrap().is_empty());
    }

    #[test]
    fn a_proposal_on_an_entry_changed_since_is_stale_and_a_declined_one_changes_nothing() {
        let (store, bot, work) = store();
        let person = writer(bot, MemoryAuthor::User);
        store
            .change_memory(&person, &[add("Lives in Lyon."), add("Drinks tea.")])
            .unwrap();
        let ids = entry_ids(&store, bot);
        let review = writer(bot, MemoryAuthor::Review);
        let first = store
            .propose_memory(&review, 99, work, &[MemoryOperation::Retire { id: ids[0] }])
            .unwrap();
        let second = store
            .propose_memory(&review, 99, work, &[MemoryOperation::Retire { id: ids[1] }])
            .unwrap();
        store
            .change_memory(&person, &[MemoryOperation::Retire { id: ids[0] }])
            .unwrap();
        let stale = store.accept_proposal(work, &review, first.id);
        assert!(
            matches!(&stale, Err(StoreError::Refused(message))
                if message.contains(&format!("Entry #{}", ids[0])) && message.contains("stale")),
            "{stale:?}"
        );
        assert_eq!(
            store.memory_proposals(bot).unwrap(),
            std::slice::from_ref(&second)
        );

        store.decline_proposal(bot, second.id).unwrap();
        assert_eq!(entry_ids(&store, bot), [ids[1]]);
        assert!(store.memory_proposals(bot).unwrap().is_empty());
        let missing = store.decline_proposal(bot, 404);
        assert!(
            matches!(&missing, Err(StoreError::Refused(message)) if message.contains("404")),
            "{missing:?}"
        );
    }
}
