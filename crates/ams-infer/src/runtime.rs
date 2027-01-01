//! ONNX Runtime, loaded at run time from a shared library.
//!
//! This is the only module that touches the inference runtime. It is loaded
//! dynamically so the app starts (and everything that needs no model works)
//! without it, and so the same binary can use a CPU-only or a GPU-enabled
//! runtime build.
//!
//! The library is located via `AMS_ONNXRUNTIME` (the file or its directory;
//! developer builds only), then an `onnxruntime` directory next to the
//! executable. Before it is loaded it is checked against the program's
//! components list and held so that it cannot be swapped, and it is loaded so
//! that the libraries it needs come only from its own folder or System32
//! (see `ams_core::integrity`).

use ams_core::{Error, Result};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[cfg(all(windows, target_arch = "x86_64"))]
mod adapters;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Cpu,
    /// Any DirectX 12 GPU on Windows. `None` lets the system pick.
    DirectMl(Option<i32>),
}

impl Device {
    pub fn name(self) -> String {
        match self {
            Device::Cpu => "cpu".into(),
            Device::DirectMl(None) => "directml".into(),
            Device::DirectMl(Some(i)) => format!("directml:{i}"),
        }
    }
}

const LIB_NAME: &str = if cfg!(windows) {
    "onnxruntime.dll"
} else if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else {
    "libonnxruntime.so"
};

fn locate() -> Result<PathBuf> {
    let mut tried = Vec::new();
    // Swaps the code that runs: developer builds only (a package always
    // uses its own runtime).
    if let Some(configured) = ams_core::channel::dev_override("AMS_ONNXRUNTIME").map(PathBuf::from) {
        let file = if configured.is_dir() { configured.join(LIB_NAME) } else { configured };
        if file.is_file() {
            return Ok(file);
        }
        return Err(Error::Invalid(format!("AMS_ONNXRUNTIME points at {}, which does not exist", file.display())));
    }
    // There the system finds it by name among the app's own libraries, which
    // it has checked with the package; the running program is the system's.
    if cfg!(target_os = "android") {
        return Ok(LIB_NAME.into());
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        for candidate in [dir.join("onnxruntime").join(LIB_NAME), dir.join(LIB_NAME)] {
            if candidate.is_file() {
                return Ok(candidate);
            }
            tried.push(candidate.display().to_string());
        }
    }
    Err(Error::Invalid(format!(
        "ONNX Runtime not found (set AMS_ONNXRUNTIME; looked in {})",
        tried.join(", ")
    )))
}

static RUNTIME: OnceLock<std::result::Result<(PathBuf, ort::environment::Environment), String>> = OnceLock::new();

fn runtime() -> Result<&'static (PathBuf, ort::environment::Environment)> {
    RUNTIME
        .get_or_init(|| {
            let path = locate().map_err(|e| match e {
                // Wrapped again below: keep the message, not its prefix.
                Error::Invalid(message) => message,
                other => other.to_string(),
            })?;
            // Checked in full and held open until it is loaded, so the file
            // that loads is the file that was checked.
            let pinned = ams_core::integrity::verify_component(&path).map_err(|e| e.to_string())?;
            #[cfg(windows)]
            let _module = ams_core::integrity::load_library(&path).map_err(|code| match code {
                126 => format!("loading {}: a library it needs is missing (Windows error 126)", path.display()),
                code => format!("loading {}: Windows error {code}", path.display()),
            })?;
            drop(pinned);
            #[cfg(all(windows, target_arch = "x86_64"))]
            let unnamed = adapters::Unnamed::during(_module);
            let env = ort::init_from(&path)
                .map_err(|e| format!("loading {}: {e}", path.display()))?
                // Local-first: the runtime must not report usage anywhere.
                .with_telemetry(false)
                .build()
                .map_err(|e| format!("starting ONNX Runtime from {}: {e}", path.display()))?;
            #[cfg(all(windows, target_arch = "x86_64"))]
            drop(unnamed);
            Ok((path, env))
        })
        .as_ref()
        .map_err(|e| Error::Invalid(e.clone()))
}

