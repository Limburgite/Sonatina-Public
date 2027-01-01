//! Creating ONNX Runtime's environment without its search for display
//! adapter names.
//!
//! Since 1.2x it asks SetupAPI for the description and the maker of every
//! display adapter, and Windows looks each of them up in the driver's INF
//! file. With an NVIDIA driver that took 20 s on the development computer,
//! in every process, while a song waited to be separated. Nothing here uses
//! the names: the CPU needs no adapter, and DirectML finds its own through
//! DXGI. So for the moment in which the environment is created, the runtime
//! is told that there is no display adapter to describe, an answer it
//! handles (it goes on with the next kind of device).
//!
//! Only the entry of `onnxruntime.dll`'s own import table is changed, and it
//! is put back at once. A build without that entry just takes longer. Every
//! other question goes on to the address that stood in the entry, so this
//! program needs nothing of SetupAPI itself.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[repr(C)]
#[derive(PartialEq)]
struct Guid(u32, u16, u16, [u8; 8]);

/// The device class of display adapters.
const DISPLAY: Guid = Guid(0x4d36_e968, 0xe325, 0x11ce, [0xbf, 0xc1, 0x08, 0x00, 0x2b, 0xe1, 0x03, 0x18]);
const NOTHING: isize = -1; // INVALID_HANDLE_VALUE
const ERROR_NO_MORE_ITEMS: u32 = 259;
const PAGE_READWRITE: u32 = 4;

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn VirtualProtect(at: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32;
    fn SetLastError(code: u32);
}

/// SetupDiGetClassDevsA
type GetClassDevs = unsafe extern "system" fn(*const Guid, *const c_char, isize, u32) -> isize;

/// What stood in the import table before [`without_display`] did; never 0
/// once that stands there. It stays when the entry is put back: a thread may
/// still be on its way through.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// Whether an [`Unnamed`] holds the entry now.
static HELD: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn without_display(class: *const Guid, enumerator: *const c_char, parent: isize, flags: u32) -> isize {
    // SAFETY: the caller passes what the function it asked for expects, and
    // `ORIGINAL` is the address of that function (see `Unnamed::during`).
    unsafe {
        if class.as_ref() == Some(&DISPLAY) {
            SetLastError(ERROR_NO_MORE_ITEMS);
            return NOTHING;
        }
        std::mem::transmute::<usize, GetClassDevs>(ORIGINAL.load(Ordering::Acquire))(class, enumerator, parent, flags)
    }
}

/// Where a loaded library keeps the address of a function it imports by
/// name.
///
/// # Safety
/// `module` is the handle of a loaded library, which stays loaded.
unsafe fn import_slot(module: isize, library: &CStr, function: &CStr) -> Option<*mut usize> {
    let base = module as *const u8;
    // SAFETY: the headers and tables of a loaded library, laid out as in
    // the PE format; the 64-bit one only.
    unsafe {
        let word = |at: usize| base.add(at).cast::<u32>().read_unaligned() as usize;
        let text = |at: usize| CStr::from_ptr(base.add(at).cast());
        let nt = word(0x3c);
        const PE: usize = 0x4550;
        const PE32_PLUS: u16 = 0x20b;
        if base.cast::<u16>().read_unaligned() != 0x5a4d || word(nt) != PE || base.add(nt + 24).cast::<u16>().read_unaligned() != PE32_PLUS {
            return None;
        }
        // The second data directory: one 20-byte entry per imported library.
        let mut entry = word(nt + 24 + 112 + 8);
        if entry == 0 {
            return None;
        }
        while word(entry + 12) != 0 {
            let (names, addresses) = (word(entry), word(entry + 16));
            if names != 0 && text(word(entry + 12)).to_bytes().eq_ignore_ascii_case(library.to_bytes()) {
                for i in 0.. {
                    let name = base.add(names + 8 * i).cast::<u64>().read_unaligned();
                    if name == 0 {
                        break;
                    }
                    // The top bit marks an import by number.
                    if name >> 63 == 0 && text(name as usize + 2) == function {
                        return Some(base.add(addresses + 8 * i).cast::<usize>().cast_mut());
                    }
                }
            }
            entry += 20;
        }
        None
    }
}

