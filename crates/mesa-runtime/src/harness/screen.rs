//! Pure, synchronous virtual screen for hosted-CLI PTY frames.
//!
//! The managed login PTYs repaint full screens (Ink, bubbletea) instead of
//! appending lines. Feeding their raw bytes through this small terminal model
//! yields a replacement frame, so the Setup log shows the current prompt once
//! rather than stacking duplicate redraws. No I/O, no async runtime, no
//! allocations beyond the bounded character grid and the escape-sequence buffer.

/// Hard cap on retained rows; older rows are drained from the front.
const MAX_LINES: usize = 400;
/// Safety cap for an absolute column request (real PTYs are far narrower).
const MAX_COL: usize = 4 * 1024;
/// Largest partial escape sequence kept across `feed` calls.
const ESC_CAP: usize = 64;

/// A minimal cursor-addressed character grid driven by PTY output bytes.
pub struct VirtualScreen {
    lines: Vec<Vec<char>>,
    row: usize,
    col: usize,
    saved: (usize, usize),
    pending_esc: String,
}

impl VirtualScreen {
    pub fn new() -> Self {
        Self {
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            saved: (0, 0),
            pending_esc: String::new(),
        }
    }

    /// Feed one decoded PTY chunk. Partial escape sequences carry over.
    pub fn feed(&mut self, text: &str) {
        for ch in text.chars() {
            if self.pending_esc.is_empty() {
                if ch == '\x1b' {
                    self.pending_esc.push(ch);
                } else {
                    self.print_char(ch);
                }
            } else {
                self.push_escape(ch);
            }
        }
    }

    /// Return to a single blank row and drop any partial escape sequence.
    pub fn reset(&mut self) {
        self.lines.clear();
        self.lines.push(Vec::new());
        self.row = 0;
        self.col = 0;
        self.saved = (0, 0);
        self.pending_esc.clear();
    }

    /// Render the current grid as a newline-joined replacement frame.
    pub fn frame(&self, max_lines: usize, line_limit: usize) -> String {
        let mut lines = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            let text = trimmed(line, line_limit);
            if text.is_empty() && lines.last().is_some_and(String::is_empty) {
                continue;
            }
            lines.push(text);
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        let start = lines.len().saturating_sub(max_lines);
        lines[start..].join("\n")
    }

    /// Consume one character of an in-flight escape sequence.
    fn push_escape(&mut self, ch: char) {
        self.pending_esc.push(ch);
        if self.pending_esc.len() > ESC_CAP {
            self.pending_esc.clear();
            return;
        }
        if self.pending_esc.starts_with("\x1b]") {
            if self.osc_done(ch) {
                self.pending_esc.clear();
            }
            return;
        }
        if self.pending_esc == "\x1b7" {
            self.saved = (self.row, self.col);
            self.pending_esc.clear();
            return;
        }
        if self.pending_esc == "\x1b8" {
            (self.row, self.col) = self.saved;
            self.ensure_row(self.row);
            self.pending_esc.clear();
            return;
        }
        if self.csi_ready(ch) {
            let sequence = std::mem::take(&mut self.pending_esc);
            self.csi(&sequence);
            return;
        }
        // A lone ESC followed by any other byte is a two-character sequence.
        if !self.pending_esc.starts_with("\x1b[") {
            self.pending_esc.clear();
        }
    }

    /// The `[` introducer itself lies in the CSI final-byte range, so only a
    /// later character can terminate a sequence.
    fn csi_ready(&self, ch: char) -> bool {
        self.pending_esc.starts_with("\x1b[")
            && self.pending_esc.len() > 2
            && ('@'..='~').contains(&ch)
    }

    /// OSC strings end at BEL or at the ST pair `ESC \`.
    fn osc_done(&self, ch: char) -> bool {
        ch == '\x07' || (ch == '\\' && self.pending_esc.ends_with("\x1b\\"))
    }

    /// Dispatch one complete CSI sequence; unsupported finals are ignored.
    fn csi(&mut self, sequence: &str) {
        let final_ch = sequence.chars().last().unwrap_or('\0');
        let params = &sequence[2..sequence.len() - 1];
        if params.starts_with('?') {
            if matches!(params, "?1049" | "?47") && matches!(final_ch, 'h' | 'l') {
                self.reset();
            }
            return;
        }
        self.csi_dispatch(final_ch, &csi_numbers(params));
    }

