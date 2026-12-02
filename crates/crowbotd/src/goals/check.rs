//! One check of a goal: a command a person wrote, which a person or a rule
//! allowed, run by the daemon in the bot's folder with the system's shell
//! (`sh -c` on Unix, PowerShell on Windows, the readings the approval rules
//! take of a command), under the guard that ends it with the daemon, in a
//! process group of its own that the daemon ends after `CHECK_TIMEOUT` or
//! when a person stops it.

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::{CHECK_OUTPUT_CHARACTERS, CHECK_READ_BYTES, CHECK_TIMEOUT};

/// How a check ended, with the end of what it printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckEnd {
    Passed {
        output: String,
    },
    Failed {
        exit_code: Option<i32>,
        output: String,
    },
    TimedOut {
        output: String,
    },
    NotRun {
        message: String,
    },
}

/// The shell that runs a check, and its arguments before the command.
fn shell() -> (&'static str, &'static [&'static str]) {
    if cfg!(windows) {
        (
            "powershell.exe",
            &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"],
        )
    } else {
        ("sh", &["-c"])
    }
}

/// What a reader of one output stream kept so far: the reader writes it as
/// it reads, so that a check ended before its streams closed still gives
/// what it printed.
pub type Kept = Arc<Mutex<Vec<u8>>>;

/// Reads the stream to its end in a task of its own and keeps its last
/// `CHECK_READ_BYTES`. The pipe stays open until the check closes it: a
/// check that prints much (a verbose test run) ends as it would in a
/// terminal, and its end, where a failure is told, is what comes back to
/// the bot. Aborting the task drops the pipe, even one that a process the
/// daemon could not end still holds open.
pub fn read_tail(
    stream: Option<impl AsyncRead + Unpin + Send + 'static>,
) -> (Kept, JoinHandle<()>) {
    let kept = Kept::default();
    let writer = Arc::clone(&kept);
    let task = tokio::spawn(async move {
        let Some(mut stream) = stream else {
            return;
        };
        let mut chunk = vec![0; 64 << 10];
        loop {
            let read = match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            let mut output = writer.lock().unwrap_or_else(PoisonError::into_inner);
            output.extend_from_slice(&chunk[..read]);
            if output.len() > CHECK_READ_BYTES * 2 {
                let excess = output.len() - CHECK_READ_BYTES;
                output.drain(..excess);
            }
        }
    });
    (kept, task)
}

/// What a reader kept so far, cut to its last `CHECK_READ_BYTES`.
pub fn kept_text(kept: &Kept) -> String {
    let bytes = kept.lock().unwrap_or_else(PoisonError::into_inner);
    let start = bytes.len().saturating_sub(CHECK_READ_BYTES);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// What the check printed so far: its standard output, then its standard
/// error, each cut to its last `CHECK_READ_BYTES`.
fn printed(out: &Kept, err: &Kept) -> String {
    let last = kept_text;
    let mut output = last(out);
    let err = last(err);
    if !err.trim().is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&err);
    }
    output
}

/// The end of what a check printed before it ran too long, then the line
/// that says so (Hermes Agent's timed-out gate keeps its tail too).
fn timed_out(output: &str, limit: Duration) -> String {
    let line = format!(
        "[The check ran longer than {} seconds, so Crow Bot ended it.]",
        limit.as_secs()
    );
    let kept = tail(output);
    if kept.is_empty() {
        line
    } else {
        format!("{kept}\n{line}")
    }
}

/// The end of the output, cut at a character, with a line that says so.
pub fn tail(output: &str) -> String {
    let output = output.trim_end();
    let count = output.chars().count();
    if count <= CHECK_OUTPUT_CHARACTERS {
        return output.to_owned();
    }
    let kept: String = output
        .chars()
        .skip(count - CHECK_OUTPUT_CHARACTERS)
        .collect();
    format!(
        "[The output was longer: its last {CHECK_OUTPUT_CHARACTERS} characters follow.]\n{kept}"
    )
}

/// Runs the check, or ends it when `cancel` fires: `None` then.
pub async fn run(command: &str, folder: &Path, cancel: oneshot::Receiver<()>) -> Option<CheckEnd> {
    run_within(command, folder, cancel, crate::guard::scaled(CHECK_TIMEOUT)).await
}

/// Runs the check for `limit` at most.
async fn run_within(
    command: &str,
    folder: &Path,
    cancel: oneshot::Receiver<()>,
    limit: Duration,
) -> Option<CheckEnd> {
    let (program, before) = shell();
    let mut args: Vec<String> = before.iter().map(|arg| (*arg).to_owned()).collect();
    args.push(command.to_owned());
    let (program, args) = crate::lifetime::guarded(Path::new(program), &args);
    let mut process = Command::new(program);
    process
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    process.process_group(0);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        process.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => {
            return Some(CheckEnd::NotRun {
                message: format!("The check did not start: {error}."),
            });
        }
    };
    let group = child.id();
    let (out, mut out_task) = read_tail(child.stdout.take());
    let (err, mut err_task) = read_tail(child.stderr.take());
    // The check ends when its process ended and both streams closed: a
    // process it left behind that holds a stream keeps it running, as in a
    // terminal, until its limit.
    let ended = {
        let finished = async {
            let status = child.wait().await;
            let _ = (&mut out_task).await;
            let _ = (&mut err_task).await;
            status
        };
        tokio::select! {
            ended = tokio::time::timeout(limit, finished) => Some(ended),
            _ = cancel => None,
        }
    };
    // A reader still running holds a pipe that no process of the group
    // closes: what it read so far is kept, and the pipe goes with it.
    out_task.abort();
    err_task.abort();
    let Some(ended) = ended else {
        end_group(group);
        return None;
    };
    let Ok(status) = ended else {
        end_group(group);
        return Some(CheckEnd::TimedOut {
            output: timed_out(&printed(&out, &err), limit),
        });
    };
    let output = tail(&printed(&out, &err));
    Some(match status {
        Ok(status) if status.success() => CheckEnd::Passed { output },
        Ok(status) => CheckEnd::Failed {
            exit_code: status.code(),
            output,
        },
        Err(error) => CheckEnd::NotRun {
            message: format!("The check failed to run: {error}."),
        },
    })
}

