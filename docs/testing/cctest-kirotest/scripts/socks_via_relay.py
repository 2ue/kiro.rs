#!/usr/bin/env python3
"""Local SOCKS5 proxy whose egress is the relay host (152.53.243.159).

Every CONNECT is tunnelled through the SSH connection with `direct-tcpip`, so the
upstream sees the relay host's address instead of this machine's. Credentials come
from the environment (RELAY_HOST / RELAY_USER / RELAY_PASS).
"""

import os
import socket
import struct
import sys
import threading

import paramiko

LISTEN_HOST = "127.0.0.1"
LISTEN_PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 45011


def handshake(client):
    version, count = client.recv(2)
    if version != 5:
        return None
    client.recv(count)
    client.sendall(b"\x05\x00")
    header = client.recv(4)
    if len(header) < 4 or header[0] != 5 or header[1] != 1:
        return None
    atyp = header[3]
    if atyp == 1:
        host = socket.inet_ntoa(client.recv(4))
    elif atyp == 3:
        length = client.recv(1)[0]
        host = client.recv(length).decode("idna")
    elif atyp == 4:
        host = socket.inet_ntop(socket.AF_INET6, client.recv(16))
    else:
        return None
    port = struct.unpack("!H", client.recv(2))[0]
    return host, port


def pipe(source, sink):
    try:
        while True:
            chunk = source.recv(65536)
            if not chunk:
                break
            sink.sendall(chunk)
    except Exception:
        pass
    finally:
        try:
            sink.shutdown(socket.SHUT_WR)
        except Exception:
            pass


class Proxy:
    def __init__(self):
        self.transport = None
        self.lock = threading.Lock()

    def connect(self):
        client = paramiko.SSHClient()
        client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
        client.connect(
            os.environ["RELAY_HOST"],
            username=os.environ["RELAY_USER"],
            password=os.environ["RELAY_PASS"],
            timeout=20,
        )
        self.client = client
        self.transport = client.get_transport()
        self.transport.set_keepalive(30)
        print(f"socks5 {LISTEN_HOST}:{LISTEN_PORT} -> {os.environ['RELAY_HOST']}", flush=True)

    def channel(self, host, port):
        with self.lock:
            if self.transport is None or not self.transport.is_active():
                self.connect()
            return self.transport.open_channel(
                "direct-tcpip", (host, port), (LISTEN_HOST, LISTEN_PORT), timeout=20
            )

    def serve(self):
        self.connect()
        server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind((LISTEN_HOST, LISTEN_PORT))
        server.listen(128)
        while True:
            client, _ = server.accept()
            threading.Thread(target=self.handle, args=(client,), daemon=True).start()

    def handle(self, client):
        try:
            target = handshake(client)
            if not target:
                client.close()
                return
            host, port = target
            channel = self.channel(host, port)
            client.sendall(b"\x05\x00\x00\x01" + socket.inet_aton("0.0.0.0") + struct.pack("!H", 0))
            threading.Thread(target=pipe, args=(client, channel), daemon=True).start()
            pipe(channel, client)
        except Exception as err:
            sys.stderr.write(f"socks5 error: {err}\n")
            try:
                client.sendall(b"\x05\x01\x00\x01" + b"\x00" * 6)
            except Exception:
                pass
        finally:
            try:
                client.close()
            except Exception:
                pass


if __name__ == "__main__":
    Proxy().serve()
