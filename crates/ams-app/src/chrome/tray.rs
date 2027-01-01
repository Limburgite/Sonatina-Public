//! Windows notification area. The icon is installed before hiding the
//! window, and removed on restoration or shutdown. All Win32 calls run on
//! the GUI thread. The window procedure never borrows the application.
use crate::lang::tr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::OnceLock;

type Hwnd = isize;
const CALLBACK: u32 = 0x8000 + 0x5a2;
const REOPEN: u32 = 0x8000 + 0x5a3;
const ID: u32 = 7;
const NIM_ADD: u32 = 0;
const NIM_DELETE: u32 = 2;
const WM_CLOSE: u32 = 0x10;
const WM_DESTROY: u32 = 2;
const NIF_INFO: u32 = 0x10;
static HIDDEN: AtomicBool = AtomicBool::new(false);
static QUIT: AtomicBool = AtomicBool::new(false);
static ANNOUNCED: AtomicBool = AtomicBool::new(false);
static TASKBAR: AtomicU32 = AtomicU32::new(0);
static PROPERTY: OnceLock<Vec<u16>> = OnceLock::new();

// NOTIFYICONDATAW, 64-bit Windows. Use the original callback format
// (wParam = icon ID, lParam = mouse message).
#[repr(C)]
struct Icon {
    size: u32, hwnd: Hwnd, id: u32, flags: u32, callback: u32, icon: isize,
    tip: [u16;128], state: u32, state_mask: u32, info: [u16;256],
    timeout: u32, info_title: [u16;64], info_flags: u32,
    guid: [u8;16], balloon_icon: isize,
}
const _: () = assert!(std::mem::size_of::<Icon>() == 976);

#[link(name = "shell32", kind = "raw-dylib")]
extern "system" {
    fn Shell_NotifyIconW(action: u32, data: *const Icon) -> i32;
}
#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    fn SendMessageW(h: Hwnd, msg: u32, w: usize, l: isize) -> isize;
    fn PostMessageW(h: Hwnd, msg: u32, w: usize, l: isize) -> i32;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
    fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
    fn IsIconic(h: Hwnd) -> i32;
    fn IsWindowVisible(h: Hwnd) -> i32;
    fn SetForegroundWindow(h: Hwnd) -> i32;
    fn LoadIconW(instance: isize, name: *const u16) -> isize;
    fn CreatePopupMenu() -> isize;
    fn AppendMenuW(menu: isize, flags: u32, id: usize, label: *const u16) -> i32;
    fn DestroyMenu(menu: isize) -> i32;
    fn EnumWindows(f: unsafe extern "system" fn(Hwnd,isize) -> i32, param: isize) -> i32;
    fn SetPropW(h: Hwnd, name: *const u16, value: isize) -> i32;
    fn GetPropW(h: Hwnd, name: *const u16) -> isize;
    fn RemovePropW(h: Hwnd, name: *const u16) -> isize;
}

fn wide(text: &str) -> Vec<u16> { text.encode_utf16().chain([0]).collect() }

fn property() -> &'static [u16] {
    PROPERTY.get_or_init(|| {
        use std::hash::{Hash, Hasher};
        let mut key = std::collections::hash_map::DefaultHasher::new();
        std::env::current_exe().unwrap_or_default().to_string_lossy().to_lowercase().hash(&mut key);
        std::env::var_os("AMS_LIBRARY").hash(&mut key);
        wide(&format!("Sonatina.Window.{:016x}", key.finish()))
    })
}

/// A plain relaunch restores a window of this installation. Never
/// swallow a file argument or a helper, screenshot or update command.
pub fn reopen() -> bool {
    unsafe extern "system" fn each(h: Hwnd, l: isize) -> i32 {
        if GetPropW(h, property().as_ptr()) != 0 && PostMessageW(h, REOPEN, 0, 0) != 0 {
            *(l as *mut bool) = true;
            return 0;
        }
        1
    }
    let mut found = false;
    unsafe { EnumWindows(each, &mut found as *mut bool as isize); }
    found
}

fn hwnd() -> Hwnd { super::imp::hwnd() }
pub fn hidden() -> bool { HIDDEN.load(Relaxed) }
pub fn take_quit() -> bool { QUIT.swap(false, Relaxed) }

pub fn install() {
    let h = hwnd();
    if h == 0 { return; }
    unsafe {
        SetPropW(h, property().as_ptr(), 1);
        TASKBAR.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), Relaxed);
    }
}

