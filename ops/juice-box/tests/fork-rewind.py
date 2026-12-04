"""End-to-end L1 fork test on the REAL subnet-node binary (no Docker, no L1).

A mock L1 feed posts authenticated /new_block events to the node's observer:
a deposit-stx is credited on L2, then a longer competing L1 branch orphans the
block that carried it. With JUICE_REORG_REWIND=1 the node must rewind L2 (the
deposit's STX disappear, a rewind is journaled, slots keep coming). With it
off the node must halt durably instead of keeping the orphaned credit.
Also checks skip-empty-blocks: idle L2 height grows only on the heartbeat.

usage: python3 fork-rewind.py <path/to/subnet-node> [--keep]
"""
import json, os, secrets, signal, sqlite3, subprocess, sys, tempfile, time, urllib.error, urllib.request

BIN = os.path.abspath(sys.argv[1])
KEEP = '--keep' in sys.argv
BRIDGE = 'ST1PQHQKV0RJXZFY1DGX8MNSNYVE3VGZJSRTPGZGM.juice-net-bridge-v2'
USER = 'ST2CY5V39NHDPWSXMW9QDT3HC3GD6Q6XX4CFRK9AG'  # deposit recipient (no key needed)
RPC = 'http://127.0.0.1:30443'
OBS = 'http://127.0.0.1:50303'
START = 100
results = []

def check(name, ok, detail=''):
    results.append((name, bool(ok), detail))
    print(('PASS ' if ok else 'FAIL ') + name + (f'  ({detail})' if detail else ''), flush=True)

def clarity_tuple(fields):
    """Serialize a Clarity tuple (string-ascii / uint / standard principal)."""
    from_b58 = c32_decode
    out = bytes([0x0c]) + len(fields).to_bytes(4, 'big')
    for k, (kind, v) in sorted(fields.items()):
        out += bytes([len(k)]) + k.encode()
        if kind == 'ascii':
            out += bytes([0x0d]) + len(v).to_bytes(4, 'big') + v.encode()
        elif kind == 'uint':
            out += bytes([0x01]) + v.to_bytes(16, 'big')
        elif kind == 'principal':
            ver, h160 = from_b58(v)
            out += bytes([0x05, ver]) + h160
    return '0x' + out.hex()

C32 = '0123456789ABCDEFGHJKMNPQRSTVWXYZ'
def c32_decode(addr):
    """Stacks c32check address -> (version, hash160). Checksum not verified."""
    s = addr[1:]
    ver = C32.index(s[0])
    n = 0
    for ch in s[1:]:
        n = n * 32 + C32.index(ch)
    raw = n.to_bytes(24, 'big')  # 20-byte hash + 4-byte checksum
    return ver, raw[:20]

def h(tag, height):
    return '0x' + (bytes([tag]) * 24 + height.to_bytes(8, 'big')).hex()

def block(height, tag, parent_tag, events=()):
    return {'block_height': height, 'block_time': 1_700_000_000 + height, 'burn_block_time': 1_700_000_000 + height,
            'index_block_hash': h(tag, height), 'parent_index_block_hash': h(parent_tag, height - 1),
            'events': list(events)}

def deposit_event(amount, to=USER):
    return {'txid': '0x' + secrets.token_hex(32), 'event_index': 0, 'committed': True, 'type': 'contract_event',
            'contract_event': {'contract_identifier': BRIDGE, 'topic': 'print',
                               'raw_value': clarity_tuple({'event': ('ascii', 'deposit-stx'), 'amount': ('uint', amount),
                                                           'sender': ('principal', to)})}}

def post(token, body):
    r = urllib.request.Request(OBS + '/new_block', data=json.dumps(body).encode(), method='POST',
                               headers={'content-type': 'application/json', 'authorization': 'Bearer ' + token})
    for attempt in range(3):
        try:
            return urllib.request.urlopen(r, timeout=10).status
        except urllib.error.HTTPError as e:
            return e.code  # 409 = observer refused (e.g. sequencer halted)
        except (urllib.error.URLError, ConnectionError, OSError):
            time.sleep(1)  # busy node dropped the socket: retry (the feed is idempotent)
    return 0

