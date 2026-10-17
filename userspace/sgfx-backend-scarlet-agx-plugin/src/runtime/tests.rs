use super::*;
use core::mem::{MaybeUninit, size_of};

fn host() -> abi::HostInfo {
    abi::HostInfo {
        size: size_of::<abi::HostInfo>() as u32,
        reserved: 0,
        cpu_features: 0,
    }
}

#[test]
fn complete_table_negotiates_without_opening_native_device() {
    let mut table = MaybeUninit::<abi::BackendApi>::uninit();
    unsafe {
        ptr::write_bytes(
            table.as_mut_ptr().cast::<u8>(),
            0xa5,
            size_of::<abi::BackendApi>(),
        )
    };
    assert_eq!(
        unsafe {
            sgfx_backend_get_api_v2(1, size_of::<abi::BackendApi>(), &host(), table.as_mut_ptr())
        },
        abi::ABI_MISMATCH
    );
    assert!(
        unsafe {
            std::slice::from_raw_parts(table.as_ptr().cast::<u8>(), size_of::<abi::BackendApi>())
        }
        .iter()
        .all(|b| *b == 0xa5)
    );
    assert_eq!(
        unsafe {
            sgfx_backend_get_api_v2(2, size_of::<abi::BackendApi>(), &host(), table.as_mut_ptr())
        },
        abi::OK
    );
    let table = unsafe { table.assume_init() };
    assert_eq!(table.size, 224);
    assert_eq!(table.version, 2);
    assert_eq!(&table.name[..b"scarlet-agx\0".len()], b"scarlet-agx\0");
    assert_eq!(
        &table.gpu_backend[..b"scarlet-agx-g13g\0".len()],
        b"scarlet-agx-g13g\0"
    );
    assert_eq!(size_of::<abi::Batch>(), 32);
    assert_eq!(size_of::<abi::SubmitResult>(), 16);
}

#[test]
fn errors_initialize_every_owned_output() {
    let mut output = ptr::dangling_mut();
    let mut caps = !0;
    assert_eq!(
        unsafe {
            open(
                Span {
                    data: ptr::null(),
                    len: 1,
                },
                &mut output,
                &mut caps,
            )
        },
        abi::INVALID
    );
    assert!(output.is_null());
    assert_eq!(caps, 0);
    let mut context = ptr::dangling_mut();
    assert_eq!(
        unsafe { create_context(ptr::null_mut(), &mut context) },
        abi::INVALID
    );
    assert!(context.is_null());
    let mut s = ptr::dangling_mut();
    caps = !0;
    assert_eq!(
        unsafe {
            create_session(
                ptr::null_mut(),
                Span::from_slice(&[]),
                Span::from_slice(&[]),
                &mut s,
                &mut caps,
            )
        },
        abi::INVALID
    );
    assert!(s.is_null());
    assert_eq!(caps, 0);
    let mut i = abi::ImageInfo {
        width: 1,
        height: 1,
        handle: 90,
        reserved: 1,
    };
    assert_eq!(unsafe { image(ptr::null_mut(), 0, &mut i) }, abi::INVALID);
    assert_eq!((i.width, i.height, i.handle, i.reserved), (0, 0, -1, 0));
    let mut result = abi::SubmitResult {
        disposition: abi::ACCEPTED,
        error: abi::OK,
        receipt: ptr::dangling_mut(),
    };
    unsafe { submit(ptr::null_mut(), ptr::null(), &mut result) };
    assert_eq!(
        (result.disposition, result.error),
        (abi::REJECTED, abi::INVALID)
    );
    assert!(result.receipt.is_null());
    let mut completion = abi::COMPLETE;
    assert_eq!(
        unsafe { wait(ptr::null_mut(), 0, &mut completion) },
        abi::INVALID
    );
    assert_eq!(completion, abi::PENDING);
}

#[test]
fn synchronous_receipts_are_independent_and_terminal_under_concurrent_observation() {
    let receipt = owned(Receipt { code: abi::OK }).unwrap();
    let address = receipt as usize;
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(move || {
                for timeout in [0, 1, u64::MAX] {
                    let mut state = abi::PENDING;
                    assert_eq!(
                        unsafe { wait(address as Object, timeout, &mut state) },
                        abi::OK
                    );
                    assert_eq!(state, abi::COMPLETE);
                }
            });
        }
    });
    unsafe { drop_receipt(receipt.cast()) };
    let failure = owned(Receipt {
        code: abi::DEVICE_LOST,
    })
    .unwrap();
    let mut state = abi::COMPLETE;
    assert_eq!(
        unsafe { wait(failure.cast(), 0, &mut state) },
        abi::DEVICE_LOST
    );
    assert_eq!(state, abi::PENDING);
    unsafe { drop_receipt(failure.cast()) };
}

#[test]
fn null_destructors_and_misaligned_outputs_are_rejected_without_access() {
    unsafe {
        drop_device(ptr::null_mut());
        drop_context(ptr::null_mut());
        drop_session(ptr::null_mut());
        drop_receipt(ptr::null_mut());
    }
    assert_eq!(
        unsafe {
            image(
                ptr::null_mut(),
                0,
                ptr::dangling_mut::<u8>().cast::<abi::ImageInfo>(),
            )
        },
        abi::INVALID
    );
    assert_eq!(
        unsafe {
            sgfx_backend_get_api_v2(
                2,
                size_of::<abi::BackendApi>(),
                ptr::null(),
                ptr::null_mut(),
            )
        },
        abi::INVALID
    );
}