    /// Apply the supported CSI final byte with its parsed numeric arguments.
    fn csi_dispatch(&mut self, final_ch: char, nums: &[usize]) {
        match final_ch {
            'A' => self.row = self.row.saturating_sub(csi_arg(nums, 0, 1)),
            'B' => self.move_down(csi_arg(nums, 0, 1)),
            'C' => self.col = self.col.saturating_add(csi_arg(nums, 0, 1)).min(MAX_COL),
            'D' => self.col = self.col.saturating_sub(csi_arg(nums, 0, 1)),
            'E' => {
                self.move_down(csi_arg(nums, 0, 1));
                self.col = 0;
            }
            'F' => {
                self.row = self.row.saturating_sub(csi_arg(nums, 0, 1));
                self.col = 0;
            }
            'G' => self.col = csi_arg(nums, 0, 1).saturating_sub(1).min(MAX_COL),
            'H' | 'f' => {
                let row = csi_arg(nums, 0, 1).saturating_sub(1).min(MAX_LINES - 1);
                let col = csi_arg(nums, 1, 1).saturating_sub(1).min(MAX_COL);
                self.row = row;
                self.col = col;
                self.ensure_row(row);
            }
            'K' => self.erase_line(csi_arg(nums, 0, 0)),
            'J' => self.erase_display(csi_arg(nums, 0, 0)),
            _ => {}
        }
    }

    fn move_down(&mut self, count: usize) {
        self.row = self.row.saturating_add(count);
        self.ensure_row(self.row);
    }

    /// Print a character or apply a standalone control character.
    fn print_char(&mut self, ch: char) {
        match ch {
            '\r' => self.col = 0,
            '\n' => {
                self.row = self.row.saturating_add(1);
                self.col = 0;
                self.ensure_row(self.row);
            }
            '\x08' => self.col = self.col.saturating_sub(1),
            '\t' => self.col = (self.col / 8 + 1) * 8,
            '\0' => {}
            ch if ch.is_control() => {}
            ch => {
                self.ensure_row(self.row);
                self.set_cell(self.row, self.col, ch);
                self.col = self.col.saturating_add(1);
            }
        }
    }

    /// Overwrite one cell, padding the row with spaces to reach the column.
    fn set_cell(&mut self, row: usize, col: usize, ch: char) {
        let line = &mut self.lines[row];
        if line.len() <= col {
            line.resize(col.saturating_add(1), ' ');
        }
        line[col] = ch;
    }

    fn erase_line(&mut self, mode: usize) {
        let Some(line) = self.lines.get_mut(self.row) else {
            return;
        };
        match mode {
            0 => line.truncate(self.col.min(line.len())),
            1 => {
                let cut = self.col.saturating_add(1).min(line.len());
                line.drain(..cut);
            }
            _ => line.clear(),
        }
    }

    fn erase_display(&mut self, mode: usize) {
        match mode {
            0 => {
                self.lines.truncate(self.row.saturating_add(1));
                self.erase_line(0);
            }
            2 | 3 => self.reset(),
            _ => {}
        }
    }

    fn ensure_row(&mut self, row: usize) {
        while self.lines.len() <= row {
            self.lines.push(Vec::new());
        }
        self.bound_lines();
    }

    fn bound_lines(&mut self) {
        if self.lines.len() > MAX_LINES {
            let excess = self.lines.len() - MAX_LINES;
            self.lines.drain(..excess);
            self.row = self.row.saturating_sub(excess);
            self.saved.0 = self.saved.0.saturating_sub(excess);
        }
    }
}

impl Default for VirtualScreen {
    fn default() -> Self {
        Self::new()
    }
}

fn csi_numbers(params: &str) -> Vec<usize> {
    params
        .split(';')
        .map(|part| part.parse::<usize>().unwrap_or(0))
        .collect()
}

fn csi_arg(nums: &[usize], index: usize, default: usize) -> usize {
    nums.get(index)
        .copied()
        .filter(|value| *value != 0)
        .unwrap_or(default)
}

