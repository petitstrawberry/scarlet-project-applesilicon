//! Reusable kernel-built graphics state and temporary, read-only code mapping.
//! Code is uploaded once by pipeline creation; a Draw maps the original generic
//! buffer and rewrites only bounded state. The submission pins its real pages.
use crate::{
    heap::{Allocation, FirmwareHeap},
    job_graphics::ResidentRead,
    uat::Uat,
};
use agx_shader_pack::draw_usc;
use agx_submit_wire::{draw, native::DrawCommand};
use agx_uat::{PAGE_SIZE, PhysicalSpan, Protection};
use scarlet::{arch, vm};

const USC_BASE: u64 = crate::probe::USC_BASE;
const STATE_BASE: u64 = USC_BASE + 0x0800_0000;
const CODE_BASE: u64 = USC_BASE + 0x4000_0000;
const STATE_SIZE: usize = 0x4000;
const VERTEX_USC: usize = 0;
const FRAGMENT_USC: usize = 64;
const COEFFICIENTS: usize = 128;
const PPP: usize = 512;
const VDM: usize = 1024;
const OVERREAD: usize = 0x800;

struct Mapping {
    span: PhysicalSpan,
}
#[derive(Clone, Copy)]
struct Prepared {
    code_gpu: u64,
    code_cpu: usize,
    code_size: usize,
    stream_size: usize,
}
pub struct DrawStorage {
    heap: FirmwareHeap,
    state: Option<Allocation>,
    mapping: Option<Mapping>,
    prepared: Option<Prepared>,
}
impl DrawStorage {
    pub fn new() -> Result<Self, &'static str> {
        Ok(Self {
            heap: FirmwareHeap::new_work(
                STATE_BASE,
                STATE_BASE + 0x0800_0000,
                Protection::GpuReadOnly,
            )?,
            state: None,
            mapping: None,
            prepared: None,
        })
    }
    /// # Safety
    /// Global CPU/GPU backing gate is held and previous graphics work retired.
    /// `physical`/allocation are the context-resolved NON-mappable buffer, whose
    /// actual physical owner is retained by GpuSubmission even on failure.
    /// Keep it through both queues' real completion AND retire_mapping().
    pub unsafe fn prepare(
        &mut self,
        uat: &mut Uat,
        command: &DrawCommand,
        physical: u64,
        allocation: u64,
        scissor_cpu: usize,
    ) -> Result<(), &'static str> {
        if self.mapping.is_some() || self.prepared.is_some() {
            return Err("apple-agx: previous Draw mapping retained");
        }
        command
            .validate_allocation(allocation, false)
            .map_err(|_| "apple-agx: invalid Draw backing/metadata")?;
        if (physical | allocation) & (PAGE_SIZE - 1) != 0
            || physical
                .checked_add(allocation)
                .is_none_or(|end| end > 1 << 40)
        {
            return Err("apple-agx: invalid Draw physical extent");
        }
        if self.state.is_none() {
            self.state = Some(unsafe { self.heap.allocate(uat, STATE_SIZE, 256) }?);
        }
        let state = self.state.as_ref().ok_or("apple-agx: missing Draw state")?;
        let cpu = self.heap.cpu_address(state)?;
        let gpu = state.gpu_address();
        let offset = command.code_offset & !(PAGE_SIZE - 1);
        let within = command.code_offset - offset;
        let mapped = (within + command.code_length + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        if offset
            .checked_add(mapped)
            .is_none_or(|end| end > allocation)
        {
            return Err("apple-agx: Draw mapping exceeds code owner");
        }
        let span = PhysicalSpan {
            address: physical + offset,
            length: mapped,
        };
        let length = unsafe { uat.map_work_lower(CODE_BASE, &[span], Protection::GpuReadOnly) }?;
        // All later fallible preparation paths retain this mapping for an
        // identity-checked unstarted rollback or the normal GPU retirement.
        self.mapping = Some(Mapping { span });
        if length != mapped {
            return Err("apple-agx: Draw code map length mismatch");
        }
        let code_gpu = CODE_BASE + within;
        let m = &command.metadata;
        let bytes = unsafe { core::slice::from_raw_parts_mut(cpu as *mut u8, STATE_SIZE) };
        let vs = draw_usc::encode_pipeline(
            &mut bytes[VERTEX_USC..VERTEX_USC + 64],
            &m.vertex,
            USC_BASE,
            code_gpu + u64::from(m.vertex.offset),
            gpu + VERTEX_USC as u64,
            None,
            false,
        )
        .map_err(|_| "apple-agx: vertex USC encoding failed")?;
        let fs = draw_usc::encode_pipeline(
            &mut bytes[FRAGMENT_USC..FRAGMENT_USC + 64],
            &m.fragment,
            USC_BASE,
            code_gpu + u64::from(m.fragment.offset),
            gpu + FRAGMENT_USC as u64,
            Some(m.fragment_properties),
            m.cf_binding_count != 0,
        )
        .map_err(|_| "apple-agx: fragment USC encoding failed")?;
        let coefficients = command
            .coefficient_bytes()
            .map_err(|_| "apple-agx: invalid CF table")?;
        bytes[COEFFICIENTS..COEFFICIENTS + coefficients.len()].copy_from_slice(coefficients);
        let mut viewport =
            draw::Viewport::full_frame(command.clear.rect.width, command.clear.rect.height)
                .map_err(|_| "apple-agx: invalid Draw viewport")?;
        // SGFX clip space is Y-up. Naga does not apply Vulkan's Y flip; the
        // framebuffer transform applies it exactly once, in the Y scale sign.
        viewport.bits[3] |= 1 << 31;
        let (before_vdm, stream) = bytes.split_at_mut(VDM);
        let requirements = draw::encode(
            draw::Storage {
                vdm: stream,
                ppp: &mut before_vdm[PPP..PPP + draw::PPP_SIZE],
                scissor: unsafe {
                    core::slice::from_raw_parts_mut(scissor_cpu as *mut u8, draw::SCISSOR_SIZE)
                },
            },
            draw::EncodeInfo {
                ppp_gpu: gpu + PPP as u64,
                vertex: draw::ShaderState {
                    pipeline: vs,
                    resources: draw::Resources {
                        uniform_register_count: m.vertex.push_count,
                        preshader_register_count: m.vertex.nr_preamble_gprs,
                    },
                },
                fragment: draw::ShaderState {
                    pipeline: fs,
                    resources: draw::Resources {
                        uniform_register_count: m.fragment.push_count,
                        preshader_register_count: m.fragment.nr_preamble_gprs,
                    },
                },
                varyings: draw::Varyings {
                    vertex_outputs: m.uvs_vdm,
                    output_select: m.uvs_osel | m.fragment_osel,
                    output_size: m.uvs_size,
                    counts_32: m.varying_counts_32,
                    counts_16: m.varying_counts_16,
                    cf_bindings: if coefficients.is_empty() {
                        0
                    } else {
                        (gpu + COEFFICIENTS as u64 - USC_BASE) as u32
                    },
                    cf_binding_count: m.cf_binding_count as u8,
                },
                fragment_control: m.fragment_control,
                viewport,
                scissor: draw::Scissor {
                    min_x: 0,
                    min_y: 0,
                    max_x: command.clear.rect.width as u16,
                    max_y: command.clear.rect.height as u16,
                },
                scissor_index: 0,
                front_face_ccw: true,
                flags: draw::StreamFlags::COMPLETE,
            },
            &[draw::Draw {
                first_vertex: command.first_vertex,
                vertex_count: command.vertex_count,
            }],
        )
        .map_err(|_| "apple-agx: PPP/VDM encoding failed")?;
        if VDM + requirements.vdm + OVERREAD > STATE_SIZE {
            return Err("apple-agx: Draw stream exceeds resident state");
        }
        // Only small kernel-built records are rewritten/cleaned. The executable
        // upload was already cleaned under the same generic CPU access gate.
        self.heap.publish_writes();
        arch::clean_dcache_to_poc_range(cpu, VDM + requirements.vdm);
        arch::clean_dcache_to_poc_range(scissor_cpu, draw::SCISSOR_SIZE);
        arch::io_wmb();
        self.prepared = Some(Prepared {
            code_gpu,
            code_cpu: vm::phys_to_virt(physical + command.code_offset),
            code_size: m.code_size as usize,
            stream_size: requirements.vdm + OVERREAD,
        });
        Ok(())
    }
    /// # Safety
    /// Parent keeps the gate, actual submission owner and mappings alive through
    /// the returned borrows and both queues' actual retirement, or quarantines.
    pub unsafe fn reads(&self) -> Result<(ResidentRead<'_>, [ResidentRead<'_>; 2]), &'static str> {
        let prepared = self.prepared.ok_or("apple-agx: Draw state not prepared")?;
        let state = self.state.as_ref().ok_or("apple-agx: Draw state missing")?;
        let cpu = self.heap.cpu_address(state)?;
        let gpu = state.gpu_address();
        Ok((
            ResidentRead {
                gpu: gpu + VDM as u64,
                bytes: unsafe {
                    core::slice::from_raw_parts((cpu + VDM) as *const u8, prepared.stream_size)
                },
            },
            [
                ResidentRead {
                    gpu,
                    bytes: unsafe { core::slice::from_raw_parts(cpu as *const u8, VDM) },
                },
                ResidentRead {
                    gpu: prepared.code_gpu,
                    bytes: unsafe {
                        core::slice::from_raw_parts(
                            prepared.code_cpu as *const u8,
                            prepared.code_size,
                        )
                    },
                },
            ],
        ))
    }
    /// # Safety
    /// Both GPU/FW workqueues retired all references, or parent proves neither
    /// queue was published. Hold the gate and real code owner through TLBI.
    pub unsafe fn retire_mapping(&mut self, uat: &mut Uat) -> Result<(), &'static str> {
        if let Some(mapping) = &self.mapping {
            unsafe { uat.unmap_retired_work(CODE_BASE, &[mapping.span], Protection::GpuReadOnly) }?;
            self.mapping = None;
        }
        self.prepared = None;
        Ok(())
    }
}
