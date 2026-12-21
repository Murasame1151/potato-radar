//! the kit's window takes no typing, and the system's edit box brings the IME with its candidates by the caret,
//! selection and paste.
use kit::scene::Rect;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, ClientToScreen, CreateFontW, DEFAULT_CHARSET, DeleteObject, FF_DONTCARE, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

// the edit box's messages (WinUser.h), which the `windows` crate keeps under a feature nothing else here needs
const EM_SETSEL: u32 = 0x00B1;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const EM_SETMARGINS: u32 = 0x00D3;
const WM_FEEDBACK_DISMISS: u32 = WM_APP + 1;
const SLOT_IDLE: isize = 0;
const SLOT_PENDING: isize = -1;
const SLOT_DISMISSED: isize = -2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultiDone {
    Send,
    Draft,
    Cancel,
}

pub(super) enum MultiOutcome {
    Send(String),
    Draft(String),
    Cancel,
}

thread_local! {
    /// Some(true) once the box is to be kept (Enter, or the keyboard went elsewhere), Some(false) after Esc.
    static DONE: Cell<Option<bool>> = const { Cell::new(None) };
    /// Multi-line feedback editor completion reason.
    static MULTI_DONE: Cell<Option<MultiDone>> = const { Cell::new(None) };
    /// Shared live draft updated synchronously on WM_KILLFOCUS so clicking 发送 directly sees the latest text.
    static MULTI_LIVE: RefCell<Option<Arc<Mutex<Option<String>>>>> = const { RefCell::new(None) };
    /// Live change callback so the UI updates char count and button state while typing.
    static MULTI_ON_CHANGE: RefCell<Option<Box<dyn Fn(String)>>> = const { RefCell::new(None) };
    /// Last text sent to `MULTI_ON_CHANGE` to avoid duplicate wakes.
    static MULTI_LAST: RefCell<String> = const { RefCell::new(String::new()) };
    /// The edit box's own procedure, under ours.
    static OLD: Cell<isize> = const { Cell::new(0) };
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn read_edit_text(edit: HWND) -> String {
    // SAFETY: edit is a valid EDIT HWND on this thread.
    unsafe {
        let mut buf = vec![0u16; GetWindowTextLengthW(edit) as usize + 1];
        let n = GetWindowTextW(edit, &mut buf);
        normalize_newlines(&String::from_utf16_lossy(&buf[..n as usize]))
    }
}

fn read_edit_or_live(edit: HWND, live: &Mutex<Option<String>>) -> String {
    // SAFETY: IsWindow checks whether the HWND is still valid on this thread.
    if unsafe { IsWindow(Some(edit)).as_bool() } {
        return read_edit_text(edit);
    }
    live.lock().ok().and_then(|g| g.clone()).unwrap_or_else(|| MULTI_LAST.with_borrow(|last| last.clone()))
}

/// The box over `at` (DIPs of `owner`'s client area, `scale` pixels to one), holding `text`, taking at most `max`
/// characters. What it holds once Enter is pressed or a click lands elsewhere; None after Esc. Blocks until then, so
/// it runs on a thread of its own, as the dialogs do (`dialog::pick`).
pub(super) fn ask(owner: isize, at: Rect, scale: f32, text: &str, max: usize, hwnd_slot: Arc<AtomicIsize>) -> Option<String> {
    let owner = HWND(owner as _);
    let px = |v: f32| (v * scale).round() as i32;
    DONE.set(None);
    // SAFETY: the box is made, run and destroyed on this thread; the font outlives it; our procedure hands every
    // message on to the box's own, kept in OLD before the first one can reach ours.
    unsafe {
        let mut p = POINT { x: px(at.x), y: px(at.y) };
        let _ = ClientToScreen(owner, &mut p);
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32);
        let Ok(edit) = CreateWindowExW(WS_EX_TOOLWINDOW, w!("EDIT"), &HSTRING::from(text), style, p.x, p.y, px(at.w), px(at.h), Some(owner), None, None, None) else {
            clear_multiline(&hwnd_slot);
            return None;
        };
        if !publish_multiline(&hwnd_slot, edit.0 as isize) {
            let _ = DestroyWindow(edit);
            clear_multiline(&hwnd_slot);
            return None;
        }
        let font = CreateFontW(-px(14.0), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, FF_DONTCARE.0 as u32, w!("Microsoft YaHei UI"));
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(max)), None);
        let margin = px(6.0) as usize;
        SendMessageW(edit, EM_SETMARGINS, Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)), Some(LPARAM((margin | margin << 16) as isize)));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        OLD.set(SetWindowLongPtrW(edit, GWLP_WNDPROC, keys as *const () as isize));
        // the window's thread has the keyboard: shared with it, the box can take it
        let (me, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(owner, None));
        let shared = AttachThreadInput(me, them, true).as_bool();
        let _ = ShowWindow(edit, SW_SHOW);
        let _ = SetForegroundWindow(edit);
        let _ = SetFocus(Some(edit));
        let mut msg = MSG::default();
        while DONE.get().is_none() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        clear_multiline(&hwnd_slot);
        let alive = IsWindow(Some(edit)).as_bool();
        let typed = (DONE.get() == Some(true) && alive).then(|| read_edit_text(edit));
        if alive {
            let _ = DestroyWindow(edit);
        }
        if shared {
            let _ = AttachThreadInput(me, them, false);
        }
        let _ = DeleteObject(font.into());
        typed
    }
}

