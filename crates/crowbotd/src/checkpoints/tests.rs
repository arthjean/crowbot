use std::fs;
use std::path::Path;

use crowbot_protocol::scratch::Scratch;
use crowbot_protocol::{
    Avatar, CheckpointCause, CheckpointMoment, Event, FileChangeKind, FileKind, LeftCause,
    MascotShape, PermissionLevel, RestoreRefusal,
};

use super::limits::CHECKPOINT_FILE_BYTES;
use super::*;
use crate::digest::sha256_hex;
use crate::store::NewBot;

struct Bench {
    scratch: Scratch,
    store: SharedStore,
    checkpoints: Checkpoints,
    bot_id: i64,
    conversation_id: i64,
    folder: String,
    next_event: i64,
}

impl Bench {
    fn new() -> Self {
        let scratch = Scratch::new("checkpoints");
        let folder = scratch.path().join("bot");
        fs::create_dir(&folder).unwrap();
        let store = SharedStore::in_memory();
        let row = store
            .with(|store| {
                store.create_bot(&NewBot {
                    name: "Atlas".to_owned(),
                    title: String::new(),
                    instructions: String::new(),
                    avatar: Avatar {
                        color: "#3b82f6".to_owned(),
                        shape: MascotShape::Smooth,
                    },
                    provider: "claude".to_owned(),
                    model: None,
                    effort: None,
                    permission_level: PermissionLevel::AskFirst,
                    tool_call_limit: None,
                    workspace: folder.to_string_lossy().into_owned(),
                })
            })
            .unwrap();
        let checkpoints = Checkpoints::new(scratch.path().join("data/checkpoints"), Vec::new());
        Self {
            folder: folder.to_string_lossy().into_owned(),
            scratch,
            store,
            checkpoints,
            bot_id: row.bot.id,
            conversation_id: row.current_conversation_id,
            next_event: 0,
        }
    }

    fn path(&self, path: &str) -> std::path::PathBuf {
        Path::new(&self.folder).join(path)
    }

    fn write(&self, path: &str, content: &[u8]) {
        let place = self.path(path);
        fs::create_dir_all(place.parent().unwrap()).unwrap();
        fs::write(place, content).unwrap();
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        fs::read(self.path(path)).ok()
    }

    /// Starts a turn: its `UserText` and the record before it.
    fn before(&mut self) -> i64 {
        let event = self
            .store
            .with(|store| store.append(self.conversation_id, &Event::user_text("go")))
            .unwrap();
        self.next_event = event;
        self.record(Some(event), CheckpointMoment::BeforeTurn)
            .unwrap();
        event
    }

    fn after(&self, turn: i64) {
        self.record(Some(turn), CheckpointMoment::AfterTurn)
            .unwrap();
    }

    fn record(&self, turn: Option<i64>, moment: CheckpointMoment) -> Result<i64, Skip> {
        self.checkpoints.record(
            &self.store,
            &Moment {
                conversation_id: self.conversation_id,
                bot_id: self.bot_id,
                workspace: &self.folder,
                turn_event_id: turn,
                event_id: turn,
                moment,
            },
        )
    }

    fn row(&self, id: i64) -> CheckpointRow {
        self.store
            .with(|store| {
                store.turn_checkpoint(self.conversation_id, id, CheckpointMoment::BeforeTurn)
            })
            .unwrap()
            .unwrap()
    }

    fn objects(&self) -> usize {
        let root = self.scratch.path().join("data/checkpoints/objects");
        fs::read_dir(root).map_or(0, |folders| {
            folders
                .flatten()
                .map(|folder| fs::read_dir(folder.path()).unwrap().count())
                .sum()
        })
    }

    fn restore(
        &self,
        turn: i64,
        paths: Option<&[String]>,
        confirm: bool,
    ) -> Result<Event, Refused> {
        let mut recorded = None;
        let store = self.store.clone();
        let conversation_id = self.conversation_id;
        self.checkpoints.restore(
            &self.store,
            &RestoreRequest {
                conversation_id,
                bot_id: self.bot_id,
                workspace: &self.folder,
                turn_event_id: turn,
                paths,
                confirm,
            },
            || false,
            |event| {
                recorded = Some(event.clone());
                store
                    .with(|store| store.append(conversation_id, &event))
                    .map_err(|error| error.to_string())
            },
        )?;
        Ok(recorded.unwrap())
    }

