//! The window's title bar, drawn by the app so the page runs to the top edge
//! of the window, as Windows' own apps and most current desktop apps do.
//!
//! What stays native: the window frame is still a normal Windows frame, so
//! the shadow, the rounded corners, resizing from every edge, Aero Snap when
//! dragging, Win+arrow keys and Alt+Space keep working. Only the caption
//! strip is taken away (`WM_NCCALCSIZE`). The maximize button answers
//! `HTMAXBUTTON` to Windows' hit test, which is what makes Windows 11 show
//! its snap layouts when the pointer rests on it.
//!
//! What the app draws: minimize / maximize / close in the top-right corner,
//! 46 × 48 points (the size of a tall WinUI title bar), red behind close on
//! hover, dimmed while the window is inactive. Empty parts of each page's top
//! row move the window; double-click maximizes; right-click opens the system
//! menu.
//!
//! On other systems, or if the window cannot be found, the native title bar
//! stays and [`reserved_width`] is 0.

use eframe::egui::{self, pos2, vec2, Color32, Rect, Sense, Stroke, Ui};

#[cfg(all(windows, target_pointer_width = "64"))]
pub(crate) mod tray;
#[cfg(not(all(windows, target_pointer_width = "64")))]
pub(crate) mod tray {
    pub fn hidden() -> bool { false }
    pub fn take_quit() -> bool { false }
    pub fn reopen() -> bool { false }
    pub fn install() {}
    pub fn hide() -> bool { false }
    pub fn restore() {}
}

/// Height of the title row every page lays its top controls on.
pub const TITLE_HEIGHT: f32 = 48.0;
/// Vertical centre of that row.
pub const TITLE_CENTER: f32 = TITLE_HEIGHT / 2.0;
const BUTTON_WIDTH: f32 = 46.0;

/// Width the window buttons take in the top-right corner.
pub fn reserved_width() -> f32 {
    if active() {
        BUTTON_WIDTH * 3.0
    } else {
        0.0
    }
}

pub fn active() -> bool {
    imp::active()
}

/// Take over the title bar. Call once, while the window is still hidden.
pub fn install(ctx: &egui::Context) {
    imp::install(ctx);
}

/// An empty stretch of a title row: drag to move the window, double-click to
/// maximize or restore, right-click for the system menu. Call before the
/// row's own widgets so they stay on top.
pub fn title_area(ui: &Ui, rect: Rect) {
    if active() {
        title_row(ui, rect);
    }
}

fn title_row(ui: &Ui, rect: Rect) {
    let response = ui.interact(rect, ui.id().with(("title-area", rect.min.x as i32, rect.min.y as i32)), Sense::click_and_drag());
    let ctx = ui.ctx();
    if response.double_clicked() {
        let maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    } else if response.drag_started_by(egui::PointerButton::Primary) {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    } else if response.secondary_clicked() {
        imp::system_menu();
    }
}