def get(path):
    for attempt in range(3):
        try:
            return json.loads(urllib.request.urlopen(RPC + path, timeout=5).read())
        except urllib.error.HTTPError:
            raise
        except (urllib.error.URLError, ConnectionError, OSError):
            if attempt == 2:
                raise
            time.sleep(1)

def balance(who=USER):
    return int(get(f'/v2/accounts/{who}?proof=0')['balance'], 16)

def node_helper(*args):
    js = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'sign-transfer.cjs')
    return subprocess.check_output(['node', js, *args], text=True).strip()

def l2_height():
    return get('/v2/info')['stacks_tip_height']

def wait(pred, secs, step=0.5):
    end = time.time() + secs
    while time.time() < end:
        try:
            if pred():
                return True
        except Exception:
            pass
        time.sleep(step)
    return False

def run(rewind):
    d = tempfile.mkdtemp(prefix='juice-fork-')
    tok = secrets.token_hex(16)
    open(f'{d}/observer-token', 'w').write(tok)
    seed = secrets.token_hex(32)
    mining_key = secrets.token_hex(32) + '01'  # L2 miner: signs blocks and every coinbase
    open(f'{d}/node.toml', 'w').write(f'''[node]
working_dir = "{d}/data"
rpc_bind = "127.0.0.1:30443"
p2p_bind = "127.0.0.1:30444"
data_url = "http://127.0.0.1:30443"
p2p_address = "127.0.0.1:30444"
seed = "{seed}"
local_peer_seed = "{seed}"
mining_key = "{mining_key}"
miner = true
mine_microblocks = false
wait_time_for_microblocks = 0
wait_before_first_anchored_block = 0
[burnchain]
chain = "mockstack"
mode = "subnet"
peer_host = "127.0.0.1"
rpc_port = 20443
first_burn_header_height = 1
contract_identifier = "{BRIDGE}"
observer_port = 50303
[miner]
first_attempt_time_ms = 100
subsequent_attempt_time_ms = 100
''')
    env = dict(os.environ, JUICE_LOCAL_SEQUENCER='1', JUICE_SLOT_MS='500', JUICE_L1_CONFIRMATIONS='1',
               JUICE_L1_START_HEIGHT=str(START), JUICE_L1_START_HASH=h(0xA0, START),
               JUICE_OBSERVER_TOKEN_FILE=f'{d}/observer-token', JUICE_EMPTY_BLOCK_SECS='5',
               JUICE_REORG_REWIND='1' if rewind else '0', STACKS_LOG_DEBUG='0')
    env.pop('JUICE_L1_KEY_FILE', None)
    log = open(f'{d}/node.log', 'w')
    p = subprocess.Popen([BIN, 'start', '--config', f'{d}/node.toml'], env=env, stdout=log, stderr=log,
                         start_new_session=True)
    tag = 'rewind ON' if rewind else 'rewind OFF'
    try:
        check(f'[{tag}] node up', wait(lambda: l2_height() >= 1, 120), d)
        # L1 main branch: checkpoint 100, deposit at 101, 102 releases 101 (1 confirmation).
        post(tok, block(START, 0xA0, 0x9F))
        post(tok, block(START + 1, 0xA0, 0xA0, [deposit_event(5_000_000)]))
        post(tok, block(START + 2, 0xA0, 0xA0))
        check(f'[{tag}] deposit credited on L2', wait(lambda: balance() == 5_000_000, 60), f'balance={balance()}')
        # Activity latency with skip-empty on: an L2 transfer lands within ~2 slots.
        time.sleep(7)  # idle past one heartbeat so the loop is in skip mode
        key = secrets.token_hex(32) + '01'
        signer = node_helper('address', key)
        miner = node_helper('address', mining_key)
        post(tok, block(START + 3, 0xA0, 0xA0, [deposit_event(2_000_000, signer), deposit_event(2_000_000, miner)]))
        post(tok, block(START + 4, 0xA0, 0xA0))
        check(f'[{tag}] sender funded', wait(lambda: balance(signer) == 2_000_000, 60))
        time.sleep(7)
        raw = node_helper('transfer', key, USER, '1000', '0')
        r = urllib.request.Request(RPC + '/v2/transactions', data=bytes.fromhex(raw), method='POST',
                                   headers={'content-type': 'application/octet-stream'})
        t0 = time.time(); urllib.request.urlopen(r, timeout=10).read()
        landed = wait(lambda: balance() == 5_001_000, 30, 0.1)
        check(f'[{tag}] idle -> tx lands promptly', landed and time.time() - t0 < 5, f'{time.time() - t0:.1f} s')
        # The miner's own txs (token deploys, fee sweep): every block opens with
        # its coinbase and the next block is already staged, so nonce N+1 is
        # taken by the coinbase after it; the free nonce is N+2.
        recip = node_helper('address', secrets.token_hex(32) + '01')
        def miner_send(amount, offset):
            n = get(f'/v2/accounts/{miner}?proof=0')['nonce']
            raw = node_helper('transfer', mining_key, recip, str(amount), str(n + offset))
            r = urllib.request.Request(RPC + '/v2/transactions', data=bytes.fromhex(raw), method='POST',
                                       headers={'content-type': 'application/octet-stream'})
            urllib.request.urlopen(r, timeout=10).read()
        time.sleep(7)
        miner_send(111, 1)
        check(f'[{tag}] miner tx at nonce+1 is taken by a coinbase (root cause)',
              not wait(lambda: balance(recip) > 0, 8, 0.2), f'recip={balance(recip)}')
        time.sleep(7)
        t0 = time.time(); miner_send(222, 2)
        landed = wait(lambda: balance(recip) == 222, 30, 0.1)
        check(f'[{tag}] miner tx at nonce+2 lands promptly', landed and time.time() - t0 < 5,
              f'{time.time() - t0:.1f} s recip={balance(recip)}')
        # skip-empty: idle 12 s with a 5 s heartbeat -> ~2-3 blocks, not ~24
        time.sleep(3)
        h0 = l2_height(); time.sleep(12); grown = l2_height() - h0
        check(f'[{tag}] idle L2 skips empty blocks', grown <= 4, f'{grown} blocks in 12 s idle (500 ms slots would be ~24)')
        # Competing L1 branch from 100 (no deposit), longer than the main one.
        codes = [post(tok, block(START + k, 0xB0, 0xA0 if k == 1 else 0xB0)) for k in range(1, 6)]
        db = f'{d}/data/juice-sequencer.sqlite'
        q = lambda sql: sqlite3.connect(f'file:{db}?mode=ro', uri=True).execute(sql).fetchall()
        if rewind:
            # Both orphaned deposits vanish; the transfer that spent one fails on re-mine.
            check(f'[{tag}] orphaned deposits reversed on L2', wait(lambda: balance() == 0 and balance(signer) == 0, 90),
                  f'user={balance()} sender={balance(signer)}')
            check(f'[{tag}] rewind journaled', wait(lambda: len(q('SELECT id FROM rewinds')) == 1, 10),
                  str(q('SELECT body FROM rewinds')))
            check(f'[{tag}] deposit rows gone', q('SELECT COUNT(*) FROM deposits')[0][0] == 0)
            h1 = l2_height()
            check(f'[{tag}] L2 keeps producing after rewind', wait(lambda: l2_height() > h1, 30), f'{h1}->{l2_height()}')
            # Same deposit re-emitted on the new branch is credited once.
            post(tok, block(START + 6, 0xB0, 0xB0, [deposit_event(7_000_000)]))
            post(tok, block(START + 7, 0xB0, 0xB0))
            check(f'[{tag}] new-branch deposit credited', wait(lambda: balance() == 7_000_000, 60), f'balance={balance()}')
        else:
            halted = wait(lambda: 'operator recovery required' in open(f'{d}/node.log').read()
                          or len(q("SELECT k FROM meta WHERE k='halted'")) > 0, 60)
            check(f'[{tag}] node halts instead of keeping orphaned credit', halted, f'observer replies {codes}')
            h1 = l2_height(); time.sleep(8)
            check(f'[{tag}] no L2 blocks after halt', l2_height() == h1, f'{h1}->{l2_height()}')
            check(f'[{tag}] no rewind journaled', len(q('SELECT id FROM rewinds')) == 0)
    finally:
        os.killpg(p.pid, signal.SIGTERM)
        try:
            p.wait(30)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
        if not KEEP and all(r[1] for r in results):
            subprocess.run(['rm', '-rf', d])

run(True)
run(False)
fails = [r for r in results if not r[1]]
print(f'\n{len(results) - len(fails)}/{len(results)} passed')
sys.exit(1 if fails else 0)