fn write(slot: *mut usize, value: usize) -> bool {
    let mut before = 0;
    // SAFETY: `slot` lies in the import table of a library that is never
    // unloaded; nothing else in this process writes there.
    unsafe {
        if VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut before) == 0 {
            return false;
        }
        slot.write_volatile(value);
        VirtualProtect(slot.cast(), size_of::<usize>(), before, &mut before);
    }
    true
}

/// While this lives, `module` sees no display adapters in SetupAPI. Only one
/// at a time: a second one made meanwhile does nothing (it would take the
/// first one's detour for the original and put that back), and the detour
/// ends with the first.
pub struct Unnamed(Option<(*mut usize, usize)>);

impl Unnamed {
    /// `module`: the ONNX Runtime library, loaded for the life of the process.
    pub fn during(module: isize) -> Unnamed {
        // SAFETY: a loaded library that is never freed.
        let Some(slot) = (unsafe { import_slot(module, c"setupapi.dll", c"SetupDiGetClassDevsA") }) else { return Unnamed(None) };
        if HELD.swap(true, Ordering::AcqRel) {
            return Unnamed(None);
        }
        // SAFETY: as in `write`.
        let before = unsafe { slot.read_volatile() };
        ORIGINAL.store(before, Ordering::Release);
        if before == 0 || !write(slot, without_display as *const () as usize) {
            HELD.store(false, Ordering::Release);
            return Unnamed(None);
        }
        Unnamed(Some((slot, before)))
    }
}

impl Drop for Unnamed {
    fn drop(&mut self) {
        if let Some((slot, before)) = self.0 {
            write(slot, before);
            HELD.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROCESSOR: Guid = Guid(0x5012_7dc3, 0x0f36, 0x415e, [0xa6, 0xcc, 0x4c, 0xb3, 0xbe, 0x91, 0x0b, 0x65]);
    const PRESENT: u32 = 2;

    /// Needs `AMS_ONNXRUNTIME`, like every test of the real runtime.
    #[test]
    fn the_runtime_starts_at_once_and_its_imports_are_put_back() {
        let Ok(path) = crate::runtime::find_library() else {
            eprintln!("skipped: no ONNX Runtime");
            return;
        };
        let start = std::time::Instant::now();
        crate::runtime::ensure_loaded().unwrap();
        println!("started in {:.2} s", start.elapsed().as_secs_f64());
        // 20 s without the detour on a computer with an NVIDIA driver.
        assert!(start.elapsed().as_secs_f64() < 8.0, "{:?}", start.elapsed());

        let module = ams_core::integrity::load_library(&path).unwrap();
        // SAFETY: the library stays loaded; the slot holds a function of
        // this signature.
        unsafe {
            let slot = import_slot(module, c"SETUPAPI.dll", c"SetupDiGetClassDevsA").expect("a build that asks for names");
            assert!(import_slot(module, c"setupapi.dll", c"NoSuchFunction").is_none());
            assert!(import_slot(module, c"nosuch.dll", c"SetupDiGetClassDevsA").is_none());
            let before = slot.read_volatile();
            let mine = without_display as *const () as usize;
            assert_ne!(before, mine, "put back after the start");
            let ask = |class: &Guid| std::mem::transmute::<usize, GetClassDevs>(slot.read_volatile())(class, std::ptr::null(), 0, PRESENT);
            let unnamed = Unnamed::during(module);
            assert_eq!(slot.read_volatile(), mine);
            assert_eq!(ask(&DISPLAY), NOTHING);
            assert_ne!(ask(&PROCESSOR), NOTHING, "other devices are found as before");
            // Two at once, in either order: the entry is put back all the same.
            let second = Unnamed::during(module);
            drop(unnamed);
            assert_eq!(slot.read_volatile(), before);
            drop(second);
            assert_eq!(slot.read_volatile(), before);
            let (first, second) = (Unnamed::during(module), Unnamed::during(module));
            assert_eq!(slot.read_volatile(), mine);
            drop(second);
            assert_eq!(slot.read_volatile(), mine);
            drop(first);
            assert_eq!(slot.read_volatile(), before);
        }
    }
}
