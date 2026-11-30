//! What answers an approval request without a person (`AGENTS.md`, "What
//! answers an approval without a person"): the built-in floors, then the
//! bot's rules (refuse before allow), then the bot's level. A daemon tool,
//! the third source, is answered where the agent's request is read
//! (`provider/acp.rs`).
//!
//! A request whose target was cut is never allowed, by any source and by
//! no person: nobody could read it in full.

pub mod command;
pub mod floors;
pub mod script;

use std::path::{Path, PathBuf};

use crowbot_protocol::{
    ApprovalReason, ApprovalRule, PermissionLevel, RULE_ARGUMENT_BYTES, RULE_ARGUMENTS,
    RULE_PROGRAM_BYTES, RuleCommand, RuleKind,
};

use self::command::{Parsed, Simple};
use self::floors::{Floors, Layer, Verdict, holds, mentions, program_name};

/// What an agent asked to be allowed, as the daemon reads it.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// The command, or the path, the request names.
    pub target: Option<String>,
    /// The target was longer than the daemon keeps, so it was cut.
    pub cut: bool,
    /// The target is a command a shell runs.
    pub command: bool,
    /// The folder the command runs in, when the agent names it in a field
    /// the model does not write (`AgentProfile::command_folder`).
    pub folder: Option<PathBuf>,
    /// Only a person answers it: a change the scan found dangerous in, which
    /// no level or rule allows.
    pub person: bool,
    /// The request edits files: the paths it writes, as the agent names
    /// them (`AgentProfile` reads them in fields the model fills, but the
    /// adapter sets: `docs/harness-providers.md`, A3). An empty list is an
    /// edit whose files the daemon cannot read.
    pub edits: Option<Vec<String>>,
}

/// Where the bot stands when a request is answered: read from its record
/// at that moment, and from nowhere else.
#[derive(Debug, Clone)]
pub struct Standing {
    pub level: PermissionLevel,
    /// The bot's folder.
    pub folder: PathBuf,
    pub rules: Vec<ApprovalRule>,
}

/// What the daemon does with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Allow(ApprovalReason),
    Decline(ApprovalReason),
    /// Only a person answers it.
    Wait,
}

/// The answer to a request, from the four sources in their order. A
/// `standing` the daemon could not read is `None`: the request then waits,
/// unless a floor refuses it.
pub fn answer(request: &Request, standing: Option<&Standing>, floors: &Floors) -> Answer {
    let mut reading = Reading::of(request, standing, floors);
    if let Some(refusal) = reading.refusal(floors, standing) {
        return Answer::Decline(refusal);
    }
    let Some(standing) = standing else {
        return Answer::Wait;
    };
    if request.cut || reading.held || request.person {
        return Answer::Wait;
    }
    if let Some(rule) = reading.allow_rule(request, standing) {
        return Answer::Allow(ApprovalReason::Rule { id: rule });
    }
    match standing.level {
        PermissionLevel::FullAccess => Answer::Allow(ApprovalReason::PermissionLevel),
        PermissionLevel::AskFirst => Answer::Wait,
    }
}

/// What refuses a request a person allows: a floor or a refuse rule, read
/// at the moment of the answer.
pub fn refusal(
    request: &Request,
    standing: Option<&Standing>,
    floors: &Floors,
) -> Option<ApprovalReason> {
    Reading::of(request, standing, floors).refusal(floors, standing)
}

/// The command a person may make a rule of, from a request that waits: the
/// one simple command the daemon read in it, within what a rule holds. A
/// request that is cut, opaque, or not a command offers none. An allow rule
/// of it is offered only when it would answer the request.
pub fn rule_command(
    request: &Request,
    standing: Option<&Standing>,
    floors: &Floors,
) -> Option<RuleCommand> {
    if request.cut || request.person || !request.command {
        return None;
    }
    let mut reading = Reading::of(request, standing, floors);
    let Parsed::Simple(simple) = &reading.parsed else {
        return None;
    };
    if !storable(&simple.program, &simple.args) {
        return None;
    }
    let simple = simple.clone();
    let refused = reading.refusal(floors, standing).is_some();
    let allowable = !refused
        && !reading.held
        && standing.is_some_and(|standing| {
            request
                .folder
                .as_deref()
                .is_some_and(|folder| inside(folder, &standing.folder))
        });
    Some(RuleCommand {
        program: simple.program,
        args: simple.args,
        allowable,
    })
}

