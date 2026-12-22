//! Independent always-on-top mini window: shares the main UI thread's message loop and renders via `kit::renderer::Renderer::plain`.
//! Supports remembered position, horizontal width resizing (left/right edges) and proportional scaling (top/bottom edges and corners),
//! click-through lock (only the top-right padlock responds, without activating or stealing focus from the game), and clean teardown.
use super::client::News;
use crate::view::{Hit, MINI, MINI_MAX_SCALE, MINI_MAX_W, MINI_MIN_SCALE, MINI_MIN_W, Style};
use kit::renderer::Renderer;
use kit::scene::{Rect, Scene};
use kit::window::Waker;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Once;
use std::sync::mpsc::Sender;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow, PtInRect, ScreenToClient, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

const MINI_CLASS: &str = "PotatoRadarMini";
const MAIN_CLASS: &str = "PotatoRadar";
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_THROUGH: usize = 1;
const TIMER_TOP: usize = 2;
const TIMER_ANIM: usize = 3;
const TIMER_TRIM: usize = 4;
const TIMER_RETRY: usize = 5;
const THROUGH: u32 = WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;
const BASE_EX: u32 = WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
const MINI_STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | WS_THICKFRAME.0);
const RESIZE_BORDER_DIP: f32 = 6.0;

static REGISTER_CLASS: Once = Once::new();

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MiniEvent {
    StartupOpen,
    Click(Hit),
    Hover(Option<Hit>),
    Sizing { width: f32, scale: f32 },
    Settled { pos: (i32, i32), width: f32, scale: f32 },
    Tick,
    Poll,
    Closed,
}

pub(super) fn clamp_mini_width(w: f32) -> f32 {
    if w.is_finite() { w.clamp(MINI_MIN_W, MINI_MAX_W) } else { MINI.0 }
}

pub(super) fn clamp_mini_scale(s: f32) -> f32 {
    if s.is_finite() { s.clamp(MINI_MIN_SCALE, MINI_MAX_SCALE) } else { 1.0 }
}

/// Computes the physical pixel size `(w, h)` for a mini window with logical `(width, content_h)` and effective scale `eff_scale`.
pub(super) fn mini_pixel_size(width: f32, content_h: f32, eff_scale: f32) -> (i32, i32) {
    let eff = eff_scale.max(0.25);
    ((width * eff).round().max(1.0) as i32, (content_h * eff).round().max(1.0) as i32)
}

/// Clamps a mini window's top-left position into `work` so it always stays fully inside a visible monitor.
pub(super) fn clamp_mini_pos(pos: Option<(i32, i32)>, size: (i32, i32), work: (i32, i32, i32, i32)) -> (i32, i32) {
    let (wl, wt, wr, wb) = work;
    let (x, y) = pos.unwrap_or((wl + 40, wt + 40));
    let max_x = (wr - size.0).max(wl);
    let max_y = (wb - size.1).max(wt);
    (x.clamp(wl, max_x), y.clamp(wt, max_y))
}

