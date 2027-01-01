//! How long a fresh process waits for ONNX Runtime: loading the library and
//! creating its environment, then opening the separation model.
//!
//! `runtime_start [cpu|directml|directml:<adapter>]`; needs `AMS_ONNXRUNTIME`, and
//! `AMS_TEST_MODEL` for the second part.

use ams_infer::{runtime, Device, ModelPackage};
use std::path::Path;
use std::time::Instant;

fn main() {
    let device = match std::env::args().nth(1).as_deref().and_then(|d| d.strip_prefix("directml")) {
        Some(adapter) => Device::DirectMl(adapter.strip_prefix(':').map(|n| n.parse().expect("adapter number"))),
        None => Device::Cpu,
    };
    let start = Instant::now();
    let library = runtime::ensure_loaded().expect("runtime");
    let loaded = start.elapsed();
    print!("{}: library and environment {:.3} s", library.display(), loaded.as_secs_f64());
    if let Some(dir) = std::env::var_os("AMS_TEST_MODEL") {
        let package = ModelPackage::open(Path::new(&dir)).expect("model package");
        let file = package.file(&package.manifest.files[0].name);
        let start = Instant::now();
        let session = runtime::open_session(&file, device, 0).expect("session");
        print!(", session on {} {:.3} s", device.name(), start.elapsed().as_secs_f64());
        drop(session);
        if device != Device::Cpu {
            // The same segment on the adapter and on the processor.
            let error = ams_infer::Separator::check_device(&package, device).expect("check");
            print!(", differs from the processor by {error:.6e} of full scale");
        }
    }
    println!();
}
