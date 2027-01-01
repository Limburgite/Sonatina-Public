//! The sound system this crate talks to. Everywhere but on Android that is
//! `cpal`, unchanged. On Android `cpal` opens an ordinary, slow stream (it
//! asks neither for low latency nor for a voice input), so there the few
//! parts of it used here are served by Oboe, under the same names.

#[cfg(any(test, target_os = "android"))]
mod cushion;
#[cfg(target_os = "android")]
mod phone;
#[cfg(target_os = "android")]
pub use phone::*;

#[cfg(not(target_os = "android"))]
pub(crate) use ::cpal::*;
