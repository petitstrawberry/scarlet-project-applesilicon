#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Source-only Mesa compiler build with a bounded Scarlet platform port.
Symlink immutable inputs to avoid a duplicate checkout. See README for the
explicit graph/port changes; no replacement compiler or canned ISA is used.
"""
import argparse,hashlib,json,os,pathlib,shutil,subprocess,sys
from port import remove_function
HERE=pathlib.Path(__file__).resolve().parent
REV='335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb'
TARGET='''
scarlet_compiler = static_library('scarlet_agx',
 ['scarlet-compiler.c','../lib/agx_tilebuffer.c','../lib/agx_nir_lower_tilebuffer.c',
  '../lib/agx_nir_lower_msaa.c','../lib/agx_nir_lower_uvs.c',
  '../layout/formats.c','../layout/layout.c'],
 include_directories:[inc_include,inc_src,inc_asahi],
 dependencies:[idep_nir,idep_vtn,idep_mesautil,idep_agx_pack,idep_agx_opcodes_h,
               idep_agx_builder_h,idep_libagx],
 link_whole:[libasahi_compiler,libagx2_disasm,_libnir,libvtn,libcompiler,
             _libmesa_util,libmesa_util_links,_libmesa_util_c11,blake3],
 c_args:[no_override_init_args,'-Wno-c2x-extensions'],
 build_by_default:false)
'''
def run(args,env=None):
 print('+',*map(str,args),flush=True);subprocess.run(list(map(str,args)),check=True,env=env)
def write(overlay,path,text):
 dest=overlay/path
 if dest.is_file() and not dest.is_symlink() and dest.read_text()==text:return
 if dest.is_symlink():dest.unlink()
 dest.write_text(text)
def main():
 p=argparse.ArgumentParser();p.add_argument('--source',type=pathlib.Path,required=True)
 p.add_argument('--work',type=pathlib.Path,required=True);p.add_argument('--cross',type=pathlib.Path)
 p.add_argument('--generated-libagx',type=pathlib.Path);p.add_argument('--jobs',default='4');a=p.parse_args()
 source=a.source.resolve();work=a.work.resolve();overlay=work/'source';build=work/'build'
 inputs=json.loads((HERE/'mesa-inputs.json').read_text())
 for path,digest in inputs['files'].items():
  if hashlib.sha256((source/path).read_bytes()).hexdigest()!=digest:raise SystemExit('wrong pinned Mesa source: '+path)
 if not overlay.exists():
  for directory,dirs,files in os.walk(source):
   dst=overlay/pathlib.Path(directory).relative_to(source);dst.mkdir(parents=True,exist_ok=True)
   for f in files:(dst/f).symlink_to(pathlib.Path(directory)/f)
 root=(source/'meson.build').read_text()
 assert hashlib.sha256(root.encode()).hexdigest()=='fa95dd495af2125ce918f2bbffeed03c6211e533a212bce13fc5c1da1c67037c'
 # Host builds the real Mesa OpenCL helper library generator once. Native
 # compilation consumes that source-generated header; LLVM never enters the
 # runtime archive. No canned/handwritten replacement helper header is used.
 if a.generated_libagx:
  for variable in ['with_driver_using_cl', 'with_poly']:
   begin=root.index(variable+' = [');end=root.index('].contains(true)',begin)
   root=root[:begin]+root[begin:end].replace("with_tools.contains('asahi'),",'')+root[end:]
  root=root.replace('with_gfx_compute = [',"with_gfx_compute = [ with_tools.contains('asahi'),")
 else:
  root=root.replace('dirs : llvm_libdir', 'dirs : [llvm_libdir, '+repr(os.environ['AGX_CLANG_LIBDIR'])+']')
 if a.cross:
  root=root.replace('pre_args = [', "pre_args = ['-include', "+repr(str(HERE/'platform/compat.h'))+", '-femulated-tls', '-ffunction-sections', '-fdata-sections',",1)
  root=root.replace("if host_machine.system() != 'windows'\n  if not cc.has_function('dlopen')","if host_machine.system() not in ['windows', 'scarlet']\n  if not cc.has_function('dlopen')")
 write(overlay,'meson.build',root)
 text=(source/'src/asahi/meson.build').read_text()
 if a.generated_libagx:
  text=text.replace("   subdir('clc')",'   # No target OpenCL compiler required.')
  generated=a.generated_libagx.resolve()
  if not (generated/'libagx.h').is_file():raise SystemExit('missing source-built libagx.h')
  write(overlay,'src/asahi/libagx/meson.build',"idep_libagx = declare_dependency(sources: files("+repr(str(generated/'libagx.cpp'))+"), include_directories: include_directories("+repr(str(generated))+"))\n")
 text=text.replace('elif dep_iokit.found()',"elif dep_iokit.found() and not with_tools.contains('asahi')")
 write(overlay,'src/asahi/meson.build',text)
 target=TARGET.replace("['scarlet-compiler.c',","["+repr(str(HERE/'runtime_check.c'))+",'scarlet-compiler.c',")
 if a.cross:
  libc=os.environ.get('SCARLET_LLVM_LIBC_SOURCE_DIR')
  if not libc:raise SystemExit('SCARLET_LLVM_LIBC_SOURCE_DIR needed for LLVM compiler-rt emutls')
  crt=pathlib.Path(libc).parent/'compiler-rt/lib/builtins'
  if hashlib.sha256((crt/'emutls.c').read_bytes()).hexdigest()!='a4437f3e329a0835adbc7df38e36df12f358d05c073b11813c409f849c2345d2':
   raise SystemExit('wrong pinned LLVM compiler-rt emutls source')
  # Real LLVM compiler-rt emulated TLS uses pthread keys/destructors and
  # preserves thread isolation. No ELF TLS relocation is required by the DSO.
  target=target.replace("'scarlet-compiler.c',",repr(str(HERE/'platform/string.c'))+",'scarlet-compiler.c',")
  target="scarlet_emutls = static_library('scarlet_emutls', files("+repr(str(crt/'emutls.c'))+"), c_args: ['-Wno-error=missing-prototypes'], build_by_default:false)\n"+target.replace('link_whole:[','link_whole:[scarlet_emutls,')
 text=(source/'src/asahi/compiler/meson.build').read_text()+target
 write(overlay,'src/asahi/compiler/meson.build',text)
 write(overlay,'src/asahi/compiler/scarlet-compiler.c',(HERE/'compiler.c').read_text())
 # UVS uses no helpers from agx_helpers.h. That unused device-driver include
 # otherwise pulls in precompiled compute meta-kernels, unrelated to linking
 # VS/FS varyings. Keep the actual UVS/linker implementation byte-for-byte.
 path='src/asahi/lib/agx_nir_lower_uvs.c'
 text=(source/path).read_text().replace('#include "agx_helpers.h"\n','')
 write(overlay,path,text)
 if a.cross:
  # Scarlet implements the POSIX runtime interfaces used by Mesa, without
  # being Linux. Keep this an explicit OS port, never spoof __linux__.
  path='src/util/detect_os.h'
  text=(source/path).read_text().replace('#if defined(__linux__)',
   '#if defined(__scarlet__)\n#define DETECT_OS_POSIX 1\n#endif\n\n#if defined(__linux__)',1)
  write(overlay,path,text)
  path='src/util/meson.build'
  text=(source/path).read_text()
  # Pipeline caching is owned by SGFX. Mesa's optional on-disk database is
  # outside this standalone compiler and has no references from NIR/Asahi.
  unused_objects=json.loads((HERE/'util-closure.json').read_text())['unused_util']
  unused_files=[obj[:-2] for obj in unused_objects]
  unused_files += ['disk_cache.c','disk_cache_os.c','log.c','u_process.c']
  for unused in unused_files:
   text=text.replace("  '"+unused+"',\n",'')
  write(overlay,path,text)
  path='src/compiler/nir/nir_constant_expressions.py'
  text=(source/path).read_text().replace('fenv_t __nir_const_fenv','struct scarlet_agx_fenv __nir_const_fenv').replace('feholdexcept(&','scarlet_agx_feholdexcept(&').replace('fesetenv(&','scarlet_agx_fesetenv(&')
  write(overlay,path,text)
  path='src/util/log.c'
  text=(source/path).read_text().replace('#if DETECT_OS_POSIX', '#if DETECT_OS_POSIX && !defined(__scarlet__)')
  write(overlay,path,text)
  path='src/util/memstream.h'
  text=(source/path).read_text().replace('#ifdef _WIN32\n   char **bufp;', '#if defined(_WIN32) || defined(__scarlet__)\n   char **bufp;')
  write(overlay,path,text)
  path='src/util/memstream.c'
  text=(source/path).read_text()
  text=text.replace('#else\n   FILE *const f = open_memstream',
   '#elif defined(__scarlet__)\n   mem->f = tmpfile();\n   mem->bufp = bufp; mem->sizep = sizep;\n   *bufp = NULL; *sizep = 0;\n   return mem->f != NULL;\n#else\n   FILE *const f = open_memstream',1)
  text=text.replace('#ifdef _WIN32\nstatic void', '#if defined(_WIN32) || defined(__scarlet__)\nstatic void',1)
  text=text.replace('#ifdef _WIN32\n   u_memstream_update_buffer(mem);\n   remove(mem->temp);\n#endif',
   '#if defined(_WIN32) || defined(__scarlet__)\n   u_memstream_update_buffer(mem);\n#endif\n#ifdef _WIN32\n   remove(mem->temp);\n#endif')
  text=text.replace('#ifndef _WIN32\n   return fflush(mem->f);','#if !defined(_WIN32) && !defined(__scarlet__)\n   return fflush(mem->f);')
  write(overlay,path,text)
  path='src/util/os_misc.c'
  text=(source/path).read_text()
  text=text.replace('#else\n#error unexpected platform in os_sysinfo.c', '#elif defined(__scarlet__)\n#include <unistd.h>\n#else\n#error unexpected platform in os_sysinfo.c',1)
  for name in ['os_set_option','os_get_total_physical_memory','os_get_available_system_memory','os_get_page_size']:
   text=remove_function(text,name)
  text=text[:text.rfind('#if DETECT_OS_APPLE',0,text.index('static bool jit_allowed;'))]
  write(overlay,path,text)
  path='src/c11/impl/threads_posix.c'
  text=(source/path).read_text()
  if hashlib.sha256(text.encode()).hexdigest()!='61a87567a935f9a9b0b9bb69ea08226f88c292b4b6caa439e9bf7824cb93b29b':
   raise SystemExit('wrong pinned C11 source')
  # Neither function is referenced by Asahi/NIR/util. Do not export a pretend
  # pthread_exit or timedlock. A future caller fails to link until implemented.
  begin=text.index('static int\nthreads_timespec_compare(')
  end=text.index('// 7.25.4.5',begin)
  text=text[:begin]+'/* Unused standalone mtx_timedlock omitted. */\n\n'+text[end:]
  unused='''// 7.25.5.5
_Noreturn
void
thrd_exit(int res)
{
    pthread_exit((void*)(intptr_t)res);
}
'''
  if unused not in text:raise SystemExit('pinned C11 thread exit source changed')
  text=text.replace(unused,'/* Standalone Scarlet compiler does not export unused thrd_exit. */\n')
  write(overlay,path,text)
  for path in ['src/util/u_thread.h','src/util/u_thread.c']:
   text=(source/path).read_text().replace('!defined(__HAIKU__)',
    '!defined(__HAIKU__) && !defined(__scarlet__)')
   write(overlay,path,text)
  path='include/drm-uapi/asahi_drm.h'
  text=(source/path).read_text()
  begin=text.index('/* Note: this is an enum so that it can be resolved by Rust bindgen. */')
  end=text.index('};',begin)+2
  text=text[:begin]+'/* Standalone compiler has no DRM ioctl interface. */'+text[end:]
  write(overlay,path,text)
  path='include/drm-uapi/drm.h'
  text=(source/path).read_text().replace('#if defined(__GNU__)', '#if defined(__GNU__) || defined(__scarlet__)',1)
  write(overlay,path,text)
  path='src/util/os_misc.h'
  text=(source/path).read_text().replace('#if DETECT_OS_POSIX\n',
   '#if DETECT_OS_POSIX && !defined(__scarlet__)\n',1)
  text=text.replace('#elif DETECT_OS_POSIX\n#  define os_break()',
   '#elif defined(__scarlet__)\n#  define os_break() __builtin_trap()\n'
   '#elif DETECT_OS_POSIX\n#  define os_break()',1)
  write(overlay,path,text)
  path='src/util/u_endian.h'
  text=(source/path).read_text().replace('#elif defined(__OPENCL_VERSION__)',
   '#elif defined(__scarlet__)\n'
   '#if __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__\n'
   '#define UTIL_ARCH_LITTLE_ENDIAN 1\n#define UTIL_ARCH_BIG_ENDIAN 0\n'
   '#else\n#define UTIL_ARCH_LITTLE_ENDIAN 0\n#define UTIL_ARCH_BIG_ENDIAN 1\n'
   '#endif\n\n#elif defined(__OPENCL_VERSION__)',1)
  write(overlay,path,text)
 env=os.environ.copy();env['MESA_GIT_SHA1_OVERRIDE']=REV
 env['PATH']=str(pathlib.Path(sys.executable).parent)+os.pathsep+env['PATH']
 if not (build/'build.ninja').exists():
  if build.exists():shutil.rmtree(build)
  args=['meson','setup',build,overlay,'-Dgallium-drivers=','-Dvulkan-drivers=',
   '-Dplatforms=','-Dglx=disabled','-Degl=disabled','-Dgbm=disabled','-Dgles1=disabled',
   '-Dgles2=disabled','-Dopengl=false','-Dtools=asahi','-Dllvm='+('disabled' if a.generated_libagx else 'enabled'),
   '-Dbuild-tests=false','-Dbuildtype=release','-Db_ndebug=false',
   '-Dspirv-tools='+('disabled' if a.generated_libagx else 'enabled'),'-Dzlib=disabled','-Dzstd=disabled','-Dxmlconfig=disabled','-Dshader-cache=disabled']
  if a.cross:args+=['--cross-file',a.cross.resolve()]
  run(args,env)
 # Meson configure_file(copy:true) preserves immutable Nix input mode.
 copied=build/'bin/drm-shim'
 if copied.is_file():copied.chmod(copied.stat().st_mode|0o200)
 run(['ninja','-C',build,'-k','0','-j',a.jobs,'src/asahi/compiler/libscarlet_agx.a'],env)
 if not a.generated_libagx:
  gen=build/'src/asahi/libagx'
  record={'revision':REV,'files':{n:hashlib.sha256((gen/n).read_bytes()).hexdigest() for n in ['libagx.h','libagx.cpp','libagx.spv']}}
  (gen/'provenance.json').write_text(json.dumps(record,indent=2)+'\n')
 out=work/'lib';out.mkdir(exist_ok=True)
 archive=out/'libscarlet_agx.a'
 # Mesa/Ninja may emit a thin archive. Package a self-contained archive so
 # Cargo and Nix consumers never retain references to temporary object paths.
 command='CREATE '+str(archive)+'\nADDLIB '+str(build/'src/asahi/compiler/libscarlet_agx.a')+'\nSAVE\nEND\n'
 subprocess.run(['llvm-ar','-M'],input=command,text=True,check=True)
 print('Archive:',archive)
if __name__=='__main__':main()
