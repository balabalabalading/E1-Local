# E1 device service

## Native Mac preview (2026-12-12)

The executable retains the historical name `e1-wifi-agent`. A persistent TLS service can accept classic Bluetooth RFCOMM connections independently of the Wi-Fi listener. An unavailable Wi-Fi interface does not prevent a running Bluetooth listener from serving a paired Mac. Both paths use the existing paired trust and application authentication. The microphone has one owner across transports.

The native client uses `PREPARE_MIC` to reserve an authenticated connection without starting the recorder. `MIC` starts PCM capture over Wi-Fi and `MIC_DVI4` sends compact mono audio on the direct link. Both stop explicitly with `MIC_STOP`. File transfers are byte-for-byte originals. A separate `KEYS` connection temporarily routes side buttons to the Mac while the user enables the feature.

See the [native Mac guide](../../docs/development/native-macos.md) for setup, recovery and the local cross-build from macOS. See the [hardware results](../../docs/validation/native-validation.md) for current coverage. The older TCP deployment notes below describe earlier versions.

## Optional status and time correction

On an authenticated TLS list, `availableBytes` is the space available on the mounted recording medium. Only the persistent E1 service advertises `clockUnixSeconds`. A missing field does not imply zero. Older clients may ignore these fields.

A paired, explicitly enabled client can send `CLOCK <observed> <target>` in Unix seconds. The server requires a recent observation, idle capture, and a correction between 5 and 86,400 seconds. It retains one in-memory receipt (`clockUndo`) for up to 30 minutes. `CLOCK_UNDO <observed> <receipt>` restores the previous offset once, provided the service has not restarted and the clock has not otherwise changed. A success echoes the verb and second argument. The client does not replay a write after a lost response. Tests use a simulated setter.

## Device titles (historical snapshot, 2026-10-28)

`LIST.filename` now uses the recording index's `titleName`, retaining the audio
extension from `playbackPath`. Empty titles fall back to the original basename.
Path separators, control characters and Windows-invalid characters are replaced;
reserved names are prefixed and long titles are bounded. The existing desktop
archive collision handling still applies. `sourcePath`, recording IDs and source
file lookup remain unchanged; no device recording is renamed. Already exported
files are not renamed automatically. The existing installed helper must be updated
before desktop lists and new exports receive these names.

The live device schema was read through USB without modifying the database.
All 32 agent tests, formatting and Clippy passed, including the secure desktop
client receiving a custom title. Real-device title export remains to be accepted.

This AArch64 helper exposes a limited set of operations over one TCP port:

- `PING` / `LIST`: check the service and read the E1 recording index.
- `GET <id>`: stream a completed local recording after checking its indexed path and SHA-256.
- `STAT` / `GET_RANGE`: read source size/hash and a version-bound file suffix for verified resumption.
- `MIC` / `MIC_STOP`: stream or stop 16 kHz mono S16 PDM capture.
- `STOP`: stop the helper; temporary sessions remove their own files, while persistent sessions disable their supervisor.

It does not expose a shell, arbitrary paths, or writes to recordings. It binds to the current `wlan0` IPv4 address and uses a random per-session token. Existing invocations use the transitional `legacy-v2` transport on a trusted private Wi-Fi network; the source also supports explicit TLS transport as described below.

The host installs owned service files into a unique `/userdata/.e1-local-agent-*` directory over the authorized USB ADB session. Temporary mode ends with the device session; persistent mode uses the separately documented userdata hook and supervisor. Physical reboot acceptance is still pending. No factory program, firmware, system partition, or original recording is changed. The currently bundled/deployed helper remains the previously verified v2 build; the TLS source candidate has not been installed.

Current TLS source requires a musl-capable C compiler and archiver in addition to Rust's `aarch64-unknown-linux-musl` target. Use the candidate-build environment and command recorded below; those commands do not replace `mac/vendor/`. The existing `build-macos.sh` is a packaging entrypoint that **copies** the built executable into vendor and also requires the cross-compiler environment. Do not run it merely to validate an unreleased TLS candidate.

## Protocol v2 authentication and discovery (source implementation)

The source supports mutual PSK possession proofs before commands. WP1 host-loopback and physical-device acceptance are recorded in `docs/acceptance.md`. The persistent-lifecycle changes below require their own device acceptance.

The existing 64-character lowercase-hex token decodes to a 32-byte HMAC-SHA256 key. Both nonces are 32 random bytes encoded as 64 lowercase hex characters. The server obtains its nonce from `/dev/urandom`.

1. Client sends `HELLO2 <client-nonce>\n`.
2. Server sends `CHALLENGE2 <server-nonce> <server-proof>\n`.
3. Client verifies the server proof, then sends `AUTH2 <client-proof>\n` and the existing command line.

Proof input is the exact ASCII string `server\n<client-nonce>\n<server-nonce>\n` or `client\n<client-nonce>\n<server-nonce>\n`; each `\n` here means one newline byte. Proofs are lowercase hex. Verification uses the HMAC library's constant-time verifier. Invalid v2 requests return `ERR unauthorized` before a command is read or executed. Existing `AUTH <token>` requests remain accepted only for compatibility with the already running prototype clients; clients configured for v2 must never downgrade to that plaintext-secret exchange.

