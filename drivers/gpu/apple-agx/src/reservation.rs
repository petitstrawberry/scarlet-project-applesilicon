//! Checked boot reservation descriptions. Validation does not claim ownership
//! or prove PMM exclusion; the native caller must establish those separately.
use agx_uat::PAGE_SIZE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub address: u64,
    pub length: usize,
}

impl Region {
    fn end(self) -> Result<u64, &'static str> {
        let end = self
            .address
            .checked_add(self.length as u64)
            .ok_or("apple-agx: reserved range overflow")?;
        if self.length == 0 || end > 1 << 40 {
            return Err("apple-agx: reservation outside M1 physical range");
        }
        Ok(end)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BootRegions {
    ttbs: Region,
    pagetables: Region,
    handoff: Region,
}

impl BootRegions {
    pub fn new(ttbs: Region, pagetables: Region, handoff: Region) -> Result<Self, &'static str> {
        let regions = [ttbs, pagetables, handoff];
        for (i, region) in regions.iter().enumerate() {
            let end = region.end()?;
            if region.address % PAGE_SIZE != 0 {
                return Err("apple-agx: reservation is not 16 KiB aligned");
            }
            for other in &regions[..i] {
                if region.address < other.end()? && other.address < end {
                    return Err("apple-agx: boot reservations overlap");
                }
            }
        }
        if ttbs.length < 64 * 16
            || pagetables.length < PAGE_SIZE as usize
            || !pagetables.length.is_multiple_of(PAGE_SIZE as usize)
            || handoff.length < agx_firmware::Handoff::SIZE
        {
            return Err("apple-agx: boot reservation too small or malformed");
        }
        Ok(Self {
            ttbs,
            pagetables,
            handoff,
        })
    }

    pub const fn ttbs(self) -> Region {
        self.ttbs
    }
    pub const fn pagetables(self) -> Region {
        self.pagetables
    }
    pub const fn handoff(self) -> Region {
        self.handoff
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn regions() -> [Region; 3] {
        [
            Region {
                address: 0x8_0000_0000,
                length: 0x4000,
            },
            Region {
                address: 0x8_0000_4000,
                length: 0x4000,
            },
            Region {
                address: 0x8_0000_8000,
                length: 0x4000,
            },
        ]
    }

    #[test]
    fn valid_reservations_are_adjacent_and_keep_exact_sizes() {
        let [a, b, c] = regions();
        let boot = BootRegions::new(a, b, c).unwrap();
        assert_eq!(boot.ttbs(), a);
        assert_eq!(boot.pagetables(), b);
        assert_eq!(boot.handoff(), c);
    }

    #[test]
    fn malformed_reservations_are_rejected_before_mapping() {
        let [a, b, c] = regions();
        for bad in [
            Region {
                address: a.address + 4096,
                ..a
            },
            Region { length: 1023, ..a },
            Region {
                address: 1 << 40,
                ..a
            },
            Region {
                address: u64::MAX - 0x3fff,
                ..a
            },
        ] {
            assert!(BootRegions::new(bad, b, c).is_err());
        }
        assert!(BootRegions::new(a, a, c).is_err());
        assert!(
            BootRegions::new(
                a,
                Region {
                    length: 0x5000,
                    ..b
                },
                c
            )
            .is_err()
        );
        assert!(
            BootRegions::new(
                a,
                b,
                Region {
                    length: agx_firmware::Handoff::SIZE - 1,
                    ..c
                }
            )
            .is_err()
        );
    }
}
