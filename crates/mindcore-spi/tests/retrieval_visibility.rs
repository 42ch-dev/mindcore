//! The admitted visible set is a hot-path lookup: `SqliteRetrieval` asks it once per candidate
//! row, so `contains` must borrow its keys and allocate nothing. This binary installs a counting
//! allocator and snapshots it around the loop; it fails on the former
//! `(entry_id.to_string(), section_id.to_string())` lookup, which allocated two strings per row.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use mindcore_spi::retrieval::VisibleSet;

// Per-thread count: libtest's main thread allocates its running-test bookkeeping right after
// spawning the test thread, which a process-wide counter would attribute to the lookup.
thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every method forwards to `System` with the same layout it was given; the counter is the
// only added state.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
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

    let before = ALLOCATIONS.with(Cell::get);
    for _ in 0..1_000 {
        assert!(visible.contains(&entry, &section));
        assert!(!visible.contains("entry-absent", "section-absent"));
        assert!(!visible.contains(&entry, "section-absent"));
    }
    let after = ALLOCATIONS.with(Cell::get);
    assert_eq!(after, before, "the visibility lookup allocates");
}
