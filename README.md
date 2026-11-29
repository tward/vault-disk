# vault-disk

vault-disk is a leaf Rust library for programs that share files across
processes. It writes files safely when several processes write the same files
at once. The crate has no domain types and moves bytes: atomic whole-file
publication, exclusive creation, per-path advisory locking, single-flight
producer election, and a SHA-256 content digest that serves as the revision
token for compare-and-swap on a file.

## What it provides

Public modules:

- `atomic`: whole-file publication through a temp file and a rename, in a
  durable class and a cache class, plus append, sync, truncate, and a sweep
  for orphan temp files.
- `lock`: `PathLock`, an exclusive advisory lock on a lock file the caller
  names, with `acquire`, `acquire_with_timeout`, and `try_acquire`.
- `single_flight`: `coordinate` and `coalesce`, which elect one producer among
  processes that need the same expensive result.

The crate root exports the digest and the conditional file operations:

- `Digest`: the SHA-256 of a byte string, displayed as 64 lowercase
  hexadecimal characters.
- `DigestParseErr`: the error type for parsing a digest string.
- `read_with_digest`: read a file and return the bytes together with the
  `Digest` of exactly those bytes.
- `publish_if_unchanged`: replace a file's content with new bytes only if the
  file still holds the content identified by the presented digest.
- `remove_if_unchanged`: remove a file only if it still holds the content
  identified by the presented digest.
- `create_exclusive`: create a file with the given bytes, failing if anything
  already exists at the path.
- `CasErr` and `CreateErr`: the error types of the conditional operations and
  of exclusive creation.

This is an overview. The API documentation lives in the doc comments.

## Supported platforms

Supported platforms are Linux and macOS, on local filesystems. Windows is not
supported. The crate targets Rust 1.89 or later, edition 2024, and forbids
unsafe code. The license is MIT.

## Intended use

```rust
use vault_disk::{lock::PathLock, publish_if_unchanged, read_with_digest};

let _guard = PathLock::acquire_with_timeout(&lock_path, timeout)?;
let (bytes, revision) = read_with_digest(&path)?;
let edited = edit(&bytes);
let new_revision = publish_if_unchanged(&path, &revision, &edited)?;
```

- The lock file is a file of its own. It is never the file being published,
  because a publish replaces that file and a lock held on it would no longer
  guard anything.
- A caller that read earlier, without the lock, takes the lock and calls
  `publish_if_unchanged` with the digest from that earlier read. A `Conflict`
  tells it the file changed in between.
- The conditional functions do not take any lock themselves and do not retry.
  Both belong to the caller.

## Promises

- A destination is never observed partially written, during a publish or after
  a killed process.
- Among writers that hold the same `PathLock` from read to publish, no update
  is lost.
- `publish_if_unchanged` and `remove_if_unchanged` refuse to act on a file
  whose content differs from the digest presented, and report the path and
  both digests.
- `create_exclusive` never replaces anything, and at most one concurrent
  creator succeeds.
- A lock held by a process that dies is released.
- A durable publish that has returned survives a crash of the process.
  Survival of power loss rests on the operating system honoring fsync.

The test suite proves these with real processes, including processes killed
mid-operation.

## Limits

- **Writers that ignore the lock.** The digest comparison and the rename are
  two steps. A writer that does not take the lock and writes between them is
  overwritten. The crate keeps that window as short as it can and does not
  close it.
- **A publish makes a new file.** The inode changes, so the filesystem
  creation time, ownership, extended attributes, and ACLs of the old file are
  not carried over. `publish_if_unchanged` carries over the permission bits
  and nothing else.
- **Hard links.** If the destination has other hard links, a publish replaces
  the content at this path only. The other links keep the old content.
- **One file at a time.** Nothing is atomic across two files.
- **Local filesystems.** Behavior on network filesystems is not promised.
- **Orphan temp files.** A process killed mid-publish can leave a temp file.
  It never leaves a partial destination. The sweep removes orphans.

## Behavior worth knowing

- Durable writes fsync the temp file before the rename and the parent
  directory after it. Cache writes skip both fsyncs and stay atomic. Appending
  a record does not sync its data, so a caller that needs that calls
  `sync_file_data`.
- Symlinks: the plain `atomic` writers replace a symlink at the destination
  and do not follow it. `publish_if_unchanged` follows the link, keeps it, and
  publishes to its target. `remove_if_unchanged` compares the target's content
  and removes the link itself. `create_exclusive` treats any existing entry,
  including a dangling symlink, as already existing.
- A missing file is a `Conflict` with no found digest, for both conditional
  functions.
- `create_exclusive` publishes through a hard link, so a filesystem without
  hard links gives an I/O error and never a partial file.
- Temp files are named `.<file name>.tmp.<pid>.<nonce>` beside the
  destination. `sweep_stale_temp_siblings` removes siblings with that prefix
  that are at least a given age old, and `is_orphan_temp_name` recognizes the
  names.

## Out of scope

Retry policy after a conflict, choosing where lock files live, path
containment, any knowledge of file contents, Windows, network filesystems, and
atomicity across files.

## Dependencies

The runtime dependencies are `serde`, `serde_json`, `thiserror`, `uuid` (v7),
and `sha2`, which provides SHA-256. `tempfile` is a dev-dependency. No
dependency compiles C. Beyond that list, `serde` also appears under
dev-dependencies with the `derive` feature: a test fixture derives
`Serialize` and the library itself does not use derive.

## Development

`rust-toolchain.toml` pins the exact toolchain the checks run on, so every
machine uses the same compiler and clippy. It does not bind consumers, who
build on Rust 1.89 or later.

The checks a contributor runs:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Plain `cargo test` runs everything. Some tests start child processes. The
suite is expected to pass under default test threading on repeated runs; ten
consecutive runs is the flake screen in use, a number chosen by judgment. The
test suite also enforces two invariants: every fsync the crate issues is
counted, and the dependency tree contains none of `cc`, `cmake`, `bindgen`, or
`pkg-config`.
