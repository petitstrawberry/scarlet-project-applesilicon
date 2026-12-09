//! Two producer-managed images. GPU completion and display flip completion are
//! separate events; neither a timeout nor handle destruction permits reuse.
use sgfx_core::ir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Rendering(usize),
    Ready(usize),
    Faulted,
}
struct Swapchain {
    front: Option<usize>,
    phase: Phase,
}
impl Swapchain {
    fn new() -> Self {
        Self {
            front: None,
            phase: Phase::Idle,
        }
    }
    fn acquire(&mut self) -> Result<usize, String> {
        if self.phase != Phase::Idle {
            return Err("swapchain has unfinished or failed work".into());
        }
        let index = self.front.map_or(0, |front| 1 - front);
        self.phase = Phase::Rendering(index);
        Ok(index)
    }
    fn rendered(&mut self, index: usize) -> Result<(), String> {
        if self.phase != Phase::Rendering(index) {
            return Err("unexpected GPU image completion".into());
        }
        self.phase = Phase::Ready(index);
        Ok(())
    }
    fn flipped(&mut self, index: usize) -> Result<(), String> {
        if self.phase != Phase::Ready(index) {
            return Err("flip before actual GPU completion".into());
        }
        self.front = Some(index);
        self.phase = Phase::Idle;
        Ok(())
    }
    fn fail(&mut self) {
        self.phase = Phase::Faulted;
    }
}

