//! Cold-owned, non-mappable compiled storage. This is not a pipeline admission
//! or an executable-code promise; kernel Draw metadata validation is required.
use super::{Buffer, Context, Device, Error};
use crate::{attachments::Kind, policy};
use alloc::rc::Rc;

/// One owning cache entry: native backing, attachment and context live together.
/// It exposes no handle, mapping, mutable upload or detachable Buffer reference.
/// Recompilation creates a new entry/generation instead of mutating live code.
pub struct CodeBuffer {
    buffer: Buffer,
    context: Rc<Context>,
}
impl CodeBuffer {
    /// Allocate non-CPU-visible backing, attach it once and upload the original
    /// compiled bytes once through the guarded generic upload control. Failed
    /// uploads never escape as cache entries, even if a prefix was copied.
    ///
    /// Upload copies userspace bytes directly into kernel-owned physical pages;
    /// it is not zero-copy. Borrowing a cached range copies no code payload and
    /// performs no allocation, handle duplication or native attach operation.
    pub fn upload(device: &Device, context: Rc<Context>, bytes: &[u8]) -> Result<Self, Error> {
        let size = u64::try_from(bytes.len()).map_err(|_| Error::InvalidSize)?;
        policy::validate_buffer_write(size, 0, bytes.len())?;
        let buffer = device.allocate_buffer(size, false)?;
        if buffer.cpu_visible() {
            return Err(Error::InvalidMetadata("code buffer permits CPU mapping"));
        }
        context.bind_buffer(&buffer)?;
        let owned = Self { buffer, context };
        // The owning guard is installed before upload, so every error detaches
        // while both owners are still live. No fallible post-upload allocation.
        owned.context.write_buffer(&owned.buffer, 0, bytes)?;
        Ok(owned)
    }

    pub const fn byte_len(&self) -> u64 {
        self.buffer.byte_len()
    }
    pub const fn allocation_size(&self) -> u64 {
        self.buffer.allocation_size()
    }

    /// Stable unique wrapper generation, not SGFX ID, native token or GPU VA.
    /// Retiring/replacing this cache entry never reuses its generation.
    pub const fn generation(&self) -> u64 {
        self.buffer.attachment_key.get()
    }

    /// Context identity must match before resolving this entry for a Draw.
    pub fn belongs_to(&self, context: &Context) -> bool {
        core::ptr::eq(self.context.as_ref(), context)
    }

    pub fn range(&self, offset: u64, byte_len: u64) -> Result<CodeBufferRange<'_>, Error> {
        policy::validate_code_range(self.byte_len(), offset, byte_len)?;
        // Fail closed on a poisoned/lost attachment before returning any view.
        self.context
            .attachment_token(Kind::Buffer, self.buffer.attachment_key)?;
        Ok(CodeBufferRange {
            owner: self,
            offset,
            byte_len,
        })
    }
}
impl Drop for CodeBuffer {
    fn drop(&mut self) {
        // Detach before fields close backing/context owners. Failure is not
        // quiescence: independently owned kernel submissions retain real pages,
        // mappings and the CPU/GPU gate until retirement or quarantine.
        let _ = self.context.unbind_buffer(&self.buffer);
    }
}

/// Stack-only view borrowing the cache owner and therefore its native context,
/// backing and attachment. Metadata is scalar; no compiled bytes are copied.
pub struct CodeBufferRange<'a> {
    owner: &'a CodeBuffer,
    offset: u64,
    byte_len: u64,
}
impl CodeBufferRange<'_> {
    pub const fn offset(&self) -> u64 {
        self.offset
    }
    pub const fn byte_len(&self) -> u64 {
        self.byte_len
    }
    pub const fn generation(&self) -> u64 {
        self.owner.generation()
    }
    pub fn belongs_to(&self, context: &Context) -> bool {
        self.owner.belongs_to(context)
    }

    /// Resolve the actual context attachment token, never Buffer::token().
    /// Kernel admission must independently authorize this token and range.
    pub fn attachment_token(&self) -> Result<u64, Error> {
        self.owner
            .context
            .attachment_token(Kind::Buffer, self.owner.buffer.attachment_key)
    }
}
