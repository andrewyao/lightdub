pub const MAX_SPEEDUP: f64 = 1.10;
pub const MAX_SHORTEN_RETRIES: usize = 2;

#[derive(Debug, PartialEq)]
pub enum Fit {
    /// Fits as-is, or after speeding up by `speed` (1.0 = untouched).
    Fits { speed: f64 },
    TooLong,
}

pub fn plan(tts_secs: f64, slot_secs: f64) -> Fit {
    if tts_secs <= slot_secs {
        return Fit::Fits { speed: 1.0 };
    }
    // Small margin so rounding in the resampler never pushes us over the slot.
    let speed = tts_secs / slot_secs * 1.002;
    if slot_secs > 0.0 && speed <= MAX_SPEEDUP {
        Fit::Fits { speed }
    } else {
        Fit::TooLong
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorter_or_equal_is_untouched() {
        assert_eq!(plan(2.0, 3.0), Fit::Fits { speed: 1.0 });
        assert_eq!(plan(3.0, 3.0), Fit::Fits { speed: 1.0 });
    }

    #[test]
    fn slightly_long_is_sped_up_within_limit() {
        match plan(3.15, 3.0) {
            Fit::Fits { speed } => assert!(speed > 1.05 && speed <= MAX_SPEEDUP),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn much_too_long_is_rejected() {
        assert_eq!(plan(4.0, 3.0), Fit::TooLong);
        assert_eq!(plan(1.0, 0.0), Fit::TooLong);
    }

    #[test]
    fn sped_up_result_never_exceeds_slot() {
        if let Fit::Fits { speed } = plan(3.29, 3.0) {
            assert!(3.29 / speed <= 3.0);
        } else {
            panic!("should fit");
        }
    }
}
