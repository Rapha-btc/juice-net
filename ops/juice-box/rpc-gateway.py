"""Public L2 read/submit gateway. No secrets, observer forwarding or admin routes."""
import argparse
from collections import OrderedDict, deque
import http.client
import http.server
import ipaddress
import json
import queue
import re
import select
import socket
import threading
import time
from urllib.parse import parse_qs, unquote, urlsplit

ADDRESS = r'S[PT][0-9A-Z]{20,41}'
CONTRACT = r'[A-Za-z][A-Za-z0-9_-]{0,127}'
PRINCIPAL = ADDRESS + r'(?:\.' + CONTRACT + r')?'
FUNCTION = r'[A-Za-z][A-Za-z0-9_!?+<>=*-]{0,127}'
PATHS = [
    ('GET', re.compile(r'/v2/info'), 'read'),
    ('GET', re.compile(r'/v2/accounts/' + PRINCIPAL), 'read'),
    ('POST', re.compile(r'/v2/transactions'), 'submit'),
    ('POST', re.compile(r'/v2/contracts/call-read/' + ADDRESS + '/' + CONTRACT + '/' + FUNCTION), 'read'),
    ('GET', re.compile(r'/v2/withdrawal/stx/[0-9]+/' + PRINCIPAL + r'/[0-9]+/[0-9]+'), 'read'),
    ('GET', re.compile(r'/v2/withdrawal/(?:ft|nft)/[0-9]+/' + PRINCIPAL + r'/[0-9]+/' + ADDRESS + '/' + CONTRACT + r'/[0-9]+'), 'read'),
    # Juice net per-address index (served by the sequencer on its index port).
    ('GET', re.compile(r'/v2/juice/address/' + PRINCIPAL + r'/txs'), 'read'),
    ('GET', re.compile(r'/v2/juice/address/' + PRINCIPAL + r'/activity'), 'read'),
    ('GET', re.compile(r'/v2/juice/tx/(?:0x)?[a-fA-F0-9]{64}'), 'read'),
    # Server-Sent Events: push this address's new L2 activity (see Streams).
    ('GET', re.compile(r'/v2/juice/address/' + PRINCIPAL + r'/stream'), 'stream'),
]
INDEX_PREFIX = '/v2/juice/'


def route(method, target):
    if len(target) > 2048 or not target.startswith('/') or target.startswith('//'):
        return None
    parsed = urlsplit(target)
    if parsed.scheme or parsed.netloc or parsed.fragment:
        return None
    path = unquote(parsed.path, errors='strict')
    # Reject encoded separators and double encodings; never normalize traversal.
    if '%' in path or '\\' in path or '..' in path or path.count('/') != parsed.path.count('/'):
        return None
    kind = next((kind for verb, pattern, kind in PATHS if method == verb and pattern.fullmatch(path)), None)
    if kind is None:
        return None
    query = parse_qs(parsed.query, keep_blank_values=True, strict_parsing=True)
    allowed = ({'proof', 'tip'} if path.startswith('/v2/accounts/') else {'tip'} if path.startswith('/v2/contracts/call-read/')
               else set() if path.endswith('/stream')
               else {'limit', 'before'} if path.startswith('/v2/juice/address/') else set())
    if set(query) - allowed or any(len(values) != 1 for values in query.values()):
        return None
    if 'proof' in query and query['proof'][0] not in ('0', '1'):
        return None
    if 'tip' in query and not re.fullmatch(r'(?:latest|(?:0x)?[a-fA-F0-9]{64})', query['tip'][0]):
        return None
    if 'limit' in query and not (re.fullmatch(r'[0-9]{1,2}', query['limit'][0]) and 1 <= int(query['limit'][0]) <= 50):
        return None
    # txs: an L2 height; activity: the "time.height.tx_index" cursor it returned.
    before_re = r'[0-9]{1,20}(?:\.[0-9]{1,20}){0,2}' if path.endswith('/activity') else r'[0-9]{1,12}'
    if 'before' in query and not re.fullmatch(before_re, query['before'][0]):
        return None
    return kind


