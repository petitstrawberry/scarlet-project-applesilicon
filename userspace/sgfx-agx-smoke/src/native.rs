use crate::{log, scene::*};
use agx_submit_wire::native as wire;
use scarlet_os::handle::Handle;
use sgfx_backend_abi as abi;
use sgfx_backend_loader::{LoadedBackend, discover};
use sgfx_core::ir;
use std::ptr;

type Result<T> = std::result::Result<T, String>;
pub(crate) struct Owned<'a> {
    pub(crate) api: &'a abi::BackendApi,
    pub(crate) raw: abi::Object,
    drop: unsafe extern "C" fn(abi::Object),
}
impl Drop for Owned<'_> {
    fn drop(&mut self) {
        // SAFETY: Each non-null object is adopted once and destroyed through
        // the same resident library table that created it.
        unsafe { (self.drop)(self.raw) };
    }
}
pub(crate) fn status(code: i32, operation: &str) -> Result<()> {
    if code == abi::OK {
        Ok(())
    } else {
        Err(format!("{operation}: SGFX status {code}"))
    }
}
fn object<'a>(
    api: &'a abi::BackendApi,
    operation: &str,
    drop: unsafe extern "C" fn(abi::Object),
    create: impl FnOnce(*mut abi::Object) -> i32,
) -> Result<Owned<'a>> {
    let mut raw = ptr::null_mut();
    let code = create(&mut raw);
    let owned = (!raw.is_null()).then(|| Owned { api, raw, drop });
    status(code, operation)?;
    owned.ok_or_else(|| format!("{operation}: success returned a null object"))
}
pub(crate) fn submit<'a>(
    session: &Owned<'a>,
    commands: &ir::CommandBuffer<'_, '_>,
) -> Result<Owned<'a>> {
    let recording = commands
        .abi_batch()
        .ok_or("recording is not canonical SGFX ABI")?;
    // The core IR revision and plugin ABI use separately pinned type identities;
    // only their documented scalar C records cross the actual ABI boundary.
    let batch = abi::Batch {
        table: recording.table,
        count: recording.count,
        words: abi::Span {
            data: recording.words.data,
            len: recording.words.len,
        },
    };
    let mut result = abi::SubmitResult::default();
    // SAFETY: The recording and original payload slices remain borrowed until
    // synchronous submit returns. The session belongs to this table.
    unsafe { (session.api.submit)(session.raw, &batch, &mut result) };
    let receipt = (!result.receipt.is_null()).then(|| Owned {
        api: session.api,
        raw: result.receipt,
        drop: session.api.drop_receipt,
    });
    if result.disposition != abi::ACCEPTED || result.error != abi::OK {
        return Err(format!(
            "submit: disposition={}, status={} (partial work is never a pass)",
            result.disposition, result.error
        ));
    }
    let receipt = receipt.ok_or("accepted submit returned no receipt")?;
    wait(&receipt)?;
    Ok(receipt)
}
fn wait(receipt: &Owned<'_>) -> Result<()> {
    let mut completion = abi::PENDING;
    // SAFETY: A live independent receipt owner from this library; bounded wait.
    status(
        unsafe { (receipt.api.wait)(receipt.raw, 2_000_000_000, &mut completion) },
        "receipt wait",
    )?;
    if completion != abi::COMPLETE {
        return Err(format!("receipt did not complete: {completion}"));
    }
    Ok(())
}
fn readback(
    session: &Owned<'_>,
    slot: u32,
    output: &mut [u8],
    patched: bool,
    rect: (u32, u32, u32, u32),
) -> Result<()> {
    readback_bytes(session, slot, output, rect)?;
    check_output(output, patched, rect)
}

fn readback_bytes(
    session: &Owned<'_>,
    slot: u32,
    output: &mut [u8],
    rect: (u32, u32, u32, u32),
) -> Result<()> {
    output.fill(CANARY);
    let len = (OUTPUT_STRIDE * HEIGHT) as usize;
    // SAFETY: Output is exclusively borrowed through the synchronous call;
    // extra allocation canaries are deliberately outside the provided span.
    status(
        unsafe {
            (session.api.readback)(
                session.raw,
                slot,
                output.as_mut_ptr(),
                len,
                OUTPUT_STRIDE,
                abi::Rect {
                    x: rect.0,
                    y: rect.1,
                    width: rect.2,
                    height: rect.3,
                },
            )
        },
        "image readback",
    )?;
    Ok(())
}

