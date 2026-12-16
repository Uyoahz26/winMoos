//! Pure per-axis wheel smoothing. No hooks, Windows types, or growing position.
//!
//! The caller owns enable/bypass decisions, per-application overrides, horizontal
//! routing and inversion. `Axis` consumes already-routed signed wheel units (120
//! units per conventional notch); it deliberately does not interpret those UI
//! policy flags. Call `reset` when disabling or changing the routed application.
//!
//! A critically damped residual and a bounded un-emitted target replace an
//! indefinitely accumulated position. Integer output uses signed truncation.
//! With acceleration off, no reversal and no pending-cap clipping, each fully
//! drained burst conserves its speed-scaled displacement to less than one unit.
//! Final output can be smaller than `min_delta`: this deliberate legacy-sized
//! final event conserves the integer target instead of silently losing it.

use crate::config::Config;
use std::time::{Duration, Instant};

const NOTCH_UNITS: f64 = 120.0;
const BUCKET_MS: u64 = 10;
const BUCKET_COUNT: usize = 20;
const WINDOW_MS: u64 = BUCKET_MS * BUCKET_COUNT as u64;
const WINDOW_SECONDS: f64 = WINDOW_MS as f64 / 1000.0;
const UNITS_PER_RATE: f64 = NOTCH_UNITS * WINDOW_SECONDS;
// More than enough to saturate every validated acceleration curve. A fixed
// per-bucket cap also makes a flood of same-timestamp inputs numerically bounded.
const MAX_BUCKET_UNITS: f64 = 48_000.0;

#[derive(Debug, Clone)]
struct RateWindow {
    buckets: [f64; BUCKET_COUNT],
    index: usize,
    bucket_start: Option<Instant>,
    total: f64,
}

impl Default for RateWindow {
    fn default() -> Self {
        Self {
            buckets: [0.0; BUCKET_COUNT],
            index: 0,
            bucket_start: None,
            total: 0.0,
        }
    }
}

impl RateWindow {
    fn advance(&mut self, now: Instant) {
        let Some(start) = self.bucket_start else {
            self.bucket_start = Some(now);
            return;
        };
        let elapsed = now.saturating_duration_since(start);
        let steps = elapsed.as_millis() / BUCKET_MS as u128;
        if steps == 0 {
            return;
        }
        if steps >= BUCKET_COUNT as u128 {
            *self = Self::default();
            self.bucket_start = Some(now);
            return;
        }
        for _ in 0..steps as usize {
            self.index = (self.index + 1) % BUCKET_COUNT;
            self.buckets[self.index] = 0.0;
        }
        self.bucket_start = Some(start + Duration::from_millis(steps as u64 * BUCKET_MS));
        self.total = self.buckets.iter().sum();
    }

    fn add(&mut self, units: f64) {
        let old = self.buckets[self.index];
        let new = (old + units).min(MAX_BUCKET_UNITS);
        self.buckets[self.index] = new;
        self.total = (self.total + new - old).clamp(0.0, MAX_BUCKET_UNITS * BUCKET_COUNT as f64);
    }

    fn rate(&self) -> f64 {
        self.total / UNITS_PER_RATE
    }
}

/// Monotonic bounded acceleration curve, in 120-unit notches/second. Invalid
/// configuration, non-finite/negative rates and disabled acceleration give 1.
pub fn gain_for(rate: f64, c: &Config) -> f64 {
    if !rate.is_finite() || rate < 0.0 || c.validate().is_err() {
        return 1.0;
    }
    gain_unchecked(rate, c)
}

fn gain_unchecked(rate: f64, c: &Config) -> f64 {
    if !c.accel_enabled {
        return 1.0;
    }
    let t = ((rate - c.accel_min_rate) / (c.accel_max_rate - c.accel_min_rate)).clamp(0.0, 1.0);
    1.0 + (c.accel_max_gain - 1.0) * t.powf(c.accel_gamma)
}

