//! The guard script of a routine (US-035): a program of the bot's folder,
//! recorded with the hash of its content, that runs before each run and
//! decides whether the bot is needed, so that a run with nothing new costs
//! no turn. A script whose content changed is recorded again on Full
//! access and pauses its routine on Ask first (`daemon/routines.rs`).
//!
//! The script runs in the bot's folder, under the guard that ends it with
//! the daemon (`lifetime.rs`), in a process group of its own that the daemon
//! ends when it runs past `SCRIPT_TIMEOUT`. No output, or a last line
//! `{"wakeAgent": false}`, means the bot is not needed. Its standard error
//! is read as it runs: a script that fails or runs too long reports its end
//! (`CHECK_OUTPUT_CHARACTERS`, as a goal's check does), and one that
//! succeeds keeps it from the agent.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use crowbot_protocol::RoutineScript;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{SCRIPT_OUTPUT_BYTES, SCRIPT_TIMEOUT};
use crate::digest::sha256_hex;
use crate::goals::{Kept, kept_text, read_tail, tail};

/// How long a script that ran too long, once ended, has to close its
/// standard error, so that what it wrote last is read.
const STDERR_DRAIN: Duration = Duration::from_secs(1);

/// How a guard script's content compares with the hash its routine stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// It is the content the routine recorded.
    Recorded,
    /// It changed: this is the SHA-256 of what the file holds now.
    Changed(String),
}

/// How a guard script ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptEnd {
    /// It found nothing new.
    Silent,
    /// It printed this, which comes before the routine's prompt.
    Wake(String),
    /// It failed, or ran too long, for this reason.
    Failed(String),
}

/// Reads the script and compares its content with the recorded hash. A
/// script that cannot be read fails, as a run of it would.
pub async fn check(script: &RoutineScript) -> Result<Content, ScriptEnd> {
    let content = tokio::fs::read(&script.path)
        .await
        .map_err(|error| ScriptEnd::Failed(format!("The script cannot be read: {error}.")))?;
    let hash = sha256_hex(&content);
    Ok(if hash == script.hash {
        Content::Recorded
    } else {
        Content::Changed(hash)
    })
}

/// Runs the script, once `check` found its content recorded or the daemon
/// recorded it.
pub async fn run(script: &RoutineScript, folder: &Path) -> ScriptEnd {
    let path = Path::new(&script.path);
    let (program, args) = crate::lifetime::guarded(path, &[]);
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return ScriptEnd::Failed(format!("The script did not start: {error}."));
        }
    };
    let group = child.id();
    let (stderr, mut reading) = read_tail(child.stderr.take());
    let mut stdout = child.stdout.take();
    let finished = async {
        let mut output = Vec::new();
        if let Some(stdout) = stdout.as_mut() {
            let mut limited = stdout.take(u64::try_from(SCRIPT_OUTPUT_BYTES).unwrap_or(u64::MAX));
            limited.read_to_end(&mut output).await.ok();
        }
        // What the script prints past the limit is not read: the pipe is
        // closed, and the script ends as it ends.
        drop(stdout.take());
        (child.wait().await, output)
    };
    let limit = crate::guard::scaled(SCRIPT_TIMEOUT);
    let (status, output) = match tokio::time::timeout(limit, finished).await {
        Ok(ended) => ended,
        Err(_) => {
            end_group(group);
            // A process the group left behind may hold the pipe: the reader
            // gets a moment to read what is there, and is then dropped.
            if tokio::time::timeout(STDERR_DRAIN, &mut reading)
                .await
                .is_err()
            {
                reading.abort();
            }
            return ScriptEnd::Failed(with_stderr(
                format!(
                    "The script ran longer than {} seconds, so Crow Bot ended it.",
                    limit.as_secs()
                ),
                &stderr,
            ));
        }
    };
    match status {
        Ok(status) if status.success() => {
            // What a script that succeeds writes to standard error stays out
            // of the agent's prompt.
            reading.abort();
        }
        Ok(status) => {
            if tokio::time::timeout(STDERR_DRAIN, &mut reading)
                .await
                .is_err()
            {
                reading.abort();
            }
            return ScriptEnd::Failed(with_stderr(
                format!("The script ended with {status}."),
                &stderr,
            ));
        }
        Err(error) => {
            reading.abort();
            return ScriptEnd::Failed(format!("The script failed: {error}."));
        }
    }
    read_output(&String::from_utf8_lossy(&output))
}

/// Why the script failed, then the end of its standard error, when it wrote
/// any (US-030 of the parity PRD).
fn with_stderr(message: String, stderr: &Kept) -> String {
    let written = tail(&kept_text(stderr));
    if written.trim().is_empty() {
        message
    } else {
        format!("{message} Its standard error ends with:\n{written}")
    }
}

/// What a script's output asks for.
pub fn read_output(output: &str) -> ScriptEnd {
    let output = output.trim();
    if output.is_empty() {
        return ScriptEnd::Silent;
    }
    let last = output.lines().rev().find(|line| !line.trim().is_empty());
    let asleep = last
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .is_some_and(|value| value.get("wakeAgent") == Some(&serde_json::Value::Bool(false)));
    if asleep {
        ScriptEnd::Silent
    } else {
        ScriptEnd::Wake(output.to_owned())
    }
}

/// Ends the script's process group: the guard, the script, and what it
/// started.
#[allow(clippy::needless_pass_by_value)]
fn end_group(group: Option<u32>) {
    #[cfg(unix)]
    if let Some(group) = group.and_then(|id| i32::try_from(id).ok()) {
        // SAFETY: `kill` takes plain integers; a group that is gone is an
        // error it reports, with no other effect.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    // On Windows the child is killed when it is dropped (`kill_on_drop`).
    #[cfg(windows)]
    let _ = group;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_output_or_a_last_line_that_says_so_needs_no_bot() {
        assert_eq!(read_output("  \n"), ScriptEnd::Silent);
        assert_eq!(
            read_output("checked 4 feeds\n{\"wakeAgent\": false}\n"),
            ScriptEnd::Silent
        );
        assert_eq!(
            read_output("2 new mails\n"),
            ScriptEnd::Wake("2 new mails".to_owned())
        );
        assert_eq!(
            read_output("{\"wakeAgent\": true}"),
            ScriptEnd::Wake("{\"wakeAgent\": true}".to_owned())
        );
    }
}