/// Whether a rule of this program and these arguments is one the daemon
/// stores (`checked_rule` in `daemon.rs`): one program with no space and no
/// NUL, and arguments within the limits. A command offered as a rule that
/// the daemon then refused would leave its request with no answer.
fn storable(program: &str, args: &[String]) -> bool {
    !program.is_empty()
        && !program.contains(char::is_whitespace)
        && !program.contains('\0')
        && program.len() <= RULE_PROGRAM_BYTES
        && args.len() <= RULE_ARGUMENTS
        && args
            .iter()
            .all(|arg| arg.len() <= RULE_ARGUMENT_BYTES && !arg.contains('\0'))
}

/// A request's command, read once for every source.
struct Reading {
    parsed: Parsed,
    layers: Vec<Layer>,
    /// The folders relative paths are read from: the request's and the
    /// bot's.
    folders: Vec<PathBuf>,
    /// The files an edit writes (`Request::edits`).
    edits: Option<Vec<String>>,
    /// A source could not tell what the command does: no source but a
    /// person may allow it.
    held: bool,
}

impl Reading {
    fn of(request: &Request, standing: Option<&Standing>, floors: &Floors) -> Self {
        let mut folders: Vec<PathBuf> = request
            .folder
            .iter()
            .chain(standing.map(|standing| &standing.folder))
            .cloned()
            .collect();
        if folders.is_empty() {
            folders.push(PathBuf::new());
        }
        let (parsed, layers) = match (&request.target, request.command) {
            (Some(target), true) => (
                command::parse(target, request.cut),
                floors.layers(target, request.cut, &folders),
            ),
            _ => (Parsed::Opaque, Vec::new()),
        };
        let edits = request.edits.clone();
        Self {
            parsed,
            layers,
            folders,
            edits,
            held: false,
        }
    }

    fn refusal(&mut self, floors: &Floors, standing: Option<&Standing>) -> Option<ApprovalReason> {
        let mut verdict = floors.check(&self.layers);
        if let Some(edits) = &self.edits
            && verdict != Verdict::Refuse
        {
            verdict = verdict.and(floors.check_edits(edits, &self.folders));
        }
        match verdict {
            Verdict::Refuse => return Some(ApprovalReason::Floor),
            Verdict::Unsure => self.held = true,
            Verdict::Clear => {}
        }
        let refuse_rules = standing
            .into_iter()
            .flat_map(|standing| &standing.rules)
            .filter(|rule| rule.kind == RuleKind::Refuse);
        for rule in refuse_rules {
            for layer in &self.layers {
                match layer {
                    Layer::Simple(step) if refuses(rule, &step.simple) => {
                        return Some(ApprovalReason::Rule { id: rule.id });
                    }
                    // A parameter or a glob among its words may be the
                    // arguments the rule names.
                    Layer::Simple(step)
                        if program_name(&step.simple.program) == program_name(&rule.program)
                            && step.simple.args.iter().any(|arg| command::is_marked(arg)) =>
                    {
                        self.held = true;
                    }
                    Layer::Opaque(text)
                        if mentions(text, |name| name == program_name(&rule.program)) =>
                    {
                        self.held = true;
                    }
                    _ => {}
                }
            }
        }
        None
    }

    fn allow_rule(&self, request: &Request, standing: &Standing) -> Option<i64> {
        let Parsed::Simple(simple) = &self.parsed else {
            return None;
        };
        // The folder the command runs in must be named by the agent, and
        // be inside the bot's folder.
        let folder = request.folder.as_deref()?;
        if !inside(folder, &standing.folder) {
            return None;
        }
        standing
            .rules
            .iter()
            .filter(|rule| rule.kind == RuleKind::Allow)
            .find(|rule| allows(rule, simple))
            .map(|rule| rule.id)
    }
}

/// An allow rule matches the program as written, and arguments that start
/// with the rule's: `./cargo` is not `cargo`, and `git push` is not
/// `git status`.
fn allows(rule: &ApprovalRule, simple: &Simple) -> bool {
    simple.program == rule.program && simple.args.starts_with(&rule.args)
}

/// A refuse rule matches the program by its name, from any folder, and the
/// rule's arguments in their order among the command's: `git -C x push`
/// is refused by `git push`.
fn refuses(rule: &ApprovalRule, simple: &Simple) -> bool {
    if program_name(&simple.program) != program_name(&rule.program) {
        return false;
    }
    let mut wanted = rule.args.iter().peekable();
    for arg in &simple.args {
        if wanted.peek().is_some_and(|next| *next == arg) {
            wanted.next();
        }
    }
    wanted.peek().is_none()
}