// Integrate gain over *units*, not events. Splitting a packet into smaller
// packets in the same rate bucket therefore gives the same target displacement.
// The fixed 200 ms denominator also avoids unstable inter-event reciprocals.
fn accelerated_units(start: f64, units: f64, c: &Config) -> f64 {
    if !c.accel_enabled || units <= 0.0 {
        return units;
    }
    let low = c.accel_min_rate * UNITS_PER_RATE;
    let high = c.accel_max_rate * UNITS_PER_RATE;
    let width = high - low;
    let end = start + units;
    // Avoid subtracting nearly equal primitives for saturated/tiny packets.
    if start >= high {
        return units * c.accel_max_gain;
    }
    if end <= low {
        return units;
    }
    let ramp_start = start.max(low);
    let ramp_end = end.min(high);
    let ramp = if ramp_end > ramp_start {
        let power = c.accel_gamma + 1.0;
        width / power
            * (((ramp_end - low) / width).powf(power) - ((ramp_start - low) / width).powf(power))
    } else {
        0.0
    };
    let saturated = (end - high).max(0.0);
    (units + (c.accel_max_gain - 1.0) * (ramp + saturated)).clamp(units, units * c.accel_max_gain)
}

#[derive(Debug, Clone)]
pub struct Axis {
    // Total target displacement not yet emitted, including the smooth residual.
    pending: f64,
    remaining: f64,
    velocity: f64,
    direction: i8,
    first_notch_left: f64,
    last_input: Option<Instant>,
    rate_last_input: Option<Instant>,
    last_step: Option<Instant>,
    last_emit: Option<Instant>,
    window: RateWindow,
    input_rate: f64,
    applied_gain: f64,
}

impl Default for Axis {
    fn default() -> Self {
        Self {
            pending: 0.0,
            remaining: 0.0,
            velocity: 0.0,
            direction: 0,
            first_notch_left: NOTCH_UNITS,
            last_input: None,
            rate_last_input: None,
            last_step: None,
            last_emit: None,
            window: RateWindow::default(),
            input_rate: 0.0,
            applied_gain: 1.0,
        }
    }
}

impl Axis {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn active(&self) -> bool {
        self.last_input.is_some()
    }

    /// Recent absolute wheel units / 120 / 0.2 seconds. Refreshed by push/tick.
    pub fn rate(&self) -> f64 {
        self.input_rate
    }

    /// Instantaneous curve gain after the last packet (first notch is unity).
    /// Actual displacement integrates the curve throughout a packet.
    pub fn gain(&self) -> f64 {
        self.applied_gain
    }

    /// Add a signed packet. Non-finite inputs, invalid configuration, or a
    /// backwards timestamp reset safely without adding a target. Zero is a no-op.
    /// Reversals discard the old direction's unfinished tail. A new packet after
    /// an unserviced tail deadline discards that stale tail rather than replaying
    /// it late; normal conservation assumes the caller continues calling tick.
    pub fn push(&mut self, delta: f64, at: Instant, config: &Config) {
        if !delta.is_finite() || config.validate().is_err() || self.is_backwards(at) {
            self.reset();
            return;
        }
        if delta == 0.0 {
            return;
        }
        let direction = if delta > 0.0 { 1 } else { -1 };
        if self.direction != 0 && self.direction != direction {
            self.clear_motion();
        }
        if self
            .last_input
            .map(|last| {
                at.saturating_duration_since(last)
                    >= Duration::from_millis(config.max_tail_ms as u64)
            })
            .unwrap_or(false)
        {
            self.clear_motion();
        }
        if self
            .rate_last_input
            .map(|last| at.saturating_duration_since(last) >= Duration::from_millis(WINDOW_MS))
            .unwrap_or(false)
        {
            self.clear_rate();
        }
        self.bound_state(config);
        self.advance_filter(at, config);
        self.window.advance(at);

        let units = delta.abs().min(config.max_pending_units);
        let free = units.min(self.first_notch_left);
        self.first_notch_left = (self.first_notch_left - free).max(0.0);
        let weighted = free + accelerated_units(self.window.total + free, units - free, config);
        self.window.add(units);
        self.input_rate = self.window.rate();
        self.applied_gain = if free >= units {
            1.0
        } else {
            gain_unchecked(self.input_rate, config)
        };

        let new_pending = (self.pending + direction as f64 * weighted * config.speed_mul)
            .clamp(-config.max_pending_units, config.max_pending_units);
        self.remaining += new_pending - self.pending;
        self.pending = new_pending;
        self.direction = direction;
        self.last_input = Some(at);
        self.rate_last_input = Some(at);
        self.last_step = Some(at);
        // The first output waits for the configured interval as well.
        if self.last_emit.is_none() {
            self.last_emit = Some(at);
        }
        self.bound_state(config);
    }

