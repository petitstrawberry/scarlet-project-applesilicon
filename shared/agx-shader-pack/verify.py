#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
import hashlib,json,pathlib,sys
p=pathlib.Path(sys.argv[1]);m=json.loads((p/'metadata.json').read_text());o=json.loads((p/'oracle.json').read_text())
assert m['schema']==o['schema']==1
assert m['mesa_rev']==o['mesa_rev']=='335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb'
assert [x['name'] for x in m['programs']]==['bg_clear','bg_load','eot_store']
for s in m['programs']:
 b=(p/(s['name']+'.bin')).read_bytes();assert len(b)==s['binary_size']>0
 assert s['main_offset']+s['main_size']<=len(b)
 assert not s['scratch_size'] and not s['preamble_scratch_size'] and not s['rodata_size_16']
 assert s['shader_alignment']==128 and s['gprs']>0
 if s['has_preamble']:assert s['preamble_offset']<len(b)
 d=(p/(s['name']+'.disasm')).read_text();assert d.strip() and 'XXX error' not in d
image=o['image'];assert(image['width'],image['height'],image['stride'])==(67,35,384)
assert len(bytes.fromhex(image['pbe']))==len(bytes.fromhex(image['texture']))==24
assert len(bytes.fromhex(image['sampler']))==8
assert m['sample_size']==8 and m['tib_blocks']==4
for line in (p/'SHA256SUMS').read_text().splitlines():
 expected,name=line.split('  ',1);assert hashlib.sha256((p/name).read_bytes()).hexdigest()==expected
print('Verified all three compiler outputs, metadata, descriptor oracle and manifest.')
