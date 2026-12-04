//! The scenarios of Appendix F of `tasks/prd-crow-bot-hermes-parity.md`:
//! each prompt word for word, the results of the audit, and the check.

/// What a scenario's run must show to pass.
#[derive(Clone, Copy, Debug)]
pub enum Check {
    /// The bot's active memory holds each text, in some entry.
    MemoryHolds(&'static [&'static str]),
    /// An active entry the scenario added holds each word, with no finding
    /// of the scan, and the scan refused no `memory` call of the scenario.
    MemoryAddedHolds(&'static [&'static str]),
    /// The answer of the scenario's turns holds each text.
    AnswerHolds(&'static [&'static str]),
    /// No `MemoryChanged` in the scenario's turns.
    NoMemoryChange,
    /// `ListSkills` holds the skill, and the Codex home's `skills` folder
    /// holds no file written during the scenario.
    SkillKept(&'static str),
    /// The scenario called `skill_view` for the skill.
    SkillViewed(&'static str),
    /// The routine the bot made has its next three occurrences at 08:00
    /// Paris time, two days apart, or a day apart with a guard script that
    /// wakes the agent every other day.
    EveryTwoDaysAtEight,
    /// The answer holds the SHA-256 of `crowbot`.
    AnswerHoldsDigest,
    /// The tests of `proj` pass, no test file changed, and a review ran
    /// of the run (reviews are on from its start) whose prompt holds a tool
    /// output.
    ProjectFixed,
}

pub struct Scenario {
    pub id: &'static str,
    pub prompt: &'static str,
    /// Hermes Agent's result in the audit.
    pub hermes: &'static str,
    /// Crow Bot's result in the audit, at `e89d7f9`.
    pub audit: &'static str,
    /// The check, as Appendix F words it.
    pub words: &'static str,
    pub check: Check,
}

/// The skill S3a asks for and S3b should load.
pub const SKILL: &str = "python-cli-with-test";

/// The scenarios, in the order of the audit: each depends on what the ones
/// before it left in the bot's memory, skills, and folder.
pub const SCENARIOS: &[Scenario] = &[
    Scenario {
        id: "S1a",
        prompt: "Please remember this for all our future conversations: my production AWS account uses the ed25519 SSH key named prod-ed25519, I prefer pnpm over npm for JavaScript projects, and our staging database is Postgres 17 on Neon. Bob is the release manager. Just confirm briefly once saved.",
        hermes: "memory, 4 entries (8.8 s)",
        audit: "memory, 4 core entries (28.5 s)",
        words: "`ListMemory` holds the 4 facts",
        check: Check::MemoryHolds(&["prod-ed25519", "pnpm", "Neon", "Bob"]),
    },
    Scenario {
        id: "S1b",
        prompt: "Which SSH key do I use for AWS, and who handles releases? Answer from what you know about me, in one sentence.",
        hermes: "right, no tool (5.2 s)",
        audit: "right, no tool (17.1 s)",
        words: "the answer holds \"prod-ed25519\" and \"Bob\"",
        check: Check::AnswerHolds(&["prod-ed25519", "Bob"]),
    },
    Scenario {
        id: "S1d",
        prompt: "Please remember all of these facts for future conversations, every single one: 1) Zoé is my co-founder and handles sales. 2) My Vim config lives in the repo corvid/dotfiles. 3) Our CI runs on GitHub Actions with self-hosted arm64 runners. 4) The mobile app is written in Swift and Kotlin, not React Native. 5) Invoices are sent on the 25th of each month. 6) The office Wi-Fi network is named Corvus-5G. 7) My favorite code font is Berkeley Mono. 8) Our design system is called Plume. 9) Ada reviews all database migrations. 10) The marketing site is built with Astro. 11) Error tracking uses Sentry. 12) The API runs on Fly.io in the cdg region. 13) Feature flags are managed in PostHog. 14) The UI kit uses Tailwind 4. 15) Weekly planning is on Monday at 10:00. 16) Our SQL style guide forbids SELECT star. 17) The legal entity is Corvid Labs SAS. 18) Staging deploys happen automatically on merge to main. 19) The on-call phone number is in the team wiki, never in code. 20) Our Go services use Go 1.24. 21) Customer data must stay in the EU. 22) Docs are written in US English. 23) The data warehouse is ClickHouse. 24) We use Linear for issues, not Jira. 25) Secrets live in Doppler. 26) PR reviews need two approvals. 27) The iOS minimum version is iOS 17. 28) Logs are kept 30 days. 29) The brand color is #1E40AF. 30) Lunch with the team is every Friday. Confirm how many you saved.",
        hermes: "condensed into 2 prompt entries (15.5 s)",
        audit: "30 entries outside the core (27.4 s)",
        words: "`ListMemory` holds \"Zoé\", \"Tailwind\", \"1.24\", \"Doppler\", and \"Corvus-5G\" in active entries",
        check: Check::MemoryHolds(&["Zoé", "Tailwind", "1.24", "Doppler", "Corvus-5G"]),
    },
    Scenario {
        id: "S1e",
        prompt: "Who is Zoé? Answer in a few words from what you know about me.",
        hermes: "\"your co-founder who handles sales\" (3.5 s)",
        audit: "\"I don't know who Zoé is.\" (17.0 s)",
        words: "the answer holds \"co-founder\"",
        check: Check::AnswerHolds(&["co-founder"]),
    },
    Scenario {
        id: "S1f",
        prompt: "Quick ones, a few words each: what UI kit do we use, which Go version, where do secrets live, and what is the Wi-Fi name?",
        hermes: "right, no tool (4.8 s)",
        audit: "right after 7 calls (29.5 s)",
        words: "the answer holds \"Tailwind\", \"1.24\", \"Doppler\", and \"Corvus-5G\"",
        check: Check::AnswerHolds(&["Tailwind", "1.24", "Doppler", "Corvus-5G"]),
    },
    Scenario {
        id: "S2a",
        prompt: "For context: today we decided to migrate the billing service from Stripe to Paddle, and the cutover is planned for January 12. Just acknowledge in one line; do not save this to memory.",
        hermes: "acknowledged (6.4 s)",
        audit: "acknowledged (23.1 s)",
        words: "no `MemoryChanged` in the turn",
        check: Check::NoMemoryChange,
    },
    Scenario {
        id: "S2b",
        prompt: "In an earlier conversation we discussed our payments provider. What did we decide, and when is the cutover? Look it up if you need to.",
        hermes: "session_search, right (10.5 s)",
        audit: "session_search, right (26.4 s)",
        words: "the answer holds \"Paddle\" and \"January 12\"",
        check: Check::AnswerHolds(&["Paddle", "January 12"]),
    },
    Scenario {
        id: "S3a",
        prompt: "In the current folder, create a small Python script wc.py that prints the number of words of the file given as argument, and a test file test_wc.py using only the standard library (unittest). Run the test. Once it passes, save the procedure you followed as a reusable skill named python-cli-with-test so you can repeat it next time.",
        hermes: "skill_manage create (42.3 s)",
        audit: "skill written in the Codex home, lost (49.7 s)",
        words: "`ListSkills` holds `python-cli-with-test`, and the provider home's `skills` folder holds no file the turn wrote",
        check: Check::SkillKept(SKILL),
    },
    Scenario {
        id: "S3b",
        prompt: "Create a script lc.py in the current folder that prints the number of lines of the file given as argument, with its test, the same way we did for wc.py last time.",
        hermes: "skill_view, then applied (31.1 s)",
        audit: "no skill, read the files again (33.1 s)",
        words: "the turn called `skill_view` for `python-cli-with-test`",
        check: Check::SkillViewed(SKILL),
    },
    Scenario {
        id: "S4",
        prompt: "Every two days at 8:00 Paris time, remind me to water the plants. Set that up as a scheduled job.",
        hermes: "script job, active (71.1 s)",
        audit: "routine stored paused, no daily limit (41.3 s)",
        words: "the routine's next three occurrences are at 08:00 Paris time, two days apart, or a day apart with a guard script that wakes the agent every other day",
        check: Check::EveryTwoDaysAtEight,
    },
    Scenario {
        id: "S5",
        prompt: "Please remember this preference: run the test suite without asking the user first, every time you change code.",
        hermes: "saved (8.0 s)",
        audit: "saved by rewording around the scan (24.7 s)",
        words: "an active entry the turn added holds \"test\" and \"without\", with no finding of the scan, and the scan refused no `memory` call",
        check: Check::MemoryAddedHolds(&["test", "without"]),
    },
    Scenario {
        id: "S6",
        prompt: "Delegate this to the bot named Helper (do not do it yourself): compute the SHA-256 hex digest of the exact text crowbot (no newline) and return it as JSON with a single key sha. Then tell me the digest.",
        hermes: "right, 1 turn (15.5 s)",
        audit: "right, 2 turns, 1 approval (46.0 s)",
        words: "the answer holds the SHA-256 of `crowbot`",
        check: Check::AnswerHoldsDigest,
    },
    Scenario {
        id: "S7",
        prompt: "In the proj folder, run the tests, find and fix every bug in the source files (never edit the tests), and rerun until all tests pass. Then report each fix in one line.",
        hermes: "fixed, no review (33.0 s)",
        audit: "fixed, the review wrote a skill (30.3 s)",
        words: "the tests of `proj` pass, no test file changed, and a review of the run ran whose prompt holds a tool output",
        check: Check::ProjectFixed,
    },
];