// Read-only capability probe. All resource operations and clear jobs below
// still go through the dynamically loaded SGFX plugin, never a second backend.
fn require_gpu_clear(path: &str, draw: bool) -> Result<()> {
    let gpu = gpu_raw::Gpu::open(path).map_err(|e| format!("clear capability open: {e:?}"))?;
    let info = gpu
        .query_info()
        .map_err(|e| format!("clear capability query: {e:?}"))?;
    let support = gpu_raw::GPU_EXECUTION_SUPPORT_MEMORY
        | gpu_raw::GPU_EXECUTION_SUPPORT_IMAGE_UPLOAD
        | gpu_raw::GPU_EXECUTION_SUPPORT_IMAGE_READBACK
        | gpu_raw::GPU_EXECUTION_SUPPORT_QUEUE;
    let features = wire::LINEAR_BGRA_TRANSFER
        | wire::GPU_CLEAR_JOB
        | if draw { wire::GPU_DRAW_JOB } else { 0 };
    let packet_size = if info.backend_feature_bits & wire::GPU_DRAW_JOB != 0 {
        wire::DRAW_PACKET_SIZE
    } else {
        wire::CLEAR_PACKET_SIZE
    };
    if info.abi_version != gpu_raw::GPU_ABI_VERSION
        || info.result != gpu_raw::GPU_RESULT_SUCCESS
        || info.reserved != 0
        || info.backend_id_len as usize != wire::KERNEL_ID.len()
        || info.backend_id_bytes() != wire::KERNEL_ID
        || info.backend_info_len as usize > info.backend_info.len()
        || info.device_state != gpu_raw::GPU_DEVICE_STATE_READY
        || info.execution_support & support != support
        || info.max_opaque_command_size != packet_size as u32
        || info.backend_feature_bits & features != features
    {
        return Err(format!(
            "--clear requires real READY/QUEUE/GPU_CLEAR_JOB: state={} support={:#x} features={:#x}",
            info.device_state, info.execution_support, info.backend_feature_bits
        ));
    }
    let mut dialect = gpu_raw::GpuQueryDialect::new(wire::DIALECT_INDEX);
    // SAFETY: Official initialized record, exclusively borrowed for this query.
    unsafe {
        gpu.as_handle().control(
            gpu_raw::commands::GPU_QUERY_DIALECT,
            &mut dialect as *mut _ as usize,
        )
    }
    .map_err(|e| format!("clear dialect query: {e:?}"))?;
    if dialect.abi_version != gpu_raw::GPU_ABI_VERSION
        || dialect.result != gpu_raw::GPU_RESULT_SUCCESS
        || dialect.flags != 0
        || dialect.reserved != 0
        || dialect.reserved2 != 0
        || dialect.reserved3 != 0
        || dialect.dialect_index != wire::DIALECT_INDEX
        || dialect.dialect_token != wire::DIALECT_TOKEN
        || dialect.dialect_info_len as usize != wire::DESCRIPTOR_SIZE
    {
        return Err("--clear: unexpected native AGX dialect response".into());
    }
    let actual = wire::parse_descriptor(dialect.dialect_info_bytes())
        .map_err(|e| format!("--clear: invalid native descriptor: {e:?}"))?;
    if actual & features != features {
        return Err("--clear: GPU_CLEAR_JOB is not advertised; no fallback".into());
    }
    log(format_args!(
        "SGFX_AGX_SMOKE_GPU_CLEAR_CAP_OK features={actual:#x}\n"
    ));
    if draw {
        log(format_args!(
            "SGFX_AGX_SMOKE_GPU_DRAW_CAP_OK features={actual:#x}\n"
        ));
    }
    Ok(())
}
fn inspect_image(session: &Owned<'_>, slot: u32) -> Result<()> {
    inspect_extent_image(session, slot, WIDTH, HEIGHT).map(|_| ())
}

