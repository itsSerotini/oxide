//! Media for Oxide: MIME and codec strings (`canPlayType`, `isTypeSupported`), MP4
//! demuxing, MSE track buffers, OS decoders and colour conversion. Container parsing and
//! decoding run in the sandboxed renderer; HANDOFF §6f has the architecture.

pub mod buffer;
pub mod decode;
pub mod mime;
pub mod mp4;
pub mod yuv;

pub use mime::{Caps, CodecKind, Container, Support};
pub use mp4::Micros;