/// Pure sizing rule for `WM_SIZING`:
/// - `WMSZ_LEFT` / `WMSZ_RIGHT`: adjusts logical `width` only (keeps `scale` and pixel height fixed).
/// - Top/bottom edges and all four corners: adjusts proportional `scale` only (keeps logical `width` fixed) and anchors the opposite edge/corner.
pub(super) fn compute_mini_sizing(
    edge: u32,
    rect: RECT,
    cur_width: f32,
    cur_scale: f32,
    content_h: f32,
    base_scale: f32,
) -> (f32, f32, RECT) {
    let base = base_scale.max(0.25);
    let cur_w = clamp_mini_width(cur_width);
    let cur_s = clamp_mini_scale(cur_scale);
    let content_h = content_h.max(40.0);

    if edge == WMSZ_LEFT || edge == WMSZ_RIGHT {
        let eff = base * cur_s;
        let desired_w = (rect.right - rect.left).max(1) as f32;
        let new_w = clamp_mini_width(desired_w / eff);
        let (px_w, px_h) = mini_pixel_size(new_w, content_h, eff);
        let mut out = rect;
        if edge == WMSZ_LEFT {
            out.left = out.right - px_w;
        } else {
            out.right = out.left + px_w;
        }
        out.bottom = out.top + px_h;
        return (new_w, cur_s, out);
    }

    let desired_w = (rect.right - rect.left).max(1) as f32;
    let desired_h = (rect.bottom - rect.top).max(1) as f32;
    let scale_w = desired_w / (cur_w * base);
    let scale_h = desired_h / (content_h * base);
    let raw_scale = match edge {
        WMSZ_TOP | WMSZ_BOTTOM => scale_h,
        _ => {
            if (scale_w - cur_s).abs() >= (scale_h - cur_s).abs() {
                scale_w
            } else {
                scale_h
            }
        }
    };
    let new_s = clamp_mini_scale(raw_scale);
    let (px_w, px_h) = mini_pixel_size(cur_w, content_h, base * new_s);
    let mut out = rect;
    match edge {
        WMSZ_TOP => {
            out.top = out.bottom - px_h;
            out.right = out.left + px_w;
        }
        WMSZ_BOTTOM => {
            out.bottom = out.top + px_h;
            out.right = out.left + px_w;
        }
        WMSZ_TOPLEFT => {
            out.left = out.right - px_w;
            out.top = out.bottom - px_h;
        }
        WMSZ_TOPRIGHT => {
            out.right = out.left + px_w;
            out.top = out.bottom - px_h;
        }
        WMSZ_BOTTOMLEFT => {
            out.left = out.right - px_w;
            out.bottom = out.top + px_h;
        }
        _ => {
            // WMSZ_BOTTOMRIGHT and any fallback
            out.right = out.left + px_w;
            out.bottom = out.top + px_h;
        }
    }
    (cur_w, new_s, out)
}

/// Pure hit-test helper for non-client border/corner detection when unlocked.
pub(super) fn border_hit(cx: i32, cy: i32, w: i32, h: i32, border: i32) -> Option<u32> {
    if w <= 0 || h <= 0 || border <= 0 {
        return None;
    }
    let left = cx < border;
    let right = cx >= w - border;
    let top = cy < border;
    let bottom = cy >= h - border;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(HTTOPLEFT),
        (_, true, true, _) => Some(HTTOPRIGHT),
        (true, _, _, true) => Some(HTBOTTOMLEFT),
        (_, true, _, true) => Some(HTBOTTOMRIGHT),
        (true, _, _, _) => Some(HTLEFT),
        (_, true, _, _) => Some(HTRIGHT),
        (_, _, true, _) => Some(HTTOP),
        (_, _, _, true) => Some(HTBOTTOM),
        _ => None,
    }
}

/// Finds the main `PotatoRadar` window on the current UI thread without touching other instances.
pub(super) fn find_main_hwnd() -> isize {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
        let mut buf = [0u16; 64];
        // SAFETY: reads class name into stack buffer and writes result to caller-owned `isize` pointer.
        unsafe {
            let len = GetClassNameW(hwnd, &mut buf) as usize;
            if len == MAIN_CLASS.len() && String::from_utf16_lossy(&buf[..len]) == MAIN_CLASS {
                *(lp.0 as *mut isize) = hwnd.0 as isize;
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut found: isize = 0;
    // SAFETY: enumerates windows on the current thread with a stack-local out pointer.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(enum_proc), LPARAM(&raw mut found as isize));
        if found == 0 {
            let active = GetActiveWindow();
            if !active.0.is_null() {
                found = active.0 as isize;
            }
        }
    }
    found
}

pub(super) fn minimize_main(hwnd: isize) {
    let hwnd = HWND(hwnd as _);
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY: minimizes our own main window if still valid.
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() && !IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}

pub(super) fn restore_main(hwnd: isize) {
    let hwnd = HWND(hwnd as _);
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY: restores and activates our own main window when the user explicitly clicks 「主窗」.
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

struct MiniState {
    renderer: Renderer<Style>,
    post: Sender<News>,
    waker: Waker,
    scene: Option<Scene<Style>>,
    shown: Option<Scene<Style>>,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    width: f32,
    scale: f32,
    global_ui_scale: f32,
    content_h: f32,
    locked: bool,
    tracking: bool,
    refresh_text: bool,
    animating: bool,
    visible: bool,
}

impl MiniState {
    fn emit(&self, ev: MiniEvent) {
        if self.post.send(News::Mini(ev)).is_ok() {
            self.waker.wake();
        }
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    fn is_lock_hit(&self, x: f32, y: f32) -> bool {
        self.hits.iter().any(|(r, h)| *h == Hit::Lock && r.contains(x, y))
    }

    fn render_current(&mut self, hwnd: HWND) {
        if !self.visible {
            return;
        }
        let Some(scene) = self.scene.clone() else { return };
        let Ok(ready) = self.renderer.prepare(hwnd, self.refresh_text) else {
            return;
        };
        if !ready {
            self.shown = None;
            // SAFETY: one-shot retry after device loss on our own window.
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_RETRY, 32, None);
            }
            return;
        }
        if self.refresh_text {
            self.refresh_text = false;
            self.shown = None;
        }
        if self.shown.as_ref() == Some(&scene) {
            return;
        }
        self.renderer.wait_frame();
        match self.renderer.render(&scene) {
            Ok(true) => {
                self.shown = Some(scene);
                // SAFETY: resets idle trim timer on our own window.
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_TRIM, 15_000, None);
                }
            }
            Ok(false) => {
                self.shown = None;
                // SAFETY: one-shot retry after device loss on our own window.
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_RETRY, 32, None);
                }
            }
            Err(_) => {}
        }
    }
}