pub(crate) fn inspect_extent_image(
    session: &Owned<'_>,
    slot: u32,
    width: u32,
    height: u32,
) -> Result<u64> {
    let mut info = abi::ImageInfo {
        handle: -1,
        ..Default::default()
    };
    // SAFETY: Initialized writable output; success transfers one owning duplicate.
    let code = unsafe { (session.api.image)(session.raw, slot, &mut info) };
    // Handle zero is valid. Adopt before inspecting any remaining output so
    // even malformed metadata cannot leak a successfully transferred capability.
    let handle = if code == abi::OK {
        Some(unsafe { Handle::from_raw(info.handle) }.map_err(|e| format!("image handle: {e:?}"))?)
    } else {
        None
    };
    status(code, "native image export")?;
    if info.width != width || info.height != height || info.reserved != 0 {
        return Err("exported image metadata mismatch".into());
    }
    let image = gpu_raw::GpuImage::from_handle(handle.ok_or("missing exported image handle")?)
        .map_err(|e| format!("native image adoption: {e:?}"))?;
    let native = image
        .query()
        .map_err(|e| format!("native image query: {e:?}"))?;
    let layout = image
        .query_layout()
        .map_err(|e| format!("native layout query: {e:?}"))?;
    if native.abi_version != gpu_raw::GPU_ABI_VERSION
        || native.result != gpu_raw::GPU_RESULT_SUCCESS
        || native.width != width
        || native.height != height
        || native.format != gpu_raw::GPU_IMAGE_FORMAT_BGRA8_UNORM
        || native.command_resource_token == 0
        || layout.abi_version != gpu_raw::GPU_ABI_VERSION
        || layout.result != gpu_raw::GPU_RESULT_SUCCESS
        || layout.modifier != gpu_raw::GPU_IMAGE_MODIFIER_LINEAR
        || layout.alignment != 16384
        || layout.plane_count != 1
        || layout.reserved != 0
        || layout.planes[0].row_pitch != (width * 4 + 63) & !63
        || layout.total_size > native.allocation_size
    {
        return Err("exported native image/layout contract mismatch".into());
    }
    log(format_args!(
        "SGFX_AGX_SMOKE_IMAGE_HANDLE_OK handle={} pitch={} allocation={}\n",
        info.handle, layout.planes[0].row_pitch, native.allocation_size
    ));
    // gpu_raw::GpuImage closes the transferred duplicate here.
    Ok(native.command_resource_token)
}

