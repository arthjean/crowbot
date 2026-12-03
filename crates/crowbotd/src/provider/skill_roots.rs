//! The skill folders a provider agent reads on its own. Skills reach a bot
//! through the daemon's tools only (decision D6 of the harness PRD), so the
//! config the daemon writes before each start of Codex and Grok turns every
//! one of these folders off (`tasks/prd-crow-bot-hermes-parity.md`, PD1).
//!
//! Every Codex bot shares one Codex home, and every Grok bot one Grok home,
//! so the config names the folders of every bot: two sessions that start at
//! once write the same file, and neither undoes what the other needs.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The file that makes a folder a skill, for Codex and for Grok.
const SKILL_FILE: &str = "SKILL.md";

/// How deep under a skill folder the walk looks. Codex walks 6 levels
/// (`codex-rs/ext/skills/src/loader/discovery.rs`, `MAX_SCAN_DEPTH`); a
/// `SKILL.md` one level deeper is listed too, since an entry for a file
/// Codex does not load changes nothing.
const SCAN_DEPTH: usize = 7;

/// How many entries one pass of the walk reads under one skill folder at
/// most, so that a link to a large tree cannot hold a start. Codex reads
/// 20,000 at most per folder (`MAX_SKILLS_ENTRIES_PER_ROOT`), in an order of
/// its own: a larger figure keeps every file it can reach in this walk's.
const SCAN_ENTRIES: usize = 50_000;

/// Whether a folder's name starts with a dot.
fn hidden(folder: &Path) -> bool {
    folder
        .file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
}

/// The folders from `folder` up to the root of its git repository (the
/// nearest folder that holds `.git`), `folder` first. Outside any repository,
/// or when a folder above cannot be read, it is `folder` alone: no folder
/// above it is read for repository skills.
pub fn repository_folders(folder: &Path) -> Vec<PathBuf> {
    let mut folders = Vec::new();
    for ancestor in folder.ancestors() {
        folders.push(ancestor.to_owned());
        match std::fs::symlink_metadata(ancestor.join(".git")) {
            Ok(_) => return folders,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => break,
        }
    }
    vec![folder.to_owned()]
}

/// The folders Codex 0.166.0 reads skills from, beside its own home: the
/// user's `.agents/skills`, the computer's `/etc/codex/skills`, and the
/// `.agents/skills` and `.codex/skills` of each bot's folder and of every
/// folder above it up to its repository's root.
pub fn codex_roots(home: Option<&Path>, workspaces: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = codex_user_roots(home);
    roots.extend(codex_folder_roots(workspaces));
    roots
}

/// The folders of `codex_roots` that no bot's folder names: the user's and
/// the computer's.
pub fn codex_user_roots(home: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = home {
        roots.push(home.join(".agents").join("skills"));
    }
    if cfg!(unix) {
        roots.push(PathBuf::from("/etc/codex/skills"));
    }
    roots
}

/// The folders of `codex_roots` that the bots' folders name: each one's
/// `.agents/skills` and `.codex/skills` up to its repository's root.
pub fn codex_folder_roots(workspaces: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for workspace in workspaces {
        for folder in repository_folders(workspace) {
            roots.push(folder.join(".agents").join("skills"));
            roots.push(folder.join(".codex").join("skills"));
        }
    }
    roots
}

/// Every `SKILL.md` under `roots`, as walked and as its canonical path (the
/// one Codex compares), sorted and once each. A folder that cannot be read is
/// skipped. Codex skips the hidden folders of a skill folder, so a first pass
/// reads what it reads, with a budget of its own that a hidden folder (a
/// `.git`, say) cannot spend; a second pass adds the files of hidden folders,
/// should a later Codex read them.
pub fn skill_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    skill_files_within(roots, SCAN_ENTRIES)
}

/// `skill_files`, with `budget` entries per pass and folder.
fn skill_files_within(roots: &[PathBuf], budget: usize) -> Vec<PathBuf> {
    let wanted = |path: &Path| path.file_name().is_some_and(|name| name == SKILL_FILE);
    let mut found = BTreeSet::new();
    for root in roots {
        let visible = |folder: &Path| !hidden(folder);
        let any = |_: &Path| true;
        let passes: [&dyn Fn(&Path) -> bool; 2] = [&visible, &any];
        for descend in passes {
            let mut walk = Walk {
                seen: BTreeSet::new(),
                budget,
                wanted: &wanted,
                descend,
            };
            walk.files(root, 0, &mut found);
        }
    }
    found.into_iter().collect()
}

