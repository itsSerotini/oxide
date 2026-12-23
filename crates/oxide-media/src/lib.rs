//! Media for Oxide: MIME and codec strings (`canPlayType`, `isTypeSupported`), MP4
//! and WebM demuxing, MSE track buffers, OS decoders and colour conversion. Container parsing and
//! decoding run in the sandboxed renderer; HANDOFF §6f has the architecture.

pub mod audio;
pub mod buffer;
mod bytes;
pub mod decode;
pub mod engine;
pub mod mime;
pub mod mp4;
mod progressive;
mod stream;
pub mod webm;
pub mod yuv;

pub use mime::{Caps, CodecKind, Container, Support};
pub use mp4::Micros;
