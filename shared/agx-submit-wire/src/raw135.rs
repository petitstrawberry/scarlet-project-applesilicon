// SPDX-License-Identifier: GPL-2.0-only OR MIT
// G13 135 raw layout port from AsahiLinux/linux 94fb23346d522edf53722357c426a3e58030beea.
// U64 and GPU pointers have alignment ONE; these types must not gain Rust u64 fields.
use crate::{Le32, Le64};

#[derive(Debug)]
#[repr(C)]
pub struct JobMeta {
    pub unk_0: u16,
    pub unk_2: u8,
    pub no_preemption: u8,
    pub stamp: Le64,
    pub fw_stamp: Le64,
    pub stamp_value: u32,
    pub stamp_slot: u32,
    pub evctl_index: u32,
    pub flush_stamps: u32,
    pub uuid: u32,
    pub event_seq: u32,
}

#[derive(Debug)]
#[repr(C)]
pub struct EncoderParams {
    pub unk_8: u32,
    pub sync_grow: u32,
    pub unk_10: u32,
    pub encoder_id: u32,
    pub unk_18: u32,
    pub unk_mask: u32,
    pub sampler_array: Le64,
    pub sampler_count: u32,
    pub sampler_max: u32,
}

#[derive(Debug)]
#[repr(C)]
pub struct TimestampPointers {
    pub start_addr: Le64,
    pub end_addr: Le64,
}

#[derive(Debug)]
#[repr(C)]
pub struct ComputeJobParameters1 {
    pub preempt_buf1: Le64,
    pub cdm_ctrl_stream_base: Le64,
    pub preempt_buf2: Le64,
    pub preempt_buf3: Le64,
    pub preempt_buf4: Le64,
    pub preempt_buf5: Le64,
    pub usc_exec_base_cp: Le64,
    pub unk_38: Le64,
    pub helper_program: u32,
    pub unk_44: u32,
    pub helper_arg: Le64,
    pub helper_cfg: u32,
    pub unk_54: u32,
    pub unk_58: u32,
    pub unk_5c: u32,
    pub iogpu_unk_40: u32,
    pub __pad: [u8; 0xfc],
}

#[derive(Debug)]
#[repr(C)]
pub struct ComputeJobParameters2 {
    pub unk_0_0: u32,
    pub unk_0: [u8; 0x24],
    pub preempt_buf1: Le64,
    pub cdm_ctrl_stream_end: Le64,
    pub unk_34: [u8; 0x20],
    pub unk_g14x: u32,
    pub unk_58: u32,
}

