//! `seq` over a range past its 64 MiB output limit fails without first
//! holding the range: peak heap use stays near the limit. Its own test
//! binary, so the counting allocator sees this test alone.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kapsel_host::{GrantSet, Session, SharedBuf};

struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let n = NOW.fetch_add(l.size(), Ordering::Relaxed) + l.size();
            PEAK.fetch_max(n, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        NOW.fetch_sub(l.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            if new > l.size() {
                let n = NOW.fetch_add(new - l.size(), Ordering::Relaxed) + (new - l.size());
                PEAK.fetch_max(n, Ordering::Relaxed);
            } else {
                NOW.fetch_sub(l.size() - new, Ordering::Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

#[test]
fn seq_past_the_output_limit_fails_fast_without_holding_the_range() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let grants = GrantSet {
        read_write: vec![root.clone()],
        ..Default::default()
    };
    let mut s = Session::with_env(grants, root, vec![]).unwrap();
    let (out, err) = (SharedBuf::new(), SharedBuf::new());
    s.set_io(Box::new(Cursor::new(Vec::new())), out.clone(), err.clone());
    let base = NOW.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let start = Instant::now();
    let st = s.call_direct(&["seq", "1", "999999999999999999"]);
    let took = start.elapsed();
    let peak = PEAK.load(Ordering::Relaxed) - base;
    assert_eq!(st, 1);
    assert_eq!(out.string(), "");
    assert!(
        err.string()
            .contains("range too large: the output would exceed the limit"),
        "{}",
        err.string()
    );
    // Holding every value as its own string took about ten times the
    // limit; walking the range twice holds nothing.
    assert!(peak < 16 << 20, "peak heap {peak} bytes");
    assert!(took < Duration::from_secs(60), "took {took:?}");
    // The same range within the limit is still written in full.
    out.clear();
    let st = s.call_direct(&["seq", "-w", "-s", ",", "8", "10"]);
    assert_eq!((st, out.string().as_str()), (0, "08,09,10\n"));
    out.clear();
    let st = s.call_direct(&["seq", "-w", "-3", "2", "1"]);
    assert_eq!((st, out.string().as_str()), (0, "-3\n-1\n1\n"));
}
