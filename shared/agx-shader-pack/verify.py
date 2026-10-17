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
r=json.loads((p/'resident_oracle.json').read_text())
assert r['schema']==1 and r['mesa_rev']==m['mesa_rev'] and len(r['cases'])==4
for case in r['cases']:
 assert case['usc_base']%(1<<32)==0 and case['resident_gpu']%256==0
 assert 0<=case['resident_gpu']-case['usc_base']<=(1<<32)-1024
 i=case['image'];assert 1<=i['width']<=16384 and 1<=i['height']<=16384
 assert i['stride']%16==0 and i['width']*4<=i['stride']<=1<<21
 assert i['size']==(i['stride']*i['height']+127)&~127
 assert len(bytes.fromhex(i['pbe']))==len(bytes.fromhex(i['texture']))==24
 assert len(bytes.fromhex(i['sampler']))==8
 assert [s['name'] for s in case['programs']]==['bg_clear','bg_load','eot_store']
 for n,s in enumerate(case['programs']):
  assert s['shader_offset']==case['resident_gpu']-case['usc_base']+n*128
  assert len(bytes.fromhex(s['counts']))==4
  assert len(bytes.fromhex(s['usc']))==(32 if n==1 else 24)
for line in (p/'SHA256SUMS').read_text().splitlines():
 expected,name=line.split('  ',1);assert hashlib.sha256((p/name).read_bytes()).hexdigest()==expected
print('Verified three compiler outputs, metadata, descriptor/USC oracles (four relocations) and manifest.')
