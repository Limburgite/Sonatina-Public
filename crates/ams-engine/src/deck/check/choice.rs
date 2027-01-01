//! Which way is worth taking, and the report for whoever helps the user.
use super::*;
use std::fmt::Write;

/// Followed by less than this (dB against the word) nobody hears a trail.
const CLEAN: f32 = -30.0;
/// A way this much quieter than the loudest cannot be made up for with the
/// monitoring level, which goes from 100 to 400 %.
const TOO_QUIET: f32 = 12.0;
/// Quieter than this the voice is not heard in the headphones at 400 % either.
/// Then the ear cup was not at the microphone, or this way carries no voice.
const UNHEARD: f32 = -45.0;

impl Route {
    /// The most that follows the word, in dB against it: what sounds on 100 ms
    /// after its end or later, above the noise, or a repetition that the ear
    /// takes for one (from 8 ms on).
    pub fn trail_db(&self) -> f32 {
        let tail = self.tail[1..].iter().filter(|t| !t.1).map(|t| t.0);
        tail.chain(self.repeats.iter().filter(|r| r.0 >= 8.0).map(|r| r.1)).fold(-90.0, f32::max)
    }
    /// Effects that Windows names and that cost time or add sound.
    pub fn disturbed(&self) -> bool {
        use EffectKind::*;
        self.mic_effects.iter().chain(&self.out_effects).any(|e| e.on && matches!(e.kind, Noise | Space))
    }
}

impl Way {
    pub fn route(&self) -> Option<&Route> { self.result.as_ref().ok() }
    /// What it takes from other programs: nothing, the microphone, or the
    /// headphones as well.
    fn takes(&self) -> usize {
        if self.config.driver == 2 { 2 } else { usize::from(self.config.way >= 3) }
    }
}

impl Check {
    /// The way that was in use before the check.
    pub fn today(&self) -> Option<&Way> { self.ways.first() }

    fn measured(&self) -> impl Iterator<Item = (&Way, &Route)> { self.ways.iter().filter_map(|w| Some((w, w.route()?))) }

    /// Whether a voice on this way can be heard, or made to be heard.
    pub fn audible(&self, r: &Route) -> bool {
        let loudest = self.measured().map(|(_, r)| r.level_db).fold(f32::MIN, f32::max);
        r.level_db >= (loudest - TOO_QUIET).max(UNHEARD)
    }

    /// The test sound came back, but nowhere loud enough to go by.
    pub fn too_quiet(&self) -> bool {
        self.measured().next().is_some() && !self.measured().any(|(_, r)| self.audible(r))
    }

    /// Two devices meet at another moment each time they are opened, so that
    /// the same way takes up to one output period longer or shorter: a lead
    /// of less may be gone the next time. And a millisecond on top.
    fn by_chance(&self, r: &Route) -> f32 {
        (r.frames.1 as f32 * 1000.0 / self.sample_rate.max(1) as f32).clamp(2.0, 10.0) + 1.0
    }

    /// The fastest way that is loud enough and adds no trail, and among those
    /// about as fast one that leaves the devices to other programs too;
    /// `None` if the one in use may stay, or none came through.
    pub fn best(&self) -> Option<&Way> {
        // Where the room itself trails, all ways do: then the least of it.
        let least = self.measured().filter(|(_, r)| self.audible(r)).map(|(_, r)| r.trail_db()).fold(f32::MAX, f32::min);
        let good = |r: &Route| self.audible(r) && r.trail_db() <= CLEAN.max(least + 6.0);
        let mut best: Option<(&Way, &Route)> = None;
        for takes in 0..3 {
            let fastest = self.measured().filter(|(w, r)| w.takes() == takes && good(r)).min_by(|a, b| a.1.delay_ms.total_cmp(&b.1.delay_ms));
            if let Some((w, r)) = fastest {
                if best.is_none_or(|(_, b)| b.delay_ms - r.delay_ms > self.by_chance(b)) { best = Some((w, r)); }
            }
        }
        let (best, r) = best?;
        match self.today().and_then(|w| w.route()) {
            Some(now) if good(now) && now.delay_ms - r.delay_ms <= self.by_chance(now) => None,
            _ => (best.config != self.today()?.config).then_some(best),
        }
    }

