//! Easing curves and a damped spring, as pure functions of time.

/// Clamp `t` into `0.0..=1.0` (NaN becomes 0).
fn unit(t: f64) -> f64 {
    if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) }
}

/// Identity on `0..=1`.
pub fn linear(t: f64) -> f64 {
    unit(t)
}

/// Fast start, gentle stop: `1 - (1 - t)^3`.
///
/// ```
/// use tailbox::motion::easing::ease_out_cubic;
/// assert_eq!(ease_out_cubic(0.0), 0.0);
/// assert_eq!(ease_out_cubic(1.0), 1.0);
/// assert!(ease_out_cubic(0.5) > 0.5);
/// ```
pub fn ease_out_cubic(t: f64) -> f64 {
    let inv = 1.0 - unit(t);
    1.0 - inv * inv * inv
}

/// Slow start and stop.
pub fn ease_in_out_cubic(t: f64) -> f64 {
    let t = unit(t);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        let u = -2.0 * t + 2.0;
        1.0 - u * u * u / 2.0
    }
}

/// Linear interpolation from `a` to `b`.
pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Linear progress `elapsed / duration` clamped to `0..=1`; a zero duration is already done.
pub fn progress(elapsed_ms: u32, duration_ms: u32) -> f64 {
    if duration_ms == 0 {
        1.0
    } else {
        unit(f64::from(elapsed_ms) / f64::from(duration_ms))
    }
}

/// A named easing curve; the glue maps it to the matching `adw::Easing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    /// [`linear`] (`adw::Easing::Linear`).
    Linear,
    /// [`ease_out_cubic`] (`adw::Easing::EaseOutCubic`).
    EaseOutCubic,
    /// [`ease_in_out_cubic`] (`adw::Easing::EaseInOutCubic`).
    EaseInOutCubic,
}

impl Curve {
    /// Eased value of linear progress `t`.
    pub fn apply(self, t: f64) -> f64 {
        match self {
            Self::Linear => linear(t),
            Self::EaseOutCubic => ease_out_cubic(t),
            Self::EaseInOutCubic => ease_in_out_cubic(t),
        }
    }

    /// Eased progress after `elapsed_ms` of a `duration_ms` animation.
    pub fn at(self, elapsed_ms: u32, duration_ms: u32) -> f64 {
        self.apply(progress(elapsed_ms, duration_ms))
    }
}

/// A damped harmonic oscillator released from displacement 1 at rest, settling at 0; the same
/// parameters as `adw::SpringParams::new(damping, mass, stiffness)`. A damping ratio below 1
/// overshoots slightly; 1 or more is treated as critically damped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    /// Damping ratio.
    pub damping: f64,
    /// Mass.
    pub mass: f64,
    /// Stiffness.
    pub stiffness: f64,
}

/// A spring counts as settled once its displacement stays below this.
pub const SPRING_EPSILON: f64 = 0.001;
/// Upper bound on any spring settle time.
const SPRING_MAX_MS: u32 = 10_000;

impl Spring {
    fn omega(self) -> f64 {
        (self.stiffness / self.mass).sqrt()
    }

    /// Displacement after `t_ms` (1 at t = 0, tending to 0; may dip below 0 when underdamped).
    pub fn value(self, t_ms: u32) -> f64 {
        let t = f64::from(t_ms) / 1000.0;
        let w = self.omega();
        if self.damping < 1.0 {
            let zw = self.damping * w;
            let wd = w * (1.0 - self.damping * self.damping).sqrt();
            (-zw * t).exp() * ((wd * t).cos() + zw / wd * (wd * t).sin())
        } else {
            (-w * t).exp() * (1.0 + w * t)
        }
    }

