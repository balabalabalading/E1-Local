# E1 microphone session controller

`e1-microphone` combines the native `e1-desktop-core` PCM connection and `e1-audio` output sink. It never chooses a default output, changes a system device, discovers addresses, or resumes capture after a disconnect. Only an explicit `start()` opens the selected endpoint and requests MIC.

## Native API

Create a `Client` with an explicit paired endpoint/key and a short finite network timeout. Pass the exact output ID selected from `e1_audio::enumerate_output_devices()`:

```rust,no_run
use e1_desktop_core::Client;
use e1_microphone::{Microphone, Options, StopMode};
use std::time::Duration;
# fn example(client: Client, selected_output_id: String) -> Result<(), Box<dyn std::error::Error>> {
let microphone = Microphone::native(client, selected_output_id, 120, Options::default())?;
microphone.start()?; // returns immediately; inspect snapshot().phase
// At the user's ordinary stop action, retain already received PCM where possible.
let result = microphone.stop(
    StopMode::Drain(Duration::from_millis(500)),
    Duration::from_secs(2),
);
// StopPending means cleanup is still in progress, not successful remote stop.
if let Ok(snapshot) = result {
    println!("{:?}", snapshot.phase);
}
# Ok(())
# }
```

The states are Starting, Running, Stopping, Stopped and Failed. A second start is refused until the previous run is terminal. The snapshot includes the audio monitor's levels/counters and explicit remote-stop status. Transport/device errors contain no pairing key; applications should still translate these technical errors into their own user-facing messages.

`request_stop()` is nonblocking. `stop(mode, timeout)` waits at most the caller's deadline; `StopPending` leaves the truthful Stopping state and refuses a new session. A slow startup is cancelled and cleaned up when its platform call returns. The capture/output thread owns and releases the platform audio stream.

## Cleanup and audio tail

- Output opens before MIC. An unavailable output never starts remote capture.
- `MicControl` locally shuts down the existing data socket from a control thread, waking blocked Read without waiting for the device to send data.
- Ordinary `Drain(wait)` closes input and requests one MIC_STOP, calls `PcmInput::finish_wait` to reserve interpolation-tail capacity, then waits for the audio library's timestamp-based playback completion using the **remaining part of the same** `wait` budget (maximum two seconds). Only after that does it release the sink. Capacity/playback timeout is a visible failure, not a claim that the tail played. The controller forwards complete 16-bit samples only; an unpaired final half-sample at input shutdown is discarded, while complete samples are forwarded in order.
- Native input reads are at most 10 ms each, but TCP can deliver many such reads in one burst. `NativeSink::push` uses `push_pcm_wait` with a 250 ms producer deadline, reserving room for the entire chunk before consuming it. The audio callback remains nonblocking. Immediate cancellation mutes the monitor and interrupts that wait. A stalled sink ends the session with a visible error instead of silently dropping new frames or retrying/replaying the chunk. No additional unbounded queue is created.
- Underrun counters include intentional silence while output is open before MIC is ready and after PCM ends; they are not a count of lost input samples. This backpressure change addresses avoidable queue overflow, not E1 capture-period tuning, overall startup latency or clock-drift correction. Actual routing and sustained-session timing still require hardware acceptance.
- Disconnect, startup cancellation, panic, `Immediate`, or controller Drop mutes/releases promptly and discards queued tail audio. An Immediate stop can interrupt a pending graceful wait.
- Explicit device rejection (including busy) and failures before MIC are not followed by MIC_STOP; this avoids stopping another active session. If MIC may have reached the device but its acknowledgement is lost/invalid, cleanup attempts one bounded MIC_STOP.
- The device protocol has one global MIC_STOP rather than a per-session stop identifier. This controller suppresses STOP after explicit busy/rejection, but does not claim isolation between independently controlled, concurrent applications.
- A failed MIC_STOP is visible even after local audio resources are released. ACK only confirms acceptance; it does **not** prove the capture child has already been reaped. Real-device process cleanup must be checked by integration acceptance.
- Drop requests Immediate cleanup and waits up to `Options::shutdown_timeout` (default two seconds, maximum ten). It never waits indefinitely. If an adapter is still returning from startup/network I/O, cleanup can finish in the retained worker after Drop. The app must not treat process exit itself as evidence of remote cleanup.

