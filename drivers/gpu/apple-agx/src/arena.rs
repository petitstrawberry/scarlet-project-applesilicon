//! Checked suballocation arithmetic, shared by host verification and PMM heap.

pub(crate) fn placement(
    cursor: usize,
    length: usize,
    alignment: usize,
    capacity: usize,
) -> Option<(usize, usize)> {
    if length == 0 || !alignment.is_power_of_two() {
        return None;
    }
    let start = cursor.checked_add(alignment - 1)? & !(alignment - 1);
    let end = start.checked_add(length)?;
    (end <= capacity).then_some((start, end))
}

/// Payload in 16 KiB pages. Reserve room for PMM's at-most-three 4 KiB
/// alignment-prefix pages inside a power-of-two buddy allocation. Firmware
/// records use these slabs; images use generic segmented backing instead.
pub(crate) fn slab_pages(length: usize, alignment: usize) -> Option<usize> {
    if length == 0 || !alignment.is_power_of_two() || alignment > 16384 {
        return None;
    }
    let pages = length.checked_add(16383)? / 16384;
    let budget = pages.max(15).checked_add(1)?.checked_next_power_of_two()?;
    let capacity = budget.checked_sub(1)?;
    (capacity <= 1023).then_some(capacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn many_small_records_share_one_resident_page() {
        let mut cursor = 0;
        for _ in 0..100 {
            let (start, end) = placement(cursor, 80, 64, 16384).unwrap();
            assert_eq!(start % 64, 0);
            assert!(start >= cursor);
            cursor = end;
        }
        assert!(cursor < 16384);
    }
    #[test]
    fn invalid_placement_never_advances_the_callers_cursor() {
        for (cursor, len, align, cap) in [
            (1, 1, 3, 100),
            (0, 0, 1, 100),
            (usize::MAX, 1, 64, usize::MAX),
            (63, 2, 64, 65),
        ] {
            assert_eq!(placement(cursor, len, align, cap), None);
        }
        assert_eq!(placement(1, 63, 64, 127), Some((64, 127)));
    }
    #[test]
    fn pmm_alignment_padding_fits_in_the_same_buddy_order() {
        for size in [1, 16384, 16385, 15 * 16384, 16 * 16384, 128 * 16384] {
            let pages = slab_pages(size, 64).unwrap();
            assert!(pages * 16384 >= size);
            assert!((pages + 1).is_power_of_two());
            assert!(pages * 4 + 3 <= (pages + 1) * 4);
        }
        assert_eq!(slab_pages(usize::MAX, 64), None);
        assert_eq!(slab_pages(1, 32768), None);
    }
}
