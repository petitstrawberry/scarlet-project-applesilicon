use sgfx_core::ir;

pub const WIDTH: u32 = 73;
pub const HEIGHT: u32 = 67;
pub const INPUT_STRIDE: u32 = WIDTH * 4 + 11;
pub const OUTPUT_STRIDE: u32 = WIDTH * 4 + 17;
pub const PATCH: (u32, u32, u32, u32) = (11, 7, 37, 23);
pub const PATCH_STRIDE: u32 = PATCH.2 * 4 + 13;
pub const READ_RECT: (u32, u32, u32, u32) = (7, 5, 51, 41);
pub const BUFFER_SIZE: u64 = 32913;
pub const BUFFER_OFFSET: u64 = 16375;
pub const BUFFER_BYTES: usize = 271;
pub const CANARY: u8 = 0xa5;
pub const GUARD_BYTES: usize = 32;

pub struct Scene {
    pub table: ir::ResourceTable,
    pub image: ir::TextureId,
    pub buffer: ir::BufferId,
}
impl Scene {
    pub fn new() -> Result<Self, ir::Error> {
        let table = ir::ResourceTable::new();
        table.enable_abi_commands();
        let image = table
            .define_texture(ir::TextureDesc::new(
                ir::TextureFormat::Bgra8Unorm,
                ir::Extent2D::new(WIDTH, HEIGHT)?,
                ir::TextureUsage::COPY_SRC | ir::TextureUsage::COPY_DST,
            )?)?
            .id();
        let buffer = table
            .define_buffer(ir::BufferDesc::new(
                BUFFER_SIZE,
                ir::BufferUsage::COPY_DST | ir::BufferUsage::COPY_SRC,
            )?)?
            .id();
        Ok(Self {
            table,
            image,
            buffer,
        })
    }

    pub fn record<'r, 'd>(
        &'r self,
        pixels: &'d [u8],
        patch: bool,
        buffer: &'d [u8],
    ) -> Result<ir::CommandBuffer<'r, 'd>, ir::Error> {
        let mut encoder = ir::CommandEncoder::new(&self.table);
        encoder.write_buffer(self.table.buffer_ref(self.buffer)?, BUFFER_OFFSET, buffer)?;
        let (rect, stride) = if patch {
            (PATCH, PATCH_STRIDE)
        } else {
            ((0, 0, WIDTH, HEIGHT), INPUT_STRIDE)
        };
        encoder.write_texture(
            self.table.texture_ref(self.image)?,
            ir::TextureWrite::new(
                ir::PixelRect::new(rect.0, rect.1, rect.2, rect.3)?,
                stride,
                pixels,
            )?,
        )?;
        encoder.finish()
    }
}

pub fn pixel(x: u32, y: u32, patch: bool) -> [u8; 4] {
    let k = if patch { 137 } else { 19 };
    [
        (k + x * 23 + y * 37) as u8,
        (k + x * 41 + y * 7 + 71) as u8,
        (k + x * 3 + y * 59 + 149) as u8,
        (31 + x * 17 + y * 13) as u8,
    ]
}

pub fn input(patch: bool) -> Vec<u8> {
    let (width, height, stride) = if patch {
        (PATCH.2, PATCH.3, PATCH_STRIDE)
    } else {
        (WIDTH, HEIGHT, INPUT_STRIDE)
    };
    // The final row deliberately has no stride padding.
    let mut bytes = vec![CANARY; ((height - 1) * stride + width * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let offset = (y * stride + x * 4) as usize;
            bytes[offset..offset + 4].copy_from_slice(&pixel(x, y, patch));
        }
    }
    bytes
}

pub fn output_len() -> usize {
    (OUTPUT_STRIDE * HEIGHT) as usize + GUARD_BYTES
}

pub fn check_output(bytes: &[u8], patched: bool, rect: (u32, u32, u32, u32)) -> Result<(), String> {
    if bytes.len() != output_len() {
        return Err("output allocation length changed".into());
    }
    for (offset, actual) in bytes.iter().copied().enumerate() {
        let y = offset / OUTPUT_STRIDE as usize;
        let column = offset % OUTPUT_STRIDE as usize;
        let x = column / 4;
        let inside = y < HEIGHT as usize
            && column < WIDTH as usize * 4
            && x >= rect.0 as usize
            && x < (rect.0 + rect.2) as usize
            && y >= rect.1 as usize
            && y < (rect.1 + rect.3) as usize;
        let expected = if inside {
            let in_patch = patched
                && x >= PATCH.0 as usize
                && x < (PATCH.0 + PATCH.2) as usize
                && y >= PATCH.1 as usize
                && y < (PATCH.1 + PATCH.3) as usize;
            let (px, py) = if in_patch {
                (x as u32 - PATCH.0, y as u32 - PATCH.1)
            } else {
                (x as u32, y as u32)
            };
            pixel(px, py, in_patch)[column % 4]
        } else {
            CANARY
        };
        if actual != expected {
            return Err(format!(
                "byte {offset} (x={x}, y={y}, channel={}): got {actual:#04x}, expected {expected:#04x}",
                column % 4
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actual_ir_keeps_borrowed_upload_addresses_and_crosses_16k_buffer_boundary() {
        let scene = Scene::new().unwrap();
        let pixels = input(false);
        let buffer = [7; BUFFER_BYTES];
        let commands = scene.record(&pixels, false, &buffer).unwrap();
        assert!(BUFFER_OFFSET < 16384 && BUFFER_OFFSET + BUFFER_BYTES as u64 > 16384);
        let batch = commands.abi_batch().unwrap();
        assert_eq!(batch.count, 2);
        let mut reader = commands.command_reader();
        match reader.next_command().unwrap().unwrap() {
            ir::Command::WriteBuffer { data, offset, .. } => {
                assert_eq!(data.as_ptr(), buffer.as_ptr());
                assert_eq!(*offset, BUFFER_OFFSET);
            }
            _ => panic!("missing native buffer write"),
        }
        match reader.next_command().unwrap().unwrap() {
            ir::Command::WriteTexture { write, .. } => {
                assert_eq!(write.data().as_ptr(), pixels.as_ptr());
                assert_eq!(write.bytes_per_row(), INPUT_STRIDE);
            }
            _ => panic!("missing texture write"),
        }
    }
    #[test]
    fn verifier_checks_partial_coordinates_padding_and_canaries() {
        let mut output = vec![CANARY; output_len()];
        for y in READ_RECT.1..READ_RECT.1 + READ_RECT.3 {
            for x in READ_RECT.0..READ_RECT.0 + READ_RECT.2 {
                let in_patch =
                    x >= PATCH.0 && x < PATCH.0 + PATCH.2 && y >= PATCH.1 && y < PATCH.1 + PATCH.3;
                let (px, py) = if in_patch {
                    (x - PATCH.0, y - PATCH.1)
                } else {
                    (x, y)
                };
                let offset = (y * OUTPUT_STRIDE + x * 4) as usize;
                output[offset..offset + 4].copy_from_slice(&pixel(px, py, in_patch));
            }
        }
        check_output(&output, true, READ_RECT).unwrap();
        output[0] ^= 1;
        assert!(check_output(&output, true, READ_RECT).is_err());
        output[0] ^= 1;
        let tail = output.len() - 1;
        output[tail] ^= 1;
        assert!(check_output(&output, true, READ_RECT).is_err());
    }
}
