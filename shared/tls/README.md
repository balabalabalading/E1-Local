# E1 TLS transport capability

This independent crate supplies owned synchronous TLS streams for later device
and desktop integration. It does not enable TLS in the product, create/install
pairing credentials, read system roots, change configuration, or deploy to E1.

`rustls` is configured explicitly with its **ring** provider and **TLS 1.3 only**.
Client verification uses the standard WebPKI verifier against exactly the caller's
single DER pairing CA plus a stable DNS server name. IP addresses are transport
endpoints, not certificate identity; IP server names are rejected. There is no
custom/dangerous certificate verifier, system-CA fallback, or plaintext fallback.
Server TLS has no client-certificate requirement; an upper-layer pairing/client
authorization protocol is still required before recording or microphone commands.

## API

```rust,ignore
let trust = e1_tls::ClientTrust::new(&pairing_ca_der, "paired-e1.test")?;
let mut client = trust.connect(endpoint, std::time::Duration::from_secs(5))?;

let identity = e1_tls::ServerIdentity::new(leaf_first_der_chain, pkcs8_der)?;
let mut server = identity.accept(accepted_tcp, std::time::Duration::from_secs(5))?;
```

Both methods return `OwnedTlsStream: Read + Write + Send`. Use `write_all` and
`flush` when application writes must finish before closure. `ClientTrust` and
`ServerIdentity` are cloneable opaque configurations with no Debug/Serialize.
The stream's Debug output contains only its role, not configuration or keys.

One timeout budget covers TCP connect plus the entire client TLS handshake;
server accept uses one handshake budget starting when `accept` is called.
Each underlying handshake read/write resets its socket timeout to the remaining
budget. Trickle traffic cannot extend it as with a constant SO_RCVTIMEO alone.
The budget is also checked after handshake processing. Accepted nonblocking
sockets are switched to blocking mode for this synchronous API.

After success, the deadline is removed and the same timeout value is the normal
per-I/O read/write timeout; it is not a total application-session deadline.

`stream.shutdown_handle()` clones the existing TCP socket for cancellation from
another thread. Use `handle.shutdown(Shutdown::Both)` to interrupt blocked TLS
I/O without holding the stream's mutable reference. **Never read or write data
through that raw handle**, which would bypass framing or consume TLS records.
Drop closes the underlying connection without blocking for a TLS close-notify.
Consequently a peer may observe an unclean EOF when the owner drops a stream.

Error categories:

- `InvalidInput`: malformed stable DNS name, IP identity name, invalid timeout.
- `Tls(rustls::Error)`: configuration or handshake protocol/certificate rejection.
  `is_identity_failure()` identifies standard invalid/missing certificate errors,
  including wrong CA, DNS mismatch, and expiry, without exposing rustls types to
  an upper transport's error classifier.
- `Io(io::Error)`: TCP or socket errors. Handshake total-budget exhaustion uses
  `TimedOut`; normal application I/O retains the platform error kind.

No connection is retried or downgraded by this crate. Certificates and private
keys are supplied in memory; no credentials are generated or persisted by the
runtime library. Test-only rcgen generates independent ephemeral fixtures in
memory and is not a runtime dependency.

## Validation and local builds

```sh
cargo test --locked --manifest-path shared/tls/Cargo.toml
cargo clippy --locked --manifest-path shared/tls/Cargo.toml --all-targets -- -D warnings
cargo run --locked --manifest-path shared/tls/Cargo.toml --example link_probe
```

Seven real localhost tests cover complete bytes in both directions, wrong CA/name/expired leaf,
plaintext rejection in both roles, trickled handshake deadlines in both roles,
normal post-handshake I/O timeout, cancellation through a cloned TCP handle, and
invalid input. macOS tests and the ring link-probe executable passed on the
development Apple Silicon Mac. No test certificates or real private keys are
stored in the repository.

Cross-target status on 2026-10-27:

- **ARM musl actual static link passed**, using the verified official Zig 0.17.0
  bundle for ring's C compiler **and archiver**, plus the existing Rust musl
  standard library and Rust LLD. `file` identifies the link-probe output as
  ELF64 AArch64, statically linked. The ARM binary was not run or deployed.
- **Windows source check is not passed** on this Mac: `cargo check --locked
  --manifest-path shared/tls/Cargo.toml --target x86_64-pc-windows-msvc --lib`
  reaches ring's C compilation but Apple cc lacks Windows SDK `assert.h`.
  Run it on a host/CI with MSVC Build Tools and a Windows SDK. The ARM Zig
  result does not establish Windows compilation or execution.

### Explicit Zig ARM build

Supply an already downloaded and independently verified Zig executable. These
scripts install nothing, change no global tool configuration, run no ARM binary,
and copy nothing to vendor or E1. The optional cache path is local build data;
without it the script creates and removes a private temporary Zig cache.

```sh
ZIG=/absolute/path/to/verified/zig \
E1_ZIG_CACHE_DIR=/absolute/temporary/build-cache \
sh shared/tls/tools/check-arm-link.sh
```

`tools/zig-cc-arm.sh` and `tools/zig-ar-arm.sh` are reusable by a later device
Cargo build with `E1_ZIG` set to the verified executable path. The CC wrapper
translates only cc-rs's `--target=aarch64-unknown-linux-musl` spelling to Zig's
`-target aarch64-linux-musl`. It preserves C flags and all target macros;
`__musl__` is never undefined or patched. Set both
`CC_aarch64_unknown_linux_musl` and `AR_aarch64_unknown_linux_musl` to these
wrappers. Rust still needs its target linker configured to the existing LLD.

If ring was previously built with the wrong archiver in this crate's target
cache, clear only that package's ARM release artifacts before switching tools:

```sh
cargo clean --manifest-path shared/tls/Cargo.toml --target aarch64-unknown-linux-musl --release -p ring
```

This was necessary because the prior cached ring build did not rerun for an
archiver environment change alone. Do not indiscriminately clear other targets.

### Preserved host-toolchain findings

The original `sh shared/tls/build-aarch64-macos.sh` uses the existing Rust LLD and
Apple clang by default. ring supports a freestanding include path for non-x86_64
musl, but this Mac's Apple clang 21 `stddef.h` unconditionally uses
`#include_next` when `__musl__` is defined, requiring an unavailable musl system
`stddef.h`. Zig's matching musl headers/compiler resolved that gap without a
macro workaround or global SDK installation.

With the C compiler corrected, the host Apple archiver initially produced a
96-byte archive containing only `__.SYMDEF SORTED` and no ELF object members.
The actual C object files were valid AArch64 ELF with the required ring symbols,
but LLD reported undefined ring symbols. Explicit `zig ar` produced the proper
1.3 MiB ring archive and the final static ELF linked successfully.

Neither Windows runtime behavior nor E1 TLS hardware acceptance is established
by this transport-capability build.
