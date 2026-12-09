// SPDX-License-Identifier: MIT
//! Cold graphics compiler output ABI. Offsets refer to the uploaded code
//! buffer, never to userspace-chosen GPU virtual addresses. Packed state words
//! are produced by pinned Mesa's XML packer, not by shader source reflection.
pub const GRAPHICS_ABI_VERSION: u32 = 1;
pub const CODE_ALIGNMENT: u32 = 128;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShaderCode {
    pub offset: u32,
    pub size: u32,
    /// Relative to `offset` (Mesa agx_shader_info.main_offset).
    pub main_offset: u32,
    pub main_size: u32,
    pub nr_gprs: u16,
    pub push_count: u16,
    pub nr_preamble_gprs: u16,
    pub reserved: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GraphicsMetadata {
    pub abi_version: u32,
    pub code_size: u32,
    pub vertex: ShaderCode,
    pub fragment: ShaderCode,
    /// VDM_STATE_VERTEX_OUTPUTS is exactly one 32-bit word.
    pub uvs_vdm: u32,
    pub uvs_osel: u32,
    pub uvs_size: u32,
    pub uvs_user_size: u32,
    pub fragment_osel: u32,
    /// Shader-dependent part, to merge with rasterizer/depth state.
    pub fragment_control: u32,
    pub varying_counts_32: u32,
    pub varying_counts_16: u32,
    pub cf_binding_count: u32,
    pub cf_register_count: u32,
    /// Bytes in the separately owned Mesa CF header + binding table.
    pub cf_size: u32,
    /// USC_FRAGMENT_PROPERTIES packed by Mesa; ordinary API FS only.
    pub fragment_properties: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationError {
    Version,
    CodeRange,
    Unsupported,
    Uvs,
    Coefficients,
}

impl GraphicsMetadata {
    /// Validate ABI1: monolithic VS/FS, no resources/preamble/scratch, ordinary
    /// opaque RT0, no special outputs or fragment-position Z. CF records are
    /// XML values only, containing no addresses. The caller separately owns
    /// and validates the GPU executable Buffer and its generation.
    pub fn validate(&self, code_len: usize, coefficients: &[u8]) -> Result<(), ValidationError> {
        use ValidationError::*;
        if self.abi_version != GRAPHICS_ABI_VERSION {
            return Err(Version);
        }
        if code_len != self.code_size as usize || code_len == 0 || code_len > 2 * 1024 * 1024 {
            return Err(CodeRange);
        }
        for s in [&self.vertex, &self.fragment] {
            if s.offset % CODE_ALIGNMENT != 0
                || s.size == 0
                || s.size > 1024 * 1024
                || s.offset
                    .checked_add(s.size)
                    .is_none_or(|n| n > self.code_size)
                || s.main_offset != 0
                || s.main_size == 0
                || s.main_size > s.size
            {
                return Err(CodeRange);
            }
            if s.nr_gprs == 0
                || s.nr_gprs > 256
                || s.push_count != 0
                || s.nr_preamble_gprs != 0
                || s.reserved != 0
            {
                return Err(Unsupported);
            }
        }
        let v_end = self.vertex.offset + self.vertex.size;
        let f_end = self.fragment.offset + self.fragment.size;
        if self.vertex.offset < f_end && self.fragment.offset < v_end {
            return Err(CodeRange);
        }
        if self.uvs_osel != 0
            || self.uvs_size < 4
            || self.uvs_size > 64
            || self.uvs_user_size != self.uvs_size - 4
            || self.uvs_vdm != self.uvs_size | (self.uvs_size << 8)
            || self.varying_counts_16 != 0
            || self.varying_counts_32 & 0xff00_0000 != 0
        {
            return Err(Uvs);
        }
        let counts = self.varying_counts_32;
        if (counts & 255) + ((counts >> 8) & 255) + ((counts >> 16) & 255) != self.uvs_user_size {
            return Err(Uvs);
        }
        if self.fragment_control != 0x200
            || self.fragment_properties != 0x2_f358
            || self.fragment_osel
                != if self.cf_binding_count > 0 {
                    1 << 16
                } else {
                    0
                }
        {
            return Err(Unsupported);
        }
        if coefficients.len() != self.cf_size as usize
            || self.cf_size > 256
            || self.cf_binding_count > 16
            || self.cf_register_count > 64
        {
            return Err(Coefficients);
        }
        if self.cf_binding_count == 0 {
            return if coefficients.is_empty() && self.cf_register_count == 0 {
                Ok(())
            } else {
                Err(Coefficients)
            };
        }
        if coefficients.len() != 4 + self.cf_binding_count as usize * 4
            || self.cf_register_count == 0
        {
            return Err(Coefficients);
        }
        let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if word(&coefficients[..4]) != (1 + self.uvs_user_size) | (self.cf_register_count << 8) {
            return Err(Coefficients);
        }
        let mut used = 0u64;
        for bytes in coefficients[4..].chunks_exact(4) {
            let w = word(bytes);
            let count = (w & 3) + 1;
            let shade = (w >> 2) & 7;
            let source = (w >> 5) & 7;
            let slot = (w >> 8) & 255;
            let base = (w >> 16) & 255;
            // Only varying-source bindings. Slot zero is the implicit RHW
            // coefficient and MUST remain one linear-interpolated component.
            if w >> 24 != 0
                || source != 0
                || !matches!(shade, 0 | 2 | 3 | 6 | 7)
                || base + count > self.cf_register_count
                || slot + count > 1 + self.uvs_user_size
                || (slot == 0 && (count != 1 || shade != 3))
            {
                return Err(Coefficients);
            }
            let mask = ((1u64 << count) - 1) << base;
            if used & mask != 0 {
                return Err(Coefficients);
            }
            used |= mask;
        }
        if used != u64::MAX >> (64 - self.cf_register_count) {
            return Err(Coefficients);
        }
        Ok(())
    }
}
