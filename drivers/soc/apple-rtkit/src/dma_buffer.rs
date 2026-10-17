//! RTKit sizes are in 4 KiB units; a remote MMU may have larger pages.

// Asahi APPLE_RTKIT_BUFFER_REQUEST_IOVA is bits 43:0. M1 AGX uses both high
// bits lost by a 42-bit mask (rtkit.c at the AGX attribution checkpoint).
pub(super) const ADDRESS_MASK: u64 = 0x0000_0fff_ffff_ffff;
pub(super) fn wire_address(address: u64) -> Option<u64> {
    (address & !ADDRESS_MASK == 0).then_some(address)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Layout {
    pub bytes: usize,
    pub pages: usize,
    pub align_pages: usize,
}

pub(super) fn layout(request: usize, granule: usize, cpu_page: usize) -> Option<Layout> {
    if request == 0 || !cpu_page.is_power_of_two() || !granule.is_power_of_two() {
        return None;
    }
    let alignment = granule.max(cpu_page);
    let bytes = request.checked_add(alignment - 1)? & !(alignment - 1);
    Some(Layout {
        bytes,
        pages: bytes / cpu_page,
        align_pages: alignment / cpu_page,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_buffer_addresses_preserve_all_44_bits() {
        let agx = 0x0000_0fae_0000_4000;
        assert_eq!(wire_address(agx), Some(agx));
        assert_eq!((agx | (0x12 << 44) | (1 << 52)) & ADDRESS_MASK, agx);
        assert_eq!(wire_address(ADDRESS_MASK), Some(ADDRESS_MASK));
        assert_eq!(wire_address(1 << 44), None);
        assert_eq!(wire_address(0xffff_ffae_0000_4000), None);
    }

    #[test]
    fn agx_maps_and_zeroes_the_entire_remote_page() {
        assert_eq!(
            layout(4096, 16384, 4096),
            Some(Layout {
                bytes: 16384,
                pages: 4,
                align_pages: 4
            })
        );
        assert_eq!(
            layout(20480, 16384, 4096),
            Some(Layout {
                bytes: 32768,
                pages: 8,
                align_pages: 4
            })
        );
        assert_eq!(layout(16384, 16384, 4096).unwrap().bytes, 16384);
    }

    #[test]
    fn cpu_and_dart_granules_remain_valid() {
        assert_eq!(layout(4096, 4096, 4096).unwrap().pages, 1);
        assert_eq!(layout(4096, 4096, 16384).unwrap().bytes, 16384);
        assert_eq!(layout(8192, 16384, 4096).unwrap().align_pages, 4);
    }

    #[test]
    fn invalid_or_overflowing_layouts_are_rejected_before_allocation() {
        for (request, granule, cpu) in [
            (0, 16384, 4096),
            (4096, 0, 4096),
            (4096, 12288, 4096),
            (4096, 16384, 0),
            (usize::MAX, 16384, 4096),
        ] {
            assert_eq!(layout(request, granule, cpu), None);
        }
    }
}
