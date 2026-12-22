//! Which planes of the view table the guest buffer kernels must write (#46).
//! A buffer replaces all metadata from the previous view, even on fallback.
use baremetal_shader::emit::{HEAP_VIEWS, VIEW_KINDS};

pub(crate) fn plane_flags(bytes: Option<u64>, end: u64) -> u32 {
    let Some(bytes) = bytes else { return 0 };
    let views = u64::from(HEAP_VIEWS);
    let last = end.min(views);
    // Both dispatch builders have already checked the first plane's extent.
    let image = bytes >= (views + last) * 4;
    // Identical to NativeHost::write_stride_words. A two-plane table has
    // no type tag and must never receive a write past the second plane.
    let kind = bytes >= (u64::from(VIEW_KINDS) + views) * 4;
    4 | (u32::from(image) << 3) | (u32::from(kind) << 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_kind_tables_get_the_third_write() {
        let plane = 4 * u64::from(HEAP_VIEWS);
        assert_eq!(u64::from(VIEW_KINDS) * 4, 2 * plane);
        for end in [1, 19, u64::from(HEAP_VIEWS), u64::from(HEAP_VIEWS) + 100] {
            assert_eq!(plane_flags(None, end), 0);
            assert_eq!(plane_flags(Some(plane), end), 4);
            assert_eq!(plane_flags(Some(plane * 2), end), 12);
            assert_eq!(plane_flags(Some(plane * 3 - 1), end), 12);
            assert_eq!(plane_flags(Some(plane * 3), end), 28);
        }
        assert_eq!(plane_flags(Some(plane + 8), 3), 4);
        assert_eq!(plane_flags(Some(plane + 8), 2), 12);
    }
}