    /// Plain text in English, without names of devices, people or folders.
    pub fn report(&self) -> String {
        let mut out = format!("Sonatina: check of the ways from the microphone to the headphones\n{} Hz, version {}\n", self.sample_rate, env!("CARGO_PKG_VERSION"));
        let best = self.best().map(|w| &w.config);
        for (n, way) in self.ways.iter().enumerate() {
            let note = match (n, best) { (0, None) => " (in use, stays)", (0, _) => " (in use)", (_, Some(b)) if *b == way.config => " (recommended)", _ => "" };
            let _ = writeln!(out, "\n{}{note}", name(way));
            let r = match &way.result {
                Ok(r) => r,
                Err(Skip::Refused(why)) => { let _ = writeln!(out, "  not available: {why}"); continue }
                Err(Skip::NotHeard) => { let _ = writeln!(out, "  the test sound did not come back"); continue }
                Err(Skip::Unsteady) => { let _ = writeln!(out, "  the test sound came back differently each time"); continue }
            };
            let _ = writeln!(out, "  delay {:.1} ms, of which {:.1} ms wait in the program; the drivers' own figures come to {:.1} ms; {} / {} frames; {}", r.delay_ms, r.waiting_ms, r.reported_ms, r.frames.0, r.frames.1,
                if r.own_stream { "voice on its own stream" } else { "voice in the music's stream" });
            let _ = writeln!(out, "  level {:+.1} dB; quieter by 30 dB {:.0} ms after the end", r.level_db, r.trail_ms);
            let tail: Vec<String> = [50, 100, 200, 400].iter().zip(r.tail).map(|(ms, (db, noise))| format!("{ms} ms {db:.0} dB{}", if noise { " (noise)" } else { "" })).collect();
            let _ = writeln!(out, "  after the end: {}", tail.join(", "));
            let repeats: Vec<String> = r.repeats.iter().map(|(ms, db)| format!("{ms:.0} ms {db:.0} dB")).collect();
            let _ = writeln!(out, "  repetitions: {}", if repeats.is_empty() { "none".into() } else { repeats.join(", ") });
            for (n, c) in r.channels.iter().enumerate() {
                let level = c.level_db.map_or("not in it".into(), |db| format!("{db:+.1} dB, {:+.2} ms{}", c.late_ms, if c.inverted { ", upside down" } else { "" }));
                let _ = writeln!(out, "  microphone channel {}: {level}; noise {:.0} dBFS", n + 1, c.noise_db);
            }
            for (what, list) in [("microphone", &r.mic_effects), ("headphones", &r.out_effects)] {
                let on: Vec<&str> = list.iter().filter(|e: &&Effect| e.on).map(|e| e.name).collect();
                let _ = writeln!(out, "  effects named by Windows, {what}: {}", if on.is_empty() { "none".into() } else { on.join(", ") });
            }
        }
        out
    }
}

