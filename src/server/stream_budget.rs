use super::bitrate_policy::CustomVideoPolicy;

pub const NETWORK_RECOVERY_HEALTHY_WINDOWS: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetSource {
    Reference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedVideoBudget {
    pub target_kbps: u32,
    pub reference_kbps: u32,
    pub effective_cap_kbps: u32,
    pub rate_control: RateControlPolicy,
    pub source: BudgetSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateControlPolicy {
    ConstrainedVbr,
}

pub fn legacy_budget(ratio: f32, width: u32, height: u32, codec: scrap::CodecFormat) -> (u32, u32) {
    let h264 = matches!(codec, scrap::CodecFormat::H264);
    let kbps = scrap::calc_legacy_bitrate(
        width as usize,
        height as usize,
        ratio,
        h264,
    )
    .max(1);
    (kbps, kbps)
}

pub fn apply_custom_budget(policy: &CustomVideoPolicy) -> AppliedVideoBudget {
    // The controller chooses absolute units. The host reports the same values it applies;
    // quality tiers must not silently turn a requested 3 Mb/s cap into a different number.
    AppliedVideoBudget {
        target_kbps: policy.target_bitrate_kbps,
        reference_kbps: policy.reference_bitrate_kbps,
        effective_cap_kbps: policy.target_bitrate_kbps,
        rate_control: RateControlPolicy::ConstrainedVbr,
        source: BudgetSource::Reference,
    }
}

/// Keep the reference bitrate as the sustained clarity target. A reduced network budget can
/// lower it, but a long static sequence must not drive it down until text becomes unreadable.
pub fn encoder_target_kbps(adaptive_kbps: u32, reference_kbps: u32, cap_kbps: u32) -> u32 {
    let baseline = reference_kbps.saturating_mul(3) / 4;
    adaptive_kbps
        .max(baseline)
        .min(reference_kbps)
        .min(cap_kbps)
        .max(1)
}

/// Limit a recovery step by the selected reference. This keeps the advertised adaptive
/// ceiling below the user target until the link has had several healthy samples.
pub fn adaptive_cap_kbps(reference_kbps: u32, cap_kbps: u32) -> u32 {
    reference_kbps.min(cap_kbps)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryResult {
    Hold,
    Clamped(u32),
    ReachedTarget,
}

#[derive(Clone, Debug)]
pub struct NetworkRecovery {
    level: u32,
    healthy_windows: u8,
    recovering_from_reduction: bool,
}

impl NetworkRecovery {
    pub fn new(level: u32) -> Self {
        Self {
            level,
            healthy_windows: 0,
            recovering_from_reduction: false,
        }
    }

    pub fn current(&self) -> u32 {
        self.level
    }

    pub fn reset_to(&mut self, level: u32) {
        self.level = level;
        self.healthy_windows = 0;
        self.recovering_from_reduction = false;
    }

    pub fn backoff(&mut self, factor: f32, floor: u32) {
        let next = ((self.level as f32 * factor).floor() as u32).max(floor).min(self.level);
        if next < self.level {
            self.level = next;
            self.recovering_from_reduction = true;
        }
        self.healthy_windows = 0;
    }

    pub fn observe_healthy_window(&mut self, target: u32) -> RecoveryResult {
        if !self.recovering_from_reduction || self.level >= target {
            if self.level >= target {
                self.recovering_from_reduction = false;
            }
            return if self.recovering_from_reduction {
                RecoveryResult::ReachedTarget
            } else {
                RecoveryResult::Hold
            };
        }
        self.healthy_windows = self.healthy_windows.saturating_add(1);
        if self.healthy_windows < NETWORK_RECOVERY_HEALTHY_WINDOWS {
            return RecoveryResult::Hold;
        }
        self.healthy_windows = 0;
        let step = if self.level < 3_000 {
            250
        } else if self.level < 10_000 {
            750
        } else {
            2_000
        };
        let next = self.level.saturating_add(step).min(target);
        self.level = next;
        if next >= target {
            self.recovering_from_reduction = false;
            RecoveryResult::ReachedTarget
        } else {
            RecoveryResult::Clamped(next)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_target_is_a_ceiling_and_reference_a_floor() {
        let policy = CustomVideoPolicy::parse("3000", "2000", "15", "60").unwrap();
        let applied = apply_custom_budget(&policy);
        assert_eq!(applied.target_kbps, 3000);
        assert_eq!(applied.effective_cap_kbps, 3000);
        assert_eq!(applied.reference_kbps, 2000);
        assert_eq!(adaptive_cap_kbps(applied.reference_kbps, applied.target_kbps), 2000);
    }

    #[test]
    fn low_fps_keeps_the_explicit_cap() {
        let policy = CustomVideoPolicy::parse("3000", "2000", "5", "60").unwrap();
        let applied = apply_custom_budget(&policy);
        assert_eq!(applied.target_kbps, 3000);
        assert_eq!(applied.reference_kbps, 2000);
        assert_eq!(encoder_target_kbps(600, applied.reference_kbps, applied.effective_cap_kbps), 1500);
    }

    #[test]
    fn low_target_does_not_get_raised_by_a_reference() {
        let policy = CustomVideoPolicy::parse("1000", "1000", "15", "60").unwrap();
        let applied = apply_custom_budget(&policy);
        assert_eq!(applied.effective_cap_kbps, 1000);
        assert_eq!(applied.reference_kbps, 1000);
    }

    #[test]
    fn recovery_steps_require_three_healthy_windows() {
        let mut recovery = NetworkRecovery::new(3000);
        recovery.backoff(0.90, 1000);
        assert_eq!(recovery.observe_healthy_window(5000), RecoveryResult::Hold);
        assert_eq!(recovery.observe_healthy_window(5000), RecoveryResult::Hold);
        match recovery.observe_healthy_window(5000) {
            RecoveryResult::Clamped(n) => assert!(n > 2700),
            other => panic!("unexpected {other:?}"),
        }
    }
}
