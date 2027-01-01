//! The half of live tuning that runs in the output callback must never
//! allocate or free. Counted for this thread by an allocator of its own,
//! which is why this is a separate test program. Opens no audio device.
#[path = "../src/deck/live_tune.rs"]
#[allow(dead_code, unused_imports)]
mod live_tune;

use live_tune::{Aim, MonitorOptions, MonitorStyle, Tuner};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local!(static CALLS: Cell<u32> = const { Cell::new(0) });
struct Counting;
#[global_allocator]
static COUNTING: Counting = Counting;
fn count() {
    let _ = CALLS.try_with(|c| c.set(c.get() + 1));
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        count();
        System.dealloc(at, layout)
    }
}

#[test]
fn the_output_half_of_live_tuning_never_allocates() {
    let mut tuner = Tuner::new(48_000);
    let mut sum = 0.0;
    let before = CALLS.with(Cell::get);
    // Every style, delay and block size; notes, glides, silence, doubt.
    for block in 0..6_000usize {
        let frames = [64, 128, 480][block % 3];
        let style = [MonitorStyle::Natural, MonitorStyle::Tight, MonitorStyle::Guide][block / 500 % 3];
        let options = MonitorOptions { live: block / 200 % 3 == 0, quality: block / 200 % 3 == 1, formant: block / 900 % 2 == 1, ..Default::default() };
        let hz = if block / 40 % 5 == 4 { 0.0 } else { 220.0 + (block % 350) as f32 };
        let aim = Aim::unpack(Aim { note: (block % 7 > 0).then_some(57.0 + (block / 90 % 5) as f32), lean: (block % 30) as f32 * 0.05 - 0.7, sure: (block % 11) as f32 / 10.0 }.pack());
        tuner.configure(MonitorOptions::unpack(options.pack()));
        tuner.plan(((block as u64 + 1) << 32) | hz.to_bits() as u64, 0.9, frames, style, aim);
        for i in 0..frames {
            sum += tuner.process(((i * 37 % 101) as f32 - 50.0) * 0.004);
        }
        if block == 4_000 { tuner.reset(); }
    }
    let calls = CALLS.with(Cell::get) - before;
    assert!(sum.is_finite());
    assert_eq!(calls, 0);
}
