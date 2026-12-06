use crate::CodecFormat;
use hbb_common::{
    config::Config,
    lazy_static, log,
    serde_derive::{Deserialize, Serialize},
    serde_json,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

pub const MODE_FOLLOW_ACTIVE_DISPLAY: &str = "follow_active_display";
pub const MODE_PREFER_GPU: &str = "prefer_gpu";

pub const BACKEND_AUTO: &str = "auto";
pub const BACKEND_NVENC: &str = "nvenc";
pub const BACKEND_QSV: &str = "qsv";
pub const BACKEND_AMF: &str = "amf";
pub const BACKEND_SOFTWARE: &str = "software";

/// Per-(adapter, backend, codec, vram/ram) cooldown after a transient encoder failure.
/// Replaces the legacy global `HwCodecConfig::clear()` wipe so one failing/removed GPU
/// never disables hardware acceleration on healthy remaining GPUs.
pub const CANDIDATE_COOLDOWN: Duration = Duration::from_secs(30);

fn default_auto() -> String {
    BACKEND_AUTO.to_owned()
}

fn default_true() -> bool {
    true
}

fn default_mode() -> String {
    MODE_FOLLOW_ACTIVE_DISPLAY.to_owned()
}

/// Stable GPU identity derived from DXGI `DXGI_ADAPTER_DESC1` (or vendor fallback on non-Windows).
/// Unlike LUID, this survives reboots and eGPU/driver hot-plugs so offline cards stay preserved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct GpuKey {
    pub vendor_id: u32,
    pub device_id: u32,
    #[serde(default)]
    pub subsys_id: u32,
    #[serde(default)]
    pub instance_index: u32,
    #[serde(default)]
    pub name: String,
}

impl GpuKey {
    pub fn id_string(&self) -> String {
        format!(
            "{:04x}:{:04x}:{:08x}:{}",
            self.vendor_id, self.device_id, self.subsys_id, self.instance_index
        )
    }

    pub fn vendor_backend(&self) -> Option<&'static str> {
        vendor_id_to_backend(self.vendor_id)
    }

    pub fn matches_exact(&self, other: &GpuKey) -> bool {
        self.vendor_id == other.vendor_id
            && self.device_id == other.device_id
            && self.subsys_id == other.subsys_id
            && self.instance_index == other.instance_index
    }

    pub fn matches_model(&self, other: &GpuKey) -> bool {
        self.vendor_id != 0
            && self.vendor_id == other.vendor_id
            && self.device_id != 0
            && self.device_id == other.device_id
    }

    pub fn matches_vendor(&self, other: &GpuKey) -> bool {
        self.vendor_id != 0 && self.vendor_id == other.vendor_id
    }
}

pub fn vendor_id_to_backend(vendor_id: u32) -> Option<&'static str> {
    match vendor_id {
        0x10DE => Some(BACKEND_NVENC),
        0x8086 => Some(BACKEND_QSV),
        0x1002 | 0x1022 => Some(BACKEND_AMF),
        _ => None,
    }
}

pub fn backend_to_vendor_id(backend: &str) -> Option<u32> {
    match backend.to_ascii_lowercase().as_str() {
        BACKEND_NVENC => Some(0x10DE),
        BACKEND_QSV => Some(0x8086),
        BACKEND_AMF => Some(0x1002),
        _ => None,
    }
}

pub fn hwram_name_to_backend(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("nvenc") {
        BACKEND_NVENC
    } else if lower.contains("qsv") || lower.contains("mfx") {
        BACKEND_QSV
    } else if lower.contains("amf") {
        BACKEND_AMF
    } else {
        BACKEND_AUTO
    }
}

#[cfg(feature = "vram")]
pub fn driver_to_backend(vendor: hwcodec::common::Driver) -> &'static str {
    match vendor {
        hwcodec::common::Driver::NV => BACKEND_NVENC,
        hwcodec::common::Driver::MFX => BACKEND_QSV,
        hwcodec::common::Driver::AMF => BACKEND_AMF,
        hwcodec::common::Driver::FFMPEG => BACKEND_AUTO,
    }
}

pub fn codec_to_str(codec: CodecFormat) -> &'static str {
    match codec {
        CodecFormat::H264 => "h264",
        CodecFormat::H265 => "h265",
        CodecFormat::AV1 => "av1",
        CodecFormat::VP9 => "vp9",
        CodecFormat::VP8 => "vp8",
        CodecFormat::Unknown => "unknown",
    }
}

