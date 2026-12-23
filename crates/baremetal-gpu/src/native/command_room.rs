//! The lists of commands that ran (roots, their constants, vertex streams, targets), kept for later
//! commands. A recording becomes commands as it is executed (`list_local.rs`): three or four small
//! allocations each, all given back once they ran.
use super::room::keep;
use super::*;
use crate::native::list::Targets;
#[cfg(any(test, target_vendor = "apple"))]
use crate::native::textures::bake::RootRef;

pub(super) struct CommandRoom<B: GraphicsBackend> {
    roots: Vec<Vec<Option<Root<B>>>>,
    words: Vec<Vec<u32>>,
    vertex: Vec<Vec<(usize, u64, u32)>>,
    color: Vec<Vec<Rc<B::Texture>>>,
}

impl<B: GraphicsBackend> Default for CommandRoom<B> {
    fn default() -> Self {
        Self { roots: Vec::new(), words: Vec::new(), vertex: Vec::new(), color: Vec::new() }
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// `roots` as a command holds them.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(in crate::native) fn command_roots<'a>(
        &self,
        roots: impl Iterator<Item = Option<RootRef<'a, B>>>,
    ) -> Vec<Option<Root<B>>>
    where
        B: 'a,
    {
        let CommandRoom { roots: kept, words, .. } = &mut *self.command_room.borrow_mut();
        let mut out = kept.pop().unwrap_or_default();
        out.extend(roots.map(|root| {
            root.map(|root| match root {
                RootRef::Constants(of) => {
                    let mut copy = words.pop().unwrap_or_default();
                    copy.extend_from_slice(of);
                    Root::Constants(copy)
                }
                RootRef::View(address) => Root::View(address),
                RootRef::Table(heap, at) => Root::Table(heap.clone(), at),
            })
        }));
        out
    }

    /// `streams` as a draw holds them.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(in crate::native) fn command_vertex(&self, streams: &[(usize, u64, u32)]) -> Vec<(usize, u64, u32)> {
        if streams.is_empty() {
            return Vec::new();
        }
        let mut copy = self.command_room.borrow_mut().vertex.pop().unwrap_or_default();
        copy.extend_from_slice(streams);
        copy
    }

    /// `targets` as a draw holds them.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(in crate::native) fn command_targets(&self, targets: &Targets<B>) -> Targets<B> {
        let mut color = Vec::new();
        if !targets.color.is_empty() {
            color = self.command_room.borrow_mut().color.pop().unwrap_or_default();
            color.extend(targets.color.iter().cloned());
        }
        Targets { color, depth: targets.depth.clone() }
    }

    /// Takes the commands of `lists` apart, but for lists something else still holds.
    pub(in crate::native) fn keep_commands(&self, lists: Vec<Rc<NativeList<B>>>) {
        let room = &mut *self.command_room.borrow_mut();
        for cmd in lists.into_iter().filter_map(Rc::into_inner).flat_map(|list| list.cmds) {
            let (mut root, mut vertex, mut color) = match cmd {
                Cmd::Dispatch { root, .. } => (root, Vec::new(), Vec::new()),
                Cmd::Draw { root, vertex, targets, .. } => (root, vertex, targets.color),
                _ => continue,
            };
            for root in root.drain(..) {
                if let Some(Root::Constants(mut words)) = root {
                    words.clear();
                    keep(&mut room.words, words);
                }
            }
            vertex.clear();
            color.clear();
            keep(&mut room.roots, root);
            keep(&mut room.vertex, vertex);
            keep(&mut room.color, color);
        }
    }
}

#[cfg(test)]
#[path = "command_room_tests.rs"]
mod command_room_tests;