    fn listing(&self, turn: i64) -> tree::Listing {
        let row = self.row(turn);
        self.store
            .with(|store| tree::list(&mut Trees::new(store), &row.tree))
            .unwrap()
    }
}

#[test]
fn a_record_holds_each_file_with_its_size_and_hash() {
    let mut bench = Bench::new();
    bench.write("notes.txt", b"one");
    bench.write("src/main.rs", b"fn main() {}");
    let turn = bench.before();
    let listing = bench.listing(turn);
    let state = listing.files["src/main.rs"].state().unwrap();
    assert_eq!(state.kind, FileKind::File);
    assert_eq!(state.size, 12);
    assert_eq!(state.sha256, sha256_hex(b"fn main() {}"));
    assert!(state.kept);
    assert_eq!(listing.files["notes.txt"].state().unwrap().size, 3);
    assert!(listing.folders.contains("src"));
    let row = bench.row(turn);
    assert_eq!(row.summary.files, 2);
    assert_eq!(row.summary.bytes, 15);
    assert_eq!(row.summary.stored_bytes, 15);
}

#[test]
fn what_git_ignores_is_not_recorded() {
    let mut bench = Bench::new();
    bench.write(".gitignore", b"target/\n*.log\n");
    bench.write("target/debug/app", b"binary");
    bench.write("run.log", b"log");
    bench.write(".git/HEAD", b"ref: refs/heads/main");
    bench.write("sub/.gitignore", b"secret.txt\n");
    bench.write("sub/secret.txt", b"hidden");
    bench.write("sub/kept.txt", b"kept");
    bench.write(".hidden", b"dot files count");
    let turn = bench.before();
    let listing = bench.listing(turn);
    let paths: Vec<&str> = listing.files.keys().map(String::as_str).collect();
    assert_eq!(
        paths,
        [".gitignore", ".hidden", "sub/.gitignore", "sub/kept.txt"]
    );
}

#[test]
fn a_content_is_stored_once_and_an_unchanged_folder_stores_nothing() {
    let mut bench = Bench::new();
    bench.write("a.txt", b"same");
    bench.write("b.txt", b"same");
    let first = bench.before();
    assert_eq!(bench.objects(), 1);
    assert_eq!(bench.row(first).summary.stored_bytes, 4);
    bench.after(first);
    let second = bench.before();
    assert_eq!(bench.objects(), 1);
    assert_eq!(bench.row(second).summary.stored_bytes, 0);
    assert_eq!(bench.row(second).tree, bench.row(first).tree);
}

#[test]
fn a_large_file_has_its_hash_and_no_content() {
    let mut bench = Bench::new();
    let large = vec![b'x'; usize::try_from(CHECKPOINT_FILE_BYTES).unwrap() + 1];
    bench.write("large.bin", &large);
    let turn = bench.before();
    let state = bench.listing(turn).files["large.bin"].state().unwrap();
    assert!(!state.kept);
    assert_eq!(state.sha256, sha256_hex(&large));
    assert_eq!(state.size, CHECKPOINT_FILE_BYTES + 1);
    assert_eq!(bench.objects(), 0);
}