/// Marks a pending multi-line feedback session before HWND creation on the worker thread.
pub(super) fn arm_multiline(slot: &AtomicIsize) {
    slot.store(SLOT_PENDING, Ordering::Release);
}

/// Publishes the newly created EDIT HWND unless the pending session was already dismissed.
pub(super) fn publish_multiline(slot: &AtomicIsize, hwnd: isize) -> bool {
    if slot.compare_exchange(SLOT_PENDING, hwnd, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        return true;
    }
    let _ = slot.compare_exchange(SLOT_DISMISSED, SLOT_IDLE, Ordering::AcqRel, Ordering::Acquire);
    false
}

/// Clears any session state on exit or creation failure.
pub(super) fn clear_multiline(slot: &AtomicIsize) {
    slot.store(SLOT_IDLE, Ordering::Release);
}

/// Claims the active HWND to dismiss, or cancels a pending session before its HWND is published.
pub(super) fn take_dismiss_target(slot: &AtomicIsize) -> Option<isize> {
    let mut cur = slot.load(Ordering::Acquire);
    loop {
        match cur {
            SLOT_IDLE | SLOT_DISMISSED => return None,
            SLOT_PENDING => match slot.compare_exchange_weak(SLOT_PENDING, SLOT_DISMISSED, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return None,
                Err(next) => cur = next,
            },
            raw => match slot.compare_exchange_weak(raw, SLOT_IDLE, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(raw),
                Err(next) => cur = next,
            },
        }
    }
}

