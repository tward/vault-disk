//! Cross-process single-flight election.
//!
//! Several processes periodically need the same expensive result. Left
//! alone, each process recomputes it every time, multiplying the work. This
//! module elects ONE producer at a time so the rest wait briefly for that
//! result instead of all producing it themselves.
//!
//! It owns only the lock-and-poll dance: open an advisory lock, `try_lock`
//! it, and either win or lose. A winner re-checks `fresh` once: when the
//! re-check returns a value, the winner gets that shared value and does not
//! produce, as in [`Coordination::Shared`] and [`Coalesced::Shared`];
//! otherwise the caller produces and stores the result, then drops the
//! guard. A loser polls briefly for the winner's result, then falls back to
//! producing locally without storing. A third outcome is unavailable
//! coordination: the lock file could not be opened, or the lock call failed
//! with an error other than contention, and then the caller produces locally
//! without storing, as in [`Coordination::Unavailable`] and
//! [`Coalesced::ProduceLocal`]. The freshness check, the production, and the
//! storage belong to the caller, which differ too much across call sites to
//! share; only the election is common, so only the election lives here. This
//! module never reads or writes the shared result itself: the caller's
//! `fresh` closure does the reading, and the caller does the storing.
//!
//! Uses only the standard library; it does not depend on the `atomic` or
//! `lock` modules.

use std::path::Path;
use std::time::Duration;

/// Outcome of contending for the single-flight lock.
pub enum Coalesced<T> {
    /// A peer already produced a value this caller can use. Use it directly;
    /// do not produce.
    Shared(T),
    /// This caller won the election: it is the sole producer. Produce the
    /// value and store it, then drop the held guard to release the lock. The
    /// guard keeps the lock exclusive until then.
    Produce(ProducerGuard),
    /// No producer's result is available: the lock file could not be
    /// opened, the lock call failed with an error other than contention, or
    /// a peer held the lock but never published in time. Produce the value
    /// locally but do NOT store it: a wedged producer must not strand this
    /// caller, and a late local write must not overwrite the elected
    /// producer's result.
    ProduceLocal,
}

/// Cause-aware election outcome for callers whose contention fallback differs
/// from a genuinely unavailable coordination path.
pub enum Coordination<T> {
    /// A peer already produced a value this caller can use. Use it directly.
    Shared(T),
    /// This caller won the election: produce and store the value, then drop
    /// the guard to release the lock.
    Produce(ProducerGuard),
    /// Coordination was unavailable: the lock file could not be opened, or
    /// the lock call failed with an error other than contention. Produce the
    /// value locally without storing it.
    Unavailable,
    /// A peer held the lock but never published within the wait window.
    /// Produce the value locally without storing it.
    ContentionTimeout,
}

/// Holds the exclusive single-flight lock for the elected producer. Releases
/// on drop (the flock also auto-releases when the file handle closes or the
/// process exits), so the producer keeps it alive across production and
/// storage.
pub struct ProducerGuard {
    file: std::fs::File,
}

impl Drop for ProducerGuard {
    fn drop(&mut self) {
        // Best-effort: a failed unlock only defers release to handle close.
        let _ = self.file.unlock();
    }
}

impl std::fmt::Debug for ProducerGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProducerGuard").finish_non_exhaustive()
    }
}

/// Elect one producer via the advisory lock at `lock_path` and collapse every
/// failure mode to a local produce. `fresh` reads back a peer-produced value
/// when one is available (returning `None` when nothing usable is stored
/// yet); it is consulted once on a win (a peer may have published between the
/// caller's miss and the lock) and on each poll step while a peer holds the
/// lock.
///
/// The caller checks its own fast path *before* calling this: by the time we
/// contend, the caller has already missed a fresh read.
pub fn coalesce<T>(
    lock_path: &Path,
    wait_step: Duration,
    wait_steps: u32,
    fresh: impl Fn() -> Option<T>,
) -> Coalesced<T> {
    match coordinate(lock_path, wait_step, wait_steps, fresh) {
        Coordination::Shared(value) => Coalesced::Shared(value),
        Coordination::Produce(guard) => Coalesced::Produce(guard),
        Coordination::Unavailable | Coordination::ContentionTimeout => Coalesced::ProduceLocal,
    }
}