pub fn str_to_codec(s: &str) -> Option<CodecFormat> {
    match s.trim().to_ascii_lowercase().as_str() {
        "h264" => Some(CodecFormat::H264),
        "h265" | "hevc" => Some(CodecFormat::H265),
        "av1" => Some(CodecFormat::AV1),
        "vp9" => Some(CodecFormat::VP9),
        "vp8" => Some(CodecFormat::VP8),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DxgiAdapterInfo {
    pub key: GpuKey,
    pub luid: i64,
    pub has_active_output: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub is_virtual: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedGpu {
    pub key: GpuKey,
    pub luid: i64,
    pub online: bool,
    pub active_display: bool,
    pub backends: Vec<String>,
    pub codecs_vram: Vec<String>,
    pub codecs_hwram: Vec<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub is_virtual: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecOverride {
    pub codec: String,
    #[serde(default = "default_auto")]
    pub backend: String,
    #[serde(default)]
    pub gpu: Option<GpuKey>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderAffinityConfig {
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub preferred_gpu: Option<GpuKey>,
    #[serde(default)]
    pub host_codec_order: Vec<String>,
    #[serde(default)]
    pub overrides: Vec<CodecOverride>,
    #[serde(default)]
    pub known_gpus: Vec<GpuKey>,
}

impl Default for EncoderAffinityConfig {
    fn default() -> Self {
        Self {
            mode: default_mode(),
            preferred_gpu: None,
            host_codec_order: Vec::new(),
            overrides: Vec::new(),
            known_gpus: Vec::new(),
        }
    }
}

impl EncoderAffinityConfig {
    pub fn normalized(mut self) -> Self {
        if self.mode != MODE_PREFER_GPU {
            self.mode = MODE_FOLLOW_ACTIVE_DISPLAY.to_owned();
        }
        self.host_codec_order = self
            .host_codec_order
            .into_iter()
            .filter_map(|c| str_to_codec(&c).map(|fmt| codec_to_str(fmt).to_owned()))
            .collect();
        let mut seen_codecs = HashSet::new();
        self.host_codec_order
            .retain(|c| seen_codecs.insert(c.clone()));
        for ov in &mut self.overrides {
            if let Some(fmt) = str_to_codec(&ov.codec) {
                ov.codec = codec_to_str(fmt).to_owned();
            }
            ov.backend = match ov.backend.trim().to_ascii_lowercase().as_str() {
                BACKEND_NVENC => BACKEND_NVENC.to_owned(),
                BACKEND_QSV => BACKEND_QSV.to_owned(),
                BACKEND_AMF => BACKEND_AMF.to_owned(),
                BACKEND_SOFTWARE => BACKEND_SOFTWARE.to_owned(),
                _ => BACKEND_AUTO.to_owned(),
            };
        }
        // Keep only one override per codec (last wins if duplicate)
        let mut deduped = Vec::new();
        let mut seen = HashSet::new();
        for ov in self.overrides.into_iter().rev() {
            if str_to_codec(&ov.codec).is_some() && seen.insert(ov.codec.clone()) {
                deduped.push(ov);
            }
        }
        deduped.reverse();
        self.overrides = deduped;
        self.prune_unreferenced_known_gpus();
        self
    }

    /// Keep only GPUs explicitly referenced by `preferred_gpu` or `overrides` in `known_gpus`,
    /// so transient/virtual display adapters (VDD) or unpinned cards never accumulate as ghost
    /// "offline" entries across driver updates, reboots, or virtual-monitor plug/unplug cycles.
    fn prune_unreferenced_known_gpus(&mut self) {
        let mut referenced: Vec<GpuKey> = Vec::new();
        let mut push_ref = |gpu: &GpuKey| {
            if !referenced.iter().any(|k| k.matches_exact(gpu)) {
                referenced.push(gpu.clone());
            }
        };
        if let Some(pref) = &self.preferred_gpu {
            push_ref(pref);
        }
        for ov in &self.overrides {
            if let Some(gpu) = &ov.gpu {
                push_ref(gpu);
            }
        }
        // Preserve display names already cached in `known_gpus` if the reference omitted one.
        for item in &mut referenced {
            if item.name.is_empty() {
                if let Some(prev) = self.known_gpus.iter().find(|k| k.matches_exact(item)) {
                    item.name = prev.name.clone();
                }
            }
        }
        self.known_gpus = referenced;
    }

    pub fn override_for(&self, codec: CodecFormat) -> Option<&CodecOverride> {
        let name = codec_to_str(codec);
        self.overrides
            .iter()
            .find(|ov| ov.enabled && ov.codec.eq_ignore_ascii_case(name))
    }

    /// Refresh display names for any pinned/referenced GPUs from currently online adapters
    /// without persisting unreferenced transient/virtual adapters as ghost offline cards.
    pub fn merge_online_gpus(&mut self, online: &[GpuKey]) {
        self.prune_unreferenced_known_gpus();
        for gpu in online {
            if let Some(existing) = self.known_gpus.iter_mut().find(|k| k.matches_exact(gpu)) {
                if !gpu.name.is_empty() {
                    existing.name = gpu.name.clone();
                }
            }
            if let Some(pref) = self.preferred_gpu.as_mut() {
                if pref.matches_exact(gpu) && !gpu.name.is_empty() {
                    pref.name = gpu.name.clone();
                }
            }
            for ov in &mut self.overrides {
                if let Some(target) = ov.gpu.as_mut() {
                    if target.matches_exact(gpu) && !gpu.name.is_empty() {
                        target.name = gpu.name.clone();
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AffinitySnapshot {
    pub gpus: Vec<DetectedGpu>,
    pub active_display_luid: i64,
    pub available_backends_by_codec: HashMap<String, Vec<String>>,
    pub config: EncoderAffinityConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FailedCandidateKey {
    luid: i64,
    backend: String,
    codec: String,
    is_vram: bool,
}

lazy_static::lazy_static! {
    static ref FAILED_CANDIDATES: Mutex<HashMap<FailedCandidateKey, Instant>> =
        Mutex::new(HashMap::new());
}

pub fn mark_candidate_failed(luid: i64, backend: &str, codec: CodecFormat, is_vram: bool) {
    let key = FailedCandidateKey {
        luid,
        backend: backend.to_ascii_lowercase(),
        codec: codec_to_str(codec).to_owned(),
        is_vram,
    };
    log::warn!(
        "Marking encoder candidate on {}s cooldown: {:?}",
        CANDIDATE_COOLDOWN.as_secs(),
        key
    );
    FAILED_CANDIDATES
        .lock()
        .unwrap()
        .insert(key, Instant::now());
}

pub fn is_candidate_cooled_down(luid: i64, backend: &str, codec: CodecFormat, is_vram: bool) -> bool {
    let key = FailedCandidateKey {
        luid,
        backend: backend.to_ascii_lowercase(),
        codec: codec_to_str(codec).to_owned(),
        is_vram,
    };
    let mut map = FAILED_CANDIDATES.lock().unwrap();
    if let Some(failed_at) = map.get(&key) {
        if failed_at.elapsed() < CANDIDATE_COOLDOWN {
            return true;
        }
        map.remove(&key);
    }
    false
}

static AFFINITY_GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn affinity_generation() -> u64 {
    AFFINITY_GENERATION.load(Ordering::Relaxed)
}

pub fn notify_affinity_changed() {
    clear_cooldowns();
    AFFINITY_GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub fn clear_cooldowns() {
    FAILED_CANDIDATES.lock().unwrap().clear();
}

pub fn load_config() -> EncoderAffinityConfig {
    let raw = Config::get_option(base::config::keys::OPTION_ENCODER_AFFINITY);
    if raw.trim().is_empty() {
        return EncoderAffinityConfig::default();
    }
    serde_json::from_str::<EncoderAffinityConfig>(&raw)
        .map(|cfg| cfg.normalized())
        .unwrap_or_else(|e| {
            log::warn!("Invalid encoder-affinity config JSON, using defaults: {e}");
            EncoderAffinityConfig::default()
        })
}

/// Select host's preferred codec when controller is in `PreferCodec::Auto`.
/// Returns `None` if host has no custom preference (caller uses default `h265 > h264 > av1/vp9/vp8`).
pub fn select_host_auto_codec(
    config: &EncoderAffinityConfig,
    h265_usable: bool,
    h264_usable: bool,
    av1_usable: bool,
    vp8_usable: bool,
) -> Option<CodecFormat> {
    for name in &config.host_codec_order {
        let Some(codec) = str_to_codec(name) else {
            continue;
        };
        let usable = match codec {
            CodecFormat::H265 => h265_usable,
            CodecFormat::H264 => h264_usable,
            CodecFormat::AV1 => av1_usable,
            CodecFormat::VP9 => true,
            CodecFormat::VP8 => vp8_usable,
            CodecFormat::Unknown => false,
        };
        if usable {
            return Some(codec);
        }
    }
    None
}

/// Match a saved `GpuKey` against currently online GPUs:
/// exact `(vendor, device, subsys, instance)` -> same model `(vendor, device)` -> same vendor.
pub fn resolve_online_gpu<'a>(target: &GpuKey, online: &'a [DetectedGpu]) -> Option<&'a DetectedGpu> {
    online
        .iter()
        .find(|g| g.online && g.key.matches_exact(target))
        .or_else(|| {
            online
                .iter()
                .find(|g| g.online && g.key.matches_model(target))
        })
        .or_else(|| {
            online
                .iter()
                .find(|g| g.online && g.key.matches_vendor(target))
        })
}

/// Pure, testable encoder selection plan step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedEncoder {
    /// Same-GPU zero-copy VRAM hardware encoder on the active capture LUID.
    Vram {
        luid: i64,
        backend: String,
        codec: CodecFormat,
    },
    /// RAM-backed hardware encoder (`h264_qsv`, `hevc_nvenc`, etc.) — also used for Path A cross-GPU.
    HwRam {
        name: String,
        backend: String,
        codec: CodecFormat,
    },
    /// Software fallback (`AOM` for AV1, `VPX` for VP9/VP8).
    Software { codec: CodecFormat },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VramCap {
    pub luid: i64,
    pub backend: String,
    pub codec: CodecFormat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HwRamCap {
    pub name: String,
    pub backend: String,
    pub codec: CodecFormat,
}

fn push_unique_plan(plans: &mut Vec<PlannedEncoder>, item: PlannedEncoder) {
    if !plans.contains(&item) {
        plans.push(item);
    }
}

/// Builds a prioritized, hardware-first, deduplicated list of encoder candidates for one display.
///
/// Priority order:
/// 1. Manual per-codec override (`overrides[codec]`), if enabled
/// 2. Global preferred GPU (`mode == "prefer_gpu"` & `preferred_gpu` online)
/// 3. Active / capture display's own GPU (`capture_luid`) VRAM zero-copy
/// 4. Other online hardware GPUs for the negotiated codec (HWRAM)
/// 5. Other available hardware codec format (e.g. H265 -> H264 or H264 -> H265) before falling to CPU
/// 6. Software safety net (`AV1 -> AOM`, `VP8 -> VP8`, `VP9 -> VP9`)
pub fn plan_encoder_candidates(
    capture_luid: i64,
    negotiated_codec: CodecFormat,
    allow_vram: bool,
    config: &EncoderAffinityConfig,
    gpus: &[DetectedGpu],
    vram_caps: &[VramCap],
    hwram_caps: &[HwRamCap],
    is_cooled_down: impl Fn(i64, &str, CodecFormat, bool) -> bool,
) -> Vec<PlannedEncoder> {
    let mut plans = Vec::new();

    let push_vram = |plans: &mut Vec<PlannedEncoder>,
                     codec: CodecFormat,
                     req_backend: Option<&str>| {
        if !allow_vram || capture_luid == 0 {
            return;
        }
        for cap in vram_caps {
            if cap.codec != codec || cap.luid != capture_luid {
                continue;
            }
            if let Some(b) = req_backend {
                if b != BACKEND_AUTO && !cap.backend.eq_ignore_ascii_case(b) {
                    continue;
                }
            }
            if is_cooled_down(cap.luid, &cap.backend, codec, true) {
                continue;
            }
            push_unique_plan(
                plans,
                PlannedEncoder::Vram {
                    luid: cap.luid,
                    backend: cap.backend.clone(),
                    codec,
                },
            );
        }
    };

    let push_hwram = |plans: &mut Vec<PlannedEncoder>,
                      codec: CodecFormat,
                      req_backend: Option<&str>| {
        for cap in hwram_caps {
            if cap.codec != codec {
                continue;
            }
            if let Some(b) = req_backend {
                if b != BACKEND_AUTO && !cap.backend.eq_ignore_ascii_case(b) {
                    continue;
                }
            }
            if is_cooled_down(0, &cap.backend, codec, false) {
                continue;
            }
            push_unique_plan(
                plans,
                PlannedEncoder::HwRam {
                    name: cap.name.clone(),
                    backend: cap.backend.clone(),
                    codec,
                },
            );
        }
    };

    let push_for_gpu_target = |plans: &mut Vec<PlannedEncoder>,
                               codec: CodecFormat,
                               target_gpu: Option<&GpuKey>,
                               req_backend: &str| {
        if req_backend == BACKEND_SOFTWARE {
            push_unique_plan(plans, PlannedEncoder::Software { codec });
            return;
        }
        let resolved_gpu = target_gpu.and_then(|k| resolve_online_gpu(k, gpus));
        let effective_backend: Option<&str> = if req_backend != BACKEND_AUTO {
            Some(req_backend)
        } else {
            resolved_gpu
                .and_then(|g| g.key.vendor_backend())
                .or_else(|| target_gpu.and_then(|k| k.vendor_backend()))
        };

        if let Some(gpu) = resolved_gpu {
            // Same GPU as active display -> VRAM zero-copy first, then HWRAM on same backend.
            if gpu.luid == capture_luid && capture_luid != 0 {
                push_vram(plans, codec, effective_backend);
            }
            // Cross-GPU (Path A) or same-GPU HWRAM fallback.
            push_hwram(plans, codec, effective_backend);
        } else if target_gpu.is_none() {
            // No specific GPU pinned: prefer active display VRAM matching requested backend, then HWRAM.
            push_vram(plans, codec, effective_backend);
            push_hwram(plans, codec, effective_backend);
        } else if req_backend != BACKEND_AUTO {
            // Pinned GPU is offline, but user explicitly asked for a backend (e.g. QSV): try any online GPU with that backend.
            push_vram(plans, codec, Some(req_backend));
            push_hwram(plans, codec, Some(req_backend));
        }
    };

    // 1. Manual per-codec override (highest priority)
    let mut explicit_software = false;
    if let Some(ov) = config.override_for(negotiated_codec) {
        if ov.backend == BACKEND_SOFTWARE {
            explicit_software = true;
            push_unique_plan(
                &mut plans,
                PlannedEncoder::Software {
                    codec: negotiated_codec,
                },
            );
        } else {
            push_for_gpu_target(
                &mut plans,
                negotiated_codec,
                ov.gpu.as_ref(),
                ov.backend.as_str(),
            );
        }
    }

    // For hardware-capable codecs (H264/H265/AV1/VP9), fill hardware fallback chain
    // unless the user explicitly forced software for this codec.
    if !explicit_software
        && matches!(
            negotiated_codec,
            CodecFormat::H264 | CodecFormat::H265 | CodecFormat::AV1 | CodecFormat::VP9
        )
    {
        // 2. Global preferred GPU (when configured and online)
        if config.mode == MODE_PREFER_GPU {
            if let Some(pref_gpu) = config.preferred_gpu.as_ref() {
                push_for_gpu_target(&mut plans, negotiated_codec, Some(pref_gpu), BACKEND_AUTO);
            }
        }

        // 3. Active / capture display GPU VRAM zero-copy
        push_vram(&mut plans, negotiated_codec, None);

        // 4. All other online hardware encoders for the negotiated codec (HWRAM)
        push_hwram(&mut plans, negotiated_codec, None);

        // 5. For H264/H265, fallback to the other HW codec format (H265 <-> H264) before giving up on HW.
        // For AV1/VP9, keep the negotiated codec and fall through to its software encoder (AOM / VPX).
        if matches!(negotiated_codec, CodecFormat::H264 | CodecFormat::H265) {
            let alt_hw = if negotiated_codec == CodecFormat::H265 {
                CodecFormat::H264
            } else {
                CodecFormat::H265
            };
            push_vram(&mut plans, alt_hw, None);
            push_hwram(&mut plans, alt_hw, None);
        }
    }

    // 6. Final software safety net
    let sw_codec = match negotiated_codec {
        CodecFormat::AV1 => CodecFormat::AV1,
        CodecFormat::VP8 => CodecFormat::VP8,
        _ => CodecFormat::VP9,
    };
    push_unique_plan(&mut plans, PlannedEncoder::Software { codec: sw_codec });
    if sw_codec != CodecFormat::VP9 {
        push_unique_plan(
            &mut plans,
            PlannedEncoder::Software {
                codec: CodecFormat::VP9,
            },
        );
    }

    plans
}

/// Re-bind cached VRAM encoder entries whose LUIDs went stale (after reboot, TDR,
/// driver reload, or virtual-display re-enumeration) to matching live DXGI adapters by vendor.
#[cfg(feature = "vram")]
pub fn remap_vram_encode_to_live_luids(
    cached: &[hwcodec::vram::FeatureContext],
    live: &[DxgiAdapterInfo],
) -> Vec<hwcodec::vram::FeatureContext> {
    if live.is_empty() {
        return cached.to_vec();
    }
    let live_luids: HashSet<i64> = live.iter().map(|a| a.luid).collect();
    let mut out = Vec::with_capacity(cached.len());
    let mut seen: HashSet<(i64, i32, i32, i32)> = HashSet::new();
    let mut push_unique = |item: hwcodec::vram::FeatureContext| {
        let key = (
            item.luid,
            item.driver.clone() as i32,
            item.vendor.clone() as i32,
            item.data_format as i32,
        );
        if seen.insert(key) {
            out.push(item);
        }
    };
    for entry in cached {
        if live_luids.contains(&entry.luid) {
            push_unique(entry.clone());
            continue;
        }
        let target_backend = driver_to_backend(entry.vendor.clone());
        if target_backend == BACKEND_AUTO {
            continue;
        }
        for adapter in live {
            if adapter.key.vendor_backend() == Some(target_backend) {
                let mut remapped = entry.clone();
                remapped.luid = adapter.luid;
                push_unique(remapped);
            }
        }
    }
    out
}

/// Re-bind cached VRAM decoder entries whose LUIDs went stale (after reboot or TDR)
/// to matching live DXGI adapters by vendor.
#[cfg(feature = "vram")]
pub fn remap_vram_decode_to_live_luids(
    cached: &[hwcodec::vram::DecodeContext],
    live: &[DxgiAdapterInfo],
) -> Vec<hwcodec::vram::DecodeContext> {
    if live.is_empty() {
        return cached.to_vec();
    }
    let live_luids: HashSet<i64> = live.iter().map(|a| a.luid).collect();
    let mut out = Vec::with_capacity(cached.len());
    let mut seen: HashSet<(i64, i32, i32, i32)> = HashSet::new();
    let mut push_unique = |item: hwcodec::vram::DecodeContext| {
        let key = (
            item.luid,
            item.driver.clone() as i32,
            item.vendor.clone() as i32,
            item.data_format as i32,
        );
        if seen.insert(key) {
            out.push(item);
        }
    };
    for entry in cached {
        if live_luids.contains(&entry.luid) {
            push_unique(entry.clone());
            continue;
        }
        let target_backend = driver_to_backend(entry.vendor.clone());
        if target_backend == BACKEND_AUTO {
            continue;
        }
        for adapter in live {
            if adapter.key.vendor_backend() == Some(target_backend) {
                let mut remapped = entry.clone();
                remapped.luid = adapter.luid;
                push_unique(remapped);
            }
        }
    }
    out
}

/// Validate a client render LUID against live DXGI adapters. After a GPU TDR, Flutter may still
/// report the dead pre-TDR LUID; falling back to an active live physical adapter prevents
/// binding D3D11VA decoders to an invalid/wrong adapter.
pub fn resolve_live_render_luid(
    reported_luid: Option<i64>,
    live: &[DxgiAdapterInfo],
) -> Option<i64> {
    if live.is_empty() {
        return reported_luid;
    }
    if let Some(luid) = reported_luid.filter(|&l| l != 0) {
        if live.iter().any(|a| a.luid == luid) {
            return Some(luid);
        }
    }
    live.iter()
        .find(|a| !a.is_virtual && a.has_active_output)
        .or_else(|| live.iter().find(|a| !a.is_virtual))
        .or_else(|| live.first())
        .map(|a| a.luid)
}

/// Enumerate current GPUs and combine them with `HwCodecConfig` capabilities and saved offline GPUs.
pub fn build_affinity_snapshot() -> AffinitySnapshot {
    let mut config = load_config();
    #[cfg(dxgi)]
    let dxgi_adapters = crate::dxgi::enumerate_dxgi_adapters();
    #[cfg(not(dxgi))]
    let dxgi_adapters: Vec<DxgiAdapterInfo> = Vec::new();

    #[cfg(feature = "hwcodec")]
    let hw_cfg = crate::hwcodec::HwCodecConfig::get();
    #[cfg(all(feature = "hwcodec", feature = "vram"))]
    let live_vram_encode = remap_vram_encode_to_live_luids(&hw_cfg.vram_encode, &dxgi_adapters);

    let mut online_gpus: Vec<DetectedGpu> = Vec::new();
    let mut active_display_luid: i64 = 0;

    for adapter in &dxgi_adapters {
        if adapter.has_active_output && active_display_luid == 0 {
            active_display_luid = adapter.luid;
        }
        let mut backends = Vec::new();
        let mut codecs_vram = Vec::new();
        let mut codecs_hwram = Vec::new();

        if let Some(b) = adapter.key.vendor_backend() {
            backends.push(b.to_owned());
        }

        #[cfg(all(feature = "hwcodec", feature = "vram"))]
        for f in &live_vram_encode {
            if f.luid == adapter.luid && f.driver == hwcodec::common::Driver::FFMPEG {
                let b = driver_to_backend(f.vendor.clone());
                if b != BACKEND_AUTO && !backends.iter().any(|x| x == b) {
                    backends.push(b.to_owned());
                }
                let cname = match f.data_format {
                    hwcodec::common::DataFormat::H264 => Some("h264"),
                    hwcodec::common::DataFormat::H265 => Some("h265"),
                    hwcodec::common::DataFormat::AV1 => Some("av1"),
                    hwcodec::common::DataFormat::VP9 => Some("vp9"),
                    _ => None,
                };
                if let Some(c) = cname {
                    if !codecs_vram.iter().any(|x| x == c) {
                        codecs_vram.push(c.to_owned());
                    }
                }
            }
        }

        #[cfg(feature = "hwcodec")]
        for r in &hw_cfg.ram_encode {
            let b = hwram_name_to_backend(&r.name);
            if b != BACKEND_AUTO && backends.iter().any(|x| x == b) {
                let cname = match r.format {
                    hwcodec::common::DataFormat::H264 => Some("h264"),
                    hwcodec::common::DataFormat::H265 => Some("h265"),
                    hwcodec::common::DataFormat::AV1 => Some("av1"),
                    hwcodec::common::DataFormat::VP9 => Some("vp9"),
                    _ => None,
                };
                if let Some(c) = cname {
                    if !codecs_hwram.iter().any(|x| x == c) {
                        codecs_hwram.push(c.to_owned());
                    }
                }
            }
        }

        online_gpus.push(DetectedGpu {
            key: adapter.key.clone(),
            luid: adapter.luid,
            online: true,
            active_display: adapter.has_active_output,
            backends,
            codecs_vram,
            codecs_hwram,
            source: adapter.source.clone(),
            is_virtual: adapter.is_virtual,
        });
    }

    let online_keys: Vec<GpuKey> = online_gpus.iter().map(|g| g.key.clone()).collect();
    config.merge_online_gpus(&online_keys);

    // Append offline saved GPUs (only those explicitly referenced by user rules) with `online: false`.
    let mut gpus = online_gpus;
    for saved in &config.known_gpus {
        if !gpus.iter().any(|g| g.key.matches_exact(saved)) {
            let mut backends = Vec::new();
            if let Some(b) = saved.vendor_backend() {
                backends.push(b.to_owned());
            }
            gpus.push(DetectedGpu {
                key: saved.clone(),
                luid: 0,
                online: false,
                active_display: false,
                backends,
                codecs_vram: Vec::new(),
                codecs_hwram: Vec::new(),
                source: format!("Saved offline · {}", saved.id_string()),
                is_virtual: false,
            });
        }
    }

    let mut available_backends_by_codec: HashMap<String, Vec<String>> = HashMap::new();
    for codec in ["h264", "h265", "av1", "vp9", "vp8"] {
        let mut list = vec![BACKEND_AUTO.to_owned()];
        #[cfg(feature = "hwcodec")]
        if let Some(fmt) = match codec {
            "h264" => Some(hwcodec::common::DataFormat::H264),
            "h265" => Some(hwcodec::common::DataFormat::H265),
            "av1" => Some(hwcodec::common::DataFormat::AV1),
            "vp9" => Some(hwcodec::common::DataFormat::VP9),
            _ => None,
        } {
            #[cfg(feature = "vram")]
            for f in &hw_cfg.vram_encode {
                if f.data_format == fmt && f.driver == hwcodec::common::Driver::FFMPEG {
                    let b = driver_to_backend(f.vendor.clone());
                    if b != BACKEND_AUTO && !list.iter().any(|x| x == b) {
                        list.push(b.to_owned());
                    }
                }
            }
            for r in &hw_cfg.ram_encode {
                if r.format == fmt {
                    let b = hwram_name_to_backend(&r.name);
                    if b != BACKEND_AUTO && !list.iter().any(|x| x == b) {
                        list.push(b.to_owned());
                    }
                }
            }
        }
        if matches!(codec, "av1" | "vp9" | "vp8") {
            list.push(BACKEND_SOFTWARE.to_owned());
        }
        available_backends_by_codec.insert(codec.to_owned(), list);
    }

    AffinitySnapshot {
        gpus,
        active_display_luid,
        available_backends_by_codec,
        config,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_gpus() -> (DetectedGpu, DetectedGpu, GpuKey) {
        let nv = DetectedGpu {
            key: GpuKey {
                vendor_id: 0x10DE,
                device_id: 0x2684,
                subsys_id: 1,
                instance_index: 0,
                name: "NVIDIA GeForce RTX 4090".to_owned(),
            },
            luid: 1001,
            online: true,
            active_display: true,
            backends: vec![BACKEND_NVENC.to_owned()],
            codecs_vram: vec!["h264".to_owned(), "h265".to_owned()],
            codecs_hwram: vec!["h264".to_owned(), "h265".to_owned()],
            source: "PCI · NVIDIA · 24.0 GB".to_owned(),
            is_virtual: false,
        };
        let intel = DetectedGpu {
            key: GpuKey {
                vendor_id: 0x8086,
                device_id: 0xA780,
                subsys_id: 2,
                instance_index: 0,
                name: "Intel UHD Graphics 770".to_owned(),
            },
            luid: 2002,
            online: true,
            active_display: false,
            backends: vec![BACKEND_QSV.to_owned()],
            codecs_vram: vec!["h264".to_owned(), "h265".to_owned()],
            codecs_hwram: vec!["h264".to_owned(), "h265".to_owned()],
            source: "PCI · Intel".to_owned(),
            is_virtual: false,
        };
        let offline_amd = GpuKey {
            vendor_id: 0x1002,
            device_id: 0x744C,
            subsys_id: 3,
            instance_index: 0,
            name: "AMD Radeon RX 7900 XTX".to_owned(),
        };
        (nv, intel, offline_amd)
    }

    #[test]
    fn manual_codec_override_beats_active_display_default() {
        let (nv, intel, _) = sample_gpus();
        let gpus = vec![nv.clone(), intel.clone()];
        let vram = vec![
            VramCap {
                luid: 1001,
                backend: BACKEND_NVENC.to_owned(),
                codec: CodecFormat::H264,
            },
            VramCap {
                luid: 2002,
                backend: BACKEND_QSV.to_owned(),
                codec: CodecFormat::H264,
            },
        ];
        let hwram = vec![
            HwRamCap {
                name: "h264_nvenc".to_owned(),
                backend: BACKEND_NVENC.to_owned(),
                codec: CodecFormat::H264,
            },
            HwRamCap {
                name: "h264_qsv".to_owned(),
                backend: BACKEND_QSV.to_owned(),
                codec: CodecFormat::H264,
            },
        ];
        let cfg = EncoderAffinityConfig {
            mode: MODE_FOLLOW_ACTIVE_DISPLAY.to_owned(),
            overrides: vec![CodecOverride {
                codec: "h264".to_owned(),
                backend: BACKEND_QSV.to_owned(),
                gpu: Some(intel.key.clone()),
                enabled: true,
            }],
            ..Default::default()
        };

        // Display is on NVIDIA (luid=1001), but H264 override selects Intel QSV (Path A -> HWRAM first)
        let plan = plan_encoder_candidates(
            1001,
            CodecFormat::H264,
            true,
            &cfg,
            &gpus,
            &vram,
            &hwram,
            |_, _, _, _| false,
        );
        assert_eq!(
            plan[0],
            PlannedEncoder::HwRam {
                name: "h264_qsv".to_owned(),
                backend: BACKEND_QSV.to_owned(),
                codec: CodecFormat::H264,
            }
        );
        // Active display NVIDIA VRAM zero-copy remains the next hardware fallback!
        assert_eq!(
            plan[1],
            PlannedEncoder::Vram {
                luid: 1001,
                backend: BACKEND_NVENC.to_owned(),
                codec: CodecFormat::H264,
            }
        );
    }

    #[test]
    fn offline_gpu_is_retained_and_falls_back_to_hardware_first() {
        let (nv, intel, offline_amd) = sample_gpus();
        let mut cfg = EncoderAffinityConfig {
            mode: MODE_PREFER_GPU.to_owned(),
            preferred_gpu: Some(offline_amd.clone()),
            ..Default::default()
        };
        cfg.merge_online_gpus(&[nv.key.clone(), intel.key.clone()]);
        // Offline AMD card must NOT be removed from known_gpus or preferred_gpu!
        assert!(cfg.known_gpus.iter().any(|k| k.matches_exact(&offline_amd)));
        assert_eq!(cfg.preferred_gpu.as_ref(), Some(&offline_amd));

        let gpus = vec![nv, intel];
        let vram = vec![VramCap {
            luid: 1001,
            backend: BACKEND_NVENC.to_owned(),
            codec: CodecFormat::H265,
        }];
        let hwram = vec![HwRamCap {
            name: "hevc_qsv".to_owned(),
            backend: BACKEND_QSV.to_owned(),
            codec: CodecFormat::H265,
        }];
        let plan = plan_encoder_candidates(
            1001,
            CodecFormat::H265,
            true,
            &cfg,
            &gpus,
            &vram,
            &hwram,
            |_, _, _, _| false,
        );
        // Gracefully falls back to active display NVIDIA VRAM, then Intel QSV HWRAM, then software
        assert_eq!(
            plan[0],
            PlannedEncoder::Vram {
                luid: 1001,
                backend: BACKEND_NVENC.to_owned(),
                codec: CodecFormat::H265,
            }
        );
        assert_eq!(
            plan[1],
            PlannedEncoder::HwRam {
                name: "hevc_qsv".to_owned(),
                backend: BACKEND_QSV.to_owned(),
                codec: CodecFormat::H265,
            }
        );
    }

    #[test]
    fn failed_adapter_cooldown_falls_back_to_other_hw_gpu_not_cpu() {
        let (nv, intel, _) = sample_gpus();
        let gpus = vec![nv, intel];
        let vram = vec![VramCap {
            luid: 1001,
            backend: BACKEND_NVENC.to_owned(),
            codec: CodecFormat::H265,
        }];
        let hwram = vec![
            HwRamCap {
                name: "hevc_nvenc".to_owned(),
                backend: BACKEND_NVENC.to_owned(),
                codec: CodecFormat::H265,
            },
            HwRamCap {
                name: "hevc_qsv".to_owned(),
                backend: BACKEND_QSV.to_owned(),
                codec: CodecFormat::H265,
            },
        ];
        let cfg = EncoderAffinityConfig::default();
        // Simulate NVIDIA NVENC failing/disappearing (cooled down), while Intel QSV stays healthy
        let plan = plan_encoder_candidates(
            1001,
            CodecFormat::H265,
            true,
            &cfg,
            &gpus,
            &vram,
            &hwram,
            |_luid, backend, _codec, _vram| backend == BACKEND_NVENC,
        );
        assert_eq!(
            plan[0],
            PlannedEncoder::HwRam {
                name: "hevc_qsv".to_owned(),
                backend: BACKEND_QSV.to_owned(),
                codec: CodecFormat::H265,
            }
        );
    }

    #[test]
    fn host_codec_order_respects_mutual_support() {
        let cfg = EncoderAffinityConfig {
            host_codec_order: vec!["av1".to_owned(), "h264".to_owned(), "h265".to_owned()],
            ..Default::default()
        }
        .normalized();
        assert_eq!(
            select_host_auto_codec(&cfg, true, true, false, true),
            Some(CodecFormat::H264)
        );
        assert_eq!(
            select_host_auto_codec(&cfg, true, true, true, true),
            Some(CodecFormat::AV1)
        );
    }

    #[test]
    fn av1_and_vp9_prefer_hw_then_fallback_to_software() {
        let (nv, intel, _) = sample_gpus();
        let gpus = vec![nv, intel];
        let vram = vec![VramCap {
            luid: 1001,
            backend: BACKEND_NVENC.to_owned(),
            codec: CodecFormat::AV1,
        }];
        let hwram = vec![
            HwRamCap {
                name: "av1_nvenc".to_owned(),
                backend: BACKEND_NVENC.to_owned(),
                codec: CodecFormat::AV1,
            },
            HwRamCap {
                name: "vp9_qsv".to_owned(),
                backend: BACKEND_QSV.to_owned(),
                codec: CodecFormat::VP9,
            },
        ];
        let cfg = EncoderAffinityConfig::default();

        let av1_plan = plan_encoder_candidates(
            1001,
            CodecFormat::AV1,
            true,
            &cfg,
            &gpus,
            &vram,
            &hwram,
            |_, _, _, _| false,
        );
        assert_eq!(
            av1_plan[0],
            PlannedEncoder::Vram {
                luid: 1001,
                backend: BACKEND_NVENC.to_owned(),
                codec: CodecFormat::AV1,
            }
        );
        assert_eq!(
            av1_plan[1],
            PlannedEncoder::HwRam {
                name: "av1_nvenc".to_owned(),
                backend: BACKEND_NVENC.to_owned(),
                codec: CodecFormat::AV1,
            }
        );
        assert_eq!(
            av1_plan[2],
            PlannedEncoder::Software {
                codec: CodecFormat::AV1,
            }
        );

        let vp9_plan = plan_encoder_candidates(
            1001,
            CodecFormat::VP9,
            true,
            &cfg,
            &gpus,
            &vram,
            &hwram,
            |_, _, _, _| false,
        );
        assert_eq!(
            vp9_plan[0],
            PlannedEncoder::HwRam {
                name: "vp9_qsv".to_owned(),
                backend: BACKEND_QSV.to_owned(),
                codec: CodecFormat::VP9,
            }
        );
        assert_eq!(
            vp9_plan[1],
            PlannedEncoder::Software {
                codec: CodecFormat::VP9,
            }
        );
    }

    #[test]
    fn unreferenced_transient_gpus_do_not_leave_ghost_offline_entries() {
        let (nv, intel, offline_amd) = sample_gpus();
        let transient_vdd = GpuKey {
            vendor_id: 0x1002,
            device_id: 0x15DD,
            subsys_id: 0x11D11043,
            instance_index: 1,
            name: "Virtual Display Adapter".to_owned(),
        };
        let mut cfg = EncoderAffinityConfig {
            mode: MODE_PREFER_GPU.to_owned(),
            preferred_gpu: Some(offline_amd.clone()),
            known_gpus: vec![transient_vdd.clone(), offline_amd.clone(), intel.key.clone()],
            ..Default::default()
        };
        cfg.merge_online_gpus(&[nv.key.clone()]);
        assert!(cfg.known_gpus.iter().any(|k| k.matches_exact(&offline_amd)));
        assert!(!cfg.known_gpus.iter().any(|k| k.matches_exact(&transient_vdd)));
        assert!(!cfg.known_gpus.iter().any(|k| k.matches_exact(&nv.key)));
        assert!(!cfg.known_gpus.iter().any(|k| k.matches_exact(&intel.key)));
    }

    #[cfg(feature = "vram")]
    #[test]
    fn stale_vram_luids_remap_to_live_adapters_by_vendor() {
        let live = vec![
            DxgiAdapterInfo {
                key: GpuKey {
                    vendor_id: 0x10DE,
                    device_id: 0x2D58,
                    subsys_id: 1,
                    instance_index: 0,
                    name: "NVIDIA GeForce RTX 5070 Laptop GPU".to_owned(),
                },
                luid: 213863020,
                has_active_output: true,
                source: "PCI · NVIDIA".to_owned(),
                is_virtual: false,
            },
            DxgiAdapterInfo {
                key: GpuKey {
                    vendor_id: 0x1002,
                    device_id: 0x15DD,
                    subsys_id: 2,
                    instance_index: 0,
                    name: "AMD Radeon".to_owned(),
                },
                luid: 214086765,
                has_active_output: false,
                source: "PCI · AMD".to_owned(),
                is_virtual: false,
            },
        ];
        // Pre-TDR cached LUIDs (79602 / 72017) no longer exist after GPU reset.
        let cached_enc = vec![
            hwcodec::vram::FeatureContext {
                driver: hwcodec::common::Driver::FFMPEG,
                vendor: hwcodec::common::Driver::NV,
                luid: 79602,
                data_format: hwcodec::common::DataFormat::AV1,
            },
            hwcodec::vram::FeatureContext {
                driver: hwcodec::common::Driver::FFMPEG,
                vendor: hwcodec::common::Driver::AMF,
                luid: 72017,
                data_format: hwcodec::common::DataFormat::H265,
            },
        ];
        let remapped = remap_vram_encode_to_live_luids(&cached_enc, &live);
        assert!(remapped
            .iter()
            .any(|f| f.luid == 213863020 && f.data_format == hwcodec::common::DataFormat::AV1));
        assert!(remapped
            .iter()
            .any(|f| f.luid == 214086765 && f.data_format == hwcodec::common::DataFormat::H265));
        assert!(!remapped.iter().any(|f| f.luid == 79602 || f.luid == 72017));

        // Dead pre-TDR Flutter LUID resolves to active live physical adapter.
        assert_eq!(resolve_live_render_luid(Some(79602), &live), Some(213863020));
        assert_eq!(
            resolve_live_render_luid(Some(214086765), &live),
            Some(214086765)
        );

        // Legacy SDK entries (Driver::NV) must not shadow Driver::FFMPEG entries during dedup.
        let mixed_enc = vec![
            hwcodec::vram::FeatureContext {
                driver: hwcodec::common::Driver::NV,
                vendor: hwcodec::common::Driver::NV,
                luid: 79602,
                data_format: hwcodec::common::DataFormat::H264,
            },
            hwcodec::vram::FeatureContext {
                driver: hwcodec::common::Driver::FFMPEG,
                vendor: hwcodec::common::Driver::NV,
                luid: 79602,
                data_format: hwcodec::common::DataFormat::H264,
            },
        ];
        let remapped_mixed_enc = remap_vram_encode_to_live_luids(&mixed_enc, &live);
        assert!(remapped_mixed_enc.iter().any(|f| {
            f.driver == hwcodec::common::Driver::FFMPEG
                && f.luid == 213863020
                && f.data_format == hwcodec::common::DataFormat::H264
        }));

        let mixed_dec = vec![
            hwcodec::vram::DecodeContext {
                device: None,
                driver: hwcodec::common::Driver::NV,
                vendor: hwcodec::common::Driver::NV,
                luid: 79602,
                data_format: hwcodec::common::DataFormat::AV1,
            },
            hwcodec::vram::DecodeContext {
                device: None,
                driver: hwcodec::common::Driver::FFMPEG,
                vendor: hwcodec::common::Driver::NV,
                luid: 79602,
                data_format: hwcodec::common::DataFormat::AV1,
            },
        ];
        let remapped_mixed_dec = remap_vram_decode_to_live_luids(&mixed_dec, &live);
        assert!(remapped_mixed_dec.iter().any(|d| {
            d.driver == hwcodec::common::Driver::FFMPEG
                && d.luid == 213863020
                && d.data_format == hwcodec::common::DataFormat::AV1
        }));
    }

    #[cfg(windows)]
    #[test]
    fn dxgi_adapter_source_is_non_empty() {
        let adapters = crate::dxgi::enumerate_dxgi_adapters();
        for a in &adapters {
            println!(
                "ADAPTER: {} | LUID=0x{:X} | virtual={} | source={}",
                a.key.name, a.luid, a.is_virtual, a.source
            );
            assert!(!a.source.is_empty());
        }
    }
}
