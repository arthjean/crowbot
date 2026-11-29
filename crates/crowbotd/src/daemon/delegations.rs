//! Delegations as the daemon runs them: the start of a child that a person
//! allowed, the return of its result to the parent's queue, and the stop of
//! a conversation with every conversation it delegated to.

use std::collections::HashSet;
use std::sync::Arc;

use crowbot_protocol::ServerMessage;

use super::Daemon;
use crate::conversation::Command;
use crate::delegation::Outcome;
use crate::store::StoreError;

impl Daemon {
    /// A person allowed a delegation: every attached client learns of the
    /// child and of the switches it turned on, and the child starts its goal.
    pub fn delegation_started(self: &Arc<Self>, parent_bot_id: i64, child: i64) {
        let read = self.store.with(|store| {
            let Some(row) = store.delegation(child)? else {
                return Ok(None);
            };
            let mut settings = Vec::new();
            for bot_id in [parent_bot_id, row.bot_id] {
                settings.push((bot_id, store.harness_settings(bot_id)?));
            }
            Ok::<_, StoreError>(Some((row.bot_id, settings)))
        });
        let (bot_id, settings) = match read {
            Ok(Some(read)) => read,
            Ok(None) => return,
            Err(error) => {
                eprintln!("[crowbotd] delegation {child}: cannot read it: {error}");
                return;
            }
        };
        self.publish_conversation(child);
        {
            let mut state = self.state();
            for (bot_id, settings) in settings {
                state.broadcast(&ServerMessage::HarnessSettings { bot_id, settings });
            }
        }
        self.publish_bot(bot_id);
        match self.conversation(child) {
            Ok(handle) => handle.send(Command::QueueArrived),
            Err(message) => self.return_delegation(
                child,
                &Outcome::Failed {
                    message,
                    cause: None,
                },
            ),
        }
    }

    /// The daemon was told to stop: the conversations close for that.
    pub fn stopping(&self) -> bool {
        self.state().stopping
    }

    /// A message arrived in the conversation's queue: it starts when no
    /// turn runs there and the queue is not paused.
    pub fn queue_arrived(self: &Arc<Self>, conversation_id: i64) {
        match self.conversation(conversation_id) {
            Ok(handle) => handle.send(Command::QueueArrived),
            Err(message) => {
                eprintln!(
                    "[crowbotd] conversation {conversation_id}: a queued message waits: {message}"
                );
            }
        }
    }

    /// Ends a delegation that runs: its result goes to the parent's queue,
    /// once, and the parent starts it when it can.
    pub fn return_delegation(self: &Arc<Self>, child: i64, outcome: &Outcome) {
        match self
            .store
            .with(|store| store.return_delegation(child, outcome))
        {
            Ok(Some(parent)) => self.queue_arrived(parent),
            Ok(None) => {}
            Err(error) => {
                eprintln!("[crowbotd] delegation {child}: cannot return its result: {error}");
            }
        }
    }

    /// The conversations of a bot are about to be removed, with no turn
    /// running: each delegation of them that has not returned tells its
    /// parent, which would otherwise wait for it.
    pub fn return_removed(self: &Arc<Self>, bot_id: i64, message: &str) {
        let children = match self
            .store
            .with(|store| store.running_delegations_of_bot(bot_id))
        {
            Ok(children) => children,
            Err(error) => {
                eprintln!("[crowbotd] bot {bot_id}: cannot read its delegations: {error}");
                return;
            }
        };
        for child in children {
            self.return_delegation(
                child,
                &Outcome::Failed {
                    message: message.to_owned(),
                    cause: None,
                },
            );
        }
    }

    /// Stops the conversation and every conversation it delegated to, and
    /// what they delegated in turn: each running turn stops, its waiting
    /// requests close as cancelled, and each queue holds what arrives next
    /// for a person.
    pub fn stop_tree(self: &Arc<Self>, conversation_id: i64) -> Result<(), String> {
        let root = self.conversation(conversation_id)?;
        root.send(Command::StopTree);
        let mut seen = HashSet::from([conversation_id]);
        let mut waiting = vec![conversation_id];
        while let Some(parent) = waiting.pop() {
            let children = self
                .store
                .with(|store| store.children(parent))
                .map_err(|error| error.to_string())?;
            for child in children {
                if !seen.insert(child) {
                    continue;
                }
                waiting.push(child);
                // The queue pauses in the database before the task is
                // looked up: a child whose task starts meanwhile reads it
                // paused, and does not start its goal.
                self.store
                    .with(|store| {
                        if store.queue(child)?.messages.is_empty() {
                            return Ok(());
                        }
                        store.set_queue_paused(child, true)
                    })
                    .map_err(|error: StoreError| error.to_string())?;
                let handle = self.state().conversations.get(&child).cloned();
                if let Some(handle) = handle {
                    handle.send(Command::StopTree);
                }
            }
        }
        Ok(())
    }
}