    /// Advance with the exact critically damped solution, then quantize. Calls
    /// may be more frequent than min_interval_ms; only emitted events are gated.
    /// The last interval before max_tail_ms flushes all integer displacement,
    /// including an output smaller than min_delta. If servicing is late, the
    /// first tick after the deadline performs that final flush and deactivates.
    pub fn tick(&mut self, now: Instant, config: &Config) -> i32 {
        if config.validate().is_err() || self.is_backwards(now) {
            self.reset();
            return 0;
        }
        self.refresh_rate(now, config);
        let Some(last_input) = self.last_input else {
            self.last_step = Some(now);
            return 0;
        };
        self.bound_state(config);
        self.advance_filter(now, config);
        let interval = Duration::from_millis(config.min_interval_ms as u64);
        let tail = Duration::from_millis(config.max_tail_ms as u64);
        let age = now.saturating_duration_since(last_input);
        let finishing = age >= tail.saturating_sub(interval)
            || (self.remaining.abs() <= 1e-8 && self.velocity.abs() <= 1e-6);
        if finishing {
            self.remaining = 0.0;
            self.velocity = 0.0;
        }
        let ready = self.pending - self.remaining;
        let integer = quantize(ready, finishing);
        if finishing && integer == 0 {
            self.finish_motion();
            return 0;
        }
        let interval_ready = self
            .last_emit
            .map(|last| now.saturating_duration_since(last) >= interval)
            .unwrap_or(true);
        if !interval_ready || integer == 0 || (!finishing && integer.abs() < config.min_delta) {
            return 0;
        }
        self.pending -= integer as f64;
        self.last_emit = Some(now);
        if finishing {
            self.finish_motion();
        }
        integer
    }

    fn is_backwards(&self, at: Instant) -> bool {
        self.last_step.map(|last| at < last).unwrap_or(false)
            || self.last_emit.map(|last| at < last).unwrap_or(false)
    }

    fn refresh_rate(&mut self, now: Instant, config: &Config) {
        self.window.advance(now);
        if self
            .rate_last_input
            .map(|last| now.saturating_duration_since(last) >= Duration::from_millis(WINDOW_MS))
            .unwrap_or(false)
        {
            self.clear_rate();
        } else {
            self.input_rate = self.window.rate();
            self.applied_gain = self
                .applied_gain
                .min(gain_unchecked(self.input_rate, config));
        }
    }

    fn clear_rate(&mut self) {
        self.window = RateWindow::default();
        self.rate_last_input = None;
        self.first_notch_left = NOTCH_UNITS;
        self.input_rate = 0.0;
        self.applied_gain = 1.0;
    }

    fn finish_motion(&mut self) {
        // Acceleration history is independent of smoothing. In particular, a
        // short smooth time must not make each rapid notch a new first notch.
        self.pending = 0.0;
        self.remaining = 0.0;
        self.velocity = 0.0;
        self.last_input = None;
    }

    fn clear_motion(&mut self) {
        // Do not allow a reversal/new burst to evade inter-output spacing.
        let last_emit = self.last_emit;
        self.reset();
        self.last_emit = last_emit;
    }

    fn bound_state(&mut self, config: &Config) {
        self.pending = self
            .pending
            .clamp(-config.max_pending_units, config.max_pending_units);
        self.remaining = if self.pending >= 0.0 {
            self.remaining.clamp(0.0, self.pending)
        } else {
            self.remaining.clamp(self.pending, 0.0)
        };
        if self.remaining == 0.0 {
            self.velocity = 0.0;
        }
    }

    fn advance_filter(&mut self, now: Instant, config: &Config) {
        let Some(last) = self.last_step.replace(now) else {
            return;
        };
        let seconds = now.saturating_duration_since(last).as_secs_f64();
        if seconds == 0.0 || self.remaining == 0.0 {
            return;
        }
        let omega = 2000.0 / config.smooth_time_ms;
        let x = omega * seconds;
        // Avoid overflow in intermediate polynomial terms for arbitrarily late
        // ticks; at 80 time constants their true residual is negligible anyway.
        if x >= 80.0 {
            self.remaining = 0.0;
            self.velocity = 0.0;
            return;
        }
        let helper = omega * self.remaining - self.velocity;
        let decay = (-x).exp();
        let next = (self.remaining + helper * seconds) * decay;
        let velocity = (self.velocity + omega * helper * seconds) * decay;
        // Changing a cap/time constant mid-burst can otherwise overshoot. The
        // target residual must approach zero monotonically, never reverse.
        self.remaining = if self.remaining > 0.0 {
            next.clamp(0.0, self.remaining)
        } else {
            next.clamp(self.remaining, 0.0)
        };
        self.velocity = if self.remaining == 0.0 {
            0.0
        } else if self.remaining > 0.0 {
            velocity.max(0.0)
        } else {
            velocity.min(0.0)
        };
    }
}

