//! Filesystem primitives for programs that share files across processes:
//! atomic publish, advisory locking, and compare-and-swap on a content
//! digest.

#![forbid(unsafe_code)]

pub mod atomic;
