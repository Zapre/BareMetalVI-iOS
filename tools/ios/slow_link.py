#!/usr/bin/env python3
"""A slow link, for testing the app's transfer code on the PC without a phone.

Relays TCP connections on this PC to a transfer server and lets the server's answers through at
a set rate, all connections together, as a phone's long path does. The app's client (the
`sync_cli` example) is pointed at this relay instead of the server:

    python transfer_server.py --key <test key> --bind 127.0.0.1 --port 8766 --map ... --uploads <dir>
    python slow_link.py --to 127.0.0.1:8766 --port 8767 --rate 0.5 --delay-ms 80
    cargo run -p baremetal-ios --example sync_cli -- <test key> 127.0.0.1:8767 <folder>

  --rate MB/s     what the answers get in all (the requests are not limited)
  --conn-rate MB/s  what each connection's answers get at most (a long path's round trips hold one
                  connection to a trickle while many together go faster)
  --delay-ms N    each request waits this long before it goes on (a round trip's time)
  --stall AT:FOR  from AT seconds after the first connection, for FOR seconds, the connections
                  open by then carry nothing; new ones work (a path that changed under them)
  --dead AT:FOR   in that time nothing passes at all, new connections included (no link)

It listens on 127.0.0.1 only and prints a line every few seconds: connections, the rate the
client got, the total. It reads nothing of what it relays (the bodies are sealed anyway).
"""
import argparse
import socket
import threading
import time


class Bucket:
    """Bytes the answers may send: filled at `rate` a second, holding a tenth of a second's worth."""

    def __init__(self, rate: float):
        self.rate = rate
        self.lock = threading.Lock()
        self.tokens = 0.0
        self.at = time.monotonic()

    def take(self, most: int) -> int:
        """Waits until some bytes may go; returns how many (1 to `most`)."""
        while True:
            with self.lock:
                now = time.monotonic()
                self.tokens = min(max(self.rate / 10, 4096.0), self.tokens + (now - self.at) * self.rate)
                self.at = now
                if self.tokens >= 1:
                    n = min(most, int(self.tokens))
                    self.tokens -= n
                    return n
            time.sleep(0.002)


class Relay:
    def __init__(self, a):
        host, _, port = a.to.rpartition(":")
        self.to = (host, int(port))
        self.bucket = Bucket(a.rate * 1048576) if a.rate > 0 else None
        self.conn_rate = a.conn_rate * 1048576
        self.delay = a.delay_ms / 1000
        self.stall = self.window(a.stall)
        self.dead = self.window(a.dead)
        self.first = None          # when the first connection came
        self.lock = threading.Lock()
        self.open = 0
        self.total = 0

    @staticmethod
    def window(text):
        if not text:
            return None
        at, _, length = text.partition(":")
        return float(at), float(at) + float(length)

    def clock(self) -> float:
        return time.monotonic() - self.first

    def blocked(self, born: float) -> bool:
        """Does a connection made at `born` carry nothing now?"""
        now = self.clock()
        if self.dead and self.dead[0] <= now < self.dead[1]:
            return True
        return bool(self.stall and self.stall[0] <= now < self.stall[1] and born < self.stall[0])

    def serve(self, client: socket.socket):
        with self.lock:
            if self.first is None:
                self.first = time.monotonic()
            self.open += 1
        born = self.clock()
        try:
            while self.blocked(born):
                time.sleep(0.05)
            server = socket.create_connection(self.to, timeout=10)
            server.settimeout(None)
        except OSError:
            client.close()
            with self.lock:
                self.open -= 1
            return
        for s in (client, server):
            s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

        def up():
            try:
                while data := client.recv(65536):
                    if self.delay:
                        time.sleep(self.delay)
                    while self.blocked(born):
                        time.sleep(0.05)
                    server.sendall(data)
            except OSError:
                pass
            for s in (client, server):
                try:
                    s.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

        threading.Thread(target=up, daemon=True).start()
        own = Bucket(self.conn_rate) if self.conn_rate > 0 else None
        try:
            while data := server.recv(16384):
                at = 0
                while at < len(data):
                    while self.blocked(born):
                        time.sleep(0.05)
                    n = own.take(len(data) - at) if own else len(data) - at
                    n = self.bucket.take(n) if self.bucket else n
                    client.sendall(data[at:at + n])
                    at += n
                    with self.lock:
                        self.total += n
        except OSError:
            pass
        for s in (client, server):
            try:
                s.close()
            except OSError:
                pass
        with self.lock:
            self.open -= 1

    def report(self, every: float):
        last = 0
        while True:
            time.sleep(every)
            with self.lock:
                total, n = self.total, self.open
            if self.first is not None and (total != last or n):
                print(f"{self.clock():7.1f} s: {n} connections, {(total - last) / every / 1048576:.2f} MB/s "
                      f"to the client, {total / 1048576:.1f} MB in all", flush=True)
            last = total


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--to", required=True, metavar="HOST:PORT", help="the transfer server")
    ap.add_argument("--port", type=int, required=True, help="the port to listen on (127.0.0.1 only)")
    ap.add_argument("--rate", type=float, default=0.5, metavar="MB/s", help="0: no limit")
    ap.add_argument("--conn-rate", type=float, default=0, metavar="MB/s", help="0: no limit per connection")
    ap.add_argument("--delay-ms", type=float, default=0)
    ap.add_argument("--stall", metavar="AT:FOR")
    ap.add_argument("--dead", metavar="AT:FOR")
    ap.add_argument("--every", type=float, default=5, help="seconds between report lines")
    a = ap.parse_args()
    relay = Relay(a)
    listener = socket.create_server(("127.0.0.1", a.port))
    print(f"relaying 127.0.0.1:{a.port} to {a.to} at {a.rate} MB/s, {a.delay_ms:.0f} ms a request", flush=True)
    threading.Thread(target=relay.report, args=(a.every,), daemon=True).start()
    try:
        while True:
            client, _ = listener.accept()
            threading.Thread(target=relay.serve, args=(client,), daemon=True).start()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