/// Whether `folder` is the bot's folder or inside it, read on the disk
/// when both exist, so that a link does not lead out of it.
fn inside(folder: &Path, bot_folder: &Path) -> bool {
    match (folder.canonicalize(), bot_folder.canonicalize()) {
        (Ok(folder), Ok(bot_folder)) => holds(&bot_folder, &folder),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::floors::Kept;
    use crowbot_protocol::scratch::Scratch;

    fn rule(id: i64, kind: RuleKind, program: &str, args: &[&str]) -> ApprovalRule {
        ApprovalRule {
            id,
            bot_id: 1,
            kind,
            program: program.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            created_at_ms: 0,
        }
    }

    fn floors() -> Floors {
        Floors::new(None, Kept::default())
    }

    fn command(text: &str, folder: Option<&Path>) -> Request {
        Request {
            target: Some(text.to_owned()),
            cut: false,
            command: true,
            folder: folder.map(Path::to_path_buf),
            person: false,
            edits: None,
        }
    }

    /// The fixture test of EP-003 of `tasks/prd-crow-bot-hermes-parity.md`:
    /// each command of its Appendix A and each edit target of its US-009,
    /// through `answer`, on both levels.
    #[cfg(unix)]
    #[test]
    fn the_approval_corpus_gives_the_answer_of_each_row() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("approval/fixture.json")).unwrap();
        let home = "/home/ada";
        let data = "/home/ada/.local/share/crowbot";
        let database = "/home/ada/.local/share/crowbot/crowbot.db";
        let program = "/home/ada/bin/crowbotd";
        let bot = "/home/ada/CrowBot/Bots/probe";
        let fill = |text: &str| {
            text.replace("<home>", home)
                .replace("<data>", data)
                .replace("<db>", database)
                .replace("<program>", program)
                .replace("<bot>", bot)
        };
        let floors = Floors::new(
            Some(PathBuf::from(home)),
            Kept {
                data: Some(PathBuf::from(data)),
                database: Some(PathBuf::from(database)),
                program: Some(PathBuf::from(program)),
            },
        );
        let expected = |name: &str| match name {
            "floor" => Answer::Decline(ApprovalReason::Floor),
            "wait" => Answer::Wait,
            "allow" => Answer::Allow(ApprovalReason::PermissionLevel),
            other => panic!("no answer {other}"),
        };
        let mut rows = 0;
        for (kind, field) in [("commands", "command"), ("edits", "path")] {
            for row in fixture[kind].as_array().unwrap() {
                let target = fill(row[field].as_str().unwrap());
                let request = if kind == "commands" {
                    command(&target, None)
                } else {
                    Request {
                        target: Some(target.clone()),
                        edits: Some(vec![target.clone()]),
                        ..Request::default()
                    }
                };
                for (level, column) in [
                    (PermissionLevel::FullAccess, "full"),
                    (PermissionLevel::AskFirst, "ask"),
                ] {
                    let standing = Standing {
                        level,
                        folder: PathBuf::from(bot),
                        rules: Vec::new(),
                    };
                    assert_eq!(
                        answer(&request, Some(&standing), &floors),
                        expected(row[column].as_str().unwrap()),
                        "{target} on {column} ({})",
                        row["story"]
                    );
                }
                rows += 1;
            }
        }
        assert_eq!(rows, 78 + 32);
    }

    #[test]
    fn an_edit_is_read_for_the_floors_and_a_command_list_never_matches_an_allow_rule() {
        let scratch = Scratch::new("approval-edits");
        let bot = scratch.path().join("bot");
        std::fs::create_dir_all(&bot).unwrap();
        let home = scratch.path().join("home");
        let floors = Floors::new(Some(home.clone()), Kept::default());
        let full = Standing {
            level: PermissionLevel::FullAccess,
            folder: bot.clone(),
            rules: vec![rule(1, RuleKind::Allow, "cargo", &["test"])],
        };
        let edit = |paths: Vec<String>| Request {
            target: paths.first().cloned(),
            edits: Some(paths),
            ..Request::default()
        };
        let keys = home
            .join(".ssh")
            .join("authorized_keys")
            .display()
            .to_string();
        let main = bot.join("src").join("main.rs").display().to_string();
        assert_eq!(
            answer(&edit(vec![main.clone(), keys]), Some(&full), &floors),
            Answer::Decline(ApprovalReason::Floor)
        );
        assert_eq!(
            answer(&edit(vec![main]), Some(&full), &floors),
            Answer::Allow(ApprovalReason::PermissionLevel)
        );
        // An edit whose files the daemon cannot read waits.
        assert_eq!(
            answer(&edit(Vec::new()), Some(&full), &floors),
            Answer::Wait
        );
        // A list is read by the floors, never by an allow rule.
        let in_bot = Some(bot.as_path());
        assert_eq!(
            answer(&command("cargo test", in_bot), Some(&full), &floors),
            Answer::Allow(ApprovalReason::Rule { id: 1 })
        );
        assert_eq!(
            answer(
                &command("cargo test && rm -rf target", in_bot),
                Some(&full),
                &floors
            ),
            // On Windows a list is one opaque text (decision PD2), which
            // names `rm`.
            if cfg!(windows) {
                Answer::Wait
            } else {
                Answer::Allow(ApprovalReason::PermissionLevel)
            }
        );
        let ask = Standing {
            level: PermissionLevel::AskFirst,
            ..full
        };
        assert_eq!(
            answer(
                &command("cargo test && rm -rf target", in_bot),
                Some(&ask),
                &floors
            ),
            Answer::Wait
        );
    }

    #[test]
    fn a_rule_is_offered_only_for_a_command_the_daemon_would_store() {
        let scratch = Scratch::new("approval-offer");
        let bot = scratch.path().join("bot");
        std::fs::create_dir_all(&bot).unwrap();
        let standing = Standing {
            level: PermissionLevel::AskFirst,
            folder: bot.clone(),
            rules: Vec::new(),
        };
        let offer =
            |text: &str| rule_command(&command(text, Some(&bot)), Some(&standing), &floors());
        assert_eq!(
            offer("cargo test"),
            Some(RuleCommand {
                program: "cargo".to_owned(),
                args: vec!["test".to_owned()],
                allowable: true,
            })
        );
        // A program with a space in it, or none at all, is not a rule the
        // daemon stores, so none is offered.
        assert_eq!(offer("'my tool' --check"), None);
        assert_eq!(offer("'' --check"), None);
        // An argument with a space is one argument of the rule.
        assert_eq!(
            offer("git commit -m 'a b'").map(|offer| offer.args),
            Some(vec!["commit".to_owned(), "-m".to_owned(), "a b".to_owned()])
        );
        assert_eq!(offer("cargo test | tee log"), None);
    }

    #[test]
    fn rules_match_parsed_commands() {
        let scratch = Scratch::new("approval-rules");
        let bot = scratch.path().join("bot");
        std::fs::create_dir_all(bot.join("sub")).unwrap();
        let outside = scratch.path().join("other");
        std::fs::create_dir_all(&outside).unwrap();
        let standing = |level, rules| Standing {
            level,
            folder: bot.clone(),
            rules,
        };
        let ask = standing(
            PermissionLevel::AskFirst,
            vec![
                rule(1, RuleKind::Allow, "git", &["status"]),
                rule(2, RuleKind::Allow, "cargo", &["test"]),
                rule(3, RuleKind::Refuse, "cargo", &["test", "--release"]),
            ],
        );
        let answer =
            |request: &Request, standing: &Standing| answer(request, Some(standing), &floors());
        let in_bot = Some(bot.as_path());
        assert_eq!(
            answer(&command("git status --short", in_bot), &ask),
            Answer::Allow(ApprovalReason::Rule { id: 1 })
        );
        assert_eq!(
            answer(&command("cargo test", Some(&bot.join("sub"))), &ask),
            Answer::Allow(ApprovalReason::Rule { id: 2 })
        );
        assert_eq!(answer(&command("git push", in_bot), &ask), Answer::Wait);
        assert_eq!(answer(&command("./git status", in_bot), &ask), Answer::Wait);
        assert_eq!(
            answer(&command("git status | cat", in_bot), &ask),
            Answer::Wait
        );
        assert_eq!(answer(&command("git status", None), &ask), Answer::Wait);
        assert_eq!(
            answer(&command("git status", Some(&outside)), &ask),
            Answer::Wait
        );
        assert_eq!(
            answer(&command("git status", Some(&bot.join("sub/../.."))), &ask),
            Answer::Wait
        );
        let mut cut = command("git status", in_bot);
        cut.cut = true;
        assert_eq!(answer(&cut, &ask), Answer::Wait);
        // Refuse wins over allow, and needs no folder.
        assert_eq!(
            answer(&command("cargo test --release", in_bot), &ask),
            Answer::Decline(ApprovalReason::Rule { id: 3 })
        );
        assert_eq!(
            answer(&command("/usr/bin/cargo test -q --release", None), &ask),
            Answer::Decline(ApprovalReason::Rule { id: 3 })
        );
        assert_eq!(
            answer(&command("sudo cargo test --release", None), &ask),
            Answer::Decline(ApprovalReason::Rule { id: 3 })
        );
        let full = standing(
            PermissionLevel::FullAccess,
            vec![rule(4, RuleKind::Refuse, "git", &["push"])],
        );
        assert_eq!(
            answer(&command("git -C x push origin", None), &full),
            Answer::Decline(ApprovalReason::Rule { id: 4 })
        );
        // Each command of a list meets the refuse rules (US-005 of
        // `tasks/prd-crow-bot-hermes-parity.md`); an opaque one that names
        // the program of a refuse rule waits.
        // On Windows a list is one opaque text (decision PD2).
        assert_eq!(
            answer(&command("cd x && git push", None), &full),
            if cfg!(windows) {
                Answer::Wait
            } else {
                Answer::Decline(ApprovalReason::Rule { id: 4 })
            }
        );
        assert_eq!(
            answer(&command("(cd x && git push)", None), &full),
            Answer::Wait
        );
        // A parameter may be the arguments a refuse rule names.
        assert_eq!(answer(&command("git $SUB", None), &full), Answer::Wait);
        assert_eq!(
            answer(&command("cargo build && ls", None), &full),
            Answer::Allow(ApprovalReason::PermissionLevel)
        );
    }

    #[test]
    fn a_cut_request_is_never_allowed_and_a_floor_wins_over_every_rule() {
        let standing = Standing {
            level: PermissionLevel::FullAccess,
            folder: PathBuf::from("/nowhere"),
            rules: vec![rule(1, RuleKind::Allow, "rm", &["-rf"])],
        };
        let mut cut = command("ls", None);
        cut.cut = true;
        assert_eq!(answer(&cut, Some(&standing), &floors()), Answer::Wait);
        let file = Request {
            target: Some("notes.txt".to_owned()),
            cut: true,
            command: false,
            folder: None,
            person: false,
            edits: None,
        };
        assert_eq!(answer(&file, Some(&standing), &floors()), Answer::Wait);
        let file = Request { cut: false, ..file };
        assert_eq!(
            answer(&file, Some(&standing), &floors()),
            Answer::Allow(ApprovalReason::PermissionLevel)
        );
        if cfg!(unix) {
            assert_eq!(
                answer(
                    &command("rm -rf /", Some(Path::new("/nowhere"))),
                    Some(&standing),
                    &floors()
                ),
                Answer::Decline(ApprovalReason::Floor)
            );
        }
        // A relative path is read from the folder the request names and
        // from the bot's: a folder the agent names does not hide where the
        // command reaches when it runs in the bot's.
        if cfg!(unix) {
            let standing = Standing {
                folder: PathBuf::from("/home/ada/CrowBot/Bots/ada"),
                ..standing.clone()
            };
            let floors = Floors::new(Some(PathBuf::from("/home/ada")), Kept::default());
            for named in ["/elsewhere/a/b/c/d", "/home/ada/CrowBot/Bots/ada"] {
                assert_eq!(
                    answer(
                        &command("rm -rf ../../..", Some(Path::new(named))),
                        Some(&standing),
                        &floors
                    ),
                    Answer::Decline(ApprovalReason::Floor),
                    "{named}"
                );
            }
            assert_eq!(
                answer(
                    &command(
                        "rm -rf ../../..",
                        Some(Path::new("/home/ada/CrowBot/Bots/ada/x/y/z"))
                    ),
                    Some(&standing),
                    &floors
                ),
                Answer::Decline(ApprovalReason::Floor)
            );
        }
        // A bot whose record cannot be read is not allowed anything.
        assert_eq!(answer(&command("ls", None), None, &floors()), Answer::Wait);
    }
}
