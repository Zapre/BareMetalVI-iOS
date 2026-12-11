//! The parts of the native host that need no GPU, run where `baremetal-gpu` itself does not build
//! (a Windows PC that makes the phone's build): the page table of the pool-offset contract,
//! which chunks of the pools are live and which runs of their pages have a view. The files are the host's own, compiled here as they are.
#![allow(dead_code)]

#[path = "../../baremetal-gpu/src/native/addr.rs"]
mod addr;
#[path = "../../baremetal-gpu/src/native/live.rs"]
mod live;
#[path = "../../baremetal-gpu/src/native/regions.rs"]
mod regions;

/// The whole of views by page as the host puts it together, on a pool laid out as a phone's
/// run showed the title's streaming pool: mapped whole for the GPU, and its pages mapped again
/// one by one into an address space for the CPU and one for the GPU, mixed. The runs show the
/// GPU's pages and no others; a shader's address in the GPU's space reads the pool's bytes
/// through a run's pair; the pool's own address of a page given to the CPU reads nothing.
#[test]
fn a_streaming_pool_is_shown_by_the_pages_the_gpu_reaches() {
    use addr::{Mapping, PAGE, Pairs};
    use regions::{Piece, Regions};
    const POOL: usize = 3;
    const FIRST: u32 = 1000;
    // Fewer runs than a heap has pairs for unless the host asks for more (`addr::reserve`,
    // which is for the whole process: not from a test beside others).
    let pages = 512u64;
    let len = pages * PAGE;
    let (whole_at, cpu_space, gpu_space) = (0x7b_0000_0000u64, 0x70_0000_0000u64, 0x74_0000_0000u64);
    // Every third page is the CPU's, every seventh no one's; the rest are the GPU's.
    let kind = |page: u64| if page % 3 == 0 { 'c' } else if page % 7 == 0 { 'f' } else { 'g' };
    let map = |at: u64, n: u64, offset: u64| Mapping { at, len: n, pool: POOL, base: 0x1_0000_0000, pool_len: len, offset };
    let mut maps = vec![(map(whole_at, len, 0), false)];
    for page in 0..pages {
        match kind(page) {
            'c' => maps.push((map(cpu_space + page * 5 * PAGE, PAGE, page * PAGE), true)),
            'g' => maps.push((map(gpu_space + page * 5 * PAGE, PAGE, page * PAGE), false)),
            _ => {}
        }
    }
    let pieces: Vec<Piece> = maps.iter().map(|(m, cpu_only)| Piece { pool: m.pool, offset: m.offset, len: m.len, cpu_only: *cpu_only }).collect();
    let reach = regions::reachable(&pieces);
    let shown = |page: u64| regions::bit(&reach[&POOL], page);
    let mut runs = Regions::new(0, 600);
    runs.cover(POOL, len, &shown);
    let census = runs.census();
    let cpu_pages = (0..pages).filter(|&p| kind(p) == 'c').count() as u64;
    assert_eq!(census.bytes, (pages - cpu_pages) * PAGE, "the GPU's pages and the free ones, none of the CPU's");
    assert_eq!(runs.beyond(POOL, &shown), 0);
    // The table is made of the mappings that are not for the CPU only.
    let for_gpu: Vec<Mapping> = maps.iter().filter(|(_, cpu_only)| !cpu_only).map(|(m, _)| *m).collect();
    let mut pairs = Pairs::chunked(64 << 20);
    let words = addr::build_regions(&for_gpu, &mut pairs, FIRST, &|pool, at| runs.find(pool, at));
    assert_eq!(pairs.keys.len() as u64, census.runs);
    let resolve = |va: u64| {
        addr::lookup(&words, va).map(|(view, offset)| {
            let key = pairs.keys[((view - FIRST) / 2 - 1) as usize].unwrap();
            let (from, size) = pairs.span(&key);
            assert!(offset < size, "inside the view");
            from + u64::from(offset)
        })
    };
    for page in 0..pages {
        let pool_at = page * PAGE + 0x123;
        match kind(page) {
            'g' => {
                assert_eq!(resolve(gpu_space + page * 5 * PAGE + 0x123), Some(pool_at));
                assert_eq!(resolve(whole_at + pool_at), Some(pool_at));
            }
            'c' => {
                assert_eq!(resolve(whole_at + pool_at), None, "page {page}");
                assert_eq!(resolve(cpu_space + page * 5 * PAGE + 0x123), None);
            }
            _ => assert_eq!(resolve(whole_at + pool_at), Some(pool_at)),
        }
    }
    // A command that names bytes on a page of the CPU's all the same gets a run for them, and
    // the table then shows the page.
    let named = runs.hold(POOL, len, 9 * PAGE + 16, 64, 1);
    assert_eq!(named, (9 * PAGE, PAGE));
    let words = addr::build_regions(&for_gpu, &mut pairs, FIRST, &|pool, at| runs.find(pool, at));
    assert!(addr::lookup(&words, whole_at + 9 * PAGE).is_some());
}