fn record_clear<'a>(
    table: &'a ir::ResourceTable,
    image: ir::TextureId,
    width: u32,
    height: u32,
    bgra: [u8; 4],
) -> Result<ir::CommandBuffer<'a, 'a>, ir::Error> {
    let [b, g, r, a] = bgra;
    let desc = ir::RenderPassDesc::new(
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
    encoder.begin_render_pass(desc)?.end()?;
    encoder.finish()
}

#[cfg(target_os = "scarlet")]
mod native {
    use super::*;
    use crate::{
        log,
        native::{Owned, status, submit},
    };
    use framebuffer::{DisplayInfo, DisplayPresentImage, display_commands as commands};
    use scarlet_os::handle::Handle;
    use sgfx_backend_abi as abi;

    // Task-local adapter over the exact public SDK display records. Opening
    // this handle never maps or copies the CPU scanout framebuffer.
    struct Display {
        handle: Handle,
        info: DisplayInfo,
    }
    impl Display {
        fn query(handle: &Handle) -> Result<DisplayInfo, String> {
            let mut info = DisplayInfo::default();
            unsafe { handle.control(commands::DISPLAY_GET_INFO, &mut info as *mut _ as usize) }
                .map_err(|e| format!("Display GET_INFO: {e:?}"))?;
            let pitch = info
                .width
                .checked_mul(4)
                .and_then(|n| n.checked_add(63))
                .map(|n| n & !63)
                .ok_or("display canvas pitch overflow")?;
            if info.width == 0
                || info.height == 0
                || info.width > 16384
                || info.height > 16384
                || info.format != framebuffer::DISPLAY_PIXEL_FORMAT_BGRA8888
                || info.stride < info.width * 4
                || u64::from(pitch) * u64::from(info.height) > 64 << 20
            {
                return Err("unsupported DCP BGRA full-canvas contract".into());
            }
            Ok(info)
        }
        fn open() -> Result<Self, String> {
            let handle =
                Handle::open("/dev/display0", 0).map_err(|e| format!("Display open: {e:?}"))?;
            let info = Self::query(&handle)?;
            Ok(Self { handle, info })
        }
        fn present(&self, image: &gpu_raw::GpuImage) -> Result<(), String> {
            let now = Self::query(&self.handle)?;
            if (now.width, now.height, now.format)
                != (self.info.width, self.info.height, self.info.format)
            {
                return Err("display canvas changed; no image reuse permitted".into());
            }
            let request = DisplayPresentImage {
                image_handle: u32::try_from(image.as_handle().as_raw())
                    .map_err(|_| "invalid image handle")?,
                flags: framebuffer::DISPLAY_PRESENT_IMAGE_FLAG_FULL_FRAME
                    | framebuffer::DISPLAY_PRESENT_IMAGE_FLAG_SWAPCHAIN_BUFFER,
                ..Default::default()
            };
            // The exact SDK control blocks until the driver observes matching
            // D589. This is not a doorbell ACK or an elapsed-delay fence.
            unsafe {
                self.handle.control(
                    commands::DISPLAY_PRESENT_IMAGE,
                    &request as *const _ as usize,
                )
            }
            .map_err(|e| format!("Display GPU-image flip: {e:?}"))?;
            Ok(())
        }
        fn restore(&self) -> Result<(), String> {
            // A successful native scanout flip retires the imported front.
            // No CPU composition/copy or new mapped framebuffer is involved.
            unsafe { self.handle.control(commands::DISPLAY_PRESENT, 0) }
                .map_err(|e| format!("Display native framebuffer restore: {e:?}"))?;
            Ok(())
        }
    }
    fn exported_image(
        session: &Owned<'_>,
        slot: u32,
        width: u32,
        height: u32,
    ) -> Result<gpu_raw::GpuImage, String> {
        let mut info = abi::ImageInfo {
            handle: -1,
            ..Default::default()
        };
        let code = unsafe { (session.api.image)(session.raw, slot, &mut info) };
        let handle = if code == abi::OK {
            Some(
                unsafe { Handle::from_raw(info.handle) }
                    .map_err(|e| format!("present image handle: {e:?}"))?,
            )
        } else {
            None
        };
        status(code, "SGFX actual present image export")?;
        if info.width != width || info.height != height || info.reserved != 0 {
            return Err("present image export dimensions mismatch".into());
        }
        let image =
            gpu_raw::GpuImage::from_handle(handle.ok_or("missing present image capability")?)
                .map_err(|e| format!("present GpuImage adoption: {e:?}"))?;
        let metadata = image
            .query()
            .map_err(|e| format!("present image query: {e:?}"))?;
        let layout = image
            .query_layout()
            .map_err(|e| format!("present image layout: {e:?}"))?;
        let pitch = (width * 4 + 63) & !63;
        let bytes = u64::from(pitch) * u64::from(height);
        let allocation = (bytes + 16383) & !16383;
        if metadata.abi_version != gpu_raw::GPU_ABI_VERSION
            || metadata.result != gpu_raw::GPU_RESULT_SUCCESS
            || metadata.command_resource_token == 0
            || metadata.width != width
            || metadata.height != height
            || metadata.format != gpu_raw::GPU_IMAGE_FORMAT_BGRA8_UNORM
            || metadata.usage & gpu_raw::GPU_IMAGE_USAGE_PRESENTABLE == 0
            || metadata.allocation_size != allocation
            || layout.total_size != bytes
            || layout.abi_version != gpu_raw::GPU_ABI_VERSION
            || layout.result != gpu_raw::GPU_RESULT_SUCCESS
            || layout.reserved != 0
            || layout.modifier != gpu_raw::GPU_IMAGE_MODIFIER_LINEAR
            || layout.alignment != 16384
            || layout.plane_count != 1
            || layout.planes[0].row_pitch != pitch
            || layout.planes[0].offset != 0
        {
            return Err(
                "present image is not the exact full-canvas owned linear BGRA allocation".into(),
            );
        }
        Ok(image)
    }
    fn sync(session: &Owned<'_>, table: &ir::ResourceTable) -> Result<(), String> {
        let snapshot = table
            .abi_snapshot()
            .map_err(|e| format!("presentation resource snapshot: {e:?}"))?;
        status(
            unsafe { (session.api.sync_resources)(session.raw, abi::Span::from_slice(&snapshot)) },
            "presentation resource sync",
        )
    }
    pub fn run<'a>(
        session: &Owned<'a>,
        table: &ir::ResourceTable,
        draw: bool,
    ) -> Result<Owned<'a>, String> {
        let display = Display::open()?;
        let (width, height) = (display.info.width, display.info.height);
        let desc = ir::TextureDesc::new(
            ir::TextureFormat::Bgra8Unorm,
            ir::Extent2D::new(width, height).map_err(|e| format!("display extent: {e:?}"))?,
            ir::TextureUsage::RENDER_ATTACHMENT | ir::TextureUsage::COPY_SRC,
        )
        .map_err(|e| format!("presentation texture: {e:?}"))?;
        let ids = [
            table
                .define_texture(desc)
                .map_err(|e| format!("first presentation image: {e:?}"))?
                .id(),
            table
                .define_texture(desc)
                .map_err(|e| format!("second presentation image: {e:?}"))?
                .id(),
        ];
        let program = if draw {
            Some(
                crate::draw::Program::new(table)
                    .map_err(|e| format!("present Draw program: {e:?}"))?,
            )
        } else {
            None
        };
        sync(session, table)?;
        let slots = ids.map(|id| table.texture_ref(id).map(|r| r.slot() as u32));
        let images = [
            exported_image(
                session,
                slots[0]
                    .as_ref()
                    .map_err(|e| format!("first image slot: {e:?}"))?
                    .to_owned(),
                width,
                height,
            )?,
            exported_image(
                session,
                slots[1]
                    .as_ref()
                    .map_err(|e| format!("second image slot: {e:?}"))?
                    .to_owned(),
                width,
                height,
            )?,
        ];
        let mut state = Swapchain::new();
        let mut last = None;
        for frame in 0..4 {
            let index = state.acquire()?;
            let background = crate::draw::BACKGROUNDS[frame % 2];
            let commands = if let Some(program) = &program {
                program.record(table, ids[index], width, height, background)
            } else {
                record_clear(table, ids[index], width, height, background)
            }
            .map_err(|e| format!("presentation SGFX recording: {e:?}"))?;
            let result = (|| {
                let receipt = submit(session, &commands)?; // observes real COMPLETE
                state.rendered(index)?;
                display.present(&images[index])?; // observes real D589
                state.flipped(index)?;
                Ok(receipt)
            })();
            match result {
                Ok(receipt) => last = Some(receipt),
                Err(e) => {
                    state.fail();
                    return Err(e);
                }
            }
            log(format_args!(
                "SGFX_AGX_SMOKE_PRESENT_{}_FRAME_OK frame={} image={} extent={}x{} gpu_complete=1 flip_complete=1 direct_image=1\n",
                if draw { "DRAW" } else { "CLEAR" },
                frame + 1,
                index,
                width,
                height
            ));
        }
        display.restore()?;
        for id in ids {
            table
                .release_texture(id)
                .map_err(|e| format!("presentation image retirement: {e:?}"))?;
        }
        sync(session, table)?;
        drop(images);
        log(format_args!(
            "SGFX_AGX_SMOKE_PRESENT_{}_PASS frames=4 buffers=2 native_framebuffer_restored=1\n",
            if draw { "DRAW" } else { "CLEAR" }
        ));
        last.ok_or_else(|| "no presentation receipt".into())
    }
}
#[cfg(target_os = "scarlet")]
pub use native::run;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_completed_gpu_and_completed_flip_retire_the_previous_front() {
        let mut state = Swapchain::new();
        let first = state.acquire().unwrap();
        assert_eq!(first, 0);
        assert!(state.flipped(first).is_err());
        assert!(state.acquire().is_err());
        state.rendered(first).unwrap();
        state.flipped(first).unwrap();
        assert_eq!(state.front, Some(0));
        let second = state.acquire().unwrap();
        assert_eq!(second, 1);
        state.rendered(second).unwrap();
        assert_eq!(state.front, Some(0)); // incoming submission/ACK is not retirement
        state.flipped(second).unwrap();
        assert_eq!(state.acquire().unwrap(), 0); // first is reusable only now
    }
    #[test]
    fn an_unobservable_gpu_or_display_completion_never_allows_reuse() {
        for gpu_done in [false, true] {
            let mut state = Swapchain::new();
            let index = state.acquire().unwrap();
            if gpu_done {
                state.rendered(index).unwrap();
            }
            state.fail();
            assert!(state.acquire().is_err());
            assert!(state.flipped(index).is_err());
        }
    }
    #[test]
    fn full_canvas_clear_is_a_clear_recording_and_never_a_draw_claim() {
        let scene = crate::scene::Scene::new_clear().unwrap();
        let commands = record_clear(
            &scene.table,
            scene.image,
            crate::scene::WIDTH,
            crate::scene::HEIGHT,
            crate::draw::BACKGROUNDS[0],
        )
        .unwrap();
        assert_eq!(commands.abi_batch().unwrap().count, 2);
        let mut reader = commands.command_reader();
        assert!(matches!(
            reader.next_command().unwrap(),
            Some(ir::Command::BeginRenderPass(_))
        ));
        assert!(matches!(
            reader.next_command().unwrap(),
            Some(ir::Command::EndRenderPass)
        ));
    }
}
