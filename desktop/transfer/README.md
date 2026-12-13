# E1 desktop recording tasks

`e1-transfer` is a synchronous Rust library for the desktop app's local archive
tasks. It uses `../core` directly and does not require Python, a local HTTP
server, or external programs. Call it from a background worker such as Tauri's
`spawn_blocking`; progress callbacks run on that worker.

```rust,ignore
use e1_transfer::{import_recording, TransferOptions, TransferRequest};
use std::sync::atomic::AtomicBool;

// client and recording come from an explicitly paired core::Client and LIST.
let cancelled = AtomicBool::new(false);
let result = import_recording(
    &client,
    TransferRequest {
        fingerprint: &paired_device_fingerprint,
        recording: &recording,
        directory: &selected_archive_directory,
    },
    TransferOptions::default(),
    &cancelled,
    |progress| { /* forward this typed progress to the UI */ },
)?;
```

The result includes the final path, bytes, SHA-256 and `Imported` or
`AlreadyPresent`. This is a result for the current destination, not a permanent
imported flag. The library has no imported-recording database.

## Transaction behavior

- Only selectable, completed local recordings with portable single-file names
  are accepted. Device originals are never changed.
- Before requesting the body, STAT identifies the current source version. A
  candidate already in the selected directory is compared by size and complete
  SHA-256. A matching file requires no GET_RANGE request.
- Different files with the same name are retained. New names use the recording
  ID and source digest as needed; no final path is overwritten.
- A stable `.e1-import.lock` kernel lock protects the entire archive transaction,
  including checksum verification and publication. Other processes get `Busy`
  rather than writing the same partial file. The lock file remains intentionally.
- Partial names contain a SHA-256 of the supplied device identity and recording
  ID. Their `.json` sidecar binds the owner, device identity, ID, source size and
  complete source digest. Unregistered partials, foreign metadata and symbolic
  link paths are preserved and rejected.
- A changed source version resets only this task's verified owned partial.
  Interrupted transfers are retained for bounded automatic retries or the next
  explicit run. The default is three transfer attempts, configurable from one
  to five. Before a retry, transient I/O errors from an authenticated endpoint
  resolver are polled within a separate `reconnect_timeout` window (default
  60 seconds, maximum 120). Those failed resolution probes no longer consume
  transfer attempts. Zero allows one immediate probe without polling. Polling
  uses `retry_delay`, clamped to 25 ms–10 s to avoid a zero-delay busy loop.
  The window is per interruption, not an unlimited file/job lifetime; repeated
  transfer failures still exhaust `max_attempts`. A resolver must itself be
  bounded. A probe that returns after the window or cancellation cannot start
  STAT/GET_RANGE. The app's resolver remains bounded and cancellation-aware.
  Retrying and subsequent preparation progress retain the known source length
  and partial byte count; a changed source still resets only its owned partial.
- Only connection failures and the explicit `recording version changed` response
  are retried. Authentication, protocol and other device rejections are returned
  immediately. There are no MIC/STOP requests or automatic audio replay.
- After the final complete SHA-256 check, a same-directory hard link publishes
  the final file atomically without replacing an existing path. Filesystems
  without this operation return `AtomicPublish` and retain the owned partial;
  there is no unsafe copy/rename fallback. Linux/macOS directory entries are
  synced; Windows uses synced file data but does not claim directory-fsync crash
  guarantees.
- Cancellation is checked before network operations, between receive/hash
  blocks, and before publication. A blocked socket read may take up to the
  `Client`'s configured timeout before noticing cancellation. Completed archive
  files appear only after validation; cancellation retains owned partials.

`import_recording_with_resolver` additionally accepts a retry-only endpoint
resolver. The resolver must return a client for the same pairing identity,
verified with that pairing's key. Temporary I/O failures from this callback
receive the separate recovery window; authentication/protocol rejections remain
terminal. The simple `import_recording` wrapper returns the same client without
probing, so it retains its direct-endpoint transfer-attempt behavior rather than
performing discovery or network-reassociation polling by itself.
This allows the app to compose signed address
discovery without putting credentials, system configuration or discovery policy
inside the task engine. The default `import_recording` retries the same explicit
endpoint; it does not itself discover a changed address.

The core v2 wire protocol still carries recording bytes in plaintext after
authentication. This library does not upgrade transport encryption.

## Validation

```sh
cargo test --locked --manifest-path desktop/transfer/Cargo.toml
cargo clippy --locked --manifest-path desktop/transfer/Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path desktop/transfer/Cargo.toml -- --check
```

The integration suite uses real authenticated localhost TCP connections and
temporary directories. It covers offset recovery, source changes, partial
survival across runs, destination changes, duplicate/no-body behavior, name
collisions, checksum rejection, cancellation, a concurrent foreign final file,
and a child-process lock check during verification/commit. `lock_child` is an
ignored test entry used explicitly as that child-process fixture, not a skipped
acceptance case.

Tests and Clippy were run on Apple Silicon macOS. Windows compilation/runtime,
E1 hardware transfers, real Wi-Fi loss, desktop integration and alternative
filesystems have not been verified by this package.

## Manual device download probe

`download_probe` is an explicit developer acceptance tool. It has no default
config, recording ID, or destination. Supply an existing absolute v2 session
configuration path, one positive recording ID, and a dedicated absolute temporary
output directory. The configuration must include `host`, `port`, `token`,
`fingerprint`, and `protocolVersion: 2`; credentials are never printed or changed.

```sh
cargo run --locked --manifest-path desktop/transfer/Cargo.toml --example download_probe -- <absolute-session.json> <recording-id> <absolute-temporary-output-directory>
```

The probe authenticates LIST and requires the exact ID to be uniquely present,
selectable, completed, and local. It then uses the normal transfer engine,
printing progress stages/byte counts and a JSON result containing path, bytes,
SHA-256, and disposition. Existing recordings are never overwritten: matching
content may return AlreadyPresent; collisions use the transfer engine's distinct
name and atomic no-replace publication. Device originals and pairing settings
are unchanged. Calling it without all three valid arguments exits before config
reads, network connections, or destination writes. No hardware run is implied by
building this example.

Direct parameter/selection tests:

```sh
cargo test --locked --manifest-path desktop/transfer/Cargo.toml --example download_probe
```

## Automatic recovery regression (2026-10-27)

A real authenticated localhost fixture reproduced the old failure: after a
four-byte range interruption, two unavailable resolution probes consumed the
remaining transfer attempts before the endpoint could recover. The same test
now permits four unavailable probes followed by recovery, requests range offset
4, and atomically publishes the verified complete file without manual retry.
Related fixtures cover bounded exhaustion, cancellation, retained progress,
identity rejection, zero-budget behavior and a successful probe arriving too
late. These tests do not establish the physical E1 Wi-Fi/DHCP outcome; that
acceptance must be repeated with the rebuilt application.
