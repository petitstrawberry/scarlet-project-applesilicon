//! Host-only discovery, dlopen and ABI negotiation for a host-built AGX DSO.
#[cfg(target_os = "scarlet")]
compile_error!("this verification program must never run against native GPU hardware");

use sgfx_backend_abi as abi;
use sgfx_backend_loader::{LoadedBackend, discover};
use std::{ptr, sync::Arc};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::env::args()
        .nth(1)
        .ok_or("missing staged host driver directory")?;
    let manifest = discover(&[directory], "scarlet-agx-g13g", Some("scarlet-agx"))?;
    let loaded = LoadedBackend::load(&manifest)?;
    if loaded.name != "scarlet-agx"
        || loaded.gpu_backend != "scarlet-agx-g13g"
        || loaded.api.version != 2
        || loaded.api.size != 224
        || loaded.driver.is_some()
        || loaded.ycbcr.is_some()
        || loaded.program_release.is_some()
    {
        return Err("incorrect ABI table or unsupported extension published".into());
    }
    if !Arc::ptr_eq(&loaded, &LoadedBackend::load(&manifest)?) {
        return Err("loader did not reuse the resident DSO".into());
    }
    let mut object = ptr::dangling_mut();
    let mut caps = !0;
    let result =
        unsafe { (loaded.api.open)(abi::Span::from_slice(b"/dev/gpu0"), &mut object, &mut caps) };
    if result != abi::UNSUPPORTED || !object.is_null() || caps != 0 {
        return Err("host entry must reject native device access and initialize outputs".into());
    }
    let mut image = abi::ImageInfo {
        width: 1,
        height: 1,
        handle: 0,
        reserved: 1,
    };
    let result = unsafe { (loaded.api.image)(ptr::null_mut(), 0, &mut image) };
    if result != abi::INVALID
        || (image.width, image.height, image.handle, image.reserved) != (0, 0, -1, 0)
    {
        return Err("invalid session output was not initialized across the DSO boundary".into());
    }
    println!(
        "SGFX loader: descriptor discovery, dlopen, v2 negotiation, cache reuse and output ownership passed"
    );
    Ok(())
}