Discovery listens on IPv4 UDP `0.0.0.0:47438` while the helper is running. It accepts only `E1DISCOVER/1 <client-nonce>\n` and returns `E1HERE/1 <client-nonce> <tcp-port> <proof>\n`. The discovery proof input is `discovery\n<client-nonce>\n<decimal-tcp-port>\n`. The token is never included in discovery. Receivers must validate the nonce and proof before treating a reply as a candidate and must still verify the TCP server proof. Malformed or oversized requests receive no reply. UDP handling exits within its receive-timeout interval after `STOP` changes the shared running state.

This v2 HMAC layer authenticates discovery and possession of the pair key. On `legacy-v2` transport it does **not** encrypt recording/audio payloads or protect subsequent plaintext commands against an active on-path attacker. Legacy AUTH remains unsuitable for public-network use. TLS source support does not mean the existing deployed service has migrated. The default temporary lifecycle still binds a specific address; the optional persistent lifecycle below adds Linux interface-restricted wildcard sockets.

## Explicit TLS transport (source integration)

Add `--transport tls --tls-cert /owned/path/server-cert.der --tls-key /owned/path/server-key.der` to an otherwise valid invocation. The certificate file is one DER-encoded server certificate; the private key file is DER-encoded PKCS8. Both files must already be installed by an authorized pairing flow. This helper does not create certificates, change host trust, install files, or modify the original firmware. Credentials load once at startup through the shared `e1-tls` library; missing/invalid credentials abort startup with a fixed error that omits file contents and private paths. Restart is required after changing the files.

TLS 1.3 must complete before any application line is parsed. TLS connections then require the existing `HELLO2`/`AUTH2` proof before commands; the older `AUTH <token>` exchange is rejected in TLS mode. Clients must use their paired CA and stable DNS identity; connecting to a discovered IP must not weaken that identity verification. Incorrect TLS, an untrusted certificate, plaintext `HELLO2`, and incorrect v2 proof cannot execute commands. A TLS failure closes the connection and never retries or interprets the bytes as plaintext.

`--transport legacy-v2` explicitly retains the existing development protocol, including compatibility with old `AUTH` clients. Omitting `--transport` also retains that mode only so existing installed supervisor invocations continue to work during migration. This default is an argument compatibility choice, **not network-data detection or TLS fallback**. `tls` without both files, or `legacy-v2`/the omitted default with either TLS file argument, is rejected. Host pairing, installer/supervisor migration, public-release policy, and device acceptance are separate work packages; no existing service is silently upgraded by this source change.

Each connection has one buffered transport owner. Challenge responses, command replies, and PCM chunks are flushed through that same writer; TLS state is never cloned for split readers/writers. Active MIC cancellation retains only a cloned underlying TCP shutdown handle, allowing `MIC_STOP`/shutdown to interrupt capture without sharing TLS state. UDP discovery remains the existing authenticated v2 exchange and does not by itself identify or select a transport mode.

Transport regression tests use a generated fixture CA/leaf certificate, real loopback TLS, a temporary empty SQLite index and synthetic PCM executable. They do not open a host microphone, contact an E1, replace the bundled helper or prove physical capture. Build the ARM target directly with Cargo for later integration; the convenience `build-macos.sh` above copies over `mac/vendor`, so do not use it for source-only validation.

TLS-A2 local validation: 28 device tests, all-target Clippy with `-D warnings`, formatting and diff whitespace checks passed. This includes TLS `MIC_STOP` interrupting the underlying socket and reaping synthetic capture. One cross-layer regression uses the actual `desktop/core::Client::new_secure` against the actual device handler for PING, a nonempty LIST, exact synthetic PCM bytes and acknowledged `MIC_STOP` with capture cleanup; it does not reproduce the client protocol in the fixture. The core dependency is test-only. A pre-existing parallel lifecycle fixture failure was isolated by replacing timestamp-based test directory names with independent temporary directories; product lifecycle behavior was not changed. ARM cross-compilation, installer migration and physical TLS acceptance are recorded separately when executed; these host tests do not establish them.

### ARM release build evidence (2026-10-27)

The device release binary was cross-compiled successfully with locked dependencies, Zig 0.17.0 CC/AR wrappers and the current Rust toolchain's `rust-lld`. The first attempt succeeded; no target cleanup was necessary. The command used the validated temporary wrappers under `/private/tmp/e1-tls-zig-cc-vn34pmig/` and did **not** run `build-macos.sh` or copy into `mac/vendor`.

- Output: `device/e1_wifi_agent/target/aarch64-unknown-linux-musl/release/e1-wifi-agent`.
- `file`: ELF 64-bit LSB executable, ARM aarch64, statically linked, not stripped.
- Size: 2,261,064 bytes. SHA-256: `11d1cbaecd009f95dc1f2ec7d6ef8f34c812361f3d33131b1890fc472bbdc599`.
- Existing vendor SHA-256 was checked before and after and remained `243ef86b23698b4e4425dccc96b597658a410d32d4395f40357988271977ccd5`. It differs from this TLS build. Earlier observations that the vendor matched the local release artifact describe the earlier build, not this new artifact.

