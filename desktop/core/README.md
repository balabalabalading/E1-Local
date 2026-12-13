# E1 desktop core

A standalone Rust library for the desktop application's shared TCP transport.
It uses `std::net`, pairing-scoped rustls TLS, portable system randomness,
HMAC-SHA256, and serde. It does
not require Python, Swift, shell commands, or a platform audio driver.

For protected transport the caller supplies an endpoint, pairing token, positive
socket timeout, the pairing CA in DER, and its stable DNS identity:

```rust,no_run
use e1_desktop_core::{Client, Result};
use std::{net::SocketAddr, time::Duration};

fn read_device(address: SocketAddr, token: &str, ca_der: &[u8], stable_dns: &str) -> Result<()> {
    let client = Client::new_secure(address, token, Duration::from_secs(5), ca_der, stable_dns)?
        .with_file_preparation_timeout(Duration::from_secs(30))?;
    println!("{}", client.ping()?);
    let recordings = client.list_recordings()?;
    if let Some(recording) = recordings.items.iter().find(|r| r.selectable) {
        let stat = client.stat(recording.id)?;
        let mut suffix = client.open_range(recording.id, &stat, 0)?;
        // The task layer chooses a private partial file and calls io::copy.
        // It must hash the ENTIRE assembled file, compare to stat.sha256,
        // fsync, and atomically commit only after a match.
        std::io::copy(&mut suffix, &mut std::io::sink())?;
    }
    Ok(())
}
```

`Client` verifies the server proof before sending `AUTH2` and its business
command. It sends each command once and never falls back to legacy `AUTH`.
Neither the key nor the token appears in `Client`'s `Debug` output. Callers own
credential storage, endpoint discovery, revocation, and task retry policy.
`new_secure` validates the certificate chain, validity and stable DNS name using
only the supplied pairing CA before sending HELLO2. HMAC authentication and all
commands, metadata, recording bytes and microphone PCM then travel inside TLS
1.3. There are no system roots, custom certificate verifier or plaintext fallback.
Wrong CA/name is `Error::Authentication`, a TLS protocol rejection is
`Error::Protocol`, and ordinary socket/deadline failure remains `Error::Io`.
Malformed local CA/name is `Error::InvalidInput` at construction.

`Client::new` remains an **explicit legacy development interface**, with plaintext
business data. It never upgrades itself to TLS, and the protected constructor
never falls back to it. Choose the constructor from validated pairing policy,
not from a failed connection attempt. This library does not migrate existing
configuration or deploy a TLS device service.

`Client::clone()` preserves trust and key. `client.with_address(candidate)`
changes only the socket address; TLS CA, stable DNS identity, pairing key and
ordinary and file-preparation timeouts stay unchanged. This is the address-discovery/retry integration path for
secure clients. `is_secure()` exposes the transport mode without exposing trust
material. MicStream/RangeDownload retain their existing read APIs. MicControl
duplicates only the underlying TCP shutdown handle, so it can still interrupt a
blocked TLS read without cloning TLS session state or opening another connection.

Supported operations are `PING`, `LIST`, `STAT`, `GET_RANGE`, `MIC`, and `MIC_STOP`. LIST is limited
to 2 MiB and response lines to 4096 bytes. Range headers must exactly match the
requested full size, digest, and offset. `RangeDownload` implements `Read`, stops
at the declared suffix length, and returns `UnexpectedEof` on an early disconnect.
It does not itself validate the full file digest, because a resumed stream does
not contain the retained prefix. Microphone operations are explicit and never
replayed.

`with_file_preparation_timeout` explicitly sets a positive per-read wait of at
most 60 seconds for **only** the authenticated `STAT` and `GET_RANGE` response
headers. E1 computes a full source checksum before either header; a large
recording can need longer than the ordinary socket timeout. New clients retain
their original timeout until a caller selects this separate policy. TCP/TLS
connection, certificate/HMAC authentication, PING/LIST and microphone commands
keep the ordinary timeout. After a file header arrives, the range body uses the
ordinary timeout again, preserving prompt detection of a stalled transfer.
The policy is retained by clone/address rebinding and never changes TLS trust.
This is not a total operation deadline: the existing synchronous header reader
and its 4096-byte bound remain. Cancellation during checksum preparation can
still wait for a response or this read timeout; this increment adds no separate
file-request cancellation handle or automatic command replay.

Errors distinguish local I/O, invalid arguments, protocol violations, failed
server identity, remote rejection, and unavailable secure randomness. A remote
error message is device-supplied text and should be rendered as plain text.

Validation:

```sh
cargo test --manifest-path desktop/core/Cargo.toml --offline
cargo clippy --manifest-path desktop/core/Cargo.toml --offline --all-targets -- -D warnings
```

