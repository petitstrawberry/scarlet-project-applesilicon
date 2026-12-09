/* SPDX-License-Identifier: MIT
 * Copyright 2026 Scarlet contributors
 * Lowering sequences and state packing follow Mesa 335d5698, hk_shader.c,
 * agx_state.c, agx_linker.c and agx_nir_lower_uvs.c (MIT, see NOTICE).
 * No device/DRM calls. All input is caller SPIR-V, validated by Naga first.
 */
#include "agx_compile.h"
#include "agx_nir.h"
#include "agx_tilebuffer.h"
#include "agx_uvs.h"
#include "compiler/spirv/nir_spirv.h"
#include "nir_builder.h"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

struct shader_code { uint32_t offset,size,main_offset,main_size;
 uint16_t nr_gprs,push_count,nr_preamble_gprs,reserved; };
struct graphics_metadata {
 uint32_t abi_version,code_size; struct shader_code vertex,fragment;
 uint32_t uvs_vdm,uvs_osel,uvs_size,uvs_user_size,fragment_osel,
 fragment_control,varying_counts_32,varying_counts_16,cf_binding_count,
 cf_register_count,cf_size,fragment_properties;
};
_Static_assert(sizeof(struct graphics_metadata)==104,"Rust ABI drift");
struct compiler_result {
 struct graphics_metadata metadata;
 uint8_t *code; size_t code_size;
 uint8_t *coefficients; size_t coefficient_size;
};
int scarlet_agx_compile(const uint32_t *,size_t,const char *,const uint32_t *,size_t,const char *,struct compiler_result *);
void scarlet_agx_result_free(struct compiler_result *);
static unsigned type_size(const struct glsl_type *type, bool bindless) {
 (void)bindless; return glsl_count_attribute_slots(type,false);
}
static nir_shader *load(const uint32_t *words,size_t count,const char *entry,
                       mesa_shader_stage stage) {
 struct spirv_to_nir_options opts={.environment=NIR_SPIRV_VULKAN,
   .ignore_replacement=true,.skip_os_break_in_debug_build=true};
 nir_shader *s=spirv_to_nir(words,count,NULL,stage,entry,&opts,&agx_nir_options);
 if(!s)return NULL;
 NIR_PASS(_,s,nir_lower_variable_initializers,nir_var_all);
 NIR_PASS(_,s,nir_lower_returns);
 NIR_PASS(_,s,nir_inline_functions);
 nir_remove_non_entrypoints(s);
 NIR_PASS(_,s,nir_lower_global_vars_to_local);
 NIR_PASS(_,s,nir_split_var_copies);
 NIR_PASS(_,s,nir_lower_var_copies);
 NIR_PASS(_,s,nir_lower_system_values);
 NIR_PASS(_,s,nir_lower_io_vars_to_temporaries,nir_shader_get_entrypoint(s),nir_var_shader_out);
 NIR_PASS(_,s,nir_lower_global_vars_to_local);
 NIR_PASS(_,s,nir_split_var_copies);
 NIR_PASS(_,s,nir_split_struct_vars,nir_var_function_temp);
 NIR_PASS(_,s,nir_lower_var_copies);
 NIR_PASS(_,s,nir_lower_vars_to_ssa);
 NIR_PASS(_,s,nir_lower_indirect_derefs_to_if_else_trees,
          nir_var_shader_in|nir_var_shader_out,~0);
 NIR_PASS(_,s,nir_lower_io,nir_var_shader_in|nir_var_shader_out,type_size,
          nir_lower_io_lower_64bit_to_32|nir_lower_io_use_interpolated_input_intrinsics);
 nir_shader_gather_info(s,nir_shader_get_entrypoint(s));
 agx_preprocess_nir(s);
 return s;
}
static int supported(struct agx_shader_part *p) {
 struct agx_shader_info *i=&p->info;
 return i->binary_size && i->binary_size <= 1024*1024 && !i->has_preamble &&
  !i->main_offset && i->main_size && i->main_size<=i->binary_size &&
  !i->scratch_size && !i->preamble_scratch_size && !i->rodata.size_16 &&
  !i->push_count && !i->nr_preamble_gprs && !i->texture_state_count &&
  !i->sampler_state_count && i->nr_gprs && i->nr_gprs<=256 && !i->local_size;
}
static struct shader_code stage_info(struct agx_shader_part *p,uint32_t offset) {
 return (struct shader_code){offset,p->info.binary_size,p->info.main_offset,
  p->info.main_size,p->info.nr_gprs,p->info.push_count,p->info.nr_preamble_gprs,0};
}
/* Serialized by the Rust caller: Mesa's global compiler/type caches are not a
 * per-pipeline object. Return 1 invalid input, 2 unsupported ABI, 3 OOM. */
