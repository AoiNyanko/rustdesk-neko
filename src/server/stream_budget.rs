use super::bitrate_policy::{CustomVideoPolicy, MIN_BITRATE_KBPS};
use super::stream_profile::{
    EncoderRateGuard, EMERGENCY_LOSS_PPM, MODERATE_LOSS_PPM, MODERATE_QUEUE_FRAMES,
};
use std::time::{Duration, Instant};

pub const NETWORK_RECOVERY_HEALTHY_WINDOWS: u8 = 3;
const HEALTHY_LOSS_PPM: u32 = 5_000;
const MODERATE_RTT_INFLATION_MS: u32 = 60;
const SEVERE_RTT_INFLATION_MS: u32 = 120;
const SEVERE_QUEUE_FRAMES: u32 = 7;
const FLOOR_MODERATE_HOLD_WINDOWS: u8 = 3;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetSource {
    Reference,
    Target,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetCongestionState {
    Normal,
    NetworkLimited,
    EncodeLimited,
    Recovering,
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
    let kbps = scrap::calc_legacy_bitrate(width as usize, height as usize, ratio, h264).max(1);
    (kbps, kbps)
}

pub fn apply_custom_budget(policy: &CustomVideoPolicy) -> AppliedVideoBudget {
    // Option 1: Start with the full user target ceiling while keeping reference_bitrate_kbps as
    // the clarity baseline floor. Constrained VBR + static early-stop keeps idle bandwidth near
    // zero without sacrificing first-frame motion sharpness.
    AppliedVideoBudget {
        target_kbps: policy.target_bitrate_kbps,
        reference_kbps: policy.reference_bitrate_kbps,
        effective_cap_kbps: policy.target_bitrate_kbps,
        rate_control: RateControlPolicy::ConstrainedVbr,
        source: BudgetSource::Target,
    }
}

/// Computes the encoder target bitrate bounded by the user's effective target ceiling while
/// protecting clarity on non-congested/static intervals.
pub fn encoder_target_kbps(adaptive_kbps: u32, _reference_kbps: u32, cap_kbps: u32) -> u32 {
    adaptive_kbps.min(cap_kbps).max(1)
}

/// Returns the active adaptive ceiling bounded by the user's target cap.
pub fn adaptive_cap_kbps(reference_kbps: u32, cap_kbps: u32) -> u32 {
    cap_kbps.max(reference_kbps).min(cap_kbps)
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

#[allow(dead_code)]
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
        let next = ((self.level as f32 * factor).floor() as u32)
            .max(floor)
            .min(self.level);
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
            300
        } else if self.level < 10_000 {
            750
        } else {
            1_500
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

#[derive(Debug, Clone, Copy, Default)]
pub struct NetworkObservation {
    pub raw_loss_ppm: u32,
    pub repaired_loss_ppm: u32,
    pub application_drop_ppm: u32,
    pub rtt_ms: u32,
    pub queue_frames: u32,
    pub datagram_drops: u32,
}

/// Single-source-of-truth session budget & congestion state machine for explicit custom video
/// policies, shared identically by profiled encoders and the native shared encoder.
#[derive(Clone, Debug)]
pub struct SessionBudgetController {
    pub policy: CustomVideoPolicy,
    host_ceiling_kbps: u32,
    adaptive_total_kbps: u32,
    adaptive_fps: u32,
    encode_fps_cap: u32,
    decoder_fps_cap: Option<u32>,
    fec_percentage: u32,
    audio_enabled: bool,
    min_rtt_ms: Option<u32>,
    healthy_windows: u8,
    congested_at_floor_windows: u8,
    encode_overload_streak: u8,
    encode_healthy_streak: u8,
    pending_datagram_drops: u32,
    last_datagram_backoff: Option<Instant>,
    rate_guard: EncoderRateGuard,
    applied_encoder_kbps: u32,
    force_reconfigure: bool,
    state: BudgetCongestionState,
}

#[allow(dead_code)]
impl SessionBudgetController {
    pub fn new(policy: CustomVideoPolicy) -> Self {
        let ceiling = policy.target_bitrate_kbps;
        let max_fps = policy.max_fps;
        let mut controller = Self {
            policy,
            host_ceiling_kbps: 0,
            adaptive_total_kbps: ceiling,
            adaptive_fps: max_fps,
            encode_fps_cap: max_fps,
            decoder_fps_cap: None,
            fec_percentage: 0,
            audio_enabled: true,
            min_rtt_ms: None,
            healthy_windows: 0,
            congested_at_floor_windows: 0,
            encode_overload_streak: 0,
            encode_healthy_streak: 0,
            pending_datagram_drops: 0,
            last_datagram_backoff: None,
            rate_guard: EncoderRateGuard::new(0, max_fps),
            applied_encoder_kbps: 0,
            force_reconfigure: true,
            state: BudgetCongestionState::Normal,
        };
        controller.applied_encoder_kbps = controller.encoder_target_kbps();
        controller
    }

    pub fn update_policy(&mut self, policy: CustomVideoPolicy) {
        self.policy = policy;
        let ceiling = self.effective_ceiling_kbps();
        self.adaptive_total_kbps = ceiling;
        self.adaptive_fps = self.policy.max_fps;
        self.encode_fps_cap = self.policy.max_fps;
        self.healthy_windows = 0;
        self.congested_at_floor_windows = 0;
        self.encode_overload_streak = 0;
        self.encode_healthy_streak = 0;
        self.pending_datagram_drops = 0;
        self.state = BudgetCongestionState::Normal;
        self.force_reconfigure = true;
    }

    pub fn set_host_ceiling(&mut self, ceiling_kbps: u32) {
        self.host_ceiling_kbps = ceiling_kbps;
        let ceiling = self.effective_ceiling_kbps();
        if self.adaptive_total_kbps > ceiling {
            self.adaptive_total_kbps = ceiling;
            self.force_reconfigure = true;
        }
    }

    pub fn set_fec_percentage(&mut self, fec_percentage: u32) {
        let clamped = fec_percentage.min(100);
        if self.fec_percentage != clamped {
            self.fec_percentage = clamped;
        }
    }

    pub fn set_audio_enabled(&mut self, enabled: bool) {
        self.audio_enabled = enabled;
    }

    pub fn set_decoder_fps_cap(&mut self, cap: Option<u32>) {
        self.decoder_fps_cap = cap.map(|fps| fps.clamp(self.policy.min_fps, self.policy.max_fps));
    }

    pub fn reset_congestion_state(&mut self) {
        self.min_rtt_ms = None;
        self.healthy_windows = 0;
        self.congested_at_floor_windows = 0;
        self.pending_datagram_drops = 0;
        self.last_datagram_backoff = None;
        self.adaptive_total_kbps = self.effective_ceiling_kbps();
        self.adaptive_fps = self.policy.max_fps;
        self.state = BudgetCongestionState::Normal;
        self.force_reconfigure = true;
    }

    pub fn effective_ceiling_kbps(&self) -> u32 {
        if self.host_ceiling_kbps > 0 {
            self.policy.target_bitrate_kbps.min(self.host_ceiling_kbps)
        } else {
            self.policy.target_bitrate_kbps
        }
        .max(MIN_BITRATE_KBPS)
    }

    pub fn clarity_floor_kbps(&self) -> u32 {
        self.policy
            .reference_bitrate_kbps
            .min(self.effective_ceiling_kbps())
            .max(MIN_BITRATE_KBPS)
    }

    pub fn hard_floor_kbps(&self) -> u32 {
        let clarity = self.clarity_floor_kbps();
        (clarity / 2).max(MIN_BITRATE_KBPS).min(clarity)
    }

    pub fn adaptive_total_kbps(&self) -> u32 {
        self.adaptive_total_kbps
    }

    pub fn applied_encoder_kbps(&self) -> u32 {
        self.applied_encoder_kbps
    }

    pub fn state(&self) -> BudgetCongestionState {
        self.state
    }

    pub fn effective_fps(&self) -> u32 {
        self.adaptive_fps
            .min(self.encode_fps_cap)
            .min(self.decoder_fps_cap.unwrap_or(u32::MAX))
            .clamp(self.policy.min_fps, self.policy.max_fps)
    }

    /// Conserves total wire budget by reserving audio, protocol overhead, and active RS-FEC
    /// before handing the remainder to the video encoder.
    pub fn encoder_target_kbps(&self) -> u32 {
        let total = self.adaptive_total_kbps.max(MIN_BITRATE_KBPS);
        let audio_reserve = if self.audio_enabled {
            128u32.min(total / 5)
        } else {
            0
        };
        let after_audio = total.saturating_sub(audio_reserve);
        let overhead_reserve = 64u32.min(after_audio / 10);
        let video_wire = after_audio
            .saturating_sub(overhead_reserve)
            .max(MIN_BITRATE_KBPS.min(total));
        crate::stream_fec::encoder_bitrate_for_fec(video_wire, self.fec_percentage)
            .max(MIN_BITRATE_KBPS.min(video_wire))
    }

    /// Returns `Some(kbps)` when the hardware encoder should be updated via `set_bitrate_kbps`.
    /// Debounced with GameViewer's asymmetric +10%/10M up, -5%/5M down thresholds unless forced
    /// by a user policy change or emergency reduction.
    pub fn take_pending_bitrate(&mut self) -> Option<u32> {
        let target = self.encoder_target_kbps();
        if self.force_reconfigure {
            self.force_reconfigure = false;
            self.rate_guard = EncoderRateGuard::new(target, self.policy.max_fps);
            return Some(target);
        }
        if self.rate_guard.should_apply_bitrate(target) {
            return Some(self.rate_guard.applied_bitrate_kbps());
        }
        None
    }

    /// Commits the driver-accepted bitrate (Foundation-Sunshine `pending/commit` contract).
    pub fn commit_applied_bitrate(&mut self, applied_kbps: u32) {
        if applied_kbps > 0 {
            self.applied_encoder_kbps = applied_kbps;
        }
    }

    /// Commits the initial bitrate that was just applied when constructing/recreating an encoder.
    /// Clears `force_reconfigure` and aligns `rate_guard` so Frame 1 does not trigger a redundant
    /// `set_bitrate_kbps` or AMF recreate.
    pub fn commit_initial_bitrate(&mut self, applied_kbps: u32) {
        if applied_kbps > 0 {
            self.applied_encoder_kbps = applied_kbps;
        }
        self.force_reconfigure = false;
        self.rate_guard = EncoderRateGuard::new(self.encoder_target_kbps(), self.policy.max_fps);
    }

    /// Records a QUIC media datagram drop/refusal event and relieves send pressure on burst.
    pub fn note_datagram_drop(&mut self, now: Instant) {
        self.pending_datagram_drops = self.pending_datagram_drops.saturating_add(1);
        let can_backoff = self
            .last_datagram_backoff
            .map(|t| now.saturating_duration_since(t) >= Duration::from_millis(750))
            .unwrap_or(true);
        if self.pending_datagram_drops >= 2 && can_backoff {
            self.last_datagram_backoff = Some(now);
            let floor = self.clarity_floor_kbps();
            let next = ((self.adaptive_total_kbps as u64 * 85) / 100) as u32;
            let clamped = next.max(floor).min(self.adaptive_total_kbps);
            if clamped < self.adaptive_total_kbps {
                self.adaptive_total_kbps = clamped;
                self.healthy_windows = 0;
                self.state = BudgetCongestionState::NetworkLimited;
                self.force_reconfigure = true;
            }
        }
    }

    /// Feeds one 1 Hz network telemetry sample. Static / idle zero-output frames never lower the
    /// budget; only confirmed congestion signals back off, and 3 consecutive healthy windows step
    /// recovery back toward `effective_ceiling_kbps()`.
    pub fn observe_network(&mut self, mut sample: NetworkObservation) {
        sample.datagram_drops = sample
            .datagram_drops
            .saturating_add(std::mem::take(&mut self.pending_datagram_drops));

        let rtt_inflation = if sample.rtt_ms > 0 {
            let min_rtt = match self.min_rtt_ms {
                Some(prev) => prev.min(sample.rtt_ms),
                None => sample.rtt_ms,
            };
            self.min_rtt_ms = Some(min_rtt);
            sample.rtt_ms.saturating_sub(min_rtt)
        } else {
            0
        };

        let ceiling = self.effective_ceiling_kbps();
        let clarity_floor = self.clarity_floor_kbps();
        let hard_floor = self.hard_floor_kbps();
        // Effective unrecovered loss: random loss already repaired by FEC must not slash
        // video encoder bitrate (repaired_loss_ppm is checked separately in `healthy` to
        // avoid aggressive probe-up while FEC is actively working).
        let unrecovered_loss = sample
            .raw_loss_ppm
            .saturating_sub(sample.repaired_loss_ppm)
            .max(sample.application_drop_ppm);

        let severe = unrecovered_loss >= EMERGENCY_LOSS_PPM
            || sample.queue_frames >= SEVERE_QUEUE_FRAMES
            || rtt_inflation >= SEVERE_RTT_INFLATION_MS
            || sample.datagram_drops >= 2;
        let moderate = !severe
            && (unrecovered_loss >= MODERATE_LOSS_PPM
                || sample.queue_frames >= MODERATE_QUEUE_FRAMES
                || rtt_inflation >= MODERATE_RTT_INFLATION_MS
                || sample.datagram_drops >= 1);
        let healthy = !severe
            && !moderate
            && unrecovered_loss < HEALTHY_LOSS_PPM
            && sample.repaired_loss_ppm < MODERATE_LOSS_PPM
            && sample.queue_frames <= 2
            && rtt_inflation < MODERATE_RTT_INFLATION_MS / 2
            && sample.datagram_drops == 0;

        if severe {
            self.healthy_windows = 0;
            self.state = BudgetCongestionState::NetworkLimited;
            let at_clarity_floor = self.adaptive_total_kbps <= clarity_floor;
            if at_clarity_floor && self.congested_at_floor_windows >= 1 {
                let next = ((self.adaptive_total_kbps as u64 * 75) / 100) as u32;
                self.adaptive_total_kbps = next.max(hard_floor).min(self.adaptive_total_kbps);
                if self.adaptive_total_kbps <= hard_floor {
                    let next_fps = ((self.adaptive_fps as u64 * 85) / 100) as u32;
                    self.adaptive_fps = next_fps
                        .max(self.policy.min_fps)
                        .min(self.adaptive_fps);
                }
            } else {
                let next = ((self.adaptive_total_kbps as u64 * 75) / 100) as u32;
                self.adaptive_total_kbps = next.max(clarity_floor).min(self.adaptive_total_kbps);
                if self.adaptive_total_kbps <= clarity_floor {
                    self.congested_at_floor_windows =
                        self.congested_at_floor_windows.saturating_add(1);
                }
            }
            self.force_reconfigure = true;
            return;
        }

        if moderate {
            self.healthy_windows = 0;
            self.state = BudgetCongestionState::NetworkLimited;
            let at_clarity_floor = self.adaptive_total_kbps <= clarity_floor;
            if at_clarity_floor {
                self.congested_at_floor_windows =
                    self.congested_at_floor_windows.saturating_add(1);
                if self.congested_at_floor_windows >= FLOOR_MODERATE_HOLD_WINDOWS {
                    let next = ((self.adaptive_total_kbps as u64 * 90) / 100) as u32;
                    self.adaptive_total_kbps = next.max(hard_floor).min(self.adaptive_total_kbps);
                }
            } else {
                let next = ((self.adaptive_total_kbps as u64 * 90) / 100) as u32;
                self.adaptive_total_kbps = next.max(clarity_floor).min(self.adaptive_total_kbps);
            }
            return;
        }

        if healthy {
            self.congested_at_floor_windows = 0;
            if self.adaptive_total_kbps >= ceiling && self.adaptive_fps >= self.policy.max_fps {
                self.healthy_windows = 0;
                if self.state != BudgetCongestionState::EncodeLimited {
                    self.state = BudgetCongestionState::Normal;
                }
                return;
            }
            self.state = BudgetCongestionState::Recovering;
            self.healthy_windows = self.healthy_windows.saturating_add(1);
            if self.healthy_windows < NETWORK_RECOVERY_HEALTHY_WINDOWS {
                return;
            }
            self.healthy_windows = 0;
            if self.adaptive_total_kbps < clarity_floor {
                let step = ((self.adaptive_total_kbps as u64 * 15) / 100).max(500) as u32;
                self.adaptive_total_kbps = self
                    .adaptive_total_kbps
                    .saturating_add(step)
                    .min(clarity_floor);
            } else if self.adaptive_total_kbps < ceiling {
                let min_step = if self.adaptive_total_kbps >= 10_000 {
                    1_000
                } else {
                    300
                };
                let step = ((self.adaptive_total_kbps as u64 * 8) / 100).max(min_step) as u32;
                self.adaptive_total_kbps = self.adaptive_total_kbps.saturating_add(step).min(ceiling);
            }
            if self.adaptive_fps < self.policy.max_fps {
                let next_fps = ((self.adaptive_fps as u64 * 125) / 100)
                    .max(self.adaptive_fps as u64 + 5) as u32;
                self.adaptive_fps = next_fps.min(self.policy.max_fps);
            }
            if self.adaptive_total_kbps >= ceiling && self.adaptive_fps >= self.policy.max_fps {
                self.state = BudgetCongestionState::Normal;
            }
        }
    }

    /// Hardware encode latency naturally bounds actual output FPS when GPU/CPU is busy; do not
    /// artificially slash `encode_fps_cap` here, otherwise transient window drags strand high-FPS
    /// targets (e.g. 200 FPS) at ~50 FPS once the desktop becomes static again.
    pub fn observe_encode_duration(&mut self, _encode_time: Duration) {
        self.encode_overload_streak = 0;
        self.encode_healthy_streak = 0;
        self.encode_fps_cap = self.policy.max_fps;
        if self.state == BudgetCongestionState::EncodeLimited {
            self.state = BudgetCongestionState::Normal;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_target_starts_at_full_ceiling_and_protects_reference_floor() {
        let policy = CustomVideoPolicy::parse("6000", "2500", "15", "60").unwrap();
        let applied = apply_custom_budget(&policy);
        assert_eq!(applied.target_kbps, 6000);
        assert_eq!(applied.effective_cap_kbps, 6000);
        assert_eq!(applied.reference_kbps, 2500);
        assert_eq!(adaptive_cap_kbps(applied.reference_kbps, applied.target_kbps), 6000);
        assert_eq!(encoder_target_kbps(6000, 2500, 6000), 6000);

        let mut ctrl = SessionBudgetController::new(policy);
        assert_eq!(ctrl.adaptive_total_kbps(), 6000);
        assert_eq!(ctrl.clarity_floor_kbps(), 2500);
        assert!(ctrl.encoder_target_kbps() > 5000);
        assert!(ctrl.take_pending_bitrate().is_some());
    }

    #[test]
    fn congestion_backs_off_to_reference_then_recovers_to_full_target() {
        let policy = CustomVideoPolicy::parse("6000", "2500", "5", "60").unwrap();
        let mut ctrl = SessionBudgetController::new(policy);
        ctrl.set_audio_enabled(false);
        let _ = ctrl.take_pending_bitrate();

        // Moderate loss backs off toward reference floor without collapsing below it immediately.
        for _ in 0..9 {
            ctrl.observe_network(NetworkObservation {
                raw_loss_ppm: 25_000,
                ..Default::default()
            });
        }
        assert_eq!(ctrl.adaptive_total_kbps(), 2500);
        assert_eq!(ctrl.state(), BudgetCongestionState::NetworkLimited);

        // Sustained healthy windows recover all the way back to full 6000 kbps target (not stuck at reference!).
        for _ in 0..60 {
            ctrl.observe_network(NetworkObservation::default());
        }
        assert_eq!(ctrl.adaptive_total_kbps(), 6000);
        assert_eq!(ctrl.state(), BudgetCongestionState::Normal);
    }

    #[test]
    fn static_idle_never_reduces_budget() {
        let policy = CustomVideoPolicy::parse("8000", "3000", "5", "120").unwrap();
        let mut ctrl = SessionBudgetController::new(policy);
        for _ in 0..30 {
            ctrl.observe_network(NetworkObservation::default());
        }
        assert_eq!(ctrl.adaptive_total_kbps(), 8000);
        assert_eq!(ctrl.effective_fps(), 120);
    }

    #[test]
    fn encode_duration_never_strands_high_fps_target_or_bitrate() {
        let policy = CustomVideoPolicy::parse("8000", "3000", "15", "200").unwrap();
        let mut ctrl = SessionBudgetController::new(policy);
        let initial_kbps = ctrl.adaptive_total_kbps();
        for _ in 0..20 {
            ctrl.observe_encode_duration(Duration::from_millis(12));
        }
        assert_eq!(ctrl.adaptive_total_kbps(), initial_kbps);
        assert_eq!(ctrl.effective_fps(), 200);
        assert_eq!(ctrl.state(), BudgetCongestionState::Normal);
    }

    #[test]
    fn decoder_fps_cap_respects_policy_min_and_can_be_cleared() {
        let policy = CustomVideoPolicy::parse("6000", "2500", "15", "120").unwrap();
        let mut ctrl = SessionBudgetController::new(policy);
        ctrl.set_decoder_fps_cap(Some(5));
        assert_eq!(ctrl.effective_fps(), 15);
        ctrl.set_decoder_fps_cap(None);
        assert_eq!(ctrl.effective_fps(), 120);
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

    #[test]
    fn commit_initial_bitrate_suppresses_frame1_reconfigure() {
        let policy = CustomVideoPolicy::parse("12000", "7200", "15", "120").unwrap();
        let mut ctrl = SessionBudgetController::new(policy);
        let init_target = ctrl.encoder_target_kbps();
        ctrl.commit_initial_bitrate(init_target);
        assert_eq!(ctrl.take_pending_bitrate(), None);
        assert_eq!(ctrl.applied_encoder_kbps(), init_target);
    }

    #[test]
    fn low_bitrate_policy_below_1mbps_is_not_clamped_up() {
        let policy = CustomVideoPolicy::parse("500", "300", "5", "60").unwrap();
        let mut ctrl = SessionBudgetController::new(policy);
        ctrl.set_audio_enabled(false);
        let first = ctrl.take_pending_bitrate().unwrap();
        assert!(first <= 500 && first >= 200, "unexpected first bitrate {first}");
        // Subsequent rate guard check with lower target (300 kbps) must not clamp up to 1000 kbps.
        let mut guard = EncoderRateGuard::new(500, 60);
        assert!(guard.should_apply_bitrate(300));
        assert_eq!(guard.applied_bitrate_kbps(), 300);
    }

    #[test]
    fn fec_repaired_random_loss_does_not_slash_video_bitrate() {
        let policy = CustomVideoPolicy::parse("8000", "4800", "15", "60").unwrap();
        let mut ctrl = SessionBudgetController::new(policy);
        ctrl.set_audio_enabled(false);
        let _ = ctrl.take_pending_bitrate();

        // 12% raw UDP loss fully repaired by FEC (0% application drop, stable 39ms RTT):
        // video bitrate stays decoupled from physical random loss.
        for _ in 0..10 {
            ctrl.observe_network(NetworkObservation {
                raw_loss_ppm: 120_000,
                repaired_loss_ppm: 120_000,
                application_drop_ppm: 0,
                rtt_ms: 39,
                ..Default::default()
            });
        }
        assert_eq!(ctrl.adaptive_total_kbps(), 8000);
        assert_eq!(ctrl.state(), BudgetCongestionState::Normal);
    }
}
