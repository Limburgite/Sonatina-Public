//! Where the note being sung lies, heard one pitch at a time: its centre
//! with the vibrato taken out, and whether the voice is on its way to
//! another note. Nothing allocates; the output callback uses it too.

/// Pitches kept: a slow vibrato cycle at one every 5 ms.
const KEPT: usize = 64;

/// Vibrato is told by its rhythm: two swings in a row that take this long
/// and are this wide. Glides have no second swing, nerves no width.
const SWING_SECS: std::ops::Range<f32> = 0.05..0.15;
const SWING_WIDTH: std::ops::Range<f32> = 0.25..2.8;
/// A turn is believed once the voice has come back this far.
const TURN: f32 = 0.12;

pub(super) struct Ear {
    rate: f32,
    values: [(u64, f32); KEPT],
    head: usize,
    len: usize,
    last: Option<(u64, f32)>,
    /// How far the voice went without turning round.
    run: f32,
    moving_until: u64,
    /// Since when the voice has kept to this note.
    pub since: u64,
    /// The furthest point since the last turn, and the last two turns.
    far: (u64, f32),
    turns: [(u64, f32); 3],
}

impl Ear {
    pub fn new(rate: f32) -> Self {
        Ear { rate, values: [(0, 0.0); KEPT], head: 0, len: 0, last: None, run: 0.0, moving_until: 0, since: 0, far: (0, 0.0), turns: [(0, 0.0); 3] }
    }

    /// The voice paused: what comes next is a new note.
    pub fn forget(&mut self) {
        self.len = 0;
        self.last = None;
        self.run = 0.0;
        self.moving_until = 0;
        self.turns = [(0, 0.0); 3];
    }

    /// The voice went to another note at `now`.
    pub fn restart(&mut self, now: u64) {
        self.len = 0;
        self.since = now;
    }

    /// Seconds one swing to and fro takes, while there is a vibrato.
    fn cycle(&self, now: u64) -> Option<f32> {
        let [a, b, c] = self.turns;
        let secs = |from: u64, to: u64| to.saturating_sub(from) as f32 / self.rate;
        let (first, second) = (secs(a.0, b.0), secs(b.0, c.0));
        let sway = a.0 > 0
            && SWING_SECS.contains(&first)
            && SWING_SECS.contains(&second)
            && SWING_WIDTH.contains(&(b.1 - a.1).abs())
            && SWING_WIDTH.contains(&(c.1 - b.1).abs())
            && secs(c.0, now) < SWING_SECS.end + 0.03;
        sway.then_some(first + second)
    }

    /// One new pitch. `calm` is how much of the singer's own movement is to
    /// be kept, 0 to 1: how long the centre is averaged over, and how long
    /// a glide keeps the note open.
    pub fn hear(&mut self, now: u64, midi: f32, calm: f32) {
        if self.last.is_none() {
            self.since = now;
            self.far = (now, midi);
        }
        let turned = midi - self.far.1;
        let away = self.far.1 - self.turns[2].1;
        if self.turns[2].0 == 0 || turned * away >= 0.0 && turned != 0.0 {
            // Still on its way (or not yet under way).
            if self.turns[2].0 == 0 && turned.abs() > TURN {
                self.turns[2] = self.far;
            }
            if self.turns[2].0 != 0 {
                self.far = (now, midi);
            }
        } else if turned.abs() > TURN {
            self.turns = [self.turns[1], self.turns[2], self.far];
            self.far = (now, midi);
        }
        let cycle = self.cycle(now);
        if let Some((before, from)) = self.last {
            let dt = now.saturating_sub(before) as f32 / self.rate;
            // Steps shorter than this say more about the measurement.
            if dt >= 0.008 {
                let step = midi - from;
                if step.abs() < 0.015 || self.run * step < 0.0 || dt > 0.05 {
                    self.run = 0.0;
                }
                self.run += step;
                if calm > 0.0 && cycle.is_none() && (step.abs() > 0.09 + dt * 14.0 || self.run.abs() > 0.92) {
                    self.moving_until = now + (self.rate * 0.037 * calm) as u64;
                }
                self.last = Some((now, midi));
            }
        } else {
            self.last = Some((now, midi));
        }
        if self.moving(now) {
            self.restart(now);
            return;
        }
        let window = cycle.unwrap_or(0.002 + 0.237 * calm);
        let window = (self.rate * window) as u64;
        while self.len > 0 && (self.len == KEPT || now.saturating_sub(self.values[self.head].0) >= window) {
            self.head = (self.head + 1) % KEPT;
            self.len -= 1;
        }
        self.values[(self.head + self.len) % KEPT] = (now, midi);
        self.len += 1;
    }

    pub fn moving(&self, now: u64) -> bool {
        now < self.moving_until
    }

    pub fn vibrato(&self, now: u64) -> bool {
        self.cycle(now).is_some()
    }

    /// The middle of the note so far.
    pub fn centre(&self) -> Option<f32> {
        (self.len > 0).then(|| (0..self.len).map(|i| self.values[(self.head + i) % KEPT].1).sum::<f32>() / self.len as f32)
    }

    /// Seconds the voice has kept to this note.
    pub fn held(&self, now: u64) -> f32 {
        now.saturating_sub(self.since) as f32 / self.rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ear after `secs` of a voice at `midi(t)`, one pitch every 5 ms,
    /// and the share of the time from 0.4 s on in which it was moving.
    fn after(secs: f32, midi: impl Fn(f32) -> f32) -> (Ear, u64, f32) {
        let mut ear = Ear::new(48_000.0);
        let (mut moving, mut n) = (0, 0);
        let mut now = 1;
        for i in 0..(secs / 0.005) as usize {
            now = 1 + i as u64 * 240;
            ear.hear(now, midi(i as f32 * 0.005), 0.75);
            if i >= 80 {
                n += 1;
                moving += ear.moving(now) as i32;
            }
        }
        (ear, now, moving as f32 / n.max(1) as f32)
    }

    #[test]
    fn a_wide_vibrato_is_one_note_and_a_glide_is_none() {
        // Up to a semitone and a half either way: faster than most glides.
        for (rate, depth) in [(5.0, 0.6), (5.5, 1.0), (6.5, 1.3)] {
            for secs in [0.9, 0.95, 1.0, 1.05] {
                let (ear, _, moving) = after(secs, |t| 60.0 + depth * (std::f32::consts::TAU * rate * t).sin());
                assert!(moving < 0.05, "{rate} Hz, {depth}: {moving}");
                let centre = ear.centre().unwrap();
                assert!((centre - 60.0).abs() < 0.2 * depth, "{rate} Hz, {depth}: {centre}");
            }
        }
        let (ear, now, moving) = after(0.7, |t| 57.0 + 10.0 * (t - 0.3).clamp(0.0, 0.5));
        assert!(moving > 0.9 && ear.moving(now), "{moving}");
        // Arrived: a new note, with nothing of the way there in its middle.
        let (ear, now, _) = after(1.0, |t| 57.0 + 25.0 * (t - 0.3).clamp(0.0, 0.2));
        assert!(!ear.moving(now) && (ear.centre().unwrap() - 62.0).abs() < 0.05 && ear.held(now) > 0.4);
    }
}