fn quantize(value: f64, finishing: bool) -> i32 {
    // Only remove floating-point summation noise at final integer boundaries;
    // never floor a negative value (which would invent negative displacement).
    let value = if finishing && (value - value.round()).abs() <= 1e-8 {
        value.round()
    } else {
        value.trunc()
    };
    value as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linear() -> Config {
        Config {
            enabled: true,
            accel_enabled: false,
            ..Config::default()
        }
    }

    fn drain(axis: &mut Axis, at: Instant, c: &Config) -> i64 {
        let mut sum = 0i64;
        for ms in (0..=c.max_tail_ms + c.min_interval_ms + 8).step_by(4) {
            sum += axis.tick(at + Duration::from_millis(ms as u64), c) as i64;
        }
        assert!(!axis.active());
        sum
    }

    #[test]
    fn signed_integer_bursts_are_conserved() {
        let c = linear();
        for units in [1.0, -1.0, 120.0, -120.0, 1319.0, -1319.0] {
            let at = Instant::now();
            let mut a = Axis::default();
            a.push(units, at, &c);
            assert_eq!(drain(&mut a, at, &c), units as i64);
        }
    }

    #[test]
    fn fractional_signed_targets_use_truncation_not_floor() {
        let c = linear();
        for units in [0.75, -0.75, 17.75, -17.75, 1000.125, -1000.125] {
            let at = Instant::now();
            let mut a = Axis::default();
            a.push(units, at, &c);
            let total = drain(&mut a, at, &c);
            assert_eq!(total, units.trunc() as i64);
            assert!((total as f64 - units).abs() < 1.0);
        }
    }

    #[test]
    fn speed_multiplier_conserves_scaled_target() {
        let c = Config {
            speed_mul: 1.375,
            ..linear()
        };
        for units in [123.0, -123.0] {
            let at = Instant::now();
            let mut a = Axis::default();
            a.push(units, at, &c);
            let total = drain(&mut a, at, &c);
            assert!((total as f64 - units * c.speed_mul).abs() < 1.0);
        }
    }

    #[test]
    fn many_packets_conserve_without_acceleration() {
        let c = linear();
        for sign in [-1.0, 1.0] {
            let at = Instant::now();
            let mut a = Axis::default();
            let mut total = 0i64;
            for i in 0..200u64 {
                let now = at + Duration::from_millis(i * 4);
                a.push(sign * 2.5, now, &c);
                total += a.tick(now, &c) as i64;
            }
            total += drain(&mut a, at + Duration::from_millis(796), &c);
            assert_eq!(total, (sign * 500.0) as i64);
        }
    }

    #[test]
    fn gain_curve_is_monotonic_bounded_and_continuous() {
        let c = Config::default();
        let mut last = 1.0;
        for i in 0..=1000 {
            let gain = gain_for(i as f64 / 10.0, &c);
            assert!(gain >= last && gain <= c.accel_max_gain);
            last = gain;
        }
        assert_eq!(gain_for(c.accel_min_rate, &c), 1.0);
        assert_eq!(gain_for(c.accel_max_rate, &c), c.accel_max_gain);
        assert!((gain_for(c.accel_min_rate + 1e-6, &c) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn first_notch_has_unity_gain_even_when_packetized() {
        let c = Config::default();
        let at = Instant::now();
        let mut a = Axis::default();
        for _ in 0..12 {
            a.push(10.0, at, &c);
        }
        assert_eq!(a.pending, 120.0);
        assert_eq!(a.gain(), 1.0);
        assert_eq!(drain(&mut a, at, &c), 120);
    }

    #[test]
    fn acceleration_history_survives_a_short_smoothing_tail() {
        let c = Config {
            smooth_time_ms: 1.0,
            ..Config::default()
        };
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(120.0, at, &c);
        let mut total = 0;
        for ms in [4, 8, 12, 16] {
            total += a.tick(at + Duration::from_millis(ms), &c);
        }
        assert_eq!(total, 120);
        assert!(!a.active());
        a.push(120.0, at + Duration::from_millis(20), &c);
        assert!(a.gain() > 1.0);
        assert!(a.pending > 120.0);
        a.tick(at + Duration::from_millis(240), &c);
        assert_eq!(a.rate(), 0.0);
        assert_eq!(a.gain(), 1.0);
    }

    #[test]
    fn high_rate_accelerates_beyond_linear() {
        let c = Config {
            max_pending_units: 120_000.0,
            ..Config::default()
        };
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(120.0, at, &c);
        assert_eq!(a.gain(), 1.0);
        a.push(600.0, at + Duration::from_millis(10), &c);
        assert!(a.gain() > 1.0);
        assert!(a.pending > 720.0);
        assert!(drain(&mut a, at + Duration::from_millis(10), &c) > 720);
    }

    #[test]
    fn packet_splitting_does_not_change_acceleration_target() {
        let c = Config {
            max_pending_units: 120_000.0,
            ..Config::default()
        };
        let at = Instant::now();
        let mut large = Axis::default();
        let mut fine = Axis::default();
        large.push(120.0, at, &c);
        fine.push(120.0, at, &c);
        for i in 1..=8u64 {
            let now = at + Duration::from_millis(i * 10);
            large.push(120.0, now, &c);
            for _ in 0..12 {
                fine.push(10.0, now, &c);
            }
        }
        assert!((large.pending - fine.pending).abs() < 1e-8);
        assert!((large.rate() - fine.rate()).abs() < 1e-8);
        assert!((large.gain() - fine.gain()).abs() < 1e-8);
    }

    #[test]
    fn fine_rate_counts_units_not_event_count() {
        let c = Config::default();
        let at = Instant::now();
        let mut a = Axis::default();
        for i in 0..20u64 {
            a.push(1.0, at + Duration::from_millis(i * 5), &c);
        }
        assert!((a.rate() - 20.0 / UNITS_PER_RATE).abs() < 1e-10);
        assert_eq!(a.gain(), 1.0);
    }

    #[test]
    fn reversal_discards_old_tail_and_resets_acceleration() {
        let c = Config::default();
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(720.0, at, &c);
        assert!(a.gain() > 1.0);
        a.tick(at + Duration::from_millis(20), &c);
        a.push(-120.0, at + Duration::from_millis(24), &c);
        assert_eq!(a.gain(), 1.0);
        assert_eq!(drain(&mut a, at + Duration::from_millis(24), &c), -120);
    }

    #[test]
    fn output_spacing_and_minimum_delta_are_enforced() {
        let c = Config {
            min_interval_ms: 16,
            min_delta: 20,
            ..linear()
        };
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(240.0, at, &c);
        let mut previous = at;
        let mut total = 0;
        for ms in (0..=720).step_by(4) {
            let now = at + Duration::from_millis(ms);
            let out = a.tick(now, &c);
            if out != 0 {
                assert!(now.duration_since(previous) >= Duration::from_millis(16));
                if a.active() {
                    assert!(out.abs() >= 20);
                }
                previous = now;
                total += out;
            }
        }
        assert_eq!(total, 240);
    }

    #[test]
    fn finishing_flushes_smaller_than_minimum_delta() {
        let c = Config {
            min_delta: 120,
            ..linear()
        };
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(-17.0, at, &c);
        assert_eq!(drain(&mut a, at, &c), -17);
    }

    #[test]
    fn enormous_burst_is_bounded_and_tail_has_deadline() {
        let c = Config {
            smooth_time_ms: 2000.0,
            max_tail_ms: 100,
            ..linear()
        };
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(f64::MAX, at, &c);
        let mut sum = 0;
        for ms in (0..=100).step_by(4) {
            sum += a.tick(at + Duration::from_millis(ms), &c);
            assert!(a.pending.abs() <= c.max_pending_units);
        }
        assert_eq!(sum, c.max_pending_units as i32);
        assert!(!a.active());
        assert_eq!(a.tick(at + Duration::from_secs(100), &c), 0);
    }

    #[test]
    fn idle_resets_rate_and_next_notch_gain() {
        let c = Config::default();
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(720.0, at, &c);
        assert!(a.gain() > 1.0);
        a.tick(at + Duration::from_millis(220), &c);
        assert_eq!(a.rate(), 0.0);
        assert_eq!(a.gain(), 1.0);
        a.push(120.0, at + Duration::from_millis(240), &c);
        assert_eq!(a.gain(), 1.0);
    }

    #[test]
    fn late_tick_finishes_and_stale_push_never_replays_old_tail() {
        let c = linear();
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(120.0, at, &c);
        assert_eq!(a.tick(at + Duration::from_secs(60), &c), 120);
        assert!(!a.active());
        a.reset();
        a.push(120.0, at, &c);
        a.push(1.0, at + Duration::from_secs(1), &c);
        assert_eq!(drain(&mut a, at + Duration::from_secs(1), &c), 1);
    }

    #[test]
    fn invalid_configuration_and_inputs_reset_safely() {
        let c = linear();
        let at = Instant::now();
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut a = Axis::default();
            a.push(120.0, at, &c);
            a.push(value, at, &c);
            assert!(!a.active());
            assert_eq!(a.rate(), 0.0);
            assert_eq!(a.gain(), 1.0);
            assert_eq!(gain_for(value, &c), 1.0);
        }
        for invalid in [
            Config {
                smooth_time_ms: f64::NAN,
                ..c.clone()
            },
            Config {
                min_interval_ms: 0,
                ..c.clone()
            },
            Config {
                max_pending_units: -1.0,
                ..c.clone()
            },
            Config {
                excluded_apps: vec!["..".into()],
                ..c.clone()
            },
        ] {
            let mut a = Axis::default();
            a.push(120.0, at, &c);
            assert_eq!(a.tick(at + Duration::from_millis(8), &invalid), 0);
            assert!(!a.active());
            a.push(120.0, at, &invalid);
            assert!(!a.active());
        }
    }

    #[test]
    fn backwards_time_resets_instead_of_panicking() {
        let c = linear();
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(120.0, at + Duration::from_millis(20), &c);
        assert_eq!(a.tick(at, &c), 0);
        assert!(!a.active());
        a.push(120.0, at + Duration::from_millis(20), &c);
        a.push(120.0, at, &c);
        assert!(!a.active());
    }

    #[test]
    fn stress_200000_finite_inputs_keeps_all_state_bounded() {
        let c = Config::default();
        let at = Instant::now();
        let mut a = Axis::default();
        for i in 0..200_000u64 {
            let now = at + Duration::from_millis(i * 4);
            let sign = if i % 997 < 498 { 1.0 } else { -1.0 };
            let units = match i % 5 {
                0 => f64::MAX,
                1 => 0.125,
                2 => 120.0,
                3 => 0.0,
                _ => 17.5,
            };
            a.push(sign * units, now, &c);
            let out = a.tick(now, &c);
            assert!(out.abs() <= c.max_pending_units as i32);
            assert!(a.pending.is_finite() && a.remaining.is_finite() && a.velocity.is_finite());
            assert!(a.pending.abs() <= c.max_pending_units);
            assert!(a.remaining.abs() <= c.max_pending_units);
            assert!(a.rate().is_finite() && a.gain().is_finite());
            assert!((1.0..=c.accel_max_gain).contains(&a.gain()));
            assert!(a.window.total <= MAX_BUCKET_UNITS * BUCKET_COUNT as f64);
        }
    }

    #[test]
    fn cap_change_mid_burst_remains_monotonic_and_finite() {
        let mut c = linear();
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(1200.0, at, &c);
        a.tick(at + Duration::from_millis(40), &c);
        c.max_pending_units = 10.0;
        c.smooth_time_ms = 1.0;
        for ms in (44..=740).step_by(4) {
            let out = a.tick(at + Duration::from_millis(ms), &c);
            assert!((0..=10).contains(&out));
            assert!(a.pending.abs() <= 10.0 && a.remaining.abs() <= 10.0);
        }
        assert!(!a.active());
    }

    #[test]
    fn explicit_reset_and_zero_packets_are_safe() {
        let c = linear();
        let at = Instant::now();
        let mut a = Axis::default();
        a.push(0.0, at, &c);
        assert!(!a.active());
        a.push(120.0, at, &c);
        a.reset();
        assert!(!a.active());
        assert_eq!(a.tick(at + Duration::from_secs(1), &c), 0);
        assert_eq!(a.rate(), 0.0);
        assert_eq!(a.gain(), 1.0);
    }
}