/// Minimize, maximize / restore and close, in the window's top-right corner.
/// Draw last, over everything else on the page.
pub fn window_buttons(ui: &Ui, full: Rect) {
    if !active() {
        return;
    }
    let ctx = ui.ctx();
    let (focused, maximized, ppp) = ctx.input(|i| (i.viewport().focused.unwrap_or(true), i.viewport().maximized.unwrap_or(false), i.pixels_per_point));
    let painter = ui.painter().clone();
    let glyph = if focused { Color32::WHITE } else { Color32::from_white_alpha(92) };
    let stroke = Stroke::new(1.0_f32, glyph);
    let top = full.top();
    let close = Rect::from_min_size(pos2(full.right() - BUTTON_WIDTH, top), vec2(BUTTON_WIDTH, TITLE_HEIGHT));
    let max = close.translate(vec2(-BUTTON_WIDTH, 0.0));
    let min = max.translate(vec2(-BUTTON_WIDTH, 0.0));

    // Hover colours of Windows 11's own caption buttons on a dark title bar.
    let wash = |hovered: bool, pressed: bool| match (hovered, pressed) {
        (_, true) => Color32::from_white_alpha(11),
        (true, false) => Color32::from_white_alpha(15),
        _ => Color32::TRANSPARENT,
    };

    let r = ui.interact(min, ui.id().with("chrome-min"), Sense::click());
    painter.rect_filled(min, 0.0, wash(r.hovered(), r.is_pointer_button_down_on()));
    let c = min.center();
    painter.line_segment([pos2(c.x - 5.0, c.y), pos2(c.x + 5.0, c.y)], stroke);
    if r.clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }

    // The maximize button is not a client-area widget: Windows routes the
    // pointer there as non-client input (for snap layouts), so its hover and
    // click arrive through the window procedure.
    imp::set_max_button(Rect::from_min_max((max.min.to_vec2() * ppp).to_pos2(), (max.max.to_vec2() * ppp).to_pos2()));
    let (hovered, pressed) = imp::max_button_state();
    painter.rect_filled(max, 0.0, wash(hovered, pressed));
    let c = max.center();
    if maximized {
        // Restore: a square with another behind it, up and to the right.
        let front = Rect::from_center_size(c + vec2(-1.0, 1.0), vec2(8.0, 8.0));
        painter.rect_stroke(front, 1.5, stroke, egui::StrokeKind::Middle);
        let (l, t, r2, b) = (front.left() + 2.0, front.top() - 2.0, front.right() + 2.0, front.bottom() - 2.0);
        painter.line_segment([pos2(l, front.top()), pos2(l, t)], stroke);
        painter.line_segment([pos2(l, t), pos2(r2, t)], stroke);
        painter.line_segment([pos2(r2, t), pos2(r2, b)], stroke);
        painter.line_segment([pos2(r2, b), pos2(front.right(), b)], stroke);
    } else {
        painter.rect_stroke(Rect::from_center_size(c, vec2(10.0, 10.0)), 1.5, stroke, egui::StrokeKind::Middle);
    }

    let r = ui.interact(close, ui.id().with("chrome-close"), Sense::click());
    let red = Color32::from_rgb(0xC4, 0x2B, 0x1C);
    let fill = if r.is_pointer_button_down_on() { Color32::from_rgb(0xB2, 0x2A, 0x1D) } else if r.hovered() { red } else { Color32::TRANSPARENT };
    painter.rect_filled(close, 0.0, fill);
    let c = close.center();
    let x_stroke = Stroke::new(stroke.width, if r.hovered() { Color32::WHITE } else { glyph });
    painter.line_segment([pos2(c.x - 5.0, c.y - 5.0), pos2(c.x + 5.0, c.y + 5.0)], x_stroke);
    painter.line_segment([pos2(c.x + 5.0, c.y - 5.0), pos2(c.x - 5.0, c.y + 5.0)], x_stroke);
    if r.clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

