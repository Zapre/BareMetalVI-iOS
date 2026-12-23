//! The small buffers of a submission, kept for the next one. Each draw and dispatch needs its
//! arguments, the title buffers it reaches and its vertex streams, the last two once as resolved
//! ([`Prep`]) and once as the backend takes them: some five allocations, all given back as the
//! submission ends.
use super::*;

pub(super) struct Room<B: GraphicsBackend> {
    args: Vec<Vec<u8>>,
    bufs: Vec<Vec<Rc<B::Buffer>>>,
    vertex: Vec<Vec<(usize, Rc<B::Buffer>, *const u8)>>,
    /// As the backend takes them. Empty lists: nothing reads these pointers.
    resources: Vec<Vec<*const B::Buffer>>,
    streams: Vec<Vec<(usize, *const B::Buffer, *const u8)>>,
    pub(super) preps: Vec<Prep<B>>,
    pub(super) heap_ranges: Vec<HeapRange>,
}

impl<B: GraphicsBackend> Default for Room<B> {
    fn default() -> Self {
        Self {
            args: Vec::new(),
            bufs: Vec::new(),
            vertex: Vec::new(),
            resources: Vec::new(),
            streams: Vec::new(),
            preps: Vec::new(),
            heap_ranges: Vec::new(),
        }
    }
}

/// `v` without its elements, for elements of another type. Where both have one size and alignment
/// the standard library collects in place, so the allocation stays.
fn again<A, T>(mut v: Vec<A>) -> Vec<T> {
    v.clear();
    v.into_iter().map(|_| -> T { unreachable!("cleared") }).collect()
}

/// Keeps `v`'s allocation, if it has one and it is not a rare long one. The two limits are far
/// above what a frame needs.
pub(super) fn keep<T>(kept: &mut Vec<Vec<T>>, v: Vec<T>) {
    if v.capacity() > 0 && v.capacity() * size_of::<T>() <= 1024 && kept.len() < 4096 {
        kept.push(v);
    }
}

impl<B: GraphicsBackend> Room<B> {
    pub(super) fn args(&mut self) -> RootArgs {
        RootArgs(self.args.pop().unwrap_or_else(|| Vec::with_capacity(256)))
    }

    pub(super) fn bufs(&mut self) -> Vec<Rc<B::Buffer>> {
        self.bufs.pop().unwrap_or_else(|| Vec::with_capacity(8))
    }

    pub(super) fn vertex(&mut self) -> Vec<(usize, Rc<B::Buffer>, *const u8)> {
        self.vertex.pop().unwrap_or_default()
    }

    /// The buffers of `p`, for the backend.
    pub(super) fn resources<'a>(&mut self, p: &'a Prep<B>) -> Vec<&'a B::Buffer> {
        if p.bufs.is_empty() {
            return Vec::new();
        }
        let mut v = again(self.resources.pop().unwrap_or_default());
        v.extend(p.bufs.iter().map(|b| &**b));
        v
    }

    /// The vertex streams of `p`, for the backend.
    pub(super) fn streams<'a>(&mut self, p: &'a Prep<B>) -> Vec<(usize, &'a B::Buffer, *const u8)> {
        if p.vertex.is_empty() {
            return Vec::new();
        }
        let mut v = again(self.streams.pop().unwrap_or_default());
        v.extend(p.vertex.iter().map(|(slot, b, at)| (*slot, &**b, *at)));
        v
    }

    fn keep_args(&mut self, args: &mut RootArgs) {
        let mut args = std::mem::take(&mut args.0);
        args.clear();
        keep(&mut self.args, args);
    }

    /// Takes back what the backend is done with.
    pub(super) fn keep_draws(&mut self, draws: &mut [Draw<'_, B>]) {
        for d in draws {
            self.keep_args(&mut d.root);
            d.fragment_root.iter_mut().for_each(|args| self.keep_args(args));
            keep(&mut self.resources, again(std::mem::take(&mut d.resources)));
            keep(&mut self.streams, again(std::mem::take(&mut d.vertex_buffers)));
        }
    }

    pub(super) fn keep_dispatches(&mut self, dispatches: &mut [Dispatch<'_, B>]) {
        for d in dispatches {
            self.keep_args(&mut d.root);
            keep(&mut self.resources, again(std::mem::take(&mut d.resources)));
        }
    }

    pub(super) fn keep_preps(&mut self, mut preps: Vec<Prep<B>>, mut heap_ranges: Vec<HeapRange>) {
        for p in preps.drain(..) {
            let Prep { mut bufs, mut vertex, .. } = p;
            bufs.clear();
            vertex.clear();
            keep(&mut self.bufs, bufs);
            keep(&mut self.vertex, vertex);
        }
        heap_ranges.clear();
        (self.preps, self.heap_ranges) = (preps, heap_ranges);
    }
}

#[cfg(test)]
#[path = "room_tests.rs"]
mod room_tests;