/// Ends the check's process group: the guard, the shell, and what it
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
    // On Windows the child is killed when it is dropped (`kill_on_drop`),
    // and the daemon's job holds what it started.
    #[cfg(windows)]
    let _ = group;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_output_keeps_its_end() {
        let output = format!("{}end", "x".repeat(CHECK_OUTPUT_CHARACTERS * 2));
        let kept = tail(&output);
        assert!(kept.starts_with("[The output was longer"), "{kept}");
        assert!(kept.ends_with("end"), "{kept}");
        assert_eq!(tail("short\n\n"), "short");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_check_passes_fails_and_stops() {
        let folder = std::env::temp_dir();
        let (_keep, cancel) = oneshot::channel();
        assert_eq!(
            run("echo fine", &folder, cancel).await,
            Some(CheckEnd::Passed {
                output: "fine".to_owned()
            })
        );
        let (_keep, cancel) = oneshot::channel();
        assert_eq!(
            run("echo out; echo err >&2; exit 3", &folder, cancel).await,
            Some(CheckEnd::Failed {
                exit_code: Some(3),
                output: "out\nerr".to_owned()
            })
        );
        let (stop, cancel) = oneshot::channel();
        let running = tokio::spawn(async move { run("sleep 30", &folder, cancel).await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        stop.send(()).ok();
        let started = std::time::Instant::now();
        assert_eq!(running.await.unwrap(), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn a_timed_out_check_keeps_the_end_of_its_output_then_says_so() {
        let limit = Duration::from_secs(300);
        let line = "[The check ran longer than 300 seconds, so Crow Bot ended it.]";
        assert_eq!(timed_out("", limit), line);
        assert_eq!(timed_out("  \n", limit), line);
        assert_eq!(timed_out("started\n", limit), format!("started\n{line}"));
        let long = format!("{}end", "x".repeat(CHECK_OUTPUT_CHARACTERS * 2));
        let kept = timed_out(&long, limit);
        assert!(kept.starts_with("[The output was longer"), "{kept}");
        assert!(kept.ends_with(&format!("xend\n{line}")), "{kept}");
        let printed = kept.lines().nth(1).unwrap();
        assert_eq!(printed.chars().count(), CHECK_OUTPUT_CHARACTERS);
        assert!(printed.ends_with("end"));
    }

    /// A check that runs past its limit is ended with what it printed so
    /// far, or with the line that says so alone when it printed nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_check_past_its_limit_keeps_what_it_printed() {
        let folder = std::env::temp_dir();
        let limit = Duration::from_secs(1);
        let line = "[The check ran longer than 1 seconds, so Crow Bot ended it.]";
        let (_keep, cancel) = oneshot::channel();
        assert_eq!(
            run_within(
                "echo started; echo trouble >&2; sleep 30",
                &folder,
                cancel,
                limit
            )
            .await,
            Some(CheckEnd::TimedOut {
                output: format!("started\ntrouble\n{line}")
            })
        );
        let (_keep, cancel) = oneshot::channel();
        assert_eq!(
            run_within("sleep 30", &folder, cancel, limit).await,
            Some(CheckEnd::TimedOut {
                output: line.to_owned()
            })
        );
        let (_keep, cancel) = oneshot::channel();
        let much = CHECK_OUTPUT_CHARACTERS * 3;
        let command = format!("head -c {much} /dev/zero | tr '\\0' x; echo; echo last; sleep 30");
        match run_within(&command, &folder, cancel, limit).await {
            Some(CheckEnd::TimedOut { output }) => {
                assert!(output.starts_with("[The output was longer"), "{output}");
                assert!(output.ends_with(&format!("x\nlast\n{line}")), "{output}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// A process the check left behind in a session of its own, out of the
    /// group the daemon ends, keeps its standard output open: the check
    /// still ends at its limit, with what was read.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_check_whose_child_holds_a_pipe_ends_at_its_limit() {
        let folder = std::env::temp_dir();
        let limit = Duration::from_secs(1);
        let (_keep, cancel) = oneshot::channel();
        let started = std::time::Instant::now();
        let ended = run_within("echo before; setsid sleep 4 &", &folder, cancel, limit).await;
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            ended,
            Some(CheckEnd::TimedOut {
                output: "before\n[The check ran longer than 1 seconds, so Crow Bot ended it.]"
                    .to_owned()
            })
        );
    }

    /// A check that prints more than the daemon keeps still passes, and
    /// what comes back is the end of what it printed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_check_that_prints_much_passes_with_its_end() {
        let folder = std::env::temp_dir();
        let (_keep, cancel) = oneshot::channel();
        let much = CHECK_READ_BYTES * 3;
        let command = format!("head -c {much} /dev/zero | tr '\\0' x; echo; echo the end");
        match run(&command, &folder, cancel).await {
            Some(CheckEnd::Passed { output }) => {
                assert!(output.ends_with("x\nthe end"), "{output}")
            }
            other => panic!("{other:?}"),
        }
    }
}