#[cfg(unix)]
#[test]
fn a_link_is_recorded_with_its_target_and_not_followed() {
    let mut bench = Bench::new();
    let outside = bench.scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.txt"), b"outside").unwrap();
    std::os::unix::fs::symlink(&outside, bench.path("away")).unwrap();
    let turn = bench.before();
    let listing = bench.listing(turn);
    let state = listing.files["away"].state().unwrap();
    assert_eq!(state.kind, FileKind::Link);
    assert_eq!(state.target.as_deref(), outside.to_str());
    assert!(!listing.files.contains_key("away/secret.txt"));
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_makes_the_record_fail_with_its_path() {
    use std::os::unix::fs::PermissionsExt;

    if crate::private::is_root() {
        return;
    }
    let bench = Bench::new();
    bench.write("locked.txt", b"locked");
    fs::set_permissions(bench.path("locked.txt"), fs::Permissions::from_mode(0o000)).unwrap();
    let skip = bench
        .record(None, CheckpointMoment::BeforeTurn)
        .unwrap_err();
    assert_eq!(skip.cause, CheckpointCause::Unreadable);
    assert_eq!(skip.path.as_deref(), Some("locked.txt"));
}

#[test]
fn a_store_that_cannot_be_written_makes_the_record_fail() {
    let bench = Bench::new();
    bench.write("a.txt", b"a");
    // A file where the contents' folder goes.
    fs::create_dir_all(bench.scratch.path().join("data")).unwrap();
    fs::write(bench.scratch.path().join("data/checkpoints"), b"in the way").unwrap();
    let skip = bench
        .record(None, CheckpointMoment::BeforeTurn)
        .unwrap_err();
    assert_eq!(skip.cause, CheckpointCause::Storage);
}

#[test]
fn a_turn_lists_what_it_added_changed_and_removed() {
    let mut bench = Bench::new();
    bench.write("kept.txt", b"kept");
    bench.write("changed.txt", b"old");
    bench.write("gone/removed.txt", b"bye");
    let turn = bench.before();
    bench.write("changed.txt", b"new");
    fs::remove_dir_all(bench.path("gone")).unwrap();
    bench.write("added.txt", b"hello");
    bench.after(turn);
    let changes = bench
        .checkpoints
        .changes(&bench.store, bench.conversation_id, turn)
        .unwrap();
    let listed: Vec<(&str, FileChangeKind)> = changes
        .changes
        .iter()
        .map(|change| (change.path.as_str(), change.kind))
        .collect();
    assert_eq!(
        listed,
        [
            ("added.txt", FileChangeKind::Added),
            ("changed.txt", FileChangeKind::Changed),
            ("gone/removed.txt", FileChangeKind::Removed),
        ]
    );
    let changed = &changes.changes[1];
    assert_eq!(changed.before.as_ref().unwrap().sha256, sha256_hex(b"old"));
    assert_eq!(changed.after.as_ref().unwrap().sha256, sha256_hex(b"new"));
}

#[test]
fn a_restore_puts_the_folder_back_and_removes_what_the_turn_added() {
    let mut bench = Bench::new();
    bench.write("a.txt", b"one");
    bench.write("deep/b.txt", b"two");
    let turn = bench.before();
    bench.write("a.txt", b"changed");
    fs::remove_file(bench.path("deep/b.txt")).unwrap();
    bench.write("new/c.txt", b"added");
    bench.after(turn);
    let Event::CheckpointRestored {
        restored,
        removed,
        left,
        ..
    } = bench.restore(turn, None, false).unwrap()
    else {
        unreachable!()
    };
    assert_eq!(restored, ["a.txt", "deep/b.txt"]);
    assert_eq!(removed, ["new/c.txt"]);
    assert!(left.is_empty());
    assert_eq!(bench.read("a.txt").as_deref(), Some(&b"one"[..]));
    assert_eq!(bench.read("deep/b.txt").as_deref(), Some(&b"two"[..]));
    assert!(
        !bench.path("new").exists(),
        "the folder the turn added is gone"
    );
    // The folder as it stood before the restore is recorded, and then as
    // the restore left it.
    let folder = bench.row(turn).folder;
    let moments = bench.store.with(|store| {
        let last = store.last_checkpoint(&folder).unwrap().unwrap();
        (
            last.summary.moment,
            store
                .turn_checkpoint(bench.conversation_id, turn, CheckpointMoment::BeforeRestore)
                .unwrap()
                .is_some(),
        )
    });
    assert_eq!(moments, (CheckpointMoment::AfterRestore, true));
}

#[test]
fn a_restore_of_named_paths_leaves_the_others() {
    let mut bench = Bench::new();
    bench.write("a.txt", b"one");
    bench.write("dir/b.txt", b"two");
    let turn = bench.before();
    bench.write("a.txt", b"changed");
    bench.write("dir/b.txt", b"changed");
    bench.after(turn);
    bench
        .restore(turn, Some(&["dir".to_owned()]), false)
        .unwrap();
    assert_eq!(bench.read("a.txt").as_deref(), Some(&b"changed"[..]));
    assert_eq!(bench.read("dir/b.txt").as_deref(), Some(&b"two"[..]));
}

#[test]
fn a_file_changed_since_the_last_record_needs_a_confirmation() {
    let mut bench = Bench::new();
    bench.write("a.txt", b"one");
    let turn = bench.before();
    bench.write("a.txt", b"by the turn");
    bench.after(turn);
    // Another hand, after the turn.
    bench.write("a.txt", b"by a person, longer");
    let refused = bench.restore(turn, None, false).unwrap_err();
    assert_eq!(refused.cause, RestoreRefusal::Conflicts);
    assert_eq!(refused.conflicts, ["a.txt"]);
    assert_eq!(
        bench.read("a.txt").as_deref(),
        Some(&b"by a person, longer"[..])
    );
    // A refusal stores no record, so asking again is refused again.
    let again = bench.restore(turn, None, false).unwrap_err();
    assert_eq!(again.conflicts, ["a.txt"]);
    bench.restore(turn, None, true).unwrap();
    assert_eq!(bench.read("a.txt").as_deref(), Some(&b"one"[..]));
    // A second restore right after finds nothing changed by another hand.
    bench.restore(turn, None, false).unwrap();
}

#[test]
fn a_file_with_no_content_kept_is_left_and_named() {
    let mut bench = Bench::new();
    let large = vec![b'x'; usize::try_from(CHECKPOINT_FILE_BYTES).unwrap() + 1];
    bench.write("large.bin", &large);
    bench.write("small.txt", b"small");
    let turn = bench.before();
    bench.write("large.bin", b"shrunk");
    bench.write("small.txt", b"changed");
    bench.after(turn);
    let Event::CheckpointRestored { restored, left, .. } =
        bench.restore(turn, None, false).unwrap()
    else {
        unreachable!()
    };
    assert_eq!(restored, ["small.txt"]);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].path, "large.bin");
    assert_eq!(left[0].cause, LeftCause::NotKept);
    assert_eq!(bench.read("large.bin").as_deref(), Some(&b"shrunk"[..]));
}

