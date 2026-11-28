//! Fault-injection seam used by the test suite.
//!
//! With the `failpoints` feature, a test arms one stage; when an operation
//! reaches that stage, the process creates an empty file at a marker path
//! and then blocks until it is killed. Without the feature, every stage
//! call is a no-op and nothing in this module is public.

#[cfg(feature = "failpoints")]
use std::path::Path;

/// A point inside a library operation where a process can be stopped.
#[cfg(feature = "failpoints")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The temp file of a whole-file publish is materialized, before the
    /// rename onto the destination.
    ReplaceBeforeRename,
    /// The bytes of a compare-and-swap publish are flushed to the temp
    /// file, before its fsync.
    PublishTempWritten,
    /// The temp file of a compare-and-swap publish is fsynced, before the
    /// digest comparison.
    PublishTempSynced,
    /// The temp file of a compare-and-swap publish is renamed onto the
    /// destination, before the parent directory fsync.
    PublishRenamed,
    /// The temp file of an exclusive create is fsynced, before the hard
    /// link onto the destination.
    CreateTempSynced,
    /// The temp file of an exclusive create is hard-linked onto the
    /// destination, before the temp file is removed.
    CreatePublished,
}

/// The same stages, crate-private when the feature is off.
#[cfg(not(feature = "failpoints"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    ReplaceBeforeRename,
    PublishTempWritten,
    PublishTempSynced,
    PublishRenamed,
    CreateTempSynced,
    CreatePublished,
}

#[cfg(feature = "failpoints")]
static ARMED: std::sync::Mutex<Option<(Stage, std::path::PathBuf)>> = std::sync::Mutex::new(None);

#[cfg(feature = "failpoints")]
fn lock_armed() -> std::sync::MutexGuard<'static, Option<(Stage, std::path::PathBuf)>> {
    ARMED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Arm one stage for this process.
///
/// A poisoned lock is recovered: a panic in one thread holding the lock
/// never panics every later operation in the process.
#[cfg(feature = "failpoints")]
pub fn arm(stage: Stage, marker: &Path) {
    lock_armed().replace((stage, marker.to_path_buf()));
}

/// An operation reached `stage`; if it is the armed one, create the marker
/// file and block without returning, panicking, or unwinding.
///
/// A poisoned lock is recovered, so a stage that is not armed never panics
/// and never blocks.
#[cfg(feature = "failpoints")]
pub(crate) fn reached(stage: Stage) {
    let armed = lock_armed().clone();
    let Some((armed_stage, marker)) = armed else {
        return;
    };
    if armed_stage != stage {
        return;
    }
    let _ = std::fs::File::create(&marker);
    loop {
        std::thread::park();
    }
}

#[cfg(not(feature = "failpoints"))]
pub(crate) fn reached(_stage: Stage) {}

#[cfg(all(test, feature = "failpoints"))]
mod tests {
    use super::*;

    #[test]
    fn recovered_from_a_poisoned_lock() {
        // Stage::CreatePublished is safe to arm here: unit tests exist only
        // in src/atomic.rs, src/digest.rs, src/lock.rs, and
        // src/single_flight.rs, and of the six stages they reach only
        // Stage::ReplaceBeforeRename, through the atomic writers. The other
        // five stages are reached only from src/cas.rs and src/create.rs,
        // which have no unit tests. A later unit test that reaches
        // CreatePublished conflicts with this one and would block it
        // forever.
        let handle = std::thread::spawn(|| {
            let _guard = lock_armed();
            panic!("poisoning the armed stage lock on purpose");
        });
        assert!(handle.join().is_err());
        assert!(ARMED.is_poisoned());

        assert!(lock_armed().is_none());
        reached(Stage::CreatePublished);

        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        arm(Stage::CreatePublished, &marker);
        let armed = lock_armed().take();
        assert_eq!(armed, Some((Stage::CreatePublished, marker.clone())));
        assert!(lock_armed().is_none());
    }
}
