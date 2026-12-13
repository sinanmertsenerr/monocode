//! Winter chores run on the snow clock. Positions are derived from the current
//! composer width so a resize never leaves a sprite or a throw off its route.
use super::{Rng, SnowSimulation, lerp, smoothstep};

mod paint;

const MIN_WIDTH: f32 = 300.;
const HOME: f32 = 66.;
const BLADE: f32 = 21.;
const SWEEP: f32 = 54.;
// Blade limits include the outer pines and a margin for the snowbank slope.
const OUTER: f32 = 16.;
const CABIN_EDGE: f32 = 110.;
// Watch the scenery inside the blade limits, away from the refill slopes.
const CABIN_TRIGGER: f32 = 2.5;
const PINES_EDGE: f32 = 62.;
const MAX_TRIPS_WITHOUT_SKIS: u8 = 2;
// Leave room to collect snow between the cabin and the runway in split panes.
fn runway(width: f32) -> f32 {
    (width - 260.).clamp(40., 96.)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Left,
    Right,
    Center,
    Ski,
    Stroll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leg {
    Home,
    Out,
    Push,
    Throw,
    Spread,
    Back,
}

pub(super) struct Winter {
    rng: Rng,
    mascot: Option<(usize, u32)>,
    busy: bool,
    route: Route,
    leg: Leg,
    progress: f32,
    wait: f32,
    // Cross-sectional area in px², independent of the simulation bin width.
    load: f32,
    ski_next: bool,
    trips_without_skis: u8,
}

impl Winter {
    pub(super) fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed ^ 0x19ac_6f43);
        Self {
            wait: rng.range(12., 25.),
            rng,
            mascot: None,
            busy: false,
            route: Route::Stroll,
            leg: Leg::Home,
            progress: 0.,
            load: 0.,
            ski_next: false,
            trips_without_skis: MAX_TRIPS_WITHOUT_SKIS,
        }
    }

    pub(super) fn configure(&mut self, mascot: Option<(usize, u32)>, busy: bool) {
        self.mascot = mascot;
        // Receiving a turn wakes the mascot without restarting a chore.
        if busy && !self.busy && self.leg == Leg::Home {
            self.wait = 0.;
        }
        if !busy && self.busy && self.leg == Leg::Home && !self.ski_next {
            self.wait = self.rng.range(35., 75.);
        }
        self.busy = busy;
    }

    fn direction(&self) -> f32 {
        if self.route == Route::Left { -1. } else { 1. }
    }

    fn target(&self, width: f32) -> f32 {
        match self.route {
            Route::Left => OUTER + BLADE,
            Route::Right => width - OUTER - BLADE,
            Route::Center => width * 0.5 - runway(width) * 0.5 - BLADE - 12.,
            Route::Stroll | Route::Ski => width - 72.,
        }
    }

    fn segment(&self, width: f32) -> (f32, f32) {
        let end = self.target(width);
        let start = match self.route {
            Route::Left => CABIN_EDGE + BLADE,
            Route::Right => width - PINES_EDGE - BLADE,
            Route::Center => (end - SWEEP).max(HOME),
            _ => end,
        };
        let spread_end = width * 0.5 + runway(width) * 0.5 - BLADE;
        match self.leg {
            Leg::Home => (HOME, HOME),
            Leg::Out => (HOME, start),
            Leg::Push => (start, end),
            Leg::Throw => (end, end),
            Leg::Spread => (end, spread_end),
            Leg::Back if self.route == Route::Center && self.ski_next => (spread_end, HOME),
            Leg::Back => (end, HOME),
        }
    }

    fn x(&self, width: f32) -> f32 {
        let (a, b) = self.segment(width);
        lerp(a, b, smoothstep(0., 1., self.progress))
    }

    fn duration(&self, width: f32) -> f32 {
        let (a, b) = self.segment(width);
        match self.leg {
            Leg::Throw => 1.,
            Leg::Spread => 1.65,
            Leg::Push => 1.3,
            _ if self.route == Route::Ski => ((b - a).abs() / 175.).clamp(1.6, 6.),
            _ => ((b - a).abs() / 102.).clamp(0.8, 9.),
        }
    }

    fn choose_route(&mut self, sim: &SnowSimulation) -> Route {
        // On a clear doorstep, start on skis and bound the wait even after Send shakes the
        // drift nearly bare. The center route still gets its immediate lap.
        if std::mem::take(&mut self.ski_next) || self.trips_without_skis >= MAX_TRIPS_WITHOUT_SKIS {
            self.trips_without_skis = 0;
            return Route::Ski;
        }
        self.trips_without_skis += 1;
        let width = sim.cap_width;
        let left = peak(sim, OUTER, CABIN_EDGE);
        let right = peak(sim, width - PINES_EDGE, width - OUTER);
        if left.max(right) >= 4. {
            return if left >= right {
                Route::Left
            } else {
                Route::Right
            };
        }
        let fill = sim.fill_ratio();
        if fill < 0.22 {
            return if self.route == Route::Stroll {
                self.trips_without_skis = 0;
                Route::Ski
            } else {
                Route::Stroll
            };
        }
        // Favor the snowier edge. A freshly cleared strip is a poor
        // place to shovel again, even if the rest of the cap is full.
        let takeoff = (width - runway(width)) * 0.5 - 12.;
        if self.rng.next_f32() < 0.24 && sim.drift_at(takeoff - 15.) > 1. {
            return Route::Center;
        }
        if left.max(right) < 1. {
            Route::Stroll
        } else if self.rng.range(0., left + right) < left {
            Route::Left
        } else {
            Route::Right
        }
    }

    pub(super) fn step(&mut self, dt: f32, sim: &mut SnowSimulation) {
        let width = sim.cap_width;
        if self.mascot.is_none() || width < MIN_WIDTH {
            return;
        }
        if self.leg == Leg::Home {
            // Finish ongoing trips, but don't let an idle timer or a ski lap
            // delay clearing the cabin and the three nearby trees.
            if peak(sim, 20., 104.) >= CABIN_TRIGGER {
                // Leave a queued ski lap intact for the next clear departure.
                self.trips_without_skis = (self.trips_without_skis + 1).min(MAX_TRIPS_WITHOUT_SKIS);
                self.route = Route::Left;
            } else {
                self.wait -= dt;
                if self.wait > 0. {
                    return;
                }
                self.route = self.choose_route(sim);
            }
            self.leg = Leg::Out;
        }

        let old_x = self.x(width);
        self.progress = (self.progress + dt / self.duration(width)).min(1.);
        let new_x = self.x(width);
        match self.leg {
            Leg::Push => {
                let offset = BLADE * self.direction();
                self.load += sweep(sim, old_x + offset, new_x + offset, self.route);
            }
            Leg::Spread => {
                let left = width * 0.5 - runway(width) * 0.5;
                let from = (old_x + BLADE).max(left);
                let to = (new_x + BLADE).max(left);
                if to > from {
                    let fraction = ((to - from) / (left + runway(width) - from)).clamp(0., 1.);
                    let area = self.load * fraction;
                    self.load -= area;
                    spread(sim, to, area);
                }
            }
            _ => {}
        }
        if self.progress < 1. {
            return;
        }
        self.progress = 0.;
        self.leg = match self.leg {
            Leg::Out if matches!(self.route, Route::Stroll | Route::Ski) => Leg::Back,
            Leg::Out => Leg::Push,
            Leg::Push if self.load < 1. => Leg::Back,
            Leg::Push => Leg::Throw,
            Leg::Throw if self.route == Route::Center => Leg::Spread,
            Leg::Throw => Leg::Back,
            Leg::Spread => {
                self.ski_next = true;
                Leg::Back
            }
            Leg::Back => {
                self.load = 0.;
                self.wait = if self.ski_next || self.busy {
                    self.rng.range(0.55, 1.4)
                } else {
                    self.rng.range(35., 75.)
                };
                Leg::Home
            }
            Leg::Home => unreachable!(),
        };
    }
}

