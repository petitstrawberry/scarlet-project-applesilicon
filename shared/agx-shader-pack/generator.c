/*
 * Copyright 2022 Alyssa Rosenzweig
 * Copyright 2021 Alyssa Rosenzweig
 * Copyright 2019-2020 Collabora, Ltd.
 * Copyright 2014-2017 Broadcom
 * Copyright 2010 Red Hat Inc.
 * Copyright 2026 Scarlet contributors
 * SPDX-License-Identifier: MIT
 *
 * Pure BG/EOT NIR builder adapted from Mesa agx_bg_eot.c at the pinned
 * revision. USC/descriptor construction follows agx_state.c. No BO/DRM/device
 * calls.
 */
#include "agx_compile.h"
#include "agx_nir.h"
#include "agx_nir_texture.h"
#include "agx_tilebuffer.h"
#include "agx_usc.h"
#include "asahi/isa/disasm.h"
#include "layout.h"
#include "nir.h"
#include "nir_builder.h"
#include "nir_builder_opcodes.h"
#include "util/format/u_format.h"
#include <errno.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define MESA_REV "335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb"
#define SHADER_OFFSET 0x10000u
#define CLEAR_GPU 0x1500008000ull
#define TEXTURE_GPU 0x1500010000ull
#define SAMPLER_GPU 0x1500011000ull
#define PBE_GPU 0x1500012000ull
#define IMAGE_GPU 0x1500100000ull

enum variant { BG_CLEAR, BG_LOAD, EOT_STORE };
static const char *names[] = {"bg_clear", "bg_load", "eot_store"};

static void die(const char *message) {
  fprintf(stderr, "agx-shader-pack: %s\n", message);
  exit(1);
}
static FILE *open_output(const char *dir, const char *name,
                         const char *suffix) {
  char path[4096];
  if (snprintf(path, sizeof(path), "%s/%s%s", dir, name, suffix) >=
      (int)sizeof(path))
    die("output path too long");
  FILE *f = fopen(path, "wb");
  if (!f) {
    perror(path);
    exit(1);
  }
  return f;
}
static void finish(FILE *f) {
  if (fclose(f))
    die("cannot close output");
}
static void hex(FILE *f, const void *data, size_t size) {
  const uint8_t *bytes = data;
  fputc('"', f);
  for (size_t i = 0; i < size; i++)
    fprintf(f, "%02x", bytes[i]);
  fputc('"', f);
}

/* Same fixed RT0, one-sample/layer semantics as agx_build_background_shader. */
static nir_shader *build_background(enum variant v) {
  nir_builder b = nir_builder_init_simple_shader(
      MESA_SHADER_FRAGMENT, &agx_nir_options, "%s", names[v]);
  b.shader->info.fs.untyped_color_outputs = true;
  nir_def *value;
  if (v == BG_CLEAR) {
    value = nir_load_preamble(&b, 4, 32, 4);
  } else {
    value = nir_txf(&b, nir_load_pixel_coord(&b), .texture_index = 0,
                    .dim = GLSL_SAMPLER_DIM_2D, .is_array = false,
                    .dest_type = nir_type_uint32,
                    .backend_flags = AGX_TEXTURE_FLAG_NO_CLAMP);
  }
  nir_store_output(&b, value, nir_imm_int(&b, 0), .write_mask = 0xf,
                   .src_type = nir_type_uint32,
                   .io_semantics.location = FRAG_RESULT_DATA0,
                   .io_semantics.num_slots = 1);
  b.shader->info.outputs_written |= BITFIELD64_BIT(FRAG_RESULT_DATA0);
  return b.shader;
}
static nir_shader *build_eot(struct agx_tilebuffer_layout *tib) {
  nir_builder b = nir_builder_init_simple_shader(MESA_SHADER_COMPUTE,
                                                 &agx_nir_options, "eot_store");
  nir_image_store_block_agx(
      &b, nir_imm_intN_t(&b, 0, 16),
      nir_imm_int(&b, agx_tilebuffer_offset_B(tib, 0)), nir_undef(&b, 1, 16),
      .format = agx_tilebuffer_physical_format(tib, 0),
      .image_dim = GLSL_SAMPLER_DIM_2D, .image_array = false);
  return b.shader;
}
static bool lower_tex_handle_to_u0(nir_builder *b, nir_intrinsic_instr *intr,
                                   void *data) {
  (void)data;
  if (intr->intrinsic != nir_intrinsic_load_texture_handle_agx)
    return false;
  b->cursor = nir_instr_remove(&intr->instr);
  nir_def_rewrite_uses(
      &intr->def, nir_bindless_image_agx(
                      b, nir_imul_imm(b, intr->src[0].ssa, 24), .desc_set = 0));
  return true;
}
static struct agx_shader_part compile(enum variant v,
                                      struct agx_tilebuffer_layout *tib) {
  nir_shader *s = v == EOT_STORE ? build_eot(tib) : build_background(v);
  struct agx_shader_key key = {.reserved_preamble = v == BG_CLEAR ? 12 : 0};
  if (v != EOT_STORE)
    key.fs.ignore_tib_dependencies = true;
  agx_nir_lower_texture(s);
  agx_preprocess_nir(s);
  if (v != EOT_STORE) {
    unsigned bindless_base = 0;
    NIR_PASS(_, s, agx_nir_lower_tilebuffer, tib, NULL, &bindless_base, NULL,
             NULL);
    NIR_PASS(_, s, agx_nir_lower_monolithic_msaa, tib->nr_samples);
    NIR_PASS(_, s, agx_nir_lower_multisampled_image_store);
    NIR_PASS(_, s, agx_nir_lower_texture);
    NIR_PASS(_, s, nir_shader_intrinsics_pass, lower_tex_handle_to_u0,
             nir_metadata_control_flow, NULL);
  }
  nir_validate_shader(s, "SGFX internal shader before AGX compiler");
  struct agx_shader_part result = {0};
  agx_compile_shader_nir(s, &key, &result);
  ralloc_free(s);
  const struct agx_shader_info *i = &result.info;
  if (!i->binary_size || i->binary_size > 65536 ||
      i->main_offset >= i->binary_size ||
      i->main_size > i->binary_size - i->main_offset ||
      (i->has_preamble && i->preamble_offset >= i->binary_size) ||
      i->scratch_size || i->preamble_scratch_size || i->rodata.size_16)
    die("unsupported/invalid compiler output (size, scratch or rodata)");
  return result;
}

