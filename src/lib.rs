//! Filesystem primitives for programs that share files across processes:
//! atomic publish, per-path advisory locking (`lock`), single-flight
//! election (`single_flight`), and a content digest ([`Digest`],
//! [`read_with_digest`]) that serves as the revision token for
//! compare-and-swap operations.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod lock;
pub mod single_flight;

mod digest;

pub use digest::{Digest, DigestParseErr, read_with_digest};
