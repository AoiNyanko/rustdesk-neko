use hbb_common::{anyhow::anyhow, ResultType};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const PROFILE_720P: u32 = 720;
pub const PROFILE_1080P: u32 = 1080;
pub const PROFILE_1440P: u32 = 1440;
pub const PROFILE_2160P: u32 = 2160;
pub const TIER_HEIGHTS: [u32; 4] = [PROFILE_720P, PROFILE_1080P, PROFILE_1440P, PROFILE_2160P];
pub const AUTO_START_HEIGHT: u32 = PROFILE_1080P;
pub const EDGE_ALIGN: u32 = 2;

/// Global minimum bitrate floor (kbps) for ABR fast loop.
pub const ABR_MIN_BITRATE_KBPS: u32 = 1_000;
/// Number of ~1Hz samples in GameViewer's moving-average resolution window.
const RESOLUTION_WINDOW_SAMPLES: usize = 15;
/// Warm-up samples before allowing a resolution tier transition (UU 5-sample gate).
const RESOLUTION_WARMUP_SAMPLES: usize = 5;
/// Emergency loss threshold (5% = 50,000 ppm) -> immediate x0.70 bitrate drop (Sunshine).
pub(super) const EMERGENCY_LOSS_PPM: u32 = 50_000;
/// Moderate loss threshold (2% = 20,000 ppm) -> x0.90 bitrate drop (Sunshine).
pub(super) const MODERATE_LOSS_PPM: u32 = 20_000;
/// Healthy loss threshold (0.5% = 5,000 ppm) for probe-up ticks (Sunshine).
const HEALTHY_LOSS_PPM: u32 = 5_000;
/// Consecutive healthy ticks before gentle probe-up (5 seconds, Sunshine).
const PROBE_UP_STABLE_TICKS: u8 = 5;
/// RTT inflation above baseline min-RTT that signals queue build-up (delay-based CC).
const MODERATE_RTT_INFLATION_MS: u32 = 60;
const SEVERE_RTT_INFLATION_MS: u32 = 120;
/// Sustained decode/send queue thresholds (never trigger on 1 transient buffered frame!).
pub(super) const MODERATE_QUEUE_FRAMES: u32 = 4;
const SEVERE_QUEUE_FRAMES: u32 = 7;
/// Soft floor: keep 1080p unless estimated bandwidth collapses below 720p ceiling (< 3 Mbps).
const SOFT_1080P_FLOOR_KBPS: u32 = 3_000;

/// Bitrate bounds `[min_kbps, max_kbps]` for one resolution tier at one FPS bucket,
/// modeled on GameViewer 4.46's 4-tier x 5-FPS bitrate table (`min = 0.4*B` capped at
/// 15 Mbps, `max = 0.95*B`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierBitrateBounds {
    pub min_kbps: u32,
    pub max_kbps: u32,
    pub base_kbps: u32,
}

