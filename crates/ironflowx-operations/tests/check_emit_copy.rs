//! `check_emit` borrows the request (#261): it never clones it, so a payload over its limit is
//! refused unparsed and uncopied. A global allocator counts the bytes this thread allocates
//! during the check. Its own test binary, since the allocator is process-wide.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use ironflowx_core::limits::{MAX_DATA_BYTES, MAX_METADATA_BYTES};
use ironflowx_operations::check_emit;
use ironflowx_proto::EmitRequest;

thread_local! {
    // `const`: reading them allocates nothing, so the allocator may read them.
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}

struct Counter;

// SAFETY: forwards to `System`; only counts.
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ARMED.with(Cell::get) {
            BYTES.with(|b| b.set(b.get() + layout.size()));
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
    BYTES.with(|b| b.set(0));
    ARMED.with(|a| a.set(true));
    let out = f();
    ARMED.with(|a| a.set(false));
    (BYTES.with(Cell::get), out)
}

fn request(name: &str, data: Option<Vec<u8>>, metadata: Option<Vec<u8>>) -> EmitRequest {
    EmitRequest {
        content_type: None,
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
    let req = request(
        "a.b",
        Some(vec![b' '; MAX_DATA_BYTES + 1]),
        Some(padded("{}", MAX_METADATA_BYTES)),
    );
    // The counter works: a copy of the request counts its payloads.
    let (bytes, copy) = allocated(|| req.clone());
    assert_eq!(bytes, "a.b".len() + MAX_DATA_BYTES + 1 + MAX_METADATA_BYTES);
    drop(copy);

    let accepted = request(
        "a.b",
        Some(padded("null", MAX_DATA_BYTES)),
        Some(padded("{}", MAX_METADATA_BYTES)),
    );
    assert_eq!(allocated(|| check_emit(&accepted)), (0, Ok(())));

    // Each refusal carries both payloads, so a copy of either counts.
    for (req, message, reason) in [
        (req, "event data exceeds maximum size", "data_too_large"),
        (
            request(
                "a.b",
                Some(padded("null", MAX_DATA_BYTES)),
                Some(vec![b' '; MAX_METADATA_BYTES + 1]),
            ),
            "event metadata exceeds maximum size",
            "metadata_too_large",
        ),
        // Payloads at their limits, beside a field that is refused.
        (
            request(
                "",
                Some(padded("null", MAX_DATA_BYTES)),
                Some(padded("{}", MAX_METADATA_BYTES)),
            ),
            "event name is required",
            "name_required",
        ),
    ] {
        let (bytes, checked) = allocated(|| check_emit(&req));
        let refused = checked.expect_err(message);
        assert_eq!(refused.message, message);
        assert_eq!(refused.reason.as_deref(), Some(reason));
        // The refusal's message, the error's copy of it, and the owned reason.
        assert_eq!(bytes, 2 * message.len() + reason.len(), "{message}");
    }
}