static void descriptor_oracles(FILE *f, uint32_t width, uint32_t height,
                               uint32_t pitch, uint64_t image_gpu) {
  struct ail_layout layout = {.width_px = width,
                              .height_px = height,
                              .depth_px = 1,
                              .levels = 1,
                              .sample_count_sa = 1,
                              .format = PIPE_FORMAT_B8G8R8A8_UNORM,
                              .tiling = AIL_TILING_LINEAR,
                              .renderable = true,
                              .writeable_image = true,
                              .linear_stride_B = pitch};
  ail_make_miptree(&layout);
  unsigned stride = ail_get_linear_stride_B(&layout, 0);
  struct agx_pbe_packed pbe;
  agx_pack(&pbe, PBE, cfg) {
    cfg.dimension = AGX_TEXTURE_DIMENSION_2D;
    cfg.layout = AGX_LAYOUT_LINEAR;
    cfg.channels = ail_pixel_format[layout.format].channels;
    cfg.type = ail_pixel_format[layout.format].type;
    cfg.swizzle_r = 2;
    cfg.swizzle_g = 1;
    cfg.swizzle_b = 0;
    cfg.swizzle_a = 3;
    cfg.width = width;
    cfg.height = height;
    cfg.buffer = image_gpu;
    cfg.level = 0;
    cfg.layers = 1;
    cfg.levels = 1;
    cfg.stride = stride - 4;
  }
  struct agx_texture_packed texture;
  agx_pack(&texture, TEXTURE, cfg) {
    cfg.dimension = AGX_TEXTURE_DIMENSION_2D;
    cfg.layout = AGX_LAYOUT_LINEAR;
    cfg.channels = ail_pixel_format[layout.format].channels;
    cfg.type = ail_pixel_format[layout.format].type;
    cfg.swizzle_r = AGX_CHANNEL_B;
    cfg.swizzle_g = AGX_CHANNEL_G;
    cfg.swizzle_b = AGX_CHANNEL_R;
    cfg.swizzle_a = AGX_CHANNEL_A;
    cfg.width = width;
    cfg.height = height;
    cfg.first_level = 0;
    cfg.last_level = 0;
    cfg.address = image_gpu;
    cfg.depth = 1;
    cfg.stride = stride - 16;
  }
  struct agx_sampler_packed sampler;
  agx_pack(&sampler, SAMPLER, cfg) {
    cfg.minimum_lod = 0;
    cfg.maximum_lod = INFINITY;
    cfg.magnify = AGX_FILTER_LINEAR;
    cfg.minify = AGX_FILTER_NEAREST;
    cfg.mip_filter = AGX_MIP_FILTER_NONE;
    cfg.wrap_s = AGX_WRAP_CLAMP_TO_EDGE;
    cfg.wrap_t = AGX_WRAP_CLAMP_TO_EDGE;
    cfg.wrap_r = AGX_WRAP_CLAMP_TO_EDGE;
    cfg.pixel_coordinates = true;
    cfg.compare_func = AGX_COMPARE_FUNC_ALWAYS;
  }
  fprintf(f,
          "\"image\":{\"gpu_va\":%llu,\"width\":%u,\"height\":%u,\"stride\":%u,"
          "\"size\":%llu,\"pbe\":",
          (unsigned long long)image_gpu, width, height, stride,
          (unsigned long long)layout.size_B);
  hex(f, &pbe, sizeof(pbe));
  fprintf(f, ",\"texture\":");
  hex(f, &texture, sizeof(texture));
  fprintf(f, ",\"sampler\":");
  hex(f, &sampler, sizeof(sampler));
  fprintf(f, "},\n");
}
static void program_oracle(FILE *f, enum variant v, struct agx_shader_part *p,
                           struct agx_tilebuffer_layout *tib,
                           uint32_t shader_offset, uint64_t clear_gpu,
                           uint64_t texture_gpu, uint64_t sampler_gpu,
                           uint64_t pbe_gpu) {
  uint8_t bytes[128] = {0};
  struct agx_usc_builder b = agx_usc_builder(bytes, sizeof(bytes));
  if (v == BG_CLEAR)
    agx_usc_uniform(&b, 4, 8, clear_gpu);
  if (v == BG_LOAD) {
    agx_usc_pack(&b, TEXTURE, cfg) {
      cfg.start = 0;
      cfg.count = 1;
      cfg.buffer = texture_gpu;
    }
    agx_usc_pack(&b, SAMPLER, cfg) {
      cfg.start = 0;
      cfg.count = 1;
      cfg.buffer = sampler_gpu;
    }
  }
  if (v == EOT_STORE) {
    agx_usc_pack(&b, TEXTURE, cfg) {
      cfg.start = 0;
      cfg.count = 1;
      cfg.buffer = pbe_gpu;
    }
  }
  agx_usc_push_packed(&b, SHARED, &tib->usc);
  agx_usc_pack(&b, SHADER, cfg) {
    cfg.code = shader_offset + p->info.main_offset;
    cfg.unk_2 = 0;
  }
  agx_usc_pack(&b, REGISTERS, cfg) { cfg.register_count = p->info.nr_gprs; }
  if (p->info.has_preamble) {
    agx_usc_pack(&b, PRESHADER, cfg) {
      cfg.code = shader_offset + p->info.preamble_offset;
    }
  } else {
    agx_usc_pack(&b, NO_PRESHADER, cfg);
  }
  struct agx_counts_packed counts;
  agx_pack(&counts, COUNTS, cfg) {
    cfg.uniform_register_count = p->info.push_count;
    cfg.preshader_register_count = p->info.nr_preamble_gprs;
    cfg.texture_state_register_count = v == BG_CLEAR ? 0 : 1;
    cfg.sampler_state_register_count =
        v == BG_LOAD ? AGX_SAMPLER_STATES_4_COMPACT : AGX_SAMPLER_STATES_0;
    if (v != EOT_STORE)
      cfg.unknown = 0xffff;
  }
  fprintf(f,
          "{\"name\":\"%s\",\"shader_offset\":%u,\"clear_gpu\":%llu,\"texture_"
          "gpu\":%llu,\"sampler_gpu\":%llu,\"pbe_gpu\":%llu,\"counts\":",
          names[v], shader_offset, (unsigned long long)clear_gpu,
          (unsigned long long)texture_gpu, (unsigned long long)sampler_gpu,
          (unsigned long long)pbe_gpu);
  hex(f, &counts, sizeof(counts));
  fprintf(f, ",\"usc\":");
  hex(f, bytes, b.head - bytes);
  fputc('}', f);
}

