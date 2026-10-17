use crate::engine::Transport;
use sgfx_backend_abi as abi;
use sgfx_core::ir;
use std::rc::Rc;

pub(crate) const BACKEND_ID: &[u8] = b"scarlet-agx-g13g";

#[cfg(target_os = "scarlet")]
mod native {
    use super::*;
    use sgfx_backend_scarlet_agx as agx;

    pub(crate) struct Device(pub(crate) Rc<agx::Device>);
    pub(crate) struct Native {
        device: Rc<agx::Device>,
        context: Rc<agx::Context>,
    }
    pub(crate) struct Image {
        image: agx::Image,
        context: Rc<agx::Context>,
    }
    pub(crate) struct Buffer {
        buffer: agx::Buffer,
        context: Rc<agx::Context>,
    }
    impl Drop for Image {
        fn drop(&mut self) {
            let _ = self.context.unbind_image(&self.image);
        }
    }
    impl Drop for Buffer {
        fn drop(&mut self) {
            let _ = self.context.unbind_buffer(&self.buffer);
        }
    }

    fn handle_error(e: agx::NativeHandleError) -> i32 {
        use agx::NativeHandleError as E;
        match e {
            E::InvalidHandle | E::InvalidParameter => abi::INVALID,
            E::Unsupported => abi::UNSUPPORTED,
            E::OutOfResources => abi::OUT_OF_MEMORY,
            E::NotFound => abi::INITIALIZATION_FAILED,
            E::PermissionDenied | E::SystemError(_) => abi::DEVICE_LOST,
        }
    }
    fn error(e: agx::Error) -> i32 {
        use agx::{Error as E, NativeResult as N, ValidationError as V};
        match e {
            E::Native(e) => handle_error(e),
            E::Validation(V::AbiMismatch(_) | V::NativeResult(N::InvalidAbi)) => abi::ABI_MISMATCH,
            E::Validation(V::NativeResult(N::OutOfResources)) => abi::OUT_OF_MEMORY,
            E::Validation(V::NativeResult(N::Unsupported) | V::MemoryUnsupported)
            | E::Unsupported => abi::UNSUPPORTED,
            E::Validation(V::NativeResult(N::Busy)) => abi::BUSY,
            E::Validation(V::Unavailable) => abi::INITIALIZATION_FAILED,
            E::Validation(V::DeviceLost | V::NativeResult(N::DeviceLost)) => abi::DEVICE_LOST,
            E::InvalidSize | E::Validation(V::NativeResult(N::InvalidArgument)) => abi::INVALID,
            // Corrupt kernel metadata and failed native mappings invalidate the
            // admitted connection; never misreport them as a caller IR error.
            _ => abi::DEVICE_LOST,
        }
    }
    impl Device {
        pub(crate) fn open(path: &str) -> Result<(Self, u64), i32> {
            let device = agx::Device::open(path, BACKEND_ID).map_err(error)?;
            // Context creation performs the exact dialect admission. Probe it
            // before advertising any SGFX capability on the opened device.
            let context = device.create_supported_context().map_err(error)?;
            let caps = if context.supports_image_upload() {
                abi::IMAGE_UPLOAD
            } else {
                0
            } | if context.supports_image_readback() {
                abi::IMAGE_READBACK
            } else {
                0
            };
            Ok((Self(Rc::new(device)), caps))
        }
        pub(crate) fn context(&self) -> Result<Rc<Native>, i32> {
            let context = self.0.create_supported_context().map_err(error)?;
            Ok(Rc::new(Native {
                device: self.0.clone(),
                context: Rc::new(context),
            }))
        }
    }
    impl Transport for Rc<Native> {
        type Image = Image;
        type Buffer = Buffer;
        type Import = agx::NativeHandle;
        fn supports_upload(&self) -> bool {
            self.context.supports_image_upload()
        }
        fn supports_readback(&self) -> bool {
            self.context.supports_image_readback()
        }
        fn supports_clear(&self) -> bool {
            self.context.supports_gpu_clear()
        }
        fn allocate_image(&self, desc: ir::TextureDesc) -> Result<Image, i32> {
            let image = self
                .device
                .allocate_bgra_image(desc.extent())
                .map_err(error)?;
            self.context.bind_image(&image).map_err(error)?;
            Ok(Image {
                image,
                context: self.context.clone(),
            })
        }
        fn allocate_buffer(&self, desc: ir::BufferDesc) -> Result<Buffer, i32> {
            let buffer = self
                .device
                .allocate_buffer(desc.size(), true)
                .map_err(error)?;
            self.context.bind_buffer(&buffer).map_err(error)?;
            Ok(Buffer {
                buffer,
                context: self.context.clone(),
            })
        }
        fn upload(&self, image: &mut Image, write: ir::TextureWrite<'_>) -> Result<(), i32> {
            self.context
                .upload_bgra(
                    &image.image,
                    write.data(),
                    write.bytes_per_row(),
                    write.destination(),
                )
                .map_err(error)
        }
        fn write(&self, buffer: &mut Buffer, offset: u64, bytes: &[u8]) -> Result<(), i32> {
            self.context
                .write_buffer(&buffer.buffer, offset, bytes)
                .map_err(error)
        }
        fn clear(&self, image: &mut Image, rgba: [f32; 4]) -> Result<(), i32> {
            let rect = ir::PixelRect::new(0, 0, image.image.width(), image.image.height())
                .map_err(crate::boundary::ir_error)?;
            self.context
                .clear_bgra(&image.image, rect, rgba)
                .map_err(error)
        }
        fn image_info(&self, image: &Image) -> Result<abi::ImageInfo, i32> {
            let handle = image.image.duplicate_handle().map_err(error)?;
            let value = abi::ImageInfo {
                width: image.image.width(),
                height: image.image.height(),
                handle: handle.as_raw(),
                reserved: 0,
            };
            // One owning duplicate is transferred through the documented C ABI.
            core::mem::forget(handle);
            Ok(value)
        }
        fn readback(
            &self,
            image: &Image,
            bytes: &mut [u8],
            stride: u32,
            rect: ir::PixelRect,
        ) -> Result<(), i32> {
            self.context
                .readback_bgra(&image.image, bytes, stride, rect)
                .map_err(error)
        }
        fn adopt_import(raw: i32) -> Result<Self::Import, i32> {
            // SAFETY: import_bgra transfers this native capability exactly once.
            unsafe { agx::NativeHandle::from_raw(raw) }.map_err(handle_error)
        }
        fn import(&self, handle: Self::Import, desc: ir::TextureDesc) -> Result<Image, i32> {
            let image = self
                .device
                .import_bgra_image(handle, desc.extent())
                .map_err(error)?;
            self.context.bind_image(&image).map_err(error)?;
            Ok(Image {
                image,
                context: self.context.clone(),
            })
        }
    }
}

