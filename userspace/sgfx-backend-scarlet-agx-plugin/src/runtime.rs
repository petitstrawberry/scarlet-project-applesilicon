use crate::{
    boundary::*,
    engine::{Engine, Transport},
    transport::{BACKEND_ID, Device, Native},
};
use sgfx_backend_abi::{self as abi, Object, Span};
use sgfx_core::ir;
use std::{ptr, rc::Rc};

type Session = Engine<Rc<Native>>;
// Immutable terminal state: observations are thread safe and independent of
// device/context/session life. No asynchronous GPU support is advertised.
struct Receipt {
    code: i32,
}

fn status(value: Result<(), i32>) -> i32 {
    value.err().unwrap_or(abi::OK)
}
fn owned<T>(value: T) -> Result<*mut T, i32> {
    let layout = std::alloc::Layout::new::<T>();
    if layout.size() == 0 {
        return Ok(Box::into_raw(Box::new(value)));
    }
    // SAFETY: layout describes T and every successful allocation is initialized
    // once and later destroyed by this DSO with the same global allocator.
    let p = unsafe { std::alloc::alloc(layout) }.cast::<T>();
    if p.is_null() {
        return Err(abi::OUT_OF_MEMORY);
    }
    unsafe { p.write(value) };
    Ok(p)
}
unsafe fn session<'a>(p: Object) -> Result<&'a mut Session, i32> {
    let value = unsafe { object_mut::<Session>(p) }?;
    if value.poisoned {
        Err(abi::DEVICE_LOST)
    } else {
        Ok(value)
    }
}
unsafe fn drop_owned<T>(p: Object) {
    if valid_pointer(p.cast::<T>()) {
        unsafe { drop(Box::from_raw(p.cast::<T>())) };
    }
}

