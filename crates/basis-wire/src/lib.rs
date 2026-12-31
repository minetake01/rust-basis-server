//! NetDataReader/NetDataWriter-compatible primitives.

pub mod wire;

pub use wire::{Reader, WireError, WireResult, Writer};