/// Dismisses an active or pending floating multi-line EDIT box cleanly, saving its draft.
pub(super) fn dismiss_multiline(slot: &AtomicIsize) {
    if let Some(raw) = take_dismiss_target(slot) {
        let hwnd = HWND(raw as _);
        // SAFETY: IsWindow guards against stale HWNDs before posting our private dismiss message.
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = PostMessageW(Some(hwnd), WM_FEEDBACK_DISMISS, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Multi-line feedback EDIT box over `at`: Enter inserts newline, Ctrl+Enter sends, Esc cancels, click outside keeps draft.
pub(super) fn ask_multiline(
    owner: isize,
    at: Rect,
    scale: f32,
    text: &str,
    max: usize,
    live: Arc<Mutex<Option<String>>>,
    hwnd_slot: Arc<AtomicIsize>,
    on_change: impl Fn(String) + 'static,
) -> MultiOutcome {
    let owner = HWND(owner as _);
    let px = |v: f32| (v * scale).round() as i32;
    MULTI_DONE.set(None);
    MULTI_LIVE.with_borrow_mut(|slot| *slot = Some(live.clone()));
    MULTI_ON_CHANGE.with_borrow_mut(|slot| *slot = Some(Box::new(on_change)));
    MULTI_LAST.with_borrow_mut(|last| *last = normalize_newlines(text));
    let initial = normalize_newlines(text).replace('\n', "\r\n");
    let utf16_len = initial.encode_utf16().count() as isize;
    // SAFETY: box, font and subclass proc stay on this thread for the duration of this modal loop.
    unsafe {
        let mut p = POINT { x: px(at.x), y: px(at.y) };
        let _ = ClientToScreen(owner, &mut p);
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0 | WS_VSCROLL.0 | ES_MULTILINE as u32 | ES_WANTRETURN as u32 | ES_AUTOVSCROLL as u32);
        let Ok(edit) = CreateWindowExW(WS_EX_TOOLWINDOW, w!("EDIT"), &HSTRING::from(initial.as_str()), style, p.x, p.y, px(at.w), px(at.h), Some(owner), None, None, None) else {
            clear_multiline(&hwnd_slot);
            MULTI_ON_CHANGE.with_borrow_mut(|slot| *slot = None);
            MULTI_LIVE.with_borrow_mut(|slot| *slot = None);
            return MultiOutcome::Cancel;
        };
        let font = CreateFontW(-px(14.0), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, FF_DONTCARE.0 as u32, w!("Microsoft YaHei UI"));
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(max)), None);
        let margin = px(8.0) as usize;
        SendMessageW(edit, EM_SETMARGINS, Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)), Some(LPARAM((margin | margin << 16) as isize)));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(utf16_len as usize)), Some(LPARAM(utf16_len)));
        OLD.set(SetWindowLongPtrW(edit, GWLP_WNDPROC, multi_keys as *const () as isize));
        if !publish_multiline(&hwnd_slot, edit.0 as isize) {
            MULTI_DONE.set(Some(MultiDone::Cancel));
            MULTI_ON_CHANGE.with_borrow_mut(|slot| *slot = None);
            MULTI_LIVE.with_borrow_mut(|slot| *slot = None);
            let _ = DestroyWindow(edit);
            let _ = DeleteObject(font.into());
            return MultiOutcome::Cancel;
        }
        let (me, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(owner, None));
        let shared = AttachThreadInput(me, them, true).as_bool();
        let _ = ShowWindow(edit, SW_SHOW);
        let _ = SetForegroundWindow(edit);
        let _ = SetFocus(Some(edit));
        let mut msg = MSG::default();
        while MULTI_DONE.get().is_none() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let outcome = match MULTI_DONE.get() {
            Some(MultiDone::Send) => {
                let s = read_edit_or_live(edit, &live);
                if let Ok(mut guard) = live.lock() {
                    *guard = Some(s.clone());
                }
                MultiOutcome::Send(s)
            }
            Some(MultiDone::Draft) => {
                let s = read_edit_or_live(edit, &live);
                if let Ok(mut guard) = live.lock() {
                    *guard = Some(s.clone());
                }
                MultiOutcome::Draft(s)
            }
            _ => {
                if let Ok(mut guard) = live.lock() {
                    *guard = None;
                }
                MultiOutcome::Cancel
            }
        };
        clear_multiline(&hwnd_slot);
        MULTI_ON_CHANGE.with_borrow_mut(|slot| *slot = None);
        MULTI_LIVE.with_borrow_mut(|slot| *slot = None);
        if IsWindow(Some(edit)).as_bool() {
            let _ = DestroyWindow(edit);
        }
        if shared {
            let _ = AttachThreadInput(me, them, false);
        }
        let _ = DeleteObject(font.into());
        outcome
    }
}

