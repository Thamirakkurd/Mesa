//! Live voice/vision backends.

pub mod agent;
pub mod factory;
pub mod gemini_duplex;
pub mod gemini_live;
pub mod openai_realtime;
pub mod runner;
pub mod session;
pub mod socket;
pub mod tools;
pub mod traits;

pub use agent::{action_channel, AgentAction, AgentHandles, LiveAgent, LiveTools};
pub use traits::{
    base64_decode, base64_encode, is_voiced_pcm16, resample_pcm16_mono, silence_16k, LiveBackend,
    LiveEvent, Outbox, MIC_RATE, OUT_RATE,
};
