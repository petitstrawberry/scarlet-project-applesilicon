// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! G13 tiled vertex-buffer and scene descriptors. Memory comes from the caller's
//! PMM/UAT allocation pools. This does not allocate, grow or free GPU memory.
use crate::{Error, Firmware, GpuRange, Le64, Stamp, Writer, address};
use core::mem::{offset_of, size_of};

pub const TVB_PAGE_SIZE: usize = 0x8000;
pub const TVB_BLOCK_SIZE: usize = 4 * TVB_PAGE_SIZE;
pub const CONTROL_SIZE: usize = 0x40;
pub const COUNTER_SIZE: usize = 0x40;
pub const STATS_SIZE: usize = 0x40;
pub const INIT_COMMAND_SIZE: usize = 0x20;

pub struct Storage<'a> {
    pub info: &'a mut [u8],
    pub pages: &'a mut [u8],
    pub blocks: &'a mut [u8],
    pub control: &'a mut [u8],
    pub counter: &'a mut [u8],
    pub stats: &'a mut [u8],
}
#[derive(Clone, Copy, Debug)]
pub struct Addresses {
    pub info: u64,
    pub pages: u64,
    pub blocks: u64,
    pub control: u64,
    pub counter: u64,
    pub stats: u64,
}

pub const fn info_size(f: Firmware) -> usize {
    match f {
        Firmware::V12_3 => size_of::<crate::raw123::BufferInfo>(),
        Firmware::V13_5 => size_of::<crate::raw135::BufferInfo>(),
    }
}
pub const fn scene_size(f: Firmware) -> usize {
    match f {
        Firmware::V12_3 => size_of::<crate::raw123::BufferScene>(),
        Firmware::V13_5 => size_of::<crate::raw135::BufferScene>(),
    }
}

/// Initial idle buffer-manager setup. Every block must be unique caller-owned
/// GPU memory; the caller must exclude overlap with metadata and other BOs.
/// Page and block lists are built directly in resident buffers. A TVB block is
/// 128KiB, comprising four 32KiB TVB pages (not UAT's 16KiB pages).
pub fn initialize(
    storage: Storage<'_>,
    f: Firmware,
    a: Addresses,
    capacity: u32,
    non_memoryless_capacity: u32,
    block_addresses: &[u64],
) -> Result<(), Error> {
    if capacity == 0
        || capacity > 0x10000
        || non_memoryless_capacity > capacity
        || block_addresses.is_empty()
        || block_addresses.len() > capacity as usize
    {
        return Err(Error::InvalidValue);
    }
    let pages_size = capacity as usize * 16;
    let blocks_size = capacity as usize * 8;
    for (bytes, size, gpu) in [
        (&*storage.info, info_size(f), a.info),
        (&*storage.pages, pages_size, a.pages),
        (&*storage.blocks, blocks_size, a.blocks),
        (&*storage.control, CONTROL_SIZE, a.control),
        (&*storage.counter, COUNTER_SIZE, a.counter),
        (&*storage.stats, STATS_SIZE, a.stats),
    ] {
        if bytes.len() < size {
            return Err(Error::BufferTooSmall);
        }
        GpuRange {
            address: gpu,
            length: size,
        }
        .validate(4)?;
    }
    if storage.info.as_ptr() as usize & 3 != 0 {
        return Err(Error::InvalidAddress);
    }
    for p in block_addresses {
        GpuRange {
            address: *p,
            length: TVB_BLOCK_SIZE,
        }
        .validate(TVB_PAGE_SIZE as u64)?;
        if *p >= 1 << 39 {
            return Err(Error::InvalidAddress);
        }
    }
    let mut pages = Writer::zeroed(storage.pages, pages_size)?;
    let mut blocks = Writer::zeroed(storage.blocks, blocks_size)?;
    for (i, p) in block_addresses.iter().enumerate() {
        let page = (p >> 15) as u32;
        blocks.u32(i * 8, page);
        for j in 0..4 {
            pages.u32((i * 4 + j) * 4, page + j as u32);
        }
    }
    let count = block_addresses.len() as u32;
    let mut control = Writer::zeroed(storage.control, CONTROL_SIZE)?;
    control.u32(0, count);
    control.u32(4, count);
    Writer::zeroed(storage.counter, COUNTER_SIZE)?;
    let mut stats = Writer::zeroed(storage.stats, STATS_SIZE)?;
    stats.u32(0x20, 1);
    macro_rules! init {
        ($raw:ident) => {{
            use crate::$raw::BufferInfo;
            storage.info[..size_of::<BufferInfo>()].fill(0);
            // SAFETY: only integer fields, byte arrays, validated alignment/length.
            let i = unsafe { &mut *storage.info.as_mut_ptr().cast::<BufferInfo>() };
            i.cur_id = -1;
            i.page_list = Le64::new(a.pages);
            i.page_list_size = pages_size as u32;
            i.page_count = count * 4;
            i.max_blocks = capacity;
            i.block_count = count;
            i.block_list = Le64::new(a.blocks);
            i.block_ctl = Le64::new(a.control);
            i.last_page = count * 4 - 1;
            i.block_size = TVB_BLOCK_SIZE as u32;
            i.counter = Le64::new(a.counter);
            i.unk_80 = 1;
            i.max_pages = capacity * 4;
            i.max_pages_nomemless = non_memoryless_capacity * 4;
        }};
    }
    match f {
        Firmware::V12_3 => init!(raw123),
        Firmware::V13_5 => init!(raw135),
    };
    Ok(())
}

/// Fresh idle scene, associated with the same stats and caller-owned 0x80-byte
/// user buffer. For M1 a scene is per pass, independent of buffer-manager Info.
pub fn initialize_scene(
    out: &mut [u8],
    f: Firmware,
    user_buffer: u64,
    stats: u64,
) -> Result<(), Error> {
    GpuRange {
        address: user_buffer,
        length: 0x80,
    }
    .validate(4)?;
    GpuRange {
        address: stats,
        length: STATS_SIZE,
    }
    .validate(4)?;
    let mut w = Writer::zeroed(out, scene_size(f))?;
    w.u64(0x18, user_buffer);
    w.u64(
        match f {
            Firmware::V12_3 => offset_of!(crate::raw123::BufferScene, stats),
            Firmware::V13_5 => offset_of!(crate::raw135::BufferScene, stats),
        },
        stats,
    );
    Ok(())
}

/// Submit on the vertex workqueue before the first vertex job using this
/// buffer-manager slot (or after rebind/growth); keep the buffer retained.
pub fn encode_init(
    out: &mut [u8],
    vm_slot: u32,
    buffer_slot: u32,
    block_count: u32,
    buffer: u64,
    value: Stamp,
) -> Result<(), Error> {
    address(buffer, 4)?;
    if vm_slot >= 64 || buffer_slot >= 127 || block_count == 0 {
        return Err(Error::InvalidValue);
    }
    let mut w = Writer::zeroed(out, INIT_COMMAND_SIZE)?;
    w.u32(0, 6);
    w.u32(4, vm_slot);
    w.u32(8, buffer_slot);
    w.u32(16, block_count);
    w.u64(20, buffer);
    w.u32(28, value.value());
    Ok(())
}
