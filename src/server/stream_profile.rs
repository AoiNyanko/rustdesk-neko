use hbb_common::{anyhow::anyhow, ResultType};

pub const PROFILE_720P: u32 = 720;
pub const PROFILE_1080P: u32 = 1080;
pub const PROFILE_1440P: u32 = 1440;
pub const PROFILE_2160P: u32 = 2160;
pub const TIER_HEIGHTS: [u32; 4] = [PROFILE_720P, PROFILE_1080P, PROFILE_1440P, PROFILE_2160P];
pub const AUTO_START_HEIGHT: u32 = PROFILE_1080P;
pub const EDGE_ALIGN: u32 = 2;

const DOWNSHIFT_BUDGET_PERCENT: u32 = 85;
const DOWNSHIFT_LOSS_PPM: u32 = 50_000;
const DOWNSHIFT_BAD_SAMPLES: u8 = 3;
const UPSHIFT_BUDGET_PERCENT: u32 = 125;
const UPSHIFT_LOSS_PPM: u32 = 10_000;
const UPSHIFT_GOOD_SAMPLES: u8 = 15;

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
            StreamMode::Fixed => fit_inside(
                source_width,
                source_height,
                self.width,
                self.height,
            ),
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

#[derive(Debug, Clone, Copy)]
pub struct TelemetrySample {
    pub budget_kbps: u32,
    pub sent_kbps: u32,
    pub raw_loss_ppm: u32,
    pub repaired_loss_ppm: u32,
    pub application_drop_ppm: u32,
    pub fresh: bool,
}

impl TelemetrySample {
    pub fn is_bad(self) -> bool {
        if !self.fresh {
            return false;
        }
        self.raw_loss_ppm > DOWNSHIFT_LOSS_PPM
            || (self.budget_kbps > 0
                && (self.sent_kbps as u64 * 100)
                    > self.budget_kbps as u64 * DOWNSHIFT_BUDGET_PERCENT as u64)
            || self.application_drop_ppm > DOWNSHIFT_LOSS_PPM
    }