pub(super) struct MiniWin {
    hwnd: HWND,
    state: Rc<RefCell<MiniState>>,
}

impl MiniWin {
    pub(super) fn open(
        main_hwnd: isize,
        pos: Option<(i32, i32)>,
        width: f32,
        scale: f32,
        global_ui_scale: f32,
        content_h: f32,
        post: Sender<News>,
        waker: Waker,
    ) -> Option<Self> {
        let width = clamp_mini_width(width);
        let scale = clamp_mini_scale(scale);
        let global_ui_scale = if global_ui_scale.is_finite() && global_ui_scale > 0.0 { global_ui_scale } else { 1.0 };
        let content_h = content_h.max(40.0);
        let class_wide: Vec<u16> = MINI_CLASS.encode_utf16().chain(Some(0)).collect();

        // SAFETY: registers our window class once and creates a borderless topmost tool window on the UI thread.
        let hwnd = unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            REGISTER_CLASS.call_once(|| {
                let _ = RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(mini_wndproc),
                    hInstance: instance,
                    lpszClassName: PCWSTR(class_wide.as_ptr()),
                    ..Default::default()
                });
            });
            // Pick target monitor work area before creation.
            let initial_dpi = if main_hwnd != 0 { GetDpiForWindow(HWND(main_hwnd as _)).max(96) } else { 96 };
            let est_size = mini_pixel_size(width, content_h, (initial_dpi as f32 / 96.0) * global_ui_scale * scale);
            let work = monitor_work(main_hwnd, pos, est_size);
            let (x, y) = clamp_mini_pos(pos, est_size, work);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(BASE_EX),
                PCWSTR(class_wide.as_ptr()),
                w!(""),
                MINI_STYLE,
                x,
                y,
                est_size.0,
                est_size.1,
                None,
                None,
                Some(instance),
                None,
            )
            .ok()?;
            // Refine pixel size for the actual monitor DPI where the window landed, then re-clamp.
            let actual_dpi = GetDpiForWindow(hwnd).max(96);
            let actual_size = mini_pixel_size(width, content_h, (actual_dpi as f32 / 96.0) * global_ui_scale * scale);
            let actual_work = monitor_work(hwnd.0 as isize, pos, actual_size);
            let (ax, ay) = clamp_mini_pos(pos, actual_size, actual_work);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), ax, ay, actual_size.0, actual_size.1, SWP_NOACTIVATE | SWP_FRAMECHANGED);
            hwnd
        };

        let Ok(mut renderer) = Renderer::plain(hwnd) else {
            // SAFETY: destroys window we just created on renderer init failure.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return None;
        };
        renderer.set_translucent(true);
        renderer.set_ui_scale(global_ui_scale * scale);

        let state = Rc::new(RefCell::new(MiniState {
            renderer,
            post,
            waker,
            scene: None,
            shown: None,
            hits: Vec::new(),
            hover: None,
            pressed: None,
            width,
            scale,
            global_ui_scale,
            content_h,
            locked: false,
            tracking: false,
            refresh_text: true,
            animating: false,
            visible: true,
        }));
        let raw = Rc::as_ptr(&state) as isize;
        // SAFETY: `MiniWin` keeps `state` alive and clears `GWLP_USERDATA` before drop/destroy.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw);
            let _ = SetTimer(Some(hwnd), TIMER_TOP, 1000, None);
        }
        Some(Self { hwnd, state })
    }

    pub(super) fn show(&self) {
        let mut s = self.state.borrow_mut();
        s.visible = true;
        s.render_current(self.hwnd);
        let locked = s.locked;
        drop(s);
        // SAFETY: shows our own window without activating/stealing focus.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = SetTimer(Some(self.hwnd), TIMER_TOP, 1000, None);
        }
        if locked {
            self.set_locked(true);
        }
    }

    pub(super) fn hide(&self) {
        {
            let mut s = self.state.borrow_mut();
            s.visible = false;
            s.animating = false;
        }
        // SAFETY: hides our own window and stops timers while hidden (e.g. during HK_TOGGLE full overlay).
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_THROUGH);
            let _ = KillTimer(Some(self.hwnd), TIMER_TOP);
            let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub(super) fn set_locked(&self, locked: bool) {
        {
            let mut s = self.state.borrow_mut();
            s.locked = locked;
            if locked {
                s.pressed = None;
            }
        }
        // SAFETY: updates click-through timer and extended style on our own window.
        unsafe {
            if locked {
                let _ = SetTimer(Some(self.hwnd), TIMER_THROUGH, 50, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_THROUGH);
            }
        }
        apply_through(self.hwnd, locked);
    }

    pub(super) fn set_global_scale(&self, global_ui_scale: f32) {
        let global_ui_scale = if global_ui_scale.is_finite() && global_ui_scale > 0.0 { global_ui_scale } else { 1.0 };
        let (width, scale, content_h) = {
            let mut s = self.state.borrow_mut();
            if (s.global_ui_scale - global_ui_scale).abs() < 1e-4 {
                return;
            }
            s.global_ui_scale = global_ui_scale;
            let eff_ui = global_ui_scale * s.scale;
            s.renderer.set_ui_scale(eff_ui);
            s.shown = None;
            (s.width, s.scale, s.content_h)
        };
        resize_keeping_origin(self.hwnd, width, content_h, global_ui_scale * scale);
    }

    pub(super) fn set_content_height(&self, content_h: f32) {
        let content_h = content_h.max(40.0);
        let (width, eff_ui) = {
            let mut s = self.state.borrow_mut();
            if (s.content_h - content_h).abs() < 0.25 {
                return;
            }
            s.content_h = content_h;
            s.shown = None;
            (s.width, s.global_ui_scale * s.scale)
        };
        resize_keeping_origin(self.hwnd, width, content_h, eff_ui);
    }

    pub(super) fn update(&self, scene: Scene<Style>, hits: Vec<(Rect, Hit)>, animating: bool) {
        let prev_anim = {
            let mut s = self.state.borrow_mut();
            let prev = s.animating;
            s.scene = Some(scene);
            s.hits = hits;
            s.animating = animating;
            s.render_current(self.hwnd);
            prev
        };
        if animating != prev_anim {
            // SAFETY: starts/stops 60fps animation timer only while alert pulse is active.
            unsafe {
                if animating {
                    let _ = SetTimer(Some(self.hwnd), TIMER_ANIM, 16, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
                }
            }
        }
    }

    pub(super) fn scale_now(&self) -> f32 {
        self.state.borrow().renderer.scale()
    }
}

