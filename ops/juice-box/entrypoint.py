"""Render secret-bearing config in tmpfs; never print it or pass keys in argv."""
import os, pathlib, re

def secret(name):
    value = pathlib.Path(os.environ[name]).read_text().strip()
    if not re.fullmatch(r'[0-9a-fA-F]{64}(01)?', value):
        raise ValueError('Invalid mounted key/seed format')
    return value

def render():
    data = pathlib.Path(os.environ['JUICE_DATA_DIR']).resolve()
    data.mkdir(parents=True, exist_ok=True)
    bridge = os.environ['JUICE_BRIDGE']
    if not re.fullmatch(r'SP[0-9A-Z]+\.[a-zA-Z][a-zA-Z0-9_-]*', bridge):
        raise ValueError('Expected a mainnet bridge contract principal')
    # JSON strings are valid TOML basic strings; escape path, never interpolate untrusted TOML.
    import json
    q = json.dumps
    return f'''[node]
working_dir = {q(str(data))}
rpc_bind = "127.0.0.1:30443"
p2p_bind = "127.0.0.1:30444"
data_url = "http://127.0.0.1:30443"
p2p_address = "127.0.0.1:30444"
seed = {q(secret('JUICE_NODE_SEED_FILE'))}
local_peer_seed = {q(secret('JUICE_NODE_SEED_FILE'))}
mining_key = {q(secret('JUICE_NODE_KEY_FILE'))}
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
contract_identifier = {q(bridge)}
observer_port = 50303
[miner]
first_attempt_time_ms = 100
subsequent_attempt_time_ms = 100
'''
if __name__ == '__main__':
    os.umask(0o077)
    p = pathlib.Path('/run/juice/node.toml')
    p.write_text(render())
    os.execvp('subnet-node', ['subnet-node', 'start', '--config', str(p)])
