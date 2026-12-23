//! Starting other programs without holding up the daemon.

use std::io::{self, Read};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use tokio::net::unix::pipe;
use tokio::process::{Child, Command};

/// Longest wait for a program to start. Normally it takes a few milliseconds.
const START_LIMIT: Duration = Duration::from_secs(5);

/// Start `command`.
///
/// The system call returns only once the new program runs. If the new process gets
/// stuck before that, a thread waits for it forever. The daemon has only a few threads
/// for all its work, so this one is taken from the pool for blocking work instead.
pub async fn start(mut command: Command) -> io::Result<Child> {
    // Nobody takes over a program that starts too late or for a caller who has gone.
    command.kill_on_drop(true);
    let starting = tokio::task::spawn_blocking(move || command.spawn());
    match tokio::time::timeout(START_LIMIT, starting).await {
        Ok(started) => started.map_err(io::Error::other)?,
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the program did not start in time",
        )),
    }
}

/// Run `command` and give back what it printed. One that takes longer than `limit` is
/// ended: a program that is stuck must not hold up those who wait for it.
pub fn output_within(command: &mut std::process::Command, limit: Duration) -> io::Result<Output> {
    let ends = Instant::now() + limit;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = read_all(child.stdout.take());
    let stderr = read_all(child.stderr.take());
    let printed = |pipe: std::sync::mpsc::Receiver<Vec<u8>>| {
        pipe.recv_timeout(ends.saturating_duration_since(Instant::now()))
    };
    if let (Ok(stdout), Ok(stderr)) = (printed(stdout), printed(stderr)) {
        let status = child.wait()?;
        return Ok(Output {
            status,
            stdout,
            stderr,
        });
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("no answer after {} s", limit.as_secs()),
    ))
}

/// Read a pipe to its end on a thread of its own.
fn read_all(pipe: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (done, all) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = done.send(bytes);
    });
    all
}

/// Collect everything `command` will print, output and errors alike, in one pipe.
pub fn merge_output(command: &mut Command) -> io::Result<pipe::Receiver> {
    let (sender, receiver) = pipe::pipe()?;
    let writer = sender.into_blocking_fd()?;
    command.stdout(writer.try_clone()?).stderr(writer);
    Ok(receiver)
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    #[tokio::test]
    async fn merged_output_keeps_its_order() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo 1; echo 2 >&2; echo 3"]);
        let mut output = merge_output(&mut command).expect("pipe");
        let _child = start(command).await.expect("starts");
        let mut printed = String::new();
        output.read_to_string(&mut printed).await.expect("read");
        assert_eq!(printed, "1\n2\n3\n");
    }

    #[test]
    fn a_stuck_program_is_ended() {
        let shell = |script: &str, limit| {
            let mut command = std::process::Command::new("sh");
            output_within(command.args(["-c", script]), limit)
        };
        let done = shell("echo out; echo err >&2; exit 3", Duration::from_secs(20)).expect("runs");
        assert_eq!(done.status.code(), Some(3));
        assert_eq!(
            (&done.stdout[..], &done.stderr[..]),
            (&b"out\n"[..], &b"err\n"[..])
        );
        let began = Instant::now();
        let stuck = shell("exec sleep 30", Duration::from_millis(300));
        assert_eq!(stuck.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_program_starts_and_a_missing_one_is_an_error() {
        let mut child = start(Command::new("true")).await.expect("starts");
        assert!(child.wait().await.expect("ends").success());
        let missing = start(Command::new("/no/such/program")).await;
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
