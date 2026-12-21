//! Concurrent readers of one immutable compressed unit share its in-flight read and decode.
//! No I/O, decompression, or waiting takes place under the registry or LRU locks.

use super::Error;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Unit {
    Block(u32),
    Stream(u64),
}

type Cell = OnceLock<Result<Arc<Vec<u8>>, Error>>;

/// Private to one open pack. Streams are keyed by their unique logical start.
#[derive(Default)]
pub(super) struct Shared(Mutex<HashMap<Unit, Arc<Cell>>>);

struct Ticket<'a>(&'a Shared, Unit, Arc<Cell>);

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        let Self(shared, key, slot) = self;
        let mut slots = shared.0.lock().unwrap_or_else(|e| e.into_inner());
        // Remove completed work before returning. Readers already joined own the result
        // through their tickets. An unwinding initializer leaves another waiter free to try.
        if (slot.get().is_some() || Arc::strong_count(slot) == 2)
            && slots.get(key).is_some_and(|v| Arc::ptr_eq(v, slot))
        {
            slots.remove(key);
        }
    }
}

impl Shared {
    #[cfg(test)]
    pub(super) fn readers(&self, key: Unit) -> usize {
        self.0
            .lock()
            .unwrap()
            .get(&key)
            .map_or(0, |v| Arc::strong_count(v) - 1)
    }

    pub(super) fn run(
        &self,
        key: Unit,
        decode: impl FnOnce() -> Result<Arc<Vec<u8>>, Error>,
    ) -> Result<Arc<Vec<u8>>, Error> {
        let slot = {
            let mut slots = self.0.lock().unwrap_or_else(|e| e.into_inner());
            slots.entry(key).or_default().clone()
        };
        let ticket = Ticket(self, key, slot);
        match ticket.2.get_or_init(decode) {
            Ok(bytes) => Ok(Arc::clone(bytes)),
            Err(Error::Io(e)) => Err(Error::Io(e.raw_os_error().map_or_else(
                || std::io::Error::new(e.kind(), e.to_string()),
                std::io::Error::from_raw_os_error,
            ))),
            Err(Error::Format(s)) => Err(Error::Format(s.clone())),
            // Only positioned reads and XZ validation run in the initializer.
            Err(e) => Err(Error::Format(e.to_string())),
        }
    }
}