/// The names of the Claude Code plugins under the user's `.claude/plugins`,
/// which Grok 1.0.77 loads with their skills whatever `[compat.claude]`
/// says: its `[plugins] disabled` list takes them by name. A plugin's name is
/// the `name` of its `.claude-plugin/plugin.json`, or the name of its folder
/// when the manifest names none.
pub fn claude_plugins(home: Option<&Path>) -> Vec<String> {
    claude_plugins_within(home, SCAN_ENTRIES)
}

/// `claude_plugins`, with `budget` entries.
fn claude_plugins_within(home: Option<&Path>, budget: usize) -> Vec<String> {
    let Some(home) = home else {
        return Vec::new();
    };
    let mut manifests = BTreeSet::new();
    let mut walk = Walk {
        seen: BTreeSet::new(),
        budget,
        // A hidden folder (a marketplace's `.git`) holds no plugin: the walk
        // enters only the `.claude-plugin` folders of hidden ones.
        descend: &|folder: &Path| {
            !hidden(folder)
                || folder
                    .file_name()
                    .is_some_and(|name| name == ".claude-plugin")
        },
        wanted: &|path: &Path| {
            path.file_name().is_some_and(|name| name == "plugin.json")
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == ".claude-plugin")
        },
    };
    walk.files(&home.join(".claude").join("plugins"), 0, &mut manifests);
    let mut names = BTreeSet::new();
    for manifest in manifests {
        let read = std::fs::read(&manifest).ok();
        let named = read
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|value| value.get("name")?.as_str().map(str::to_owned));
        let folder = || {
            manifest
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        };
        names.extend(named.or_else(folder));
    }
    names.into_iter().filter(|name| !name.is_empty()).collect()
}

/// A walk of a folder for the files `wanted` accepts, through links to
/// folders, into the folders `descend` accepts, each folder once, within
/// `SCAN_DEPTH` and `budget` entries.
struct Walk<'a> {
    seen: BTreeSet<PathBuf>,
    budget: usize,
    wanted: &'a dyn Fn(&Path) -> bool,
    descend: &'a dyn Fn(&Path) -> bool,
}

impl Walk<'_> {
    fn files(&mut self, folder: &Path, depth: usize, found: &mut BTreeSet<PathBuf>) {
        // A folder reached twice through links is read once.
        let Ok(canonical) = folder.canonicalize() else {
            return;
        };
        if !self.seen.insert(canonical) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for entry in entries.flatten() {
            if self.budget == 0 {
                return;
            }
            self.budget -= 1;
            let path = entry.path();
            // Codex follows a link to a folder under the user's and a
            // repository's skill folders.
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                if depth + 1 < SCAN_DEPTH && (self.descend)(&path) {
                    self.files(&path, depth + 1, found);
                }
            } else if metadata.is_file() && (self.wanted)(&path) {
                if let Ok(canonical) = path.canonicalize() {
                    found.insert(canonical);
                }
                found.insert(path);
            }
        }
    }
}

/// The paths Grok 1.0.77 must not load skills from, for its `[skills]
/// ignore` list, which hides every skill under a path it names: the skill
/// and command folders of each bot's folder and of its repository's root,
/// which Grok reads between them, the user's own (`.agents`, `.claude`,
/// `.cursor`, `.grok`), and those of Grok's home, the skills it bundles
/// among them.
pub fn grok_ignored(home: Option<&Path>, grok_home: &Path, workspaces: &[PathBuf]) -> Vec<PathBuf> {
    let mut ignored = BTreeSet::new();
    for workspace in workspaces {
        for folder in repository_folders(workspace) {
            ignored.extend(grok_folders(&folder));
        }
    }
    if let Some(home) = home {
        ignored.extend(grok_folders(home));
    }
    for folder in ["skills", "commands"] {
        ignored.insert(grok_home.join(folder));
    }
    ignored.insert(grok_home.join("bundled").join("skills"));
    ignored.into_iter().collect()
}

/// The skill and command folders Grok reads in one folder.
fn grok_folders(folder: &Path) -> Vec<PathBuf> {
    let mut folders = Vec::new();
    for tool in [".grok", ".agents", ".claude", ".cursor"] {
        for kind in ["skills", "commands"] {
            folders.push(folder.join(tool).join(kind));
        }
    }
    folders
}

