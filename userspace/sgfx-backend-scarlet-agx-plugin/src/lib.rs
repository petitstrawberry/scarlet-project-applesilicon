//! SGFX ABI v2 adapter for the native Scarlet M1 AGX resource contract.
//! Object allocation, resource mirrors and destruction stay inside this DSO.
//! Upload operands are borrowed directly; the command stream is never cloned.
#![deny(unsafe_op_in_unsafe_fn)]

mod boundary;
mod engine;
mod programmable;
mod runtime;
mod transport;

pub use runtime::sgfx_backend_get_api_v2;

#[cfg(target_os = "scarlet")]
core::arch::global_asm!(".hidden __scarlet_getauxval", ".hidden __scarlet_start");
