//! Application WGSL and point-sample oracle. This never generates an image on
//! the CPU: all pixels under test come from the dynamically loaded SGFX backend.
use crate::scene::{CANARY, GUARD_BYTES, HEIGHT, WIDTH};
use sgfx_core::ir;

pub const BACKGROUNDS: [[u8; 4]; 2] = [[37, 83, 173, 229], [191, 43, 71, 157]];
pub const DRAW_STRIDE: u32 = WIDTH * 4 + 19;
pub const SHADER: &str = r#"
struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
}
@vertex fn triangle_vertex(@builtin(vertex_index) index: u32) -> VertexOutput {
    var position = vec2<f32>(-0.75, -0.65);
    var color = vec3<f32>(1.0, 0.0, 0.0);
    if index == 1u {
        position = vec2<f32>(0.8, -0.4);
        color = vec3<f32>(0.0, 1.0, 0.0);
    }
    if index == 2u {
        position = vec2<f32>(-0.1, 0.85);
        color = vec3<f32>(0.0, 0.0, 1.0);
    }
    var out: VertexOutput;
    out.position = vec4<f32>(position, 0.0, 1.0);
    out.color = vec4<f32>(color, 1.0);
    return out;
}
@fragment fn triangle_fragment(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> {
    return color;
}
"#;

pub struct Program {
    pipeline: ir::ProgrammableRenderPipelineId,
}
impl Program {
    pub fn new(table: &ir::ResourceTable) -> Result<Self, ir::Error> {
        let module = table.define_shader_module(ir::ShaderModuleDesc::wgsl(SHADER.into())?)?;
        let pipeline = table
            .define_programmable_render_pipeline(ir::ProgrammableRenderPipelineDesc::new(
                ir::ShaderEntryPoint::new(
                    module,
                    ir::ShaderStage::Vertex,
                    "triangle_vertex".into(),
                )?,
                ir::ShaderEntryPoint::new(
                    module,
                    ir::ShaderStage::Fragment,
                    "triangle_fragment".into(),
                )?,
                ir::PipelineLayoutDesc::new(vec![])?,
                ir::TextureFormat::Bgra8Unorm,
                None,
                ir::PrimitiveTopology::TriangleList,
                ir::BlendState::REPLACE,
                ir::RasterState::new(ir::CullMode::None, ir::FrontFace::CounterClockwise),
            )?)?
            .id();
        Ok(Self { pipeline })
    }
    pub fn record<'a>(
        &self,
        table: &'a ir::ResourceTable,
        image: ir::TextureId,
        width: u32,
        height: u32,
        bgra: [u8; 4],
    ) -> Result<ir::CommandBuffer<'a, 'a>, ir::Error> {
        let [b, g, r, a] = bgra;
        let pass = ir::RenderPassDesc::new(
            table,
            table.texture_ref(image)?,
            ir::PixelRect::new(0, 0, width, height)?,
            ir::LoadOp::Clear(ir::Color::rgba(
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
                a as f32 / 255.0,
            )?),
            ir::StoreOp::Store,
        )?;
        let mut encoder = ir::CommandEncoder::new(table);
        let mut render = encoder.begin_render_pass(pass)?;
        render.set_programmable_pipeline(table.programmable_render_pipeline_ref(self.pipeline)?)?;
        render.draw(3, 0)?;
        render.end()?;
        encoder.finish()
    }
}

pub fn readback_len() -> usize {
    2 * GUARD_BYTES + (DRAW_STRIDE * HEIGHT) as usize
}

