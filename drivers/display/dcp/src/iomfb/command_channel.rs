//! LIFO state for the DCP AP-to-firmware command channel.
//!
//! DCP has no transaction identifier beyond the command channel and context.
//! Nested commands therefore occupy aligned shared-memory slots and complete
//! in strict LIFO order, matching m1n1's `DCPCallChannel` pending stack.

extern crate alloc;

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingCommand {
    pub(crate) context: u8,
    pub(crate) offset: usize,
    end: usize,
}

pub(crate) struct CommandChannel {
    pending: Vec<PendingCommand>,
    capacity: usize,
    alignment: usize,
    poisoned: bool,
}

impl CommandChannel {
    pub(crate) fn new(capacity: usize, alignment: usize) -> Self {
        Self {
            pending: Vec::new(),
            capacity,
            alignment,
            poisoned: false,
        }
    }

    pub(crate) fn reserve(
        &mut self,
        context: u8,
        packet_length: usize,
    ) -> Result<PendingCommand, &'static str> {
        if self.poisoned {
            return Err("apple-dcp: IOMFB command channel is desynchronized");
        }
        if self.alignment == 0 {
            self.poisoned = true;
            return Err("apple-dcp: invalid IOMFB command alignment");
        }

        let offset = self.pending.last().map(|pending| pending.end).unwrap_or(0);
        let aligned_length = packet_length
            .checked_add(self.alignment - 1)
            .ok_or("apple-dcp: IOMFB command packet length overflow")?
            / self.alignment
            * self.alignment;
        let end = offset
            .checked_add(aligned_length)
            .filter(|end| *end <= self.capacity)
            .ok_or("apple-dcp: IOMFB command channel overflow")?;
        let pending = PendingCommand {
            context,
            offset,
            end,
        };
        self.pending.push(pending);
        Ok(pending)
    }

    pub(crate) fn release(&mut self, pending: PendingCommand) -> Result<(), &'static str> {
        if self.pending.last() != Some(&pending) {
            self.poisoned = true;
            return Err("apple-dcp: IOMFB command ACK order mismatch");
        }
        self.pending.pop();
        Ok(())
    }

    pub(crate) fn poison(&mut self) {
        self.poisoned = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND_CONTEXT: u8 = 2;
    const CALLBACK_CONTEXT: u8 = 0;

    #[test]
    fn uses_a_lifo_aligned_stack() {
        let mut channel = CommandChannel::new(0x8000, 0x40);
        let outer = channel.reserve(COMMAND_CONTEXT, 65).unwrap();
        let nested = channel.reserve(CALLBACK_CONTEXT, 12).unwrap();

        assert_eq!(outer.offset, 0);
        assert_eq!(outer.end, 128);
        assert_eq!(nested.context, CALLBACK_CONTEXT);
        assert_eq!(nested.offset, outer.end);
        assert_eq!(nested.end, 192);

        channel.release(nested).unwrap();
        let next_nested = channel.reserve(CALLBACK_CONTEXT, 12).unwrap();
        assert_eq!(next_nested.offset, outer.end);
        channel.release(next_nested).unwrap();
        channel.release(outer).unwrap();
        assert_eq!(channel.reserve(COMMAND_CONTEXT, 1).unwrap().offset, 0);
    }

    #[test]
    fn rejects_non_lifo_completion_and_poisoned_reuse() {
        let mut channel = CommandChannel::new(0x8000, 0x40);
        let outer = channel.reserve(COMMAND_CONTEXT, 64).unwrap();
        let _nested = channel.reserve(CALLBACK_CONTEXT, 64).unwrap();

        assert!(channel.release(outer).is_err());
        assert!(channel.reserve(COMMAND_CONTEXT, 64).is_err());
    }

    #[test]
    fn rejects_buffer_overflow() {
        let mut channel = CommandChannel::new(0x8000, 0x40);

        assert!(channel.reserve(COMMAND_CONTEXT, 0x8001).is_err());
    }

    #[test]
    fn rejects_zero_alignment() {
        let mut channel = CommandChannel::new(0x8000, 0);

        assert!(channel.reserve(COMMAND_CONTEXT, 64).is_err());
        assert!(channel.reserve(COMMAND_CONTEXT, 64).is_err());
    }

    #[test]
    fn rejects_reuse_after_explicit_poison() {
        let mut channel = CommandChannel::new(0x8000, 0x40);

        channel.poison();
        assert!(channel.reserve(COMMAND_CONTEXT, 64).is_err());
    }
}