#[cfg(unix)]
#[test]
fn a_restore_never_writes_through_a_link() {
    let mut bench = Bench::new();
    bench.write("dir/a.txt", b"one");
    let turn = bench.before();
    fs::remove_dir_all(bench.path("dir")).unwrap();
    let outside = bench.scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, bench.path("dir")).unwrap();
    bench.after(turn);
    let Event::CheckpointRestored { left, .. } = bench
        .restore(turn, Some(&["dir/a.txt".to_owned()]), false)
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].cause, LeftCause::Failed);
    assert!(!outside.join("a.txt").exists());
}

#[test]
fn a_restore_refuses_a_path_outside_the_folder() {
    let mut bench = Bench::new();
    let turn = bench.before();
    bench.after(turn);
    for path in ["../x", "/etc/passwd", "a/./b", ""] {
        let refused = bench
            .restore(turn, Some(&[path.to_owned()]), false)
            .unwrap_err();
        assert_eq!(refused.cause, RestoreRefusal::InvalidPath, "{path}");
    }
}

#[test]
fn a_sweep_removes_what_no_record_names() {
    let mut bench = Bench::new();
    bench.write("a.txt", b"one");
    let turn = bench.before();
    assert_eq!(bench.objects(), 1);
    bench.conversation_id = bench
        .store
        .with(|store| store.delete_history(bench.bot_id))
        .unwrap()
        .unwrap();
    assert_eq!(bench.checkpoints.sweep(&bench.store).unwrap(), 1);
    assert_eq!(bench.objects(), 0);
    assert!(
        bench
            .store
            .with(|store| store.checkpoint_tree_hashes())
            .unwrap()
            .is_empty()
    );
    let _ = turn;
    // A record after the sweep stores the content again.
    bench.before();
    assert_eq!(bench.objects(), 1);
}

#[test]
fn a_restore_never_removes_a_file_the_record_left_out_as_ignored() {
    let mut bench = Bench::new();
    bench.write(".gitignore", b"secret.env\n*.log\n!keep.log\n");
    bench.write("secret.env", b"KEY=1");
    bench.write("deep/.gitignore", b"cache/\n");
    bench.write("deep/cache/data.bin", b"cached");
    let turn = bench.before();
    // The turn stops ignoring them, and adds files of its own.
    bench.write(".gitignore", b"");
    bench.write("deep/.gitignore", b"");
    bench.write("keep.log", b"added");
    bench.write("new.txt", b"added");
    bench.after(turn);
    let Event::CheckpointRestored {
        restored,
        removed,
        left,
        ..
    } = bench.restore(turn, None, false).unwrap()
    else {
        unreachable!()
    };
    assert_eq!(restored, [".gitignore", "deep/.gitignore"]);
    // `keep.log` was not ignored before the turn: the turn added it.
    assert_eq!(removed, ["keep.log", "new.txt"]);
    let left: Vec<(&str, LeftCause)> = left
        .iter()
        .map(|file| (file.path.as_str(), file.cause))
        .collect();
    assert_eq!(
        left,
        [
            ("deep/cache/data.bin", LeftCause::Ignored),
            ("secret.env", LeftCause::Ignored)
        ]
    );
    assert_eq!(bench.read("secret.env").as_deref(), Some(&b"KEY=1"[..]));
    assert_eq!(
        bench.read("deep/cache/data.bin").as_deref(),
        Some(&b"cached"[..])
    );
}

