//! A separation on a computer whose memory goes to other programs, in a
//! process of its own that may use only so much.
//!
//! Needs `AMS_TEST_MODEL` and `AMS_ONNXRUNTIME`; reports itself skipped
//! without them.

#![cfg(windows)]

use ams_infer::{runtime::not_enough_memory, Device, ModelPackage, Separator};
use std::path::Path;

/// From now on this process gets no more than `limit` bytes.
fn at_most(limit: usize) {
    #[repr(C)]
    #[derive(Default)]
    struct Limits {
        times: [i64; 2],
        flags: u32,
        working_set: [usize; 2],
        processes: u32,
        affinity: usize,
        classes: [u32; 2],
        io: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peaks: [usize; 2],
    }
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn CreateJobObjectW(security: *const u8, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, limits: *const Limits, size: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
    }
    const PROCESS_MEMORY: u32 = 0x100;
    const EXTENDED: i32 = 9;
    let limits = Limits { flags: PROCESS_MEMORY, process_memory: limit, ..Default::default() };
    // SAFETY: a structure of the size it says; the job is this process's own
    // and ends with it.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        assert_ne!(SetInformationJobObject(job, EXTENDED, &limits, size_of::<Limits>() as u32), 0);
        assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess()), 0);
    }
}

#[test]
fn a_separation_that_runs_out_of_memory_goes_on_with_less_or_says_so() {
    let (Some(dir), Some(_)) = (std::env::var_os("AMS_TEST_MODEL"), std::env::var_os("AMS_ONNXRUNTIME")) else {
        eprintln!("SKIPPED: set AMS_TEST_MODEL and AMS_ONNXRUNTIME to run this test");
        return;
    };
    let package = ModelPackage::open(Path::new(&dir)).expect("model package");
    // As if there had been plenty when the model was opened.
    std::env::set_var("AMS_ORT_CPU_ARENA", "1");
    let mut separator = Separator::load(&package, Device::Cpu, 0).expect("model");
    let len = separator.segment_samples();
    let mix: Vec<f32> = (0..2 * len).map(|i| ((i % len) as f32 * 0.03).sin() * 0.5 + ((i * 7919) % 1000) as f32 * 2e-4).collect();
    let plenty = separator.run_segment(&mix).expect("with room");
    // The second segment needs 3.4 GB the fast way (its memory plan comes
    // on top of what the first one left), 2.3 GB the frugal way.
    at_most(3_000 << 20);
    let start = std::time::Instant::now();
    let little = separator.run_segment(&mix).expect("with little room");
    println!("the frugal way, model opened again: {:.1} s", start.elapsed().as_secs_f64());
    assert!(plenty == little, "the same samples, bit for bit");
    drop(separator);
    // Too little for either: said in a way the program can translate.
    at_most(768 << 20);
    let failed = Separator::load(&package, Device::Cpu, 0).and_then(|mut s| s.run_segment(&mix)).expect_err("cannot do it");
    println!("{failed}");
    assert!(not_enough_memory(&failed), "{failed}");
}
