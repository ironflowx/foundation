//! `check_emit` borrows the request (#261): it never clones it, so a payload over its limit is
//! refused unparsed and uncopied. A global allocator counts the bytes this thread allocates
//! during the check. Its own test binary, since the allocator is process-wide.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use ironflowx_core::limits::{MAX_DATA_BYTES, MAX_METADATA_BYTES};
use ironflowx_operations::check_emit;
use ironflowx_proto::EmitRequest;

thread_local! {
    // `const`: reading it allocates nothing, so the allocator may read it.
    static ARMED: Cell<bool> = const { Cell::new(false) };
}
static BYTES: AtomicUsize = AtomicUsize::new(0);

struct Counter;

// SAFETY: forwards to `System`; only counts.
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ARMED.with(Cell::get) {
            BYTES.fetch_add(layout.size(), Ordering::SeqCst);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTER: Counter = Counter;

/// The bytes this thread allocates while `f` runs, and what it returns.
fn allocated<T>(f: impl FnOnce() -> T) -> (usize, T) {
    BYTES.store(0, Ordering::SeqCst);
    ARMED.with(|a| a.set(true));
    let out = f();
    ARMED.with(|a| a.set(false));
    (BYTES.load(Ordering::SeqCst), out)
}

fn request(name: &str, data: Option<Vec<u8>>, metadata: Option<Vec<u8>>) -> EmitRequest {
    EmitRequest {
        name: name.into(),
        data,
        metadata,
        version: None,
        idempotency_key: None,
    }
}

/// `null` or `{}` padded with spaces to `size` bytes: valid JSON whose check allocates nothing.
fn padded(json: &str, size: usize) -> Vec<u8> {
    format!("{json}{}", " ".repeat(size - json.len())).into_bytes()
}

#[test]
fn check_emit_never_clones_the_request() {
    let req = request("a.b", Some(vec![b' '; MAX_DATA_BYTES + 1]), None);
    // The counter works: a copy of the request counts its payload.
    let (bytes, copy) = allocated(|| req.clone());
    assert_eq!(bytes, "a.b".len() + MAX_DATA_BYTES + 1);
    drop(copy);

    let accepted = request(
        "a.b",
        Some(padded("null", MAX_DATA_BYTES)),
        Some(padded("{}", MAX_METADATA_BYTES)),
    );
    assert_eq!(allocated(|| check_emit(&accepted)), (0, Ok(())));

    for (req, message) in [
        (req, "event data exceeds maximum size"),
        (
            request("a.b", None, Some(vec![b' '; MAX_METADATA_BYTES + 1])),
            "event metadata exceeds maximum size",
        ),
        // A payload at its limit, beside a field that is refused.
        (
            request("", Some(padded("null", MAX_DATA_BYTES)), None),
            "event name is required",
        ),
    ] {
        let (bytes, checked) = allocated(|| check_emit(&req));
        assert_eq!(checked.expect_err(message).message, message);
        // The refusal's message, and the error's copy of it: nothing else.
        assert_eq!(bytes, 2 * message.len(), "{message}");
    }
}