impl Drop for MiniWin {
    fn drop(&mut self) {
        // SAFETY: detaches state pointer before destroying our own window so no late callback can touch freed memory.
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = KillTimer(Some(self.hwnd), TIMER_THROUGH);
                let _ = KillTimer(Some(self.hwnd), TIMER_TOP);
                let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
                let _ = KillTimer(Some(self.hwnd), TIMER_TRIM);
                let _ = KillTimer(Some(self.hwnd), TIMER_RETRY);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn monitor_work(ref_hwnd: isize, pos: Option<(i32, i32)>, size: (i32, i32)) -> (i32, i32, i32, i32) {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: queries monitor work area with valid local structs.
    unsafe {
        let mon = if let Some((x, y)) = pos {
            let r = RECT { left: x, top: y, right: x + size.0.max(1), bottom: y + size.1.max(1) };
            MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(HWND(ref_hwnd as _), MONITOR_DEFAULTTONEAREST)
        };
        let _ = GetMonitorInfoW(mon, &mut info);
    }
    let w = info.rcWork;
    (w.left, w.top, w.right, w.bottom)
}

fn resize_keeping_origin(hwnd: HWND, width: f32, content_h: f32, eff_ui_scale: f32) {
    // SAFETY: repositions/resizes our own window within its monitor work area without activating.
    unsafe {
        let mut cur = RECT::default();
        if GetWindowRect(hwnd, &mut cur).is_err() {
            return;
        }
        let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        let size = mini_pixel_size(width, content_h, dpi * eff_ui_scale);
        let work = monitor_work(hwnd.0 as isize, Some((cur.left, cur.top)), size);
        let (x, y) = clamp_mini_pos(Some((cur.left, cur.top)), size, work);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, size.0, size.1, SWP_NOACTIVATE);
    }
}

fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut MiniState) -> R) -> Option<R> {
    // SAFETY: pointer stored in GWLP_USERDATA is owned by `MiniWin` and cleared before drop.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<MiniState> };
    let cell = unsafe { ptr.as_ref() }?;
    let mut guard = cell.try_borrow_mut().ok()?;
    Some(f(&mut guard))
}

