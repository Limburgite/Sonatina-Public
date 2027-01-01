//! What a separation needs at its peak, in a process of its own.
//!
//! Needs `AMS_TEST_MODEL` and `AMS_ONNXRUNTIME`; reports itself skipped
//! without them.

#![cfg(windows)]

use ams_infer::{Device, ModelPackage, Separator};
use std::path::Path;

/// The most private memory this process has had, in GB.
fn peak_gb() -> f64 {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        faults: u32,
        // peak and current working set, four pool sizes, private memory now
        // and at its peak
        sizes: [usize; 8],
    }
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, size: u32) -> i32;
    }
    let size = size_of::<Counters>() as u32;
    let mut counters = Counters { size, ..Default::default() };
    // SAFETY: this process, and a structure of the size it says.
    assert_ne!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }, 0);
    counters.sizes[7] as f64 / (1u64 << 30) as f64
}

/// 7.5 GB with ONNX Runtime's own settings, too much for many computers.
#[test]
fn a_separation_is_frugal_and_both_ways_give_the_same() {
    let (Some(dir), Some(_)) = (std::env::var_os("AMS_TEST_MODEL"), std::env::var_os("AMS_ONNXRUNTIME")) else {
        eprintln!("SKIPPED: set AMS_TEST_MODEL and AMS_ONNXRUNTIME to run this test");
        return;
    };
    let package = ModelPackage::open(Path::new(&dir)).expect("model package");
    let run = |arena: &str| {
        std::env::set_var("AMS_ORT_CPU_ARENA", arena);
        let mut separator = Separator::load(&package, Device::Cpu, 0).expect("model");
        let len = separator.segment_samples();
        let mix: Vec<f32> = (0..2 * len).map(|i| ((i % len) as f32 * 0.03).sin() * 0.5 + ((i * 7919) % 1000) as f32 * 2e-4).collect();
        // The second run is where the memory pattern would come in.
        separator.run_segment(&mix).expect("first segment");
        let out = separator.run_segment(&mix).expect("second segment");
        drop(separator);
        (out, peak_gb())
    };
    let (without, low) = run("0");
    let (with, high) = run("1");
    println!("peak private memory: {low:.2} GB without the arena, {high:.2} GB with it");
    assert!(low < 3.0 && high < 4.5);
    assert!(without == with, "the same samples, bit for bit");
}
