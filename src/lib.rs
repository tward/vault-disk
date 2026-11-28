//! Filesystem primitives for programs that share files across processes:
//! atomic publish, exclusive create ([`create_exclusive`]), per-path
//! advisory locking (`lock`), single-flight election (`single_flight`),
//! and a content digest ([`Digest`], [`read_with_digest`]) that serves as
//! the revision token for compare-and-swap on a file
//! ([`publish_if_unchanged`], [`remove_if_unchanged`]).

#![forbid(unsafe_code)]

pub mod atomic;
pub mod lock;
pub mod single_flight;

#[cfg(feature = "failpoints")]
#[doc(hidden)]
pub mod failpoint;
#[cfg(not(feature = "failpoints"))]
mod failpoint;

mod cas;
mod create;
mod digest;

pub use cas::{CasErr, publish_if_unchanged, remove_if_unchanged};
pub use create::{CreateErr, create_exclusive};
pub use digest::{Digest, DigestParseErr, read_with_digest};
