use crate::wire::{from_bytes, to_bytes, Wire};
use core::ffi::c_void;
use std::vec::Vec;

/// with one build and kept on disk (the personal correction) is worked out again under another.
pub const LIB_ID: &str = env!("RADAR_MODEL_LIB_ID");

/// A buffer the module allocated; given back with `rm_free`.
#[repr(C)]
struct Buf {
    ptr: *mut u8,
    len: usize,
}

extern "C" {
    fn rm_call(op: u32, input: *const u8, len: usize, out: *mut Buf) -> i32;
    fn rm_feed_new() -> *mut c_void;
    fn rm_feed(feed: *mut c_void, op: u32, input: *const u8, len: usize, out: *mut Buf) -> i32;
    fn rm_feed_free(feed: *mut c_void);
    fn rm_free(ptr: *mut u8, len: usize);
}

fn answer<O: Wire>(status: i32, out: Buf) -> Option<O> {
    let mut bytes = Vec::new();
    if !out.ptr.is_null() {
        // SAFETY: the module hands over `len` bytes it allocated and does not touch again until `rm_free`
        bytes = unsafe { core::slice::from_raw_parts(out.ptr, out.len) }.to_vec();
        unsafe { rm_free(out.ptr, out.len) };
    }
    if status != 0 {
        return None;
    }
    from_bytes(&bytes)
}

/// One stateless call (`op`); None when the module has no model for it or the input was not one.
pub fn call<I: Wire, O: Wire>(op: u32, input: &I) -> Option<O> {
    let bytes = to_bytes(input);
    let mut out = Buf { ptr: core::ptr::null_mut(), len: 0 };
    // SAFETY: the input is read only for the call, `out` is written by it
    let status = unsafe { rm_call(op, bytes.as_ptr(), bytes.len(), &mut out) };
    answer(status, out)
}

/// One battle followed live: the module keeps what the frames of the battle need between them.
pub struct Feed(*mut c_void);

// SAFETY: the module's feed state is plain data, used by one thread at a time through `&mut`
unsafe impl Send for Feed {}

impl Feed {
    /// None without the live model.
    pub fn new() -> Option<Self> {
        let h = unsafe { rm_feed_new() };
        (!h.is_null()).then_some(Self(h))
    }

    pub fn call<I: Wire, O: Wire>(&mut self, op: u32, input: &I) -> Option<O> {
        let bytes: Vec<u8> = to_bytes(input);
        let mut out = Buf { ptr: core::ptr::null_mut(), len: 0 };
        let status = unsafe { rm_feed(self.0, op, bytes.as_ptr(), bytes.len(), &mut out) };
        answer(status, out)
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        unsafe { rm_feed_free(self.0) }
    }
}
