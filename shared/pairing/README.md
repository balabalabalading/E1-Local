# E1 in-memory pairing material

`e1-pairing` issues one independent per-device trust anchor and a **distinct**
server leaf/key using rcgen 0.13.2 with ring/ECDSA P-256. It performs no filesystem,
configuration, device, or network operations. TLS communication remains in
`e1-tls`; client authorization and installation transactions remain with callers.

## Issuance API and policy

```rust,ignore
let material = e1_pairing::issue(&device_fingerprint, std::time::SystemTime::now())?;
// Public: material.ca_der, leaf_der, server_name, not_before_unix, not_after_unix.
// Secret, explicitly borrowed: material.server_pkcs8().
```

The fingerprint must be exactly 64 lowercase hexadecimal characters. The SAN and
returned validation name are exactly `e1-<first32hex>.local` (128 fingerprint
bits). This is a stable TLS identity, not a requirement to resolve via mDNS.
Calling `issue` again for the same fingerprint keeps the name but generates a
new CA and new server key. Idempotent installers **must reuse existing pairing
material**, not call issue on every launch/retry.

The caller supplies its host clock as `SystemTime`. The issuer floors it to Unix
seconds and requires an inclusive range of 2020-01-01 UTC (`1577836800`) through
2100-01-01 UTC (`4102444800`). There is no E1 RTC, epoch-zero, or hardcoded-current
clock fallback. Both CA and leaf have:

- `notBefore = supplied whole-second time - 300 seconds` (five-minute skew).
- `notAfter = supplied whole-second time + 3650 days` (fixed seconds,
  10 × 365 days; not calendar-year arithmetic).

Returned Unix metadata describes these exact certificate boundaries. The leaf
is explicitly not a CA, has digital-signature key usage and serverAuth EKU. The
CA has path length zero and certificate-signing key usage. The CA certificate
cannot be substituted as the server leaf using the independently generated
server key.

The CA private key is a local rcgen object used only for this issuance and then
dropped. This crate never calls private-key serialization on it, returns it, or
persists it. rcgen/ring may internally represent keys in memory; no blanket
memory-erasure guarantee is made for their allocations. The returned server
PKCS#8 Vec is wrapped in Zeroizing and cleared when that field drops. Copies a
caller deliberately makes are the caller's responsibility.

`PairingMaterial` has no Debug, Serialize, or Clone implementation. Public fields
can be copied/moved into public host metadata; the server key is available only
through the explicit borrowed getter. The package writes no certificates or
keys to disk. A separate authorized installer owns private staging permissions,
upload recovery, final host configuration, and explicit re-pair/revocation.

Because the CA signing key is discarded, expiry is resolved by an explicit USB
re-pairing that creates new material; there is no hidden renewal key, automatic
identity rotation, or certificate-validation bypass. This crate does not generate
or rotate the separate application-authentication secret.

## Shared public-field schema

```rust,ignore
let ca_base64 = e1_pairing::encode_ca(&material.ca_der);
let ca_der = e1_pairing::validate_peer(&fingerprint, &ca_base64, &material.server_name)?;
```

`encode_ca` returns standard padded base64. `validate_peer` checks:

1. Canonical lowercase fingerprint and the exact derived server name, including
   case and absence of a trailing dot.
2. Canonical standard base64 (decode then identical re-encode), with no whitespace,
   URL-safe alphabet, missing/extra padding, or noncanonical unused bits.
3. Decoded CA length at most 16 KiB, with an encoded-length guard before decoding.
4. `e1_tls::ClientTrust::new` can parse the supplied certificate as the only root;
   no system trust roots or network connection are involved.

Consumers remain responsible for protocol-version/mixed-schema/null-field rules
and for trusting the USB transaction that supplied public material. Schema
validation does not authenticate a remote server or tie arbitrary certificate
contents cryptographically to a claimed fingerprint; a verified TLS connection
still checks the issued leaf against this CA/name, followed by application auth.

## Validation

```sh
cargo test --locked --manifest-path shared/pairing/Cargo.toml
cargo clippy --locked --manifest-path shared/pairing/Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path shared/pairing/Cargo.toml -- --check
```

Five focused tests cover actual `e1-tls` interoperability, independent CA/server
keys across explicit issuances, wrong pairing/name rejection, invalid fingerprint
and clock inputs, and public-field schema. Validity boundaries are exercised
through the **standard WebPKI verifier** at notBefore − 1 / notBefore / notAfter /
notAfter + 1 seconds, using only a test clock provider rather than a custom
certificate verifier. Test keys exist only in memory. No device was contacted or
credentials installed. Windows/ARM issuance execution is not established here;
platform C-toolchain requirements inherit from ring/e1-tls.
