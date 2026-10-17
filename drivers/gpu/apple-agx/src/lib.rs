// SPDX-License-Identifier: GPL-2.0-only
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
extern crate alloc;

#[cfg(any(target_os = "none", test))]
mod arena;
pub mod reservation;

#[cfg(any(target_os = "none", test))]
pub mod retirement;

#[cfg(target_os = "none")]
pub mod tables;

#[cfg(target_os = "none")]
pub mod uat;

#[cfg(target_os = "none")]
pub mod resources;

#[cfg(target_os = "none")]
pub mod heap;

#[cfg(target_os = "none")]
pub mod firmware;

#[cfg(target_os = "none")]
pub mod bootstrap;

#[cfg(target_os = "none")]
mod clear_storage;
#[cfg(target_os = "none")]
mod draw_storage;
#[cfg(target_os = "none")]
pub mod job_compute;
#[cfg(any(target_os = "none", test))]
pub mod job_graphics;
#[cfg(target_os = "none")]
mod probe;
#[cfg(any(target_os = "none", test))]
pub mod workqueue;

#[cfg(target_os = "none")]
pub mod backend;

#[cfg(any(target_os = "none", test))]
pub mod service;

#[cfg(target_os = "none")]
mod runtime;

#[cfg(target_os = "none")]
pub use runtime::force_link;

#[cfg(not(target_os = "none"))]
pub fn force_link() {}