fn trimmed(line: &[char], limit: usize) -> String {
    let end = line.len().min(limit);
    let kept = line[..end]
        .iter()
        .rposition(|ch| *ch != ' ')
        .map_or(0, |index| index + 1);
    line[..kept].iter().copied().collect()
}

#[cfg(test)]
mod tests {
    use super::VirtualScreen;

    fn render(screen: &VirtualScreen) -> String {
        screen.frame(20, 100)
    }

    #[test]
    fn clear_screen_sequences_replace_the_first_frame() {
        let mut screen = VirtualScreen::new();
        screen.feed("first line");
        assert_eq!(render(&screen), "first line");

        screen.feed("\x1b[2Jsecond frame");
        assert_eq!(render(&screen), "second frame");

        screen.feed("\x1b[?1049hthird frame");
        assert_eq!(render(&screen), "third frame");
    }

    #[test]
    fn home_and_erase_display_leave_no_leftovers() {
        let mut screen = VirtualScreen::new();
        screen.feed("a much longer first line\nsecond long line");
        assert_eq!(
            render(&screen),
            "a much longer first line\nsecond long line"
        );

        screen.feed("\x1b[Hshort\x1b[J");
        assert_eq!(render(&screen), "short");
    }

    #[test]
    fn ink_erase_pattern_replaces_previous_lines() {
        let mut screen = VirtualScreen::new();
        screen.feed("line one\nline two\nline three\ncurrent");
        let erase = "\x1b[2K\x1b[1A\x1b[2K\x1b[1A\x1b[2K\x1b[1A\x1b[2K\x1b[G";
        screen.feed(erase);
        screen.feed("new one\nnew two\nnew three\nnew current");
        assert_eq!(render(&screen), "new one\nnew two\nnew three\nnew current");
    }

    #[test]
    fn carriage_return_overwrites_and_controls_are_applied() {
        let mut screen = VirtualScreen::new();
        screen.feed("abcdef\rXY");
        assert_eq!(render(&screen), "XYcdef");

        screen.feed("\x1b[2Ja\tb\x08Z");
        let expected = format!("a{}Z", " ".repeat(7));
        assert_eq!(render(&screen), expected);
    }

    #[test]
    fn sgr_and_osc_sequences_are_invisible() {
        let mut screen = VirtualScreen::new();
        screen.feed("\x1b[31mred\x1b[0m\x1b]0;title\x07 done");
        assert_eq!(render(&screen), "red done");

        screen.feed("\x1b[2J\x1b]0;title\x1b\\ok");
        assert_eq!(render(&screen), "ok");
    }

    #[test]
    fn escape_split_across_feeds_is_buffered() {
        let mut screen = VirtualScreen::new();
        screen.feed("hello\x1b[2");
        assert_eq!(screen.pending_esc, "\x1b[2");
        screen.feed("Jworld");
        assert_eq!(render(&screen), "world");

        screen.feed("\x1b[2J");
        screen.feed("abc\x1b");
        screen.feed("7def\x1b");
        screen.feed("8X");
        assert_eq!(render(&screen), "abcXef");
    }

    #[test]
    fn blank_runs_collapse_and_frame_is_bounded() {
        let mut screen = VirtualScreen::new();
        screen.feed("a\n\n\n\nb");
        assert_eq!(render(&screen), "a\n\nb");

        screen.feed("\x1b[2J");
        for index in 0..10 {
            screen.feed(&format!("line{index}\n"));
        }
        assert_eq!(screen.frame(3, 100), "line7\nline8\nline9");

        screen.feed("\x1b[2J");
        screen.feed("abcdef\nxy");
        assert_eq!(screen.frame(20, 3), "abc\nxy");
    }

    #[test]
    fn line_and_line_count_bounds_hold() {
        let mut screen = VirtualScreen::new();
        screen.feed("abcdefghij");
        assert_eq!(screen.frame(20, 3), "abc");

        screen.feed("\x1b[2J");
        screen.feed(&"x\n".repeat(500));
        assert_eq!(screen.lines.len(), 400);
        assert_eq!(screen.row, 399);
    }

    #[test]
    fn oversized_escape_is_dropped() {
        let mut screen = VirtualScreen::new();
        screen.feed("\x1b[");
        screen.feed(&"1".repeat(70));
        assert!(screen.pending_esc.is_empty());
    }
}