fn name(way: &Way) -> &'static str {
    match (way.config.driver, way.config.way) {
        (2, _) => "exclusive microphone and output",
        (_, 1) => "shared, microphone unprocessed",
        (_, 2) => "shared, microphone and voice unprocessed",
        (_, 3) => "exclusive microphone, shared output",
        (_, 4) => "exclusive microphone, voice unprocessed",
        _ => "shared, as usual",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::AudioConfig;

    fn route(delay_ms: f32, level_db: f32, trail: f32) -> Route {
        Route { delay_ms, waiting_ms: 5.0, reported_ms: 30.0, level_db, channels: vec![], tail: [(trail + 10.0, false), (trail, false), (-60.0, true), (-60.0, true)], trail_ms: 0.0,
            repeats: vec![], mic_effects: vec![], out_effects: vec![], frames: (480, 480), own_stream: true }
    }
    fn check(ways: &[(u8, u8, Result<Route, Skip>)]) -> Check {
        Check { sample_rate: 48_000, ways: ways.iter().map(|(driver, way, result)| Way { config: AudioConfig { driver: *driver, way: *way, ..Default::default() }, result: result.clone() }).collect() }
    }
    fn best(ways: &[(u8, u8, Result<Route, Skip>)]) -> Option<(u8, u8)> { check(ways).best().map(|w| (w.config.driver, w.config.way)) }

    #[test]
    fn the_fastest_way_that_is_loud_enough_and_does_not_trail_is_chosen() {
        let usual = (0, 0, Ok(route(70.0, -20.0, -12.0)));
        // As on the computer this was made for: exclusive is fast and nearly silent.
        let all = [usual.clone(), (0, 1, Ok(route(45.0, -22.0, -45.0))), (0, 2, Ok(route(38.0, -23.0, -45.0))), (0, 3, Ok(route(30.0, -50.0, -45.0))), (2, 0, Ok(route(15.0, -51.0, -45.0)))];
        assert_eq!(best(&all), Some((0, 2)));
        // Faster, but with a trail of its own.
        let all = [usual.clone(), (0, 1, Ok(route(45.0, -22.0, -45.0))), (0, 2, Ok(route(38.0, -23.0, -9.0)))];
        assert_eq!(best(&all), Some((0, 1)));
        // An exclusive output has to be worth its price.
        let all = [usual, (0, 1, Ok(route(20.0, -22.0, -45.0))), (2, 0, Ok(route(17.0, -20.0, -45.0)))];
        assert_eq!(best(&all), Some((0, 1)));
    }

    #[test]
    fn the_way_in_use_stays_where_nothing_is_better() {
        let clean = |ms| Ok(route(ms, -20.0, -45.0));
        assert_eq!(best(&[(0, 0, clean(40.0)), (0, 1, clean(39.0)), (0, 2, Err(Skip::Refused("no".into())))]), None);
        // Nor where the lead is what another opening of the devices may give.
        assert_eq!(best(&[(0, 0, clean(35.6)), (0, 1, clean(25.6)), (0, 2, clean(30.0)), (0, 3, clean(28.0)), (2, 0, clean(26.0))]), None);
        assert_eq!(best(&[(0, 0, clean(37.0)), (0, 1, clean(25.6)), (0, 3, clean(16.0)), (2, 0, clean(15.0))]), Some((0, 1)));
        assert_eq!(best(&[(0, 0, clean(37.0)), (0, 1, clean(25.6)), (0, 3, clean(14.0)), (2, 0, clean(13.0))]), Some((0, 3)));
        assert_eq!(best(&[(0, 0, Err(Skip::NotHeard)), (0, 1, Err(Skip::NotHeard))]), None);
        assert_eq!(best(&[]), None);
        // A room that trails on every way is no reason against any of them.
        assert_eq!(best(&[(0, 0, Ok(route(60.0, -20.0, -15.0))), (0, 1, Ok(route(40.0, -20.0, -14.0)))]), Some((0, 1)));
        // One that takes the devices for itself is left for nothing better only.
        assert_eq!(best(&[(2, 0, clean(20.0)), (0, 0, clean(25.0)), (0, 1, clean(26.0))]), None);
        // Only what was not in use came through.
        assert_eq!(best(&[(0, 0, Err(Skip::NotHeard)), (0, 1, clean(40.0))]), Some((0, 1)));
    }

    #[test]
    fn a_way_on_which_the_voice_cannot_be_heard_is_never_recommended() {
        let at = |ms, level| Ok(route(ms, level, -45.0));
        let none = || Err(Skip::NotHeard);
        // The noise reduction swallowed the sound, and alone the microphone is all but silent.
        let all = [(0, 0, none()), (0, 1, Err(Skip::Refused("no".into()))), (2, 0, at(12.0, -52.0))];
        assert_eq!(best(&all), None);
        assert!(check(&all).too_quiet());
        // Nor by being the least quiet of several.
        assert_eq!(best(&[(0, 0, at(60.0, -58.0)), (0, 1, at(30.0, -50.0))]), None);
        // What 400 % can make up for may be taken, more than that not.
        assert_eq!(best(&[(0, 0, at(60.0, -20.0)), (0, 1, at(30.0, -31.5))]), Some((0, 1)));
        assert_eq!(best(&[(0, 0, at(60.0, -20.0)), (0, 1, at(30.0, -32.5))]), None);
        assert!(!check(&[(0, 0, at(60.0, -20.0)), (0, 1, none())]).too_quiet() && !check(&[(0, 0, none())]).too_quiet());
    }
}
