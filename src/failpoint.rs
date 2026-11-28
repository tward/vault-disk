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

/// Arm one stage for this process.
#[cfg(feature = "failpoints")]
pub fn arm(stage: Stage, marker: &Path) {
    ARMED
        .lock()
        .expect("armed stage mutex poisoned")
        .replace((stage, marker.to_path_buf()));
}

/// An operation reached `stage`; if it is the armed one, create the marker
/// file and block without returning, panicking, or unwinding.
#[cfg(feature = "failpoints")]
pub(crate) fn reached(stage: Stage) {
    let armed = ARMED.lock().expect("armed stage mutex poisoned").clone();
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
