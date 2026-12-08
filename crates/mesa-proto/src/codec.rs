//! Fixed lane layout for the binary `WebMessagePort` transport.
//!
//! Every frame begins with a 17-byte header: byte 0 is the lane, bytes 1..9
//! hold `client_epoch` as little-endian `u64`, and bytes 9..17 hold `seq` as
//! little-endian `u64`. Lane 0 carries a postcard-encoded body. Lane 1 is a
//! `PtyChunk`: `stream_id` (u32 LE) at bytes 17..21, then raw terminal bytes
//! from byte 21 onward. Lane 2 is an `AckCredits`: `stream_id` (u32 LE) at
//! bytes 17..21 and `bytes` (u32 LE) at 21..25, for exactly 25 bytes total.

use serde::Serialize;
use thiserror::Error;

use crate::frames::{AckCredits, ClientBody, ClientFrame, DaemonBody, DaemonFrame, PtyChunk};

/// Length of the shared header: lane + epoch + sequence.
pub const HEADER_LEN: usize = 17;
/// Offset of PTY raw bytes (and of the ACK `bytes` field).
pub const PTY_DATA_OFFSET: usize = 21;
/// Exact on-wire length of a credit-ACK frame.
pub const ACK_FRAME_LEN: usize = 25;

/// First-byte lane discriminators.
pub mod lane {
    pub const CONTROL: u8 = 0;
    pub const PTY: u8 = 1;
    pub const ACK: u8 = 2;
}

/// Errors produced while encoding or decoding a protocol frame.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProtoError {
    #[error("truncated frame: needed {needed} bytes, got {got}")]
    Truncated { needed: usize, got: usize },
    #[error("unknown lane: {0}")]
    UnknownLane(u8),
    #[error("lane mismatch: {0}")]
    LaneMismatch(u8),
    #[error("postcard codec failure: {0}")]
    Postcard(#[from] postcard::Error),
}

/// Encode a client frame; ACKs take lane 2, everything else lane 0.
pub fn encode_client_frame(frame: &ClientFrame) -> Result<Vec<u8>, ProtoError> {
    match &frame.body {
        ClientBody::AckCredits(ack) => encode_ack(frame, ack),
        body => encode_control(frame.client_epoch, frame.seq, body),
    }
}

/// Decode a client frame; the PTY lane is daemon-only and is rejected.
pub fn decode_client_frame(bytes: &[u8]) -> Result<ClientFrame, ProtoError> {
    let (lane, client_epoch, seq) = decode_header(bytes)?;
    let body = match lane {
        lane::CONTROL => postcard::from_bytes(&bytes[HEADER_LEN..])?,
        lane::ACK => decode_ack(bytes)?,
        lane::PTY => return Err(ProtoError::LaneMismatch(lane::PTY)),
        other => return Err(ProtoError::UnknownLane(other)),
    };
    Ok(ClientFrame {
        client_epoch,
        seq,
        body,
    })
}

/// Encode a daemon frame; PTY chunks take lane 1, everything else lane 0.
pub fn encode_daemon_frame(frame: &DaemonFrame) -> Result<Vec<u8>, ProtoError> {
    match &frame.body {
        DaemonBody::PtyChunk(chunk) => encode_pty(frame, chunk),
        body => encode_control(frame.client_epoch, frame.seq, body),
    }
}

/// Decode a daemon frame; the ACK lane is client-only and is rejected.
pub fn decode_daemon_frame(bytes: &[u8]) -> Result<DaemonFrame, ProtoError> {
    let (lane, client_epoch, seq) = decode_header(bytes)?;
    let body = match lane {
        lane::CONTROL => postcard::from_bytes(&bytes[HEADER_LEN..])?,
        lane::PTY => decode_pty(bytes)?,
        lane::ACK => return Err(ProtoError::LaneMismatch(lane::ACK)),
        other => return Err(ProtoError::UnknownLane(other)),
    };
    Ok(DaemonFrame {
        client_epoch,
        seq,
        body,
    })
}

/// Read `client_epoch` without decoding the body; `None` if no full header.
pub fn peek_epoch(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < HEADER_LEN {
        return None;
    }
    Some(le_u64(bytes, 1))
}

fn encode_control(epoch: u64, seq: u64, body: &impl Serialize) -> Result<Vec<u8>, ProtoError> {
    let mut out = Vec::new();
    push_header(&mut out, lane::CONTROL, epoch, seq);
    out.extend_from_slice(&postcard::to_allocvec(body)?);
    Ok(out)
}

fn encode_ack(frame: &ClientFrame, ack: &AckCredits) -> Result<Vec<u8>, ProtoError> {
    let mut out = Vec::with_capacity(ACK_FRAME_LEN);
    push_header(&mut out, lane::ACK, frame.client_epoch, frame.seq);
    out.extend_from_slice(&ack.stream_id.to_le_bytes());
    out.extend_from_slice(&ack.bytes.to_le_bytes());
    Ok(out)
}

fn encode_pty(frame: &DaemonFrame, chunk: &PtyChunk) -> Result<Vec<u8>, ProtoError> {
    let mut out = Vec::with_capacity(PTY_DATA_OFFSET + chunk.data.len());
    push_header(&mut out, lane::PTY, frame.client_epoch, frame.seq);
    out.extend_from_slice(&chunk.stream_id.to_le_bytes());
    out.extend_from_slice(&chunk.data);
    Ok(out)
}

fn push_header(out: &mut Vec<u8>, lane: u8, epoch: u64, seq: u64) {
    out.push(lane);
    out.extend_from_slice(&epoch.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
}

fn decode_header(bytes: &[u8]) -> Result<(u8, u64, u64), ProtoError> {
    if bytes.len() < HEADER_LEN {
        return Err(ProtoError::Truncated {
            needed: HEADER_LEN,
            got: bytes.len(),
        });
    }
    let lane = bytes[0];
    if lane > lane::ACK {
        return Err(ProtoError::UnknownLane(lane));
    }
    Ok((lane, le_u64(bytes, 1), le_u64(bytes, 9)))
}

fn decode_ack(bytes: &[u8]) -> Result<ClientBody, ProtoError> {
    if bytes.len() < ACK_FRAME_LEN {
        return Err(ProtoError::Truncated {
            needed: ACK_FRAME_LEN,
            got: bytes.len(),
        });
    }
    Ok(ClientBody::AckCredits(AckCredits {
        stream_id: le_u32(bytes, HEADER_LEN),
        bytes: le_u32(bytes, PTY_DATA_OFFSET),
    }))
}

fn decode_pty(bytes: &[u8]) -> Result<DaemonBody, ProtoError> {
    if bytes.len() < PTY_DATA_OFFSET {
        return Err(ProtoError::Truncated {
            needed: PTY_DATA_OFFSET,
            got: bytes.len(),
        });
    }
    Ok(DaemonBody::PtyChunk(PtyChunk {
        stream_id: le_u32(bytes, HEADER_LEN),
        data: bytes[PTY_DATA_OFFSET..].to_vec(),
    }))
}

fn le_u64(bytes: &[u8], at: usize) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(buf)
}

fn le_u32(bytes: &[u8], at: usize) -> u32 {
    let mut buf = [0u8; 4];
    buf.copy_from_slice(&bytes[at..at + 4]);
    u32::from_le_bytes(buf)
}