/// Where the runtime library is, without loading it. The app shows whether
/// it is there at start and loads it only when a song is separated.
pub fn find_library() -> Result<PathBuf> {
    locate()
}

/// Load the runtime once per process. Returns the library that was loaded.
pub fn ensure_loaded() -> Result<PathBuf> {
    runtime().map(|(path, _)| path.clone())
}

/// Memory Windows has to be able to give for the runtime to keep what it
/// used for the next step (its arena). HTDemucs takes 3.4 GB that way and
/// 2.3 GB without, with the same result but half as much time again (0.97
/// and 1.41 s a segment); a song of ten minutes needs about 0.8 GB besides.
const ARENA_NEEDS: u64 = 9 << 29;

/// Whether to use the arena. `AMS_ORT_CPU_ARENA` (0 or 1) decides for
/// measurements; a system that does not say what is left gets it.
fn room_for_arena(asked: Option<&str>, left: Option<u64>) -> bool {
    match asked {
        Some("0") => false,
        Some("1") => true,
        _ => left.is_none_or(|left| left >= ARENA_NEEDS),
    }
}

/// How much more memory this process could be given: what Windows still
/// backs with memory or the page file, not only what is unused right now.
/// Going over it is what makes a separation fail.
#[cfg(windows)]
fn memory_left() -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatus {
        length: u32,
        load: u32,
        // total and free: memory, memory with page file, address space;
        // then one that is always 0
        sizes: [u64; 7],
    }
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }
    let mut status = MemoryStatus { length: size_of::<MemoryStatus>() as u32, ..Default::default() };
    // SAFETY: a structure of the size it says.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.sizes[3])
}

#[cfg(not(windows))]
fn memory_left() -> Option<u64> {
    None
}

/// Threads to give the model when the caller does not say: five of six
/// logical processors, at most 20.
///
/// The work of a step is shared out evenly and the next one waits for the
/// last thread. While the threads spun as they waited, one that was held up
/// held up all: on 8 fast and 16 slow cores a segment took 1.0 s with 16
/// threads and 1.8 with all 24. They sleep now, and two minutes of music
/// take 25.0, 23.4 and 22.5 s with 16, 20 and 24 threads, or 35, 26 and 25
/// next to a busy build. The last few cores stay free for the window and
/// the sound. Computers with two threads per core were not measured.
pub fn default_cpu_threads() -> usize {
    let logical = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    if logical <= 4 {
        logical
    } else {
        (logical * 5 / 6).min(20)
    }
}

/// Graph optimisation level; `AMS_ORT_GRAPH_OPT` (disable | basic | extended
/// | all) overrides the default for diagnosing back-end problems.
fn graph_optimization() -> GraphOptimizationLevel {
    match std::env::var("AMS_ORT_GRAPH_OPT").as_deref() {
        Ok("disable") => GraphOptimizationLevel::Disable,
        Ok("basic") => GraphOptimizationLevel::Level1,
        Ok("extended") => GraphOptimizationLevel::Level2,
        _ => GraphOptimizationLevel::Level3,
    }
}

/// The message of the error when Windows gives the runtime no more memory,
/// for the program to say it in the user's language.
pub const NOT_ENOUGH_MEMORY: &str = "not enough memory for the model";

/// Whether that is what went wrong.
pub fn not_enough_memory(e: &Error) -> bool {
    matches!(e, Error::Invalid(message) if message == NOT_ENOUGH_MEMORY)
}

/// The runtime's own words. For memory it has two: those of the C++
/// library and those of its arena.
fn failure(message: &str) -> Error {
    let memory = ["bad allocation", "bad_alloc", "Failed to allocate memory"];
    Error::Invalid(if memory.iter().any(|m| message.contains(m)) { NOT_ENOUGH_MEMORY.into() } else { format!("inference runtime: {message}") })
}