int scarlet_agx_compile(const uint32_t *vw,size_t vn,const char *ve,
                       const uint32_t *fw,size_t fn,const char *fe,
                       struct compiler_result *out) {
 memset(out,0,sizeof(*out));
 glsl_type_singleton_init_or_ref();
 nir_shader *vs=load(vw,vn,ve,MESA_SHADER_VERTEX);
 nir_shader *fs=load(fw,fn,fe,MESA_SHADER_FRAGMENT);
 int status=1; struct agx_shader_part v={0},f={0};
 if(!vs||!fs)goto cleanup;
 status=2;
 if(fs->info.outputs_written != BITFIELD64_BIT(FRAG_RESULT_DATA0) ||
    vs->info.writes_memory || fs->info.writes_memory || fs->info.fs.uses_discard ||
    fs->info.fs.uses_sample_shading || vs->info.clip_distance_array_size ||
    fs->info.clip_distance_array_size)goto cleanup;
 uint64_t flat=fs->info.inputs_read & ~(fs->info.linear_varyings|fs->info.perspective_varyings);
 uint64_t linear=fs->info.linear_varyings;
 vs->info.known_interpolation_qualifiers=true;
 vs->info.linear_varyings=linear;
 vs->info.perspective_varyings=fs->info.perspective_varyings;
 struct agx_unlinked_uvs_layout uvs={0};
 NIR_PASS(_,vs,agx_nir_lower_uvs,&uvs);
 struct agx_varyings_vs varying;
 agx_assign_uvs(&varying,&uvs,flat,linear);
 enum pipe_format formats[8]={PIPE_FORMAT_B8G8R8A8_UNORM};
 struct agx_tilebuffer_layout tib=agx_build_tilebuffer_layout(formats,1,1,false);
 unsigned bindless=0; bool translucent=false;
 NIR_PASS(_,fs,agx_nir_lower_discard_zs_emit);
 NIR_PASS(_,fs,agx_nir_lower_tilebuffer,&tib,NULL,&bindless,NULL,&translucent);
 NIR_PASS(_,fs,agx_nir_lower_monolithic_msaa,1);
 NIR_PASS(_,fs,agx_nir_lower_interpolation);
 if(getenv("SCARLET_AGX_DUMP_NIR")){nir_print_shader(vs,stderr);nir_print_shader(fs,stderr);}
 struct agx_shader_key key={0}; /* Ordinary FS: ignore_tib_dependencies=false. */
 agx_compile_shader_nir(vs,&key,&v);
 agx_compile_shader_nir(fs,&key,&f);
 if(!supported(&v)||!supported(&f)||f.info.reads_tib||f.info.writes_sample_mask||
    f.info.disable_tri_merging||f.info.tag_write_disable||f.info.varyings.fs.reads_z||
    f.info.varyings.fs.nr_bindings>16||f.info.varyings.fs.nr_cf>64||
    uvs.size>64||uvs.size != 4+uvs.user_size)goto cleanup;
 struct graphics_metadata *m=&out->metadata;
 m->abi_version=1;
 uint32_t fo=(v.info.binary_size+127)&~127u;
 m->code_size=fo+f.info.binary_size;
 m->vertex=stage_info(&v,0); m->fragment=stage_info(&f,fo);
 memcpy(&m->uvs_vdm,&uvs.vdm,4); memcpy(&m->uvs_osel,&uvs.osel,4);
 m->uvs_size=uvs.size; m->uvs_user_size=uvs.user_size;
 memcpy(&m->varying_counts_32,&varying.counts_32,4);
 memcpy(&m->varying_counts_16,&varying.counts_16,4);
 m->cf_binding_count=f.info.varyings.fs.nr_bindings;
 m->cf_register_count=f.info.varyings.fs.nr_cf;
 struct agx_output_select_packed osel;
 agx_pack(&osel,OUTPUT_SELECT,cfg){cfg.varyings=m->cf_binding_count>0;}
 memcpy(&m->fragment_osel,&osel,4);
 struct agx_fragment_control_packed control;
 agx_pack(&control,FRAGMENT_CONTROL,cfg){cfg.pass_type=AGX_PASS_TYPE_OPAQUE;}
 memcpy(&m->fragment_control,&control,4);
 struct agx_usc_fragment_properties_packed props;
 agx_pack(&props,USC_FRAGMENT_PROPERTIES,cfg){cfg.early_z_testing=true;
  cfg.unk_2=true;cfg.unk_3=0xf;cfg.unk_4=2;}
 memcpy(&m->fragment_properties,&props,4);
 out->code=calloc(1,m->code_size); status=3;
 if(!out->code)goto cleanup;
 out->code_size=m->code_size;
 memcpy(out->code,v.binary,v.info.binary_size);
 memcpy(out->code+fo,f.binary,f.info.binary_size);
 if(m->cf_binding_count) {
  m->cf_size=AGX_CF_BINDING_HEADER_LENGTH+m->cf_binding_count*AGX_CF_BINDING_LENGTH;
  out->coefficients=calloc(1,m->cf_size);
  if(!out->coefficients)goto cleanup;
  out->coefficient_size=m->cf_size;
  bool primitive_id=false;
  agx_link_varyings_vs_fs(out->coefficients,&varying,uvs.user_size,
                        &f.info.varyings.fs,0,0,&primitive_id);
  if(primitive_id){status=2;goto cleanup;}
 }
 status=0;
cleanup:
 free(v.binary);free(f.binary);ralloc_free(vs);ralloc_free(fs);
 glsl_type_singleton_decref();
 if(status){free(out->code);free(out->coefficients);memset(out,0,sizeof(*out));}
 return status;
}
void scarlet_agx_result_free(struct compiler_result *out) {
 free(out->code);free(out->coefficients);memset(out,0,sizeof(*out));
}