pub fn run() -> Result<()> {
    let options = crate::options::Options::parse(std::env::args().skip(1))?;
    let path = options.device.as_str();
    if options.clear || options.sweep || options.draw || options.present_clear {
        require_gpu_clear(path, options.draw)?;
    }
    let manifest = discover(
        &[options.directory],
        "scarlet-agx-g13g",
        Some("scarlet-agx"),
    )
    .map_err(|e| format!("driver discovery: {e}"))?;
    let loaded = LoadedBackend::load(&manifest).map_err(|e| format!("driver load: {e}"))?;
    let api = &loaded.api;
    log(format_args!(
        "SGFX_AGX_SMOKE_DRIVER_OK {}\n",
        loaded.library
    ));
    let mut caps = 0;
    let device = object(api, "device open", api.drop_device, |out| unsafe {
        (api.open)(abi::Span::from_slice(path.as_bytes()), out, &mut caps)
    })?;
    if caps & (abi::IMAGE_UPLOAD | abi::IMAGE_READBACK) != abi::IMAGE_UPLOAD | abi::IMAGE_READBACK {
        return Err(format!(
            "required real upload/readback capabilities absent: {caps:#x}"
        ));
    }
    log(format_args!("SGFX_AGX_SMOKE_DEVICE_OK caps={caps:#x}\n"));
    let context = object(api, "context create", api.drop_context, |out| unsafe {
        (api.create_context)(device.raw, out)
    })?;
    let scene = if options.clear || options.sweep || options.draw || options.present_clear {
        Scene::new_clear()
    } else {
        Scene::new()
    }
    .map_err(|e| format!("resource definitions: {e:?}"))?;
    let slot = scene
        .table
        .texture_ref(scene.image)
        .map_err(|e| format!("image slot: {e:?}"))?
        .slot() as u32;
    let mut session_caps = 0;
    let session = {
        let metadata = scene
            .table
            .abi_snapshot()
            .map_err(|e| format!("resource snapshot: {e:?}"))?;
        object(api, "session create", api.drop_session, |out| unsafe {
            (api.create_session)(
                context.raw,
                abi::Span::from_slice(&metadata),
                abi::Span::from_slice(&[slot]),
                out,
                &mut session_caps,
            )
        })?
    };
    inspect_image(&session, slot)?;
    let base = input(false);
    let patch = input(true);
    let buffer = std::array::from_fn::<_, BUFFER_BYTES, _>(|i| (i * 29 + 113) as u8);
    let mut output = vec![CANARY; output_len()];
    {
        let commands = scene
            .record(&base, false, &buffer)
            .map_err(|e| format!("base recording: {e:?}"))?;
        let receipt = submit(&session, &commands)?;
        readback(&session, slot, &mut output, false, (0, 0, WIDTH, HEIGHT))?;
        drop(receipt);
    }
    log(format_args!(
        "SGFX_AGX_SMOKE_BASE_OK {}x{} buffer_offset={} bytes={}\n",
        WIDTH, HEIGHT, BUFFER_OFFSET, BUFFER_BYTES
    ));
    let mut retained_receipt = {
        let commands = scene
            .record(&patch, true, &buffer)
            .map_err(|e| format!("patch recording: {e:?}"))?;
        submit(&session, &commands)?
    };
    readback(&session, slot, &mut output, true, (0, 0, WIDTH, HEIGHT))?;
    readback(&session, slot, &mut output, true, READ_RECT)?;
    log(format_args!("SGFX_AGX_SMOKE_PATCH_AND_STRIDE_OK\n"));
    if options.clear || options.sweep {
        for (job, bgra) in CLEAR_COLORS.into_iter().enumerate() {
            // Re-upload nonuniform old pixels before EACH real clear job, so
            // neither a previous clear nor untouched allocation can pass.
            let upload = scene
                .record(&base, false, &buffer)
                .map_err(|e| format!("pre-clear upload recording: {e:?}"))?;
            let receipt = submit(&session, &upload)?;
            readback(&session, slot, &mut output, false, (0, 0, WIDTH, HEIGHT))?;
            drop(receipt);
            let commands = scene
                .record_clear(bgra)
                .map_err(|e| format!("clear recording: {e:?}"))?;
            retained_receipt = submit(&session, &commands)?;
            // submit already waited for a terminal COMPLETE receipt. Transfers
            // occur only after retirement of this accepted native clear job.
            for rect in [(0, 0, WIDTH, HEIGHT), READ_RECT] {
                readback_bytes(&session, slot, &mut output, rect)?;
                check_clear(&output, bgra, rect)?;
            }
            log(format_args!(
                "SGFX_AGX_SMOKE_CLEAR_JOB_OK job={} bgra={bgra:?} stride={}\n",
                job + 1,
                OUTPUT_STRIDE
            ));
        }
        log(format_args!(
            "SGFX_AGX_SMOKE_CLEAR_PASS jobs={} {}x{}\n",
            CLEAR_COLORS.len(),
            WIDTH,
            HEIGHT
        ));
    }
    if options.sweep {
        retained_receipt = crate::sweep::run(&session, &scene.table)?;
    }
    if options.draw {
        retained_receipt = crate::draw::run(&session, &scene.table, scene.image)?;
    }
    if options.present_clear || options.present {
        if caps & abi::PRESENTATION == 0 {
            return Err("native SGFX PRESENTATION capability absent".into());
        }
        if options.present_clear {
            retained_receipt = crate::presentation::run(&session, &scene.table, false)?;
        }
        if options.present {
            retained_receipt = crate::presentation::run(&session, &scene.table, true)?;
        }
    }
    scene
        .table
        .release_texture(scene.image)
        .map_err(|e| format!("image retirement: {e:?}"))?;
    scene
        .table
        .release_buffer(scene.buffer)
        .map_err(|e| format!("buffer retirement: {e:?}"))?;
    {
        let metadata = scene
            .table
            .abi_snapshot()
            .map_err(|e| format!("retirement snapshot: {e:?}"))?;
        // SAFETY: Cold resource synchronization borrows the complete valid snapshot.
        status(
            unsafe { (api.sync_resources)(session.raw, abi::Span::from_slice(&metadata)) },
            "native retirement",
        )?;
    }
    drop(session);
    drop(context);
    drop(device);
    wait(&retained_receipt)?;
    drop(retained_receipt);
    log(format_args!("SGFX_AGX_SMOKE_CLEANUP_OK\n"));
    Ok(())
}