unsafe extern "system" fn keys(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let done = |keep| {
        if DONE.get().is_none() {
            DONE.set(Some(keep));
        }
        // the loop looks at DONE only once a message is taken, and a lost focus comes as a sent one, which is not
        // SAFETY: posting to this thread's own window
        let _ = unsafe { PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0)) };
    };
    match msg {
        // an IME turns the Enter that ends its line into VK_PROCESSKEY: this one is the user's
        WM_KEYDOWN if wp.0 == usize::from(VK_RETURN.0) || wp.0 == usize::from(VK_ESCAPE.0) => {
            done(wp.0 == usize::from(VK_RETURN.0));
            return LRESULT(0);
        }
        // the box beeps at both
        WM_CHAR if wp.0 == 0x0d || wp.0 == 0x1b => return LRESULT(0),
        WM_FEEDBACK_DISMISS | WM_CLOSE => {
            done(false);
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            if DONE.get().is_none() {
                DONE.set(Some(false));
                // SAFETY: exits the modal GetMessageW loop on this thread if the EDIT HWND is destroyed externally.
                unsafe { PostQuitMessage(0) };
            }
        }
        WM_KILLFOCUS => done(true),
        _ => {}
    }
    // SAFETY: OLD is the edit box's procedure, set before this one was put in
    unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(OLD.get()), h, msg, wp, lp) }
}

