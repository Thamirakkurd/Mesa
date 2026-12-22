//! Starting other programs without holding up the daemon.

use std::io;
use std::time::Duration;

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

    #[tokio::test]
    async fn a_program_starts_and_a_missing_one_is_an_error() {
        let mut child = start(Command::new("true")).await.expect("starts");
        assert!(child.wait().await.expect("ends").success());
        let missing = start(Command::new("/no/such/program")).await;
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
