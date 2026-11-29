//! Delegations (EP-009). A delegation is a conversation of its own, the
//! child, with a row that names the conversation that delegated to it, the
//! parent, until the parent is deleted. The child's goal waits in its queue
//! as a message of origin `Delegation`; its result goes back to the parent's
//! queue as one too, in the transaction that marks the delegation returned,
//! so that a result is given once.

use crowbot_protocol::{Event, HarnessSettings, Interruption, TurnOrigin};
use rusqlite::{OptionalExtension, Row, params};

use super::{Store, StoreError, now_ms, title_of};
use crate::delegation::{self, Outcome};

/// A delegation as the store keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationRow {
    pub child_conversation_id: i64,
    /// `None` once the parent conversation was deleted.
    pub parent_conversation_id: Option<i64>,
    pub parent_bot_id: i64,
    pub bot_id: i64,
    pub goal: String,
    /// The JSON schema of the value, as the call gave it.
    pub schema: Option<String>,
    pub running: bool,
    /// The value the child gave last, as JSON.
    pub value: Option<String>,
    /// The times the child was told its value did not fit.
    pub corrections: u32,
}

/// A delegation to store, which a person allowed.
#[derive(Debug, Clone)]
pub struct NewDelegation {
    pub parent_conversation_id: i64,
    pub parent_bot_id: i64,
    pub bot_id: i64,
    pub goal: String,
    pub schema: Option<String>,
    /// The message the child's first turn starts with.
    pub text: String,
}

const COLUMNS: &str = "d.conversation_id, d.parent_conversation_id, d.parent_bot_id, c.bot_id,
    d.goal, d.schema, d.state = 'running', d.value, d.corrections";

fn delegation_row(row: &Row<'_>) -> rusqlite::Result<DelegationRow> {
    Ok(DelegationRow {
        child_conversation_id: row.get(0)?,
        parent_conversation_id: row.get(1)?,
        parent_bot_id: row.get(2)?,
        bot_id: row.get(3)?,
        goal: row.get(4)?,
        schema: row.get(5)?,
        running: row.get(6)?,
        value: row.get(7)?,
        corrections: row.get(8)?,
    })
}

