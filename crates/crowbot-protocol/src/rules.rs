use serde::{Deserialize, Serialize};

/// The longest program name a rule can hold, in bytes.
pub const RULE_PROGRAM_BYTES: usize = 200;
/// The most leading arguments a rule can hold.
pub const RULE_ARGUMENTS: usize = 32;
/// The longest argument a rule can hold, in bytes.
pub const RULE_ARGUMENT_BYTES: usize = 1_000;

/// What a rule does to a command it matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    /// Declined at once, on any level.
    Refuse,
    /// Retired: no request is answered by it, and the daemon refuses a new
    /// one. Stored ones stay readable and deletable, so this kind stays.
    Allow,
}

/// A rule a person gave one bot: a program and the arguments a command
/// starts with. Only a client message writes one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRule {
    pub id: i64,
    pub bot_id: i64,
    pub kind: RuleKind,
    pub program: String,
    pub args: Vec<String>,
    pub created_at_ms: i64,
    /// The rule no longer applies: every allow rule, which the daemon
    /// keeps as its owner's data but never reads.
    #[serde(default)]
    pub retired: bool,
}

/// The one simple command the daemon read in a request that waits, which a
/// person may make a rule of for the bot. A request that is opaque or cut
/// carries none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleCommand {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Whether an allow rule of this command would answer the request.
    /// Allow rules are retired, so the daemon sends false; the field stays
    /// so stored events keep reading. A refuse rule of it always would.
    #[serde(default)]
    pub allowable: bool,
}

/// What a client gives to create a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleDraft {
    pub kind: RuleKind,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}
