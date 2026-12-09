//! `mesa-pilot` standalone MCP entrypoint.
//!
//! `--stdio` serves the first-party tools in-process (host debugging and
//! on-device side-loading); `--connect <host:port>` relays MCP stdio to the
//! daemon's loopback bridge, which is how the generated guest script uses it.
//! Both modes stream newline-delimited JSON-RPC 2.0.

use std::path::PathBuf;
use std::sync::Arc;

use mesa_daemon::pilot::{mcp::PilotServer, rish::DEFAULT_APP_ID, PilotService};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

/// Usage line printed for an invalid argument list.
const USAGE: &str = "usage: mesa-pilot [--stdio | --connect <host:port>]";

/// How this process talks to an MCP client.
enum Mode {
    /// Serve tools in-process over stdin/stdout.
    Stdio,
    /// Relay stdin/stdout to a daemon bridge address.
    Connect(String),
}

fn parse_mode(args: &[String]) -> Result<Mode, String> {
    match args {
        [] => Ok(Mode::Stdio),
        [flag] if flag.as_str() == "--stdio" => Ok(Mode::Stdio),
        [flag, address] if flag.as_str() == "--connect" => Ok(Mode::Connect(address.clone())),
        _ => Err(USAGE.to_owned()),
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match parse_mode(&args) {
        Ok(Mode::Stdio) => run_stdio().await,
        Ok(Mode::Connect(address)) => run_connect(&address).await,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    if let Err(message) = result {
        eprintln!("mesa-pilot: {message}");
        std::process::exit(1);
    }
}

/// Serve MCP directly over stdin/stdout.
async fn run_stdio() -> Result<(), String> {
    let data_dir = std::env::var_os("MESA_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let server = PilotServer::new(Arc::new(PilotService::new(&data_dir, DEFAULT_APP_ID)));
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut out = tokio::io::stdout();
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(|err| format!("stdin read failed: {err}"))?;
        if read == 0 {
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(response) = server.handle_line(trimmed).await else {
            continue;
        };
        write_response(&mut out, &response).await?;
    }
}

/// Relay stdin to the bridge and bridge output back to stdout.
async fn run_connect(address: &str) -> Result<(), String> {
    let stream = TcpStream::connect(address)
        .await
        .map_err(|err| format!("cannot connect to {address}: {err}"))?;
    let (read_half, write_half) = stream.into_split();
    tokio::try_join!(pump_stdin_to(write_half), pump_socket_to_stdout(read_half))?;
    Ok(())
}

/// Forward every complete stdin line to the daemon bridge.
async fn pump_stdin_to(mut write_half: OwnedWriteHalf) -> Result<(), String> {
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(|err| format!("stdin read failed: {err}"))?;
        if read == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        write_half
            .write_all(line.as_bytes())
            .await
            .map_err(|err| format!("bridge write failed: {err}"))?;
        write_half
            .flush()
            .await
            .map_err(|err| format!("bridge flush failed: {err}"))?;
    }
}

/// Forward every bridge response line to stdout.
async fn pump_socket_to_stdout(read_half: OwnedReadHalf) -> Result<(), String> {
    let mut reader = BufReader::new(read_half);
    let mut out = tokio::io::stdout();
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        buffer.clear();
        let read = reader
            .read_until(b'\n', &mut buffer)
            .await
            .map_err(|err| format!("bridge read failed: {err}"))?;
        if read == 0 {
            return Ok(());
        }
        out.write_all(&buffer)
            .await
            .map_err(|err| format!("stdout write failed: {err}"))?;
        out.flush()
            .await
            .map_err(|err| format!("stdout flush failed: {err}"))?;
    }
}

/// Write one newline-terminated JSON-RPC response.
async fn write_response(out: &mut tokio::io::Stdout, response: &str) -> Result<(), String> {
    out.write_all(response.as_bytes())
        .await
        .map_err(|err| format!("stdout write failed: {err}"))?;
    out.write_all(b"\n")
        .await
        .map_err(|err| format!("stdout write failed: {err}"))?;
    out.flush()
        .await
        .map_err(|err| format!("stdout flush failed: {err}"))
}
