//! The thermal governor: a phone that runs hot gives the frame back a notch at a time, and
//! gives each notch back when it cools (`system_stats::Probes.thermal_status`, which iOS and
//! Android both surface).
//!
//! A shader pack's phone runs the GPU flat out, and an iPhone throttles within minutes of
//! that: the first minute is smooth and then the frames collapse and stay collapsed. The
//! governor reads the device's thermal status each frame and, when it has been hot long
//! enough, steps the Dynamic Resolution target down (a notch of frames per second at a time),
//! then Far Detail a step, then the weather; when the device has been cool long enough, it
//! gives them back in the reverse order, one notch at a time. A computer never hears of it,
//! and neither does a High-tier phone.
//!
//! Nothing here touches the settings' own values: the game holds what the player picked and
//! applies the governor's steps beside them, so a notch taken now costs nothing once the
//! phone is cool.

use std::time::{Duration, Instant};

use horizon_client::system_stats::Tier;

/// The statuses that count as running hot (`thermal_name`: 2 moderate and up), and the one
/// that steps the world's detail down too.
const HOT: i32 = 2;
const SEVERE: i32 = 3;

/// How long at `HOT` or worse before the first step, and between steps.
const SUSTAIN: Duration = Duration::from_secs(5);
/// How long back at nominal before a step is given, and between the giving.
const COOL: Duration = Duration::from_secs(30);
/// No two steps closer than this, hot or cool.
const DEBOUNCE: Duration = Duration::from_secs(10);
/// Frames per second one step takes off the Dynamic Resolution target.
const NOTCH: u32 = 10;
/// The most the target loses: 60 fps's target loses at most a third.
const MAX_CUT: u32 = 20;

/// The governor's steps, as the game applies them: the target the frame is judged against is
/// the player's less [`Steps::target_cut`], Far Detail is [`Steps::far_detail`] below the
/// player's, and the weather is the player's until the governor takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Steps {
    /// Frames per second off the Dynamic Resolution target.
    pub target_cut: u32,
    /// How many steps Far Detail sits below the player's (Full, then Reduced, then Mobile).
    pub far_steps: u32,
    /// What to do with weather rendering: `Some(false)` clears it, `Some(true)` gives back
    /// what the player had, `None` leaves it as it is.
    pub weather: Option<bool>,
}

impl Steps {
    /// Far Detail `far_steps` below the player's `base`: Full, then Reduced, then Mobile.
    pub fn far_detail(
        self,
        base: horizon_client::graphics::FarDetail,
    ) -> horizon_client::graphics::FarDetail {
        use horizon_client::graphics::FarDetail;
        let mut detail = base;
        for _ in 0..self.far_steps {
            detail = match detail {
                FarDetail::Full => FarDetail::Reduced,
                _ => FarDetail::Mobile,
            };
        }
        detail
    }
}

/// The governor's own state: what it has taken so far, and since when the device has been
/// hot or cool enough to take or give the next.
pub struct ThermalGovernor {
    /// A phone of the Low or Mid tier only: a computer and a High-tier phone never run hot
    /// enough for the pack's own settings to be too much.
    on: bool,
    hot_since: Option<Instant>,
    cool_since: Option<Instant>,
    last_step: Option<Instant>,
    target_cut: u32,
    far_steps: u32,
    weather_taken: bool,
}

impl ThermalGovernor {
    /// This device's governor: on for a Low or Mid tier phone, nothing anywhere else.
    pub fn new() -> Self {
        Self::for_device(
            crate::PHONE && Tier::here().is_some_and(|tier| !matches!(tier, Tier::High)),
        )
    }

    /// A governor told whether its device is one the steps are for (the tests').
    pub fn for_device(on: bool) -> Self {
        Self {
            on,
            hot_since: None,
            cool_since: None,
            last_step: None,
            target_cut: 0,
            far_steps: 0,
            weather_taken: false,
        }
    }

