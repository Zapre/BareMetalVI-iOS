//! A render pass that only clears (the title's clears of a render target or a depth target, with
//! nothing drawn) folded into the render pass right after it, as that pass's load actions: one
//! pass on the GPU in place of two, with the same picture. On a tiled GPU the clear-only pass
//! stores its cleared tiles and the next pass loads them again. On the phone 17 % of the render
//! passes drew nothing (build 1752, launch 1797581841: 296 of the 1,770 render passes its slow
//! command buffer lines show).
//!
//! A pass folds only where the result cannot differ: every target it clears is a target of the
//! next pass in the same role, and the two passes cover the same area (a pass draws into the area
//! all its targets cover, so a clear moved into a pass with a smaller target would clear less), with
//! the same slices and samples. The next pass's own clears stay (they came after). Where the backend
//! cannot tell a target's extent ([`crate::resources::ResourceBackend::target_extent`]), nothing
//! folds.

use crate::resources::{GraphicsBackend, Pass, RenderPass};

/// A render target as a pass sees it: its size, the slices it renders to, and samples a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetExtent {
    pub width: usize,
    pub height: usize,
    pub layers: usize,
    pub samples: usize,
}

/// Which of the passes given each folded pass stands for ([`fold_clear_passes`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldMap {
    starts: Vec<usize>,
    given: usize,
}

impl FoldMap {
    /// The passes given that folded pass `j` stands for: the clear-only passes folded into it,
    /// then itself.
    pub fn given(&self, j: usize) -> std::ops::Range<usize> {
        self.starts[j]..self.starts.get(j + 1).copied().unwrap_or(self.given)
    }

    /// `refused`, indices of folded passes a backend refused, as indices of the passes given: a
    /// refused pass stands for every pass folded into it.
    pub fn refused(&self, refused: &[usize]) -> Vec<usize> {
        refused.iter().flat_map(|&j| self.given(j)).collect()
    }

    /// How many passes were folded into the pass after them.
    pub fn folded(&self) -> usize {
        self.given - self.starts.len()
    }
}

/// `passes` with each clear-only render pass that can fold folded into the render pass after it,
/// and the map back to the passes given. `extent` tells a target's extent (`None`: unknown).
pub fn fold_clear_passes<'a, B: GraphicsBackend + ?Sized>(
    passes: Vec<Pass<'a, B>>,
    extent: impl Fn(&B::Texture) -> Option<TargetExtent>,
) -> (Vec<Pass<'a, B>>, FoldMap) {
    let given = passes.len();
    let mut out: Vec<Pass<'a, B>> = Vec::with_capacity(given);
    let mut starts = Vec::with_capacity(given);
    for (i, pass) in passes.into_iter().enumerate() {
        let Pass::Render(mut next) = pass else {
            out.push(pass);
            starts.push(i);
            continue;
        };
        // The clear-only passes just before this one, the last first, fold until one cannot: an
        // earlier one moved past it would clear after it, where it may clear the same target.
        let mut start = i;
        while let Some(Pass::Render(before)) = out.last()
            && clears_only(before)
            && fold_into(before, &mut next, &extent)
        {
            out.pop();
            start = starts.pop().expect("a start for each pass");
        }
        out.push(Pass::Render(next));
        starts.push(start);
    }
    (out, FoldMap { starts, given })
}

/// Whether `rp` only clears: it draws nothing, and clears at least one target.
fn clears_only<B: GraphicsBackend + ?Sized>(rp: &RenderPass<'_, B>) -> bool {
    rp.draws.is_empty()
        && (rp.color.iter().any(|c| c.clear.is_some())
            || rp.depth.as_ref().is_some_and(|d| d.clear.is_some() || d.clear_stencil.is_some()))
}

/// The area `rp` draws into: what all its targets cover, if the backend knows each target's extent
/// and they agree in slices and samples.
fn area<B: GraphicsBackend + ?Sized>(
    rp: &RenderPass<'_, B>,
    extent: &impl Fn(&B::Texture) -> Option<TargetExtent>,
) -> Option<TargetExtent> {
    let mut targets = rp.color.iter().map(|c| c.texture).chain(rp.depth.iter().map(|d| d.texture));
    let first = extent(targets.next()?)?;
    targets.try_fold(first, |a, t| {
        let e = extent(t)?;
        (e.layers == a.layers && e.samples == a.samples).then_some(TargetExtent {
            width: a.width.min(e.width),
            height: a.height.min(e.height),
            ..a
        })
    })
}

/// Folds `before`, a clear-only pass, into `next`, the pass after it, if `next` covers the same
/// area and has every target `before` clears in the same role; whether it did. A target `next`
/// clears itself keeps its own clear.
fn fold_into<'a, B: GraphicsBackend + ?Sized>(
    before: &RenderPass<'a, B>,
    next: &mut RenderPass<'a, B>,
    extent: &impl Fn(&B::Texture) -> Option<TargetExtent>,
) -> bool {
    let same = |a: &B::Texture, b: &B::Texture| std::ptr::eq(a, b);
    match (area(before, extent), area(next, extent)) {
        (Some(a), Some(b)) if a == b => {}
        _ => return false,
    }
    let color_missing = before
        .color
        .iter()
        .any(|c| c.clear.is_some() && !next.color.iter().any(|t| same(t.texture, c.texture)));
    let depth_missing = before
        .depth
        .as_ref()
        .filter(|d| d.clear.is_some() || d.clear_stencil.is_some())
        .is_some_and(|d| !next.depth.as_ref().is_some_and(|t| same(t.texture, d.texture)));
    if color_missing || depth_missing {
        return false;
    }
    for c in &before.color {
        if let Some(value) = c.clear {
            for t in next.color.iter_mut().filter(|t| same(t.texture, c.texture)) {
                t.clear.get_or_insert(value);
            }
        }
    }
    if let (Some(d), Some(t)) = (&before.depth, &mut next.depth)
        && same(t.texture, d.texture)
    {
        t.clear = t.clear.or(d.clear);
        t.clear_stencil = t.clear_stencil.or(d.clear_stencil);
    }
    next.barrier_before |= before.barrier_before;
    true
}