    /// Time in ms after which the displacement stays below [`SPRING_EPSILON`].
    pub fn settle_ms(self) -> u32 {
        let w = self.omega();
        if self.damping < 1.0 {
            // The envelope `A·e^(-ζωt)` bounds the oscillation.
            let zw = self.damping * w;
            let wd = w * (1.0 - self.damping * self.damping).sqrt();
            let amp = (1.0 + (zw / wd).powi(2)).sqrt();
            let secs = (amp / SPRING_EPSILON).ln() / zw;
            secs_to_ms(secs)
        } else {
            // Monotonically decreasing: the first instant below epsilon.
            (0..SPRING_MAX_MS)
                .find(|&ms| self.value(ms) < SPRING_EPSILON)
                .unwrap_or(SPRING_MAX_MS)
        }
    }

    /// Displacement after `t_ms`, snapped to exactly 0 once settled.
    pub fn value_settled(self, t_ms: u32, settle_ms: u32) -> f64 {
        if t_ms >= settle_ms {
            0.0
        } else {
            self.value(t_ms)
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn secs_to_ms(secs: f64) -> u32 {
    // Clamped into range first, so the cast cannot truncate or lose a sign.
    (secs * 1000.0).ceil().clamp(0.0, f64::from(SPRING_MAX_MS)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn curves_hit_endpoints_and_clamp() {
        for c in [Curve::Linear, Curve::EaseOutCubic, Curve::EaseInOutCubic] {
            assert!(close(c.apply(0.0), 0.0));
            assert!(close(c.apply(1.0), 1.0));
            assert!(close(c.apply(-3.0), 0.0));
            assert!(close(c.apply(7.0), 1.0));
            assert!(close(c.apply(f64::NAN), 0.0));
            let mut prev = 0.0;
            for i in 0..=100 {
                let v = c.apply(f64::from(i) / 100.0);
                assert!(v >= prev - 1e-12, "{c:?} not monotone");
                prev = v;
            }
        }
        assert!(close(ease_out_cubic(0.5), 0.875));
        assert!(close(ease_in_out_cubic(0.25), 0.0625));
        assert!(close(ease_in_out_cubic(0.75), 0.9375));
        assert!(close(linear(0.3), 0.3));
    }

    #[test]
    fn progress_and_lerp() {
        assert!(close(progress(0, 0), 1.0));
        assert!(close(progress(90, 180), 0.5));
        assert!(close(progress(500, 180), 1.0));
        assert!(close(lerp(700.0, 400.0, 0.5), 550.0));
        assert!(close(Curve::Linear.at(40, 160), 0.25));
    }

    #[test]
    fn underdamped_spring_overshoots_then_settles() {
        let s = Spring {
            damping: 0.85,
            mass: 1.0,
            stiffness: 400.0,
        };
        assert!(close(s.value(0), 1.0));
        let settle = s.settle_ms();
        assert!((200..1000).contains(&settle), "settle {settle}");
        assert!((0..settle).any(|t| s.value(t) < 0.0), "should overshoot");
        assert!((settle..settle + 2000).all(|t| s.value(t).abs() < SPRING_EPSILON));
        assert!(close(s.value_settled(settle, settle), 0.0));
        assert!(close(s.value_settled(0, settle), 1.0));
    }

    #[test]
    fn critical_spring_is_monotone() {
        let s = Spring {
            damping: 1.0,
            mass: 1.0,
            stiffness: 400.0,
        };
        let settle = s.settle_ms();
        assert!(settle > 0 && settle < 1000);
        assert!(s.value(settle) < SPRING_EPSILON);
        assert!(s.value(settle - 1) >= SPRING_EPSILON);
        assert!((1..settle).all(|t| s.value(t) <= s.value(t - 1)));
        // Absurdly soft spring hits the cap.
        let soft = Spring {
            damping: 2.0,
            mass: 1.0,
            stiffness: 0.000_1,
        };
        assert_eq!(soft.settle_ms(), SPRING_MAX_MS);
        assert_eq!(secs_to_ms(1e9), SPRING_MAX_MS);
        assert_eq!(secs_to_ms(-1.0), 0);
    }
}
