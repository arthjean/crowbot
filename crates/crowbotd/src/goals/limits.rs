//! The figures and the words of goals (EP-010). The daemon's tests read
//! this file too, so that a figure lives in one place.

use std::time::Duration;

/// The turns a goal works through before the daemon pauses it (Hermes
/// Agent's `DEFAULT_MAX_TURNS`).
pub const GOAL_TURN_LIMIT: u32 = 20;
/// The times in a row one check may fail again after its first failure
/// before the daemon pauses the goal: its fourth failure in a row pauses it
/// (Hermes Agent's `DEFAULT_GATE_MAX_RETRIES`).
pub const GOAL_CHECK_FAILURES: u32 = 3;
/// The checks one goal may hold.
pub const GOAL_CHECKS: usize = 10;
/// The text of a goal, in bytes.
pub const GOAL_TEXT_BYTES: usize = 8 << 10;
/// One check command, in bytes: what a person reads in its approval.
pub const CHECK_COMMAND_BYTES: usize = 2 << 10;
/// The reason the bot gives with `not_met`, in bytes.
pub const REASON_BYTES: usize = 2 << 10;
/// How long one check may run before the daemon ends it (Hermes Agent's
/// `DEFAULT_GATE_TIMEOUT_SECONDS`).
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(300);
/// The end of a check's output that comes back to the bot, in characters
/// (Hermes Agent's `_GATE_OUTPUT_TAIL_CHARS`).
pub const CHECK_OUTPUT_CHARACTERS: usize = 3_000;
/// What the daemon reads of each output stream of a check, in bytes.
pub const CHECK_READ_BYTES: usize = 1 << 20;
/// How every message the daemon sends for a goal opens, and the line its
/// goal follows, at its end.
pub const GOAL_OPENING: &str =
    "Crow Bot sends this message on its own, for the goal a person set on this conversation.";
pub const GOAL_TEXT: &str = "The goal:";
/// How the message that asks a bot to verify its edits opens.
pub const VERIFICATION_REMINDER: &str = "Crow Bot sends this message on its own, once: your last turn edited files and ran nothing after its last edit.";
/// The extensions and the names of files whose edit needs no run to verify
/// (Hermes Agent's `_NON_CODE_VERIFY_EXTENSIONS` and
/// `_NON_CODE_VERIFY_FILENAMES`), compared in lowercase.
pub const NON_CODE_EXTENSIONS: &[&str] = &[
    "md", "markdown", "mdx", "rst", "txt", "text", "adoc", "asciidoc", "org", "log", "csv", "tsv",
];
pub const NON_CODE_NAMES: &[&str] = &[
    "license",
    "licence",
    "notice",
    "authors",
    "contributors",
    "changelog",
    "codeowners",
];
