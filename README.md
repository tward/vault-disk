# vault-disk

Filesystem primitives for Rust programs that share files across processes.
The crate moves bytes and has no domain types or knowledge of its consumers.

**Status:** initial project documentation. The library and its tests are not yet
implemented; the API and guarantees below describe the intended contract.

## Scope

- Atomic whole-file publication, with durable and cache variants.
- Append, sync, truncate, and orphan temporary-file cleanup primitives.
- A per-path advisory lock and single-flight producer election.
- SHA-256 content digests and conditional publication or removal.
- Exclusive creation that makes a complete file visible without replacing an
  existing entry.

The planned package is `vault-disk`, imported as `vault_disk`, with public
`atomic`, `lock`, and `single_flight` modules. Digest and conditional file
operations are exported from the crate root.

Supported platforms are **Linux and macOS**, on local filesystems. The target is
Rust 1.89 or later, edition 2024, with unsafe code forbidden. The planned license
is MIT.

## Intended use

This example illustrates the planned API; it is not runnable yet.

```rust
use vault_disk::{lock::PathLock, publish_if_unchanged, read_with_digest};

let _guard = PathLock::acquire_with_timeout(&lock_path, timeout)?;
let (bytes, revision) = read_with_digest(&path)?;
let edited = edit(&bytes);
let new_revision = publish_if_unchanged(&path, &revision, &edited)?;
```

The lock file is a separate file, never the file being published. Publication
replaces the destination file, so a lock held on that file would no longer guard
subsequent access to the path. Callers choose the lock path and retry policy.
Conditional operations do not acquire locks or retry internally.

A caller may also read before acquiring the lock, then acquire it and present
the earlier digest to `publish_if_unchanged`. A `Conflict` reports that the
content has changed since that read.

`publish_if_unchanged` follows a destination symlink, preserves the link, and
publishes to its target. `remove_if_unchanged` compares the target's content but
removes the link itself. The ordinary atomic write helpers replace a destination
symlink rather than following it.

## Promises

These are the guarantees the implementation and tests must establish:

- A destination is never observed partially written, during a publish or after a
  killed process.
- Among writers that hold the same `PathLock` from read to publish, no update is
  lost.
- `publish_if_unchanged` and `remove_if_unchanged` refuse to act on a file whose
  content differs from the digest presented. Conflicts report the path, expected
  digest, and found digest, or indicate that the file is missing.
- `create_exclusive` never replaces anything, and at most one concurrent creator
  succeeds.
- A lock held by a process that dies is released.
- A durable publish that has returned survives a crash of the process. Survival
  of power loss rests on the operating system honoring fsync.

Durable whole-file writes sync the temporary file before publication and the
parent directory afterward. Cache writes retain atomic visibility but omit
fsync. Appending a record does not sync its data; callers request that separately.

## Limits

- **Writers that ignore the lock.** The digest comparison and rename are two
  steps. A writer that ignores the lock and writes between them can be
  overwritten. The crate minimizes this window but does not close it.
- **A publish makes a new file.** The inode changes. Filesystem creation time,
  ownership, extended attributes, and ACLs of the old file are not carried over.
  `publish_if_unchanged` preserves permission bits and nothing else.
- **Hard links.** Publication replaces the content at the destination path only.
  Other hard links retain the old content.
- **One file at a time.** Nothing is atomic across two files.
- **Local filesystems.** Behavior on network filesystems is not promised.
- **Orphan temporary files.** A process killed during publication can leave a
  temporary file, but never a partial destination. The sweep helper removes
  stale temporary siblings.

Windows support, path containment, conflict retry policy, and choosing where
lock files live are outside the crate's scope.

## Development and verification

Once the crate is implemented, the Linux acceptance gate is:

```sh
cargo fmt --check &&
cargo clippy --all-targets -- -D warnings &&
for run in 1 2 3 4 5 6 7 8 9 10; do
    cargo test || exit 1
done
```

Tests use default threading. Ten consecutive runs screen for flakes. Tests must
cover competing processes, killed writers, lock release on process death,
conflicts, permissions, symlinks, exclusive creation, and temporary-file cleanup.
Assertions on the process-wide fsync counter must run in isolation from other
tests that issue fsyncs.

The test suite must also enforce fsync instrumentation, consumer independence,
and the absence of C-toolchain dependencies (`cc`, `cmake`, `bindgen`, and
`pkg-config`) in `cargo tree -e normal,build`.

The planned runtime dependencies are `serde`, `serde_json`, `thiserror`, `uuid`
with v7 support, and a SHA-256 implementation; `tempfile` is a development
dependency. Any additions must be documented here with their reason.
`Cargo.lock` will be committed with the crate.