/// Elect one producer while preserving why coordination could not return a
/// shared value: `Unavailable` when the lock file cannot be opened or the
/// lock itself errors, `ContentionTimeout` when a peer held the lock but
/// never published within the wait window.
pub fn coordinate<T>(
    lock_path: &Path,
    wait_step: Duration,
    wait_steps: u32,
    fresh: impl Fn() -> Option<T>,
) -> Coordination<T> {
    let Some(file) = open_lock(lock_path) else {
        // Nowhere to coordinate (e.g. the parent directory is missing): just
        // produce locally.
        return Coordination::Unavailable;
    };
    match file.try_lock() {
        // We are the single producer. A peer may have published between our
        // miss and acquiring the lock, so re-check before doing the work.
        Ok(()) => match fresh() {
            Some(value) => Coordination::Shared(value),
            None => Coordination::Produce(ProducerGuard { file }),
        },
        // A peer is producing: poll briefly for its result, then return a
        // typed timeout. `coalesce` maps that timeout to its local fallback.
        Err(std::fs::TryLockError::WouldBlock) => {
            for _ in 0..wait_steps {
                std::thread::sleep(wait_step);
                if let Some(value) = fresh() {
                    return Coordination::Shared(value);
                }
            }
            Coordination::ContentionTimeout
        }
        // The file opened but the platform could not coordinate through it.
        // Preserve the unavailable outcome instead of treating an advisory
        // lock error as proof that a peer is producing.
        Err(std::fs::TryLockError::Error(_)) => Coordination::Unavailable,
    }
}

/// Open (creating if needed) the advisory lock file. `None` means the caller
/// cannot coordinate (e.g. the parent directory does not exist) and should
/// produce directly.
fn open_lock(path: &Path) -> Option<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const STEP: Duration = Duration::from_millis(5);
    const STEPS: u32 = 3;

    #[test]
    fn elects_one_producer_then_frees_on_drop() {
        // The election picks exactly one producer; a second contender while
        // the lock is held cannot also produce, and the lock frees once the
        // producer drops its guard.
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("x.lock");

        let guard = match coalesce::<()>(&lock, STEP, STEPS, || None) {
            Coalesced::Produce(guard) => guard,
            _ => panic!("the first caller must win the election"),
        };

        // A second caller, with nothing published, polls then falls back to a
        // local produce; never a second producer.
        let second = coalesce::<()>(&lock, STEP, STEPS, || None);
        assert!(
            matches!(second, Coalesced::ProduceLocal),
            "a contender must not double-produce while the lock is held",
        );

        drop(guard);
        let third = coalesce::<()>(&lock, STEP, STEPS, || None);
        assert!(
            matches!(third, Coalesced::Produce(_)),
            "the lock frees once the producer drops its guard",
        );
    }

    #[test]
    fn loser_uses_a_peers_published_value() {
        // While a producer holds the lock, a contender whose fresh-read
        // returns a value mid-poll takes that shared value instead of
        // producing.
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("x.lock");
        let _held = match coalesce::<u32>(&lock, STEP, STEPS, || None) {
            Coalesced::Produce(guard) => guard,
            _ => panic!("the first caller must win the election"),
        };

        let polls = AtomicU32::new(0);
        let outcome = coalesce(&lock, STEP, STEPS, || {
            // Publish on the second poll to exercise the wait loop, not just
            // the first read.
            (polls.fetch_add(1, Ordering::SeqCst) >= 1).then_some(42u32)
        });
        assert!(
            matches!(outcome, Coalesced::Shared(42)),
            "a contender uses the peer's published value rather than producing",
        );
    }

    #[test]
    fn lock_open_failure_produces_locally() {
        // A lock path under a non-existent directory cannot be opened, so the
        // caller produces directly rather than coordinating.
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist").join("x.lock");
        let outcome = coalesce::<()>(&missing, STEP, STEPS, || None);
        assert!(
            matches!(outcome, Coalesced::ProduceLocal),
            "an unopenable lock falls back to a local produce",
        );
    }

    #[test]
    fn cause_aware_election_distinguishes_unavailable_from_contention() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist").join("x.lock");
        assert!(matches!(
            coordinate::<()>(&missing, STEP, STEPS, || None),
            Coordination::Unavailable
        ));

        let other = tempfile::tempdir().unwrap();
        let lock = other.path().join("x.lock");
        let _guard = match coordinate::<()>(&lock, STEP, STEPS, || None) {
            Coordination::Produce(guard) => guard,
            _ => panic!("first caller must produce"),
        };
        assert!(matches!(
            coordinate::<()>(&lock, STEP, STEPS, || None),
            Coordination::ContentionTimeout
        ));
        assert!(matches!(
            coalesce::<()>(&lock, STEP, STEPS, || None),
            Coalesced::ProduceLocal
        ));
    }
}
