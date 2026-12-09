//! Native resource and transfer transport for the AGX SGFX plugin.
//!
//! Discovery and resource allocation do not establish rendering, presentation,
//! or asynchronous SGFX execution support. The native module negotiates the exact
//! AGX resource/clear/Draw dialect, attaches real capabilities and performs transfers.
//! Bounded clear/Draw uses owned async kernel work and waits on completion. This crate
//! exports no plugin table and accepts no arbitrary GPU command stream.
//! Native calls and owning handles exist only on Scarlet. Host builds expose
//! device-response validation and syscall-free AIL BGRA8 layout/transfers.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(target_os = "scarlet", test))]
extern crate alloc;
#[cfg(any(target_os = "scarlet", test))]
mod attachments;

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
pub use native::{
    AttachedBuffer, AttachedImage, Buffer, CodeBuffer, CodeBufferRange, Context, Device, Error,
    Image, Info,
};
#[cfg(target_os = "scarlet")]
pub use scarlet_os::handle::{
    Handle, Handle as NativeHandle, HandleError, HandleError as NativeHandleError,
};