#[test]
fn a_restore_over_a_file_git_ignores_now_needs_a_confirmation() {
    let mut bench = Bench::new();
    bench.write("notes.txt", b"before");
    let turn = bench.before();
    // The turn hides the file from git, then another hand writes it: no
    // record holds what it holds now.
    bench.write(".gitignore", b"notes.txt\n");
    bench.after(turn);
    bench.write("notes.txt", b"unrecorded work");
    let refused = bench.restore(turn, None, false).unwrap_err();
    assert_eq!(refused.cause, RestoreRefusal::Conflicts);
    assert_eq!(refused.conflicts, ["notes.txt"]);
    assert_eq!(
        bench.read("notes.txt").as_deref(),
        Some(&b"unrecorded work"[..])
    );
    bench.restore(turn, None, true).unwrap();
    assert_eq!(bench.read("notes.txt").as_deref(), Some(&b"before"[..]));
    assert_eq!(bench.read(".gitignore"), None);
}

#[test]
fn a_restore_over_a_file_whose_content_no_record_kept_needs_a_confirmation() {
    let mut bench = Bench::new();
    bench.write("a.txt", b"one");
    let first = bench.before();
    bench.after(first);
    // A person adds a file too large to keep, and the next turn finds it.
    let large = vec![b'x'; usize::try_from(CHECKPOINT_FILE_BYTES).unwrap() + 1];
    bench.write("data.csv", &large);
    let second = bench.before();
    bench.after(second);
    let refused = bench.restore(first, None, false).unwrap_err();
    assert_eq!(refused.cause, RestoreRefusal::Conflicts);
    assert_eq!(refused.conflicts, ["data.csv"]);
    assert_eq!(bench.read("data.csv").as_deref(), Some(&large[..]));
    let Event::CheckpointRestored { removed, .. } = bench.restore(first, None, true).unwrap()
    else {
        unreachable!()
    };
    assert_eq!(removed, ["data.csv"]);
}

#[cfg(unix)]
fn mode(bench: &Bench, path: &str) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(bench.path(path))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

