# Unresolved macOS broadcast response gate

2026-10-26: the shared Rust discovery implementation has **not** passed the
current Mac's real broadcast acceptance. Unit fixtures alone do not establish
working discovery. Direct authenticated TCP PING/LIST succeeds, but Rust signed
UDP discovery returns no candidates on the current host.

Read-only diagnostics established:

- Native interface addresses and directed broadcasts exactly match Python's
  working adapter. Both active NICs are included.
- Both Rust broadcast sends succeed. A local Python responder confirms receiving
  each request and sending the reply. Rust receives no datagrams, rather than
  rejecting their signatures.
- A 1.5-second window still fails; instrumentation confirms approximately the
  full 1.5 seconds remains after opening/sending on both NICs.
- Minimal Rust UDP unicast echo succeeds on loopback and the local private IP.
- Minimal Rust UDP broadcast followed by a local unicast echo times out; the
  corresponding Python broadcast/echo succeeds.
- Changing Rust to a wildcard bind, setting SO_BROADCAST before bind using
  socket2, and explicit IPPROTO_UDP does not resolve this behavior. Python works
  with SO_BROADCAST set before or after bind.
- The parent independently confirmed the traditional macOS application firewall
  is disabled. No system privacy settings were changed. There is no conclusive
  evidence yet identifying local-network privacy, NECP, or another system filter
  as the cause.

Temporary instrumentation and the exploratory socket2 dependency were removed.
The existing TCP implementation and discovery authentication were not changed.
No scan fallback or permission workaround has been added. Further work needs a
specific platform log/capture hypothesis; do not repeatedly change socket flags
without evidence.

## Minimal local reproduction

This tool uses a fixed diagnostic string and an ephemeral local echo port. It
never reads a pairing token, opens E1 protocol ports, changes configuration, or
captures unrelated traffic. Supply the host's current private IPv4 and directed
broadcast explicitly; do not put personal addresses in this document.

```sh
cargo build --manifest-path desktop/core/Cargo.toml --offline --example udp_broadcast_probe
python3 desktop/core/tools/compare_udp_broadcast.py <local-ipv4> <broadcast-ipv4> desktop/core/target/debug/examples/udp_broadcast_probe
```

On the affected Mac the observed result is request_received=true and
reply_sent=true for both languages, reply_received=false for Rust, and
reply_received=true for Python. On another host, both may succeed; report the
actual result rather than treating this as a universal Rust limitation.

Windows enumeration and broadcast remain separately unverified. This gate must
be resolved before claiming the native desktop client reliably discovers E1.

## 2026-10-27 D1/D2 current-host read-only checkpoint

The current execution context was rechecked rather than assuming the earlier
host result still applied. Both eligible private IPv4/broadcast pairs remained
present. All network attempts below used the same outside-sandbox environment;
no network permission, interface setting, socket flag or E1 configuration changed.
Personal interface addresses and temporary port values are retained only in the
private diagnostic evidence, not this document.

One run of the existing `compare_udp_broadcast.py` used the current Wi-Fi IPv4
and directed broadcast with its fixed `e1-local-udp-probe` diagnostic message.
The local responder received the Rust request and sent its unicast reply, but
Rust timed out without receiving it. The Python control received its request
and reply successfully. One existing native v2 `probe --discover` run reported
`Eligible IPv4 interfaces: 2` and `Signed UDP candidates: 0`; it failed before
TCP identity/PING/LIST. The pairing token was read only in memory and was not
printed. No E1 file/audio operation or subnet scan occurred.

The narrowly scoped OS-log read covered only 03:42:12–03:42:19 +08 and entries
naming the two diagnostic executables. It showed Gatekeeper/XProtect execution
checks and kernel `exec, allowed` results. No matching network-policy denial
was observed. Execution approval does not establish network approval, and this
limited log result neither identifies nor rules out NECP, local-network privacy
or another filter as the cause.

D2 then attempted a self-echo header capture with an echo socket bound **before**
starting tcpdump. The filter was limited to that random UDP port, IPv4, the
current local source and local/broadcast destinations. Apple's documented
`pktap,all` would cover loopback and Wi-Fi paths; text output used numeric
addresses, quiet header summaries and interface/process/direction metadata,
with an eight-packet cap and bounded short execution (under five seconds).
No capture file or payload printing options were enabled. The echo sender was
held until tcpdump reported ready.

- The ordinary outside-sandbox attempt failed before ready with
  `tcpdump: ioctl(SIOCIFCREATE): Operation not permitted`.
- One separately authorized, noninteractive `sudo -n` attempt with the same
  bounded filter shape failed before ready with
  `sudo: a password is required`. It was not retried; no `sudo -v`, password
  interaction or permission change followed.

Both capture attempts had `captureReady=false` and `diagnosticSent=false`:
zero packets were captured and no echo was sent in D2. Consequently no packet
arrival, loopback/Wi-Fi return-path or kernel-to-socket delivery conclusion can
be drawn. Capture permission failure does **not** prove the discovery failure
is caused by network permissions. The D1 Rust/Python discrepancy remains
unresolved.

Private bounded evidence directories: `/private/tmp/e1-d1-discovery-poflu5sf`
(results, two operation logs and scoped OS log),
`/private/tmp/e1-d2-headers-h3ieyhgp` (ordinary capture startup failure), and
`/private/tmp/e1-d2-headers-_zn5lio3` (single noninteractive sudo failure).
These contain diagnostic metadata only; they are not release assets.

This diagnostic line is stopped. Any next packet-path investigation requires
user cooperation or an explicitly authorized diagnostic environment with capture
access. Do not infer a need to change socket flags or privacy settings from
these results. No product tests, CI reruns, source changes or remote writes were
performed in D1/D2; this checkpoint only updates the diagnostic record.

## Apple execution-context reference and unexecuted D3 comparison

[Apple TN3179: Understanding local network privacy](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)
explains that macOS attributes a helper's local-network activity to responsible
code, such as its parent app. It also documents automatic allowance for
command-line tools launched from Terminal or SSH and their child processes.
This makes execution-context attribution a concrete hypothesis worth separating
from socket behavior; it does not establish the cause of this Mac's Rust/Python
discrepancy.

A D3 proposal would have compared the same existing fixed-message local echo
from a new Terminal context, without E1 credentials, real E1 ports, capture,
sudo or permission changes. The parent's Computer Use request to select
`com.apple.Terminal` was rejected by the tool with:

> Computer Use is not allowed to use the app 'com.apple.Terminal' for safety reasons.

No Terminal comparison was executed. No D3 harness was created by this worker
before the stop instruction, and no alternative app, `open`, AppleScript or
other launch path was attempted. This is an automation-tool boundary, not a
local-network diagnosis. It neither enables E1 Local's permission nor supports
a production permission workaround. A future Terminal control requires direct
user cooperation or another explicitly authorized diagnostic environment.
