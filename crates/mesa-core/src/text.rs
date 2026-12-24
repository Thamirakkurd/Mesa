//! Small helpers for text.

/// Return the last `max` bytes of `s`, starting on a UTF-8 character boundary.
pub fn tail_on_char_boundary(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}