fn apply_through(hwnd: HWND, locked: bool) {
    // SAFETY: queries cursor position and updates click-through ex-style on our own window.
    unsafe {
        let mut p = POINT::default();
        let mut r = RECT::default();
        let _ = GetCursorPos(&mut p);
        let _ = ScreenToClient(hwnd, &mut p);
        let _ = GetClientRect(hwnd, &mut r);
        let on_lock = PtInRect(&r, p).as_bool()
            && with_state(hwnd, |s| {
                let scale = s.renderer.scale().max(0.25);
                s.is_lock_hit(p.x as f32 / scale, p.y as f32 / scale)
            })
            .unwrap_or(false);
        let old = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let new = if locked && !on_lock && GetCapture() != hwnd {
            old | THROUGH
        } else {
            old & !THROUGH
        };
        if new != old {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
        }
    }
}

extern "system" fn mini_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let point = || POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
    // SAFETY: standard Win32 message handling on our own mini window.
    unsafe {
        match msg {
            // Borderless client area while preserving WS_THICKFRAME for native 8-way resize.
            WM_NCCALCSIZE if wp.0 != 0 => return LRESULT(0),
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => return LRESULT(1),
            WM_NCLBUTTONDBLCLK => {
                if wp.0 == HTCAPTION as usize {
                    with_state(hwnd, |s| {
                        if !s.locked {
                            s.emit(MiniEvent::Click(Hit::Restore));
                        }
                    });
                }
                return LRESULT(0);
            }
            WM_SYSCOMMAND if (wp.0 & 0xFFF0) == SC_MAXIMIZE as usize => return LRESULT(0),
            WM_CLOSE => {
                with_state(hwnd, |s| s.emit(MiniEvent::Closed));
                return LRESULT(0);
            }
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                with_state(hwnd, |s| {
                    s.shown = None;
                    s.render_current(hwnd);
                });
                return LRESULT(0);
            }
            WM_SIZE => {
                with_state(hwnd, |s| {
                    s.shown = None;
                    s.render_current(hwnd);
                });
                return LRESULT(0);
            }
            WM_GETMINMAXINFO => {
                if let Some((min_w, min_h)) = with_state(hwnd, |s| {
                    let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                    let base = dpi * s.global_ui_scale;
                    mini_pixel_size(MINI_MIN_W, s.content_h, base * MINI_MIN_SCALE)
                }) && let Some(info) = (lp.0 as *mut MINMAXINFO).as_mut()
                {
                    info.ptMinTrackSize = POINT { x: min_w, y: min_h };
                }
                return LRESULT(0);
            }
            WM_SIZING => {
                let edge = wp.0 as u32;
                if let Some(rect) = (lp.0 as *mut RECT).as_mut() {
                    with_state(hwnd, |s| {
                        let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                        let base = dpi * s.global_ui_scale;
                        let (next_w, next_s, adjusted) = compute_mini_sizing(edge, *rect, s.width, s.scale, s.content_h, base);
                        *rect = adjusted;
                        let w_changed = (next_w - s.width).abs() > 0.25;
                        let s_changed = (next_s - s.scale).abs() > 0.001;
                        s.width = next_w;
                        s.scale = next_s;
                        if s_changed {
                            s.renderer.set_ui_scale(s.global_ui_scale * next_s);
                            s.shown = None;
                        }
                        if w_changed || s_changed {
                            s.emit(MiniEvent::Sizing { width: next_w, scale: next_s });
                        }
                    });
                    return LRESULT(1);
                }
            }
            WM_EXITSIZEMOVE => {
                let mut r = RECT::default();
                if GetWindowRect(hwnd, &mut r).is_ok() {
                    with_state(hwnd, |s| {
                        s.shown = None;
                        s.render_current(hwnd);
                        s.emit(MiniEvent::Settled { pos: (r.left, r.top), width: s.width, scale: s.scale });
                    });
                }
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let new_dpi = ((wp.0 >> 16) as u16).max(96) as f32 / 96.0;
                if let Some(suggested) = (lp.0 as *const RECT).as_ref() {
                    let target = with_state(hwnd, |s| {
                        s.refresh_text = true;
                        s.shown = None;
                        mini_pixel_size(s.width, s.content_h, new_dpi * s.global_ui_scale * s.scale)
                    });
                    if let Some((pw, ph)) = target {
                        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), suggested.left, suggested.top, pw, ph, SWP_NOACTIVATE);
                    }
                }
                return LRESULT(0);
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                with_state(hwnd, |s| {
                    s.refresh_text = true;
                    s.shown = None;
                    s.render_current(hwnd);
                });
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_NCHITTEST => {
                let mut p = point();
                let _ = ScreenToClient(hwnd, &mut p);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                let border = (RESIZE_BORDER_DIP * dpi).round().clamp(5.0, 12.0) as i32;
                let ht = with_state(hwnd, |s| {
                    let scale = s.renderer.scale().max(0.25);
                    let (dx, dy) = (p.x as f32 / scale, p.y as f32 / scale);
                    if s.locked {
                        return if s.is_lock_hit(dx, dy) { HTCLIENT } else { HTTRANSPARENT as u32 };
                    }
                    if let Some(edge_ht) = border_hit(p.x, p.y, client.right, client.bottom, border) {
                        return edge_ht;
                    }
                    if s.hit_at(dx, dy).is_some() { HTCLIENT } else { HTCAPTION }
                })
                .unwrap_or(HTCLIENT);
                return LRESULT(ht as i32 as isize);
            }
            WM_MOUSEMOVE => {
                let p = point();
                with_state(hwnd, |s| {
                    if !std::mem::replace(&mut s.tracking, true) {
                        let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        });
                    }
                    let scale = s.renderer.scale().max(0.25);
                    let hit = s.hit_at(p.x as f32 / scale, p.y as f32 / scale);
                    let hit = if s.locked { hit.filter(|h| *h == Hit::Lock) } else { hit };
                    if hit != s.hover {
                        s.hover = hit;
                        s.emit(MiniEvent::Hover(hit));
                    }
                });
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                with_state(hwnd, |s| {
                    s.tracking = false;
                    if s.hover.take().is_some() {
                        s.emit(MiniEvent::Hover(None));
                    }
                });
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                SetCapture(hwnd);
                let p = point();
                with_state(hwnd, |s| {
                    let scale = s.renderer.scale().max(0.25);
                    let hit = s.hit_at(p.x as f32 / scale, p.y as f32 / scale);
                    s.pressed = if s.locked { hit.filter(|h| *h == Hit::Lock) } else { hit };
                });
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                let p = point();
                with_state(hwnd, |s| {
                    let scale = s.renderer.scale().max(0.25);
                    let hit = s.hit_at(p.x as f32 / scale, p.y as f32 / scale);
                    let hit = if s.locked { hit.filter(|h| *h == Hit::Lock) } else { hit };
                    if let Some(clicked) = s.pressed.take().filter(|prev| Some(*prev) == hit) {
                        s.emit(MiniEvent::Click(clicked));
                    }
                });
                return LRESULT(0);
            }
            WM_SETCURSOR if lp.0 as u16 as u32 == HTCLIENT => {
                let hand = with_state(hwnd, |s| s.hover.is_some()).unwrap_or(false);
                SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
                return LRESULT(1);
            }
            WM_TIMER if wp.0 == TIMER_THROUGH => {
                apply_through(hwnd, true);
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_TOP => {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                with_state(hwnd, |s| s.emit(MiniEvent::Poll));
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_ANIM => {
                with_state(hwnd, |s| s.emit(MiniEvent::Tick));
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_TRIM => {
                let _ = KillTimer(Some(hwnd), TIMER_TRIM);
                with_state(hwnd, |s| {
                    let _ = s.renderer.trim();
                });
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER_RETRY => {
                let _ = KillTimer(Some(hwnd), TIMER_RETRY);
                with_state(hwnd, |s| s.render_current(hwnd));
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_mini_pos_keeps_window_inside_work_area_and_recovers_offscreen_monitor() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(clamp_mini_pos(Some((400, 200)), (260, 174), work), (400, 200));
        // Unplugged secondary monitor on the right or far left gets clamped back inside visible work area.
        assert_eq!(clamp_mini_pos(Some((2500, 1400)), (260, 174), work), (1660, 866));
        assert_eq!(clamp_mini_pos(Some((-800, -100)), (260, 174), work), (0, 0));
        // Negative-coordinate secondary monitor (left of primary) works when its own work area is passed.
        let left_mon = (-1920, 0, 0, 1040);
        assert_eq!(clamp_mini_pos(Some((-1800, 100)), (260, 174), left_mon), (-1800, 100));
        // Default placement when no saved position exists.
        assert_eq!(clamp_mini_pos(None, (260, 174), work), (40, 40));
    }

    #[test]
    fn compute_mini_sizing_horizontal_changes_width_only_and_clamps() {
        let content_h = 174.0;
        let base_scale = 1.0;
        let cur_w = 260.0;
        let cur_s = 1.0;

        // Dragging right edge wider adjusts width only, keeping scale and height fixed.
        let rect = RECT { left: 100, top: 50, right: 480, bottom: 260 };
        let (nw, ns, out) = compute_mini_sizing(WMSZ_RIGHT, rect, cur_w, cur_s, content_h, base_scale);
        assert!((nw - 380.0).abs() < 0.01);
        assert!((ns - 1.0).abs() < 0.001);
        assert_eq!((out.left, out.top, out.right, out.bottom), (100, 50, 480, 224));

        // Dragging left edge below MINI_MIN_W clamps and anchors right edge.
        let rect = RECT { left: 350, top: 50, right: 400, bottom: 224 };
        let (nw, ns, out) = compute_mini_sizing(WMSZ_LEFT, rect, cur_w, cur_s, content_h, base_scale);
        assert!((nw - MINI_MIN_W).abs() < 0.01);
        assert!((ns - 1.0).abs() < 0.001);
        assert_eq!(out.right, 400);
        assert_eq!(out.right - out.left, MINI_MIN_W as i32);

        // Dragging right edge past MINI_MAX_W clamps.
        let rect = RECT { left: 100, top: 50, right: 1200, bottom: 224 };
        let (nw, _, out) = compute_mini_sizing(WMSZ_RIGHT, rect, cur_w, cur_s, content_h, base_scale);
        assert!((nw - MINI_MAX_W).abs() < 0.01);
        assert_eq!(out.right - out.left, MINI_MAX_W as i32);
    }

    #[test]
    fn compute_mini_sizing_vertical_and_corner_scale_proportionally_and_anchor_opposite() {
        let content_h = 174.0;
        let base_scale = 1.0;
        let cur_w = 260.0;
        let cur_s = 1.0;

        // Bottom edge drag to 1.5x height scales both width and height by 1.5x, anchoring top-left.
        let rect = RECT { left: 100, top: 50, right: 360, bottom: 50 + 261 };
        let (nw, ns, out) = compute_mini_sizing(WMSZ_BOTTOM, rect, cur_w, cur_s, content_h, base_scale);
        assert!((nw - cur_w).abs() < 0.01);
        assert!((ns - 1.5).abs() < 0.01);
        assert_eq!((out.left, out.top, out.right - out.left, out.bottom - out.top), (100, 50, 390, 261));

        // Top-left corner drag anchors bottom-right and clamps to MINI_MIN_SCALE.
        let rect = RECT { left: 300, top: 200, right: 360, bottom: 224 };
        let (nw, ns, out) = compute_mini_sizing(WMSZ_TOPLEFT, rect, cur_w, cur_s, content_h, base_scale);
        assert!((nw - cur_w).abs() < 0.01);
        assert!((ns - MINI_MIN_SCALE).abs() < 0.001);
        assert_eq!((out.right, out.bottom), (360, 224));

        // Bottom-right corner drag past MINI_MAX_SCALE clamps cleanly and anchors top-left.
        let rect = RECT { left: 10, top: 20, right: 900, bottom: 900 };
        let (_, ns, out) = compute_mini_sizing(WMSZ_BOTTOMRIGHT, rect, cur_w, cur_s, content_h, base_scale);
        assert!((ns - MINI_MAX_SCALE).abs() < 0.001);
        assert_eq!((out.left, out.top), (10, 20));
        assert_eq!((out.right - out.left, out.bottom - out.top), mini_pixel_size(cur_w, content_h, MINI_MAX_SCALE));
    }

    #[test]
    fn border_hit_detects_all_eight_edges_and_corners() {
        let (w, h, b) = (260, 174, 6);
        assert_eq!(border_hit(0, 0, w, h, b), Some(HTTOPLEFT));
        assert_eq!(border_hit(w - 1, 0, w, h, b), Some(HTTOPRIGHT));
        assert_eq!(border_hit(0, h - 1, w, h, b), Some(HTBOTTOMLEFT));
        assert_eq!(border_hit(w - 1, h - 1, w, h, b), Some(HTBOTTOMRIGHT));
        assert_eq!(border_hit(2, 80, w, h, b), Some(HTLEFT));
        assert_eq!(border_hit(w - 2, 80, w, h, b), Some(HTRIGHT));
        assert_eq!(border_hit(120, 2, w, h, b), Some(HTTOP));
        assert_eq!(border_hit(120, h - 2, w, h, b), Some(HTBOTTOM));
        assert_eq!(border_hit(120, 80, w, h, b), None);
    }

    #[test]
    fn real_mini_window_is_borderless_noactivate_and_destroys_cleanly() {
        let class_wide: Vec<u16> = MINI_CLASS.encode_utf16().chain(Some(0)).collect();
        // SAFETY: creates a hidden test window with our real mini_wndproc and destroys it before returning.
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            REGISTER_CLASS.call_once(|| {
                let _ = RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(mini_wndproc),
                    hInstance: instance,
                    lpszClassName: PCWSTR(class_wide.as_ptr()),
                    ..Default::default()
                });
            });
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(BASE_EX),
                PCWSTR(class_wide.as_ptr()),
                w!(""),
                MINI_STYLE,
                40,
                40,
                260,
                174,
                None,
                None,
                Some(instance),
                None,
            )
            .unwrap();
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 40, 40, 260, 174, SWP_NOACTIVATE | SWP_FRAMECHANGED);
            let mut wr = RECT::default();
            let mut cr = RECT::default();
            GetWindowRect(hwnd, &mut wr).unwrap();
            GetClientRect(hwnd, &mut cr).unwrap();
            assert_eq!((wr.right - wr.left, wr.bottom - wr.top), (cr.right, cr.bottom), "WM_NCCALCSIZE must make client fill entire window");
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            assert_eq!(ex & (WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0), WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0);
            assert_eq!(mini_wndproc(hwnd, WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0)).0, MA_NOACTIVATE as isize);
            let _ = DestroyWindow(hwnd);
            assert!(!IsWindow(Some(hwnd)).as_bool());
        }
    }
}
