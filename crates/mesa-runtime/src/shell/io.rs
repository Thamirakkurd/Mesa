//! Dedicated reader and writer threads for one PTY master fd.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::mpsc::{self as std_mpsc, Sender as StdSender};
use std::thread::{self, JoinHandle};

use tokio::sync::mpsc::{self, Receiver, Sender};

use crate::config::{SHELL_OUTPUT_CHANNEL, SHELL_READ_CHUNK};

/// Owns both PTY pumps and the bounded output queue for the session actor.
pub struct ShellIo {
    pub output_rx: Receiver<Vec<u8>>,
    input_tx: Option<StdSender<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
}

/// Start one reader thread and one writer thread on duplicated master fds.
pub fn start_io(master: BorrowedFd<'_>) -> io::Result<ShellIo> {
    let (output_tx, output_rx) = mpsc::channel(SHELL_OUTPUT_CHANNEL);
    let (input_tx, input_rx) = std_mpsc::channel::<Vec<u8>>();

    let read_fd = File::from(master.try_clone_to_owned()?);
    let write_fd = File::from(master.try_clone_to_owned()?);

    let reader = thread::Builder::new()
        .name("mesa-pty-read".to_owned())
        .spawn(move || read_loop(read_fd, output_tx))?;
    let writer = thread::Builder::new()
        .name("mesa-pty-write".to_owned())
        .spawn(move || write_loop(write_fd, input_rx))?;

    Ok(ShellIo {
        output_rx,
        input_tx: Some(input_tx),
        reader: Some(reader),
        writer: Some(writer),
    })
}

impl ShellIo {
    /// Queue keystrokes for the writer; returns false once the session closed.
    pub fn send_input(&self, bytes: Vec<u8>) -> bool {
        self.input_tx
            .as_ref()
            .is_some_and(|tx| tx.send(bytes).is_ok())
    }

    /// Stop the writer (dropping its sender) and detach the reader.
    ///
    /// The reader exits on its own with `EIO` once teardown closes the slave.
    pub fn close(&mut self) {
        self.input_tx.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        self.reader.take();
    }
}

fn read_loop(fd: File, tx: Sender<Vec<u8>>) {
    let raw = fd.as_raw_fd();
    let mut buf = [0u8; SHELL_READ_CHUNK];
    loop {
        // SAFETY: raw is an owned fd; buf has SHELL_READ_CHUNK writable bytes.
        let n = unsafe { libc::read(raw, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if n <= 0 {
            break;
        }
        // blocking_send is called from this plain std thread, never from async.
        if tx.blocking_send(buf[..n as usize].to_vec()).is_err() {
            break;
        }
    }
}

fn write_loop(mut fd: File, rx: std_mpsc::Receiver<Vec<u8>>) {
    for bytes in rx {
        if fd.write_all(&bytes).is_err() {
            break;
        }
    }
}
