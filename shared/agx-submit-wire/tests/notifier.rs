// SPDX-License-Identifier: GPL-2.0-only OR MIT
use agx_submit_wire::{Firmware, queue};

#[test]
fn notifier_control_and_version_tail_match_asahi_initialization() {
    for firmware in [Firmware::V12_3, Firmware::V13_5] {
        let mut bytes = [0xa5; 0xb8];
        queue::initialize_notifier(&mut bytes, firmware, 0xffff_ffac_0000_1000, 7).unwrap();
        assert_eq!(&bytes[0x10..0x14], &0x50u32.to_le_bytes());
        assert_eq!(&bytes[8..12], &7u32.to_le_bytes());
        if firmware == Firmware::V13_5 {
            assert_eq!(&bytes[0xa8..0xb0], &u64::MAX.to_le_bytes());
        }
        assert!(
            bytes[queue::notifier_size(firmware)..]
                .iter()
                .all(|v| *v == 0xa5)
        );
    }
}
