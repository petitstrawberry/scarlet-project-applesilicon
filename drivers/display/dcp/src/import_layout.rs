//! Pure validation for a bounded linear DCP import. No pixels are copied.

pub const SLOT_BYTES: usize = 64 * 1024 * 1024;

/// Asahi Linux 94fb23346d522edf53722357c426a3e58030beea,
/// apple_drv.c:55-64: pitch aligned to 64, allocation rounded to 16 KiB.
/// plane.c:85-90,241-252: pitch64 and surface size=height*pitch.
/// There is no extra 24-page tail requirement for imported linear images.
pub fn mapped_bytes(
    width: u32,
    height: u32,
    stride: u32,
    allocation: u64,
    page: usize,
) -> Result<usize, &'static str> {
    if width < 32
        || height < 32
        || stride & 63 != 0
        || u64::from(stride) < u64::from(width) * 4
        || page != 16384
    {
        return Err("apple-dcp: unsupported imported surface layout");
    }
    let visible = u64::from(stride) * u64::from(height);
    // IOMFB's surface size fields are u32.
    let bytes = visible
        .checked_add(page as u64 - 1)
        .map(|n| n & !(page as u64 - 1))
        .filter(|n| visible <= u32::MAX as u64 && *n <= allocation && *n <= SLOT_BYTES as u64)
        .ok_or("apple-dcp: imported surface exceeds owned backing or slot")?;
    Ok(bytes as usize)
}

pub fn segment_valid(address: u64, length: usize, page: usize) -> bool {
    // The existing Apple DART implementation encodes 36 physical address bits.
    address != 0
        && length != 0
        && address.is_multiple_of(page as u64)
        && length.is_multiple_of(page)
        && address
            .checked_add(length as u64)
            .is_some_and(|end| end <= 1 << 36)
}

pub fn overlaps(a: u64, a_len: usize, b: u64, b_len: usize) -> bool {
    // Call only after segment_valid has checked both range ends.
    a < b + b_len as u64 && b < a + a_len as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitch64_minimal_allocation_needs_no_invented_tail() {
        assert_eq!(mapped_bytes(73, 67, 320, 32768, 16384), Ok(32768));
        assert!(mapped_bytes(73, 67, 320, 32767, 16384).is_err());
        assert!(mapped_bytes(73, 67, 292, 32768, 16384).is_err());
    }
    #[test]
    fn reject_unrepresentable_and_unsupported_layouts() {
        for (w, h, p, a, g) in [
            (31, 67, 128, 32768, 16384),
            (73, 31, 320, 32768, 16384),
            (73, 67, 320, 32768, 4096),
            (8192, 8192, 32768, 268435456, 16384),
            (u32::MAX, u32::MAX, u32::MAX, u64::MAX, 16384),
        ] {
            assert!(mapped_bytes(w, h, p, a, g).is_err());
        }
    }
    #[test]
    fn physical_extent_checks_alignment_and_dart_address_limit() {
        assert!(segment_valid(0x800000000, 32768, 16384));
        for (a, l) in [
            (0, 16384),
            (0x800000001, 16384),
            (0x800000000, 1),
            ((1 << 36) - 16384, 32768),
            (u64::MAX - 16383, 16384),
        ] {
            assert!(!segment_valid(a, l, 16384));
        }
    }
    #[test]
    fn aliases_overlap_but_adjacent_allocations_do_not() {
        assert!(overlaps(0x800000000, 32768, 0x800004000, 16384));
        assert!(!overlaps(0x800000000, 16384, 0x800004000, 16384));
    }
}