#[cfg(unix)]
fn chmod(bench: &Bench, path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(bench.path(path), fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn a_restore_brings_back_the_permission_bits_and_never_set_user_id() {
    let mut bench = Bench::new();
    bench.write("token.txt", b"KEY=1");
    chmod(&bench, "token.txt", 0o600);
    bench.write("run.sh", b"echo");
    chmod(&bench, "run.sh", 0o750);
    bench.write("tool", b"binary");
    chmod(&bench, "tool", 0o4755);
    let large = vec![b'x'; usize::try_from(CHECKPOINT_FILE_BYTES).unwrap() + 1];
    bench.write("large.bin", &large);
    chmod(&bench, "large.bin", 0o640);
    let turn = bench.before();
    fs::remove_file(bench.path("token.txt")).unwrap();
    fs::remove_file(bench.path("tool")).unwrap();
    chmod(&bench, "run.sh", 0o644);
    chmod(&bench, "large.bin", 0o666);
    bench.after(turn);
    let changes = bench
        .checkpoints
        .changes(&bench.store, bench.conversation_id, turn)
        .unwrap();
    let listed: Vec<(&str, FileChangeKind)> = changes
        .changes
        .iter()
        .map(|change| (change.path.as_str(), change.kind))
        .collect();
    assert_eq!(
        listed,
        [
            ("large.bin", FileChangeKind::Changed),
            ("run.sh", FileChangeKind::Changed),
            ("token.txt", FileChangeKind::Removed),
            ("tool", FileChangeKind::Removed),
        ]
    );
    assert_eq!(
        changes.changes[1].before.as_ref().unwrap().mode,
        Some(0o750)
    );
    let Event::CheckpointRestored { restored, left, .. } =
        bench.restore(turn, None, false).unwrap()
    else {
        unreachable!()
    };
    assert_eq!(restored, ["large.bin", "run.sh", "token.txt", "tool"]);
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(mode(&bench, "token.txt"), 0o600);
    assert_eq!(mode(&bench, "run.sh"), 0o750);
    assert_eq!(mode(&bench, "large.bin"), 0o640);
    assert_eq!(mode(&bench, "tool"), 0o755, "no set-user-id comes back");
    assert_eq!(bench.read("token.txt").as_deref(), Some(&b"KEY=1"[..]));
}

#[cfg(unix)]
struct Draw(u64);

#[cfg(unix)]
impl Draw {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }

    fn path(&mut self) -> String {
        const PARTS: [&str; 4] = ["a", "b", "c", "d"];
        let depth = 1 + self.next(3);
        (0..depth)
            .map(|_| PARTS[usize::try_from(self.next(4)).unwrap()])
            .collect::<Vec<_>>()
            .join("/")
    }

    fn mode(&mut self) -> u32 {
        [0o600, 0o640, 0o644, 0o700, 0o755][usize::try_from(self.next(5)).unwrap()]
    }
}

#[cfg(unix)]
fn on_disk(folder: &Path) -> std::collections::BTreeMap<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let mut found = std::collections::BTreeMap::new();
    let mut next = vec![folder.to_owned()];
    while let Some(dir) = next.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let name = path
                .strip_prefix(folder)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let state = if metadata.file_type().is_symlink() {
                format!("link {}", fs::read_link(&path).unwrap().display())
            } else if metadata.is_dir() {
                next.push(path);
                "folder".to_owned()
            } else {
                format!(
                    "file {:o} {}",
                    metadata.permissions().mode() & 0o7777,
                    sha256_hex(&fs::read(&path).unwrap())
                )
            };
            found.insert(name, state);
        }
    }
    found
}

