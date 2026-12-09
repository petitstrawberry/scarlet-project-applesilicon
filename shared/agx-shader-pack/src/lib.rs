// SPDX-License-Identifier: MIT
//! Source-compiled immutable M1 internal shaders. Compilation happens on the
//! host; no runtime allocation or copy is required to inspect these artifacts.
#![no_std]

pub mod resident;
pub mod draw;
pub mod draw_usc;
pub use resident::merge_upper_bits;

pub const SCHEMA: u32 = 1;
pub const MESA_REV: &str = "335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb";
pub const SAMPLE_SIZE: u8 = 8;
pub const TIB_BLOCKS: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Fragment,
    Compute,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    BackgroundClear,
    BackgroundLoad,
    EndOfTileStore,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub stage: Stage,
    pub binary_size: u32,
    pub main_offset: u32,
    pub main_size: u32,
    pub has_preamble: bool,
    pub preamble_offset: u32,
    pub gprs: u16,
    pub preamble_gprs: u16,
    pub push_count: u16,
    pub reserved_preamble: u16,
    pub scratch_size: u32,
    pub preamble_scratch_size: u32,
    pub rodata_offset: u32,
    pub rodata_size_16: u16,
    pub rodata_base_uniform: u16,
    pub uses_txf: bool,
    pub shader_alignment: u32,
}
#[derive(Debug)]
pub struct Program {
    pub kind: Kind,
    pub code: &'static [u8],
    pub metadata: Metadata,
    pub sha256: &'static str,
}
impl Program {
    pub fn validate(&self) -> bool {
        let m = self.metadata;
        m.binary_size as usize == self.code.len()
            && m.binary_size > 0
            && m.binary_size <= 65536
            && m.main_offset
                .checked_add(m.main_size)
                .is_some_and(|n| n <= m.binary_size)
            && m.main_offset < m.binary_size
            && (!m.has_preamble || m.preamble_offset < m.binary_size)
            && m.gprs > 0
            && m.scratch_size == 0
            && m.preamble_scratch_size == 0
            && m.rodata_size_16 == 0
            && m.shader_alignment == 128
    }
}
include!("../artifacts/programs.rs");
pub const PROGRAMS: [&Program; 3] = [&BG_CLEAR, &BG_LOAD, &EOT_STORE];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_source_compiled_programs_are_bounded() {
        for p in PROGRAMS {
            assert!(p.validate());
        }
    }
    #[test]
    fn clear_uniform_does_not_specialize_color() {
        assert_eq!(BG_CLEAR.metadata.reserved_preamble, 12);
        assert_eq!(BG_LOAD.metadata.reserved_preamble, 0);
        assert_eq!(EOT_STORE.metadata.stage, Stage::Compute);
    }
}