`Network`, `Capture`, `CaptureControl`, `SinkFactory`, `Sink`, and `SinkControl` are injectable for lifecycle tests. Implementations must use finite I/O/platform operations and a fast, thread-safe local interrupt. No retry is performed by this controller; a failed connection needs a fresh user start.

## Verification boundaries

Lifecycle tests use fake blocking capture/sink adapters to test real concurrency, cancellation and cleanup ordering without touching audio hardware. Core TCP tests cover the new shutdown handle and start-ownership classification with real localhost sockets. The native adapters compile against the actual network and CPAL APIs. No real microphone capture, device enumeration, output playback, Windows execution, or WeChat transcription is claimed by these tests.

```sh
cargo test --locked --manifest-path desktop/microphone/Cargo.toml
cargo clippy --locked --manifest-path desktop/microphone/Cargo.toml --all-targets -- -D warnings
```

## Explicit manual hardware probe

The example only prints usage with no arguments or `--help`. With **all three explicit arguments**, it opens that exact output ID and starts actual E1 microphone capture for 1–10 seconds, then performs a bounded graceful stop. It does not select a default sink, save audio, write configuration, enumerate devices, or print pairing credentials. Its output is limited to phase, remote-stop category and audio counters/levels. Runtime failures print fixed messages rather than raw configuration/device errors.

```sh
cargo run --locked --manifest-path desktop/microphone/Cargo.toml --example probe -- \
  /absolute/path/to/existing/wifi-session.json \
  'user-selected-output-device-id' \
  3
```

The supplied pairing must already be v2 or v3 with a private IPv4 endpoint. The probe reuses `e1_service::PairingConfig` validation and its client constructor (800 ms transport timeout), with a three-second startup limit and bounded stop waits. A v3 pairing uses only its paired CA and stable DNS name over TLS 1.3; invalid/missing TLS fields and mixed legacy/TLS configurations fail before opening output or capture. There is no TLS-to-legacy fallback, discovery, microphone replay or configuration write. The file read remains capped at 64 KiB. The service/pairing dependencies belong only to this example/test build, not the production microphone library. Parent integration acceptance must separately confirm remote capture-child cleanup and actual virtual-device routing. The example tests use freshly issued temporary certificates and check client construction only; they do not connect to a device, enumerate/open audio hardware or start capture. No hardware run is included in this automated verification.

```sh
cargo test --locked --manifest-path desktop/microphone/Cargo.toml --example probe
cargo clippy --locked --manifest-path desktop/microphone/Cargo.toml --example probe --tests -- -D warnings
```


## TLS probe checkpoint (2026-10-27, C2a/C2)

Five direct example tests passed after the v3 and mixed-v2 cases first failed; Clippy/formatting and independent focused review passed. They construct clients from temporary test certificates without connecting or opening audio. This does not replace hardware acceptance.

A separate, explicitly authorized single three-second **v3 TLS** native probe used `coreaudio:BlackHole2ch_UID` (48000 Hz, stereo f32). It reached Running then Stopped with remote-stop acknowledgement: final inputFrames=47920, droppedFrames=0, streamErrors=0 and queuedFrames=0. An independently started six-second FFmpeg/AVFoundation receiver selected the freshly enumerated BlackHole 2ch input, read nonzero audio (RMS -32.351348 dBFS), and exited 0 with null output. No audio file was saved or played, no default device or permission was changed, and live pairing bytes were unchanged.

UnderrunFrames was 34816 at the first Running snapshot, 41394 before stopping and 42608 finally. These counters include startup/shutdown silence; neither zero drops nor the nonzero receiver level establishes continuous audio, human voice quality, latency or complete first/last syllables. Human voice, WeChat transcription, long sessions, GUI controls and Windows hardware remain unverified.

The initial post-run USB check had a **harness-only TypeError** (the device enumeration tuple was passed where a serial string was required). Correcting that read-only call, without another capture, confirmed `arecord` had exited. ACK alone was not used as proof. The explicit service rollback subsequently restored the original v2 config/journal bytes and passed v2 PING/LIST58 plus inspect at 03:35:48 +08; the device was left on v2. See `docs/acceptance.md` for the private evidence locations and stage boundaries.
