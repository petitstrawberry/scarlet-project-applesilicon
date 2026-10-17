//! Borrow the named M1 boot reservations from FDT, without copying firmware.
use crate::reservation::{BootRegions, Region};
use agx_firmware::{FirmwareCompat, initdata::CalibrationBlobs};
use scarlet::device::{DeviceInfo, fdt::FdtManager, platform::PlatformDeviceInfo};

pub struct FirmwareResources {
    pub compat: FirmwareCompat,
    pub regions: BootRegions,
}

struct ReservedBlob {
    address: usize,
    logical_size: usize,
}
impl Drop for ReservedBlob {
    fn drop(&mut self) {
        scarlet::vm::iounmap(self.address);
    }
}
impl ReservedBlob {
    unsafe fn map(
        device: &PlatformDeviceInfo,
        name: &str,
        size_name: &str,
        expected: usize,
    ) -> Result<Self, &'static str> {
        let region = named_region(device, name)?;
        let property = device
            .property(size_name)
            .ok_or("apple-agx: logical calibration size missing")?;
        let bytes = property.value();
        let logical_size = cell(bytes, 0)
            .filter(|_| bytes.len() == 4)
            .ok_or("apple-agx: malformed logical calibration size")?
            as usize;
        scarlet::println!(
            "[apple-agx] {}: PA={:#x} reserved={:#x} logical={:#x} expected={:#x}",
            name,
            region.address,
            region.length,
            logical_size,
            expected
        );
        if logical_size != expected
            || logical_size > region.length
            || region.address % agx_uat::PAGE_SIZE != 0
            || region
                .address
                .checked_add(region.length as u64)
                .is_none_or(|end| end > 1 << 40)
        {
            return Err("apple-agx: calibration reservation does not match M1 ABI");
        }
        let address = scarlet::vm::memremap_normal(region.address, region.length)
            .map_err(|_| "apple-agx: cannot map calibration reservation")?;
        Ok(Self {
            address,
            logical_size,
        })
    }
    fn bytes(&self) -> &[u8] {
        // SAFETY: the validated mapped reservation remains owned by this guard;
        // map_calibration's contract excludes concurrent mutation of blobs.
        unsafe { core::slice::from_raw_parts(self.address as *const u8, self.logical_size) }
    }
}

/// Temporary CPU mappings, without an intermediate copy of calibration data.
/// InitData copies directly from these boot blobs to mutable resident storage.
pub struct Calibration {
    a: ReservedBlob,
    b: ReservedBlob,
    globals: ReservedBlob,
}
impl Calibration {
    pub fn blobs(&self) -> CalibrationBlobs<'_> {
        CalibrationBlobs {
            hw_a: self.a.bytes(),
            hw_b: self.b.bytes(),
            globals: self.globals.bytes(),
        }
    }
}

fn cell(bytes: &[u8], index: usize) -> Option<u32> {
    let start = index.checked_mul(4)?;
    Some(u32::from_be_bytes(
        bytes.get(start..start.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn named_region(device: &PlatformDeviceInfo, name: &str) -> Result<Region, &'static str> {
    let names = device
        .property("memory-region-names")
        .ok_or("apple-agx: memory-region-names missing")?
        .value();
    let refs = device
        .property("memory-region")
        .ok_or("apple-agx: memory-region missing")?
        .value();
    if names.last() != Some(&0) || refs.len() % 4 != 0 {
        return Err("apple-agx: malformed reservation names or phandles");
    }
    let mut found = None;
    for (index, bytes) in names[..names.len() - 1]
        .split(|byte| *byte == 0)
        .enumerate()
    {
        if bytes == name.as_bytes() {
            if found.is_some() {
                return Err("apple-agx: duplicate reservation name");
            }
            found = Some(cell(refs, index).ok_or("apple-agx: missing reservation phandle")?);
        }
    }
    let phandle = found.ok_or(match name {
        "ttbs" => "apple-agx: ttbs reservation reference missing",
        "pagetables" => "apple-agx: pagetables reservation reference missing",
        "handoff" => "apple-agx: handoff reservation reference missing",
        "hw-cal-a" => "apple-agx: hw-cal-a reservation reference missing",
        "hw-cal-b" => "apple-agx: hw-cal-b reservation reference missing",
        "globals" => "apple-agx: globals reservation reference missing",
        _ => "apple-agx: required reservation missing",
    })?;
    if phandle == 0 || phandle == u32::MAX {
        return Err("apple-agx: invalid reservation phandle");
    }
    let fdt = FdtManager::get_manager()
        .get_fdt()
        .ok_or("apple-agx: no FDT")?;
    // A reference to arbitrary RAM is insufficient: require /reserved-memory.
    let reserved = fdt
        .find_node("/reserved-memory")
        .ok_or("apple-agx: no reserved-memory")?;
    for node in reserved.children() {
        let id = node
            .property("phandle")
            .or_else(|| node.property("linux,phandle"))
            .and_then(|property| cell(property.value, 0));
        if id != Some(phandle) {
            continue;
        }
        if node.property("reusable").is_some() {
            return Err("apple-agx: firmware reservation is reusable");
        }
        // U-Boot exposes no-map regions as EFI_RESERVED, excluding their
        // storage from the usable Limine map that Scarlet gives to its PMM.
        if !node
            .property("no-map")
            .is_some_and(|property| property.value.is_empty())
        {
            return Err("apple-agx: firmware reservation must have empty no-map");
        }
        let mut regions = node.reg().ok_or("apple-agx: reserved reg missing")?;
        let first = regions.next().ok_or("apple-agx: reserved reg empty")?;
        if regions.next().is_some() {
            return Err("apple-agx: multiple reserved ranges unsupported");
        }
        return Ok(Region {
            address: first.starting_address as u64,
            length: first.size.ok_or("apple-agx: reserved size missing")?,
        });
    }
    Err("apple-agx: reservation is not boot-reserved memory")
}

impl FirmwareResources {
    /// # Safety
    /// m1n1 supplied trusted, immutable, resident blobs for this exact M1 and
    /// firmware ABI. All aliases must be Normal WB; exclude CPU/FW writers
    /// throughout the returned mapping guard's lifetime. PMM must exclude them.
    pub unsafe fn map_calibration(
        &self,
        device: &PlatformDeviceInfo,
    ) -> Result<Calibration, &'static str> {
        let layout = self.compat.calibration_layout();
        Ok(Calibration {
            a: unsafe {
                ReservedBlob::map(device, "hw-cal-a", "debug,hw-cal-a-size", layout.hw_a_size)
            }?,
            b: unsafe {
                ReservedBlob::map(device, "hw-cal-b", "debug,hw-cal-b-size", layout.hw_b_size)
            }?,
            globals: unsafe {
                ReservedBlob::map(device, "globals", "debug,globals-size", layout.globals_size)
            }?,
        })
    }

    pub fn from_device(device: &PlatformDeviceInfo) -> Result<Self, &'static str> {
        if !device.compatible().contains(&"apple,agx-t8103") {
            return Err("apple-agx: only M1 t8103 is supported");
        }
        let property = device
            .property("apple,firmware-compat")
            .ok_or("apple-agx: firmware compatibility missing")?;
        let compat = FirmwareCompat::parse_fdt(property.value())
            .map_err(|_| "apple-agx: unsupported or malformed firmware compatibility")?;
        let regions = BootRegions::new(
            named_region(device, "ttbs")?,
            named_region(device, "pagetables")?,
            named_region(device, "handoff")?,
        )?;
        Ok(Self { compat, regions })
    }
}
