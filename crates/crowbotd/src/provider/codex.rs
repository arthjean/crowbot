use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::provider::acp::{AgentProfile, CommandFolder};
use crate::provider::skill_roots::toml_string;

pub mod app_server;

pub const PROVIDER: &str = "codex";

/// The mode in which Codex asks before each change: the sandbox lets it read,
/// and every write goes through an approval request.
const SESSION_MODE: &str = "read-only";

/// What Codex reads from its home. It trusts no folder: the `.codex` config
/// of a bot's folder applies only to a folder this file marks as trusted.
/// It keeps no memory of its own, loads none of the skills it bundles, and
/// turns off every skill file of the folders it reads skills from
/// (`skill_roots::codex_roots`): a bot's skills come from the daemon only.
/// The daemon writes the file again before each start, so a bot that edits
/// it changes nothing for the next session or for another bot.
pub fn config(skill_files: &[PathBuf]) -> String {
    let mut config = String::from(
        "# Written by Crow Bot before each start. Changes here do not last.\n\n\
         [memories]\n\
         generate_memories = false\n\
         use_memories = false\n\n\
         [skills.bundled]\n\
         enabled = false\n",
    );
    // A path TOML cannot hold (not UTF-8) cannot be named: Codex compares
    // the canonical path of each `SKILL.md`.
    for path in skill_files.iter().filter_map(|path| path.to_str()) {
        config.push_str("\n[[skills.config]]\npath = ");
        config.push_str(&toml_string(path));
        config.push_str("\nenabled = false\n");
    }
    config
}

/// What the home must not hold at a start: every layer Codex reads beside its
/// config, which a bot could write to reach the next session or another bot.
/// That is hooks, rules that let commands run without asking, a managed
/// config, plugins (which bring hooks and servers), skills, prompts, agents,
/// instructions, memories, and a `.env` file, whose variables Codex loads
/// into its own environment. The rest is Codex's own state, which a resumed
/// session needs: the sessions, the databases, the sandbox, and the sign-in
/// (`auth.json`), which the daemon never touches. A list of what to keep would
/// remove that state too.
const REMOVED: [&str; 15] = [
    ".env",
    "hooks.json",
    "hooks",
    "rules",
    "managed_config.toml",
    "plugins",
    "skills",
    "prompts",
    "agents",
    "AGENTS.md",
    "AGENTS.override.md",
    "instructions.md",
    "memories",
    "memories_v2",
    "vendor_imports",
];

/// The features of a ChatGPT account that a host turns off with `--disable`:
/// they start the `codex_apps` and `plugin-runtime` servers, which hand a
/// bot its owner's ChatGPT connectors, and sync plugins whose skills reach
/// every thread of the host (`docs/harness-providers.md`, A1 and A5). A bot
/// must not inherit what its owner allowed for personal use (Open Question 1
/// of the provider hosts PRD, off until the product owner decides
/// otherwise). Codex refuses a name it does not know, so a pin bump that
/// renames one fails the host's start with Codex's error.
pub const DISABLED_FEATURES: [&str; 3] = ["apps", "plugins", "remote_plugin"];

/// The arguments of a host: `app-server` with each feature of
/// `DISABLED_FEATURES` turned off.
fn host_args() -> Vec<String> {
    let mut args = vec!["app-server".to_owned()];
    for feature in DISABLED_FEATURES {
        args.extend(["--disable".to_owned(), feature.to_owned()]);
    }
    args
}

