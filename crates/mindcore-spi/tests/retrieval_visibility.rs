//! The admitted visible set is a hot-path lookup: `SqliteRetrieval` asks it once per candidate
//! row, so `contains` must borrow its keys and allocate nothing. This binary installs a counting
//! allocator and snapshots it around the loop; it fails on the former
//! `(entry_id.to_string(), section_id.to_string())` lookup, which allocated two strings per row.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use mindcore_spi::retrieval::VisibleSet;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every method forwards to `System` with the same layout it was given; the counter is the
// only added state.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn a_visible_set_lookup_allocates_nothing() {
    let mut visible = VisibleSet::new();
    for index in 0..64 {
        visible.admit(format!("entry-{index}"), format!("section-{index}"));
    }
    let entry = String::from("entry-7");
    let section = String::from("section-7");

    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for _ in 0..1_000 {
        assert!(visible.contains(&entry, &section));
        assert!(!visible.contains("entry-absent", "section-absent"));
        assert!(!visible.contains(&entry, "section-absent"));
    }
    let after = ALLOCATIONS.load(Ordering::Relaxed);
    assert_eq!(after, before, "the visibility lookup allocates");
}
