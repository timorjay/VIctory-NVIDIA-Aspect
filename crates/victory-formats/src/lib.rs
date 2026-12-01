//! Platform-level data formats, shared by every Xbox Series title.
//!
//! Each module is pure (bytes in, bytes out, no I/O): [`texture`] (the
//! GPU's tiled texture layouts and copies to and from linear rows), [`swf`]
//! (Scaleform movies: their tags and vector shapes, read and written).
//! Planned: BCPack textures, audio codecs (XMA2, Opus), and the zlib streams
//! used by hardware decompression.

pub mod bcpack;
pub mod swf;
pub mod texture;
pub mod xma;