#[derive(Debug)]
#[repr(C)]
pub struct RunCompute {
    pub tag: u32,
    pub counter: Le64,
    pub unk_4: u32,
    pub vm_slot: u32,
    pub notifier: Le64,
    pub unk_pointee: u32,
    pub __pad0: [u8; 0x50],
    pub job_params1: ComputeJobParameters1,
    pub __pad1: [u8; 0x20],
    pub microsequence: Le64,
    pub microsequence_size: u32,
    pub job_params2: ComputeJobParameters2,
    pub encoder_params: EncoderParams,
    pub meta: JobMeta,
    pub command_time: Le64,
    pub timestamp_pointers: TimestampPointers,
    pub user_timestamp_pointers: TimestampPointers,
    pub client_sequence: u8,
    pub pad_2d1: [u8; 3],
    pub unk_2d4: u32,
    pub unk_2d8: u8,
    pub context_store_req: Le64,
    pub context_store_compl: Le64,
    pub unk_2e9: [u8; 0x14],
    pub unk_flag: Le32,
    pub unk_pad: [u8; 0x10],
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct BackgroundProgram {
    pub rsrc_spec: Le64,
    pub address: Le64,
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct EotProgram {
    pub unk_0: Le64,
    pub unk_8: u32,
    pub rsrc_spec: u32,
    pub unk_10: u32,
    pub address: u32,
    pub unk_18: u32,
    pub unk_1c_padding: u32,
}

#[derive(Debug)]
#[repr(C)]
pub struct ArrayAddr {
    pub ptr: Le64,
    pub unk_padding: Le64,
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct AuxFBInfo {
    pub isp_ctl: u32,
    pub unk2: u32,
    pub width: u32,
    pub height: u32,
    pub unk3: Le64,
}

#[derive(Debug)]
#[repr(C)]
pub struct FragmentJobParameters1 {
    pub utile_config: u32,
    pub unk_4: u32,
    pub bg: BackgroundProgram,
    pub ppp_multisamplectl: Le64,
    pub isp_scissor_base: Le64,
    pub isp_dbias_base: Le64,
    pub aux_fb_info: AuxFBInfo,
    pub isp_zls_pixels: Le64,
    pub isp_oclqry_base: Le64,
    pub zls_ctrl: Le64,
    pub z_load: Le64,
    pub z_store: Le64,
    pub s_load: Le64,
    pub s_store: Le64,
    pub z_load_stride: Le64,
    pub z_store_stride: Le64,
    pub s_load_stride: Le64,
    pub s_store_stride: Le64,
    pub z_load_comp: Le64,
    pub z_load_comp_stride: Le64,
    pub z_store_comp: Le64,
    pub z_store_comp_stride: Le64,
    pub s_load_comp: Le64,
    pub s_load_comp_stride: Le64,
    pub s_store_comp: Le64,
    pub s_store_comp_stride: Le64,
    pub tvb_tilemap: Le64,
    pub tvb_layermeta: Le64,
    pub mtile_stride_dwords: Le64,
    pub tvb_heapmeta: Le64,
    pub tile_config: Le64,
    pub aux_fb: Le64,
    pub unk_108: [Le64; 0x6],
    pub usc_exec_base_isp: Le64,
    pub unk_140: Le64,
    pub helper_program: u32,
    pub unk_14c: u32,
    pub helper_arg: Le64,
    pub unk_158: Le64,
    pub unk_160: Le64,
    pub __pad: [u8; 0x1d8],
}

#[derive(Debug)]
#[repr(C)]
pub struct FragmentJobParameters2 {
    pub eot_rsrc_spec: u32,
    pub eot_usc: u32,
    pub unk_8: u32,
    pub unk_c: u32,
    pub isp_merge_upper_x: u32,
    pub isp_merge_upper_y: u32,
    pub unk_18: Le64,
    pub utiles_per_mtile_y: u16,
    pub utiles_per_mtile_x: u16,
    pub unk_24: u32,
    pub tile_counts: u32,
    pub tib_blocks: u32,
    pub isp_bgobjdepth: u32,
    pub isp_bgobjvals: u32,
    pub unk_38: u32,
    pub unk_3c: u32,
    pub helper_cfg: u32,
    pub __pad: [u8; 0xac],
}

#[derive(Debug)]
#[repr(C)]
pub struct FragmentJobParameters3 {
    pub isp_dbias_base: ArrayAddr,
    pub isp_scissor_base: ArrayAddr,
    pub isp_oclqry_base: Le64,
    pub unk_118: Le64,
    pub unk_120: [Le64; 0x25],
    pub unk_partial_bg: BackgroundProgram,
    pub unk_258: Le64,
    pub unk_260: Le64,
    pub unk_268: Le64,
    pub unk_270: Le64,
    pub partial_bg: BackgroundProgram,
    pub zls_ctrl: Le64,
    pub unk_290: Le64,
    pub z_load: Le64,
    pub z_partial_stride: Le64,
    pub z_partial_comp_stride: Le64,
    pub z_store: Le64,
    pub z_partial: Le64,
    pub z_partial_comp: Le64,
    pub s_load: Le64,
    pub s_partial_stride: Le64,
    pub s_partial_comp_stride: Le64,
    pub s_store: Le64,
    pub s_partial: Le64,
    pub s_partial_comp: Le64,
    pub unk_2f8: [Le64; 2],
    pub tib_blocks: u32,
    pub unk_30c: u32,
    pub aux_fb_info: AuxFBInfo,
    pub tile_config: Le64,
    pub unk_328_padding: [u8; 0x8],
    pub unk_partial_eot: EotProgram,
    pub partial_eot: EotProgram,
    pub isp_bgobjdepth: u32,
    pub isp_bgobjvals: u32,
    pub sample_size: u32,
    pub unk_37c: u32,
    pub unk_380: Le64,
    pub unk_388: Le64,
    pub unk_390_0: Le64,
    pub isp_zls_pixels: Le64,
}

#[derive(Debug)]
#[repr(C)]
pub struct RunFragment {
    pub tag: u32,
    pub counter: Le64,
    pub vm_slot: u32,
    pub unk_8: u32,
    pub microsequence: Le64,
    pub microsequence_size: u32,
    pub notifier: Le64,
    pub buffer: Le64,
    pub scene: Le64,
    pub unk_buffer_buf: Le64,
    pub tvb_tilemap: Le64,
    pub ppp_multisamplectl: Le64,
    pub samples: u32,
    pub tiles_per_mtile_y: u16,
    pub tiles_per_mtile_x: u16,
    pub unk_50: Le64,
    pub unk_58: Le64,
    pub isp_merge_upper_x: u32,
    pub isp_merge_upper_y: u32,
    pub unk_68: Le64,
    pub tile_count: Le64,
    pub job_params1: FragmentJobParameters1,
    pub job_params2: FragmentJobParameters2,
    pub job_params3: FragmentJobParameters3,
    pub unk_758_flag: u32,
    pub unk_75c_flag: u32,
    pub unk_buf: [u8; 0x110],
    pub busy_flag: u32,
    pub tvb_overflow_count: u32,
    pub unk_878: u32,
    pub encoder_params: EncoderParams,
    pub process_empty_tiles: u32,
    pub no_clear_pipeline_textures: u32,
    pub msaa_zs: u32,
    pub unk_pointee: u32,
    pub unk_v13_3: u32,
    pub meta: JobMeta,
    pub unk_after_meta: u32,
    pub unk_buf_0: Le64,
    pub unk_buf_8: Le64,
    pub unk_buf_10: Le64,
    pub command_time: Le64,
    pub timestamp_pointers: TimestampPointers,
    pub user_timestamp_pointers: TimestampPointers,
    pub client_sequence: u8,
    pub pad_925: [u8; 3],
    pub unk_928: u32,
    pub unk_92c: u8,
    pub unk_ts: Le64,
    pub unk_92d_8: [u8; 0x1b],
}

#[derive(Debug)]
#[repr(C)]
pub struct TilingParameters {
    pub rgn_size: u32,
    pub unk_4: u32,
    pub ppp_ctrl: u32,
    pub x_max: u16,
    pub y_max: u16,
    pub te_screen: u32,
    pub te_mtile1: u32,
    pub te_mtile2: u32,
    pub tiles_per_mtile: u32,
    pub tpc_stride: u32,
    pub unk_24: u32,
    pub unk_28: u32,
    pub helper_cfg: u32,
    pub __pad: [u8; 0x70],
}

#[derive(Debug)]
#[repr(C)]
pub struct VertexJobParameters1 {
    pub unk_0: Le64,
    pub unk_8: u32,
    pub unk_c: u32,
    pub tvb_tilemap: Le64,
    pub tvb_cluster_tilemaps: Le64,
    pub tpc: Le64,
    pub tvb_heapmeta: Le64,
    pub iogpu_unk_54: Le64,
    pub iogpu_unk_56: Le64,
    pub tvb_cluster_meta1: Le64,
    pub utile_config: u32,
    pub unk_4c: u32,
    pub ppp_multisamplectl: Le64,
    pub tvb_layermeta: Le64,
    pub tvb_cluster_layermeta: Le64,
    pub core_mask: [u32; 2],
    pub preempt_buf1: Le64,
    pub preempt_buf2: Le64,
    pub unk_80: Le64,
    pub preempt_buf3: Le64,
    pub vdm_ctrl_stream_base: Le64,
    pub tvb_cluster_meta2: Le64,
    pub tvb_cluster_meta3: Le64,
    pub tiling_control: u32,
    pub unk_ac: u32,
    pub unk_b0: [Le64; 6],
    pub usc_exec_base_ta: Le64,
    pub tvb_cluster_meta4: Le64,
    pub unk_f0: Le64,
    pub unk_f8: Le64,
    pub helper_program: u32,
    pub unk_104: u32,
    pub helper_arg: Le64,
    pub unk_110: Le64,
    pub unk_118: u32,
    pub __pad: [u8; 0x268],
}

#[derive(Debug)]
#[repr(C)]
pub struct VertexJobParameters2 {
    pub unk_480: [u32; 4],
    pub unk_498: Le64,
    pub unk_4a0: u32,
    pub preempt_buf1: Le64,
    pub unk_4ac: u32,
    pub unk_4b0: Le64,
    pub unk_4b8: u32,
    pub unk_4bc: Le64,
    pub unk_4c4_padding: [u8; 0x48],
    pub unk_50c: u32,
    pub unk_510: Le64,
    pub unk_518: Le64,
    pub unk_520: Le64,
}

#[derive(Debug)]
#[repr(C)]
pub struct RunVertex {
    pub tag: u32,
    pub counter: Le64,
    pub vm_slot: u32,
    pub unk_8: u32,
    pub notifier: Le64,
    pub buffer_slot: u32,
    pub unk_1c: u32,
    pub buffer: Le64,
    pub scene: Le64,
    pub unk_buffer_buf: Le64,
    pub unk_34: u32,
    pub job_params1: VertexJobParameters1,
    pub tiling_params: TilingParameters,
    pub tpc: Le64,
    pub tpc_size: Le64,
    pub microsequence: Le64,
    pub microsequence_size: u32,
    pub fragment_stamp_slot: u32,
    pub fragment_stamp_value: u32,
    pub unk_pointee: u32,
    pub unk_pad: u32,
    pub job_params2: VertexJobParameters2,
    pub encoder_params: EncoderParams,
    pub unk_55c: u32,
    pub unk_560: u32,
    pub sync_grow: u32,
    pub unk_568: u32,
    pub uses_scratch: u32,
    pub meta: JobMeta,
    pub unk_after_meta: u32,
    pub unk_buf_0: Le64,
    pub unk_buf_8: Le64,
    pub unk_buf_10: Le64,
    pub command_time: Le64,
    pub timestamp_pointers: TimestampPointers,
    pub user_timestamp_pointers: TimestampPointers,
    pub client_sequence: u8,
    pub pad_5d5: [u8; 3],
    pub unk_5d8: u32,
    pub unk_5dc: u8,
    pub unk_ts: Le64,
    pub unk_5dd_8: [u8; 0x1b],
}

#[derive(Debug)]
#[repr(C)]
pub struct BufferBlockControl {
    pub total: u32,
    pub wptr: u32,
    pub unk: u32,
    pub pad: [u8; 0x34],
}

#[derive(Debug)]
#[repr(C)]
pub struct BufferCounter {
    pub count: u32,
    pub __pad: [u8; 0x3c],
}

#[derive(Debug)]
#[repr(C)]
pub struct BufferStats {
    pub max_pages: u32,
    pub max_b: u32,
    pub overflow_count: u32,
    pub gpu_c: u32,
    pub __pad0: [u8; 0x10],
    pub reset: u32,
    pub __pad1: [u8; 0x1c],
}

#[derive(Debug)]
#[repr(C)]
pub struct BufferInfo {
    pub gpu_counter: u32,
    pub unk_4: u32,
    pub last_id: i32,
    pub cur_id: i32,
    pub unk_10: u32,
    pub gpu_counter2: u32,
    pub unk_18: u32,
    pub page_list: Le64,
    pub page_list_size: u32,
    pub page_count: u32,
    pub max_blocks: u32,
    pub block_count: u32,
    pub unk_38: u32,
    pub block_list: Le64,
    pub block_ctl: Le64,
    pub last_page: u32,
    pub gpu_page_ptr1: u32,
    pub gpu_page_ptr2: u32,
    pub unk_58: u32,
    pub block_size: u32,
    pub unk_60: Le64,
    pub counter: Le64,
    pub unk_70: u32,
    pub unk_74: u32,
    pub unk_78: u32,
    pub unk_7c: u32,
    pub unk_80: u32,
    pub max_pages: u32,
    pub max_pages_nomemless: u32,
    pub unk_8c: u32,
    pub unk_90: [u8; 0x30],
}

#[derive(Debug)]
#[repr(C)]
pub struct BufferScene {
    pub pass_page_count: u32,
    pub unk_4: u32,
    pub unk_8: Le64,
    pub unk_10: Le64,
    pub user_buffer: Le64,
    pub unk_20: u32,
    pub unk_28: Le64,
    pub stats: Le64,
    pub total_page_count: u32,
    pub unk_30: Le64,
    pub unk_38: Le64,
}

#[derive(Debug)]
#[repr(C)]
pub struct BufferInitBuffer {
    pub tag: u32,
    pub vm_slot: u32,
    pub buffer_slot: u32,
    pub unk_c: u32,
    pub block_count: u32,
    pub buffer: Le64,
    pub stamp_value: u32,
}