/* Independent fixture producer: actual Mesa packer, no Rust encoder or copied
 * packet literals. Exercise high window offsets, addresses and pitch fields. */
static void resident_oracles(const char *dir,
                             struct agx_shader_part compiled[3],
                             struct agx_tilebuffer_layout *tib) {
  const struct {
    uint64_t base, resident, image;
    uint32_t width, height, pitch;
  } cases[] = {
      {0x1100000000ull, 0x1100010000ull, IMAGE_GPU, 67, 35, 384},
      {0x7e00000000ull, 0x7efffffc00ull, 0x1234567800ull, 16384, 3, 65536},
      {0x1200000000ull, 0x1201234500ull, 0x21230ull, 1, 1, 16},
      {0x1100000000ull, 0x1100123400ull, 0x756789ab00ull, 8193, 1, 0x200000},
  };
  FILE *f = open_output(dir, "resident_oracle", ".json");
  fprintf(f, "{\"schema\":1,\"mesa_rev\":\"%s\",\"cases\":[\n", MESA_REV);
  for (unsigned c = 0; c < ARRAY_SIZE(cases); c++) {
    fprintf(f, "{\"usc_base\":%llu,\"resident_gpu\":%llu,",
            (unsigned long long)cases[c].base,
            (unsigned long long)cases[c].resident);
    descriptor_oracles(f, cases[c].width, cases[c].height, cases[c].pitch,
                       cases[c].image);
    fprintf(f, "\"programs\":[\n");
    for (enum variant v = BG_CLEAR; v <= EOT_STORE; v++) {
      program_oracle(f, v, &compiled[v], tib,
                     (uint32_t)(cases[c].resident - cases[c].base) + (v * 128),
                     cases[c].resident + 0x2c0, cases[c].resident + 0x240,
                     cases[c].resident + 0x280, cases[c].resident + 0x300);
      if (v != EOT_STORE)
        fputs(",\n", f);
    }
    fputs("]}", f);
    if (c + 1 < ARRAY_SIZE(cases))
      fputs(",\n", f);
  }
  fputs("\n]}\n", f);
  finish(f);
}

