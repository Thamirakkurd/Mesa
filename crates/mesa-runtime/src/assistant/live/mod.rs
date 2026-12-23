//! Live voice assistants: speech in, speech out, working on the phone meanwhile.
//!
//! * [`protocol`] is what every service has in common; [`gemini`] and [`openai`]
//!   speak their languages. They only translate, so tests need no network.
//! * [`session`] owns the connection: sound, pictures, tools and reconnecting.
//! * [`echo`] keeps the assistant's own voice out of the microphone.
//! * [`tools`] is what the voice model may do on the phone.
//! * [`factory`] picks a service and checks that it may be used.

pub mod audio;
mod echo;
pub mod factory;
mod gemini;
mod openai;
pub mod protocol;
pub mod session;
pub mod tools;