#[cfg(unix)]
fn mutate(bench: &Bench, draw: &mut Draw) {
    use std::os::unix::fs::PermissionsExt;
    let path = draw.path();
    let place = bench.path(&path);
    if fs::symlink_metadata(&place).is_ok_and(|metadata| metadata.is_dir()) {
        if draw.next(2) == 0 {
            fs::remove_dir_all(&place).unwrap();
        }
        return;
    }
    let mut ancestor = place.parent();
    while let Some(dir) = ancestor {
        if dir == Path::new(&bench.folder) {
            break;
        }
        if fs::symlink_metadata(dir).is_ok_and(|metadata| !metadata.is_dir()) {
            fs::remove_file(dir).unwrap();
        }
        ancestor = dir.parent();
    }
    fs::create_dir_all(place.parent().unwrap()).unwrap();
    match draw.next(5) {
        0 => {
            fs::remove_file(&place).ok();
        }
        1 => {
            fs::remove_file(&place).ok();
            std::os::unix::fs::symlink(format!("target-{}", draw.next(3)), &place).unwrap();
        }
        2 if place.is_file() => {
            fs::set_permissions(&place, fs::Permissions::from_mode(draw.mode())).unwrap();
        }
        _ => {
            fs::remove_file(&place).ok();
            fs::write(&place, format!("content {}", draw.next(4))).unwrap();
            fs::set_permissions(&place, fs::Permissions::from_mode(draw.mode())).unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn any_folder_a_turn_changes_comes_back_as_it_was() {
    for seed in 0..200 {
        let mut bench = Bench::new();
        let mut draw = Draw(seed);
        for _ in 0..12 {
            mutate(&bench, &mut draw);
        }
        let before = on_disk(Path::new(&bench.folder));
        let turn = bench.before();
        for _ in 0..1 + draw.next(10) {
            mutate(&bench, &mut draw);
        }
        bench.after(turn);
        let Event::CheckpointRestored { left, .. } = bench
            .restore(turn, None, false)
            .unwrap_or_else(|refused| panic!("seed {seed}: {refused:?}"))
        else {
            unreachable!()
        };
        assert!(left.is_empty(), "seed {seed}: {left:?}");
        assert_eq!(on_disk(Path::new(&bench.folder)), before, "seed {seed}");
    }
}

// US-029 of the parity PRD: a prune keeps the records of the newest turns.

impl Bench {
    /// A turn whose folder holds `content` in `a.txt` before and after it.
    fn turn_with(&mut self, content: &[u8]) -> i64 {
        self.write("a.txt", content);
        let turn = self.before();
        self.after(turn);
        turn
    }

    fn turns(&self) -> Vec<Option<i64>> {
        self.store
            .with(|store| store.checkpoint_turns(&self.canonical()))
            .unwrap()
            .into_iter()
            .map(|turn| turn.turn_event_id)
            .collect()
    }

    fn canonical(&self) -> String {
        folder_key(&self.folder)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }
}

#[test]
fn a_prune_keeps_the_newest_turns_and_sweeps_what_the_oldest_alone_named() {
    let mut bench = Bench::new();
    let turns: Vec<i64> = (0..21)
        .map(|index| bench.turn_with(format!("v{index}").as_bytes()))
        .collect();
    assert_eq!(bench.objects(), 21);
    let pruned = bench
        .checkpoints
        .prune(&bench.store, Retention::DEFAULT)
        .unwrap();
    assert_eq!(pruned, 1);
    let kept = bench.turns();
    assert_eq!(kept.len(), 20);
    assert!(!kept.contains(&Some(turns[0])));
    assert!(kept.contains(&Some(turns[1])));
    // "v0" was named by the oldest turn alone.
    assert_eq!(bench.objects(), 20);
    let refused = bench.restore(turns[0], None, true).unwrap_err();
    assert_eq!(refused.cause, RestoreRefusal::Pruned);
    let message = bench
        .checkpoints
        .changes(&bench.store, bench.conversation_id, turns[0])
        .unwrap_err();
    assert!(message.contains("pruned"), "{message}");
    assert!(
        bench
            .checkpoints
            .changes(&bench.store, bench.conversation_id, turns[1])
            .is_ok()
    );
}

#[test]
fn a_prune_over_the_size_takes_the_oldest_turn_of_each_folder_and_never_the_newest() {
    let mut bench = Bench::new();
    let other = bench.scratch.path().join("other");
    fs::create_dir(&other).unwrap();
    let other = other.to_string_lossy().into_owned();
    let record_other = |bench: &mut Bench, content: &str| {
        fs::write(Path::new(&other).join("b.txt"), content).unwrap();
        let event = bench
            .store
            .with(|store| store.append(bench.conversation_id, &Event::user_text("go")))
            .unwrap();
        bench
            .checkpoints
            .record(
                &bench.store,
                &Moment {
                    conversation_id: bench.conversation_id,
                    bot_id: bench.bot_id,
                    workspace: &other,
                    turn_event_id: Some(event),
                    event_id: Some(event),
                    moment: CheckpointMoment::BeforeTurn,
                },
            )
            .unwrap();
    };
    for index in 0..3 {
        bench.turn_with(format!("a{index}").repeat(1000).as_bytes());
        record_other(&mut bench, &format!("b{index}").repeat(1000));
    }
    // Six contents of 2,000 bytes: room for four, the two newest turns of
    // each folder.
    let keep = Retention {
        turns: 20,
        bytes: 4 * 2000,
    };
    let pruned = bench.checkpoints.prune(&bench.store, keep).unwrap();
    assert_eq!(pruned, 2, "one round takes the oldest turn of each folder");
    assert_eq!(bench.turns().len(), 2);

    // A store that can never fit keeps the newest turn of each folder.
    let keep = Retention {
        turns: 20,
        bytes: 0,
    };
    bench.checkpoints.prune(&bench.store, keep).unwrap();
    assert_eq!(bench.turns().len(), 1);
    assert_eq!(bench.objects(), 2);
    let folders = bench
        .store
        .with(|store| store.checkpoint_folders())
        .unwrap();
    assert_eq!(folders.len(), 2);
}

#[test]
fn a_folder_missing_on_disk_keeps_its_records() {
    let mut bench = Bench::new();
    for index in 0..3 {
        bench.turn_with(format!("v{index}").as_bytes());
    }
    let canonical = bench.canonical();
    fs::remove_dir_all(&bench.folder).unwrap();
    let keep = Retention { turns: 1, bytes: 0 };
    assert_eq!(bench.checkpoints.prune(&bench.store, keep).unwrap(), 0);
    let turns = bench
        .store
        .with(|store| store.checkpoint_turns(&canonical))
        .unwrap();
    assert_eq!(turns.len(), 3);
    assert_eq!(bench.objects(), 3);
}
