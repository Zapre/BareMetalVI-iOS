//! The trace of the ground's layers says what the scan repaired, and what went into a page.

use super::super::FastMode;
use super::super::cloth::tests::{Draw, MASK};
use super::super::words::RECORDS_HERE;
use super::super::words::records_tests::{LAYER_AT, MATERIAL, page, write_number};
use super::super::words::tests::{cover, draw};
use super::*;

/// The lines of one submission that composes a page.
fn compose(d: &mut Draw) -> Vec<String> {
    LINES_HERE.take();
    draw(d, FastMode::On);
    let lists = d.lists("page", baremetal_backend::resources::DrawCall::Mesh { groups: [1, 1, 1] });
    d.s.t.trace_ground(&lists);
    LINES_HERE.take()
}

fn with(lines: &[String], what: &str) -> usize {
    lines.iter().filter(|l| l.contains(what)).count()
}

#[test]
fn a_page_says_what_its_layers_were() {
    for on in [true, false] {
        HERE.set(true);
        GROUND.take();
        RECORDS_HERE.set(Some(on));
        let (mut d, key) = page();
        let lines = compose(&mut d);
        assert_eq!(with(&lines, "ground: table"), 1, "{lines:?}");
        assert_eq!(with(&lines, "ground: pages"), 0, "all is right: {lines:?}");
        cover(&mut d, MASK, key, LAYER_AT);
        let lines = compose(&mut d);
        assert_eq!(with(&lines, &format!("before r={MATERIAL} n={MASK} ")), 1, "{lines:?}");
        assert_eq!(with(&lines, "repaired: emptied_as_covered=1; wrong: none"), usize::from(on), "{lines:?}");
        assert_eq!(with(&lines, "repaired: none; wrong: emptied_as_covered=1"), usize::from(!on), "{lines:?}");
        write_number(&mut d, 3, 1);
        let lines = compose(&mut d);
        assert_eq!(with(&lines, "ground: record") + with(&lines, "ground: table"), 1, "{lines:?}");
        RECORDS_HERE.set(None);
        HERE.set(false);
    }
}

/// Bytes nobody heard of being written are an old picture as well.
#[test]
fn a_layer_whose_bytes_changed_unheard_is_told() {
    HERE.set(true);
    RECORDS_HERE.set(Some(false));
    let (mut d, _) = page();
    compose(&mut d);
    d.s.memory[LAYER_AT..][..0x10000].fill(0x44);
    let lines = compose(&mut d);
    assert_eq!(with(&lines, "wrong: other_bytes_unheard=1"), 1, "{lines:?}");
    RECORDS_HERE.set(None);
    HERE.set(false);
}

/// A list that waited for another queue is composed in a submission that reads no table: what its layers are then is
/// told as well.
#[test]
fn pages_of_a_list_that_waited_are_told() {
    HERE.set(true);
    GROUND.take();
    RECORDS_HERE.set(Some(false));
    let (mut d, key) = page();
    compose(&mut d);
    cover(&mut d, MASK, key, LAYER_AT);
    let lists = d.lists("page", baremetal_backend::resources::DrawCall::Mesh { groups: [1, 1, 1] });
    d.s.t.trace_ground(&lists);
    let lines = LINES_HERE.take();
    assert_eq!(with(&lines, "wrong: emptied_as_covered=1"), 1, "{lines:?}");
    RECORDS_HERE.set(None);
    HERE.set(false);
}

/// Off, nothing is looked at.
#[test]
fn without_the_switch_there_is_no_line() {
    let (mut d, key) = page();
    cover(&mut d, MASK, key, LAYER_AT);
    assert!(compose(&mut d).is_empty());
}
