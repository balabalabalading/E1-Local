# Native E1 USB primitives

`e1-usb` is a standalone Rust library for the desktop app. It uses the pinned
`rsadb = 0.1.1` USB library directly; no Python, rsadb executable or host shell
subprocess is used in its implementation. Dependency licensing remains
Apache-2.0 OR MIT as declared by rsadb. This crate does not install a service.

## API and ownership

- `enumerate(timeout)` returns only USB `2207:0011` devices exposing an ADB
  interface. It does not claim an interface. `select_e1(devices, serial)` refuses
  zero or ambiguous matches and an explicitly selected non-E1 device.
- `DeviceDescriptor::fingerprint()` uses the existing SHA-256 contract
  `SogouE1` + NUL + USB serial, compatible with the Mac prototype.
- `read_key(private_path)` reads the exact supplied private key without fallback.
  `load_or_create_key(private_path)` is an explicit local-only initializer: it
  uses `create_new`, never truncates an existing key, and creates new private
  files with mode 0600 on Unix. It does not overwrite or require a public-key
  file. On Windows the caller must supply a private per-user application folder
  with appropriate inherited ACLs; Windows ACL handling has not been validated.
- `UsbSession::connect(&descriptor, private_key, auth_wait)` re-enumerates and
  verifies VID/PID and serial before opening. The whole open/authorization wait
  is bounded. The caller must show the E1 authorization prompt guidance while
  waiting. It reads an existing key; key creation is a separate explicit call.
- `session.shell_checked(command, timeout)` runs a separately quoted
  `/bin/sh -eu -c` process and requires a random success marker at the end of
  the response. It works through legacy `shell:` without trusting ADB process
  exit status. It caps captured output at 8 MiB, preserves output bytes, and
  never includes command/output contents in its own failure messages.
- `session.push_file(local, absolute_remote, permissions, timeout)` is the
  low-level ADB sync upload. Caller must first validate ownership, choose a new
  staging path, and later verify the uploaded SHA-256. This primitive may
  overwrite the exact explicit remote path; it is not a no-overwrite installer.
  Interrupted pushes may leave partial staging files for the caller's recovery
  transaction. No remote paths are chosen implicitly.
- `close()` or dropping the session releases its background I/O. Operations
  have explicit positive deadlines up to 300 seconds. Timing out drops the ADB
  stream; this is not a proof that arbitrary remote side effects were undone.

The caller remains responsible for userdata-only policy, install ownership,
rollback journals and cancellation UI. This crate never automatically installs,
starts or stops a helper, replaces an original program, or changes a driver.

## Verification

```sh
cargo test --locked --manifest-path desktop/usb/Cargo.toml
cargo clippy --locked --manifest-path desktop/usb/Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path desktop/usb/Cargo.toml -- --check
```

The tests exercise selection, fingerprint compatibility, exact explicit local
key reuse, a real pending-future deadline, and actual `/bin/sh` quoting/failure
semantics on Unix. No tests open, claim or write an E1. Device authorization,
shell and sync upload still require parent-led hardware acceptance.

### Explicit read-only hardware probe

Compile without touching a device:

```sh
cargo check --locked --manifest-path desktop/usb/Cargo.toml --example probe
```

After connecting one E1 and authorizing its existing host key, the parent can run:

```sh
cargo run --locked --manifest-path desktop/usb/Cargo.toml --example probe -- /absolute/path/to/existing/adbkey
```

This is an explicit manual probe, never invoked by tests. It prints only the
matching E1 count and generic pass/fail status, not serials or key material. It
uses the supplied existing key, runs `printf E1_USB_OK`, then verifies that
`false; printf MUST_NOT_PASS` is rejected as remote failure. It creates no key,
uploads no file, and changes no device setting. USB authorization or a busy
interface may still require parent-led hardware attention.

## Windows boundary

The pinned rsadb USB backend uses nusb/WinUSB. Whether an E1 automatically binds
to WinUSB on a Windows machine cannot be established from a Mac build. Microsoft
documents automatic loading only for devices exposing the necessary compatible
ID; other devices need an appropriate INF/driver binding. No driver is bundled
or replaced by this crate. Verify the actual E1 interface in Device Manager and
provide an explicit host driver change/recovery procedure before changing it.
Windows compilation, driver binding and hardware I/O are unverified.

References: [WinUSB automatic installation](https://learn.microsoft.com/windows-hardware/drivers/usbcon/automatic-installation-of-winusb),
[WinUSB considerations](https://learn.microsoft.com/windows-hardware/drivers/usbcon/winusb-considerations),
[rsadb 0.1.1 API](https://docs.rs/rsadb/0.1.1/rsadb/).