#[cfg(all(windows, target_pointer_width = "64"))]
mod imp {
    use eframe::egui;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering::Relaxed};
    use std::sync::OnceLock;

    type Hwnd = isize;
    type Lresult = isize;

    #[repr(C)]
    struct RectI {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct NcCalcSizeParams {
        rgrc: [RectI; 3],
        lppos: *mut c_void,
    }
    #[repr(C)]
    struct TrackMouseEvent {
        cb_size: u32,
        flags: u32,
        hwnd: Hwnd,
        hover_time: u32,
    }

    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn EnumThreadWindows(thread: u32, f: unsafe extern "system" fn(Hwnd, isize) -> i32, l: isize) -> i32;
        fn GetWindowTextW(h: Hwnd, s: *mut u16, n: i32) -> i32;
        fn GetWindowLongPtrW(h: Hwnd, index: i32) -> isize;
        fn SetWindowLongPtrW(h: Hwnd, index: i32, value: isize) -> isize;
        fn CallWindowProcW(prev: isize, h: Hwnd, msg: u32, w: usize, l: isize) -> Lresult;
        fn GetDpiForWindow(h: Hwnd) -> u32;
        fn GetSystemMetricsForDpi(index: i32, dpi: u32) -> i32;
        fn IsZoomed(h: Hwnd) -> i32;
        fn ScreenToClient(h: Hwnd, p: *mut Point) -> i32;
        fn GetClientRect(h: Hwnd, r: *mut RectI) -> i32;
        fn GetWindowRect(h: Hwnd, r: *mut RectI) -> i32;
        fn SetWindowPos(h: Hwnd, after: Hwnd, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
        fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
        fn TrackMouseEvent(e: *mut TrackMouseEvent) -> i32;
        fn GetSystemMenu(h: Hwnd, revert: i32) -> isize;
        fn EnableMenuItem(menu: isize, id: u32, enable: u32) -> i32;
        fn SetMenuDefaultItem(menu: isize, item: u32, by_position: u32) -> i32;
        fn TrackPopupMenu(menu: isize, flags: u32, x: i32, y: i32, reserved: i32, h: Hwnd, r: *const RectI) -> i32;
        fn PostMessageW(h: Hwnd, msg: u32, w: usize, l: isize) -> i32;
        fn GetCursorPos(p: *mut Point) -> i32;
    }
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    #[link(name = "dwmapi", kind = "raw-dylib")]
    extern "system" {
        fn DwmSetWindowAttribute(h: Hwnd, attr: u32, value: *const c_void, size: u32) -> i32;
    }

    const GWLP_WNDPROC: i32 = -4;
    const GWL_STYLE: i32 = -16;
    const WS_CAPTION: isize = 0x00C0_0000;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_NCCALCSIZE: u32 = 0x0083;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_NCMOUSEMOVE: u32 = 0x00A0;
    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    const WM_NCLBUTTONUP: u32 = 0x00A2;
    const WM_NCLBUTTONDBLCLK: u32 = 0x00A3;
    const WM_NCMOUSELEAVE: u32 = 0x02A2;
    const WM_SYSCOMMAND: u32 = 0x0112;
    const WM_APP_SYSMENU: u32 = 0x8000 + 0x5A1;
    const HTCLIENT: isize = 1;
    const HTMAXBUTTON: isize = 9;
    const HTTOP: isize = 12;
    const HTTOPLEFT: isize = 13;
    const HTTOPRIGHT: isize = 14;
    const SM_CYFRAME: i32 = 33;
    const SM_CXPADDEDBORDER: i32 = 92;
    const SWP_FLAGS: u32 = 0x0001 | 0x0002 | 0x0004 | 0x0010 | 0x0020; // no size, move, z-order, activate; frame changed
    const SWP_RESIZE: u32 = 0x0002 | 0x0004 | 0x0010; // no move, z-order, activate
    const SW_MAXIMIZE: i32 = 3;
    const SW_RESTORE: i32 = 9;
    const TME_LEAVE: u32 = 0x2;
    const TME_NONCLIENT: u32 = 0x10;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const SC_SIZE: u32 = 0xF000;
    const SC_MOVE: u32 = 0xF010;
    const SC_MAXIMIZE: u32 = 0xF030;
    const SC_CLOSE: u32 = 0xF060;
    const SC_RESTORE: u32 = 0xF120;
    const MF_GRAYED: u32 = 0x1;
    const TPM_RIGHTBUTTON: u32 = 0x2;
    const TPM_RETURNCMD: u32 = 0x100;

    static HWND: AtomicIsize = AtomicIsize::new(0);
    static PREV: AtomicIsize = AtomicIsize::new(0);
    static CTX: OnceLock<egui::Context> = OnceLock::new();
    // The maximize button in client pixels, published by each frame.
    static MAX: [AtomicI32; 4] = [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];
    static MAX_HOVER: AtomicBool = AtomicBool::new(false);
    static MAX_DOWN: AtomicBool = AtomicBool::new(false);

    pub(super) fn popup_at_cursor(h: Hwnd, menu: isize) -> i32 {
        unsafe {
            let mut p = Point { x: 0, y: 0 };
            GetCursorPos(&mut p);
            TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, h, std::ptr::null())
        }
    }

    pub(super) fn hwnd() -> Hwnd { HWND.load(Relaxed) }

    pub fn active() -> bool {
        hwnd() != 0
    }

    pub fn install(ctx: &egui::Context) {
        let _ = CTX.set(ctx.clone());
        let hwnd = unsafe { find_window() };
        if hwnd == 0 {
            return;
        }
        unsafe {
            let proc_: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> Lresult = window_proc;
            let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc_ as *const () as isize);
            if prev == 0 {
                return;
            }
            PREV.store(prev, Relaxed);
            HWND.store(hwnd, Relaxed);
            // A dark frame, so the 1-pixel border and the shadow suit the page.
            let dark: i32 = 1;
            DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const i32 as *const c_void, 4);
            // Have Windows ask for the frame again, now without a caption.
            SetWindowPos(hwnd, 0, 0, 0, 0, 0, SWP_FLAGS);
            // The client area grew by the caption, but with the window's
            // own size unchanged no WM_SIZE follows, and the drawing surface
            // would keep its old height. Change the size and put it back.
            let mut r = RectI { left: 0, top: 0, right: 0, bottom: 0 };
            if GetWindowRect(hwnd, &mut r) != 0 {
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                SetWindowPos(hwnd, 0, 0, 0, w, h + 1, SWP_RESIZE);
                SetWindowPos(hwnd, 0, 0, 0, w, h, SWP_RESIZE);
            }
        }
    }

    /// This thread's window titled "Sonatina" that has a caption: the app's
    /// window, even while still hidden.
    unsafe fn find_window() -> Hwnd {
        unsafe extern "system" fn each(h: Hwnd, found: isize) -> i32 {
            let mut buf = [0u16; 32];
            let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            let titled = String::from_utf16_lossy(&buf[..n.max(0) as usize]) == "Sonatina";
            if titled && GetWindowLongPtrW(h, GWL_STYLE) & WS_CAPTION == WS_CAPTION {
                *(found as *mut Hwnd) = h;
                return 0;
            }
            1
        }
        let mut found: Hwnd = 0;
        EnumThreadWindows(GetCurrentThreadId(), each, &mut found as *mut Hwnd as isize);
        found
    }

    pub fn set_max_button(r: egui::Rect) {
        for (slot, v) in MAX.iter().zip([r.left(), r.top(), r.right(), r.bottom()]) {
            slot.store(v.round() as i32, Relaxed);
        }
    }

    pub fn max_button_state() -> (bool, bool) {
        (MAX_HOVER.load(Relaxed), MAX_DOWN.load(Relaxed) && MAX_HOVER.load(Relaxed))
    }

    pub fn system_menu() {
        let hwnd = HWND.load(Relaxed);
        if hwnd != 0 {
            // Shown from the window procedure, outside the frame being drawn.
            unsafe { PostMessageW(hwnd, WM_APP_SYSMENU, 0, 0) };
        }
    }

    fn repaint() {
        if let Some(ctx) = CTX.get() {
            ctx.request_repaint();
        }
    }

    /// The resize border Windows would put at the top, in pixels.
    unsafe fn frame(h: Hwnd) -> i32 {
        let dpi = GetDpiForWindow(h);
        GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }

    unsafe extern "system" fn window_proc(h: Hwnd, msg: u32, w: usize, l: isize) -> Lresult {
        let prev = PREV.load(Relaxed);
        if super::tray::handle(h, msg, w, l) {
            repaint();
            return 0;
        }
        match msg {
            WM_NCCALCSIZE if w != 0 => {
                let params = &mut *(l as *mut NcCalcSizeParams);
                let top = params.rgrc[0].top;
                let result = CallWindowProcW(prev, h, msg, w, l);
                if result != 0 {
                    return result;
                }
                // Keep the side and bottom borders Windows worked out; give
                // the caption's height back to the page. A maximized window
                // hangs over the screen edge by its frame: keep that part out.
                params.rgrc[0].top = top + if IsZoomed(h) != 0 { frame(h) } else { 0 };
                0
            }
            WM_NCHITTEST => {
                let hit = CallWindowProcW(prev, h, msg, w, l);
                if hit != HTCLIENT {
                    return hit;
                }
                let mut p = Point { x: (l & 0xFFFF) as i16 as i32, y: ((l >> 16) & 0xFFFF) as i16 as i32 };
                ScreenToClient(h, &mut p);
                if IsZoomed(h) == 0 {
                    let edge = frame(h);
                    if p.y < edge {
                        let mut client = RectI { left: 0, top: 0, right: 0, bottom: 0 };
                        GetClientRect(h, &mut client);
                        return if p.x < edge * 2 {
                            HTTOPLEFT
                        } else if p.x >= client.right - edge * 2 {
                            HTTOPRIGHT
                        } else {
                            HTTOP
                        };
                    }
                }
                let m = [0, 1, 2, 3].map(|i| MAX[i].load(Relaxed));
                if m[2] > m[0] && p.x >= m[0] && p.x < m[2] && p.y >= m[1] && p.y < m[3] {
                    return HTMAXBUTTON;
                }
                HTCLIENT
            }
            WM_NCMOUSEMOVE => {
                let over = w as isize == HTMAXBUTTON;
                if over != MAX_HOVER.swap(over, Relaxed) {
                    if over {
                        let mut track = TrackMouseEvent { cb_size: std::mem::size_of::<TrackMouseEvent>() as u32, flags: TME_LEAVE | TME_NONCLIENT, hwnd: h, hover_time: 0 };
                        TrackMouseEvent(&mut track);
                    }
                    repaint();
                }
                if over {
                    return 0;
                }
                CallWindowProcW(prev, h, msg, w, l)
            }
            WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
                if MAX_HOVER.swap(false, Relaxed) {
                    MAX_DOWN.store(false, Relaxed);
                    repaint();
                }
                CallWindowProcW(prev, h, msg, w, l)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if w as isize == HTMAXBUTTON => {
                MAX_DOWN.store(true, Relaxed);
                repaint();
                0
            }
            WM_NCLBUTTONUP if w as isize == HTMAXBUTTON => {
                if MAX_DOWN.swap(false, Relaxed) {
                    ShowWindow(h, if IsZoomed(h) != 0 { SW_RESTORE } else { SW_MAXIMIZE });
                }
                repaint();
                0
            }
            WM_APP_SYSMENU => {
                let menu = GetSystemMenu(h, 0);
                if menu != 0 {
                    let zoomed = IsZoomed(h) != 0;
                    let state = |on: bool| if on { 0 } else { MF_GRAYED };
                    EnableMenuItem(menu, SC_RESTORE, state(zoomed));
                    EnableMenuItem(menu, SC_MOVE, state(!zoomed));
                    EnableMenuItem(menu, SC_SIZE, state(!zoomed));
                    EnableMenuItem(menu, SC_MAXIMIZE, state(!zoomed));
                    SetMenuDefaultItem(menu, SC_CLOSE, 0);
                    let command = popup_at_cursor(h, menu);
                    if command != 0 {
                        PostMessageW(h, WM_SYSCOMMAND, command as usize, 0);
                    }
                }
                0
            }
            _ => CallWindowProcW(prev, h, msg, w, l),
        }
    }
}