#[cfg(target_os = "scarlet")]
pub(crate) use native::{Device, Native};

// Host negotiation and tests never issue Scarlet handle/syscall numbers on the
// host OS. This adapter cannot be constructed by open or create_context.
#[cfg(not(target_os = "scarlet"))]
mod host {
    use super::*;
    pub(crate) struct Device;
    pub(crate) enum Native {}
    pub(crate) enum Import {}
    impl Device {
        pub(crate) fn open(_: &str) -> Result<(Self, u64), i32> {
            Err(abi::UNSUPPORTED)
        }
        pub(crate) fn context(&self) -> Result<Rc<Native>, i32> {
            Err(abi::UNSUPPORTED)
        }
    }
    impl Transport for Rc<Native> {
        type Image = ();
        type Buffer = ();
        type Import = Import;
        fn supports_upload(&self) -> bool {
            false
        }
        fn supports_readback(&self) -> bool {
            false
        }
        fn supports_clear(&self) -> bool {
            false
        }
        fn allocate_image(&self, _: ir::TextureDesc) -> Result<(), i32> {
            Err(abi::UNSUPPORTED)
        }
        fn allocate_buffer(&self, _: ir::BufferDesc) -> Result<(), i32> {
            Err(abi::UNSUPPORTED)
        }
        fn upload(&self, _: &mut (), _: ir::TextureWrite<'_>) -> Result<(), i32> {
            Err(abi::UNSUPPORTED)
        }
        fn write(&self, _: &mut (), _: u64, _: &[u8]) -> Result<(), i32> {
            Err(abi::UNSUPPORTED)
        }
        fn clear(&self, _: &mut (), _: [f32; 4]) -> Result<(), i32> {
            Err(abi::UNSUPPORTED)
        }
        fn image_info(&self, _: &()) -> Result<abi::ImageInfo, i32> {
            Err(abi::UNSUPPORTED)
        }
        fn readback(&self, _: &(), _: &mut [u8], _: u32, _: ir::PixelRect) -> Result<(), i32> {
            Err(abi::UNSUPPORTED)
        }
        fn adopt_import(_: i32) -> Result<Import, i32> {
            Err(abi::UNSUPPORTED)
        }
        fn import(&self, _: Import, _: ir::TextureDesc) -> Result<(), i32> {
            Err(abi::UNSUPPORTED)
        }
    }
}
#[cfg(not(target_os = "scarlet"))]
pub(crate) use host::{Device, Native};
