//! Native resource and transfer transport for the AGX SGFX plugin.
//!
//! Discovery and resource allocation do not establish rendering, presentation,
//! or asynchronous execution support. The native module negotiates the exact
//! AGX resource dialect, attaches real capabilities and performs synchronous
//! transfers. It exports no plugin table and accepts no opaque GPU commands.
//! Native calls and owning handles exist only on Scarlet. Host builds expose
//! device-response validation and syscall-free AIL BGRA8 layout/transfers.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

pub use sgfx_core::ir::{Extent2D, PixelRect};

pub mod layout;
pub mod policy;
pub use policy::{BACKEND_ID, DIALECT_TOKEN, TRANSFER_DIALECT_INFO};
mod validation;
pub use validation::{
    Admission, DeviceInfoView, DeviceState, NativeResult, ValidationError, validate_device_info,
    validate_response,
};

#[cfg(target_os = "scarlet")]
mod native;
#[cfg(target_os = "scarlet")]
pub use native::{AttachedBuffer, AttachedImage, Buffer, Context, Device, Error, Image, Info};
#[cfg(target_os = "scarlet")]
pub use scarlet_os::handle::{
    Handle, Handle as NativeHandle, HandleError, HandleError as NativeHandleError,
};