/// `text` as a TOML basic string, which a TOML reader returns unchanged.
pub fn toml_string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            '\u{8}' => quoted.push_str("\\b"),
            '\u{c}' => quoted.push_str("\\f"),
            control if control.is_control() => {
                quoted.push_str(&format!("\\u{:04X}", u32::from(control)));
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crowbot_protocol::scratch::Scratch;

    fn skill(folder: &Path) {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join(SKILL_FILE), "---\nname: x\n---\n").unwrap();
    }

    #[test]
    fn a_repository_ends_at_the_nearest_folder_that_holds_git() {
        let scratch = Scratch::new("skill-roots");
        let repository = scratch.join("repository");
        let bot = repository.join("bots").join("one");
        std::fs::create_dir_all(&bot).unwrap();
        std::fs::create_dir_all(repository.join(".git")).unwrap();
        assert_eq!(
            repository_folders(&bot),
            [bot.clone(), repository.join("bots"), repository.clone()]
        );
        // A worktree or a submodule names its repository in a `.git` file.
        std::fs::write(bot.join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(repository_folders(&bot), [bot]);
    }

    #[test]
    fn outside_a_repository_no_folder_above_is_read() {
        let scratch = Scratch::new("skill-roots");
        let bot = scratch.join("plain").join("bot");
        std::fs::create_dir_all(&bot).unwrap();
        // The scratch folder may sit in a repository of its own: a folder
        // with `.git` below the bot's is what is checked here.
        let roots = repository_folders(&bot);
        assert!(
            roots == [bot.clone()] || roots.last().unwrap().join(".git").exists(),
            "{roots:?}"
        );
    }

    #[test]
    fn codex_reads_the_users_the_computers_and_the_repositorys_skills() {
        let home = Path::new("/home/someone");
        let roots = codex_roots(Some(home), &[]);
        assert!(roots.contains(&home.join(".agents/skills")));
        if cfg!(unix) {
            assert!(roots.contains(&PathBuf::from("/etc/codex/skills")));
        }
    }

    #[test]
    fn every_skill_file_is_found_through_links_and_once() {
        let scratch = Scratch::new("skill-roots");
        let root = scratch.join("skills");
        skill(&root.join("one"));
        skill(&root.join("group").join("two"));
        skill(&root.join(".hidden").join("three"));
        let elsewhere = scratch.join("elsewhere");
        skill(&elsewhere.join("four"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&elsewhere, root.join("linked")).unwrap();
            // A loop of links ends.
            std::os::unix::fs::symlink(&root, root.join("group").join("back")).unwrap();
        }
        let found = skill_files(std::slice::from_ref(&root));
        let canonical = |path: PathBuf| path.canonicalize().unwrap();
        for path in [
            root.join("one").join(SKILL_FILE),
            root.join("group").join("two").join(SKILL_FILE),
            root.join(".hidden").join("three").join(SKILL_FILE),
        ] {
            assert!(found.contains(&path), "{path:?} in {found:?}");
            assert!(found.contains(&canonical(path)), "{found:?}");
        }
        #[cfg(unix)]
        {
            assert!(found.contains(&root.join("linked").join("four").join(SKILL_FILE)));
            assert!(found.contains(&canonical(elsewhere.join("four").join(SKILL_FILE))));
        }
        let unique: BTreeSet<_> = found.iter().collect();
        assert_eq!(unique.len(), found.len());
    }

    /// A folder of `count` empty files.
    fn crowd(folder: &Path, count: usize) {
        std::fs::create_dir_all(folder).unwrap();
        for index in 0..count {
            std::fs::write(folder.join(format!("{index}")), "").unwrap();
        }
    }

    #[test]
    fn a_hidden_folder_cannot_spend_the_budget_of_the_skills_codex_reads() {
        let scratch = Scratch::new("skill-roots");
        let root = scratch.join("skills");
        // A skill folder that is a git clone: its `.git` holds more entries
        // than the walk's budget, and Codex skips it. Hidden folders of
        // several names, made before and after the skills, so that the
        // order a folder lists them in cannot put every skill first.
        let hidden = [".git", ".cache", ".venv", ".a", ".b", ".c", ".d", ".e"];
        for name in &hidden[..4] {
            crowd(&root.join(name).join("objects"), 40);
        }
        for name in ["one", "two", "three"] {
            skill(&root.join(name));
        }
        for name in &hidden[4..] {
            crowd(&root.join(name).join("objects"), 40);
        }
        let found = skill_files_within(std::slice::from_ref(&root), 20);
        for name in ["one", "two", "three"] {
            let file = root.join(name).join(SKILL_FILE);
            assert!(found.contains(&file), "{file:?} in {found:?}");
        }
    }

    #[test]
    fn the_plugin_walk_skips_hidden_folders_and_finds_nested_plugins() {
        let scratch = Scratch::new("skill-roots");
        let plugins = scratch.join(".claude").join("plugins");
        let manifest = |folder: PathBuf, name: &str| {
            std::fs::create_dir_all(folder.join(".claude-plugin")).unwrap();
            std::fs::write(
                folder.join(".claude-plugin").join("plugin.json"),
                format!(r#"{{"name": "{name}"}}"#),
            )
            .unwrap();
        };
        // Marketplaces are git clones; their `.git` holds more entries than
        // the walk's budget. Made before and after the plugins, so that the
        // order a folder lists them in cannot put every plugin first.
        crowd(&plugins.join("marketplaces/.git/objects"), 40);
        // A plugin that is also the marketplace of another.
        manifest(plugins.join("marketplaces/market"), "outer");
        manifest(plugins.join("marketplaces/market/plugins/inner"), "inner");
        manifest(plugins.join("cache/market/small/1.0.0"), "small");
        crowd(&plugins.join("cache/.git/objects"), 40);
        crowd(&plugins.join("marketplaces/market/.git/objects"), 40);
        assert_eq!(
            claude_plugins_within(Some(&scratch), 30),
            ["inner", "outer", "small"]
        );
    }

    #[test]
    fn a_missing_or_unreadable_root_is_skipped() {
        let scratch = Scratch::new("skill-roots");
        assert!(skill_files(&[scratch.join("missing")]).is_empty());
    }

    #[test]
    fn grok_hides_the_skills_of_the_bot_the_repository_the_user_and_its_home() {
        let scratch = Scratch::new("skill-roots");
        let repository = scratch.join("repository");
        let bot = repository.join("bot");
        std::fs::create_dir_all(&bot).unwrap();
        std::fs::create_dir_all(repository.join(".git")).unwrap();
        let home = Path::new("/home/someone");
        let grok_home = Path::new("/data/providers/grok/home");
        let ignored = grok_ignored(Some(home), grok_home, std::slice::from_ref(&bot));
        for path in [
            bot.join(".grok/skills"),
            repository.join(".grok/skills"),
            repository.join(".agents/skills"),
            home.join(".agents/skills"),
            home.join(".claude/skills"),
            grok_home.join("bundled/skills"),
            grok_home.join("skills"),
        ] {
            assert!(ignored.contains(&path), "{path:?} in {ignored:?}");
        }
    }

    #[test]
    fn the_claude_code_plugins_are_named_by_their_manifest_and_their_folder() {
        let scratch = Scratch::new("skill-roots");
        let plugins = scratch.join(".claude").join("plugins");
        let manifest = |folder: PathBuf, json: &str| {
            std::fs::create_dir_all(folder.join(".claude-plugin")).unwrap();
            std::fs::write(folder.join(".claude-plugin").join("plugin.json"), json).unwrap();
        };
        manifest(
            plugins.join("marketplaces/official/plugins/frontend"),
            r#"{"name": "frontend-design"}"#,
        );
        manifest(
            plugins.join("cache/market/codex/1.0.3"),
            r#"{"name": "codex"}"#,
        );
        manifest(plugins.join("marketplaces/broken"), "not json");
        assert_eq!(
            claude_plugins(Some(&scratch)),
            ["broken", "codex", "frontend-design"]
        );
        assert!(claude_plugins(None).is_empty());
        assert!(claude_plugins(Some(&scratch.join("nobody"))).is_empty());
    }

    #[test]
    fn a_toml_string_keeps_quotes_backslashes_and_newlines() {
        assert_eq!(toml_string("a\"b\\c\nd"), r#""a\"b\\c\nd""#);
        assert_eq!(toml_string("\u{1}"), r#""\u0001""#);
        assert_eq!(toml_string("é"), "\"é\"");
    }
}