    /// One frame: the device's thermal status (`SystemSample.thermal_status`), and when this
    /// frame is. Answers the steps to apply when one is due, `None` when nothing changes.
    pub fn observe(&mut self, status: Option<i32>, now: Instant) -> Option<Steps> {
        if !self.on {
            return None;
        }
        let status = status?;
        // One change at a time, however fast the status moves.
        if self
            .last_step
            .is_some_and(|at| now.duration_since(at) < DEBOUNCE)
        {
            return None;
        }
        if status >= HOT {
            self.cool_since = None;
            let since = self.hot_since.get_or_insert(now);
            if now.duration_since(*since) < SUSTAIN {
                return None;
            }
            // A step at a time: the target first, then Far Detail, then the weather — and at
            // `SEVERE` two at once, the device is already shedding what it can't keep.
            self.hot_since = Some(now);
            self.last_step = Some(now);
            let mut steps = 1 + u32::from(status >= SEVERE);
            let mut weather = None;
            while steps > 0 {
                steps -= 1;
                if self.target_cut < MAX_CUT {
                    self.target_cut += NOTCH;
                } else if self.far_steps < 2 {
                    self.far_steps += 1;
                } else if !self.weather_taken {
                    self.weather_taken = true;
                    weather = Some(false);
                } else {
                    // Everything is already at the floor: nothing to take this round.
                    self.last_step = None;
                }
            }
            return Some(Steps {
                target_cut: self.target_cut,
                far_steps: self.far_steps,
                weather,
            });
        }
        // Nominal or light: hold the steps for a while — a dip under load isn't cool — then
        // give them back one notch at a time, the levers in reverse.
        self.hot_since = None;
        let since = self.cool_since.get_or_insert(now);
        if now.duration_since(*since) < COOL {
            return None;
        }
        self.cool_since = Some(now);
        if self.target_cut > 0 {
            self.target_cut = self.target_cut.saturating_sub(NOTCH);
            self.last_step = Some(now);
            return Some(Steps {
                target_cut: self.target_cut,
                far_steps: self.far_steps,
                weather: None,
            });
        }
        if self.far_steps > 0 {
            self.far_steps -= 1;
            self.last_step = Some(now);
            return Some(Steps {
                target_cut: 0,
                far_steps: self.far_steps,
                weather: None,
            });
        }
        if self.weather_taken {
            self.weather_taken = false;
            self.last_step = Some(now);
            return Some(Steps {
                target_cut: 0,
                far_steps: 0,
                weather: Some(true),
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::graphics::FarDetail;

    fn at(seconds: u64) -> Instant {
        Instant::now() + Duration::from_secs(seconds)
    }

    #[test]
    fn a_hot_phone_gives_the_target_a_notch_at_a_time() {
        let mut g = ThermalGovernor::for_device(true);
        let start = Instant::now();
        // Serious from the start: nothing for 5 s, then a notch, and no more for 10 s.
        assert_eq!(g.observe(Some(HOT), start), None);
        assert_eq!(
            g.observe(Some(HOT), start + SUSTAIN).map(|s| s.target_cut),
            Some(NOTCH)
        );
        assert_eq!(
            g.observe(Some(HOT), start + SUSTAIN + Duration::from_secs(1)),
            None
        );
        assert_eq!(
            g.observe(Some(HOT), start + SUSTAIN + DEBOUNCE)
                .map(|s| s.target_cut),
            Some(2 * NOTCH)
        );
        // The most it takes of the target is two notches; a third round steps Far Detail.
        assert_eq!(
            g.observe(Some(HOT), start + SUSTAIN + 2 * DEBOUNCE)
                .map(|s| s.far_steps),
            Some(1)
        );
    }

    #[test]
    fn severe_steps_far_detail_and_the_weather_too() {
        let mut g = ThermalGovernor::for_device(true);
        let start = Instant::now();
        // Severe at once: the target's notch and a Far Detail step in one round.
        // Severe takes two notches at once: both go to the target while it has room.
        let steps = g.observe(Some(SEVERE), start + SUSTAIN).unwrap();
        assert_eq!(steps.target_cut, 2 * NOTCH);
        assert_eq!(steps.far_steps, 0);
        // The next round: Far Detail's two steps.
        let steps = g.observe(Some(SEVERE), start + SUSTAIN + DEBOUNCE).unwrap();
        assert_eq!(steps.far_steps, 2);
        // The one after: the weather goes, and nothing is left.
        let steps = g
            .observe(Some(SEVERE), start + SUSTAIN + 2 * DEBOUNCE)
            .unwrap();
        assert_eq!(steps.weather, Some(false));
    }

    #[test]
    fn a_cool_phone_gives_the_steps_back_in_reverse() {
        let mut g = ThermalGovernor::for_device(true);
        let start = Instant::now();
        let mut now = start;
        // Run it to the floor: two notches, two Far Detail steps, the weather.
        for round in 0..4u32 {
            now = start + SUSTAIN + round * DEBOUNCE;
            g.observe(Some(SEVERE), now).unwrap();
        }
        now += DEBOUNCE;
        // Thirty seconds cool, then a lever comes back each round: the target first, then
        // Far Detail, then the weather.
        assert_eq!(g.observe(Some(0), now), None);
        now += COOL;
        assert_eq!(g.observe(Some(0), now).unwrap().target_cut, NOTCH);
        now += DEBOUNCE;
        assert_eq!(g.observe(Some(0), now).unwrap().target_cut, 0);
        now += DEBOUNCE;
        assert_eq!(g.observe(Some(0), now).unwrap().far_steps, 1);
        now += DEBOUNCE;
        assert_eq!(g.observe(Some(0), now).unwrap().far_steps, 0);
        now += DEBOUNCE;
        assert_eq!(g.observe(Some(0), now).unwrap().weather, Some(true));
        // Nothing left: no more answers.
        now += DEBOUNCE;
        assert_eq!(g.observe(Some(0), now), None);
        // Far Detail maps the steps onto the player's own.
        assert_eq!(
            Steps {
                target_cut: 0,
                far_steps: 2,
                weather: None
            }
            .far_detail(FarDetail::Full),
            FarDetail::Mobile
        );
        assert_eq!(
            Steps {
                target_cut: 0,
                far_steps: 1,
                weather: None
            }
            .far_detail(FarDetail::Reduced),
            FarDetail::Mobile
        );
        assert_eq!(
            Steps {
                target_cut: 0,
                far_steps: 0,
                weather: None
            }
            .far_detail(FarDetail::Mobile),
            FarDetail::Mobile
        );
    }

    #[test]
    fn a_dip_below_hot_does_not_give_the_steps_back() {
        let mut g = ThermalGovernor::for_device(true);
        let start = Instant::now();
        g.observe(Some(HOT), start + SUSTAIN).unwrap();
        // One light frame: the cool clock starts over, nothing comes back.
        assert_eq!(g.observe(Some(1), start + SUSTAIN + DEBOUNCE), None);
        assert_eq!(
            g.observe(Some(1), start + SUSTAIN + DEBOUNCE + COOL)
                .map(|s| s.target_cut),
            Some(0)
        );
    }

    #[test]
    fn nothing_happens_where_the_governor_is_off() {
        let mut g = ThermalGovernor::for_device(false);
        let start = Instant::now();
        for second in 0..120u64 {
            assert_eq!(
                g.observe(Some(SEVERE), start + Duration::from_secs(second)),
                None
            );
        }
        assert_eq!(g.observe(None, start), None);
    }
}