unsafe extern "system" fn multi_keys(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let finish = |how: MultiDone| {
        if MULTI_DONE.get().is_none() {
            if how == MultiDone::Cancel {
                MULTI_LIVE.with_borrow(|slot| {
                    if let Some(live) = slot
                        && let Ok(mut g) = live.lock()
                    {
                        *g = None;
                    }
                });
            } else {
                let text = read_edit_text(h);
                MULTI_LIVE.with_borrow(|slot| {
                    if let Some(live) = slot
                        && let Ok(mut g) = live.lock()
                    {
                        *g = Some(text.clone());
                    }
                });
            }
            MULTI_DONE.set(Some(how));
        }
        // SAFETY: posting to this thread's own window
        let _ = unsafe { PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0)) };
    };
    match msg {
        WM_FEEDBACK_DISMISS => {
            finish(MultiDone::Draft);
            return LRESULT(0);
        }
        WM_CLOSE => {
            finish(MultiDone::Draft);
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            if MULTI_DONE.get().is_none() {
                MULTI_DONE.set(Some(MultiDone::Draft));
                // SAFETY: exits the modal GetMessageW loop on this thread if the EDIT HWND is destroyed externally.
                unsafe { PostQuitMessage(0) };
            }
        }
        WM_KEYDOWN if wp.0 == usize::from(VK_ESCAPE.0) => {
            finish(MultiDone::Cancel);
            return LRESULT(0);
        }
        WM_KEYDOWN if wp.0 == usize::from(VK_RETURN.0) => {
            // SAFETY: queries virtual key state on the current thread
            let ctrl = (unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } as u16) & 0x8000 != 0;
            if ctrl {
                finish(MultiDone::Send);
                return LRESULT(0);
            }
        }
        // Ctrl+Enter sends '\n' (0x0A) as WM_CHAR; suppress Esc and Ctrl+Enter char beeps
        WM_CHAR if wp.0 == 0x1b || wp.0 == 0x0a => return LRESULT(0),
        WM_KILLFOCUS => finish(MultiDone::Draft),
        _ => {}
    }
    // SAFETY: OLD is the edit box's procedure, set before this one was put in
    let res = unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(OLD.get()), h, msg, wp, lp) };
    if MULTI_DONE.get().is_none()
        && matches!(msg, WM_CHAR | WM_KEYDOWN | WM_PASTE | WM_CUT | WM_CLEAR | WM_UNDO | WM_SETTEXT | WM_IME_ENDCOMPOSITION)
    {
        let cur = read_edit_text(h);
        let changed = MULTI_LAST.with_borrow_mut(|last| {
            if *last == cur {
                false
            } else {
                *last = cur.clone();
                true
            }
        });
        if changed {
            MULTI_LIVE.with_borrow(|slot| {
                if let Some(live) = slot
                    && let Ok(mut g) = live.lock()
                {
                    *g = Some(cur.clone());
                }
            });
            MULTI_ON_CHANGE.with_borrow(|cb| {
                if let Some(f) = cb {
                    f(cur);
                }
            });
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    const WM_SETTEXT_MSG: u32 = 0x000C;

    fn make_hidden_multiline_edit(initial: &str) -> HWND {
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0 | WS_VSCROLL.0 | ES_MULTILINE as u32 | ES_WANTRETURN as u32 | ES_AUTOVSCROLL as u32);
        // SAFETY: creating a hidden EDIT window on the current thread for unit testing.
        unsafe { CreateWindowExW(WS_EX_TOOLWINDOW, w!("EDIT"), &HSTRING::from(initial), style, 0, 0, 200, 100, None, None, None, None).unwrap() }
    }

    #[test]
    fn feedback_r5_1_wm_close_preserves_draft_and_exits_cleanly() {
        let live = Arc::new(Mutex::new(Some("line1\nline2".to_string())));
        MULTI_DONE.set(None);
        MULTI_LIVE.with_borrow_mut(|slot| *slot = Some(live.clone()));
        MULTI_ON_CHANGE.with_borrow_mut(|slot| *slot = None);
        MULTI_LAST.with_borrow_mut(|last| *last = "line1\nline2".to_string());

        // Part A: WM_CLOSE must keep the EDIT HWND alive and save the draft.
        let edit_a = make_hidden_multiline_edit("line1\r\nline2");
        // SAFETY: subclassing our own thread's EDIT HWND and sending WM_SETTEXT / WM_CLOSE.
        unsafe {
            OLD.set(SetWindowLongPtrW(edit_a, GWLP_WNDPROC, multi_keys as *const () as isize));
            let updated = HSTRING::from("edited\r\ndraft");
            SendMessageW(edit_a, WM_SETTEXT_MSG, None, Some(LPARAM(updated.as_ptr() as isize)));
            SendMessageW(edit_a, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
            assert!(IsWindow(Some(edit_a)).as_bool(), "WM_CLOSE must not destroy the EDIT HWND");
            assert_eq!(MULTI_DONE.get(), Some(MultiDone::Draft));
            assert_eq!(read_edit_or_live(edit_a, &live), "edited\ndraft");
            assert_eq!(*live.lock().unwrap(), Some("edited\ndraft".to_string()));
            let _ = DestroyWindow(edit_a);
        }

        // Part B: external DestroyWindow while MULTI_DONE is None must set Draft and post WM_QUIT.
        let live_b = Arc::new(Mutex::new(Some("keep\nme".to_string())));
        MULTI_DONE.set(None);
        MULTI_LIVE.with_borrow_mut(|slot| *slot = Some(live_b.clone()));
        MULTI_ON_CHANGE.with_borrow_mut(|slot| *slot = None);
        MULTI_LAST.with_borrow_mut(|last| *last = "keep\nme".to_string());

        let edit_b = make_hidden_multiline_edit("keep\r\nme");
        // SAFETY: subclassing our own thread's EDIT HWND, destroying it, and draining WM_QUIT.
        unsafe {
            OLD.set(SetWindowLongPtrW(edit_b, GWLP_WNDPROC, multi_keys as *const () as isize));
            let _ = DestroyWindow(edit_b);
            assert!(!IsWindow(Some(edit_b)).as_bool());
            assert_eq!(MULTI_DONE.get(), Some(MultiDone::Draft));
            assert_eq!(read_edit_or_live(edit_b, &live_b), "keep\nme");
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool(), "WM_NCDESTROY must post WM_QUIT so GetMessageW does not hang");
        }

        MULTI_DONE.set(None);
        MULTI_LIVE.with_borrow_mut(|slot| *slot = None);
        MULTI_ON_CHANGE.with_borrow_mut(|slot| *slot = None);
        MULTI_LAST.with_borrow_mut(|last| last.clear());
    }

    #[test]
    fn normalize_newlines_handles_mixed_line_endings_and_roundtrips() {
        assert_eq!(normalize_newlines("a\rb\nc\r\nd\r\r\ne"), "a\nb\nc\nd\n\ne");
        let roundtrip = |s: &str| normalize_newlines(&normalize_newlines(s).replace('\n', "\r\n"));
        assert_eq!(roundtrip("line1\rline2\nline3\r\nline4\r\r\nline5"), "line1\nline2\nline3\nline4\n\nline5");
    }
}