class Limits:
    """Per TCP peer + global token buckets, bounded memory; never trusts XFF."""
    def __init__(self, read_per_minute=120, submit_per_minute=12, clock=time.monotonic):
        self.clock = clock
        self.rates = {'read': read_per_minute / 60, 'submit': submit_per_minute / 60}
        self.bursts = {'read': min(20, read_per_minute), 'submit': min(4, submit_per_minute)}
        self.clients = OrderedDict()
        self.global_buckets = {}
        self.lock = threading.Lock()

    def take(self, peer, kind):
        now = self.clock()
        with self.lock:
            key = (peer, kind)
            tokens, previous = self.clients.pop(key, (self.bursts[kind], now))
            tokens = min(self.bursts[kind], tokens + max(0, now-previous) * self.rates[kind])
            global_tokens, previous = self.global_buckets.get(kind, (self.bursts[kind]*10, now))
            global_tokens = min(self.bursts[kind]*10, global_tokens + max(0, now-previous) * self.rates[kind]*10)
            accepted = tokens >= 1 and global_tokens >= 1
            self.clients[key] = (tokens-int(accepted), now)
            self.global_buckets[kind] = (global_tokens-int(accepted), now)
            while len(self.clients) > 10000:
                self.clients.popitem(last=False)
            return accepted


class Streams:
    """Address streams: ONE shared poll of the index feed fans out to subscribers.

    The sequencer's index port serves GET /v2/juice/feed?after=H (not routed
    publicly): every (address, tx) event above height H. While anyone listens,
    the gateway polls it every `interval` seconds and pushes each event to the
    queues subscribed to that address. No per-connection index queries.
    """
    def __init__(self, upstream, interval=0.25, per_ip=4, total=500):
        self.upstream, self.interval, self.per_ip, self.total = upstream, interval, per_ip, total
        self.lock = threading.Lock()
        self.subs = {}      # principal -> set of queues
        self.by_ip = {}     # peer -> open streams
        self.count = 0
        self.cursor = None  # index height already delivered; None = start at tip
        self.seen = deque(maxlen=5000)  # (txid, address) of re-read heights
        self.seen_set = set()
        self.thread = None

    def subscribe(self, peer, principal):
        with self.lock:
            if self.count >= self.total or self.by_ip.get(peer, 0) >= self.per_ip:
                return None
            q = queue.Queue(maxsize=100)
            self.subs.setdefault(principal, set()).add(q)
            self.by_ip[peer] = self.by_ip.get(peer, 0) + 1
            self.count += 1
            if self.thread is None or not self.thread.is_alive():
                self.thread = threading.Thread(target=self.run, name='juice-feed', daemon=True)
                self.thread.start()
            return q

    def unsubscribe(self, peer, principal, q):
        with self.lock:
            qs = self.subs.get(principal)
            if qs is not None:
                qs.discard(q)
                if not qs:
                    del self.subs[principal]
            left = self.by_ip.get(peer, 1) - 1
            if left > 0:
                self.by_ip[peer] = left
            else:
                self.by_ip.pop(peer, None)
            self.count = max(0, self.count - 1)

    def poll(self):
        """One feed read; returns the events delivered (for tests)."""
        path = '/v2/juice/feed' + ('' if self.cursor is None else f'?after={self.cursor}')
        conn = http.client.HTTPConnection(*self.upstream, timeout=5)
        try:
            conn.request('GET', path)
            response = conn.getresponse()
            body = response.read(4*1024*1024)
            if response.status != 200:
                return 0
            data = json.loads(body)
        except (OSError, http.client.HTTPException, ValueError):
            return 0
        finally:
            conn.close()
        delivered = 0
        with self.lock:
            for e in data.get('events') or []:
                address, txid = e.get('address'), e.get('txid')
                if not isinstance(address, str) or not isinstance(txid, str):
                    continue
                key = (txid, address)
                if key in self.seen_set:
                    continue
                if len(self.seen) == self.seen.maxlen:
                    self.seen_set.discard(self.seen[0])
                self.seen.append(key); self.seen_set.add(key)
                payload = {k: e.get(k) for k in ('txid', 'height', 'kind', 'asset', 'amount')}
                for q in self.subs.get(address, ()):
                    try:
                        q.put_nowait(payload); delivered += 1
                    except queue.Full:
                        pass  # A slow client misses events; its 10 s poll catches up.
            nxt = data.get('next_after')
            if isinstance(nxt, int) and nxt >= 0:
                self.cursor = nxt
        return delivered

    def run(self):
        while True:
            with self.lock:
                if not self.count:
                    # Nobody listening: stop; the next subscriber restarts at the tip.
                    self.cursor = None
                    self.thread = None
                    return
            self.poll()
            time.sleep(self.interval)


