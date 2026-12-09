//! Context-local native attachment authority. Private wrapper keys identify
//! owners; command tokens come only from successful context attachment replies.
//! Keys belong to owning userspace wrappers, never backend resource IDs or FDs.
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
static NEXT_RESOURCE_KEY: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ResourceKey(u64);
impl ResourceKey {
    /// Wrapper generation identity only, never native command authority.
    pub(crate) const fn get(self) -> u64 {
        self.0
    }
    /// One cold-path identifier per owning wrapper. Never reused after its
    /// handle closes; checked exhaustion cannot alias another live attachment.
    pub(crate) fn new() -> Result<Self, Error> {
        NEXT_RESOURCE_KEY
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .map(Self)
            .map_err(|_| Error::Overflow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Image,
    Buffer,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Allocation,
    Overflow,
    Unbound,
    InvalidToken,
    ChangedToken,
    Unprepared,
    Poisoned,
}
#[derive(Clone, Copy)]
struct Entry {
    key: (Kind, ResourceKey),
    token: u64,
    references: usize,
}
#[derive(Default)]
pub(crate) struct Registry {
    entries: Vec<Entry>,
    poisoned: bool,
}
impl Registry {
    fn index(&self, kind: Kind, identity: ResourceKey) -> Result<usize, usize> {
        self.entries
            .binary_search_by_key(&(kind, identity), |entry| entry.key)
    }
    fn usable(&self) -> Result<(), Error> {
        if self.poisoned {
            Err(Error::Poisoned)
        } else {
            Ok(())
        }
    }
    pub(crate) fn poison(&mut self) {
        self.poisoned = true;
    }

    /// Allocate metadata and check reference-count capacity before the control
    /// call. A successful commit subsequently performs no allocation.
    pub(crate) fn prepare_bind(&mut self, kind: Kind, identity: ResourceKey) -> Result<(), Error> {
        self.usable()?;
        match self.index(kind, identity) {
            Ok(index) if self.entries[index].references == usize::MAX => Err(Error::Overflow),
            Ok(_) => Ok(()),
            Err(_) => self.entries.try_reserve(1).map_err(|_| Error::Allocation),
        }
    }
    pub(crate) fn commit_bind(
        &mut self,
        kind: Kind,
        identity: ResourceKey,
        token: u64,
    ) -> Result<u64, Error> {
        self.usable()?;
        if token == 0 {
            self.poison();
            return Err(Error::InvalidToken);
        }
        match self.index(kind, identity) {
            Ok(index) => {
                if self.entries[index].token != token {
                    self.poison();
                    return Err(Error::ChangedToken);
                }
                let count = self.entries[index]
                    .references
                    .checked_add(1)
                    .ok_or(Error::Overflow)?;
                self.entries[index].references = count;
            }
            Err(index) => {
                if self.entries.len() == self.entries.capacity() {
                    self.poison();
                    return Err(Error::Unprepared);
                }
                self.entries.insert(
                    index,
                    Entry {
                        key: (kind, identity),
                        token,
                        references: 1,
                    },
                );
            }
        }
        Ok(token)
    }
    /// Constant-capacity binary lookup: no collection or payload allocation.
    pub(crate) fn token(&self, kind: Kind, identity: ResourceKey) -> Result<u64, Error> {
        self.usable()?;
        self.index(kind, identity)
            .map(|index| self.entries[index].token)
            .map_err(|_| Error::Unbound)
    }
    pub(crate) fn commit_unbind(&mut self, kind: Kind, identity: ResourceKey) -> Result<(), Error> {
        self.usable()?;
        let index = self.index(kind, identity).map_err(|_| Error::Unbound)?;
        if self.entries[index].references == 1 {
            self.entries.remove(index);
        } else {
            self.entries[index].references -= 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bind(registry: &mut Registry, kind: Kind, identity: u64, token: u64) {
        registry.prepare_bind(kind, ResourceKey(identity)).unwrap();
        assert_eq!(
            registry.commit_bind(kind, ResourceKey(identity), token),
            Ok(token)
        );
    }
    #[test]
    fn new_wrapper_keys_never_inherit_old_or_aliased_resource_authority() {
        let old = ResourceKey::new().unwrap();
        let replacement = ResourceKey::new().unwrap();
        assert_ne!(old, replacement);
        assert_ne!(old.get(), 0);
        assert_ne!(old.get(), replacement.get());
        let mut registry = Registry::default();
        registry.prepare_bind(Kind::Image, old).unwrap();
        registry.commit_bind(Kind::Image, old, 456).unwrap();
        assert_eq!(
            registry.token(Kind::Image, replacement),
            Err(Error::Unbound)
        );
        // A separately imported duplicate may resolve the same kernel token,
        // but still owns its own reference and wrapper lookup key.
        registry.prepare_bind(Kind::Image, replacement).unwrap();
        registry.commit_bind(Kind::Image, replacement, 456).unwrap();
        registry.commit_unbind(Kind::Image, old).unwrap();
        assert_eq!(registry.token(Kind::Image, replacement), Ok(456));
        assert_eq!(registry.token(Kind::Image, old), Err(Error::Unbound));
    }

    #[test]
    fn tokens_are_context_scoped_and_distinct_from_resource_identity() {
        let mut first = Registry::default();
        let mut second = Registry::default();
        bind(&mut first, Kind::Image, 11, 101);
        bind(&mut second, Kind::Image, 11, 202);
        bind(&mut first, Kind::Buffer, 11, 303);
        assert_eq!(first.token(Kind::Image, ResourceKey(11)), Ok(101));
        assert_eq!(second.token(Kind::Image, ResourceKey(11)), Ok(202));
        assert_eq!(first.token(Kind::Buffer, ResourceKey(11)), Ok(303));
        assert_eq!(
            first.token(Kind::Image, ResourceKey(12)),
            Err(Error::Unbound)
        );
        let capacity = first.entries.capacity();
        let pointer = first.entries.as_ptr();
        for _ in 0..100 {
            assert_eq!(first.token(Kind::Image, ResourceKey(11)), Ok(101));
        }
        assert_eq!(first.entries.capacity(), capacity);
        assert_eq!(first.entries.as_ptr(), pointer);
    }
    #[test]
    fn duplicate_bind_detach_and_rebind_follow_actual_kernel_reference_counts() {
        let mut registry = Registry::default();
        bind(&mut registry, Kind::Image, 9, 700);
        let capacity = registry.entries.capacity();
        bind(&mut registry, Kind::Image, 9, 700);
        assert_eq!(registry.entries.capacity(), capacity);
        registry.commit_unbind(Kind::Image, ResourceKey(9)).unwrap();
        assert_eq!(registry.token(Kind::Image, ResourceKey(9)), Ok(700));
        registry.commit_unbind(Kind::Image, ResourceKey(9)).unwrap();
        assert_eq!(
            registry.token(Kind::Image, ResourceKey(9)),
            Err(Error::Unbound)
        );
        bind(&mut registry, Kind::Image, 9, 701);
        assert_eq!(registry.token(Kind::Image, ResourceKey(9)), Ok(701));
    }
    #[test]
    fn changed_or_zero_attachment_tokens_fail_closed() {
        let mut registry = Registry::default();
        bind(&mut registry, Kind::Image, 1, 100);
        registry.prepare_bind(Kind::Image, ResourceKey(1)).unwrap();
        assert_eq!(
            registry.commit_bind(Kind::Image, ResourceKey(1), 101),
            Err(Error::ChangedToken)
        );
        assert_eq!(
            registry.token(Kind::Image, ResourceKey(1)),
            Err(Error::Poisoned)
        );
        let mut registry = Registry::default();
        registry.prepare_bind(Kind::Buffer, ResourceKey(1)).unwrap();
        assert_eq!(
            registry.commit_bind(Kind::Buffer, ResourceKey(1), 0),
            Err(Error::InvalidToken)
        );
        assert_eq!(
            registry.token(Kind::Buffer, ResourceKey(1)),
            Err(Error::Poisoned)
        );
    }
    #[test]
    fn registry_lookup_token_is_the_actual_clear_packet_authority() {
        use agx_submit_wire::native as wire;
        let mut registry = Registry::default();
        bind(&mut registry, Kind::Image, 12, 3456);
        let command = wire::ClearCommand {
            image_token: registry.token(Kind::Image, ResourceKey(12)).unwrap(),
            rect: wire::ClearRect {
                x: 0,
                y: 0,
                width: 73,
                height: 67,
            },
            rgba: [0.25, 0.5, 0.75, 1.0],
        };
        let mut bytes = [0; wire::CLEAR_PACKET_SIZE];
        wire::encode_clear(&mut bytes, command).unwrap();
        assert_eq!(wire::decode_clear(&bytes).unwrap().image_token, 3456);
        assert_ne!(wire::decode_clear(&bytes).unwrap().image_token, 12);
        registry.poison();
        assert_eq!(
            registry.token(Kind::Image, ResourceKey(12)),
            Err(Error::Poisoned)
        );
    }
}
