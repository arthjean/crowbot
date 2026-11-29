//! The figures of delegation (EP-009). The daemon's tests read this file
//! too, so that a figure lives in one place.

/// How deep delegation goes: a delegated conversation does not delegate
/// (Hermes Agent's `MAX_DEPTH`).
pub const DELEGATION_DEPTH: usize = 1;
/// How many delegated conversations of one conversation may run at once
/// (Hermes Agent's `MAX_CONCURRENT_CHILDREN`).
pub const RUNNING_CHILDREN: usize = 10;
/// The goal, the context, and the schema of one call, in bytes: together
/// with the lines around them, what a person reads fits in one approval.
pub const GOAL_BYTES: usize = 2 << 10;
pub const CONTEXT_BYTES: usize = 8 << 10;
pub const SCHEMA_BYTES: usize = 4 << 10;
/// The value a delegated conversation gives back, as JSON, in bytes.
pub const VALUE_BYTES: usize = 32 << 10;
/// The last message of a delegated conversation that gave no value, as
/// the conversation that delegated receives it, in characters.
pub const REPLY_CHARACTERS: usize = 32_000;
/// The times a delegated conversation whose value did not fit its schema is
/// told why and may give another one.
pub const CORRECTIONS: u32 = 1;
/// How the message of a delegated task opens, and the line its task follows.
pub const DELEGATION_OPENING: &str =
    "This is a task another conversation of Crow Bot delegated to you.";
pub const DELEGATION_TASK: &str = "The task:";
/// How the message that asks a delegated conversation for a value that fits
/// its schema opens.
pub const DELEGATION_CORRECTION: &str = "The value you gave delegation_result does not fit the schema of the conversation that delegated to you.";
/// How the message that brings a result back opens.
pub const DELEGATION_RETURN: &str = "A conversation you delegated to has ended.";
