#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Build pinned Mesa's real compiler and generate the M1 internal shader pack."""
import argparse,hashlib,json,os,pathlib,shutil,subprocess
HERE=pathlib.Path(__file__).resolve().parent
REV='335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb'
INPUTS={
 'meson.build':'fa95dd495af2125ce918f2bbffeed03c6211e533a212bce13fc5c1da1c67037c',
 'src/asahi/meson.build':'86770780b02aa0fb909ad394f0b5a895f10f4a19e724a0fc7ce676357ee61896',
 'src/asahi/lib/agx_bg_eot.c':'c8d9076cd0ae130e90e8aa740e654199b97a7cd5f148128e9ff045e76fe43894',
 'src/asahi/compiler/meson.build':'ac2c407d55dfee4964271abd40a2b06f6f21fd82814259aad3a249e17262efda',
 'src/asahi/genxml/cmdbuf.xml':'6bc10b31f5519584e28af65be046d35cae09dfa1fc94222bd11897f2cb1ad21a',
 'src/asahi/lib/agx_tilebuffer.c':'573ea8a624dc0d9ab3b35166a2f3a0beb01a133e18d61fb5b22f1132175bcf7e',
}
MARKER='\n# Scarlet source-built internal AGX shaders\n'
TARGET='''
executable('sgfx_agx_compile',
  ['sgfx-generator.c', '../lib/agx_tilebuffer.c',
   '../lib/agx_nir_lower_tilebuffer.c', '../lib/agx_nir_lower_msaa.c',
   '../layout/formats.c', '../layout/layout.c'],
  include_directories: [inc_include, inc_src, inc_asahi],
  dependencies: [idep_nir, idep_mesautil, idep_agx_pack,
                 idep_agx_opcodes_h, idep_agx_builder_h, idep_libagx],
  link_with: [libasahi_compiler, libagx2_disasm],
  c_args: [no_override_init_args, '-Wno-c2x-extensions'],
)
'''
def run(args):print('+',*map(str,args),flush=True);subprocess.run(list(map(str,args)),check=True)
def prepare(source,build):
 for name,expected in INPUTS.items():
  raw=(source/name).read_bytes()
  if name=='meson.build':
   raw=raw.replace(b'dirs : [llvm_libdir, '+repr(os.environ['AGX_CLANG_LIBDIR']).encode()+b']',b'dirs : llvm_libdir')
  if name=='src/asahi/meson.build':raw=raw.replace(b"elif dep_iokit.found() and not with_tools.contains('asahi')",b'elif dep_iokit.found()')
  if name.endswith('compiler/meson.build'):raw=raw.split(MARKER.encode())[0]
  if hashlib.sha256(raw).hexdigest()!=expected:raise SystemExit(f'wrong pinned Mesa source: {name}')
 meson=source/'src/asahi/compiler/meson.build'
 text=meson.read_text().split(MARKER)[0]
 meson.write_text(text+MARKER+TARGET)
 root=source/'meson.build'
 text=root.read_text()
 # Nix splits Clang and LLVM libraries into separate outputs. Mesa otherwise
 # searches only llvm-config's libdir, so provide the real Clang output too.
 clang_dir=os.environ['AGX_CLANG_LIBDIR']
 if not pathlib.Path(clang_dir).is_dir() or "'" in clang_dir:raise SystemExit('invalid AGX_CLANG_LIBDIR')
 text=text.replace('dirs : llvm_libdir', 'dirs : [llvm_libdir, '+repr(clang_dir)+']')
 root.write_text(text)
 asahi=source/'src/asahi/meson.build'
 # tools-only builds must not enter genxml a second time via macOS libwrap.
 text=asahi.read_text().replace('elif dep_iokit.found()\n',"elif dep_iokit.found() and not with_tools.contains('asahi')\n")
 asahi.write_text(text)
 shutil.copyfile(HERE/'generator.c',source/'src/asahi/compiler/sgfx-generator.c')
 if not (build/'build.ninja').exists():
  run(['meson','setup',build,source,'-Dgallium-drivers=','-Dvulkan-drivers=',
   '-Dplatforms=','-Dglx=disabled','-Degl=disabled','-Dgbm=disabled',
   '-Dgles1=disabled','-Dgles2=disabled','-Dopengl=false','-Dtools=asahi',
   '-Dllvm=enabled','-Dmesa-clc=enabled','-Dbuild-tests=false','-Dbuildtype=debugoptimized'])
def generate(build,out):
 run(['ninja','-C',build,'-j',os.getenv('AGX_BUILD_JOBS','4'),'src/asahi/compiler/sgfx_agx_compile'])
 out.mkdir(parents=True,exist_ok=True)
 run([build/'src/asahi/compiler/sgfx_agx_compile',out])
 metadata=json.loads((out/'metadata.json').read_text())
 rust=['// Generated from pinned Mesa by build.py; SPDX-License-Identifier: MIT']
 for entry,kind in zip(metadata['programs'],['BackgroundClear','BackgroundLoad','EndOfTileStore']):
  name=entry['name'];binary=(out/(name+'.bin')).read_bytes()
  fields=[]
  for key,value in entry.items():
   if key=='name':continue
   if key=='stage':value='Stage::'+value.title()
   elif isinstance(value,bool):value=str(value).lower()
   else:value=str(value)
   fields.append(f'{key}:{value}')
  rust.append('pub static '+name.upper()+': Program = Program {kind:Kind::'+kind+',code:include_bytes!("'+name+'.bin"),metadata:Metadata{'+','.join(fields)+'},sha256:"'+hashlib.sha256(binary).hexdigest()+'"};')
 (out/'programs.rs').write_text('\n'.join(rust)+'\n')
 files={p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(out.iterdir()) if p.is_file() and p.name!='SHA256SUMS'}
 (out/'SHA256SUMS').write_text(''.join(f'{h}  {n}\n' for n,h in files.items()))
 run(['python3',HERE/'verify.py',out])
if __name__=='__main__':
 p=argparse.ArgumentParser();p.add_argument('--source',type=pathlib.Path,required=True);p.add_argument('--build',type=pathlib.Path,required=True);p.add_argument('--out',type=pathlib.Path,required=True)
 p.add_argument('--prepare-only',action='store_true');p.add_argument('--build-only',action='store_true');a=p.parse_args()
 source=a.source.resolve();build=a.build.resolve();out=a.out.resolve()
 os.environ['MESA_GIT_SHA1_OVERRIDE']=REV
 if not a.build_only:prepare(source,build)
 if not a.prepare_only:generate(build,out)
