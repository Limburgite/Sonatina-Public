//! Model inference: the model store, the ONNX Runtime binding, the
//! model-specific pre/post-processing that has to live outside the graphs,
//! and helper processes for models that run on other runtimes.
//!
//! Nothing else in the workspace depends on an inference runtime. Everything
//! here is offline (never on the audio callback), segment-based, cancellable
//! and reports real progress.

pub mod compose;
pub mod model;
pub mod pair;
pub mod runtime;
pub mod separate;
pub mod stft;
pub mod worker;

pub use model::{sha256_file, ModelManifest, ModelPackage, ModelStore};
/// Checks before loading or starting code (components list, pinned files,
/// restricted library loading, launch checks for helper programs).
pub use ams_core::integrity;
pub use runtime::Device;
pub use separate::{Progress, Separation, SeparationReport, Separator, Stem};