int main(int argc, char **argv) {
  if (argc != 2)
    die("usage: sgfx_agx_compile OUT_DIRECTORY");
  glsl_type_singleton_init_or_ref();
  enum pipe_format formats[8] = {PIPE_FORMAT_B8G8R8A8_UNORM};
  struct agx_tilebuffer_layout tib =
      agx_build_tilebuffer_layout(formats, 1, 1, false);
  if (tib.sample_size_B != 8 || tib.tile_size != 1024 || tib.spilled[0])
    die("unexpected BGRA8 tilebuffer");
  FILE *meta = open_output(argv[1], "metadata", ".json");
  FILE *oracle = open_output(argv[1], "oracle", ".json");
  fprintf(
      meta,
      "{\"schema\":1,\"mesa_rev\":\"%s\",\"target\":\"g13g\",\"format\":"
      "\"B8G8R8A8_UNORM\",\"sample_size\":8,\"samples\":1,\"layers\":1,\"utile_"
      "width\":32,\"utile_height\":32,\"tib_blocks\":4,\"programs\":[\n",
      MESA_REV);
  fprintf(oracle,
          "{\"schema\":1,\"mesa_rev\":\"%s\",\"shader_base\":73014444032,",
          MESA_REV);
  descriptor_oracles(oracle, 67, 35, 0, IMAGE_GPU);
  fprintf(oracle, "\"programs\":[\n");
  struct agx_shader_part compiled[3];
  for (enum variant v = BG_CLEAR; v <= EOT_STORE; v++) {
    compiled[v] = compile(v, &tib);
    struct agx_shader_part p = compiled[v];
    const struct agx_shader_info *i = &p.info;
    FILE *bin = open_output(argv[1], names[v], ".bin");
    if (fwrite(p.binary, 1, i->binary_size, bin) != i->binary_size)
      die("cannot write binary");
    finish(bin);
    FILE *dis = open_output(argv[1], names[v], ".disasm");
    if (agx2_disassemble(p.binary + i->main_offset, i->main_size, dis))
      die("compiler output failed Mesa disassembly");
    finish(dis);
    fprintf(meta,
            "{\"name\":\"%s\",\"stage\":\"%s\",\"binary_size\":%u,\"main_"
            "offset\":%u,\"main_size\":%u,\"has_preamble\":%s,\"preamble_"
            "offset\":%u,\"gprs\":%u,\"preamble_gprs\":%u,\"push_count\":%u,"
            "\"reserved_preamble\":%u,\"scratch_size\":%u,\"preamble_scratch_"
            "size\":%u,\"rodata_offset\":%u,\"rodata_size_16\":%u,\"rodata_"
            "base_uniform\":%u,\"uses_txf\":%s,\"shader_alignment\":128}",
            names[v], v == EOT_STORE ? "compute" : "fragment", i->binary_size,
            i->main_offset, i->main_size, i->has_preamble ? "true" : "false",
            i->preamble_offset, i->nr_gprs, i->nr_preamble_gprs, i->push_count,
            v == BG_CLEAR ? 12 : 0, i->scratch_size, i->preamble_scratch_size,
            i->rodata.offset, i->rodata.size_16, i->rodata.base_uniform,
            i->uses_txf ? "true" : "false");
    program_oracle(oracle, v, &p, &tib, SHADER_OFFSET, CLEAR_GPU, TEXTURE_GPU,
                   SAMPLER_GPU, PBE_GPU);
    if (v != EOT_STORE) {
      fputs(",\n", meta);
      fputs(",\n", oracle);
    }
  }
  fputs("\n]}\n", meta);
  fputs("\n]}\n", oracle);
  finish(meta);
  finish(oracle);
  resident_oracles(argv[1], compiled, &tib);
  for (unsigned v = 0; v < 3; v++)
    free(compiled[v].binary);
  glsl_type_singleton_decref();
  return 0;
}