unsafe extern "C" fn open(path: Span<u8>, out: *mut Object, caps: *mut u64) -> i32 {
    if valid_pointer(out) {
        unsafe { out.write(ptr::null_mut()) };
    }
    if valid_pointer(caps) {
        unsafe { caps.write(0) };
    }
    if !valid_pointer(out) || !valid_pointer(caps) {
        return abi::INVALID;
    }
    status((|| {
        let path = std::str::from_utf8(unsafe { span(path) }?).map_err(|_| abi::INVALID)?;
        if path.is_empty() || path.as_bytes().contains(&0) {
            return Err(abi::INVALID);
        }
        let (device, flags) = Device::open(path)?;
        let value = owned(device)?;
        unsafe {
            out.write(value.cast());
            caps.write(flags);
        }
        Ok(())
    })())
}
unsafe extern "C" fn drop_device(p: Object) {
    unsafe { drop_owned::<Device>(p) };
}
unsafe extern "C" fn create_context(p: Object, out: *mut Object) -> i32 {
    if !valid_pointer(out) {
        return abi::INVALID;
    }
    unsafe { out.write(ptr::null_mut()) };
    status((|| {
        let value = unsafe { object_mut::<Device>(p) }?.context()?;
        unsafe { out.write(owned(value)?.cast()) };
        Ok(())
    })())
}
unsafe extern "C" fn drop_context(p: Object) {
    unsafe { drop_owned::<Rc<Native>>(p) };
}
unsafe extern "C" fn create_session(
    p: Object,
    metadata: Span<u64>,
    targets: Span<u32>,
    out: *mut Object,
    caps: *mut u64,
) -> i32 {
    if valid_pointer(out) {
        unsafe { out.write(ptr::null_mut()) };
    }
    if valid_pointer(caps) {
        unsafe { caps.write(0) };
    }
    if !valid_pointer(out) || !valid_pointer(caps) {
        return abi::INVALID;
    }
    status((|| {
        let native = unsafe { object_mut::<Rc<Native>>(p) }?;
        let value = Session::new(native.clone(), unsafe { span(metadata) }?, unsafe {
            span(targets)
        }?)?;
        unsafe { out.write(owned(value)?.cast()) };
        Ok(())
    })())
}
unsafe extern "C" fn drop_session(p: Object) {
    unsafe { drop_owned::<Session>(p) };
}
unsafe extern "C" fn sync_resources(p: Object, metadata: Span<u64>) -> i32 {
    status((|| unsafe { session(p) }?.sync(unsafe { span(metadata) }?))())
}
unsafe extern "C" fn image(p: Object, slot: u32, out: *mut abi::ImageInfo) -> i32 {
    if !valid_pointer(out) {
        return abi::INVALID;
    }
    unsafe {
        out.write(abi::ImageInfo {
            handle: -1,
            ..Default::default()
        })
    };
    status((|| {
        let value = unsafe { session(p) }?.image(slot)?;
        unsafe { out.write(value) };
        Ok(())
    })())
}
unsafe extern "C" fn readback(
    p: Object,
    slot: u32,
    out: *mut u8,
    len: usize,
    stride: u32,
    rect: abi::Rect,
) -> i32 {
    status((|| {
        validate_span(out, len)?;
        let value = unsafe { session(p) }?;
        let rect = ir::PixelRect::new(rect.x, rect.y, rect.width, rect.height).map_err(ir_error)?;
        let bytes = if len == 0 {
            &mut []
        } else {
            unsafe { std::slice::from_raw_parts_mut(out, len) }
        };
        value.readback(slot, bytes, stride, rect)
    })())
}
unsafe extern "C" fn import_bgra(p: Object, slot: u32, raw: i32) -> i32 {
    status((|| {
        let owned = <Rc<Native> as Transport>::adopt_import(raw)?;
        unsafe { session(p) }?.import(slot, owned)
    })())
}
unsafe extern "C" fn release_import(p: Object, slot: u32) -> i32 {
    status((|| unsafe { session(p) }?.release_import(slot))())
}
unsafe extern "C" fn execute(p: Object, batch: *const abi::Batch) -> i32 {
    status((|| {
        let s = unsafe { session(p) }?;
        let batch = *unsafe { object_ref(batch) }?;
        validate_span(batch.words.data, batch.words.len)?;
        unsafe { s.execute(batch) }.map_err(|failure| {
            if failure.changed {
                abi::DEVICE_LOST
            } else {
                failure.code
            }
        })
    })())
}
unsafe extern "C" fn submit(p: Object, batch: *const abi::Batch, out: *mut abi::SubmitResult) {
    if !valid_pointer(out) {
        return;
    }
    unsafe { out.write(abi::SubmitResult::default()) };
    let result = (|| {
        let s = unsafe { session(p) }?;
        let batch = *unsafe { object_ref(batch) }?;
        validate_span(batch.words.data, batch.words.len)?;
        // Allocate the independent completion owner before any native mutation.
        let receipt = owned(Receipt { code: abi::OK })?;
        match unsafe { s.execute(batch) } {
            Ok(()) => Ok(abi::SubmitResult {
                disposition: abi::ACCEPTED,
                error: abi::OK,
                receipt: receipt.cast(),
            }),
            Err(failure) if failure.changed => {
                unsafe { (*receipt).code = failure.code };
                Ok(abi::SubmitResult {
                    disposition: abi::PARTIAL,
                    error: failure.code,
                    receipt: receipt.cast(),
                })
            }
            Err(failure) => {
                unsafe { drop(Box::from_raw(receipt)) };
                Err(failure.code)
            }
        }
    })();
    unsafe {
        out.write(result.unwrap_or_else(|error| abi::SubmitResult {
            error,
            ..Default::default()
        }))
    };
}
unsafe extern "C" fn wait(p: Object, _timeout: u64, out: *mut u32) -> i32 {
    if !valid_pointer(out) {
        return abi::INVALID;
    }
    unsafe { out.write(abi::PENDING) };
    status((|| {
        let receipt = unsafe { object_ref(p.cast::<Receipt>()) }?;
        if receipt.code != abi::OK {
            return Err(receipt.code);
        }
        unsafe { out.write(abi::COMPLETE) };
        Ok(())
    })())
}
unsafe extern "C" fn drop_receipt(p: Object) {
    unsafe { drop_owned::<Receipt>(p) };
}

/// Obtain the complete SGFX v2 table without opening a device.
/// # Safety
/// `host` must be readable and `out` writable for the negotiated record. Calls
/// through the returned table must obey the SGFX ABI ownership contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sgfx_backend_get_api_v2(
    version: u32,
    size: usize,
    host: *const abi::HostInfo,
    out: *mut abi::BackendApi,
) -> i32 {
    if let Err(code) = check_api(version, size, out) {
        return code;
    }
    let _host = match unsafe { host_info(host) } {
        Ok(host) => host,
        Err(code) => return code,
    };
    #[cfg(all(target_arch = "aarch64", target_os = "scarlet"))]
    if _host.cpu_features & abi::CPU_AARCH64_LSE != 0 {
        unsafe extern "C" {
            fn __rust_enable_lse();
        }
        unsafe { __rust_enable_lse() };
    }
    unsafe {
        out.write(abi::BackendApi {
            version: abi::VERSION,
            size: core::mem::size_of::<abi::BackendApi>() as u32,
            name: name(b"scarlet-agx"),
            gpu_backend: name(BACKEND_ID),
            open,
            drop_device,
            create_context,
            drop_context,
            create_session,
            drop_session,
            sync_resources,
            image,
            readback,
            import_bgra,
            release_import,
            execute,
            submit,
            wait,
            drop_receipt,
        })
    };
    abi::OK
}

#[cfg(test)]
mod tests;