impl Store {
    /// The delegation the conversation is the child of, when it is one.
    pub fn delegation(&self, conversation_id: i64) -> Result<Option<DelegationRow>, StoreError> {
        let row = self
            .connection
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM delegations d
                     JOIN conversations c ON c.id = d.conversation_id
                     WHERE d.conversation_id = ?1"
                ),
                params![conversation_id],
                delegation_row,
            )
            .optional()?;
        Ok(row)
    }

    /// How many delegations of the conversation have not returned.
    pub fn running_children(&self, parent: i64) -> Result<usize, StoreError> {
        let count: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM delegations
             WHERE parent_conversation_id = ?1 AND state = 'running'",
            params![parent],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// The delegations of the bot's conversations that have not returned.
    pub fn running_delegations_of_bot(&self, bot_id: i64) -> Result<Vec<i64>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT d.conversation_id FROM delegations d
             JOIN conversations c ON c.id = d.conversation_id
             WHERE c.bot_id = ?1 AND d.state = 'running' ORDER BY d.conversation_id",
        )?;
        let children = statement
            .query_map(params![bot_id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(children)
    }

    /// Every conversation the conversation delegated to, returned or not.
    pub fn children(&self, parent: i64) -> Result<Vec<i64>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT conversation_id FROM delegations WHERE parent_conversation_id = ?1
             ORDER BY conversation_id",
        )?;
        let children = statement
            .query_map(params![parent], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(children)
    }

    /// Stores a delegation a person allowed: the child conversation, which
    /// is not its bot's current one, with the goal in its queue, and the
    /// `delegation` switch of both bots turned on, as the person's own act
    /// (decision D4). `None` means the child's bot does not exist.
    pub fn create_delegation(&self, new: &NewDelegation) -> Result<Option<i64>, StoreError> {
        let now = now_ms();
        let inserted = self.connection.execute(
            "INSERT INTO conversations (bot_id, provider, cwd, title, created_at_ms)
             SELECT id, provider, workspace, ?2, ?3 FROM bots WHERE id = ?1",
            params![new.bot_id, title_of(&new.goal), now],
        )?;
        if inserted == 0 {
            return Ok(None);
        }
        let child = self.connection.last_insert_rowid();
        self.connection.execute(
            "INSERT INTO delegations (conversation_id, parent_conversation_id, parent_bot_id,
                goal, schema, state, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
            params![
                child,
                new.parent_conversation_id,
                new.parent_bot_id,
                new.goal,
                new.schema,
                now
            ],
        )?;
        self.enqueue_from(child, &new.text, TurnOrigin::Delegation, None)?;
        for bot_id in [new.parent_bot_id, new.bot_id] {
            self.turn_delegation_switch_on(bot_id)?;
        }
        Ok(Some(child))
    }

    fn turn_delegation_switch_on(&self, bot_id: i64) -> Result<(), StoreError> {
        let mut settings: HarnessSettings = self.harness_settings(bot_id)?;
        if !settings.switches.delegation {
            settings.switches.delegation = true;
            self.set_harness_settings(bot_id, &settings)?;
        }
        Ok(())
    }

    /// Keeps the value a running delegation's child gave. `false` when the
    /// conversation is no delegation that waits for one.
    pub fn set_delegation_value(&self, child: i64, value: &str) -> Result<bool, StoreError> {
        let changed = self.connection.execute(
            "UPDATE delegations SET value = ?2 WHERE conversation_id = ?1 AND state = 'running'",
            params![child, value],
        )?;
        Ok(changed > 0)
    }

    /// Counts one more message that told the child its value did not fit.
    pub fn count_correction(&self, child: i64) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE delegations SET corrections = corrections + 1 WHERE conversation_id = ?1",
            params![child],
        )?;
        Ok(())
    }

    /// Marks a running delegation returned and puts its result in the
    /// parent's queue, both or neither. The parent that received it, or
    /// `None` when the delegation had already returned or its parent was
    /// deleted.
    pub fn return_delegation(
        &self,
        child: i64,
        outcome: &Outcome,
    ) -> Result<Option<i64>, StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        let parent = self.return_in_place(child, outcome)?;
        transaction.commit()?;
        Ok(parent)
    }

    fn return_in_place(&self, child: i64, outcome: &Outcome) -> Result<Option<i64>, StoreError> {
        let Some(row) = self.delegation(child)?.filter(|row| row.running) else {
            return Ok(None);
        };
        self.connection.execute(
            "UPDATE delegations SET state = 'returned', outcome = ?2, ended_at_ms = ?3
             WHERE conversation_id = ?1",
            params![child, outcome.name(), now_ms()],
        )?;
        let Some(parent) = row.parent_conversation_id else {
            return Ok(None);
        };
        let bot_name: String = self
            .connection
            .query_row(
                "SELECT name FROM bots WHERE id = ?1",
                params![row.bot_id],
                |found| found.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let text = delegation::return_text(&row, &bot_name, outcome);
        self.enqueue_from(parent, &text, TurnOrigin::Delegation, Some(child))?;
        Ok(Some(parent))
    }

    /// The text the agent wrote in the conversation's last turn.
    pub fn turn_reply(&self, conversation_id: i64) -> Result<String, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT payload FROM events
             WHERE conversation_id = ?1 AND kind = 'message_text' AND id > COALESCE(
                (SELECT MAX(id) FROM events WHERE conversation_id = ?1 AND kind = 'user_text'), 0)
             ORDER BY id",
        )?;
        let payloads = statement
            .query_map(params![conversation_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut reply = String::new();
        for payload in payloads {
            if let Event::MessageText(text) = serde_json::from_str(&payload)? {
                reply.push_str(&text);
            }
        }
        Ok(reply)
    }

    /// The delegations a daemon left running whose goal no longer waits in
    /// the child's queue: the goal's turn ran, and the daemon ended before
    /// the delegation returned, while the turn ran or once it had ended but
    /// before its return was stored. Each returns to its parent as
    /// interrupted by the restart. A goal still queued starts once a person
    /// resumes the queue. Called by `recover`, inside its transaction, once
    /// the turns left running are recorded as interrupted.
    pub(super) fn return_interrupted(&self) -> Result<(), StoreError> {
        let children: Vec<i64> = {
            let mut statement = self.connection.prepare(
                "SELECT d.conversation_id FROM delegations d
                 WHERE d.state = 'running' AND NOT EXISTS (
                    SELECT 1 FROM queue q
                    WHERE q.conversation_id = d.conversation_id AND q.origin = 'delegation')
                 ORDER BY d.conversation_id",
            )?;
            statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for child in children {
            let outcome = Outcome::Interrupted(Interruption::DaemonRestarted);
            self.return_in_place(child, &outcome)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewBot;

    fn new_bot(name: &str) -> NewBot {
        NewBot {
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
        }
    }

    fn store_with_bots() -> (Store, i64, i64) {
        let store =
            Store::from_connection(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let ada = store.create_bot(&new_bot("Ada")).unwrap().bot.id;
        let bea = store.create_bot(&new_bot("Bea")).unwrap().bot.id;
        (store, ada, bea)
    }

    fn delegate(store: &Store, parent: i64, parent_bot: i64, bot_id: i64) -> i64 {
        store
            .create_delegation(&NewDelegation {
                parent_conversation_id: parent,
                parent_bot_id: parent_bot,
                bot_id,
                goal: "Count the files".to_owned(),
                schema: None,
                text: "task".to_owned(),
            })
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_delegation_returns_once_to_its_parent_s_queue() {
        let (store, ada, bea) = store_with_bots();
        let parent = store.bot(ada).unwrap().unwrap().current_conversation_id;
        let child = delegate(&store, parent, ada, bea);
        let queued = store.queue(child).unwrap().messages;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].origin, TurnOrigin::Delegation);
        assert_eq!(store.running_children(parent).unwrap(), 1);
        assert_eq!(store.running_delegations_of_bot(bea).unwrap(), [child]);
        assert!(store.running_delegations_of_bot(ada).unwrap().is_empty());
        // The child is not its bot's current conversation.
        assert_ne!(
            store.bot(bea).unwrap().unwrap().current_conversation_id,
            child
        );
        for bot_id in [ada, bea] {
            assert!(store.harness_settings(bot_id).unwrap().switches.delegation);
        }
        let outcome = Outcome::Value("3".to_owned());
        assert_eq!(
            store.return_delegation(child, &outcome).unwrap(),
            Some(parent)
        );
        assert_eq!(store.return_delegation(child, &outcome).unwrap(), None);
        let returned = store.queue(parent).unwrap().messages;
        assert_eq!(returned.len(), 1);
        assert_eq!(returned[0].child_conversation_id, Some(child));
        assert_eq!(store.running_children(parent).unwrap(), 0);
        assert!(!store.set_delegation_value(child, "4").unwrap());
    }

    /// A daemon that ends after the goal's turn ended, before the
    /// delegation returned, leaves it to the next one: it returns once, and
    /// a goal still queued waits for its turn.
    #[test]
    fn a_restart_returns_each_delegation_whose_goal_ran() {
        let (store, ada, bea) = store_with_bots();
        let parent = store.bot(ada).unwrap().unwrap().current_conversation_id;
        let ended = delegate(&store, parent, ada, bea);
        let queued = delegate(&store, parent, ada, bea);
        store.start_queued(ended, None).unwrap().unwrap();
        store
            .append(
                ended,
                &Event::TurnEnded(crowbot_protocol::TurnEnd::Completed),
            )
            .unwrap();
        store.recover().unwrap();
        let returned = store.queue(parent).unwrap().messages;
        assert_eq!(returned.len(), 1, "{returned:?}");
        assert_eq!(returned[0].child_conversation_id, Some(ended));
        assert!(
            returned[0].text.contains("Crow Bot restarted while it ran"),
            "{}",
            returned[0].text
        );
        assert!(store.delegation(queued).unwrap().unwrap().running);
        store.recover().unwrap();
        assert_eq!(store.queue(parent).unwrap().messages.len(), 1);
    }

    #[test]
    fn the_children_of_a_deleted_parent_keep_their_rows_with_no_parent() {
        let (store, ada, bea) = store_with_bots();
        let parent = store.bot(ada).unwrap().unwrap().current_conversation_id;
        let child = delegate(&store, parent, ada, bea);
        let own = delegate(&store, parent, ada, ada);
        assert!(store.delete_bot(ada).unwrap());
        let row = store.delegation(child).unwrap().unwrap();
        assert_eq!(row.parent_conversation_id, None);
        assert_eq!(
            store
                .summary(child)
                .unwrap()
                .unwrap()
                .parent_conversation_id,
            None
        );
        assert!(store.delegation(own).unwrap().is_none());
        // A child whose parent is gone returns to nobody.
        assert_eq!(
            store.return_delegation(child, &Outcome::Stopped).unwrap(),
            None
        );
    }
}
