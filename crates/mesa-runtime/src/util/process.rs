//! Starting other programs without holding up the daemon.

use std::io;
use std::time::Duration;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_program_starts_and_a_missing_one_is_an_error() {
        let mut child = start(Command::new("true")).await.expect("starts");
        assert!(child.wait().await.expect("ends").success());
        let missing = start(Command::new("/no/such/program")).await;
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