pub(crate) fn rt(e: ort::Error) -> Error {
    failure(&e.to_string())
}

/// Open a model on the requested device. A GPU request that cannot be
/// honoured is an error: we do not quietly run on the CPU and report GPU.
pub fn open_session(model: &Path, device: Device, threads: usize) -> Result<Session> {
    let arena = room_for_arena(std::env::var("AMS_ORT_CPU_ARENA").ok().as_deref(), memory_left());
    open_session_with(model, device, threads, arena)
}

/// As [`open_session`]; `arena`: on the CPU, whether the runtime keeps what
/// it used for the next step (see [`ARENA_NEEDS`]).
pub(crate) fn open_session_with(model: &Path, device: Device, threads: usize, arena: bool) -> Result<Session> {
    let (_, env) = runtime()?;
    let mut builder = Session::builder(env)
        .map_err(rt)?
        .with_optimization_level(graph_optimization())
        .map_err(|e| rt(e.into()))?;
    match device {
        Device::Cpu => {
            let threads = if threads > 0 { threads } else { default_cpu_threads() };
            builder = builder.with_intra_threads(threads).map_err(|e| rt(e.into()))?;
            // Neither changes a single output bit. The memory pattern keeps a
            // second block as large as the arena (7.5 GB instead of 3.4 GB for
            // HTDemucs) and gains no time. Threads that spin while they wait
            // gain a tenth on an idle computer for 60 % more processor time,
            // and hold each other up as soon as anything else runs: 100 s
            // instead of 35 to 50 for two minutes of music next to a build.
            builder = builder
                .with_memory_pattern(false)
                .map_err(|e| rt(e.into()))?
                .with_intra_op_spinning(false)
                .map_err(|e| rt(e.into()))?;
            if !arena {
                builder = builder
                    .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
                    .map_err(|e| rt(e.into()))?;
            }
        }
        Device::DirectMl(id) => {
            #[cfg(windows)]
            {
                let mut ep = ort::ep::DirectML::default();
                if let Some(id) = id {
                    ep = ep.with_device_id(id);
                }
                // DirectML requires sequential execution without memory patterns.
                builder = builder
                    .with_memory_pattern(false)
                    .map_err(|e| rt(e.into()))?
                    .with_parallel_execution(false)
                    .map_err(|e| rt(e.into()))?
                    .with_execution_providers([ep.build().error_on_failure()])
                    .map_err(|e| {
                        Error::Invalid(format!(
                            "DirectML is not available in the loaded ONNX Runtime ({e}); \
                             use a DirectML-enabled build or the CPU device"
                        ))
                    })?;
            }
            #[cfg(not(windows))]
            {
                let _ = id;
                return Err(Error::Invalid("DirectML exists only on Windows".into()));
            }
        }
    }
    builder.commit_from_file(model).map_err(rt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_of_memory_the_arena_is_left_out() {
        const GB: u64 = 1 << 30;
        assert!(room_for_arena(None, Some(16 * GB)) && room_for_arena(None, None));
        assert!(!room_for_arena(None, Some(4 * GB)));
        assert!(room_for_arena(Some("1"), Some(GB)) && !room_for_arena(Some("0"), Some(64 * GB)));
        // Its own words are told apart from any other failure.
        for said in ["Non-zero status code returned while running FusedMatMul node. Name:'x' Status Message: bad allocation", "BFCArena::AllocateRawInternal Failed to allocate memory for requested buffer of size 4096"] {
            assert!(not_enough_memory(&failure(said)));
        }
        assert!(!not_enough_memory(&failure("Status Message: invalid dimensions")));
        #[cfg(windows)]
        assert!(memory_left().is_some_and(|left| (64 << 20..1 << 45).contains(&left)), "{:?}", memory_left());
    }
}