fn data(h: Hwnd) -> Icon {
    // All fields are integers or arrays of integers.
    let mut icon: Icon = unsafe { std::mem::zeroed() };
    icon.size = std::mem::size_of::<Icon>() as u32;
    icon.hwnd = h;
    icon.id = ID;
    icon
}

fn put(out: &mut [u16], text: &str) {
    for (dst, src) in out.iter_mut().zip(text.encode_utf16()) { *dst = src; }
    if let Some(last) = out.last_mut() { *last = 0; }
}

fn probe() -> bool {
    cfg!(debug_assertions) && std::env::args_os().any(|arg| arg == "tray-check")
}

fn add(h: Hwnd) -> bool {
    let mut icon = data(h);
    icon.callback = CALLBACK;
    icon.flags = 1 | 2 | 4; // NIF_MESSAGE | NIF_ICON | NIF_TIP
    put(&mut icon.tip, "Sonatina");
    if !ANNOUNCED.load(Relaxed) && !probe() {
        icon.flags |= NIF_INFO;
        put(&mut icon.info_title, "Sonatina");
        put(&mut icon.info, tr("Sonatina 正在后台运行。单击通知区域图标可恢复窗口。"));
        icon.info_flags = 1 | 0x10; // information, no sound
    }
    unsafe {
        // WM_GETICON returns a borrowed icon. Never destroy it.
        icon.icon = SendMessageW(h, 0x7f, 0, 0);
        if icon.icon == 0 { icon.icon = SendMessageW(h, 0x7f, 1, 0); }
        if icon.icon == 0 { icon.icon = LoadIconW(0, 32512 as *const u16); }
        if Shell_NotifyIconW(NIM_ADD, &icon) == 0 { return false; }
    }
    ANNOUNCED.store(true, Relaxed);
    true
}

fn remove(h: Hwnd) {
    if HIDDEN.swap(false, Relaxed) {
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data(h)); }
    }
}

pub fn hide() -> bool {
    if hidden() { return true; }
    let h = hwnd();
    if h == 0 || TASKBAR.load(Relaxed) == 0 || !add(h) { return false; }
    HIDDEN.store(true, Relaxed);
    unsafe {
        ShowWindow(h, 0);
        if IsWindowVisible(h) != 0 {
            remove(h);
            return false;
        }
    }
    true
}

pub fn restore() {
    let h = hwnd();
    if h == 0 { return; }
    remove(h);
    unsafe {
        if probe() { ShowWindow(h, 4); return; }
        ShowWindow(h, if IsIconic(h) != 0 { 9 } else { 5 });
        SetForegroundWindow(h);
    }
}

fn menu(h: Hwnd) {
    unsafe {
        let handle = CreatePopupMenu();
        if handle == 0 { restore(); return; }
        AppendMenuW(handle, 0, 1, wide(tr("打开 Sonatina")).as_ptr());
        AppendMenuW(handle, 0, 2, wide(tr("退出程序")).as_ptr());
        SetForegroundWindow(h);
        let id = super::imp::popup_at_cursor(h, handle);
        DestroyMenu(handle);
        PostMessageW(h, 0, 0, 0);
        if id == 1 { restore(); }
        if id == 2 { quit(h); }
    }
}

fn quit(h: Hwnd) {
    // An invisible window might not receive another redraw. Restore
    // first so recording errors and any unsaved-work warning are visible.
    restore();
    QUIT.store(true, Relaxed);
    unsafe { PostMessageW(h, WM_CLOSE, 0, 0); }
}

pub(super) fn handle(h: Hwnd, msg: u32, w: usize, l: isize) -> bool {
    if msg == WM_DESTROY {
        remove(h);
        if let Some(name) = PROPERTY.get() { unsafe { RemovePropW(h, name.as_ptr()); } }
        return false;
    }
    if msg == REOPEN {
        restore();
        return true;
    }
    if msg != 0 && msg == TASKBAR.load(Relaxed) && hidden() {
        // Explorer restarted. Never leave the user with an unreachable app.
        if !add(h) { restore(); }
        return true;
    }
    if msg != CALLBACK || w != ID as usize || !hidden() { return false; }
    match l {
        0x202 | 0x203 | 0x400 | 0x401 | 0x405 => restore(), // click, keyboard or balloon
        0x205 | 0x7b => menu(h),
        _ => return false,
    }
    true
}