// Barycentric color at a few interior pixel centers only, independently of the
// shader compiler and packet encoder. W is one at every vertex.
fn expected_interior(x: u32, y: u32) -> [u8; 4] {
    let p = [
        2.0 * (x as f64 + 0.5) / WIDTH as f64 - 1.0,
        1.0 - 2.0 * (y as f64 + 0.5) / HEIGHT as f64,
    ];
    let a = [-0.75, -0.65];
    let b = [0.8, -0.4];
    let c = [-0.1, 0.85];
    let d = (b[1] - c[1]) * (a[0] - c[0]) + (c[0] - b[0]) * (a[1] - c[1]);
    let r = ((b[1] - c[1]) * (p[0] - c[0]) + (c[0] - b[0]) * (p[1] - c[1])) / d;
    let g = ((c[1] - a[1]) * (p[0] - c[0]) + (a[0] - c[0]) * (p[1] - c[1])) / d;
    let blue = 1.0 - r - g;
    [
        (blue * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (r * 255.0).round() as u8,
        255,
    ]
}
const INTERIOR: [(u32, u32); 3] = [(24, 37), (43, 37), (33, 20)];
const OUTSIDE: [(u32, u32); 6] = [(1, 1), (71, 65), (10, 10), (56, 7), (40, 60), (6, 50)];
fn contains(rect: ir::PixelRect, x: u32, y: u32) -> bool {
    x >= rect.x() && x < rect.x() + rect.width() && y >= rect.y() && y < rect.y() + rect.height()
}
pub fn check(bytes: &[u8], background: [u8; 4], rect: ir::PixelRect) -> Result<(), String> {
    if bytes.len() != readback_len() {
        return Err("Draw readback allocation length changed".into());
    }
    // Both allocation guards, per-row padding and every byte outside a partial
    // readback must remain untouched. Covered pixels are checked below.
    for (offset, &byte) in bytes.iter().enumerate() {
        let covered = offset.checked_sub(GUARD_BYTES).is_some_and(|p| {
            let y = p / DRAW_STRIDE as usize;
            let col = p % DRAW_STRIDE as usize;
            y < HEIGHT as usize
                && col < (WIDTH * 4) as usize
                && contains(rect, (col / 4) as u32, y as u32)
        });
        if !covered && byte != CANARY {
            return Err(format!("Draw readback guard changed at byte {offset}"));
        }
    }
    for (x, y, expected, tolerance) in INTERIOR
        .iter()
        .map(|&(x, y)| (x, y, expected_interior(x, y), 3u8))
        .chain(OUTSIDE.iter().map(|&(x, y)| (x, y, background, 1u8)))
    {
        if !contains(rect, x, y) {
            continue;
        }
        let offset = GUARD_BYTES + (y * DRAW_STRIDE + x * 4) as usize;
        let actual = &bytes[offset..offset + 4];
        for channel in 0..4 {
            let limit = if channel == 3 { 0 } else { tolerance };
            if actual[channel].abs_diff(expected[channel]) > limit {
                return Err(format!(
                    "Draw pixel ({x},{y}) BGRA got {actual:?}, expected {expected:?} tolerance {tolerance}"
                ));
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "scarlet")]
pub fn run<'a>(
    session: &crate::native::Owned<'a>,
    table: &ir::ResourceTable,
    image: ir::TextureId,
) -> Result<crate::native::Owned<'a>, String> {
    use crate::{
        log,
        native::{status, submit},
    };
    use sgfx_backend_abi as abi;
    let program = Program::new(table).map_err(|e| format!("Draw pipeline definition: {e:?}"))?;
    let snapshot = table
        .abi_snapshot()
        .map_err(|e| format!("Draw snapshot: {e:?}"))?;
    status(
        unsafe { (session.api.sync_resources)(session.raw, abi::Span::from_slice(&snapshot)) },
        "Draw resource sync",
    )?;
    let slot = table
        .texture_ref(image)
        .map_err(|e| format!("Draw image: {e:?}"))?
        .slot() as u32;
    let mut output = vec![CANARY; readback_len()];
    let mut last = None;
    for (job, background) in BACKGROUNDS.into_iter().enumerate() {
        let commands = program
            .record(table, image, WIDTH, HEIGHT, background)
            .map_err(|e| format!("Draw recording: {e:?}"))?;
        last = Some(submit(session, &commands)?);
        for (x, y, w, h) in [(0, 0, WIDTH, HEIGHT), crate::scene::READ_RECT] {
            output.fill(CANARY);
            status(
                unsafe {
                    (session.api.readback)(
                        session.raw,
                        slot,
                        output.as_mut_ptr().add(GUARD_BYTES),
                        (DRAW_STRIDE * HEIGHT) as usize,
                        DRAW_STRIDE,
                        abi::Rect {
                            x,
                            y,
                            width: w,
                            height: h,
                        },
                    )
                },
                "Draw readback",
            )?;
            check(
                &output,
                background,
                ir::PixelRect::new(x, y, w, h)
                    .map_err(|e| format!("Draw readback rectangle: {e:?}"))?,
            )?;
        }
        log(format_args!(
            "SGFX_AGX_SMOKE_DRAW_JOB_OK job={} background={background:?} triangle=interpolated readback=full+partial guards=both\n",
            job + 1
        ));
    }
    log(format_args!(
        "SGFX_AGX_SMOKE_DRAW_PASS jobs=2 canonical_wgsl=1 dynamic_loader=1\n"
    ));
    last.ok_or_else(|| "no Draw receipt".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Scene;
    #[test]
    fn canonical_program_records_application_wgsl_and_one_real_draw() {
        let scene = Scene::new_clear().unwrap();
        let program = Program::new(&scene.table).unwrap();
        let commands = program
            .record(&scene.table, scene.image, WIDTH, HEIGHT, BACKGROUNDS[0])
            .unwrap();
        assert_eq!(commands.abi_batch().unwrap().count, 4);
        let mut reader = commands.command_reader();
        assert!(matches!(
            reader.next_command().unwrap(),
            Some(ir::Command::BeginRenderPass(_))
        ));
        let Some(ir::Command::SetProgrammablePipeline(pipeline)) = reader.next_command().unwrap()
        else {
            panic!("missing programmable pipeline")
        };
        let desc = scene
            .table
            .programmable_render_pipeline_shared(*pipeline)
            .unwrap();
        let module = scene
            .table
            .shader_module(
                scene
                    .table
                    .shader_module_ref(desc.vertex().module())
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(module.source(), &ir::ShaderSource::Wgsl(SHADER.into()));
        assert!(matches!(
            reader.next_command().unwrap(),
            Some(ir::Command::Draw {
                vertex_count: 3,
                first_vertex: 0
            })
        ));
        assert!(matches!(
            reader.next_command().unwrap(),
            Some(ir::Command::EndRenderPass)
        ));
    }
    #[test]
    fn point_oracle_rejects_clear_only_uniform_color_and_guard_damage() {
        let rect = ir::PixelRect::new(0, 0, WIDTH, HEIGHT).unwrap();
        let mut bytes = vec![CANARY; readback_len()];
        // Sparse synthetic observations test the oracle, not a CPU renderer.
        for &(x, y) in &OUTSIDE {
            let o = GUARD_BYTES + (y * DRAW_STRIDE + x * 4) as usize;
            bytes[o..o + 4].copy_from_slice(&BACKGROUNDS[0]);
        }
        assert!(check(&bytes, BACKGROUNDS[0], rect).is_err());
        for &(x, y) in &INTERIOR {
            let o = GUARD_BYTES + (y * DRAW_STRIDE + x * 4) as usize;
            bytes[o..o + 4].copy_from_slice(&expected_interior(x, y));
        }
        check(&bytes, BACKGROUNDS[0], rect).unwrap();
        assert_ne!(expected_interior(24, 37), expected_interior(43, 37));
        bytes[0] = 0;
        assert!(
            check(&bytes, BACKGROUNDS[0], rect)
                .unwrap_err()
                .contains("guard")
        );
    }
}
