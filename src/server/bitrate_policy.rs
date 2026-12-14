use hbb_common::anyhow::{anyhow, Result};

pub const MIN_BITRATE_KBPS: u32 = 200;
pub const MAX_BITRATE_KBPS: u32 = 150_000;
pub const MIN_FPS: u32 = 5;
pub const MAX_FPS: u32 = 240;
pub const LEGACY_QUALITY_MIN_PERCENT: i32 = 10;
pub const LEGACY_QUALITY_MAX_PERCENT: i32 = 2000;

/// Approximates an upstream/legacy RustDesk `custom_image_quality` percentage (`10..=2000`)
/// from a target bitrate in kb/s at the given remote display resolution.
///
/// Upstream RustDesk maps `percent` to `ratio = (percent * 2) / 100.0` (so `50%` is `1.0`,
/// `2000%` is `40.0`) and computes target bitrate monotonically via `scrap::calc_legacy_bitrate`.
/// Values above `2000%` stay clamped at `2000%` so they never exceed upstream's cap or the
/// 12-bit `0xFFF` wire mask.
pub fn target_kbps_to_legacy_quality_percent(target_kbps: u32, width: u32, height: u32) -> i32 {
    let w = if width > 0 { width as usize } else { 1920 };
    let h = if height > 0 { height as usize } else { 1080 };
    let max_kbps = scrap::calc_legacy_bitrate(
        w,
        h,
        (LEGACY_QUALITY_MAX_PERCENT * 2) as f32 / 100.0,
        false,
    );
    if target_kbps >= max_kbps {
        return LEGACY_QUALITY_MAX_PERCENT;
    }
    let min_kbps = scrap::calc_legacy_bitrate(
        w,
        h,
        (LEGACY_QUALITY_MIN_PERCENT * 2) as f32 / 100.0,
        false,
    );
    if target_kbps <= min_kbps {
        return LEGACY_QUALITY_MIN_PERCENT;
    }
    let mut lo = LEGACY_QUALITY_MIN_PERCENT;
    let mut hi = LEGACY_QUALITY_MAX_PERCENT;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let kbps = scrap::calc_legacy_bitrate(w, h, (mid * 2) as f32 / 100.0, false);
        if kbps < target_kbps {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo.clamp(LEGACY_QUALITY_MIN_PERCENT, LEGACY_QUALITY_MAX_PERCENT)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomVideoPolicy {
    pub target_bitrate_kbps: u32,
    pub reference_bitrate_kbps: u32,
    pub min_fps: u32,
    pub max_fps: u32,
}

impl CustomVideoPolicy {
    pub fn parse(target: &str, reference: &str, min_fps: &str, max_fps: &str) -> Result<Self> {
        let target_bitrate_kbps = parse_u32(target, "custom bitrate")?;
        let reference_bitrate_kbps = parse_u32(reference, "reference bitrate")?;
        let min_fps = parse_u32(min_fps, "minimum FPS")?;
        let max_fps = parse_u32(max_fps, "maximum FPS")?;
        Self::bounded(
            target_bitrate_kbps,
            reference_bitrate_kbps,
            min_fps,
            max_fps,
        )
    }

    pub fn bounded(
        target_bitrate_kbps: u32,
        reference_bitrate_kbps: u32,
        min_fps: u32,
        max_fps: u32,
    ) -> Result<Self> {
        if !(MIN_BITRATE_KBPS..=MAX_BITRATE_KBPS).contains(&target_bitrate_kbps) {
            return Err(anyhow!(
                "custom bitrate must be {MIN_BITRATE_KBPS}..={MAX_BITRATE_KBPS} kb/s"
            ));
        }
        if !(MIN_BITRATE_KBPS..=MAX_BITRATE_KBPS).contains(&reference_bitrate_kbps) {
            return Err(anyhow!(
                "reference bitrate must be {MIN_BITRATE_KBPS}..={MAX_BITRATE_KBPS} kb/s"
            ));
        }
        if reference_bitrate_kbps > target_bitrate_kbps {
            return Err(anyhow!(
                "reference bitrate must not exceed the target bitrate"
            ));
        }
        if !(MIN_FPS..=MAX_FPS).contains(&min_fps) {
            return Err(anyhow!("minimum FPS must be {MIN_FPS}..={MAX_FPS}"));
        }
        if !(min_fps..=MAX_FPS).contains(&max_fps) {
            return Err(anyhow!("maximum FPS must be {min_fps}..={MAX_FPS}"));
        }
        Ok(Self {
            target_bitrate_kbps,
            reference_bitrate_kbps,
            min_fps,
            max_fps,
        })
    }
}

fn parse_u32(value: &str, label: &str) -> Result<u32> {
    value
        .trim()
        .parse()
        .map_err(|_| anyhow!("invalid {label}: {value:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_policy_parses_explicit_units_and_fps_group() {
        let policy = CustomVideoPolicy::parse("3000", "2000", "15", "60").unwrap();
        assert_eq!(
            policy,
            CustomVideoPolicy {
                target_bitrate_kbps: 3000,
                reference_bitrate_kbps: 2000,
                min_fps: 15,
                max_fps: 60,
            }
        );
    }

    #[test]
    fn custom_policy_rejects_inverted_fps_group() {
        assert!(CustomVideoPolicy::parse("3000", "5000", "60", "30").is_err());
        assert!(CustomVideoPolicy::parse("3000", "5000", "15", "60").is_err());
        assert!(CustomVideoPolicy::parse("3000", "3000", "5", "240").is_ok());
        assert!(CustomVideoPolicy::parse("150000", "85000", "5", "60").is_ok());
        assert!(CustomVideoPolicy::parse("150001", "85000", "5", "60").is_err());
        assert!(CustomVideoPolicy::bounded(3000, 5000, 5, MAX_FPS + 1).is_err());
    }
}
