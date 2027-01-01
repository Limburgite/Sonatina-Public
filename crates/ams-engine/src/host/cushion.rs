//! How far ahead of the device the phone's output is kept.

/// Independent protection for playback and monitoring. Playback overruns
/// must not cost the next singer a permanently larger buffer. Try a single
/// burst only on an uninterrupted, exclusive low-latency AAudio stream.
/// Any fault disables the experiment for the lifetime of that stream.
pub(super) struct Cushion {
    extra: i32,
    age: f64,
    calm: f64,
    qualified: f64,
    /// How long all must go well before less is tried; longer each time
    /// that turned out too little.
    patience: f64,
    lowered: bool,
    single: bool,
    fault: bool,
    singing: bool,
    idle_extra: i32,
    idle_calm: f64,
}

const LEAST: i32 = 2;
const AT_EASE: i32 = 4;
const MOST_EXTRA: i32 = 6;
/// A stream that has only just begun may stumble (seconds).
const BEGINS: f64 = 0.4;

impl Cushion {
    pub(super) fn new() -> Self { Cushion { extra: 0, age: 0.0, calm: 0.0, qualified: 0.0, patience: 6.0, lowered: false, single: false, fault: false, singing: false, idle_extra: 0, idle_calm: 0.0 } }

    pub(super) fn changed(&self, singing: bool) -> bool { singing != self.singing }

    pub(super) fn bursts(&self, singing: bool) -> i32 {
        if !singing { return AT_EASE + self.idle_extra; }
        if self.single { 1 } else { LEAST + self.extra }
    }

    pub(super) fn rejected_single(&mut self) {
        self.single = false;
        self.fault = true;
        self.qualified = 0.0;
    }

    pub(super) fn update(&mut self, secs: f64, singing: bool, safe_to_try: bool, dropout: bool) -> i32 {
        let changed = self.changed(singing);
        self.singing = singing;
        // A stale timestamp or one oversized callback breaks the qualifying
        // streak. Never jump straight back to one burst on the next reading.
        if changed || !singing || !safe_to_try || dropout {
            self.qualified = 0.0;
        } else {
            self.qualified += secs;
        }
        if !singing {
            self.single = false;
            self.age = 0.0;
            if dropout {
                self.idle_extra = (self.idle_extra + 1).min(MOST_EXTRA);
                self.idle_calm = 0.0;
            } else {
                self.idle_calm += secs;
                if self.idle_calm >= 10.0 {
                    self.idle_extra = (self.idle_extra - 1).max(0);
                    self.idle_calm = 0.0;
                }
            }
        } else {
            if changed { self.calm = 0.0; }
            if self.single && dropout {
                self.fault = true;
                self.single = false;
                self.calm = 0.0;
            } else {
                self.played(secs, dropout);
                self.fault |= dropout;
                self.single = safe_to_try && !self.fault && self.extra == 0 && self.qualified >= 5.0 && self.calm >= 5.0;
            }
        }
        self.bursts(singing)
    }

    /// `secs` more have been played, with a dropout or without.
    pub(super) fn played(&mut self, secs: f64, dropout: bool) {
        self.age += secs;
        if self.age < BEGINS { return; }
        if dropout {
            self.extra = (self.extra + 1).min(MOST_EXTRA);
            if std::mem::take(&mut self.lowered) { self.patience = (self.patience * 2.0).min(320.0); }
            self.calm = 0.0;
            return;
        }
        self.calm += secs;
        if self.extra > 0 && self.calm >= self.patience {
            (self.extra, self.calm, self.lowered) = (self.extra - 1, 0.0, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_grows_with_every_dropout_and_tries_less_ever_more_rarely() {
        let mut c = Cushion::new();
        c.played(0.1, true);
        assert_eq!((c.bursts(true), c.bursts(false)), (2, 4), "the start does not count");
        c.played(0.5, false);
        c.played(0.1, true);
        c.played(0.1, true);
        assert_eq!(c.bursts(true), 4);
        // This phone needs three: every attempt at two fails.
        let (mut dropouts, mut tenths) = (0, 0u32);
        while tenths < 6000 {
            let short = c.bursts(true) < 3;
            dropouts += u32::from(short);
            c.played(0.1, short);
            tenths += 1;
        }
        assert!((2..=6).contains(&dropouts), "{dropouts} in ten minutes");
        assert!(c.bursts(true) <= 3);
    }

    #[test]
    fn playback_pressure_never_inflates_a_new_monitor() {
        let mut c = Cushion::new();
        for _ in 0..6 { c.update(0.1, false, false, true); }
        assert_eq!(c.update(0.004, true, false, false), 2);
        for _ in 0..500 { assert_eq!(c.update(0.1, true, false, false), 2); }
        assert_eq!(c.update(0.1, true, false, true), 3);
        for _ in 0..63 { c.update(0.1, true, false, false); }
        assert_eq!(c.bursts(true), 2);
    }

    #[test]
    fn one_burst_only_after_stability_and_back_off_on_the_first_miss() {
        let mut c = Cushion::new();
        for _ in 0..50 { assert_eq!(c.update(0.1, true, true, false), 2); }
        for _ in 0..10 { c.update(0.1, true, true, false); }
        assert_eq!(c.bursts(true), 1);
        assert_eq!(c.update(0.1, true, true, true), 2);
        for _ in 0..1000 { assert_eq!(c.update(0.1, true, true, false), 2); }
    }

    #[test]
    fn intermittent_timestamps_and_rounded_device_capacities_do_not_oscillate() {
        let mut c = Cushion::new();
        for i in 0..500 { assert_eq!(c.update(0.1, true, i % 38 != 0, false), 2); }
        for _ in 0..56 { c.update(0.1, true, true, false); }
        assert_eq!(c.bursts(true), 1);
        assert_eq!(c.update(0.1, true, false, false), 2);
        for _ in 0..48 { assert_eq!(c.update(0.1, true, true, false), 2); }
        for _ in 0..6 { c.update(0.1, true, true, false); }
        assert_eq!(c.bursts(true), 1);
        c.rejected_single();
        for _ in 0..1000 { assert_eq!(c.update(0.1, true, true, false), 2); }
    }

    #[test]
    fn a_hopeless_phone_does_not_grow_without_end() {
        let mut c = Cushion::new();
        for _ in 0..1000 { c.played(0.1, true); }
        assert_eq!(c.bursts(true), LEAST + MOST_EXTRA);
    }
}