Tests use actual localhost TCP sockets. macOS compilation and tests do not prove
Windows compilation, Windows USB/audio behavior, or E1 hardware interoperability.

Signed discovery is available through `discovery::discover(token, timeout)`.
`if-addrs` 0.14 reads native Unix/Windows interface APIs, filtering operational
private IPv4 interfaces and computing each directed broadcast. It runs no
`ifconfig` or `ipconfig`. A round queries up to 16 interfaces with a fresh nonce,
accepts at most 32 datagrams, and has one network deadline capped at two seconds.
Only exact responses signed for this nonce and the paired key are candidates.
An individual bind/send failure skips that interface, allowing the other NICs
to participate. No successful reply returns an empty candidate list.

A `DiscoveryCandidate` is not a verified cached endpoint. Call
`candidate.verify(token, tcp_timeout)` for an explicitly legacy development
session to independently authenticate its current
TCP service and PING before saving it. Secure sessions instead use
`paired_secure_client.with_address(candidate.address().into()).ping()` so the
original CA, stable DNS name and key remain mandatory. Never use the legacy
candidate verifier as a fallback for a protected pairing.
The library never reads or changes the
application's configuration. `discover_on_interfaces` also accepts an explicit
snapshot returned by `local_interfaces`, so applications can own network-change
notifications without repeatedly spawning interface enumeration commands.

The existing manual probe is **legacy-development only**; it does not select or
verify TLS configuration and is not a protected-session acceptance tool.
It accepts an **explicit** JSON configuration path containing
`host`, `port`, and `token` (additional fields are ignored). It does not search
for credentials, print the key, or change configuration/device state:

```sh
cargo run --manifest-path desktop/core/Cargo.toml --example probe -- /explicit/path/session.json
cargo run --manifest-path desktop/core/Cargo.toml --example probe -- /explicit/path/session.json --discover
```

The second form tests signed UDP discovery followed by TCP verification and LIST.
Interface filtering and signed responses have automated fixtures; native Windows
enumeration and broadcast behavior still require Windows build/hardware tests.
Dependency source: [if-addrs 0.14](https://docs.rs/if-addrs/0.14.0/if_addrs/),
licensed MIT OR BSD-3-Clause.

## Microphone transport

`Client::open_microphone()` sends MIC once after server identity verification.
It requires the exact device ACK `OK PCM S16_LE 16000 1` and returns `MicStream`
implementing `std::io::Read`. `stream.format()` returns `MICROPHONE_FORMAT`:
`PcmSampleFormat::S16Le`, 16000 Hz, mono. Reads preserve the raw byte stream;
network chunks can split a 16-bit sample, so the audio sink assembles complete
little-endian samples.

A remote EOF before the caller closes the stream returns `UnexpectedEof`.
Socket failures preserve their I/O error kind; the client's configured read
timeout also applies to microphone reads. A terminal read error closes the local
data socket, and no path reconnects or replays MIC. After local close, subsequent
reads return zero. `MicStream::close()` is idempotent and `Drop` shuts down the
existing data connection without opening another connection or waiting for an ACK.

`Client::stop_microphone()` explicitly authenticates a separate connection, sends
MIC_STOP exactly once, and requires `OK microphone stopped`. The upper session
layer must call it when the user stops capture or the app exits; it must also
close/drop its MicStream and audio sink, including if the stop command fails.
Closing the data socket normally makes the device's next audio write fail and
its CaptureGuard kill/reap arecord. If arecord is stalled reading audio, socket
closure alone does not prove immediate child cleanup. MIC_STOP shuts down the
capture connection and sends TERM to the capture PID; its ACK confirms stop was
requested, not that child reaping is already complete. No blocking network stop
is hidden in Drop.

This module does not select audio devices, play audio, change system input,
start recording on app launch, or implement an automatic microphone retry policy.
Its TCP fixtures use synthetic PCM only; hardware capture, Windows audio, and
virtual microphone routing remain separate acceptance gates.

## TLS integration verification

The TLS client fixtures generate temporary in-memory CA/leaf material and use
real localhost TLS connections. They cover PING/LIST/STAT/range bytes, PCM and
shutdown, retained trust/key across clone and address change, wrong CA/name,
inner HMAC rejection, plaintext rejection without fallback, and I/O versus
identity classification. No real configuration, audio hardware or device is
read or changed by these fixtures.

The TLS dependency introduces ring's native C/assembly build requirements.
Windows checking for this increment needs the actual Windows C SDK/headers;
installing the Rust Windows standard-library target alone is insufficient.
No Windows TLS build/link/runtime result is claimed here. Device deployment,
pairing migration, app factories and secure address recovery remain upper-layer
integration work.