/// Looks up GameViewer-style bitrate bounds for a `(height, fps)` pair.
pub fn tier_bitrate_bounds(height: u32, fps: u32) -> TierBitrateBounds {
    let tier = tier_index(height);
    let fps_col = match fps {
        0..=30 => 0,
        31..=60 => 1,
        61..=90 => 2,
        91..=120 => 3,
        _ => 4,
    };
    // Rows: 720p, 1080p, 1440p, 2160p; Cols: <=30, <=60, <=90, <=120, >120 fps (kbps).
    const BASE_TABLE_KBPS: [[u32; 5]; 4] = [
        [3_500, 5_500, 6_500, 8_000, 10_000],
        [5_500, 10_000, 14_000, 18_000, 22_000],
        [10_000, 16_000, 24_000, 32_000, 40_000],
        [16_000, 28_000, 40_000, 52_000, 65_000],
    ];
    let base_kbps = BASE_TABLE_KBPS[tier][fps_col];
    let min_kbps = ((base_kbps as u64 * 40) / 100).min(15_000) as u32;
    let max_kbps = ((base_kbps as u64 * 95) / 100) as u32;
    TierBitrateBounds {
        min_kbps: min_kbps.max(ABR_MIN_BITRATE_KBPS),
        max_kbps: max_kbps.max(min_kbps + 500),
        base_kbps,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamMode {
    Native,
    Fixed,
    Auto,
}

impl Default for StreamMode {
    fn default() -> Self {
        Self::Native
    }
}

impl StreamMode {
    pub fn from_proto(value: i32) -> Self {
        match value {
            1 => Self::Fixed,
            2 => Self::Auto,
            _ => Self::Native,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamRequest {
    pub display: usize,
    pub mode: StreamMode,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub generation: i64,
    pub force_keyframe: bool,
}

impl StreamRequest {
    pub fn native(display: usize, generation: i64) -> Self {
        Self {
            display,
            mode: StreamMode::Native,
            width: 0,
            height: 0,
            fps: 30,
            generation,
            force_keyframe: true,
        }
    }

    pub fn auto(display: usize, generation: i64) -> Self {
        Self {
            display,
            mode: StreamMode::Auto,
            width: 0,
            height: AUTO_START_HEIGHT,
            fps: 60,
            generation,
            force_keyframe: true,
        }
    }

    pub fn validate(self, source_width: u32, source_height: u32) -> ResultType<Self> {
        if self.display > i32::MAX as usize {
            return Err(anyhow!("display index is out of range"));
        }
        if source_width == 0 || source_height == 0 {
            return Err(anyhow!("source dimensions must be non-zero"));
        }
        let fps = self.fps.clamp(1, 240);
        let mut request = Self { fps, ..self };
        match request.mode {
            StreamMode::Native => {
                request.width = 0;
                request.height = 0;
            }
            StreamMode::Fixed => {
                if request.width == 0 || request.height == 0 {
                    return Err(anyhow!("fixed stream dimensions must be non-zero"));
                }
                request.width = request.width.min(source_width).max(2);
                request.height = request.height.min(source_height).max(2);
            }
            StreamMode::Auto => {
                let requested = if request.height == 0 {
                    AUTO_START_HEIGHT
                } else {
                    request.height
                };
                request.height = requested.max(PROFILE_720P).min(PROFILE_2160P);
                request.width = 0;
            }
        }
        Ok(request)
    }

    pub fn target_size(self, source_width: u32, source_height: u32) -> (u32, u32) {
        match self.mode {
            StreamMode::Native => (source_width, source_height),
            StreamMode::Fixed => {
                fit_inside(source_width, source_height, self.width, self.height)
            }
            StreamMode::Auto => fit_to_height(source_width, source_height, self.height),
        }
    }
}

pub fn fit_to_height(source_width: u32, source_height: u32, target_height: u32) -> (u32, u32) {
    if source_width == 0 || source_height == 0 {
        return (0, 0);
    }
    let target_height = target_height.max(EDGE_ALIGN).min(source_height);
    let target_width = ((source_width as u64 * target_height as u64) / source_height as u64)
        .min(u32::MAX as u64) as u32;
    align_down((target_width.max(EDGE_ALIGN), target_height))
}

pub fn fit_inside(
    source_width: u32,
    source_height: u32,
    max_width: u32,
    max_height: u32,
) -> (u32, u32) {
    if source_width == 0 || source_height == 0 || max_width == 0 || max_height == 0 {
        return (0, 0);
    }
    let scale = (max_width as f64 / source_width as f64)
        .min(max_height as f64 / source_height as f64)
        .min(1.0);
    let width = (source_width as f64 * scale).round().max(EDGE_ALIGN as f64) as u32;
    let height = (source_height as f64 * scale).round().max(EDGE_ALIGN as f64) as u32;
    align_down((width, height))
}

pub fn align_down(size: (u32, u32)) -> (u32, u32) {
    (
        (size.0.max(EDGE_ALIGN) / EDGE_ALIGN) * EDGE_ALIGN,
        (size.1.max(EDGE_ALIGN) / EDGE_ALIGN) * EDGE_ALIGN,
    )
}

pub fn tier_index(height: u32) -> usize {
    TIER_HEIGHTS
        .iter()
        .position(|tier| *tier >= height)
        .unwrap_or(TIER_HEIGHTS.len() - 1)
}

pub fn tier_height(index: usize) -> u32 {
    TIER_HEIGHTS[index.min(TIER_HEIGHTS.len() - 1)]
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TelemetrySample {
    pub budget_kbps: u32,
    pub sent_kbps: u32,
    pub raw_loss_ppm: u32,
    pub repaired_loss_ppm: u32,
    pub application_drop_ppm: u32,
    pub rtt_ms: u32,
    pub jitter_ms: u32,
    pub queue_frames: u32,
    pub target_fps: u32,
    pub fresh: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoTierDecision {
    Hold,
    StepUp,
    StepDown,
}

/// Decoupled two-loop ABR controller combining:
/// 1. **Fast bitrate loop** (Sunshine + UU UnifiedAIMD): reacts immediately to real loss,
///    RTT inflation, and sustained queue backlog by adjusting bitrate while keeping the
///    current resolution intact. Never compares encoder output `sent_kbps` against target.
/// 2. **Slow resolution loop** (GameViewer 15-sample moving average): only steps resolution
///    down once the 15-sample average bandwidth stays at or below the current tier's `min`,
///    and steps up only when average bandwidth exceeds the next tier's `(min + max) / 2`
///    with near-zero loss.
#[derive(Debug, Clone)]
pub struct AutoTierController {
    tier: usize,
    estimated_budget_kbps: u32,
    min_rtt_ms: Option<u32>,
    stable_ticks: u8,
    budget_window: VecDeque<u32>,
    last_window: Option<Instant>,
    target_fps: u32,
}

impl Default for AutoTierController {
    fn default() -> Self {
        let tier = tier_index(AUTO_START_HEIGHT);
        let bounds = tier_bitrate_bounds(tier_height(tier), 60);
        Self {
            tier,
            estimated_budget_kbps: bounds.max_kbps,
            min_rtt_ms: None,
            stable_ticks: 0,
            budget_window: VecDeque::with_capacity(RESOLUTION_WINDOW_SAMPLES),
            last_window: None,
            target_fps: 60,
        }
    }
}

impl AutoTierController {
    pub fn from_height(height: u32) -> Self {
        let tier = tier_index(height.max(PROFILE_720P));
        let bounds = tier_bitrate_bounds(tier_height(tier), 60);
        Self {
            tier,
            estimated_budget_kbps: bounds.max_kbps,
            ..Self::default()
        }
    }

    pub fn current_height(&self) -> u32 {
        tier_height(self.tier)
    }

    pub fn estimated_budget_kbps(&self) -> u32 {
        self.estimated_budget_kbps
    }

    pub fn moving_avg_budget_kbps(&self) -> u32 {
        if self.budget_window.is_empty() {
            return self.estimated_budget_kbps;
        }
        let sum: u64 = self.budget_window.iter().map(|&v| v as u64).sum();
        (sum / self.budget_window.len() as u64) as u32
    }

    pub fn reset(&mut self, max_height: u32) {
        self.tier = tier_index(max_height.max(PROFILE_720P));
        let bounds = tier_bitrate_bounds(self.current_height(), self.target_fps);
        self.estimated_budget_kbps = bounds.max_kbps;
        self.min_rtt_ms = None;
        self.stable_ticks = 0;
        self.budget_window.clear();
        self.last_window = None;
    }

    pub fn observe(&mut self, sample: TelemetrySample, max_height: u32) -> Option<u32> {
        if !sample.fresh {
            return None;
        }
        if sample.target_fps > 0 {
            self.target_fps = sample.target_fps.clamp(1, 240);
        }
        let max_tier = tier_index(max_height.max(PROFILE_720P));
        self.tier = self.tier.min(max_tier);

        // Track baseline minimum RTT for delay-based congestion detection.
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

        let max_tier_bounds = tier_bitrate_bounds(tier_height(max_tier), self.target_fps);
        let ceiling_kbps = max_tier_bounds
            .base_kbps
            .max(sample.budget_kbps)
            .max(ABR_MIN_BITRATE_KBPS);

        // Effective unrecovered loss (repaired loss is handled by FEC and only suppresses
        // probe-up rather than slashing bitrate unnecessarily).
        let unrecovered_loss_ppm = sample
            .raw_loss_ppm
            .saturating_sub(sample.repaired_loss_ppm)
            .max(sample.application_drop_ppm);

        // --- Loop 1: Fast Bitrate Adaptation (Sunshine + UU UnifiedAIMD) ---
        if unrecovered_loss_ppm > EMERGENCY_LOSS_PPM
            || sample.queue_frames >= SEVERE_QUEUE_FRAMES
            || rtt_inflation >= SEVERE_RTT_INFLATION_MS
        {
            self.stable_ticks = 0;
            self.estimated_budget_kbps =
                ((self.estimated_budget_kbps as u64 * 70) / 100)
                    .max(ABR_MIN_BITRATE_KBPS as u64) as u32;
        } else if unrecovered_loss_ppm > MODERATE_LOSS_PPM
            || sample.queue_frames >= MODERATE_QUEUE_FRAMES
            || rtt_inflation >= MODERATE_RTT_INFLATION_MS
        {
            self.stable_ticks = 0;
            self.estimated_budget_kbps =
                ((self.estimated_budget_kbps as u64 * 90) / 100)
                    .max(ABR_MIN_BITRATE_KBPS as u64) as u32;
        } else if unrecovered_loss_ppm < HEALTHY_LOSS_PPM
            && sample.repaired_loss_ppm < MODERATE_LOSS_PPM
            && sample.queue_frames <= 2
            && rtt_inflation < MODERATE_RTT_INFLATION_MS / 2
        {
            self.stable_ticks = self.stable_ticks.saturating_add(1);
            if self.stable_ticks >= PROBE_UP_STABLE_TICKS {
                // +5% multiplicative with a small +300 kbps additive floor for clean recovery.
                let mult = ((self.estimated_budget_kbps as u64 * 105) / 100) as u32;
                let bumped = mult.max(self.estimated_budget_kbps.saturating_add(300));
                self.estimated_budget_kbps = bumped.min(ceiling_kbps);
            }
        } else {
            self.stable_ticks = 0;
        }

        // Push into 15-sample moving average ring buffer (UU auto-quality window).
        if self.budget_window.len() >= RESOLUTION_WINDOW_SAMPLES {
            self.budget_window.pop_front();
        }
        self.budget_window.push_back(self.estimated_budget_kbps);

        if self.budget_window.len() < RESOLUTION_WARMUP_SAMPLES {
            return None;
        }

        // --- Loop 2: Slow Resolution Tier Selection (UU 15-sample average) ---
        let avg_kbps = self.moving_avg_budget_kbps();
        let cur_bounds = tier_bitrate_bounds(self.current_height(), self.target_fps);

        // Downshift only once sustained moving-average bitrate has been squeezed down to the
        // current tier's minimum. Respect UU's 1080p soft floor unless severely constrained.
        if self.tier > 0 && avg_kbps <= cur_bounds.min_kbps {
            let allow_drop = if self.tier == 1 {
                avg_kbps <= SOFT_1080P_FLOOR_KBPS
            } else {
                true
            };
            if allow_drop {
                self.tier -= 1;
                self.budget_window.clear();
                self.stable_ticks = 0;
                return Some(self.current_height());
            }
        }

        // Upshift only when moving-average bitrate exceeds current max AND next tier's
        // midpoint `(next.min + next.max) / 2`, with near-zero loss (UU hysteresis).
        if self.tier < max_tier
            && unrecovered_loss_ppm < 2_000
            && sample.repaired_loss_ppm < HEALTHY_LOSS_PPM
            && sample.queue_frames <= 1
        {
            let next_bounds = tier_bitrate_bounds(tier_height(self.tier + 1), self.target_fps);
            let next_midpoint = (next_bounds.min_kbps + next_bounds.max_kbps) / 2;
            if avg_kbps > cur_bounds.max_kbps && avg_kbps > next_midpoint {
                self.tier += 1;
                self.budget_window.clear();
                self.stable_ticks = 0;
                return Some(self.current_height());
            }
        }

        None
    }

    pub fn observe_window(
        &mut self,
        now: Instant,
        sample: TelemetrySample,
        max_height: u32,
    ) -> AutoTierDecision {
        let Some(last_window) = self.last_window else {
            self.last_window = Some(now);
            return AutoTierDecision::Hold;
        };
        if now.duration_since(last_window) < Duration::from_millis(900) {
            return AutoTierDecision::Hold;
        }
        self.last_window = Some(now);
        let previous_height = self.current_height();
        match self.observe(sample, max_height) {
            Some(height) if height > previous_height => AutoTierDecision::StepUp,
            Some(_) => AutoTierDecision::StepDown,
            None => AutoTierDecision::Hold,
        }
    }

    pub fn observe_client_sample(
        &mut self,
        now: Instant,
        encoded_fps: u32,
        decoded_fps_x100: u32,
        queued_frames: u32,
        source_height: u32,
    ) -> Option<u32> {
        let desired_fps = encoded_fps.max(1);
        let reported_fps = decoded_fps_x100 / 100;
        let starved_ppm = if reported_fps.saturating_mul(4) < desired_fps * 3 {
            30_000
        } else {
            0
        };
        let previous_height = self.current_height();
        let decision = self.observe_window(
            now,
            TelemetrySample {
                budget_kbps: self.estimated_budget_kbps,
                sent_kbps: 0,
                raw_loss_ppm: 0,
                repaired_loss_ppm: starved_ppm,
                application_drop_ppm: 0,
                rtt_ms: 0,
                jitter_ms: 0,
                queue_frames: queued_frames,
                target_fps: desired_fps,
                fresh: true,
            },
            source_height,
        );
        match decision {
            AutoTierDecision::StepUp => Some(self.current_height()),
            AutoTierDecision::StepDown => {
                debug_assert!(self.current_height() < previous_height);
                Some(self.current_height())
            }
            AutoTierDecision::Hold => None,
        }
    }
}

/// GameViewer 4.46 hardware encoder reconfigure debounce & FPS hysteresis controller
/// (`+10% / +10Mbps` up, `-5% / -5Mbps` down, FPS delta `> 5`, rapid +25% FPS upshift,
/// slow 5-sample / 4000ms FPS downshift).
#[derive(Debug, Clone)]
pub struct EncoderRateGuard {
    applied_bitrate_kbps: u32,
    applied_fps: u32,
    max_fps: u32,
    last_observed_fps: u32,
    downshift_candidates: VecDeque<u32>,
    downshift_started: Option<Instant>,
}

impl Default for EncoderRateGuard {
    fn default() -> Self {
        Self::new(0, 60)
    }
}

impl EncoderRateGuard {
    const DOWNSHIFT_SAMPLES: usize = 5;
    const DOWNSHIFT_DURATION: Duration = Duration::from_millis(4_000);
    const FPS_STEP: u32 = 5;

    pub fn new(initial_bitrate_kbps: u32, max_fps: u32) -> Self {
        let max_fps = max_fps.max(1);
        Self {
            applied_bitrate_kbps: initial_bitrate_kbps,
            applied_fps: max_fps,
            max_fps,
            last_observed_fps: 0,
            downshift_candidates: VecDeque::with_capacity(Self::DOWNSHIFT_SAMPLES),
            downshift_started: None,
        }
    }

    /// Returns `true` if `target_bitrate_kbps` differs significantly enough from the last
    /// applied hardware rate to justify an encoder `SetRate` call.
    pub fn should_apply_bitrate(&mut self, target_bitrate_kbps: u32) -> bool {
        let target = target_bitrate_kbps.max(super::bitrate_policy::MIN_BITRATE_KBPS);
        if self.applied_bitrate_kbps == 0 {
            self.applied_bitrate_kbps = target;
            return true;
        }
        let applied = self.applied_bitrate_kbps;
        let significant = if target > applied {
            let delta = target - applied;
            delta >= 10_000 || (delta as u64 * 100) >= (applied as u64 * 10)
        } else if target < applied {
            let delta = applied - target;
            delta >= 5_000 || (delta as u64 * 100) >= (applied as u64 * 5)
        } else {
            false
        };
        if significant {
            self.applied_bitrate_kbps = target;
        }
        significant
    }

    pub fn applied_bitrate_kbps(&self) -> u32 {
        self.applied_bitrate_kbps
    }

    /// Updates the configured encoder FPS with rapid upshift (+25% -> immediate `max_fps`)
    /// and conservative 5-sample / 4s downshift (GameViewer 4.46 `0x180adde70`).
    /// Returns `Some(new_fps)` only when FPS changed by more than 5 fps.
    pub fn observe_fps(&mut self, observed_fps: u32, max_fps: u32, now: Instant) -> Option<u32> {
        let max_fps = max_fps.max(1);
        self.max_fps = max_fps;
        let min_fps = 30u32.min(max_fps);
        let prev_obs = self.last_observed_fps;
        self.last_observed_fps = observed_fps;

        // Rapid upshift on >= +25% jump.
        if prev_obs > 0 && observed_fps * 100 >= prev_obs * 125 && self.applied_fps < max_fps {
            self.downshift_candidates.clear();
            self.downshift_started = None;
            let diff = max_fps.abs_diff(self.applied_fps);
            self.applied_fps = max_fps;
            return (diff > Self::FPS_STEP).then_some(max_fps);
        }

        // Standard candidate: ceil(observed * 1.10) rounded up to 5-fps tier.
        let with_headroom = (observed_fps * 110).div_ceil(100).clamp(min_fps, max_fps);
        let rem = (with_headroom - min_fps) % Self::FPS_STEP;
        let candidate = if rem == 0 {
            with_headroom
        } else {
            (with_headroom + (Self::FPS_STEP - rem)).min(max_fps)
        };

        if candidate >= self.applied_fps {
            self.downshift_candidates.clear();
            self.downshift_started = None;
            let diff = candidate.abs_diff(self.applied_fps);
            if diff > Self::FPS_STEP {
                self.applied_fps = candidate;
                return Some(candidate);
            }
            return None;
        }

        // Slow downshift window.
        let started = *self.downshift_started.get_or_insert(now);
        if self.downshift_candidates.len() >= Self::DOWNSHIFT_SAMPLES {
            self.downshift_candidates.pop_front();
        }
        self.downshift_candidates.push_back(candidate);

        if self.downshift_candidates.len() >= Self::DOWNSHIFT_SAMPLES
            && now.duration_since(started) >= Self::DOWNSHIFT_DURATION
        {
            let monotonic_non_increasing = self
                .downshift_candidates
                .iter()
                .zip(self.downshift_candidates.iter().skip(1))
                .all(|(a, b)| b <= a);
            let chosen = if monotonic_non_increasing {
                *self.downshift_candidates.back().unwrap_or(&candidate)
            } else {
                *self.downshift_candidates.iter().max().unwrap_or(&candidate)
            };
            self.downshift_candidates.clear();
            self.downshift_started = None;
            let diff = self.applied_fps.abs_diff(chosen);
            if diff > Self::FPS_STEP {
                self.applied_fps = chosen;
                return Some(chosen);
            }
        }
        None
    }
}

/// Sunshine `frame_budget.cpp` heuristic: estimates whether encoding stays within 65% of
/// the frame interval and returns a recommended quality/complexity cap `(0.35..=1.0)` when
/// measured encode latency exceeds budget.
pub fn frame_budget_quality_cap(fps: u32, encode_ms: f64) -> f32 {
    if fps == 0 || encode_ms <= 0.0 {
        return 1.0;
    }
    let budget_ms = (1000.0 / fps as f64) * 0.65;
    if encode_ms <= budget_ms {
        1.0
    } else {
        ((budget_ms / encode_ms) as f32).clamp(0.35, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(budget_kbps: u32, sent_kbps: u32, loss_ppm: u32) -> TelemetrySample {
        TelemetrySample {
            budget_kbps,
            sent_kbps,
            raw_loss_ppm: loss_ppm,
            repaired_loss_ppm: 0,
            application_drop_ppm: 0,
            rtt_ms: 10,
            jitter_ms: 1,
            queue_frames: 0,
            target_fps: 60,
            fresh: true,
        }
    }

    #[test]
    fn native_and_auto_ignore_unneeded_dimensions() {
        let native = StreamRequest {
            width: 800,
            height: 600,
            ..StreamRequest::native(0, 1)
        }
        .validate(1920, 1080)
        .unwrap();
        assert_eq!(native.target_size(1920, 1080), (1920, 1080));
        let auto = StreamRequest {
            width: 640,
            height: 0,
            ..StreamRequest::auto(0, 1)
        }
        .validate(3840, 2160)
        .unwrap();
        assert_eq!(auto.target_size(3840, 2160), (1920, 1080));
    }

    #[test]
    fn dimensions_preserve_aspect_ratio_and_even_alignment() {
        assert_eq!(fit_to_height(3440, 1440, 1080), (2580, 1080));
        assert_eq!(fit_to_height(1366, 768, 720), (1280, 720));
        assert_eq!(fit_inside(3840, 2160, 1920, 1080), (1920, 1080));
        assert_eq!(fit_inside(3440, 1440, 1920, 1080), (1920, 804));
    }

    #[test]
    fn healthy_high_motion_never_downshifts_to_720p() {
        // Previously, sent_kbps == 95% of target_bitrate_kbps triggered downshift in 3s!
        let mut controller = AutoTierController::default();
        assert_eq!(controller.current_height(), 1080);
        for _ in 0..30 {
            let s = TelemetrySample {
                budget_kbps: 10_000,
                sent_kbps: 10_500, // healthy VBR encoder outputting at/above target during motion
                raw_loss_ppm: 0,
                repaired_loss_ppm: 0,
                application_drop_ppm: 0,
                rtt_ms: 6,
                jitter_ms: 1,
                queue_frames: 1, // single transient frame must NOT be treated as 10% loss
                target_fps: 60,
                fresh: true,
            };
            controller.observe(s, 2160);
        }
        assert!(
            controller.current_height() >= 1080,
            "healthy LAN session must stay >= 1080p, got {}",
            controller.current_height()
        );
    }

    #[test]
    fn bitrate_drops_before_resolution_and_recovers_on_clean_link() {
        let mut controller = AutoTierController::from_height(1440);
        assert_eq!(controller.current_height(), 1440);
        let initial_budget = controller.estimated_budget_kbps();

        // 2 seconds of 8% loss slashes bitrate first, WITHOUT dropping resolution yet.
        controller.observe(sample(20_000, 15_000, 80_000), 2160);
        controller.observe(sample(20_000, 12_000, 80_000), 2160);
        assert!(controller.estimated_budget_kbps() < initial_budget);
        assert_eq!(controller.current_height(), 1440);

        // Sustained severe loss eventually drains moving-average below 1440p min -> 1080p.
        for _ in 0..15 {
            controller.observe(sample(20_000, 5_000, 80_000), 2160);
        }
        assert!(controller.current_height() <= 1080);

        // Sustained clean link probes bitrate back up and eventually steps resolution back up.
        let mut stepped_up = false;
        for _ in 0..80 {
            if let Some(h) = controller.observe(sample(30_000, 10_000, 0), 2160) {
                if h >= 1440 {
                    stepped_up = true;
                    break;
                }
            }
        }
        assert!(stepped_up, "expected clean link to recover back to >= 1440p");
    }

    #[test]
    fn empty_samples_do_not_move_the_tier() {
        let mut controller = AutoTierController::default();
        for _ in 0..60 {
            controller.observe(
                TelemetrySample {
                    fresh: false,
                    ..sample(1, 1, 1_000_000)
                },
                2160,
            );
        }
        assert_eq!(controller.current_height(), 1080);
    }

    #[test]
    fn auto_tier_requires_one_second_between_samples() {
        let mut controller = AutoTierController::from_height(1440);
        let start = Instant::now();
        let severe = sample(20_000, 10_000, 100_000);
        assert_eq!(controller.observe_window(start, severe, 2160), AutoTierDecision::Hold);
        assert_eq!(
            controller.observe_window(start + Duration::from_millis(500), severe, 2160),
            AutoTierDecision::Hold
        );
        // After sustained 1Hz windows under severe loss, eventually steps down.
        let mut dropped = false;
        for sec in 1..=20 {
            if controller.observe_window(start + Duration::from_secs(sec), severe, 2160)
                == AutoTierDecision::StepDown
            {
                dropped = true;
                break;
            }
        }
        assert!(dropped);
    }

    #[test]
    fn encoder_rate_guard_asymmetric_thresholds_and_fps_hysteresis() {
        let mut guard = EncoderRateGuard::new(20_000, 120);
        // +5% up (< 10% and < 10Mbps) -> debounced.
        assert!(!guard.should_apply_bitrate(21_000));
        // +10% up -> applied.
        assert!(guard.should_apply_bitrate(22_000));
        // -3% down (< 5%) -> debounced.
        assert!(!guard.should_apply_bitrate(21_400));
        // -6% down -> applied.
        assert!(guard.should_apply_bitrate(20_500));

        // FPS downshift requires 5 samples + 4 seconds.
        let t0 = Instant::now();
        for i in 0..4 {
            assert!(guard.observe_fps(50, 120, t0 + Duration::from_millis(i * 900)).is_none());
        }
        let down = guard.observe_fps(50, 120, t0 + Duration::from_millis(4_100));
        assert_eq!(down, Some(55)); // ceil(50*1.10)=55

        // Rapid +25% jump immediately restores max_fps=120!
        let up = guard.observe_fps(70, 120, t0 + Duration::from_millis(4_500));
        assert_eq!(up, Some(120));
    }
}
