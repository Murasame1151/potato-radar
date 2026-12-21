use crate::{feed_op, FrameIn, FrameOut, J04Frame};
use crate::wire::{from_bytes, to_bytes, Wire};
use core::ffi::c_void;

/// with one build and kept on disk (the personal correction) is worked out again under another.
pub const LIB_ID: &str = env!("RADAR_MODEL_LIB_ID");
/// True when linked against an explicit `RADAR_MODEL_LIB_DIR` archive instead of the legacy repo fallback.
pub const LINKED_EXTERNAL: bool = env!("RADAR_MODEL_EXTERNAL").len() == 1 && env!("RADAR_MODEL_EXTERNAL").as_bytes()[0] == b'1';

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

struct BufGuard(Buf);

impl Drop for BufGuard {
    fn drop(&mut self) {
        if !self.0.ptr.is_null() {
            // SAFETY: the module handed over `len` bytes allocated with its heap and expects `rm_free` once.
            unsafe { rm_free(self.0.ptr, self.0.len) };
        }
    }
}

fn answer<O: Wire>(status: i32, out: Buf) -> Option<O> {
    let guard = BufGuard(out);
    if status != 0 {
        return None;
    }
    let bytes = if guard.0.ptr.is_null() || guard.0.len == 0 {
        &[]
    } else {
        // SAFETY: valid for the lifetime of `guard` until `Drop` calls `rm_free`.
        unsafe { core::slice::from_raw_parts(guard.0.ptr, guard.0.len) }
    };
    from_bytes(bytes)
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum J04CallError {
    Rejected,
    InvalidResponse,
}

// SAFETY: the module's feed state is plain data, used by one thread at a time through `&mut`
unsafe impl Send for Feed {}

impl Feed {
    /// None without the live model.
    pub fn new() -> Option<Self> {
        let h = unsafe { rm_feed_new() };
        (!h.is_null()).then_some(Self(h))
    }

    pub fn call<I: Wire, O: Wire>(&mut self, op: u32, input: &I) -> Option<O> {
        let (status, out) = self.send(op, &to_bytes(input));
        answer(status, out)
    }

    /// Call operation 11 with the FrameIn prefix and J04 suffix. The observer sees the actual FFI request.
    pub fn j04_frame(
        &mut self, frame: &FrameIn, j04: &J04Frame, observe: impl FnOnce(&[u8]),
    ) -> Result<FrameOut, J04CallError> {
        let mut bytes = to_bytes(frame);
        j04.put(&mut bytes);
        observe(&bytes);
        let (status, out) = self.send(feed_op::J04_FRAME, &bytes);
        let response = answer(status, out);
        if status != 0 {
            return Err(J04CallError::Rejected);
        }
        response.ok_or(J04CallError::InvalidResponse)
    }

    fn send(&mut self, op: u32, bytes: &[u8]) -> (i32, Buf) {
        let mut out = Buf { ptr: core::ptr::null_mut(), len: 0 };
        let status = unsafe { rm_feed(self.0, op, bytes.as_ptr(), bytes.len(), &mut out) };
        (status, out)
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        unsafe { rm_feed_free(self.0) }
    }
}
