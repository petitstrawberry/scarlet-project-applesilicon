#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Generate independent byte oracles with pinned Mesa's real XML C packer.

No Mesa build, dependency cache, GPU or Cargo invocation is required. The C
program mirrors the named Mesa state blocks, never the Rust encoder functions.
"""
import argparse
import hashlib
import pathlib
import subprocess
import sys
import tempfile

REV = '335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb'
INPUTS = {
    'cmdbuf.xml': '6bc10b31f5519584e28af65be046d35cae09dfa1fc94222bd11897f2cb1ad21a',
    'gen_pack.py': '115972100c9cd5ef9a7edeb115a79330e1a11440036454b0b732aa0a8e9f5a4e',
    'agx_pack_header.h': '5846124cea198d9e6ccd8879d7be36716f92643b2d7744766999b38522e5fae6',
}
C = r'''
/* Copyright 2021-2025 Alyssa Rosenzweig
 * Copyright 2023-2025 Valve Corporation
 * SPDX-License-Identifier: MIT
 * State selections: pinned agx_state.c, agx_ppp.h and agx_helpers.h. */
#include "agx_pack.h"
#include <assert.h>
#include <stdlib.h>
#include <string.h>
static void save(const char *root,const char *name,const void *bytes,size_t size) {
 char path[4096]; assert(snprintf(path,sizeof(path),"%s/%s",root,name)>0);
 FILE *f=fopen(path,"wb");assert(f);assert(fwrite(bytes,1,size,f)==size);assert(!fclose(f));
}
#define P(T,cfg) for(int once=1;once;once=0,p+=AGX_##T##_LENGTH) agx_pack(ppp+p,T,cfg)
#define V(T,cfg) for(int once=1;once;once=0,v+=AGX_##T##_LENGTH) agx_pack(vdm+v,T,cfg)
int main(int argc,char **argv) {
 assert(argc==2);
 uint8_t ppp[140]={0},vdm[100]={0},scissor[16]={0};unsigned p=0,v=0;
 const uint64_t ppp_gpu=0x1500300000ull;
 P(PPP_HEADER,c) {
  c.fragment_control=c.fragment_control_2=true;
  c.fragment_front_face=c.fragment_front_face_2=c.fragment_front_stencil=true;
  c.fragment_back_face=c.fragment_back_face_2=c.fragment_back_stencil=true;
  c.depth_bias_scissor=c.region_clip=c.viewport=true;c.viewport_count=1;
  c.w_clamp=c.output_select=c.varying_counts_32=c.varying_counts_16=true;
  c.cull=c.cull_2=c.fragment_shader=c.occlusion_query=c.occlusion_query_2=true;
  c.output_unknown=c.output_size=c.varying_word_2=true;
 }
 P(FRAGMENT_CONTROL,c) c.scissor_enable=true;
 P(FRAGMENT_CONTROL,c) c.pass_type=AGX_PASS_TYPE_OPAQUE;
 for(unsigned i=0;i<2;++i) {
  P(FRAGMENT_FACE,c) {c.line_width=15;c.disable_depth_write=true;c.depth_function=AGX_ZS_FUNC_ALWAYS;}
  P(FRAGMENT_FACE_2,c) {c.disable_depth_write=true;c.conservative_depth=AGX_CONSERVATIVE_DEPTH_UNCHANGED;c.depth_function=AGX_ZS_FUNC_ALWAYS;c.object_type=AGX_OBJECT_TYPE_TRIANGLE;}
  P(FRAGMENT_STENCIL,c) {c.read_mask=c.write_mask=0xff;c.compare=AGX_ZS_FUNC_ALWAYS;}
 }
 P(DEPTH_BIAS_SCISSOR,c) c.scissor=3;
 P(REGION_CLIP,c) {c.enable=true;c.min_x=0;c.max_x=3;c.min_y=0;c.max_y=3;}
 P(VIEWPORT_CONTROL,c) ;
 P(VIEWPORT,c) {c.translate_x=36.5f;c.scale_x=36.5f;c.translate_y=48.5f;c.scale_y=-48.5f;c.translate_z=0.0f;c.scale_z=1.0f;}
 P(W_CLAMP,c) c.w_clamp=1e-10f;
 P(OUTPUT_SELECT,c) c.varyings=true;
 P(VARYING_COUNTS,c) c.smooth=4;
 P(VARYING_COUNTS,c) ;
 P(CULL,c) {c.flat_shading_vertex=AGX_PPP_VERTEX_2;c.depth_clip=true;c.front_face_ccw=true;}
 P(CULL_2,c) c.clamp_w=true;
 P(FRAGMENT_SHADER_WORD_0,c) {c.uniform_register_count=0;c.preshader_register_count=0;c.texture_state_register_count=0;c.sampler_state_register_count=AGX_SAMPLER_STATES_0;c.cf_binding_count=2;}
 P(FRAGMENT_SHADER_WORD_1,c) c.pipeline=0x20000040;
 P(FRAGMENT_SHADER_WORD_2,c) c.cf_bindings=0x20000080;
 P(FRAGMENT_SHADER_WORD_3,c) ;
 P(FRAGMENT_OCCLUSION_QUERY,c) ;
 P(FRAGMENT_OCCLUSION_QUERY_2,c) ;
 P(OUTPUT_UNKNOWN,c) ;
 P(OUTPUT_SIZE,c) c.count=8;
 P(VARYING_2,c) ;
 assert(p==sizeof(ppp));
 agx_pack(scissor,SCISSOR,c) {c.min_x=7;c.max_x=70;c.min_y=9;c.max_y=94;c.min_z=0.0f;c.max_z=1.0f;}
 V(VDM_BARRIER,c) c.usc_cache_inval=true;
 V(PPP_STATE,c) {c.pointer_hi=ppp_gpu>>32;c.pointer_lo=(uint32_t)ppp_gpu;c.size_words=p/4;}
 V(VDM_STATE,c) {c.vertex_shader_word_0_present=c.vertex_shader_word_1_present=c.vertex_outputs_present=c.vertex_unknown_present=true;}
 V(VDM_STATE_VERTEX_SHADER_WORD_0,c) {c.uniform_register_count=0;c.preshader_register_count=0;c.texture_state_register_count=0;c.sampler_state_register_count=AGX_SAMPLER_STATES_0;}
 V(VDM_STATE_VERTEX_SHADER_WORD_1,c) c.pipeline=0x20000000;
 V(VDM_STATE_VERTEX_OUTPUTS,c) c.output_count_1=c.output_count_2=8;
 V(VDM_STATE_VERTEX_UNKNOWN,c) c.flat_shading_control=AGX_VDM_VERTEX_2;
 v+=4; /* Exact explicit VDM state padding in agx_state.c. */
 for(unsigned i=0;i<2;++i) {
  V(INDEX_LIST,c) {c.primitive=AGX_PRIMITIVE_TRIANGLES;c.index_count_present=c.instance_count_present=c.start_present=true;}
  V(INDEX_LIST_COUNT,c) c.count=i?6:3;
  V(INDEX_LIST_INSTANCES,c) c.count=1;
  V(INDEX_LIST_START,c) c.start=i?11:5;
 }
 V(VDM_STREAM_TERMINATE,c) ;
 assert(v==sizeof(vdm));
 const unsigned counts[][2]={{0,0},{1,1},{64,16},{65,17},{511,255},{512,256},{128,32},{256,64}};
 uint32_t resources[8];
 for(unsigned i=0;i<8;++i) {
  agx_pack(resources+i,VDM_STATE_VERTEX_SHADER_WORD_0,c) {c.uniform_register_count=counts[i][0];c.preshader_register_count=counts[i][1];c.texture_state_register_count=0;c.sampler_state_register_count=AGX_SAMPLER_STATES_0;}
 }
 save(argv[1],"draw_ppp.bin",ppp,sizeof(ppp));
 save(argv[1],"draw_vdm.bin",vdm,sizeof(vdm));
 save(argv[1],"draw_scissor.bin",scissor,sizeof(scissor));
 save(argv[1],"draw_resources.bin",resources,sizeof(resources));
}
'''

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--mesa', type=pathlib.Path, required=True)
    parser.add_argument('--cc', default='cc')
    parser.add_argument('--output', type=pathlib.Path, default=pathlib.Path(__file__).parent / 'fixtures')
    args = parser.parse_args()
    genxml = args.mesa / 'src/asahi/genxml'
    for name, expected in INPUTS.items():
        if hashlib.sha256((genxml / name).read_bytes()).hexdigest() != expected:
            raise SystemExit('wrong pinned Mesa ' + name)
    if sys.byteorder != 'little':
        raise SystemExit('oracle generator currently requires little-endian host')
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='scarlet-agx-draw-oracle-') as directory:
        root = pathlib.Path(directory)
        with (root / 'agx_pack.h').open('w') as header:
            subprocess.run([sys.executable, str(genxml / 'gen_pack.py'), str(genxml / 'cmdbuf.xml'), str(genxml / 'agx_pack_header.h')], stdout=header, check=True)
        (root / 'oracle.c').write_text(C)
        subprocess.run([args.cc, '-std=gnu11', '-O2', '-DHAVE_PTHREAD', '-DHAVE_STRUCT_TIMESPEC', '-I'+str(root), '-I'+str(args.mesa / 'src'), '-I'+str(args.mesa / 'include'), str(root / 'oracle.c'), '-o', str(root / 'oracle')], check=True)
        subprocess.run([str(root / 'oracle'), str(args.output.resolve())], check=True)
    for name in ['draw_ppp.bin', 'draw_vdm.bin', 'draw_scissor.bin', 'draw_resources.bin']:
        data = (args.output / name).read_bytes()
        print(hashlib.sha256(data).hexdigest(), name, len(data), 'Mesa', REV)

if __name__ == '__main__':
    main()