The ELF was not executed or deployed; physical TLS, PDM capture and integration with service startup remain unverified. Host tests use synthetic capture only. The repository now provides equivalent reusable wrappers under `shared/tls/tools`; a future source-only build can use them from the repository root as follows (set `E1_ZIG` to an existing trusted Zig executable, with a writable cache directory):

```sh
export E1_ZIG=/absolute/path/to/zig
export CC_aarch64_unknown_linux_musl="$PWD/shared/tls/tools/zig-cc-arm.sh"
export AR_aarch64_unknown_linux_musl="$PWD/shared/tls/tools/zig-ar-arm.sh"
export ZIG_GLOBAL_CACHE_DIR=/absolute/writable/zig-cache
toolchain_sysroot="$(rustc --print sysroot)"
toolchain_host="$(rustc -vV | sed -n 's/^host: //p')"
cargo rustc --locked --manifest-path device/e1_wifi_agent/Cargo.toml \
  --release --target aarch64-unknown-linux-musl -- \
  -C linker-flavor=ld.lld \
  -C "linker=$toolchain_sysroot/lib/rustlib/$toolchain_host/bin/rust-lld"
```

This reusable-wrapper form is documented for reproduction; this device build used the preceding temporary-wrapper form, not a second build with the repository wrappers.

Validation from the repository root:

```sh
cargo test --manifest-path device/e1_wifi_agent/Cargo.toml
cargo clippy --manifest-path device/e1_wifi_agent/Cargo.toml --all-targets -- -D warnings
```

The tests cover fixed Python `hmac`/`hashlib` vectors, malformed requests, incorrect proof rejection before `STOP`, legacy compatibility, a real loopback v2 TCP PING with an initially nonblocking accepted socket, and real loopback UDP request/reply and shutdown. Accepted connections explicitly switch to blocking I/O with read/write timeouts so BSD/macOS listener inheritance cannot reject a valid AUTH2 message before it arrives. They do not prove physical-device broadcast reachability, IP-change recovery, reboot startup, or microphone behavior.

## Persistent lifecycle (WP2 source, device acceptance pending)

Add `--lifecycle persistent --interface wlan0 --bind 0.0.0.0:47437` to use persistent service files. `temporary` is the default lifecycle. Persistent startup requires an `enabled` file beside `token` in a directory named exactly `.e1-local-agent-<16 lowercase hex>`.

Persistent `STOP` removes `enabled` before acknowledging shutdown. It preserves the executable, pairing token, supervisor, and installation manifest; the supervisor sees the missing marker and does not restart. If the marker cannot be removed, `STOP` reports an error and keeps serving, rather than claiming a stop that will restart. Temporary `STOP` keeps its existing cleanup behavior.

`--interface` accepts only `wlan0`, requires the fixed wildcard address/port, and uses Linux `SO_BINDTODEVICE` for both TCP and UDP. Failure to apply the restriction aborts startup. The listener follows the wlan interface through IPv4 address changes instead of retaining a former DHCP address; this still requires actual-device address-change acceptance. Non-Linux builds reject the interface option. A wildcard bind alone is not a substitute for the interface restriction.

HUP/INT/TERM request graceful shutdown without disabling persistent service: the supervisor may restart after an unexpected termination. Shutdown stops active audio, closes its network stream, and reaps the capture child. A capture guard also cleans up early failures before a stream is fully established. Explicit `STOP` disables restart; installer/USB stop must remove `enabled` before signaling the supervisor.

`device/service/supervisor.sh` is a static script installed in the service directory. It uses `/usr/bin/flock` on FD 9, so stale PID files never authorize killing a process and cannot block startup after the actual kernel lock is released. The lock inode is retained. Runtime files are `supervisor.lock`, `supervisor.pid`, `agent.pid`, and `supervisor.log`. It waits for `/userdata/databases/E1-DATA.db` and `/mnt/sdcard`, then runs the helper; unexpected exits are retried after two seconds only while `enabled` remains present. A HUP/INT/TERM stops its own tracked child.

`device/service/boot-hook.sh.in` has the single placeholder `@SERVICE_DIR@`; the host installer must render only a validated owned userdata directory. The hook starts the supervisor through `/usr/bin/setsid` only while enabled. This template itself does not install a hook, reboot, or modify a factory program.

Additional validation:

```sh
cargo build --manifest-path device/e1_wifi_agent/Cargo.toml
E1_AGENT_BINARY=device/e1_wifi_agent/target/debug/e1-wifi-agent python3 -m unittest discover -s device/service/tests -v
```

The shell harness substitutes temporary fixture paths and a Python wrapper for the unavailable macOS flock executable while exercising the host kernel's file lock. Native process tests use a synthetic capture process to verify persistent STOP preservation and SIGTERM capture cleanup. They do not prove real PDM capture, Linux SO_BINDTODEVICE, physical DHCP renewal, factory boot timing, or reboot/uninstall behavior.
