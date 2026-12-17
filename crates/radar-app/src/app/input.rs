//! system's edit box brings the IME with its candidates by the caret, selection and paste.
use kit::scene::Rect;
use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, ClientToScreen, CreateFontW, DEFAULT_CHARSET, DeleteObject, FF_DONTCARE, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

// the edit box's messages (WinUser.h), which the `windows` crate keeps under a feature nothing else here needs
const EM_SETSEL: u32 = 0x00B1;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const EM_SETMARGINS: u32 = 0x00D3;

thread_local! {
    /// Some(true) once the box is to be kept (Enter, or the keyboard went elsewhere), Some(false) after Esc.
    static DONE: Cell<Option<bool>> = const { Cell::new(None) };
    /// The edit box's own procedure, under ours.
    static OLD: Cell<isize> = const { Cell::new(0) };
}

/// The box over `at` (DIPs of `owner`'s client area, `scale` pixels to one), holding `text`, taking at most `max`
/// characters. What it holds once Enter is pressed or a click lands elsewhere; None after Esc. Blocks until then, so
/// it runs on a thread of its own, as the dialogs do (`dialog::pick`).
pub(super) fn ask(owner: isize, at: Rect, scale: f32, text: &str, max: usize) -> Option<String> {
    let owner = HWND(owner as _);
    let px = |v: f32| (v * scale).round() as i32;
    DONE.set(None);
    // SAFETY: the box is made, run and destroyed on this thread; the font outlives it; our procedure hands every
    // message on to the box's own, kept in OLD before the first one can reach ours.
    unsafe {
        let mut p = POINT { x: px(at.x), y: px(at.y) };
        let _ = ClientToScreen(owner, &mut p);
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32);
        let edit = CreateWindowExW(WS_EX_TOOLWINDOW, w!("EDIT"), &HSTRING::from(text), style, p.x, p.y, px(at.w), px(at.h), Some(owner), None, None, None).ok()?;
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
        let typed = (DONE.get() == Some(true)).then(|| {
            let mut buf = vec![0u16; GetWindowTextLengthW(edit) as usize + 1];
            let n = GetWindowTextW(edit, &mut buf);
            String::from_utf16_lossy(&buf[..n as usize])
        });
        let _ = DestroyWindow(edit);
        if shared {
            let _ = AttachThreadInput(me, them, false);
        }
        let _ = DeleteObject(font.into());
        typed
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
        WM_KILLFOCUS => done(true),
        _ => {}
    }
    // SAFETY: OLD is the edit box's procedure, set before this one was put in
    unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(OLD.get()), h, msg, wp, lp) }
}
