//! How often the window is drawn. egui draws a frame whenever it is asked
//! to, and asked on every frame it draws as fast as the screen refreshes:
//! 240 times a second on some laptop panels, a whole CPU core for a playing
//! song. Moving things ask through here instead, which keeps them near 60
//! frames a second and slows them right down while the window is minimized.

use eframe::egui;
use std::time::Duration;

/// Between frames of something moving. A little under 1/60 s: the frame's
/// own drawing comes on top, which lands near 60 frames a second on fast
/// panels (on a 60 Hz one the screen sets the pace anyway).
const MOVING: Duration = Duration::from_millis(15);
/// While minimized nothing can be seen; frames still come a few times a
/// second so that playback and recording keep being looked after.
const HIDDEN: Duration = Duration::from_millis(250);

/// Ask for the next frame of something that moves (playback, a recording,
/// a progress mark).
pub fn animate(ctx: &egui::Context) {
    after(ctx, if hidden(ctx) { HIDDEN } else { MOVING });
}

/// Ask for a frame `wait` from now. egui takes the time it expects a frame
/// to need (1/60 s unless told otherwise) off every wait it is given, so
/// that the frame is ready on time; without it being put back, any wait
/// under 17 ms would mean "at once" and the rest would come early.
pub fn after(ctx: &egui::Context, wait: Duration) {
    let expected = ctx.input(|i| i.predicted_dt);
    ctx.request_repaint_after(wait + Duration::from_secs_f32(expected.max(0.0)));
}

/// The window is minimized.
pub fn hidden(ctx: &egui::Context) -> bool {
    crate::chrome::tray::hidden() || ctx.input(|i| i.viewport().minimized.unwrap_or(false))
}

/// Another window has the focus.
pub fn background(ctx: &egui::Context) -> bool {
    ctx.input(|i| !i.viewport().focused.unwrap_or(true))
}
