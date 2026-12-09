#!/usr/bin/env python3
import json,pathlib
root=pathlib.Path(__file__).resolve().parents[1]
for name in ['data','rpc']:
    value=json.loads((root/f'tests/fixtures/{name}/contract.json').read_text())
    assert value['version']==1
    ids=[item['id'] for item in value.get('samples',value.get('cases',[]))]
    assert ids and len(ids)==len(set(ids))
    print(f'{name}: {len(ids)} contract scenarios'+('; Core semantics exercised in P3, language APIs in P4' if name=='data' else '; local RPC suite in P5; Inline/Shared and peer-death contract in P6/P7'))
wire=json.loads((root/'tests/fixtures/data/wire/cases.json').read_text())
import hashlib
for case in wire['cases']:
    assert hashlib.sha256((root/'tests/fixtures/data/wire'/case['file']).read_bytes()).hexdigest()==case['sha256']
print('data wire:',len(wire['cases']),'fixed upstream fixtures verified')

queries=json.loads((root/'tests/fixtures/data/queries.json').read_text())
assert queries['version']==1
encoded=[k.encode('utf-8') for k in queries['keys']]
assert len(encoded)==len(set(encoded)) and all(b'\0' not in k for k in encoded)
for q in queries['queries']:
    if 'error' in q: assert q['error']==23 and q['key'].encode('utf-8') not in encoded
    else: assert encoded.index(q['key'].encode('utf-8'))==q['value']
assert queries['invalid_utf16']
print('data queries:',len(encoded),'keys,',len(queries['queries']),'queries; shared language corpus verified')

builders=json.loads((root/'tests/fixtures/data/builders.json').read_text())
assert builders['version']==1
builder_keys=[k.encode('utf8') for k in builders['keys']]
assert len(builder_keys)==len(set(builder_keys)) and all(b'\0' not in k for k in builder_keys)
assert '\u00e9' in builders['keys'] and 'e\u0301' in builders['keys']
assert 'Aa' in builders['keys'] and 'BB' in builders['keys'] # JVM String hash collision
assert '\ue000' in builders['keys'] and '\U00010000' in builders['keys']
assert {0,1,255,256,257,65535,65536,65537} <= set(builders['payload_lengths'])
assert {0,1,2,3,4,255,256,257} <= set(builders['list_lengths'])
assert all(0 <= n <= 70000 for n in builders['payload_lengths'])
assert all(0 <= n <= 1024 for n in builders['list_lengths'])
assert {-2**63,2**63-1,-129,-128,127,128,-32769,-32768,32767,32768,-2**31-1,-2**31,2**31-1,2**31} <= set(map(int,builders['integers']))
assert all(len(s)==16 and len(bytes.fromhex(s))==8 for s in builders['float_bits'])
assert 0 < builders['record_count'] <= 256
print('data builders: shared growth, ordering, width and snapshot corpus verified')

assert len(builders['random_models'])==64
assert {m[0] for m in builders['random_models']}=={'m','l'}
