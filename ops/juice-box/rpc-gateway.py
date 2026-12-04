"""Public L2 read/submit gateway. No secrets, observer forwarding or admin routes."""
import argparse
from collections import OrderedDict
import http.client
import http.server
import json
import re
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


class Gateway(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, upstream, limits=None, max_connections=16, index_upstream=None):
        self.upstream = upstream
        # The per-address index listens on its own port next to the L2 RPC.
        self.index_upstream = index_upstream or upstream
        self.limits = limits or Limits()
        self.slots = threading.BoundedSemaphore(max_connections)
        super().__init__(address, Handler)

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
        try:
            super().process_request_thread(request, client_address)
        finally:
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
        if not self.server.limits.take(self.client_address[0], kind):
            self.fail(429, 'Rate limit exceeded'); return
        if self.command == 'OPTIONS':
            self.reply(204, b''); return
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
    args = parser.parse_args()
    if min(args.read_per_minute, args.submit_per_minute) <= 0:
        parser.error('Rate limits must be positive')
    Gateway((args.listen_addr, args.listen_port), (args.target_host, args.target_port),
            Limits(args.read_per_minute, args.submit_per_minute),
            index_upstream=(args.target_host, args.index_port)).serve_forever()
