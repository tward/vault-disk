//! Filesystem primitives for programs that share files across processes:
//! atomic publish, per-path advisory locking (`lock`), single-flight
//! election (`single_flight`), and compare-and-swap on a content digest.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod lock;
pub mod single_flight;
