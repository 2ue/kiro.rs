#!/usr/bin/env python3
"""Reverse tunnel to the relay host: its 127.0.0.1:REMOTE_PORT forwards back to
this machine's 127.0.0.1:LOCAL_PORT.

Credentials come from the environment so nothing lands in the file:
RELAY_HOST / RELAY_USER / RELAY_PASS (see kiro-rs-main/.local/relay.env).
"""

import os
import select
import socket
import sys
import threading

import paramiko

HOST = os.environ.get("RELAY_HOST", "152.53.243.159")
USER = os.environ.get("RELAY_USER", "root")
PASSWORD = os.environ.get("RELAY_PASS", "")
REMOTE_PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 18991
LOCAL_HOST = "127.0.0.1"
LOCAL_PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 8991


def log(*a):
    print(*a, flush=True)


def handle(chan):
    sock = None
    try:
        sock = socket.create_connection((LOCAL_HOST, LOCAL_PORT), timeout=10)
        while True:
            r, _, _ = select.select([chan, sock], [], [], 60)
            if chan in r:
                data = chan.recv(65536)
                if not data:
                    break
                sock.sendall(data)
            if sock in r:
                data = sock.recv(65536)
                if not data:
                    break
                chan.sendall(data)
    except Exception:
        pass
    finally:
        for s in (chan, sock):
            if s is not None:
                try:
                    s.close()
                except Exception:
                    pass


def main():
    if not PASSWORD:
        sys.exit("missing RELAY_PASS")
    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    client.connect(HOST, port=22, username=USER, password=PASSWORD, timeout=25, banner_timeout=25)
    transport = client.get_transport()
    transport.set_keepalive(20)
    transport.request_port_forward("", REMOTE_PORT)
    log(f"{HOST}:{REMOTE_PORT} -> {LOCAL_HOST}:{LOCAL_PORT}")
    while True:
        chan = transport.accept(1.0)
        if chan is None:
            if not transport.is_active():
                sys.exit(2)
            continue
        threading.Thread(target=handle, args=(chan,), daemon=True).start()


main()