#[cfg(not(all(windows, target_pointer_width = "64")))]
mod imp {
    use eframe::egui;
    pub fn active() -> bool {
        false
    }
    pub fn install(_: &egui::Context) {}
    pub fn set_max_button(_: egui::Rect) {}
    pub fn max_button_state() -> (bool, bool) {
        (false, false)
    }
    pub fn system_menu() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput, ViewportCommand, ViewportId};

    /// A page's title row with a tab on it, driven by pointer events.
    struct Page {
        ctx: egui::Context,
        time: f64,
        tab_clicks: usize,
    }

    impl Page {
        fn new() -> Self {
            Page { ctx: egui::Context::default(), time: 0.0, tab_clicks: 0 }
        }

        /// One frame with these events; the window commands it gave.
        fn frame(&mut self, events: Vec<Event>) -> Vec<ViewportCommand> {
            self.time += 0.05;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))), time: Some(self.time), events, ..Default::default() };
            let mut clicked = 0;
            let output = self.ctx.run(input, |ctx| {
                egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| {
                    let full = ui.max_rect();
                    title_row(ui, Rect::from_min_max(full.min, pos2(full.right(), full.top() + TITLE_HEIGHT)));
                    if ui.put(Rect::from_center_size(pos2(200.0, TITLE_CENTER), vec2(60.0, 30.0)), egui::Button::new("tab")).clicked() {
                        clicked += 1;
                    }
                });
            });
            self.tab_clicks += clicked;
            output.viewport_output.get(&ViewportId::ROOT).map(|v| v.commands.clone()).unwrap_or_default()
        }

        fn press(&mut self, x: f32, y: f32, pressed: bool) -> Vec<ViewportCommand> {
            let pos = pos2(x, y);
            self.frame(vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }])
        }

        fn click(&mut self, x: f32, y: f32) -> Vec<ViewportCommand> {
            let mut commands = self.press(x, y, true);
            commands.extend(self.press(x, y, false));
            commands
        }
    }

    #[test]
    fn controls_on_the_title_row_still_take_clicks() {
        let mut page = Page::new();
        page.frame(vec![]);
        page.frame(vec![Event::PointerMoved(pos2(200.0, TITLE_CENTER))]);
        let commands = page.click(200.0, TITLE_CENTER);
        assert_eq!(page.tab_clicks, 1, "the tab took the click");
        assert!(commands.is_empty(), "and the window was left alone: {commands:?}");
    }

    #[test]
    fn the_empty_title_row_moves_and_maximizes_the_window() {
        let mut page = Page::new();
        page.frame(vec![]);
        // Pressed on an empty stretch and moved: the window is dragged.
        page.press(500.0, TITLE_CENTER, true);
        let mut commands = page.frame(vec![Event::PointerMoved(pos2(520.0, TITLE_CENTER + 6.0))]);
        commands.extend(page.frame(vec![Event::PointerMoved(pos2(540.0, TITLE_CENTER + 8.0))]));
        assert!(commands.contains(&ViewportCommand::StartDrag), "{commands:?}");
        page.press(540.0, TITLE_CENTER + 8.0, false);
        page.frame(vec![]);
        // Double-clicked: maximized.
        page.time += 1.0;
        let mut commands = page.click(500.0, TITLE_CENTER);
        commands.extend(page.click(500.0, TITLE_CENTER));
        assert!(commands.contains(&ViewportCommand::Maximized(true)), "{commands:?}");
        assert_eq!(page.tab_clicks, 0);
        // Below the row nothing moves the window.
        page.time += 1.0;
        page.press(500.0, 300.0, true);
        let commands = page.frame(vec![Event::PointerMoved(pos2(540.0, 320.0))]);
        assert!(!commands.contains(&ViewportCommand::StartDrag));
    }
}