fn peak(sim: &SnowSimulation, a: f32, b: f32) -> f32 {
    let dx = sim.bin_w();
    sim.drift[(a / dx).ceil() as usize..(b / dx).ceil() as usize]
        .iter()
        .copied()
        .fold(0., f32::max)
}

// Sweep every crossed bin, including at low frame rates.
fn sweep(sim: &mut SnowSimulation, a: f32, b: f32, route: Route) -> f32 {
    let dx = sim.bin_w();
    // On the way past the cabin the back of the blade catches snow
    // that slid into the cleared strip during the last physics step.
    let a = if route == Route::Left {
        (a + 8.).min(CABIN_EDGE)
    } else {
        a
    };
    let start = ((a.min(b) / dx).ceil() as usize).min(sim.drift.len());
    let end = ((a.max(b) / dx).ceil() as usize).min(sim.drift.len());
    let mut area = 0.;
    // Even a full 16px bank must fall below the cabin trigger in one pass.
    let fraction = if route == Route::Left { 0.92 } else { 0.84 };
    for h in &mut sim.drift[start..end] {
        let removed = (*h - 0.8).max(0.) * fraction;
        *h -= removed;
        area += removed * dx;
    }
    area
}

// Level the new trail as the blade advances. Saturated bins cannot grow
// beyond the natural cap; excess powder falls away.
fn spread(sim: &mut SnowSimulation, x: f32, area: f32) {
    let dx = sim.bin_w();
    let i = (x / dx).round() as usize;
    let span = i - 1..=i + 1;
    let mean = (sim.drift[span.clone()].iter().sum::<f32>() + area / dx) / 3.;
    for j in span {
        sim.drift[j] = mean.min(sim.cap[j]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1. / 30.;
    const CRAB: Option<(usize, u32)> = Some((5, 0x39c363));

    fn advance_to(winter: &mut Winter, sim: &mut SnowSimulation, leg: Leg) {
        for _ in 0..3000 {
            winter.step(DT, sim);
            if winter.leg == leg {
                return;
            }
        }
        panic!("never reached {leg:?} on {:?}", winter.route);
    }

    #[test]
    fn skiing_is_reachable_even_when_sending_messages_keeps_removing_snow() {
        let mut sim = SnowSimulation::new(1, 12.);
        let mut winter = Winter::new(2);
        winter.configure(CRAB, true);
        let mut missed = 0;
        for trip in 0..12 {
            sim.shake(false);
            advance_to(&mut winter, &mut sim, Leg::Out);
            if trip == 0 {
                assert_eq!(winter.route, Route::Ski);
            }
            if winter.route == Route::Ski {
                missed = 0;
            } else {
                missed += 1;
            }
            assert!(missed <= MAX_TRIPS_WITHOUT_SKIS);
            advance_to(&mut winter, &mut sim, Leg::Home);
        }
    }

    #[test]
    fn idle_visits_are_spaced_and_busy_changes_do_not_restart_a_trip() {
        let mut sim = SnowSimulation::new(1, 12.);
        let mut winter = Winter::new(12);
        winter.configure(CRAB, false);
        assert!((12.0..=25.).contains(&winter.wait));
        advance_to(&mut winter, &mut sim, Leg::Out);
        let position = (winter.route, winter.leg, winter.progress);
        winter.configure(CRAB, true);
        assert_eq!(position, (winter.route, winter.leg, winter.progress));
        winter.configure(CRAB, false);
        advance_to(&mut winter, &mut sim, Leg::Home);
        if winter.ski_next {
            advance_to(&mut winter, &mut sim, Leg::Out);
            advance_to(&mut winter, &mut sim, Leg::Home);
        }
        assert!((35.0..=75.).contains(&winter.wait));
        winter.configure(CRAB, true);
        winter.step(DT, &mut sim);
        assert_eq!(winter.leg, Leg::Out);
    }

    #[test]
    fn powder_moves_into_the_middle_before_fetching_skis() {
        for width in [300., 680., 1800.] {
            let mut sim = SnowSimulation::new(42, 12.);
            sim.ensure_width(width);
            for (h, cap) in sim.drift.iter_mut().zip(&sim.cap) {
                *h = cap.min(3.);
            }
            // Leave the doorstep below the priority threshold.
            sweep(&mut sim, CABIN_EDGE, OUTER, Route::Left);
            let mut winter = Winter::new(42);
            winter.configure(CRAB, true);
            winter.route = Route::Center;
            winter.leg = Leg::Push;
            let total = sim.drift.iter().sum::<f32>();
            advance_to(&mut winter, &mut sim, Leg::Throw);
            assert!(winter.load > 1.);
            assert!(sim.drift.iter().sum::<f32>() < total);
            advance_to(&mut winter, &mut sim, Leg::Spread);
            advance_to(&mut winter, &mut sim, Leg::Back);
            assert!(sim.drift_at(width * 0.5) > 3.);
            assert!(sim.drift.iter().sum::<f32>() <= total + 0.01);
            assert!(
                sim.drift
                    .iter()
                    .zip(&sim.cap)
                    .all(|(h, cap)| *h >= 0. && h <= cap)
            );
            advance_to(&mut winter, &mut sim, Leg::Home);
            advance_to(&mut winter, &mut sim, Leg::Out);
            assert_eq!(winter.route, Route::Ski);
            advance_to(&mut winter, &mut sim, Leg::Home);
            assert!(!winter.ski_next);
        }
    }

    #[test]
    fn cabin_wakes_idle_mascot_before_skis_or_deeper_right_bank() {
        for (width, x) in [(300., 24.), (680., HOME), (1800., 96.)] {
            let mut sim = SnowSimulation::new(8, 12.);
            sim.ensure_width(width);
            sim.drift.fill(0.);
            let bin = (x / sim.bin_w()).round() as usize;
            let right = ((width - 32.) / sim.bin_w()).round() as usize;
            sim.drift[right] = 9.;
            sim.drift[bin] = CABIN_TRIGGER - 0.1;
            let mut winter = Winter::new(8);
            winter.configure(CRAB, false);
            winter.wait = 75.;
            winter.step(DT, &mut sim);
            assert_eq!(winter.leg, Leg::Home);
            sim.drift[bin] = CABIN_TRIGGER;
            winter.step(DT, &mut sim);
            assert_eq!((winter.leg, winter.route), (Leg::Out, Route::Left));
            advance_to(&mut winter, &mut sim, Leg::Home);
            assert!(sim.drift[bin] < 1.);
            assert_eq!(sim.drift[right], 9.);
            winter.step(DT, &mut sim);
            assert_eq!(winter.leg, Leg::Home);
        }
    }

    #[test]
    fn deep_cabin_bank_delays_but_does_not_cancel_queued_ski_lap() {
        let mut sim = SnowSimulation::new(8, 12.);
        sim.drift.fill(16.);
        let mut winter = Winter::new(8);
        winter.configure(CRAB, true);
        winter.trips_without_skis = 0;
        winter.ski_next = true;
        winter.step(DT, &mut sim);
        assert_eq!(winter.route, Route::Left);
        advance_to(&mut winter, &mut sim, Leg::Back);
        assert_eq!(winter.x(sim.cap_width), winter.target(sim.cap_width));
        advance_to(&mut winter, &mut sim, Leg::Home);
        assert!(peak(&sim, 20., 104.) < CABIN_TRIGGER);
        advance_to(&mut winter, &mut sim, Leg::Out);
        assert_eq!(winter.route, Route::Ski);
    }

    #[test]
    fn snowfall_clears_the_doorstep_without_trapping_the_mascot_at_home() {
        for width in [300., 680., 1800.] {
            let sky = super::super::SkyGeometry::strip(width, 84.);
            let mut sim = SnowSimulation::new(8, 12.);
            sim.ensure_width(width);
            let mut winter = Winter::new(8);
            winter.configure(CRAB, true);
            let mut skied = false;
            for frame in 0..900 {
                sim.step(DT, sky);
                winter.step(DT, &mut sim);
                if frame == 0 {
                    assert_eq!(winter.route, Route::Left);
                }
                if frame == 90 {
                    assert!(sim.drift_at(HOME) < CABIN_TRIGGER);
                }
                skied |= winter.route == Route::Ski;
            }
            assert!(skied, "mascot stuck clearing at width {width}");
        }
    }

    #[test]
    fn isolated_bank_at_last_pine_gets_cleared_before_center_work() {
        let mut sim = SnowSimulation::new(8, 12.);
        sim.drift.fill(0.);
        let dx = sim.bin_w();
        for (i, height) in sim.drift.iter_mut().enumerate() {
            if (60.0..104.0).contains(&(i as f32 * dx)) {
                *height = 8.;
            }
        }
        let mut winter = Winter::new(8);
        winter.configure(CRAB, true);
        winter.trips_without_skis = 0;
        advance_to(&mut winter, &mut sim, Leg::Out);
        assert_eq!(winter.route, Route::Left);
        advance_to(&mut winter, &mut sim, Leg::Throw);
        for x in [HOME, 83., 96.] {
            assert!(sim.drift_at(x) < 3.);
        }
    }

    #[test]
    fn either_edge_can_be_cleared_without_depositing_in_the_middle() {
        for route in [Route::Left, Route::Right] {
            let mut sim = SnowSimulation::new(8, 12.);
            let mut winter = Winter::new(8);
            winter.configure(CRAB, true);
            winter.route = route;
            winter.leg = Leg::Push;
            let x = if route == Route::Left {
                50.
            } else {
                sim.cap_width - 50.
            };
            let before = sim.drift_at(x);
            let center = sim.drift_at(sim.cap_width * 0.5);
            advance_to(&mut winter, &mut sim, Leg::Throw);
            assert!(sim.drift_at(x) < before);
            advance_to(&mut winter, &mut sim, Leg::Home);
            assert_eq!(sim.drift_at(sim.cap_width * 0.5), center);
            assert!(!winter.ski_next);
        }
    }

    #[test]
    fn disabled_or_too_narrow_does_not_touch_the_drift() {
        let mut sim = SnowSimulation::new(7, 12.);
        let mut winter = Winter::new(7);
        for (mascot, width) in [(None, 680.), (CRAB, 240.)] {
            sim.ensure_width(width);
            winter.configure(mascot, true);
            let before = sim.drift.clone();
            for _ in 0..500 {
                winter.step(DT, &mut sim);
            }
            assert_eq!(winter.leg, Leg::Home);
            assert_eq!(before, sim.drift);
        }
    }
}
