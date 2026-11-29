//! One check of a goal: a command a person wrote, which a person or a rule
//! allowed, run by the daemon in the bot's folder with the system's shell
//! (`sh -c` on Unix, PowerShell on Windows, the readings the approval rules
//! take of a command), under the guard that ends it with the daemon, in a
//! process group of its own that the daemon ends after `CHECK_TIMEOUT` or
//! when a person stops it.

use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::oneshot;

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

/// Reads the stream to its end and keeps its last `CHECK_READ_BYTES`. The
/// pipe stays open until the check closes it: a check that prints much
/// (a verbose test run) ends as it would in a terminal, and its end, where
/// a failure is told, is what comes back to the bot.
async fn read_tail(stream: Option<impl AsyncRead + Unpin>) -> Vec<u8> {
    let mut output = Vec::new();
    let Some(mut stream) = stream else {
        return output;
    };
    let mut chunk = vec![0; 64 << 10];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => output.extend_from_slice(&chunk[..read]),
        }
        if output.len() > CHECK_READ_BYTES * 2 {
            output.drain(..output.len() - CHECK_READ_BYTES);
        }
    }
    if output.len() > CHECK_READ_BYTES {
        output.drain(..output.len() - CHECK_READ_BYTES);
    }
    output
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
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let finished = async {
        let (out, err) = tokio::join!(read_tail(stdout), read_tail(stderr));
        let mut output = String::from_utf8_lossy(&out).into_owned();
        let err = String::from_utf8_lossy(&err);
        if !err.trim().is_empty() {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&err);
        }
        (child.wait().await, output)
    };
    let limit = crate::guard::scaled(CHECK_TIMEOUT);
    let ended = tokio::select! {
        ended = tokio::time::timeout(limit, finished) => ended,
        _ = cancel => {
            end_group(group);
            return None;
        }
    };
    let Ok((status, output)) = ended else {
        end_group(group);
        return Some(CheckEnd::TimedOut {
            output: format!(
                "[The check ran longer than {} seconds, so Crow Bot ended it.]",
                limit.as_secs()
            ),
        });
    };
    let output = tail(&output);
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
