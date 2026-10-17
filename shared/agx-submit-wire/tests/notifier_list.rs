//! Empty-list initialization regression for the real FW null dereference.
use agx_submit_wire::{
    Error,
    queue::{NOTIFIER_LIST_SIZE, initialize_notifier_list},
};

#[test]
fn empty_list_matches_m1n1_constructor_and_faulting_firmware_walk() {
    let address = 0xffff_ffac_0000_0000u64;
    let mut bytes = [0xcc; NOTIFIER_LIST_SIZE + 8];
    initialize_notifier_list(&mut bytes, address).unwrap();
    assert_eq!(
        &bytes[..24],
        &[
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xac, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0,
        ]
    );
    assert_eq!(&bytes[24..], &[0xcc; 8]);
    let load = |gpu: u64| {
        let offset = usize::try_from(gpu.checked_sub(address).unwrap()).unwrap();
        u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
    };
    // Actual disassembly at PC ...fb24 follows the second of these loads.
    // Before this fix the first load returned null and the second faulted at 8.
    let last_head = load(address + 8);
    assert_eq!(last_head, address);
    assert_ne!(last_head, bytes.as_ptr() as usize as u64);
    let head = load(last_head + 8);
    assert_eq!(load(head), 0); // Firmware's following cbz takes the empty branch.
}

#[test]
fn rejected_storage_and_gpu_ranges_never_modify_the_destination() {
    let mut short = [0xcc; NOTIFIER_LIST_SIZE - 1];
    assert_eq!(
        initialize_notifier_list(&mut short, 0xffff_ffac_0000_0000),
        Err(Error::BufferTooSmall)
    );
    assert!(short.iter().all(|byte| *byte == 0xcc));
    for address in [
        0,
        0xffff_ffac_0000_0001,
        0x1234_ffac_0000_0000,
        u64::MAX & !3,
        (1u64 << 39) - 16,
    ] {
        let mut bytes = [0xcc; NOTIFIER_LIST_SIZE];
        assert_eq!(
            initialize_notifier_list(&mut bytes, address),
            Err(Error::InvalidAddress)
        );
        assert_eq!(bytes, [0xcc; NOTIFIER_LIST_SIZE]);
    }
}
