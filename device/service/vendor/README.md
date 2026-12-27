# Bundled E1 device service

`e1-wifi-agent-tls-linux-aarch64` is the stripped static Linux AArch64 musl
binary built from [the Rust agent](../../e1_wifi_agent) and its locked
dependencies on 2026-12-23. It supports authenticated Wi-Fi and Bluetooth
RFCOMM, original-file transfer, live audio and temporary control of the E1 keys.
This version restarts failed Wi-Fi discovery and supports moving eligible
recordings into a protected on-device directory after explicit confirmation.
The latter retains the audio, any waveform and a recovery record on the E1.
It does not reclaim storage.

An authenticated list can report free bytes on the mounted recording volume.
The persistent TLS service accepts a bounded, opt-in system clock correction
when audio is idle. The same service process can undo its last correction
for up to 30 minutes. It does not modify the RTC, time zone or existing files.
This candidate passed host fixtures and two matching cross-builds. USB update,
startup after reboot and restoration of the previous TLS service were verified
on an E1. An in-range clock adjustment and undo still need device validation.

SHA-256: `4af9ed56a3af3e4640feba59665902678888176f0ecfc8a06f6bc43b8ec48244`

To build a candidate on macOS, install the Rust target
`aarch64-unknown-linux-musl`, set `E1_ZIG` to the absolute path of a verified
Zig 0.15.2 executable, and run `sh device/e1_wifi_agent/build-tls-macos.sh`
from the repository root. The build uses Rust LLD. This binary was built
with rustc 1.95.0 on Apple Silicon. The script prints the output path, type and
digest. It does not replace this resource or deploy anything.

Before replacing this binary, validate the candidate, update
`TLS_HELPER_SHA256` in `desktop/runtime/src/usb_setup.rs` and `AGENT_HASH`
in `desktop/macos/Tools/export_source.py`. Run the service,
runtime and device tests. The Mac app verifies the embedded resource. An
existing installation requires an explicit, ownership-checked USB transaction.
Updating the service keeps the paired credentials and launch hook. The
legacy development service is not used in the native Mac app.

The reviewed binary was reproduced byte-for-byte on the original toolchain
with the original remapping arguments and a fresh build directory. Changing
the checkout path can change the compiler's metadata hash even with remapped
strings. Do not replace the payload merely to match a different local build.

See [native validation](../../../docs/validation/native-validation.md) for test scope and limitations.