/// The provider of a ChatGPT plan: its agent is Codex, spoken to natively as
/// `codex app-server` (`app_server.rs`). Codex runs with a home of its own,
/// which the daemon owns: the allowed commands, the hooks, the instructions,
/// and the servers of the user's own Codex do not reach a bot, and what a
/// bot writes there does not last. The user signs in to that home once,
/// through the sign-in Codex offers. `skill_files` are the skills of the
/// user's and the computer's folders, which its config turns off; those of a
/// bot's folder are turned off in the config of each thread (A1), so a new
/// bot or a skill written in a bot's folder starts no new host.
pub fn profile(home: &Path, skill_files: &[PathBuf]) -> AgentProfile {
    AgentProfile {
        name: "ChatGPT",
        args: host_args(),
        env: BTreeMap::from([("CODEX_HOME".to_owned(), home.to_string_lossy().into_owned())]),
        folders: vec![home.to_owned()],
        files: vec![(home.join("config.toml"), config(skill_files))],
        removed: REMOVED.iter().map(|path| home.join(path)).collect(),
        command_folder: CommandFolder::Unnamed,
        ..AgentProfile::generic()
    }
}

/// The profile of an ACP agent started for ChatGPT with `--agent`, as the
/// adapter `codex-acp` ran before the native host: the same home, and the
/// session mode in which it asks before each change. The daemon's tests
/// drive the ACP path of a ChatGPT bot this way.
pub fn acp_profile(home: &Path, skill_files: &[PathBuf]) -> AgentProfile {
    let home_text = home.to_string_lossy().into_owned();
    AgentProfile {
        name: "ChatGPT",
        env: BTreeMap::from([
            ("CODEX_HOME".to_owned(), home_text),
            ("INITIAL_AGENT_MODE".to_owned(), SESSION_MODE.to_owned()),
        ]),
        session_mode: Some(SESSION_MODE),
        hidden_sign_ins: &["api-key"],
        folders: vec![home.to_owned()],
        files: vec![(home.join("config.toml"), config(skill_files))],
        removed: REMOVED.iter().map(|path| home.join(path)).collect(),
        // No permission request of this provider names the folder of a
        // command (`docs/harness-providers.md`, A9).
        command_folder: CommandFolder::Unnamed,
        // A shell command's output comes in `_meta.terminal_output_delta`
        // (`docs/harness-providers.md`, A6).
        printed_output: true,
        ..AgentProfile::generic()
    }
}

