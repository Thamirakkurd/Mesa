//! Original Markdown corpus for the Spike 1 chat flood generator.
//!
//! It deliberately contains headings, lists, inline code and two fenced Rust
//! blocks so the UI has to render an open fence while tokens are streaming.

pub const CORPUS: &str = r#"# Mesa spike notes

Mesa is a **phone-first** runtime. The daemon streams tokens to the WebView
through a binary `MessagePort`, and the SQLite writer batches every delta.

## Design goals

- Keep `mesa-core` synchronous and deterministic.
- Bound the PTY replay ring to `256 KiB`.
- Fence stale frames with `client_epoch`.
- Replay the snapshot after `onRenderProcessGone`.

### Token pipeline

1. The generator emits a batch every `33 ms`.
2. Each batch carries a `first_token` for gap detection.
3. The writer flushes buffered deltas every `300 ms`.

A tiny helper keeps the frame layout in one place:

```rust
struct Header {
    epoch: u64,
    seq: u64,
}

fn header(epoch: u64, seq: u64) -> Header {
    Header { epoch, seq }
}
```

## Backpressure

Credits are returned by the client after each `PtyChunk` is written to xterm.
When the window closes the producer pauses; an `AckCredits` resumes it.

- `window` is `128 KiB`
- `max_chunk` is `16 KiB`
- `replay_tail` is `64 KiB`

The telemetry pill shows `fps`, `msg/s`, and `dropped`.

Another snippet mirrors the on-wire epoch lookup:

```rust
fn epoch_of(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 17 {
        return None;
    }
    let raw: [u8; 8] = bytes[1..9].try_into().ok()?;
    Some(u64::from_le_bytes(raw))
}
```

## Recovery

On attach the daemon bumps the epoch and replays state plus the PTY tail.
This is how a dead renderer comes back with its transcript intact.
"#;
