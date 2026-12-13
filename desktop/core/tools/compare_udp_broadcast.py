#!/usr/bin/env python3
"""Manual local echo comparison. Never reads E1 config or contacts E1 ports."""
import argparse
import ipaddress
from pathlib import Path
import socket
import subprocess
import threading

MESSAGE = b"e1-local-udp-probe"

def echo_comparison(local, broadcast, command=None):
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("0.0.0.0", 0))
    server.settimeout(2)
    port = server.getsockname()[1]
    observed = {"request_received": False, "reply_sent": False}
    def echo():
        try:
            data, source = server.recvfrom(128)
            if data == MESSAGE and source[0] == local:
                observed["request_received"] = True
                observed["reply_sent"] = server.sendto(data, source) == len(data)
        except OSError:
            pass
    responder = threading.Thread(target=echo)
    responder.start()
    try:
        if command is not None:
            result = subprocess.run([str(command), local, broadcast, str(port)],
                                    capture_output=True, text=True, timeout=5)
            received = result.returncode == 0
            detail = (result.stdout + result.stderr).strip()
        else:
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client:
                client.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
                client.bind((local, 0))
                client.settimeout(1)
                client.sendto(MESSAGE, (broadcast, port))
                try:
                    received = client.recv(128) == MESSAGE
                except TimeoutError:
                    received = False
            detail = "Python UDP echo " + ("received" if received else "timed out")
    finally:
        responder.join()
        server.close()
    return {**observed, "reply_received": received, "detail": detail}

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("local_ipv4")
    parser.add_argument("broadcast_ipv4")
    parser.add_argument("rust_probe", type=Path)
    args = parser.parse_args()
    for value in (args.local_ipv4, args.broadcast_ipv4):
        address = ipaddress.IPv4Address(value)
        if not address.is_private or address.is_loopback or address.is_link_local:
            parser.error("provide the actual private LAN IPv4 and directed broadcast")
    if not args.rust_probe.is_file():
        parser.error("build the Rust udp_broadcast_probe example first")
    probe = args.rust_probe.resolve()
    print("Rust:", echo_comparison(args.local_ipv4, args.broadcast_ipv4, probe))
    print("Python:", echo_comparison(args.local_ipv4, args.broadcast_ipv4))

if __name__ == "__main__":
    main()