/// On Linux Codex runs each shell command under bubblewrap (`bwrap`), which
/// needs user namespaces unless it is installed setuid. This starts the
/// `bwrap` Codex picks, the first one on `PATH` and else the one its runtime
/// brings, once, with the namespaces Codex asks for. A computer that disables
/// user namespaces then fails the turn with its cause, instead of failing each
/// command the bot runs. Any other failure is left to Codex to report.
#[cfg(target_os = "linux")]
pub async fn check_sandbox(launch: &crate::provider::acp::Launch) -> Result<(), String> {
    let Some(bwrap) = sandbox_program(launch) else {
        return Ok(());
    };
    let checked = tokio::process::Command::new(&bwrap)
        .args(["--unshare-all", "--die-with-parent", "--ro-bind", "/", "/"])
        .args(["--", "true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    let Ok(Ok(output)) = tokio::time::timeout(std::time::Duration::from_secs(10), checked).await
    else {
        return Ok(());
    };
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.lines().next().unwrap_or_default().trim();
    if output.status.success() || !said.contains("namespace") {
        return Ok(());
    }
    Err(format!(
        "ChatGPT's sandbox needs user namespaces, which this computer disables ({}: {said}).",
        bwrap.display()
    ))
}

/// The `bwrap` Codex runs: the first one on the agent's `PATH`, else the one
/// beside the Codex program of its runtime.
#[cfg(target_os = "linux")]
fn sandbox_program(launch: &crate::provider::acp::Launch) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    // The fake agent of the daemon's tests runs as Codex and never starts
    // `bwrap`: a debug build started with `CROWBOT_TEST_BWRAP` checks the
    // program it names instead, so those tests do not depend on the user
    // namespaces of the computer they run on.
    #[cfg(debug_assertions)]
    if let Some(program) = std::env::var_os("CROWBOT_TEST_BWRAP") {
        return Some(std::path::PathBuf::from(program));
    }
    let runs = |path: &Path| {
        std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    };
    let path = launch
        .env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let on_path = std::env::split_paths(&path)
        .map(|folder| folder.join("bwrap"))
        .find(|candidate| runs(candidate));
    let bundled = || {
        // The Codex program: the native host's own, or the one an adapter
        // names in `CODEX_PATH`.
        let codex = launch
            .env
            .get("CODEX_PATH")
            .map_or(launch.program.as_path(), Path::new);
        let bwrap = codex
            .parent()?
            .parent()?
            .join("codex-resources")
            .join("bwrap");
        runs(&bwrap).then_some(bwrap)
    };
    on_path.or_else(bundled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_runs_in_a_home_of_the_daemon_and_in_the_mode_that_asks() {
        let home = Path::new("/data/providers/codex/home");
        let profile = acp_profile(home, &[]);
        assert_eq!(
            profile.env.get("CODEX_HOME").map(String::as_str),
            Some(home.to_string_lossy().as_ref())
        );
        assert_eq!(profile.session_mode, Some("read-only"));
        assert_eq!(profile.folders, [home]);
        assert_eq!(profile.files, [(home.join("config.toml"), config(&[]))]);
        assert!(!config(&[]).contains("trust"));
        assert!(profile.removed.contains(&home.join("rules")));
        assert!(
            !profile
                .removed
                .iter()
                .any(|path| path.ends_with("auth.json"))
        );
        assert!(profile.hidden_sign_ins.contains(&"api-key"));
    }

    #[test]
    fn the_native_host_runs_the_app_server_in_the_same_home() {
        let home = Path::new("/data/providers/codex/home");
        let native = profile(home, &[]);
        let adapter = acp_profile(home, &[]);
        assert_eq!(
            native.args,
            [
                "app-server",
                "--disable",
                "apps",
                "--disable",
                "plugins",
                "--disable",
                "remote_plugin"
            ]
        );
        assert_eq!(native.env.len(), 1);
        assert_eq!(native.env.get("CODEX_HOME"), adapter.env.get("CODEX_HOME"));
        assert_eq!(native.files, adapter.files);
        assert_eq!(native.removed, adapter.removed);
        assert_eq!(native.folders, adapter.folders);
        assert_eq!(native.session_mode, None);
    }

    #[test]
    fn the_config_turns_off_memories_bundled_skills_and_each_skill_file() {
        let files = [
            PathBuf::from("/home/someone/.agents/skills/one/SKILL.md"),
            PathBuf::from("/bots/a \"quoted\" \\ folder\nnext/.agents/skills/two/SKILL.md"),
        ];
        let config = config(&files);
        assert!(config.contains("[memories]\ngenerate_memories = false\nuse_memories = false\n"));
        assert!(config.contains("[skills.bundled]\nenabled = false\n"));
        assert_eq!(config.matches("[[skills.config]]").count(), 2);
        assert!(
            config.contains(
                "path = \"/home/someone/.agents/skills/one/SKILL.md\"\nenabled = false\n"
            )
        );
    }

    #[test]
    fn a_toml_reader_returns_each_path_unchanged() {
        let files = [
            PathBuf::from("/bots/a \"quoted\" folder/SKILL.md"),
            PathBuf::from("/bots/a \\ backslash/SKILL.md"),
            PathBuf::from("/bots/a\nnew line/SKILL.md"),
            PathBuf::from("/bots/a\ttab \u{1} and é/SKILL.md"),
        ];
        let read: toml::Table = toml::from_str(&config(&files)).unwrap();
        let entries = read["skills"]["config"].as_array().unwrap();
        let paths: Vec<PathBuf> = entries
            .iter()
            .map(|entry| {
                assert_eq!(entry["enabled"].as_bool(), Some(false));
                PathBuf::from(entry["path"].as_str().unwrap())
            })
            .collect();
        assert_eq!(paths, files);
        assert_eq!(read["skills"]["bundled"]["enabled"].as_bool(), Some(false));
        assert_eq!(read["memories"]["generate_memories"].as_bool(), Some(false));
        assert_eq!(read["memories"]["use_memories"].as_bool(), Some(false));
    }
}