class Gateway(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, upstream, limits=None, max_connections=16, index_upstream=None,
                 streams=None, stream_ping=20, stream_lifetime=1800, client_ip_header=''):
        self.upstream = upstream
        # The per-address index listens on its own port next to the L2 RPC.
        self.index_upstream = index_upstream or upstream
        self.limits = limits or Limits()
        self.slots = threading.BoundedSemaphore(max_connections)
        self.streams = streams or Streams(self.index_upstream)
        self.stream_ping, self.stream_lifetime = stream_ping, stream_lifetime
        # Behind the HTTPS proxy every client is one TCP peer. When set (e.g.
        # X-Real-IP, written by nginx), the per-client STREAM cap keys on it.
        # Only enable it when the gateway port is reachable by the proxy alone.
        self.client_ip_header = client_ip_header
        self.local = threading.local()
        super().__init__(address, Handler)

    def release_slot(self):
        """Long-lived streams give their request slot back (capped by Streams instead)."""
        if not getattr(self.local, 'released', True):
            self.local.released = True
            self.slots.release()

    def process_request(self, request, client_address):
        request.settimeout(10)
        if not self.slots.acquire(blocking=False):
            try:
                request.settimeout(1)
                request.sendall(b'HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
            except OSError:
                pass
            finally:
                self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except Exception:
            self.slots.release()
            raise

    def process_request_thread(self, request, client_address):
        self.local.released = False
        try:
            super().process_request_thread(request, client_address)
        finally:
            if not self.local.released:
                self.local.released = True
                self.slots.release()

    def handle_error(self, request, client_address):
        pass  # No body, transaction, address or credential logging.


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def reply(self, status, body, content_type='application/json'):
        self.send_response(status)
        self.send_header('Content-Type', content_type)
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Connection', 'close')
        self.send_header('Cache-Control', 'no-store')
        self.send_header('X-Content-Type-Options', 'nosniff')
        self.send_header('Access-Control-Allow-Origin', '*')
        self.send_header('Access-Control-Allow-Methods', 'GET, POST, OPTIONS')
        self.send_header('Access-Control-Allow-Headers', 'Content-Type')
        if status == 429:
            self.send_header('Retry-After', '60')
        self.end_headers()
        self.close_connection = True
        self.wfile.write(body)

    def fail(self, status, message):
        self.reply(status, json.dumps({'error': message}).encode())

    def send_error(self, code, message=None, explain=None):
        self.fail(code, 'Request rejected')

    def dispatch(self):
        method = self.headers.get('Access-Control-Request-Method', '') if self.command == 'OPTIONS' else self.command
        # BaseHTTPRequestHandler normalizes leading //; inspect the original target.
        parts = self.requestline.split()
        target = parts[1] if len(parts) == 3 else ''
        try:
            kind = route(method, target)
        except (ValueError, UnicodeError):
            kind = None
        if kind is None:
            self.fail(404, 'Endpoint not available'); return
        # Opening a stream costs one read; its events and pings cost nothing.
        if not self.server.limits.take(self.client_address[0], 'read' if kind == 'stream' else kind):
            self.fail(429, 'Rate limit exceeded'); return
        if self.command == 'OPTIONS':
            self.reply(204, b''); return
        if kind == 'stream':
            if self.headers.get('Content-Length') or self.headers.get('Transfer-Encoding'):
                self.fail(400, 'Unexpected body'); return
            self.stream(urlsplit(target).path.split('/')[4]); return
        lengths = self.headers.get_all('Content-Length', [])
        if self.headers.get('Transfer-Encoding') or len(lengths) > 1:
            self.fail(400, 'Invalid body framing'); return
        try:
            length = int(lengths[0]) if lengths else 0
        except ValueError:
            self.fail(400, 'Invalid body length'); return
        maximum = 2*1024*1024 if kind == 'submit' else 64*1024
        if length < 0 or length > maximum:
            self.fail(413, 'Body too large'); return
        if (self.command == 'GET' and length) or (self.command == 'POST' and not length):
            self.fail(400, 'Unexpected body length'); return
        content_type = self.headers.get('Content-Type', '').split(';')[0].lower()
        expected = 'application/octet-stream' if kind == 'submit' else 'application/json'
        if self.command == 'POST' and content_type != expected:
            self.fail(415, 'Unsupported content type'); return
        body = self.rfile.read(length)
        if len(body) != length:
            self.fail(400, 'Incomplete body'); return
        if self.command == 'POST' and kind == 'read':
            try:
                data = json.loads(body)
                if not isinstance(data, dict) or not isinstance(data.get('sender'), str) or not re.fullmatch(PRINCIPAL, data['sender']):
                    raise ValueError('Invalid sender')
                arguments = data.get('arguments')
                if not isinstance(arguments, list) or len(arguments) > 128 or not all(isinstance(arg, str) and re.fullmatch(r'0x(?:[a-fA-F0-9]{2})+', arg) for arg in arguments):
                    raise ValueError('Invalid arguments')
            except (ValueError, KeyError, TypeError):
                self.fail(400, 'Invalid read-only call'); return
        # Fixed upstream + original validated path. No forwarded credentials, XFF,
        # Host override, redirects, cookies or arbitrary request headers.
        upstream = self.server.index_upstream if target.startswith(INDEX_PREFIX) else self.server.upstream
        conn = http.client.HTTPConnection(*upstream, timeout=10)
        try:
            conn.request(self.command, target, body or None, {'Content-Type': expected})
            response = conn.getresponse()
            result = response.read(2*1024*1024+1)
            if len(result) > 2*1024*1024:
                self.fail(502, 'Upstream response too large'); return
            ct = response.getheader('Content-Type', 'application/json').split(';')[0]
            if ct not in ('application/json', 'text/plain', 'application/octet-stream'):
                ct = 'application/json'
            self.reply(response.status, result, ct)
        except (OSError, http.client.HTTPException):
            self.fail(502, 'L2 RPC unavailable')
        finally:
            conn.close()

    def stream_client(self):
        name = self.server.client_ip_header
        value = (self.headers.get(name) or '').strip() if name else ''
        try:
            return str(ipaddress.ip_address(value)) if value else self.client_address[0]
        except ValueError:
            return self.client_address[0]

    def stream(self, principal):
        streams, peer = self.server.streams, self.stream_client()
        q = streams.subscribe(peer, principal)
        if q is None:
            self.fail(429, 'Too many streams'); return
        try:
            self.server.release_slot()
            self.connection.settimeout(30)
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.send_header('Cache-Control', 'no-store')
            self.send_header('Connection', 'close')
            self.send_header('X-Accel-Buffering', 'no')
            self.send_header('X-Content-Type-Options', 'nosniff')
            self.send_header('Access-Control-Allow-Origin', '*')
            self.end_headers()
            self.close_connection = True
            self.wfile.write(b'retry: 3000\n: ok\n\n'); self.wfile.flush()
            now = time.monotonic()
            deadline, next_ping = now + self.server.stream_lifetime, now + self.server.stream_ping
            while time.monotonic() < deadline:
                try:
                    event = q.get(timeout=min(1.0, max(0.01, next_ping - time.monotonic())))
                    self.wfile.write(b'event: tx\ndata: ' + json.dumps(event, separators=(',', ':')).encode() + b'\n\n')
                    self.wfile.flush()
                except queue.Empty:
                    if self.client_gone():
                        break
                    if time.monotonic() >= next_ping:
                        self.wfile.write(b': ping\n\n'); self.wfile.flush()
                        next_ping = time.monotonic() + self.server.stream_ping
        except OSError:
            pass  # Client went away.
        finally:
            streams.unsubscribe(peer, principal, q)

    def client_gone(self):
        """True once the client closed its side (frees the stream within ~1 s)."""
        try:
            readable, _, _ = select.select([self.connection], [], [], 0)
            return bool(readable) and self.connection.recv(1, socket.MSG_PEEK) == b''
        except (OSError, ValueError):
            return True

    do_GET = dispatch
    do_POST = dispatch
    do_OPTIONS = dispatch

    def log_message(self, *_):
        pass


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--listen-addr', default='127.0.0.1')
    parser.add_argument('--listen-port', type=int, default=30445)
    parser.add_argument('--target-host', default='127.0.0.1')
    parser.add_argument('--target-port', type=int, default=30443)
    parser.add_argument('--index-port', type=int, default=30446)
    parser.add_argument('--read-per-minute', type=int, default=120)
    parser.add_argument('--submit-per-minute', type=int, default=12)
    parser.add_argument('--client-ip-header', default='', help='e.g. X-Real-IP; only behind a proxy that sets it')
    args = parser.parse_args()
    if min(args.read_per_minute, args.submit_per_minute) <= 0:
        parser.error('Rate limits must be positive')
    Gateway((args.listen_addr, args.listen_port), (args.target_host, args.target_port),
            Limits(args.read_per_minute, args.submit_per_minute),
            index_upstream=(args.target_host, args.index_port),
            client_ip_header=args.client_ip_header).serve_forever()