    pub fn permits_upshift(self) -> bool {
        self.fresh
            && self.budget_kbps > 0
            && self.sent_kbps as u64
                <= self.budget_kbps as u64 * 100 / UPSHIFT_BUDGET_PERCENT as u64
            && self.raw_loss_ppm < UPSHIFT_LOSS_PPM
            && self.repaired_loss_ppm < UPSHIFT_LOSS_PPM
            && self.application_drop_ppm < UPSHIFT_LOSS_PPM
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoTierDecision {
    Hold,
    StepUp,
    StepDown,
}

#[derive(Debug, Clone)]
pub struct AutoTierController {
    tier: usize,
    bad_seconds: u8,
    good_seconds: u8,
    last_window: Option<std::time::Instant>,
}

impl Default for AutoTierController {
    fn default() -> Self {
        Self {
            tier: tier_index(AUTO_START_HEIGHT),
            bad_seconds: 0,
            good_seconds: 0,
            last_window: None,
        }
    }
}

impl AutoTierController {
    pub fn from_height(height: u32) -> Self {
        let mut controller = Self::default();
        controller.tier = tier_index(height.max(PROFILE_720P));
        controller
    }

    pub fn current_height(&self) -> u32 {
        tier_height(self.tier)
    }

    pub fn reset(&mut self, max_height: u32) {
        self.tier = tier_index(max_height.max(PROFILE_720P));
        self.bad_seconds = 0;
        self.good_seconds = 0;
        self.last_window = None;
    }

    pub fn observe(&mut self, sample: TelemetrySample, max_height: u32) -> Option<u32> {
        if !sample.fresh {
            return None;
        }
        let max_tier = tier_index(max_height.max(PROFILE_720P));
        self.tier = self.tier.min(max_tier);
        if sample.is_bad() {
            self.good_seconds = 0;
            self.bad_seconds = self.bad_seconds.saturating_add(1);
            if self.bad_seconds >= DOWNSHIFT_BAD_SAMPLES && self.tier > 0 {
                self.tier -= 1;
                self.bad_seconds = 0;
                return Some(self.current_height());
            }
            return None;
        }
        self.bad_seconds = 0;
        if sample.permits_upshift() {
            self.good_seconds = self.good_seconds.saturating_add(1);
            if self.good_seconds >= UPSHIFT_GOOD_SAMPLES && self.tier < max_tier {
                self.tier += 1;
                self.good_seconds = 0;
                return Some(self.current_height());
            }
        } else {
            self.good_seconds = 0;
        }
        None
    }

    pub fn observe_window(
        &mut self,
        now: std::time::Instant,
        sample: TelemetrySample,
        max_height: u32,
    ) -> AutoTierDecision {
        let Some(last_window) = self.last_window else {
            self.last_window = Some(now);
            return AutoTierDecision::Hold;
        };
        if now.duration_since(last_window) < std::time::Duration::from_millis(900) {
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
        now: std::time::Instant,
        encoded_fps: u32,
        decoded_fps_x100: u32,
        queued_frames: u32,
        source_height: u32,
    ) -> Option<u32> {
        let desired_fps = encoded_fps.max(1);
        let reported_fps = decoded_fps_x100 / 100;
        let congestion_ppm = queued_frames.min(10).saturating_mul(100_000);
        let starved_ppm = if reported_fps.saturating_mul(4) < desired_fps * 3 {
            100_000
        } else {
            0
        };
        let previous_height = self.current_height();
        let decision = self.observe_window(
            now,
            TelemetrySample {
                budget_kbps: 1,
                sent_kbps: 0,
                raw_loss_ppm: congestion_ppm,
                repaired_loss_ppm: starved_ppm,
                application_drop_ppm: congestion_ppm,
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
    fn auto_mode_starts_at_1080_and_changes_one_tier_at_a_time() {
        let mut controller = AutoTierController::default();
        assert_eq!(controller.current_height(), 1080);
        for _ in 0..=3 {
            controller.observe(sample(10_000, 9_500, 0), 2160);
        }
        assert_eq!(controller.current_height(), 720);
        for _ in 0..=15 {
            controller.observe(sample(10_000, 1_000, 0), 2160);
        }
        assert_eq!(controller.current_height(), 1080);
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
        let mut controller = AutoTierController::default();
        let start = std::time::Instant::now();
        let repeated = TelemetrySample {
            budget_kbps: 10_000,
            sent_kbps: 9_500,
            raw_loss_ppm: 100_000,
            repaired_loss_ppm: 0,
            application_drop_ppm: 100_000,
            fresh: true,
        };
        assert_eq!(controller.observe_window(start, repeated, 2160), AutoTierDecision::Hold);
        assert_eq!(controller.observe_window(start + std::time::Duration::from_millis(500), repeated, 2160), AutoTierDecision::Hold);
        assert_eq!(controller.observe_window(start + std::time::Duration::from_millis(1000), repeated, 2160), AutoTierDecision::Hold);
        assert_eq!(controller.observe_window(start + std::time::Duration::from_millis(2000), repeated, 2160), AutoTierDecision::Hold);
        assert_eq!(controller.observe_window(start + std::time::Duration::from_millis(3000), repeated, 2160), AutoTierDecision::StepDown);
    }

    #[test]
    fn healthy_windows_raise_after_fifteen_seconds() {
        let mut controller = AutoTierController::from_height(720);
        let start = std::time::Instant::now();
        let healthy = TelemetrySample {
            budget_kbps: 10_000,
            sent_kbps: 1_000,
            raw_loss_ppm: 0,
            repaired_loss_ppm: 0,
            application_drop_ppm: 0,
            fresh: true,
        };
        for second in 0..=14 {
            assert_eq!(controller.observe_window(start + std::time::Duration::from_secs(second), healthy, 2160), AutoTierDecision::Hold);
        }
        assert_eq!(controller.observe_window(start + std::time::Duration::from_secs(15), healthy, 2160), AutoTierDecision::StepUp);
    }
}
