// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! Native Draw admission record. Every pointer is a context capability plus a
//! checked byte offset; firmware packets and GPU addresses are kernel-owned.
use super::{
    CLEAR_OPCODE, CLEAR_PACKET_SIZE, CLEAR_PACKET_VERSION, ClearCommand, MAGIC, decode_clear,
    encode_clear,
};
use crate::Error;
pub use agx_shader_pack::draw::{GraphicsMetadata, ShaderCode};

pub const DRAW_PACKET_SIZE: usize = 512;
pub const DRAW_OPCODE: u16 = 2;
pub const MAX_COEFFICIENT_BYTES: usize = 256;
pub const MAX_CODE_BYTES: u64 = 64 << 20;
pub const MAX_DRAW_VERTICES: u32 = 1 << 24;

#[derive(Clone, Debug, PartialEq)]
pub struct DrawCommand {
    pub clear: ClearCommand,
    pub code_token: u64,
    pub code_offset: u64,
    pub code_length: u64,
    pub first_vertex: u32,
    pub vertex_count: u32,
    pub metadata: GraphicsMetadata,
    pub coefficients: [u8; MAX_COEFFICIENT_BYTES],
    pub coefficient_length: u32,
}
impl DrawCommand {
    pub fn coefficient_bytes(&self) -> Result<&[u8], Error> {
        self.coefficients
            .get(..self.coefficient_length as usize)
            .ok_or(Error::InvalidValue)
    }
    pub fn validate(&self) -> Result<(), Error> {
        self.clear.validate()?;
        if self.code_token == 0
            || self.code_offset & 127 != 0
            || self.code_length == 0
            || self.code_length > MAX_CODE_BYTES
            || self.code_offset.checked_add(self.code_length).is_none()
            || self.vertex_count == 0
            || self.vertex_count > MAX_DRAW_VERTICES
            || self.vertex_count % 3 != 0
            || self.first_vertex.checked_add(self.vertex_count).is_none()
            || self.metadata.code_size as u64 != self.code_length
        {
            return Err(Error::InvalidValue);
        }
        let coefficients = self.coefficient_bytes()?;
        if self.coefficients[coefficients.len()..]
            .iter()
            .any(|v| *v != 0)
        {
            return Err(Error::InvalidValue);
        }
        self.metadata
            .validate(
                usize::try_from(self.code_length).map_err(|_| Error::InvalidValue)?,
                coefficients,
            )
            .map_err(|_| Error::InvalidValue)
    }
    /// Validate the context-resolved actual backing before any UAT publication.
    pub fn validate_allocation(
        &self,
        allocation_size: u64,
        cpu_visible: bool,
    ) -> Result<(), Error> {
        self.validate()?;
        if cpu_visible
            || self
                .code_offset
                .checked_add(self.code_length)
                .is_none_or(|end| end > allocation_size)
        {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }
}
fn put32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(out: &mut [u8], offset: usize, value: u64) {
    out[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn double(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}
fn encode_stage(out: &mut [u8], offset: usize, s: ShaderCode) {
    for (i, v) in [s.offset, s.size, s.main_offset, s.main_size]
        .into_iter()
        .enumerate()
    {
        put32(out, offset + i * 4, v);
    }
    for (i, v) in [s.nr_gprs, s.push_count, s.nr_preamble_gprs, s.reserved]
        .into_iter()
        .enumerate()
    {
        out[offset + 16 + i * 2..offset + 18 + i * 2].copy_from_slice(&v.to_le_bytes());
    }
}
fn decode_stage(bytes: &[u8], offset: usize) -> ShaderCode {
    let half = |i: usize| {
        u16::from_le_bytes(
            bytes[offset + 16 + i * 2..offset + 18 + i * 2]
                .try_into()
                .unwrap(),
        )
    };
    ShaderCode {
        offset: word(bytes, offset),
        size: word(bytes, offset + 4),
        main_offset: word(bytes, offset + 8),
        main_size: word(bytes, offset + 12),
        nr_gprs: half(0),
        push_count: half(1),
        nr_preamble_gprs: half(2),
        reserved: half(3),
    }
}
/// Fixed LE layout: Clear prefix/opcode2/size512; code token@64, offset@72,
/// length@80, first/count@88/92, metadata104B@96, CF length@200, zero@204,
/// CF bytes@208..464 and all unused bytes zero. No repr(C) transmutation.
pub fn encode_draw(out: &mut [u8], command: &DrawCommand) -> Result<(), Error> {
    if out.len() < DRAW_PACKET_SIZE {
        return Err(Error::BufferTooSmall);
    }
    if out.len() != DRAW_PACKET_SIZE {
        return Err(Error::InvalidValue);
    }
    command.validate()?; // All validation precedes even clearing reserved bytes.
    out.fill(0);
    encode_clear(&mut out[..CLEAR_PACKET_SIZE], command.clear)?;
    out[6..8].copy_from_slice(&DRAW_OPCODE.to_le_bytes());
    put32(out, 8, DRAW_PACKET_SIZE as u32);
    put64(out, 64, command.code_token);
    put64(out, 72, command.code_offset);
    put64(out, 80, command.code_length);
    put32(out, 88, command.first_vertex);
    put32(out, 92, command.vertex_count);
    let m = command.metadata;
    put32(out, 96, m.abi_version);
    put32(out, 100, m.code_size);
    encode_stage(out, 104, m.vertex);
    encode_stage(out, 128, m.fragment);
    for (i, v) in [
        m.uvs_vdm,
        m.uvs_osel,
        m.uvs_size,
        m.uvs_user_size,
        m.fragment_osel,
        m.fragment_control,
        m.varying_counts_32,
        m.varying_counts_16,
        m.cf_binding_count,
        m.cf_register_count,
        m.cf_size,
        m.fragment_properties,
    ]
    .into_iter()
    .enumerate()
    {
        put32(out, 152 + i * 4, v);
    }
    put32(out, 200, command.coefficient_length);
    out[208..208 + command.coefficient_length as usize]
        .copy_from_slice(command.coefficient_bytes()?);
    Ok(())
}
pub fn decode_draw(bytes: &[u8]) -> Result<DrawCommand, Error> {
    if bytes.len() != DRAW_PACKET_SIZE
        || bytes[..4] != MAGIC
        || bytes[4..6] != CLEAR_PACKET_VERSION.to_le_bytes()
        || bytes[6..8] != DRAW_OPCODE.to_le_bytes()
        || word(bytes, 8) != DRAW_PACKET_SIZE as u32
        || bytes[204..208] != [0; 4]
        || bytes[464..].iter().any(|v| *v != 0)
    {
        return Err(Error::InvalidValue);
    }
    let mut clear = [0; CLEAR_PACKET_SIZE];
    clear.copy_from_slice(&bytes[..CLEAR_PACKET_SIZE]);
    clear[6..8].copy_from_slice(&CLEAR_OPCODE.to_le_bytes());
    put32(&mut clear, 8, CLEAR_PACKET_SIZE as u32);
    let metadata = GraphicsMetadata {
        abi_version: word(bytes, 96),
        code_size: word(bytes, 100),
        vertex: decode_stage(bytes, 104),
        fragment: decode_stage(bytes, 128),
        uvs_vdm: word(bytes, 152),
        uvs_osel: word(bytes, 156),
        uvs_size: word(bytes, 160),
        uvs_user_size: word(bytes, 164),
        fragment_osel: word(bytes, 168),
        fragment_control: word(bytes, 172),
        varying_counts_32: word(bytes, 176),
        varying_counts_16: word(bytes, 180),
        cf_binding_count: word(bytes, 184),
        cf_register_count: word(bytes, 188),
        cf_size: word(bytes, 192),
        fragment_properties: word(bytes, 196),
    };
    let mut coefficients = [0; MAX_COEFFICIENT_BYTES];
    coefficients.copy_from_slice(&bytes[208..464]);
    let command = DrawCommand {
        clear: decode_clear(&clear)?,
        code_token: double(bytes, 64),
        code_offset: double(bytes, 72),
        code_length: double(bytes, 80),
        first_vertex: word(bytes, 88),
        vertex_count: word(bytes, 92),
        metadata,
        coefficients,
        coefficient_length: word(bytes, 200),
    };
    command.validate()?;
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::ClearRect;
    fn command() -> DrawCommand {
        DrawCommand {
            clear: ClearCommand {
                image_token: 0x1234,
                rect: ClearRect {
                    x: 0,
                    y: 0,
                    width: 73,
                    height: 67,
                },
                rgba: [0.1, 0.2, 0.3, 1.0],
            },
            code_token: 0x5678,
            code_offset: 128,
            code_length: 256,
            first_vertex: 3,
            vertex_count: 6,
            metadata: GraphicsMetadata {
                abi_version: 1,
                code_size: 256,
                vertex: ShaderCode {
                    offset: 0,
                    size: 128,
                    main_offset: 0,
                    main_size: 12,
                    nr_gprs: 8,
                    ..Default::default()
                },
                fragment: ShaderCode {
                    offset: 128,
                    size: 128,
                    main_offset: 0,
                    main_size: 16,
                    nr_gprs: 4,
                    ..Default::default()
                },
                uvs_vdm: 0x404,
                uvs_size: 4,
                fragment_control: 0x200,
                fragment_properties: 0x2_f358,
                ..Default::default()
            },
            coefficients: [0; MAX_COEFFICIENT_BYTES],
            coefficient_length: 0,
        }
    }
    #[test]
    fn draw_exact_scalar_layout_is_little_endian_and_roundtrips() {
        let command = command();
        let mut bytes = [0xa5; DRAW_PACKET_SIZE];
        encode_draw(&mut bytes, &command).unwrap();
        assert_eq!(&bytes[..16], b"AGX1\x01\0\x02\0\0\x02\0\0\0\0\0\0");
        assert_eq!(
            &bytes[64..96],
            &[
                0x78, 0x56, 0, 0, 0, 0, 0, 0, 128, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 3,
                0, 0, 0, 6, 0, 0, 0,
            ]
        );
        assert_eq!(&bytes[120..128], &[8, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&bytes[144..152], &[4, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(decode_draw(&bytes).unwrap(), command);
    }
    #[test]
    fn draw_reserved_bytes_and_unknown_headers_are_all_rejected() {
        let mut bytes = [0; DRAW_PACKET_SIZE];
        encode_draw(&mut bytes, &command()).unwrap();
        for index in (0..16).chain(56..64).chain(204..512) {
            let mut invalid = bytes;
            invalid[index] ^= 1;
            assert!(decode_draw(&invalid).is_err(), "byte {index}");
        }
        assert!(decode_draw(&bytes[..511]).is_err());
    }
    #[test]
    fn code_authority_rejects_mappable_aliases_overruns_and_bad_ranges() {
        let mut c = command();
        assert!(c.validate_allocation(384, false).is_ok());
        assert!(c.validate_allocation(383, false).is_err());
        assert!(c.validate_allocation(384, true).is_err());
        c.code_offset = u64::MAX - 127;
        assert!(c.validate().is_err());
        c = command();
        c.code_token = 0;
        assert!(c.validate().is_err());
        c = command();
        c.code_offset = 129;
        assert!(c.validate().is_err());
        c = command();
        c.vertex_count = MAX_DRAW_VERTICES + 2;
        assert!(c.validate().is_err());
        c = command();
        c.first_vertex = u32::MAX;
        assert!(c.validate().is_err());
        c = command();
        c.coefficient_length = 257;
        assert!(c.validate().is_err());
    }
    #[test]
    fn invalid_compiler_metadata_never_partially_encodes_a_command() {
        let mut c = command();
        c.metadata.fragment.offset = 0;
        let mut bytes = [0xa5; DRAW_PACKET_SIZE];
        assert!(encode_draw(&mut bytes, &c).is_err());
        assert_eq!(bytes, [0xa5; DRAW_PACKET_SIZE]);
    }
}
