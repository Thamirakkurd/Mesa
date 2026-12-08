//! Synthetic ANSI terminal output for the PTY flood generator.

use std::fmt::Write;

/// Produces short coloured progress lines that mimic a build log.
#[derive(Debug, Default)]
pub struct AnsiGen {
    n: u64,
}

impl AnsiGen {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one CRLF-terminated, colourised line to `out`.
    pub fn next_line(&mut self, out: &mut Vec<u8>) {
        self.n += 1;
        let secs = self.n as f64 / 1000.0;
        let crate_id = self.n % 37 + 1;
        let step = self.n % 97 + 1;
        let filled = (self.n % 6) as usize;
        let hashes = "#".repeat(filled);
        let dashes = "-".repeat(6 - filled);
        let mut line = String::with_capacity(96);
        let _ = write!(
            &mut line,
            "\x1b[2m[{secs:>8.3}]\x1b[0m \x1b[32mCompiling\x1b[0m \
             crate_{crate_id} (step {step}) \x1b[33m{hashes}{dashes}\x1b[0m\r\n",
        );
        out.extend_from_slice(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::AnsiGen;

    #[test]
    fn emits_coloured_crlf_line() {
        let mut gen = AnsiGen::new();
        let mut out = Vec::new();
        gen.next_line(&mut out);
        let line = String::from_utf8(out).unwrap();
        assert!(line.starts_with("\x1b[2m["));
        assert!(line.contains("Compiling"));
        assert!(line.contains("\x1b[33m"));
        assert!(line.ends_with("\r\n"));
    }
}
