// 24FPS (actually 23.976FPS) is what video professionals ages ago determined to be the
// slowest playback rate that still looks smooth enough to feel real.
// Our eyes can see a slight difference and even though 30FPS actually shows
// more information and is more realistic.
// 60FPS is commonly used in game, teamviewer 12 support this for video editing user.

// how to capture with mouse cursor:
// https://docs.microsoft.com/zh-cn/windows/win32/direct3ddxgi/desktop-dup-api?redirectedfrom=MSDN

// RECORD: The following Project has implemented audio capture, hardware codec and mouse cursor drawn.
// https://github.com/PHZ76/DesktopSharing

// dxgi memory leak issue
// https://stackoverflow.com/questions/47801238/memory-leak-in-creating-direct2d-device
// but per my test, it is more related to AcquireNextFrame,
// https://forums.developer.nvidia.com/t/dxgi-outputduplication-memory-leak-when-using-nv-but-not-amd-drivers/108582

// to-do:
// https://slhck.info/video/2017/03/01/rate-control.html

use super::{display_service::check_display_changed, service::ServiceTmpl, video_qos::VideoQoS, *};
#[cfg(target_os = "linux")]
use crate::common::SimpleCallOnReturn;
#[cfg(target_os = "linux")]
use crate::platform::linux::is_x11;
use crate::privacy_mode::{get_privacy_mode_conn_id, INVALID_PRIVACY_MODE_CONN_ID};
#[cfg(windows)]
use crate::{
    platform::windows::is_process_consent_running,
    privacy_mode::{is_current_privacy_mode_impl, PRIVACY_MODE_IMPL_WIN_MAG},
    ui_interface::is_installed,
};
use hbb_common::{
    anyhow::anyhow,
    config,
    tokio::sync::{
        mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender},
        Mutex as TokioMutex,
    },
};
#[cfg(feature = "hwcodec")]
use scrap::hwcodec::{HwRamEncoder, HwRamEncoderConfig};
#[cfg(feature = "vram")]
use scrap::vram::{VRamEncoder, VRamEncoderConfig};
#[cfg(not(windows))]
use scrap::Capturer;
use scrap::{
    aom::AomEncoderConfig,
    codec::{Encoder, EncoderCfg},
    record::{Recorder, RecorderContext},
    vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
    CodecFormat, Display, EncodeInput, TraitCapturer, TraitPixelBuffer,
};
#[cfg(windows)]
use std::io::ErrorKind::ConnectionReset;
#[cfg(windows)]
use std::sync::Once;
use std::{
    collections::{HashMap, HashSet},
    io::ErrorKind::WouldBlock,
    ops::{Deref, DerefMut},
    time::{self, Duration, Instant},
};

pub const OPTION_REFRESH: &'static str = "refresh";

mod static_refresh;

#[cfg(windows)]
const DXGI_RECOVERY_LIMIT: usize = 3;
#[cfg(windows)]
const DXGI_RECOVERY_WINDOW: Duration = Duration::from_secs(10);
#[cfg(windows)]
const DXGI_RECOVERY_FRAME_GRACE: Duration = Duration::from_secs(2);
#[cfg(windows)]
const GDI_FALLBACK_MIN_DELAY: Duration = Duration::from_millis(300);
#[cfg(windows)]
const GDI_POLL_MIN_SPF: Duration = Duration::from_millis(33);

#[cfg(windows)]
struct HighResTimerGuard(bool);

#[cfg(windows)]
impl HighResTimerGuard {
    fn new() -> Self {
        #[link(name = "winmm")]
        extern "system" {
            fn timeBeginPeriod(uPeriod: u32) -> u32;
        }
        const TIMERR_NOERROR: u32 = 0;
        let active = unsafe { timeBeginPeriod(1) == TIMERR_NOERROR };
        Self(active)
    }
}

#[cfg(windows)]
impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        if self.0 {
            #[link(name = "winmm")]
            extern "system" {
                fn timeEndPeriod(uPeriod: u32) -> u32;
            }
            unsafe {
                timeEndPeriod(1);
            }
        }
    }
}

#[cfg(windows)]
struct DxgiRecoveryState {
    attempts: usize,
    window_started: Option<Instant>,
    restart_pending: bool,
    fallback_pending: bool,
}

#[cfg(windows)]
impl DxgiRecoveryState {
    fn new() -> Self {
        Self {
            attempts: 0,
            window_started: None,
            restart_pending: false,
            fallback_pending: false,
        }
    }

    fn next_attempt(&mut self) -> Option<usize> {
        if self
            .window_started
            .map(|started| started.elapsed() > DXGI_RECOVERY_WINDOW)
            .unwrap_or(true)
        {
            self.attempts = 0;
            self.window_started = Some(Instant::now());
        }
        if self.attempts >= DXGI_RECOVERY_LIMIT {
            self.fallback_pending = true;
            return None;
        }
        self.attempts += 1;
        self.restart_pending = true;
        Some(self.attempts)
    }

    fn take_restart_pending(&mut self) -> bool {
        std::mem::take(&mut self.restart_pending)
    }

    fn take_fallback_pending(&mut self) -> bool {
        std::mem::take(&mut self.fallback_pending)
    }

    fn reset(&mut self) {
        self.attempts = 0;
        self.window_started = None;
        self.restart_pending = false;
        self.fallback_pending = false;
    }
}

type FrameFetchedNotifierSender = UnboundedSender<(i32, Option<Instant>)>;
type FrameFetchedNotifierReceiver = Arc<TokioMutex<UnboundedReceiver<(i32, Option<Instant>)>>>;

lazy_static::lazy_static! {
    static ref FRAME_FETCHED_NOTIFIERS: Mutex<HashMap<usize, (FrameFetchedNotifierSender, FrameFetchedNotifierReceiver)>> = Mutex::new(HashMap::default());

    // display_idx -> set of conn id.
    // Used to record which connections need to be notified when
    // 1. A new frame is received from a web client.
    //   Because web client does not send the display index in message `VideoReceived`.
    // 2. The client is closing.
    static ref DISPLAY_CONN_IDS: Arc<Mutex<HashMap<usize, HashSet<i32>>>> = Default::default();
    pub static ref VIDEO_QOS: Arc<Mutex<VideoQoS>> = Default::default();
    pub static ref IS_UAC_RUNNING: Arc<Mutex<bool>> = Default::default();
    pub static ref IS_FOREGROUND_WINDOW_ELEVATED: Arc<Mutex<bool>> = Default::default();
    static ref SCREENSHOTS: Mutex<HashMap<(VideoSource, usize), Screenshot>> = Default::default();
    static ref SCREEN_CAPTURE_POLICY: Mutex<ScreenCapturePolicyState> =
        Mutex::new(ScreenCapturePolicyState::default());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenCaptureMode {
    Auto,
    Dxgi,
    Gdi,
    Wgc, // Reserved in protocol for future Windows Graphics Capture support.
}

impl ScreenCaptureMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dxgi" => Self::Dxgi,
            "gdi" => Self::Gdi,
            "wgc" => Self::Wgc,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dxgi => "dxgi",
            Self::Gdi => "gdi",
            Self::Wgc => "wgc",
        }
    }
}

#[derive(Debug, Default)]
struct ScreenCapturePolicyState {
    active_conns: HashSet<i32>,
    owner_conn_id: Option<i32>,
    owner_request: Option<ScreenCaptureMode>,
    frozen_effective: Option<ScreenCaptureMode>,
    active_backend: Option<&'static str>,
    generation: u64,
}

impl ScreenCapturePolicyState {
    fn register_conn(&mut self, conn_id: i32) {
        let was_empty = self.active_conns.is_empty();
        self.active_conns.insert(conn_id);
        if was_empty {
            self.owner_conn_id = Some(conn_id);
            self.owner_request = Some(ScreenCaptureMode::Auto);
            self.frozen_effective = None;
        }
    }

    fn unregister_conn(&mut self, conn_id: i32, host_allows_dxgi: bool, host_always_dxgi: bool) {
        if !self.active_conns.remove(&conn_id) {
            return;
        }
        if self.active_conns.is_empty() {
            let had_override = matches!(
                self.owner_request,
                Some(ScreenCaptureMode::Dxgi | ScreenCaptureMode::Gdi)
            ) || self.frozen_effective.is_some();
            self.owner_conn_id = None;
            self.owner_request = None;
            self.frozen_effective = None;
            if had_override {
                self.generation = self.generation.wrapping_add(1);
            }
        } else if self.owner_conn_id == Some(conn_id) {
            let eff = self.effective_mode_with(host_allows_dxgi, host_always_dxgi);
            self.frozen_effective = Some(eff);
            self.owner_conn_id = None;
        }
    }

    fn can_change(&self, conn_id: i32) -> bool {
        self.frozen_effective.is_none() && self.owner_conn_id == Some(conn_id)
    }

    fn effective_mode_with(
        &self,
        host_allows_dxgi: bool,
        host_always_dxgi: bool,
    ) -> ScreenCaptureMode {
        if !host_allows_dxgi {
            return ScreenCaptureMode::Gdi;
        }
        if let Some(frozen) = self.frozen_effective {
            return match frozen {
                ScreenCaptureMode::Dxgi => ScreenCaptureMode::Dxgi,
                ScreenCaptureMode::Gdi => ScreenCaptureMode::Gdi,
                _ => {
                    if host_always_dxgi {
                        ScreenCaptureMode::Dxgi
                    } else {
                        ScreenCaptureMode::Auto
                    }
                }
            };
        }
        match self.owner_request.unwrap_or(ScreenCaptureMode::Auto) {
            ScreenCaptureMode::Dxgi => ScreenCaptureMode::Dxgi,
            ScreenCaptureMode::Gdi => ScreenCaptureMode::Gdi,
            ScreenCaptureMode::Auto | ScreenCaptureMode::Wgc => {
                if host_always_dxgi {
                    ScreenCaptureMode::Dxgi
                } else {
                    ScreenCaptureMode::Auto
                }
            }
        }
    }

    fn apply_request(
        &mut self,
        conn_id: i32,
        raw: &str,
        host_allows_dxgi: bool,
        host_always_dxgi: bool,
    ) -> bool {
        if !self.active_conns.contains(&conn_id) {
            self.register_conn(conn_id);
        }
        if !self.can_change(conn_id) {
            return false;
        }
        let parsed = ScreenCaptureMode::parse(raw);
        let requested = match parsed {
            ScreenCaptureMode::Dxgi if host_allows_dxgi => ScreenCaptureMode::Dxgi,
            ScreenCaptureMode::Dxgi => return false,
            ScreenCaptureMode::Gdi => ScreenCaptureMode::Gdi,
            ScreenCaptureMode::Auto | ScreenCaptureMode::Wgc => ScreenCaptureMode::Auto,
        };
        let old_eff = self.effective_mode_with(host_allows_dxgi, host_always_dxgi);
        self.owner_request = Some(requested);
        let new_eff = self.effective_mode_with(host_allows_dxgi, host_always_dxgi);
        if old_eff != new_eff {
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    fn status_json_for(
        &self,
        conn_id: Option<i32>,
        host_allows_dxgi: bool,
        host_always_dxgi: bool,
    ) -> String {
        let supported: Vec<&str> = if host_allows_dxgi {
            vec!["auto", "dxgi", "gdi"]
        } else {
            vec!["auto", "gdi"]
        };
        let host_policy = if !host_allows_dxgi {
            "gdi_only"
        } else if host_always_dxgi {
            "always_dxgi"
        } else {
            "default"
        };
        let effective = self.effective_mode_with(host_allows_dxgi, host_always_dxgi);
        let can_change = conn_id.map(|id| self.can_change(id)).unwrap_or(false);
        let requested = if can_change {
            self.owner_request.unwrap_or(ScreenCaptureMode::Auto).as_str()
        } else {
            effective.as_str()
        };
        let active_backend = self.active_backend.unwrap_or_else(|| {
            if !host_allows_dxgi || effective == ScreenCaptureMode::Gdi {
                "gdi"
            } else {
                "dxgi"
            }
        });
        serde_json::json!({
            "supported": supported,
            "host_policy": host_policy,
            "requested_policy": requested,
            "effective_policy": effective.as_str(),
            "active_backend": active_backend,
            "can_change": can_change,
            "locked": !can_change,
        })
        .to_string()
    }
}

#[inline]
fn host_directx_flags() -> (bool, bool) {
    #[cfg(windows)]
    {
        (
            scrap::codec::enable_directx_capture(),
            scrap::codec::always_directx_capture(),
        )
    }
    #[cfg(not(windows))]
    {
        (false, false)
    }
}

pub fn register_screen_capture_controller(conn_id: i32) {
    SCREEN_CAPTURE_POLICY.lock().unwrap().register_conn(conn_id);
}

pub fn unregister_screen_capture_controller(conn_id: i32) {
    let (allows_dxgi, always_dxgi) = host_directx_flags();
    SCREEN_CAPTURE_POLICY
        .lock()
        .unwrap()
        .unregister_conn(conn_id, allows_dxgi, always_dxgi);
}

pub fn set_controller_screen_capture_request(conn_id: i32, raw: &str) -> String {
    let (allows_dxgi, always_dxgi) = host_directx_flags();
    let mut state = SCREEN_CAPTURE_POLICY.lock().unwrap();
    let changed = state.apply_request(conn_id, raw, allows_dxgi, always_dxgi);
    let json = state.status_json_for(Some(conn_id), allows_dxgi, always_dxgi);
    if changed {
        log::info!(
            "screen capture policy updated by conn #{conn_id}: request={raw}, status={json}"
        );
    }
    json
}

pub fn screen_capture_status_json_for_conn(conn_id: Option<i32>) -> String {
    let (allows_dxgi, always_dxgi) = host_directx_flags();
    SCREEN_CAPTURE_POLICY
        .lock()
        .unwrap()
        .status_json_for(conn_id, allows_dxgi, always_dxgi)
}

#[cfg(windows)]
fn effective_screen_capture_mode() -> ScreenCaptureMode {
    let (allows_dxgi, always_dxgi) = host_directx_flags();
    SCREEN_CAPTURE_POLICY
        .lock()
        .unwrap()
        .effective_mode_with(allows_dxgi, always_dxgi)
}

#[cfg(windows)]
fn screen_capture_policy_generation() -> u64 {
    SCREEN_CAPTURE_POLICY.lock().unwrap().generation
}

#[cfg(windows)]
fn set_active_screen_capture_backend(backend: &'static str) {
    SCREEN_CAPTURE_POLICY.lock().unwrap().active_backend = Some(backend);
}

struct Screenshot {
    sid: String,
    tx: Sender,
    restore_vram: bool,
}

#[inline]
pub fn notify_video_frame_fetched(display_idx: usize, conn_id: i32, frame_tm: Option<Instant>) {
    if let Some(notifier) = FRAME_FETCHED_NOTIFIERS.lock().unwrap().get(&display_idx) {
        notifier.0.send((conn_id, frame_tm)).ok();
    }
}

#[inline]
pub fn notify_video_frame_fetched_by_conn_id(conn_id: i32, frame_tm: Option<Instant>) {
    let vec_display_idx: Vec<usize> = {
        let display_conn_ids = DISPLAY_CONN_IDS.lock().unwrap();
        display_conn_ids
            .iter()
            .filter_map(|(display_idx, conn_ids)| {
                if conn_ids.contains(&conn_id) {
                    Some(*display_idx)
                } else {
                    None
                }
            })
            .collect()
    };
    let notifiers = FRAME_FETCHED_NOTIFIERS.lock().unwrap();
    for display_idx in vec_display_idx {
        if let Some(notifier) = notifiers.get(&display_idx) {
            notifier.0.send((conn_id, frame_tm)).ok();
        }
    }
}

struct VideoFrameController {
    display_idx: usize,
    cur: Instant,
    send_conn_ids: HashSet<i32>,
}

impl VideoFrameController {
    fn new(display_idx: usize) -> Self {
        Self {
            display_idx,
            cur: Instant::now(),
            send_conn_ids: HashSet::new(),
        }
    }

    fn reset(&mut self) {
        self.send_conn_ids.clear();
    }

    fn set_send(&mut self, tm: Instant, conn_ids: HashSet<i32>) {
        if !conn_ids.is_empty() {
            self.cur = tm;
            self.send_conn_ids = conn_ids;
            DISPLAY_CONN_IDS
                .lock()
                .unwrap()
                .insert(self.display_idx, self.send_conn_ids.clone());
        }
    }

    #[tokio::main(flavor = "current_thread")]
    async fn try_wait_next(&mut self, fetched_conn_ids: &mut HashSet<i32>, timeout_millis: u64) {
        if self.send_conn_ids.is_empty() {
            return;
        }

        let timeout_dur = Duration::from_millis(timeout_millis as u64);
        let receiver = {
            match FRAME_FETCHED_NOTIFIERS
                .lock()
                .unwrap()
                .get(&self.display_idx)
            {
                Some(notifier) => notifier.1.clone(),
                None => {
                    return;
                }
            }
        };
        let mut receiver_guard = receiver.lock().await;
        match tokio::time::timeout(timeout_dur, receiver_guard.recv()).await {
            Err(_) => {
                // break if timeout
                // log::error!("blocking wait frame receiving timeout {}", timeout_millis);
            }
            Ok(Some((id, instant))) => {
                if let Some(tm) = instant {
                    log::trace!("Channel recv latency: {}", tm.elapsed().as_secs_f32());
                }
                fetched_conn_ids.insert(id);
            }
            Ok(None) => {
                // this branch would never be reached
            }
        }
        while !receiver_guard.is_empty() {
            if let Some((id, instant)) = receiver_guard.recv().await {
                if let Some(tm) = instant {
                    log::trace!("Channel recv latency: {}", tm.elapsed().as_secs_f32());
                }
                fetched_conn_ids.insert(id);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum VideoSource {
    Monitor,
    Camera,
}

impl VideoSource {
    pub fn service_name_prefix(&self) -> &'static str {
        match self {
            VideoSource::Monitor => "monitor",
            VideoSource::Camera => "camera",
        }
    }

    pub fn is_monitor(&self) -> bool {
        matches!(self, VideoSource::Monitor)
    }

    pub fn is_camera(&self) -> bool {
        matches!(self, VideoSource::Camera)
    }
}

#[derive(Clone)]
pub struct VideoService {
    sp: GenericService,
    idx: usize,
    source: VideoSource,
    #[cfg(windows)]
    dxgi_recovery_state: Arc<Mutex<DxgiRecoveryState>>,
}

#[derive(Clone, Debug, Default)]
struct ConnectionStreamProfile {
    generation: i64,
    target_width: usize,
    target_height: usize,
    fps: u32,
    requested_fps: u32,
    quality: f32,
    auto_tier: Option<stream_profile::AutoTierController>,
    rate_guard: stream_profile::EncoderRateGuard,
    abr_bitrate_kbps: Option<u32>,
    fec_percentage: u32,
    source_width: usize,
    source_height: usize,
    measured_bitrate_kbps: u32,
    target_bitrate_kbps: u32,
    reference_bitrate_kbps: u32,
    encoder_budget: Option<EncoderBudget>,
}

fn reset_profile_to_legacy(profile: &mut ConnectionStreamProfile) {
    let qos_quality = VIDEO_QOS.lock().unwrap().quality_for_user(0);
    let quality = if profile.quality > 0.0 {
        profile.quality
    } else {
        qos_quality
    };
    let (legacy, _) = super::stream_budget::legacy_budget(
        quality,
        profile.target_width as u32,
        profile.target_height as u32,
        Encoder::negotiated_codec(),
    );
    profile.quality = quality;
    profile.target_bitrate_kbps = legacy;
    profile.reference_bitrate_kbps = legacy;
    profile.abr_bitrate_kbps = None;
}

impl ConnectionStreamProfile {
    fn effective_budget_kbps(&self) -> u32 {
        self.abr_bitrate_kbps
            .unwrap_or(self.target_bitrate_kbps)
            .min(self.target_bitrate_kbps)
    }

    fn adaptive_budget_kbps(&self) -> u32 {
        self.abr_bitrate_kbps
            .unwrap_or(self.reference_bitrate_kbps)
            .min(self.target_bitrate_kbps)
    }

    fn fec_encoder_kbps(&self) -> u32 {
        crate::stream_fec::encoder_bitrate_for_fec(
            self.effective_budget_kbps().max(1),
            self.fec_percentage,
        )
    }

    fn ratio_for_custom_budget(&self, width: u32, height: u32) -> f32 {
        let base = super::stream_budget::legacy_budget(1.0, width, height, CodecFormat::H265).0;
        (self.fec_encoder_kbps() as f32 / base.max(1) as f32).clamp(0.01, 200.0)
    }

    fn refresh_custom_budget(&mut self, policy: &super::bitrate_policy::CustomVideoPolicy) {
        let applied = super::stream_budget::apply_custom_budget(policy);
        self.reference_bitrate_kbps = applied.reference_kbps;
        self.target_bitrate_kbps = applied.effective_cap_kbps;
        self.abr_bitrate_kbps = Some(super::stream_budget::adaptive_cap_kbps(
            applied.reference_kbps,
            applied.target_kbps,
        ));
    }

    fn customize(&mut self, policy: &super::bitrate_policy::CustomVideoPolicy) {
        self.refresh_custom_budget(policy);
        self.quality = self.ratio_for_custom_budget(
            self.target_width as u32,
            self.target_height as u32,
        );
    }
}

lazy_static::lazy_static! {
    static ref SESSION_BUDGETS: Mutex<HashMap<i32, super::stream_budget::SessionBudgetController>> = Default::default();
    static ref PENDING_KEYFRAMES: Mutex<HashSet<(i32, VideoSource, usize)>> = Default::default();
}
const MAX_INDEPENDENT_ENCODERS: usize = 4;

pub fn request_keyframe(conn_id: i32, source: VideoSource, display: usize) {
    PENDING_KEYFRAMES
        .lock()
        .unwrap()
        .insert((conn_id, source, display));
}

pub fn note_datagram_drop(conn_id: i32) {
    if let Some(budget) = SESSION_BUDGETS.lock().unwrap().get_mut(&conn_id) {
        budget.note_datagram_drop(Instant::now());
    }
}

pub fn set_user_auto_fps_cap(conn_id: i32, cap: Option<u32>) {
    if let Some(budget) = SESSION_BUDGETS.lock().unwrap().get_mut(&conn_id) {
        budget.set_decoder_fps_cap(cap);
    }
}

pub fn reset_congestion_state(conn_id: i32) {
    if let Some(budget) = SESSION_BUDGETS.lock().unwrap().get_mut(&conn_id) {
        budget.reset_congestion_state();
    }
}

fn take_keyframe_requested(conn_id: i32, source: VideoSource, display: usize) -> bool {
    PENDING_KEYFRAMES
        .lock()
        .unwrap()
        .remove(&(conn_id, source, display))
}

fn take_any_keyframe_requested(
    conn_ids: &HashSet<i32>,
    source: VideoSource,
    display: usize,
) -> bool {
    let mut pending = PENDING_KEYFRAMES.lock().unwrap();
    let mut matched = false;
    for &conn_id in conn_ids {
        if pending.remove(&(conn_id, source, display)) {
            matched = true;
        }
    }
    matched
}

#[derive(Clone, Debug)]
struct EncoderBudget {
    applied_kbps: u32,
}

impl Default for EncoderBudget {
    fn default() -> Self {
        Self::new(0)
    }
}

impl EncoderBudget {
    fn new(kbps: u32) -> Self {
        Self { applied_kbps: kbps }
    }
}

#[derive(Clone, Debug)]
struct StreamRateSampler {
    sample_started: Instant,
    sample_frames: u32,
    sample_bytes: u64,
    sample_encode_us: u64,
    sample_encode_frames: u32,
    measured_fps_x100: u32,
    measured_bitrate_kbps: u32,
    measured_encode_time_x10_ms: u32,
    last_telemetry_at: Option<Instant>,
    frame_id: u64,
}

impl Default for StreamRateSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamRateSampler {
    fn new() -> Self {
        Self {
            sample_started: Instant::now(),
            sample_frames: 0,
            sample_bytes: 0,
            sample_encode_us: 0,
            sample_encode_frames: 0,
            measured_fps_x100: 0,
            measured_bitrate_kbps: 0,
            measured_encode_time_x10_ms: 0,
            last_telemetry_at: None,
            frame_id: 0,
        }
    }

    fn record_encoded(&mut self, now: Instant, bytes: u64, encode_duration: Option<Duration>) -> bool {
        self.frame_id = self.frame_id.saturating_add(1);
        self.sample_frames = self.sample_frames.saturating_add(1);
        self.sample_bytes = self.sample_bytes.saturating_add(bytes);
        if let Some(duration) = encode_duration {
            self.sample_encode_us = self
                .sample_encode_us
                .saturating_add(duration.as_micros().min(u64::MAX as u128) as u64);
            self.sample_encode_frames = self.sample_encode_frames.saturating_add(1);
        }
        let elapsed = now.saturating_duration_since(self.sample_started);
        if elapsed < Duration::from_secs(1) {
            return false;
        }
        let seconds = elapsed.as_secs_f64().max(f64::EPSILON);
        self.measured_fps_x100 = (self.sample_frames as f64 * 100.0 / seconds) as u32;
        self.measured_bitrate_kbps = (self.sample_bytes as f64 * 8.0 / seconds / 1000.0) as u32;
        self.measured_encode_time_x10_ms = if self.sample_encode_frames > 0 {
            let avg_us = self.sample_encode_us / self.sample_encode_frames as u64;
            ((avg_us.saturating_add(50)) / 100).min(u32::MAX as u64) as u32
        } else {
            0
        };
        self.sample_started = now;
        self.sample_frames = 0;
        self.sample_bytes = 0;
        self.sample_encode_us = 0;
        self.sample_encode_frames = 0;
        true
    }

    fn should_send_telemetry(&mut self, now: Instant) -> bool {
        if self
            .last_telemetry_at
            .map(|last| now.saturating_duration_since(last) < Duration::from_secs(1))
            .unwrap_or(false)
        {
            return false;
        }
        self.last_telemetry_at = Some(now);
        true
    }
}

struct ProfiledEncoder {
    encoder: Encoder,
    codec_format: CodecFormat,
    use_i444: bool,
    generation: i64,
    width: usize,
    height: usize,
    quality: f32,
    fps: u32,
    init_fps: u32,
    init_bitrate: u32,
    last_recreate: Instant,
    recreate_pending: bool,
    next_frame_at: Option<Instant>,
    sampler: StreamRateSampler,
    produced_frame: bool,
    encode_failures: u8,
    missed_keyframe_requests: u8,
    force_ram: bool,
    #[cfg(windows)]
    scaler: Option<scrap::TextureScaler>,
}

impl ProfiledEncoder {
    fn new(
        encoder: Encoder,
        codec_format: CodecFormat,
        use_i444: bool,
        generation: i64,
        width: usize,
        height: usize,
        quality: f32,
        fps: u32,
        force_ram: bool,
    ) -> Self {
        let init_bitrate = encoder.bitrate();
        Self {
            encoder,
            codec_format,
            use_i444,
            generation,
            width,
            height,
            quality,
            fps,
            init_fps: fps,
            init_bitrate,
            last_recreate: Instant::now(),
            recreate_pending: false,
            next_frame_at: None,
            sampler: StreamRateSampler::new(),
            produced_frame: false,
            encode_failures: 0,
            missed_keyframe_requests: 0,
            force_ram,
            #[cfg(windows)]
            scaler: None,
        }
    }
}

const ENCODER_RECONFIG_RECREATE_COOLDOWN: Duration = Duration::from_millis(2500);

fn shared_explicit_initial_params(subs: &HashSet<i32>) -> Option<(u32, u32)> {
    if subs.is_empty() {
        return None;
    }
    let budgets = SESSION_BUDGETS.lock().unwrap();
    let mut min_kbps: Option<u32> = None;
    let mut min_fps: Option<u32> = None;
    for conn_id in subs {
        let budget = budgets.get(conn_id)?;
        let kbps = budget.encoder_target_kbps();
        let fps = budget.effective_fps();
        min_kbps = Some(min_kbps.map_or(kbps, |cur| cur.min(kbps)));
        min_fps = Some(min_fps.map_or(fps, |cur| cur.min(fps)));
    }
    Some((min_kbps?, min_fps?))
}

fn shared_explicit_active(subs: &HashSet<i32>) -> bool {
    if subs.is_empty() {
        return false;
    }
    let budgets = SESSION_BUDGETS.lock().unwrap();
    subs.iter().all(|conn_id| budgets.contains_key(conn_id))
}

fn needs_amf_bitrate_recreate(is_amf: bool, init_bitrate: u32, next_bitrate: u32) -> bool {
    if !is_amf || next_bitrate == 0 || init_bitrate == 0 {
        return false;
    }
    // FFmpeg's amfenc only reads bit_rate at init on both legacy VCE (Polaris) and VCN (Vega/RDNA).
    // Recreate only on meaningful (>=20%) bitrate changes so micro-adjustments do not churn VBV/QP.
    next_bitrate.abs_diff(init_bitrate).saturating_mul(5) >= init_bitrate
}

fn needs_fps_recreate(is_amf: bool, is_nvenc: bool, init_fps: u32, next_fps: u32) -> bool {
    if !is_amf && !is_nvenc {
        return false;
    }
    let diff = next_fps.abs_diff(init_fps);
    if diff <= 5 {
        return false;
    }
    // Only recreate NVENC/AMF on large (>=2x) FPS tier jumps; temporary auto_fps_cap
    // wobble should not tear down hardware encoders and reset VBV/QP history.
    let init = init_fps.max(1);
    let next = next_fps.max(1);
    next >= init.saturating_mul(2) || init >= next.saturating_mul(2)
}

fn is_vram_encoder_cfg(config: &EncoderCfg) -> bool {
    match config {
        #[cfg(feature = "vram")]
        EncoderCfg::VRAM(_) => true,
        _ => false,
    }
}

fn encoder_cfg_codec_format(config: &EncoderCfg) -> CodecFormat {
    let format = config.codec_format();
    if format == CodecFormat::Unknown {
        Encoder::negotiated_codec()
    } else {
        format
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct StreamProfileKey {
    conn_id: i32,
    source: VideoSource,
    display: usize,
}

lazy_static::lazy_static! {
    static ref STREAM_PROFILES: Mutex<HashMap<StreamProfileKey, ConnectionStreamProfile>> = Default::default();
}


impl Deref for VideoService {
    type Target = ServiceTmpl<ConnInner>;

    fn deref(&self) -> &Self::Target {
        &self.sp
    }
}

impl DerefMut for VideoService {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sp
    }
}

pub fn get_service_name(source: VideoSource, idx: usize) -> String {
    format!("{}{}", source.service_name_prefix(), idx)
}

pub fn new(source: VideoSource, idx: usize) -> GenericService {
    let _ = FRAME_FETCHED_NOTIFIERS
        .lock()
        .unwrap()
        .entry(idx)
        .or_insert_with(|| {
            let (tx, rx) = unbounded_channel();
            (tx, Arc::new(TokioMutex::new(rx)))
        });
    let vs = VideoService {
        sp: GenericService::new(get_service_name(source, idx), true),
        idx,
        source,
        #[cfg(windows)]
        dxgi_recovery_state: Arc::new(Mutex::new(DxgiRecoveryState::new())),
    };
    GenericService::run(&vs, run);
    vs.sp
}

// Capturer object is expensive, avoiding to create it frequently.
fn create_capturer(
    privacy_mode_id: i32,
    display: Display,
    _current: usize,
    _portable_service_running: bool,
) -> ResultType<Box<dyn TraitCapturer>> {
    #[cfg(not(windows))]
    let c: Option<Box<dyn TraitCapturer>> = None;
    #[cfg(windows)]
    let mut c: Option<Box<dyn TraitCapturer>> = None;
    if privacy_mode_id > 0 {
        #[cfg(windows)]
        {
            // Windows Mode 1 can cover every local monitor with overlay windows,
            // but the legacy magnifier capture backend is still single-monitor
            // constrained. Keep display-switch gating aligned with that backend
            // limit, not just the overlay coverage.
            if let Some(c1) = crate::privacy_mode::win_mag::create_capturer(
                privacy_mode_id,
                display.origin(),
                display.width(),
                display.height(),
            )? {
                c = Some(Box::new(c1));
            }
        }
    }

    match c {
        Some(c1) => return Ok(c1),
        None => {
            #[cfg(windows)]
            {
                log::debug!("Create capturer dxgi|gdi");
                return crate::portable_service::client::create_capturer(
                    _current,
                    display,
                    _portable_service_running,
                );
            }
            #[cfg(not(windows))]
            {
                log::debug!("Create capturer from scrap");
                return Ok(Box::new(
                    Capturer::new(display).with_context(|| "Failed to create capturer")?,
                ));
            }
        }
    };
}

// This function works on privacy mode. Windows only for now.
pub fn test_create_capturer(
    privacy_mode_id: i32,
    display_idx: usize,
    timeout_millis: u64,
) -> String {
    let test_begin = Instant::now();
    loop {
        let err = match Display::all() {
            Ok(mut displays) => {
                if displays.len() <= display_idx {
                    anyhow!(
                        "Failed to get display {}, the displays' count is {}",
                        display_idx,
                        displays.len()
                    )
                } else {
                    let display = displays.remove(display_idx);
                    match create_capturer(privacy_mode_id, display, display_idx, false) {
                        Ok(_) => return "".to_owned(),
                        Err(e) => e,
                    }
                }
            }
            Err(e) => e.into(),
        };
        if test_begin.elapsed().as_millis() >= timeout_millis as _ {
            return err.to_string();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

// Note: This function is extremely expensive, do not call it frequently.
#[cfg(windows)]
fn check_uac_switch(privacy_mode_id: i32, capturer_privacy_mode_id: i32) -> ResultType<()> {
    if capturer_privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
        && is_current_privacy_mode_impl(PRIVACY_MODE_IMPL_WIN_MAG)
    {
        if !is_installed() {
            if privacy_mode_id != capturer_privacy_mode_id {
                if !is_process_consent_running()? {
                    bail!("consent.exe is not running");
                }
            }
            if is_process_consent_running()? {
                bail!("consent.exe is running");
            }
        }
    }
    Ok(())
}

pub(super) struct CapturerInfo {
    pub origin: (i32, i32),
    pub width: usize,
    pub height: usize,
    pub ndisplay: usize,
    pub current: usize,
    pub privacy_mode_id: i32,
    pub _capturer_privacy_mode_id: i32,
    pub capturer: Box<dyn TraitCapturer>,
}

impl Deref for CapturerInfo {
    type Target = Box<dyn TraitCapturer>;

    fn deref(&self) -> &Self::Target {
        &self.capturer
    }
}

impl DerefMut for CapturerInfo {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.capturer
    }
}

fn get_capturer_monitor(
    current: usize,
    portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    #[cfg(target_os = "linux")]
    {
        if !is_x11() {
            return super::wayland::get_capturer_for_display(current);
        }
    }

    let mut displays = Display::all()?;
    let ndisplay = displays.len();
    if ndisplay <= current {
        bail!(
            "Failed to get display {}, displays len: {}",
            current,
            ndisplay
        );
    }

    let display = displays.remove(current);

    #[cfg(target_os = "linux")]
    if let Display::X11(inner) = &display {
        if let Err(err) = inner.get_shm_status() {
            log::warn!(
                "MIT-SHM extension not working properly on select X11 server: {:?}",
                err
            );
        }
    }

    let (origin, width, height) = (display.origin(), display.width(), display.height());
    let name = display.name();
    log::debug!(
        "#displays={}, current={}, origin: {:?}, width={}, height={}, cpus={}/{}, name:{}",
        ndisplay,
        current,
        &origin,
        width,
        height,
        num_cpus::get_physical(),
        num_cpus::get(),
        &name,
    );

    let privacy_mode_id = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    #[cfg(not(windows))]
    let capturer_privacy_mode_id = privacy_mode_id;
    #[cfg(windows)]
    let mut capturer_privacy_mode_id = privacy_mode_id;
    #[cfg(windows)]
    {
        if capturer_privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
            && is_current_privacy_mode_impl(PRIVACY_MODE_IMPL_WIN_MAG)
        {
            if !is_installed() {
                if is_process_consent_running()? {
                    capturer_privacy_mode_id = INVALID_PRIVACY_MODE_CONN_ID;
                }
            }
        }
    }
    log::debug!(
        "Try create capturer with capturer privacy mode id {}",
        capturer_privacy_mode_id,
    );

    if privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID {
        if privacy_mode_id != capturer_privacy_mode_id {
            log::info!("In privacy mode, but show UAC prompt window for now");
        } else {
            log::info!("In privacy mode, the peer side cannot watch the screen");
        }
    }
    let capturer = create_capturer(
        capturer_privacy_mode_id,
        display,
        current,
        portable_service_running,
    )?;
    Ok(CapturerInfo {
        origin,
        width,
        height,
        ndisplay,
        current,
        privacy_mode_id,
        _capturer_privacy_mode_id: capturer_privacy_mode_id,
        capturer,
    })
}

fn get_capturer_camera(current: usize) -> ResultType<CapturerInfo> {
    let cameras = camera::Cameras::get_sync_cameras();
    let ncamera = cameras.len();
    if ncamera <= current {
        bail!("Failed to get camera {}, cameras len: {}", current, ncamera,);
    }
    let Some(camera) = cameras.get(current) else {
        bail!(
            "Camera of index {} doesn't exist or platform not supported",
            current
        );
    };
    let capturer = camera::Cameras::get_capturer(current)?;
    let (width, height) = (camera.width as usize, camera.height as usize);
    let origin = (camera.x as i32, camera.y as i32);
    let name = &camera.name;
    let privacy_mode_id = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    let _capturer_privacy_mode_id = privacy_mode_id;
    log::debug!(
        "#cameras={}, current={}, origin: {:?}, width={}, height={}, cpus={}/{}, name:{}",
        ncamera,
        current,
        &origin,
        width,
        height,
        num_cpus::get_physical(),
        num_cpus::get(),
        name,
    );
    return Ok(CapturerInfo {
        origin,
        width,
        height,
        ndisplay: ncamera,
        current,
        privacy_mode_id,
        _capturer_privacy_mode_id: privacy_mode_id,
        capturer,
    });
}
fn get_capturer(
    source: VideoSource,
    current: usize,
    portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    match source {
        VideoSource::Monitor => get_capturer_monitor(current, portable_service_running),
        VideoSource::Camera => get_capturer_camera(current),
    }
}

fn run(vs: VideoService) -> ResultType<()> {
    let mut _raii = Raii::new(
        vs.idx,
        vs.sp.name(),
        vs.sp.clone(),
        #[cfg(windows)]
        vs.dxgi_recovery_state.clone(),
    );
    #[cfg(windows)]
    let _timer_guard = HighResTimerGuard::new();
    // Wayland only support one video capturer for now. It is ok to call ensure_inited() here.
    //
    // ensure_inited() is needed because clear() may be called.
    // to-do: wayland ensure_inited should pass current display index.
    // But for now, we do not support multi-screen capture on wayland.
    #[cfg(target_os = "linux")]
    super::wayland::ensure_inited()?;
    #[cfg(target_os = "linux")]
    let _wayland_call_on_ret = {
        // Increment active display count when starting
        let _display_count = super::wayland::increment_active_display_count();

        SimpleCallOnReturn {
            b: true,
            f: Box::new(|| {
                // Decrement active display count and only clear if this was the last display
                let remaining_count = super::wayland::decrement_active_display_count();
                if remaining_count == 0 {
                    super::wayland::clear();
                }
            }),
        }
    };

    #[cfg(windows)]
    let last_portable_service_running = crate::portable_service::client::running();
    #[cfg(not(windows))]
    let last_portable_service_running = false;

    let display_idx = vs.idx;
    #[cfg(windows)]
    let dxgi_recovery_state = vs.dxgi_recovery_state.clone();
    let sp = vs.sp;
    let mut c = get_capturer(vs.source, display_idx, last_portable_service_running)?;
    #[cfg(windows)]
    // ACCESS_LOST marks the next successful capturer creation as a recovery. This timestamp is
    // consumed once and temporarily holds off the normal WouldBlock-to-GDI fallback, giving the
    // replacement DXGI capturer time to produce its first frame. Normal startup is unaffected.
    let dxgi_recovery_started = dxgi_recovery_state
        .lock()
        .unwrap()
        .take_restart_pending()
        .then(Instant::now);
    #[cfg(windows)]
    let capture_policy_gen = screen_capture_policy_generation();
    #[cfg(windows)]
    let initial_capture_mode = effective_screen_capture_mode();
    #[cfg(windows)]
    let always_dxgi = initial_capture_mode == ScreenCaptureMode::Dxgi;
    #[cfg(windows)]
    if initial_capture_mode == ScreenCaptureMode::Gdi {
        if !c.is_gdi() {
            log::info!("screen capture policy requires gdi, switching to gdi");
            c.set_gdi();
        }
        #[cfg(feature = "vram")]
        VRamEncoder::set_fallback_gdi(sp.name(), true);
    } else if !always_dxgi && dxgi_recovery_state.lock().unwrap().take_fallback_pending() {
        c.set_gdi();
        log::info!("dxgi recovery exhausted, fall back to gdi");
    }
    #[cfg(windows)]
    if !scrap::codec::enable_directx_capture() && !c.is_gdi() {
        log::info!("disable dxgi with option, fall back to gdi");
        c.set_gdi();
    }
    #[cfg(windows)]
    {
        let backend = if get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID) > 0 {
            "winmag"
        } else if c.is_gdi() {
            "gdi"
        } else {
            "dxgi"
        };
        set_active_screen_capture_backend(backend);
    }
    let mut video_qos = VIDEO_QOS.lock().unwrap();
    let mut spf = video_qos.spf();
    let mut quality = video_qos.ratio();
    let mut target_fps = video_qos.fps();
    let record_incoming = config::option2bool(
        "allow-auto-record-incoming",
        &Config::get_option("allow-auto-record-incoming"),
    );
    let client_record = video_qos.record();
    drop(video_qos);
    let encoder_template = EncoderTemplate::from_capturer(&c);
    let affinity_gen = scrap::gpu_affinity::affinity_generation();
    let prefer_i444 = Encoder::prefer_i444();
    let initial_subs = sp.all_subscriber_ids();
    let initial_explicit_bitrate =
        if let Some((init_kbps, init_fps)) = shared_explicit_initial_params(&initial_subs) {
            target_fps = init_fps;
            spf = Duration::from_secs_f32(1.0 / init_fps.max(1) as f32);
            Some(init_kbps)
        } else {
            None
        };
    let (mut encoder, mut encoder_cfg, mut codec_format, mut use_i444, mut recorder) = match setup_encoder(
        &c,
        sp.name(),
        quality,
        target_fps,
        initial_explicit_bitrate,
        client_record,
        record_incoming,
        last_portable_service_running,
        vs.source,
        display_idx,
        c.width,
        c.height,
    ) {
        Ok(result) => result,
        Err(err) => {
            log::error!("Failed to create encoder: {err:?}, fallback to VP9");
            Encoder::set_fallback(&EncoderCfg::VPX(VpxEncoderConfig {
                width: c.width as _,
                height: c.height as _,
                quality,
                codec: VpxVideoCodecId::VP9,
                keyframe_interval: None,
                initial_bitrate_kbps: initial_explicit_bitrate,
            }));
            setup_encoder(
                &c,
                sp.name(),
                quality,
                target_fps,
                initial_explicit_bitrate,
                client_record,
                record_incoming,
                last_portable_service_running,
                vs.source,
                display_idx,
                c.width,
                c.height,
            )?
        }
    };
    let mut shared_init_fps = target_fps;
    let mut shared_init_bitrate = encoder.bitrate();
    let mut shared_recreate_needed = false;
    let mut shared_last_recreate = Instant::now();
    if initial_explicit_bitrate.is_some() {
        let applied = encoder.bitrate();
        let mut budgets = SESSION_BUDGETS.lock().unwrap();
        for conn_id in &initial_subs {
            if let Some(budget) = budgets.get_mut(conn_id) {
                budget.commit_initial_bitrate(applied);
            }
        }
    }
    #[cfg(feature = "vram")]
    c.set_output_texture(encoder.input_texture());
    #[cfg(target_os = "android")]
    if vs.source.is_monitor() {
        if let Err(e) = check_change_scale(encoder.is_hardware()) {
            try_broadcast_display_changed(&sp, display_idx, &c, true).ok();
            bail!(e);
        }
    }
    #[cfg(windows)]
    if vs.source.is_monitor() {
        announce_privacy_mode_display(&sp, display_idx, &c)?;
    }
    VIDEO_QOS.lock().unwrap().store_bitrate(encoder.bitrate());
    VIDEO_QOS
        .lock()
        .unwrap()
        .set_support_changing_quality(&sp.name(), encoder.support_changing_quality());
    log::info!("initial quality: {quality:?}");

    if sp.is_option_true(OPTION_REFRESH) {
        sp.set_option_bool(OPTION_REFRESH, false);
    }

    let mut frame_controller = VideoFrameController::new(display_idx);

    let start = time::Instant::now();
    let mut last_check_displays = time::Instant::now();
    #[cfg(windows)]
    let mut try_gdi = 1;
    #[cfg(windows)]
    let mut dxgi_frame_seen = false;
    #[cfg(windows)]
    log::info!("gdi: {}", c.is_gdi());
    #[cfg(windows)]
    start_uac_elevation_check();

    #[cfg(target_os = "linux")]
    let mut would_block_count = 0u32;
    let mut yuv = Vec::new();
    let mut scaled_yuv = Vec::new();
    let mut mid_data = Vec::new();
    #[cfg(windows)]
    let mut texture_bgra = Vec::new();
    #[cfg(windows)]
    let mut texture_bgra_scaled = Vec::new();
    let mut repeat_encode_counter = 0;
    let repeat_encode_max = 10;
    let mut encode_fail_counter = 0;
    let mut shared_missed_keyframe_requests: u8 = 0;
    let mut first_frame = true;
    // Set once the encoder emits its first packet; until then it may legitimately return nothing.
    let mut encoder_warmed_up = false;
    let mut refresh_waiting_frame_since: Option<Instant> = None;
    let capture_width = c.width;
    let capture_height = c.height;
    let mut static_refresh = static_refresh::StaticRefresh::new(
        vs.source,
        codec_format,
        &encoder_cfg,
        &sp,
        &recorder,
        display_idx,
        capture_width,
        capture_height,
    );
    let mut profiled_encoders: HashMap<StreamProfileKey, ProfiledEncoder> = HashMap::new();
    let mut shared_sampler = StreamRateSampler::new();
    let (mut second_instant, mut send_counter) = (Instant::now(), 0);

    while sp.ok() {
        #[cfg(windows)]
        check_uac_switch(c.privacy_mode_id, c._capturer_privacy_mode_id)?;
        let skip_legacy_rate = shared_explicit_active(&sp.all_subscriber_ids());
        check_qos(
            &mut encoder,
            &mut quality,
            &mut target_fps,
            &mut spf,
            client_record,
            &mut send_counter,
            &mut second_instant,
            &sp.name(),
            skip_legacy_rate,
        )?;
        // On macOS, a refresh here would destroy a hardware encoder that has been fed a frame but
        // not yet produced its first packet, restarting the warm-up forever. Defer until it has;
        // one that never does is still switched away from by max_fail_times in handle_one_frame.
        let mut need_in_place_refresh = false;
        if sp.is_option_true(OPTION_REFRESH)
            && refresh_allowed(first_frame, encoder_warmed_up, encoder.latency_free())
        {
            sp.set_option_bool(OPTION_REFRESH, false);
            if vs.source.is_monitor() {
                try_broadcast_display_changed(&sp, display_idx, &c, true)?;
            }
            log::info!("in-place encoder refresh (keeping capturer alive)");
            need_in_place_refresh = true;
        }
        if codec_format != Encoder::negotiated_codec() {
            log::info!(
                "switch due to codec changed, {:?} -> {:?}",
                codec_format,
                Encoder::negotiated_codec()
            );
            bail!("SWITCH");
        }
        if affinity_gen != scrap::gpu_affinity::affinity_generation() {
            log::info!("switch due to encoder affinity changed");
            bail!("SWITCH");
        }
        #[cfg(windows)]
        if capture_policy_gen != screen_capture_policy_generation()
            || initial_capture_mode != effective_screen_capture_mode()
        {
            let next_mode = effective_screen_capture_mode();
            log::info!(
                "switch due to screen capture policy changed: {:?} -> {:?}",
                initial_capture_mode,
                next_mode
            );
            dxgi_recovery_state.lock().unwrap().reset();
            #[cfg(feature = "vram")]
            VRamEncoder::set_fallback_gdi(sp.name(), next_mode == ScreenCaptureMode::Gdi);
            bail!("SWITCH");
        }
        #[cfg(windows)]
        if last_portable_service_running != crate::portable_service::client::running() {
            log::info!("switch due to portable service running changed");
            bail!("SWITCH");
        }
        if Encoder::use_i444(&encoder_cfg) != use_i444
            || ((codec_format == CodecFormat::AV1 || codec_format == CodecFormat::VP9)
                && Encoder::prefer_i444() != prefer_i444)
        {
            log::info!("switch due to i444 changed");
            bail!("SWITCH");
        }
        #[cfg(all(windows, feature = "vram"))]
        if c.is_gdi() && encoder.input_texture() {
            log::info!("changed to gdi when using vram");
            VRamEncoder::set_fallback_gdi(sp.name(), true);
            bail!("SWITCH");
        }
        if vs.source.is_monitor() {
            check_privacy_mode_changed(&sp, display_idx, &c)?;
        }
        #[cfg(windows)]
        {
            if crate::platform::windows::desktop_changed()
                && !crate::portable_service::client::running()
            {
                bail!("Desktop changed");
            }
        }
        let now = time::Instant::now();
        if vs.source.is_monitor() && last_check_displays.elapsed().as_millis() > 1000 {
            last_check_displays = now;
            // This check may be redundant, but it is better to be safe.
            // The previous check in `sp.is_option_true(OPTION_REFRESH)` block may be enough.
            try_broadcast_display_changed(&sp, display_idx, &c, false)?;
        }

        frame_controller.reset();

        // Promote newly-joined subscribers into the regular list so `send_video_frame_shared`
        // reaches them. When they join a session that already has subscribers, recreate the
        // encoder in-place (without tearing down DXGI capture) so everyone gets a fresh keyframe.
        sp.snapshot(|sps| {
            if sps.has_subscribes() {
                log::info!("in-place encoder refresh due to new subscriber");
                need_in_place_refresh = true;
            }
            Ok(())
        })?;

        let do_shared_recreate = shared_recreate_needed
            && shared_last_recreate.elapsed() >= ENCODER_RECONFIG_RECREATE_COOLDOWN;
        if need_in_place_refresh || do_shared_recreate {
            let subs = sp.all_subscriber_ids();
            let refresh_explicit_bitrate =
                if let Some((init_kbps, init_fps)) = shared_explicit_initial_params(&subs) {
                    target_fps = init_fps;
                    spf = Duration::from_secs_f32(1.0 / init_fps.max(1) as f32);
                    Some(init_kbps)
                } else {
                    None
                };
            match setup_encoder(
                &c,
                sp.name(),
                quality,
                target_fps,
                refresh_explicit_bitrate,
                client_record,
                record_incoming,
                last_portable_service_running,
                vs.source,
                display_idx,
                c.width,
                c.height,
            ) {
                Ok((new_enc, new_cfg, new_fmt, new_i444, new_rec)) => {
                    encoder = new_enc;
                    encoder_cfg = new_cfg;
                    codec_format = new_fmt;
                    use_i444 = new_i444;
                    recorder = new_rec;
                    #[cfg(feature = "vram")]
                    c.set_output_texture(encoder.input_texture());
                    let applied = encoder.bitrate();
                    VIDEO_QOS.lock().unwrap().store_bitrate(applied);
                    VIDEO_QOS
                        .lock()
                        .unwrap()
                        .set_support_changing_quality(&sp.name(), encoder.support_changing_quality());
                    shared_init_fps = target_fps;
                    shared_init_bitrate = applied;
                    shared_recreate_needed = false;
                    shared_last_recreate = Instant::now();
                    if refresh_explicit_bitrate.is_some() {
                        let mut budgets = SESSION_BUDGETS.lock().unwrap();
                        for conn_id in &subs {
                            if let Some(budget) = budgets.get_mut(conn_id) {
                                budget.commit_initial_bitrate(applied);
                            }
                        }
                    }
                    if need_in_place_refresh {
                        profiled_encoders.clear();
                    }
                    static_refresh = static_refresh::StaticRefresh::new(
                        vs.source,
                        codec_format,
                        &encoder_cfg,
                        &sp,
                        &recorder,
                        display_idx,
                        capture_width,
                        capture_height,
                    );
                    repeat_encode_counter = 0;
                    encode_fail_counter = 0;
                    shared_missed_keyframe_requests = 0;
                    first_frame = true;
                    encoder_warmed_up = false;
                    refresh_waiting_frame_since = Some(Instant::now());
                }
                Err(err) => {
                    log::warn!("In-place encoder refresh failed ({err:?}), falling back to SWITCH");
                    bail!("SWITCH");
                }
            }
        }

        let time = now - start;
        let ms = (time.as_secs() * 1000 + time.subsec_millis() as u64) as i64;
        #[cfg(windows)]
        let is_gdi = c.is_gdi();
        #[cfg(windows)]
        let mut effective_spf = if is_gdi {
            spf.max(GDI_POLL_MIN_SPF)
        } else {
            spf
        };
        #[cfg(not(windows))]
        let mut effective_spf = spf;
        let res = match c.frame(effective_spf) {
            Ok(frame) => {
                repeat_encode_counter = 0;
                refresh_waiting_frame_since = None;
                if frame.valid() {
                    let screenshot_key = (vs.source, display_idx);
                    let screenshot = SCREENSHOTS.lock().unwrap().remove(&screenshot_key);
                    if let Some(mut screenshot) = screenshot {
                        let restore_vram = screenshot.restore_vram;
                        let (msg, w, h, data) = match &frame {
                            scrap::Frame::PixelBuffer(f) => match get_rgba_from_pixelbuf(f) {
                                Ok(rgba) => ("".to_owned(), f.width(), f.height(), rgba),
                                Err(e) => {
                                    let serr = e.to_string();
                                    log::error!(
                                        "Failed to convert the pix format into rgba, {}",
                                        &serr
                                    );
                                    (format!("Convert pixfmt: {}", serr), 0, 0, vec![])
                                }
                            },
                            scrap::Frame::Texture(_) => {
                                if restore_vram {
                                    // Already set one time, just ignore to break infinite loop.
                                    // Though it's unreachable, this branch is kept to avoid infinite loop.
                                    (
                                        "Please change codec and try again.".to_owned(),
                                        0,
                                        0,
                                        vec![],
                                    )
                                } else {
                                    #[cfg(all(windows, feature = "vram"))]
                                    VRamEncoder::set_not_use(sp.name(), true);
                                    screenshot.restore_vram = true;
                                    SCREENSHOTS
                                        .lock()
                                        .unwrap()
                                        .insert(screenshot_key, screenshot);
                                    _raii.try_vram = false;
                                    bail!("SWITCH");
                                }
                            }
                        };
                        std::thread::spawn(move || {
                            handle_screenshot(screenshot, msg, w, h, data);
                        });
                        if restore_vram {
                            bail!("SWITCH");
                        }
                    }

                    let texture_frame = match &frame {
                        scrap::Frame::Texture(texture) => Some(*texture),
                        scrap::Frame::PixelBuffer(_) => None,
                    };
                    let source = if texture_frame.is_none() {
                        Some(frame.to(encoder.yuvfmt(), &mut yuv, &mut mid_data)?)
                    } else {
                        None
                    };
                    if let Some(ref source_input) = source {
                        static_refresh.on_frame(source_input);
                    } else if let Some(texture) = texture_frame {
                        static_refresh.on_frame(&EncodeInput::Texture(texture));
                    }
                    let source_yuv = source.as_ref().and_then(|source| source.yuv().ok());
                    let mut profiles = STREAM_PROFILES
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(key, _)| key.source == vs.source && key.display == display_idx)
                        .map(|(key, profile)| {
                            let mut profile = profile.clone();
                            let custom_snapshot = SESSION_BUDGETS
                                .lock()
                                .unwrap()
                                .get(&key.conn_id)
                                .map(|budget| {
                                    (
                                        budget.effective_fps(),
                                        budget.clarity_floor_kbps(),
                                        budget.effective_ceiling_kbps(),
                                        budget.adaptive_total_kbps(),
                                    )
                                });
                            if let Some((eff_fps, ref_kbps, target_kbps, adaptive_kbps)) =
                                custom_snapshot
                            {
                                profile.fps = eff_fps;
                                profile.reference_bitrate_kbps = ref_kbps;
                                profile.target_bitrate_kbps = target_kbps;
                                profile.abr_bitrate_kbps = Some(adaptive_kbps);
                            } else {
                                let qos = VIDEO_QOS.lock().unwrap();
                                profile.fps = profile
                                    .requested_fps
                                    .min(qos.fps_for_user(key.conn_id))
                                    .max(1);
                                profile.quality = qos.quality_for_user(key.conn_id);
                            }
                            (*key, profile)
                        })
                        .collect::<HashMap<_, _>>();
                    let profiled = profiles
                        .keys()
                        .map(|key| key.conn_id)
                        .filter(|id| sp.is_subed(*id))
                        .collect::<HashSet<_>>();
                    let mut profiled_sent_ids = HashSet::new();
                    let mut profiled_handled_ids = HashSet::new();
                    for (key, profile) in profiles.iter_mut().filter(|(key, _)| profiled.contains(&key.conn_id)) {
                        let (target_width, target_height) = (profile.target_width, profile.target_height);
                        let force_ram = profiled_encoders
                            .get(key)
                            .map(|p| p.force_ram)
                            .unwrap_or(false);
                        let recreate = profiled_encoders.get(key).map_or(true, |profiled| {
                            (encoder_inputs_texture(&profiled.encoder)
                                && (texture_frame.is_none() || profiled.force_ram))
                                || profiled.generation != profile.generation
                                || profiled.width != target_width
                                || profiled.height != target_height
                                || (profiled.recreate_pending
                                    && profiled.last_recreate.elapsed()
                                        >= ENCODER_RECONFIG_RECREATE_COOLDOWN)
                                || (profiled.quality.to_bits() != profile.quality.to_bits()
                                    && !profiled.encoder.support_changing_quality())
                        });
                        if recreate {
                            let profile_init_kbps = SESSION_BUDGETS
                                .lock()
                                .unwrap()
                                .get(&key.conn_id)
                                .map(|b| b.encoder_target_kbps())
                                .or(profile.abr_bitrate_kbps);
                            let candidates = get_profiled_encoder_candidates(
                                encoder_template,
                                sp.name(),
                                profile.quality,
                                profile.fps,
                                profile_init_kbps,
                                client_record,
                                last_portable_service_running,
                                vs.source,
                                target_width,
                                target_height,
                                force_ram,
                            );
                            let mut created = None;
                            let mut last_err = None;
                            for candidate_cfg in candidates {
                                let candidate_codec = encoder_cfg_codec_format(&candidate_cfg);
                                let candidate_i444 = Encoder::use_i444(&candidate_cfg);
                                let candidate_ram = force_ram || !is_vram_encoder_cfg(&candidate_cfg);
                                match Encoder::new(candidate_cfg.clone(), candidate_i444) {
                                    Ok(encoder) => {
                                        created = Some((
                                            encoder,
                                            candidate_codec,
                                            candidate_i444,
                                            candidate_ram,
                                        ));
                                        break;
                                    }
                                    Err(err) => {
                                        log::warn!(
                                            "Stream encoder candidate {:?} failed for {} display {}, trying next fallback: {err}",
                                            candidate_cfg,
                                            key.conn_id,
                                            key.display
                                        );
                                        last_err = Some(err);
                                    }
                                }
                            }
                            match created {
                                Some((encoder, profiled_codec, profiled_i444, used_ram)) => {
                                    let applied = encoder.bitrate();
                                    if let Some(budget) =
                                        SESSION_BUDGETS.lock().unwrap().get_mut(&key.conn_id)
                                    {
                                        budget.commit_applied_bitrate(applied);
                                    }
                                    profiled_encoders.insert(
                                        *key,
                                        ProfiledEncoder::new(
                                            encoder,
                                            profiled_codec,
                                            profiled_i444,
                                            profile.generation,
                                            target_width,
                                            target_height,
                                            profile.quality,
                                            profile.fps,
                                            used_ram,
                                        ),
                                    );
                                }
                                None => {
                                    if let Some(err) = last_err {
                                        log::warn!(
                                            "failed to create stream encoder for {} display {}: {err}",
                                            key.conn_id,
                                            key.display
                                        );
                                    }
                                    profiled_encoders.remove(key);
                                }
                            }
                        }
                        let Some(profiled) = profiled_encoders.get_mut(key) else { continue; };
                        let (is_custom_budget, pending_custom_kbps) = {
                            let mut budgets = SESSION_BUDGETS.lock().unwrap();
                            if let Some(budget) = budgets.get_mut(&key.conn_id) {
                                (true, budget.take_pending_bitrate())
                            } else {
                                (false, None)
                            }
                        };
                        if is_custom_budget {
                            if let Some(kbps) = pending_custom_kbps {
                                if needs_amf_bitrate_recreate(
                                    profiled.encoder.is_amf(),
                                    profiled.init_bitrate,
                                    kbps,
                                ) {
                                    log::info!(
                                        "AMF profiled encoder bitrate {} -> {} kb/s for conn {} display {}, scheduling in-place recreate",
                                        profiled.init_bitrate,
                                        kbps,
                                        key.conn_id,
                                        key.display
                                    );
                                    profiled.recreate_pending = true;
                                } else if let Ok(applied) = profiled.encoder.set_bitrate_kbps(kbps) {
                                    if let Some(budget) =
                                        SESSION_BUDGETS.lock().unwrap().get_mut(&key.conn_id)
                                    {
                                        budget.commit_applied_bitrate(applied);
                                    }
                                    if let Some(enc_budget) = profile.encoder_budget.as_mut() {
                                        enc_budget.applied_kbps = applied;
                                    }
                                }
                            }
                        } else {
                            let base_q = profile.quality.max(0.1);
                            let effective_quality = if let Some(abr_budget_kbps) =
                                profile.abr_bitrate_kbps
                            {
                                let net_encoder_kbps = crate::stream_fec::encoder_bitrate_for_fec(
                                    abr_budget_kbps,
                                    profile.fec_percentage,
                                );
                                let tier_base = stream_profile::tier_bitrate_bounds(
                                    target_height as u32,
                                    profile.fps,
                                )
                                .base_kbps
                                .max(1);
                                let ratio =
                                    (net_encoder_kbps as f32 / tier_base as f32).clamp(0.15, 1.0);
                                (base_q * ratio).clamp(0.12, base_q)
                            } else if profile.fec_percentage > 0 {
                                let factor =
                                    100.0 / (100.0 + profile.fec_percentage.min(100) as f32);
                                (base_q * factor).clamp(0.12, base_q)
                            } else {
                                base_q
                            };
                            if (profiled.quality - effective_quality).abs() >= 0.03 {
                                allow_err!(profiled.encoder.set_quality(effective_quality));
                                profiled.quality = effective_quality;
                            }
                        }
                        if profiled.fps != profile.fps {
                            profiled.encoder.set_fps(profile.fps);
                            profiled.fps = profile.fps;
                            if needs_fps_recreate(
                                profiled.encoder.is_amf(),
                                profiled.encoder.is_nvenc(),
                                profiled.init_fps,
                                profile.fps,
                            ) {
                                log::info!(
                                    "Profiled hardware encoder FPS {} -> {} for conn {} display {}, scheduling in-place recreate",
                                    profiled.init_fps,
                                    profile.fps,
                                    key.conn_id,
                                    key.display
                                );
                                profiled.recreate_pending = true;
                            }
                        }
                        let profiled_keyframe_requested =
                            take_keyframe_requested(key.conn_id, vs.source, display_idx);
                        if profiled_keyframe_requested {
                            profiled.encoder.request_keyframe();
                        }
                        if !profiled_keyframe_requested
                            && profiled
                                .next_frame_at
                                .map(|next| now < next)
                                .unwrap_or(false)
                        {
                            if profiled.produced_frame {
                                profiled_handled_ids.insert(key.conn_id);
                            }
                            continue;
                        }
                        profiled.next_frame_at = Some(
                            now + Duration::from_secs(1) / profile.fps.max(1),
                        );
                        let input = if target_width == capture_width && target_height == capture_height {
                            if let Some(texture) = texture_frame {
                                if encoder_inputs_texture(&profiled.encoder) {
                                    EncodeInput::Texture(texture)
                                } else {
                                    #[cfg(windows)]
                                    {
                                        let encoder_format = profiled.encoder.yuvfmt();
                                        match scrap::download_texture_bgra(
                                            texture.0,
                                            &mut texture_bgra,
                                        ) {
                                            Ok((source_width, source_height)) => {
                                                let pixel_buffer = scrap::PixelBuffer::with_BGRA(
                                                    &texture_bgra,
                                                    source_width,
                                                    source_height,
                                                );
                                                if let Err(err) = scrap::convert_to_yuv(
                                                    &pixel_buffer,
                                                    encoder_format.clone(),
                                                    &mut scaled_yuv,
                                                    &mut mid_data,
                                                ) {
                                                    log::warn!("CPU texture convert failed for connection {} display {}: {err}", key.conn_id, key.display);
                                                    continue;
                                                }
                                                EncodeInput::YUV(
                                                    &scaled_yuv[..scaled_buffer_len(&encoder_format)],
                                                )
                                            }
                                            Err(err) => {
                                                hbb_common::throttled_log!(
                                                    Duration::from_secs(5),
                                                    warn,
                                                    "CPU texture download failed for connection {} display {}: {err}",
                                                    key.conn_id,
                                                    key.display
                                                );
                                                continue;
                                            }
                                        }
                                    }
                                    #[cfg(not(windows))]
                                    {
                                        continue;
                                    }
                                }
                            } else if let Some(source_yuv) = source_yuv {
                                EncodeInput::YUV(source_yuv)
                            } else {
                                continue;
                            }
                        } else if let Some(source_yuv) = source_yuv {
                            let src_fmt = encoder.yuvfmt();
                            let dst_fmt = profiled.encoder.yuvfmt();
                            if src_fmt.pixfmt != dst_fmt.pixfmt {
                                hbb_common::throttled_log!(
                                    Duration::from_secs(5),
                                    warn,
                                    "stream profile pixfmt mismatch for connection {} display {}: {:?} vs {:?}",
                                    key.conn_id,
                                    key.display,
                                    src_fmt.pixfmt,
                                    dst_fmt.pixfmt
                                );
                                continue;
                            }
                            let scaled = scrap::scale_i420(
                                source_yuv,
                                &src_fmt,
                                &mut scaled_yuv,
                                target_width,
                                target_height,
                            )?;
                            EncodeInput::YUV(&scaled_yuv[..scaled_buffer_len(&scaled)])
                        } else if let Some((texture, _)) = texture_frame {
                            #[cfg(windows)]
                            {
                                if encoder_inputs_texture(&profiled.encoder) {
                                    if profiled.scaler.is_none() {
                                        match scrap::TextureScaler::new(
                                            texture,
                                            target_width,
                                            target_height,
                                        ) {
                                            Ok(scaler) => profiled.scaler = Some(scaler),
                                            Err(err) => {
                                                log::warn!(
                                                    "GPU texture scaler init failed for connection {} display {}, switching to RAM encoder: {err}",
                                                    key.conn_id,
                                                    key.display
                                                );
                                                profiled.force_ram = true;
                                                profiled.next_frame_at = None;
                                                continue;
                                            }
                                        }
                                    }
                                    let scaled = match profiled.scaler.as_mut() {
                                        Some(scaler) => scaler.scale(texture),
                                        None => continue,
                                    };
                                    match scaled {
                                        Ok(pointer) => EncodeInput::Texture((pointer, 0)),
                                        Err(err) => {
                                            log::warn!(
                                                "GPU texture scale failed for connection {} display {}, switching to RAM encoder: {err}",
                                                key.conn_id,
                                                key.display
                                            );
                                            profiled.scaler = None;
                                            profiled.force_ram = true;
                                            profiled.next_frame_at = None;
                                            continue;
                                        }
                                    }
                                } else {
                                    let encoder_format = profiled.encoder.yuvfmt();
                                    match scrap::download_texture_bgra(
                                        texture,
                                        &mut texture_bgra,
                                    ) {
                                        Ok((source_width, source_height)) => {
                                            scrap::scale_bgra(
                                                &texture_bgra,
                                                source_width,
                                                source_height,
                                                &mut texture_bgra_scaled,
                                                target_width,
                                                target_height,
                                            )?;
                                            let pixel_buffer = scrap::PixelBuffer::with_BGRA(
                                                &texture_bgra_scaled,
                                                target_width,
                                                target_height,
                                            );
                                            scrap::convert_to_yuv(
                                                &pixel_buffer,
                                                encoder_format.clone(),
                                                &mut scaled_yuv,
                                                &mut mid_data,
                                            )?;
                                            EncodeInput::YUV(
                                                &scaled_yuv[..scaled_buffer_len(&encoder_format)],
                                            )
                                        }
                                        Err(err) => {
                                            hbb_common::throttled_log!(
                                                Duration::from_secs(5),
                                                warn,
                                                "CPU texture download failed for connection {} display {}: {err}",
                                                key.conn_id,
                                                key.display
                                            );
                                            continue;
                                        }
                                    }
                                }
                            }
                            #[cfg(not(windows))]
                            {
                                hbb_common::throttled_log!(
                                    Duration::from_secs(5),
                                    warn,
                                    "stream profile for connection {} display {} cannot resize this texture frame",
                                    key.conn_id,
                                    key.display
                                );
                                continue;
                            }
                        } else {
                            continue;
                        };
                        let encode_started = Instant::now();
                        match profiled.encoder.encode_to_message(input, ms) {
                            Ok(mut frame) if frame.union.is_some() => {
                                let encode_duration = encode_started.elapsed();
                                if is_custom_budget {
                                    if let Some(budget) =
                                        SESSION_BUDGETS.lock().unwrap().get_mut(&key.conn_id)
                                    {
                                        budget.observe_encode_duration(encode_duration);
                                    }
                                }
                                profiled.produced_frame = true;
                                profiled.encode_failures = 0;
                                let frame_is_key = video_frame_is_keyframe(&frame);
                                if profiled_keyframe_requested {
                                    if frame_is_key {
                                        profiled.missed_keyframe_requests = 0;
                                    } else {
                                        profiled.missed_keyframe_requests =
                                            profiled.missed_keyframe_requests.saturating_add(1);
                                        if profiled.missed_keyframe_requests >= 2 {
                                            log::warn!(
                                                "profiled encoder ignored {} consecutive in-place keyframe requests for connection {} display {}, forcing encoder recreate",
                                                profiled.missed_keyframe_requests,
                                                key.conn_id,
                                                key.display
                                            );
                                            profiled.missed_keyframe_requests = 0;
                                            profiled.generation =
                                                profiled.generation.wrapping_sub(1);
                                        }
                                    }
                                } else if frame_is_key {
                                    profiled.missed_keyframe_requests = 0;
                                }
                                frame.display = display_idx as _;
                                frame.encoded_width = target_width as _;
                                frame.encoded_height = target_height as _;
                                let mut msg = Message::new();
                                msg.set_video_frame(frame);
                                let encoded_bytes = msg.compute_size() as u64;
                                if sp.send_video_frame_to(msg, key.conn_id) {
                                    profiled_sent_ids.insert(key.conn_id);
                                    profiled_handled_ids.insert(key.conn_id);
                                }
                                let target_bitrate = profiled.encoder.bitrate();
                                let reference_bitrate = profile.reference_bitrate_kbps;
                                let adaptive_budget = profile.adaptive_budget_kbps();
                                let recorded = profiled.sampler.record_encoded(
                                    now,
                                    encoded_bytes,
                                    Some(encode_duration),
                                );
                                if recorded {
                                    if let Some(entry) = STREAM_PROFILES
                                        .lock()
                                        .unwrap()
                                        .get_mut(key)
                                    {
                                        entry.measured_bitrate_kbps =
                                            profiled.sampler.measured_bitrate_kbps;
                                        entry.target_bitrate_kbps = target_bitrate;
                                    }
                                }
                                if profiled.sampler.should_send_telemetry(now) {
                                    let telemetry_msg = build_stream_telemetry_message(
                                        display_idx,
                                        vs.source,
                                        capture_width,
                                        capture_height,
                                        target_width,
                                        target_height,
                                        profile.fps,
                                        &profiled.sampler,
                                        target_bitrate,
                                        profile.quality,
                                        profiled.codec_format,
                                        profiled.use_i444,
                                        profile.generation,
                                        is_custom_budget.then_some((reference_bitrate, adaptive_budget)),
                                    );
                                    sp.send_to(telemetry_msg, key.conn_id);
                                }
                            }
                            Ok(_) => {}
                            Err(err) => {
                                profiled.encode_failures = profiled.encode_failures.saturating_add(1);
                                if encoder_inputs_texture(&profiled.encoder) && profiled.encode_failures >= 2 {
                                    log::warn!(
                                        "VRAM stream profile encode failed {} times for connection {} display {}, switching to RAM encoder: {err}",
                                        profiled.encode_failures,
                                        key.conn_id,
                                        key.display
                                    );
                                    profiled.force_ram = true;
                                    profiled.next_frame_at = None;
                                } else {
                                    hbb_common::throttled_log!(
                                        Duration::from_secs(5),
                                        warn,
                                        "stream profile encode failed for connection {} display {}: {err}",
                                        key.conn_id,
                                        key.display
                                    );
                                }
                            }
                        }
                    }
                    profiled_encoders.retain(|key, _| {
                        sp.is_subed(key.conn_id)
                            && STREAM_PROFILES.lock().unwrap().contains_key(key)
                    });
                    let remaining = sp.subscriber_ids();
                    let remaining = remaining
                        .difference(&profiled_handled_ids)
                        .copied()
                        .collect::<HashSet<_>>();
                    let mut all_sent_ids = profiled_sent_ids;
                    let shared_explicit_info = if !remaining.is_empty() {
                        let mut budgets = SESSION_BUDGETS.lock().unwrap();
                        let mut min_pending: Option<u32> = None;
                        let mut min_fps: Option<u32> = None;
                        let mut min_ref: Option<u32> = None;
                        let mut min_adaptive: Option<u32> = None;
                        let mut all_explicit = true;
                        for conn_id in &remaining {
                            if let Some(budget) = budgets.get_mut(conn_id) {
                                if let Some(kbps) = budget.take_pending_bitrate() {
                                    min_pending =
                                        Some(min_pending.map_or(kbps, |cur| cur.min(kbps)));
                                }
                                let fps = budget.effective_fps();
                                min_fps = Some(min_fps.map_or(fps, |cur| cur.min(fps)));
                                let ref_kbps = budget.clarity_floor_kbps();
                                min_ref = Some(min_ref.map_or(ref_kbps, |cur| cur.min(ref_kbps)));
                                let adaptive = budget.adaptive_total_kbps();
                                min_adaptive =
                                    Some(min_adaptive.map_or(adaptive, |cur| cur.min(adaptive)));
                            } else {
                                all_explicit = false;
                            }
                        }
                        if all_explicit {
                            Some((min_pending, min_fps, min_ref, min_adaptive))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    static_refresh.set_explicit_policy(shared_explicit_info.is_some());
                    if !remaining.is_empty() || profiled_handled_ids.is_empty() {
                        if let Some((pending_kbps, eff_fps, _, _)) = shared_explicit_info {
                            if let Some(kbps) = pending_kbps {
                                if needs_amf_bitrate_recreate(
                                    encoder.is_amf(),
                                    shared_init_bitrate,
                                    kbps,
                                ) {
                                    log::info!(
                                        "AMF shared encoder bitrate {} -> {} kb/s on display {}, scheduling in-place recreate",
                                        shared_init_bitrate,
                                        kbps,
                                        display_idx
                                    );
                                    shared_recreate_needed = true;
                                } else if let Ok(applied) = encoder.set_bitrate_kbps(kbps) {
                                    VIDEO_QOS.lock().unwrap().store_bitrate(applied);
                                    let mut budgets = SESSION_BUDGETS.lock().unwrap();
                                    for conn_id in &remaining {
                                        if let Some(budget) = budgets.get_mut(conn_id) {
                                            budget.commit_applied_bitrate(applied);
                                        }
                                    }
                                }
                            }
                            if let Some(fps) = eff_fps {
                                let explicit_spf =
                                    Duration::from_secs_f32(1.0 / fps.max(1) as f32);
                                if target_fps != fps {
                                    target_fps = fps;
                                    encoder.set_fps(fps);
                                }
                                if needs_fps_recreate(
                                    encoder.is_amf(),
                                    encoder.is_nvenc(),
                                    shared_init_fps,
                                    fps,
                                ) {
                                    log::info!(
                                        "Shared hardware encoder FPS {} -> {} on display {}, scheduling in-place recreate",
                                        shared_init_fps,
                                        fps,
                                        display_idx
                                    );
                                    shared_recreate_needed = true;
                                }
                                spf = explicit_spf;
                                #[cfg(windows)]
                                {
                                    effective_spf = if is_gdi {
                                        spf.max(GDI_POLL_MIN_SPF)
                                    } else {
                                        spf
                                    };
                                }
                                #[cfg(not(windows))]
                                {
                                    effective_spf = spf;
                                }
                            }
                        } else if needs_fps_recreate(
                            encoder.is_amf(),
                            encoder.is_nvenc(),
                            shared_init_fps,
                            target_fps,
                        ) {
                            log::info!(
                                "Shared hardware encoder QoS FPS {} -> {} on display {}, scheduling in-place recreate",
                                shared_init_fps,
                                target_fps,
                                display_idx
                            );
                            shared_recreate_needed = true;
                        }
                        let shared_keyframe_requested =
                            take_any_keyframe_requested(&remaining, vs.source, display_idx);
                        if shared_keyframe_requested {
                            encoder.request_keyframe();
                        }
                        let result = handle_one_frame_without(
                            display_idx,
                            &sp,
                            match source {
                                Some(source) => source,
                                None => match texture_frame {
                                    Some(texture) => EncodeInput::Texture(texture),
                                    None => continue,
                                },
                            },
                            ms,
                            &mut encoder,
                            recorder.clone(),
                            &mut encode_fail_counter,
                            &mut first_frame,
                            &mut encoder_warmed_up,
                            capture_width,
                            capture_height,
                            &profiled_handled_ids,
                        )?;
                        if shared_keyframe_requested {
                            if result.is_keyframe {
                                shared_missed_keyframe_requests = 0;
                            } else if !result.send_conn_ids.is_empty() {
                                shared_missed_keyframe_requests =
                                    shared_missed_keyframe_requests.saturating_add(1);
                                if shared_missed_keyframe_requests >= 2 {
                                    log::warn!(
                                        "shared encoder ignored {} consecutive in-place keyframe requests on display {}, triggering encoder refresh",
                                        shared_missed_keyframe_requests,
                                        display_idx
                                    );
                                    shared_missed_keyframe_requests = 0;
                                    sp.set_option_bool(OPTION_REFRESH, true);
                                }
                            }
                        } else if result.is_keyframe {
                            shared_missed_keyframe_requests = 0;
                        }
                        if shared_explicit_info.is_some() && !result.send_conn_ids.is_empty() {
                            let elapsed = result.encode_duration;
                            let mut budgets = SESSION_BUDGETS.lock().unwrap();
                            for conn_id in &result.send_conn_ids {
                                if let Some(budget) = budgets.get_mut(conn_id) {
                                    budget.observe_encode_duration(elapsed);
                                }
                            }
                        }
                        static_refresh.on_frame_encoded(&result);
                        if !result.send_conn_ids.is_empty() {
                            shared_sampler.record_encoded(
                                now,
                                result.encoded_bytes,
                                Some(result.encode_duration),
                            );
                            if shared_sampler.should_send_telemetry(now) {
                                let tel_fps = shared_explicit_info
                                    .and_then(|(_, fps, _, _)| fps)
                                    .unwrap_or_else(|| VIDEO_QOS.lock().unwrap().fps());
                                let budget_details = shared_explicit_info
                                    .and_then(|(_, _, ref_kbps, adaptive)| {
                                        Some((ref_kbps?, adaptive?))
                                    });
                                let telemetry_msg = build_stream_telemetry_message(
                                    display_idx,
                                    vs.source,
                                    capture_width,
                                    capture_height,
                                    capture_width,
                                    capture_height,
                                    tel_fps,
                                    &shared_sampler,
                                    encoder.bitrate(),
                                    quality,
                                    codec_format,
                                    use_i444,
                                    0,
                                    budget_details,
                                );
                                for conn_id in &result.send_conn_ids {
                                    sp.send_to(telemetry_msg.clone(), *conn_id);
                                }
                            }
                        }
                        all_sent_ids.extend(result.send_conn_ids);
                    }
                    if !all_sent_ids.is_empty() {
                        frame_controller.set_send(now, all_sent_ids);
                        send_counter += 1;
                    }
                }
                #[cfg(windows)]
                {
                    if !c.is_gdi() && !dxgi_frame_seen {
                        dxgi_frame_seen = true;
                        #[cfg(feature = "vram")]
                        VRamEncoder::set_fallback_gdi(sp.name(), false);
                    }
                    try_gdi = 0;
                }
                Ok(())
            }
            Err(err) => Err(err),
        };

        match res {
            Err(ref e) if e.kind() == WouldBlock => {
                #[cfg(windows)]
                if dxgi_recovery_started
                    .map(|started| started.elapsed() >= DXGI_RECOVERY_FRAME_GRACE)
                    .unwrap_or(true)
                {
                    if try_gdi > 0 && !c.is_gdi() && !always_dxgi {
                        if try_gdi > 3 && start.elapsed() >= GDI_FALLBACK_MIN_DELAY {
                            let diag = c.dxgi_diag().unwrap_or_default();
                            c.set_gdi();
                            set_active_screen_capture_backend("gdi");
                            try_gdi = 0;
                            log::info!(
                                "No image after {:?}, fall back to gdi ({diag})",
                                start.elapsed()
                            );
                        } else {
                            try_gdi += 1;
                        }
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    would_block_count += 1;
                    if !is_x11() {
                        if would_block_count >= 100 {
                            // to-do: Unknown reason for WouldBlock 100 times (seconds = 100 * 1 / fps)
                            // https://github.com/rustdesk/rustdesk/blob/63e6b2f8ab51743e77a151e2b7ff18816f5fa2fb/libs/scrap/src/common/wayland.rs#L81
                            //
                            // Do not reset the capturer for now, as it will cause the prompt to show every few minutes.
                            // https://github.com/rustdesk/rustdesk/issues/4276
                            //
                            // super::wayland::clear();
                            // bail!("Wayland capturer none 100 times, try restart capture");
                        }
                    }
                }
                let active_profiled_ids: HashSet<i32> = profiled_encoders
                    .iter()
                    .filter(|(_, p)| p.produced_frame)
                    .map(|(k, _)| k.conn_id)
                    .collect();
                for (key, profiled) in profiled_encoders.iter_mut() {
                    if !profiled.produced_frame
                        || !take_keyframe_requested(key.conn_id, vs.source, display_idx)
                    {
                        continue;
                    }
                    let repeat_input = {
                        #[cfg(all(windows, feature = "vram"))]
                        let tex_repeat = encoder_inputs_texture(&profiled.encoder)
                            .then_some(EncodeInput::Repeat);
                        #[cfg(not(all(windows, feature = "vram")))]
                        let tex_repeat: Option<EncodeInput<'_>> = None;
                        tex_repeat.or_else(|| {
                            (!yuv.is_empty()
                                && profiled.width == capture_width
                                && profiled.height == capture_height)
                                .then_some(EncodeInput::YUV(&yuv))
                        })
                    };
                    if let Some(input) = repeat_input {
                        profiled.encoder.request_keyframe();
                        if let Ok(mut frame) = profiled.encoder.encode_to_message(input, ms) {
                            if frame.union.is_some() {
                                let frame_is_key = video_frame_is_keyframe(&frame);
                                if frame_is_key {
                                    profiled.missed_keyframe_requests = 0;
                                } else {
                                    profiled.missed_keyframe_requests =
                                        profiled.missed_keyframe_requests.saturating_add(1);
                                    if profiled.missed_keyframe_requests >= 2 {
                                        log::warn!(
                                            "profiled encoder ignored {} consecutive static keyframe requests for connection {} display {}, forcing recreate",
                                            profiled.missed_keyframe_requests,
                                            key.conn_id,
                                            key.display
                                        );
                                        profiled.missed_keyframe_requests = 0;
                                        profiled.generation =
                                            profiled.generation.wrapping_sub(1);
                                    }
                                }
                                frame.display = display_idx as _;
                                frame.encoded_width = profiled.width as _;
                                frame.encoded_height = profiled.height as _;
                                let mut msg = Message::new();
                                msg.set_video_frame(frame);
                                sp.send_video_frame_to(msg, key.conn_id);
                            }
                        }
                    } else {
                        // Re-arm so the next live frame emits an in-place IDR.
                        request_keyframe(key.conn_id, vs.source, display_idx);
                    }
                }
                let shared_sub_ids: HashSet<i32> = sp
                    .subscriber_ids()
                    .difference(&active_profiled_ids)
                    .copied()
                    .collect();
                if !shared_sub_ids.is_empty()
                    && take_any_keyframe_requested(&shared_sub_ids, vs.source, display_idx)
                {
                    let repeat_input = {
                        #[cfg(all(windows, feature = "vram"))]
                        let tex_repeat =
                            encoder.input_texture().then_some(EncodeInput::Repeat);
                        #[cfg(not(all(windows, feature = "vram")))]
                        let tex_repeat: Option<EncodeInput<'_>> = None;
                        tex_repeat
                            .or_else(|| (!yuv.is_empty()).then_some(EncodeInput::YUV(&yuv)))
                    };
                    if let Some(input) = repeat_input {
                        encoder.request_keyframe();
                        if let Ok(result) = handle_one_frame_without(
                            display_idx,
                            &sp,
                            input,
                            ms,
                            &mut encoder,
                            recorder.clone(),
                            &mut encode_fail_counter,
                            &mut first_frame,
                            &mut encoder_warmed_up,
                            capture_width,
                            capture_height,
                            &active_profiled_ids,
                        ) {
                            if result.is_keyframe {
                                shared_missed_keyframe_requests = 0;
                            } else if !result.send_conn_ids.is_empty() {
                                shared_missed_keyframe_requests =
                                    shared_missed_keyframe_requests.saturating_add(1);
                                if shared_missed_keyframe_requests >= 2 {
                                    log::warn!(
                                        "shared encoder ignored {} consecutive static keyframe requests on display {}, triggering encoder refresh",
                                        shared_missed_keyframe_requests,
                                        display_idx
                                    );
                                    shared_missed_keyframe_requests = 0;
                                    sp.set_option_bool(OPTION_REFRESH, true);
                                }
                            }
                            if !result.send_conn_ids.is_empty() {
                                frame_controller.set_send(now, result.send_conn_ids);
                                send_counter += 1;
                            }
                        }
                    } else if let Some(&first_id) = shared_sub_ids.iter().next() {
                        request_keyframe(first_id, vs.source, display_idx);
                    }
                }
                if let Some(since) = refresh_waiting_frame_since {
                    #[cfg(feature = "vram")]
                    let input_texture = encoder.input_texture();
                    #[cfg(not(feature = "vram"))]
                    let input_texture = false;
                    if first_frame && !input_texture && !yuv.is_empty() {
                        let send_conn_ids = handle_one_frame_without(
                            display_idx,
                            &sp,
                            EncodeInput::YUV(&yuv),
                            ms,
                            &mut encoder,
                            recorder.clone(),
                            &mut encode_fail_counter,
                            &mut first_frame,
                            &mut encoder_warmed_up,
                            capture_width,
                            capture_height,
                            &active_profiled_ids,
                        )?
                        .send_conn_ids;
                        static_refresh.on_encoded(!send_conn_ids.is_empty());
                        frame_controller.set_send(now, send_conn_ids);
                        send_counter += 1;
                        refresh_waiting_frame_since = None;
                    } else if first_frame && since.elapsed() >= Duration::from_millis(500) {
                        log::debug!("In-place refresh waited >500ms on static screen, switching");
                        bail!("SWITCH");
                    }
                }
                if !encoder.latency_free() && yuv.len() > 0 {
                    // yun.len() > 0 means the frame is not texture.
                    if repeat_encode_counter < repeat_encode_max {
                        repeat_encode_counter += 1;
                        let send_conn_ids = handle_one_frame_without(
                            display_idx,
                            &sp,
                            EncodeInput::YUV(&yuv),
                            ms,
                            &mut encoder,
                            recorder.clone(),
                            &mut encode_fail_counter,
                            &mut first_frame,
                            &mut encoder_warmed_up,
                            capture_width,
                            capture_height,
                            &active_profiled_ids,
                        )?
                        .send_conn_ids;
                        static_refresh.on_encoded(!send_conn_ids.is_empty());
                        frame_controller.set_send(now, send_conn_ids);
                        send_counter += 1;
                    }
                }
                static_refresh.try_encode_without(
                    &yuv,
                    spf,
                    quality,
                    now,
                    ms,
                    &mut encoder,
                    &mut frame_controller,
                    &active_profiled_ids,
                )?;
            }
            Err(err) => {
                #[cfg(windows)]
                // The display-change check can restart capture before error handling below.
                let recovery_attempt = if !c.is_gdi() && err.kind() == ConnectionReset {
                    dxgi_recovery_state.lock().unwrap().next_attempt()
                } else {
                    None
                };
                // This check may be redundant, but it is better to be safe.
                // The previous check in `sp.is_option_true(OPTION_REFRESH)` block may be enough.
                if vs.source.is_monitor() {
                    try_broadcast_display_changed(&sp, display_idx, &c, true)?;
                }

                #[cfg(windows)]
                if !c.is_gdi() {
                    if always_dxgi && err.kind() == ConnectionReset {
                        log::debug!(
                            "dxgi access lost under always-directx policy, retrying DXGI capture: {err:?}"
                        );
                        // Bounded backoff that wakes promptly if policy changes or session ends.
                        for _ in 0..5 {
                            if !sp.ok()
                                || capture_policy_gen != screen_capture_policy_generation()
                                || effective_screen_capture_mode() != ScreenCaptureMode::Dxgi
                            {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        bail!("SWITCH");
                    }
                    if err.kind() == ConnectionReset {
                        if let Some(attempt) = recovery_attempt {
                            log::debug!(
                                "dxgi access lost, restart capture: attempt {attempt}, error: {err:?}"
                            );
                            bail!("SWITCH");
                        }
                        log::warn!(
                            "dxgi access lost after {DXGI_RECOVERY_LIMIT} restarts in {} seconds, fall back to gdi: {err:?}",
                            DXGI_RECOVERY_WINDOW.as_secs()
                        );
                        dxgi_recovery_state.lock().unwrap().take_fallback_pending();
                    }
                    c.set_gdi();
                    set_active_screen_capture_backend("gdi");
                    log::info!("dxgi error, fall back to gdi: {:?}", err);
                    continue;
                }
                return Err(err.into());
            }
            _ => {
                #[cfg(target_os = "linux")]
                {
                    would_block_count = 0;
                }
            }
        }

        let mut fetched_conn_ids = HashSet::new();
        let timeout_millis = 3_000u64;
        let wait_begin = Instant::now();
        while wait_begin.elapsed().as_millis() < timeout_millis as _ {
            if vs.source.is_monitor() {
                check_privacy_mode_changed(&sp, display_idx, &c)?;
            }
            frame_controller.try_wait_next(&mut fetched_conn_ids, 300);
            // break if all connections have received current frame
            if fetched_conn_ids.len() >= frame_controller.send_conn_ids.len() {
                break;
            }
        }
        DISPLAY_CONN_IDS.lock().unwrap().remove(&display_idx);

        let elapsed = now.elapsed();
        // may need to enable frame(timeout)
        log::trace!("{:?} {:?}", time::Instant::now(), elapsed);
        if elapsed < effective_spf {
            std::thread::sleep(effective_spf - elapsed);
        }
    }

    Ok(())
}

struct Raii {
    display_idx: usize,
    name: String,
    try_vram: bool,
    sp: GenericService,
    #[cfg(windows)]
    dxgi_recovery_state: Arc<Mutex<DxgiRecoveryState>>,
}

impl Raii {
    fn new(
        display_idx: usize,
        name: String,
        sp: GenericService,
        #[cfg(windows)] dxgi_recovery_state: Arc<Mutex<DxgiRecoveryState>>,
    ) -> Self {
        log::info!("new video service: {}", name);
        VIDEO_QOS.lock().unwrap().new_display(name.clone());
        Raii {
            display_idx,
            name,
            try_vram: true,
            sp,
            #[cfg(windows)]
            dxgi_recovery_state,
        }
    }
}

impl Drop for Raii {
    fn drop(&mut self) {
        log::info!("stop video service: {}", self.name);
        if !self.sp.ok() {
            // All subscribers disconnected: reset transient DXGI/GDI recovery state so the
            // next connection always retries DXGI + VRAM instead of staying stuck in GDI.
            #[cfg(windows)]
            self.dxgi_recovery_state.lock().unwrap().reset();
            #[cfg(all(windows, feature = "vram"))]
            VRamEncoder::set_fallback_gdi(self.name.clone(), false);
        }
        #[cfg(feature = "vram")]
        if self.try_vram {
            VRamEncoder::set_not_use(self.name.clone(), false);
        }
        #[cfg(feature = "vram")]
        Encoder::update(scrap::codec::EncodingUpdate::Check);
        VIDEO_QOS.lock().unwrap().remove_display(&self.name);
        DISPLAY_CONN_IDS.lock().unwrap().remove(&self.display_idx);
    }
}

#[allow(clippy::too_many_arguments)]
fn setup_encoder(
    c: &CapturerInfo,
    name: String,
    quality: f32,
    target_fps: u32,
    initial_bitrate_kbps: Option<u32>,
    client_record: bool,
    record_incoming: bool,
    last_portable_service_running: bool,
    source: VideoSource,
    display_idx: usize,
    width: usize,
    height: usize,
) -> ResultType<(
    Encoder,
    EncoderCfg,
    CodecFormat,
    bool,
    Arc<Mutex<Option<Recorder>>>,
)> {
    let candidates = get_profiled_encoder_candidates(
        EncoderTemplate::from_capturer(c),
        name.to_string(),
        quality,
        target_fps,
        initial_bitrate_kbps,
        client_record || record_incoming,
        last_portable_service_running,
        source,
        width,
        height,
        false,
    );
    let recorder = get_recorder(record_incoming, display_idx, source == VideoSource::Camera);
    let mut last_err = None;
    for encoder_cfg in candidates {
        let use_i444 = Encoder::use_i444(&encoder_cfg);
        match Encoder::new(encoder_cfg.clone(), use_i444) {
            Ok(encoder) => {
                Encoder::set_fallback(&encoder_cfg);
                let codec_format = Encoder::negotiated_codec();
                return Ok((encoder, encoder_cfg, codec_format, use_i444, recorder));
            }
            Err(err) => {
                log::warn!(
                    "Encoder candidate {:?} failed on display {}, trying next fallback: {err}",
                    encoder_cfg,
                    display_idx
                );
                last_err = Some(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("No encoder candidates available")))
}

#[derive(Clone, Copy, Debug)]
struct EncoderTemplate {
    width: usize,
    height: usize,
    #[cfg(windows)]
    gdi: bool,
    #[cfg(feature = "vram")]
    device: scrap::AdapterDevice,
}

impl EncoderTemplate {
    fn from_capturer(c: &CapturerInfo) -> Self {
        Self {
            width: c.width,
            height: c.height,
            #[cfg(windows)]
            gdi: c.is_gdi(),
            #[cfg(feature = "vram")]
            device: c.device(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn get_profiled_encoder_candidates(
    template: EncoderTemplate,
    name: String,
    quality: f32,
    target_fps: u32,
    initial_bitrate_kbps: Option<u32>,
    record: bool,
    portable_service: bool,
    source: VideoSource,
    width: usize,
    height: usize,
    force_ram: bool,
) -> Vec<EncoderCfg> {
    let mut candidates = build_encoder_candidates(
        template,
        name,
        quality,
        target_fps,
        initial_bitrate_kbps,
        record,
        portable_service,
        source,
        !force_ram,
    );
    for config in &mut candidates {
        resize_encoder_config(config, width as _, height as _);
    }
    candidates
}

#[allow(clippy::too_many_arguments)]
fn build_encoder_candidates(
    template: EncoderTemplate,
    _name: String,
    quality: f32,
    target_fps: u32,
    initial_bitrate_kbps: Option<u32>,
    record: bool,
    _portable_service: bool,
    _source: VideoSource,
    _allow_vram: bool,
) -> Vec<EncoderCfg> {
    #[cfg(all(windows, feature = "vram"))]
    if _portable_service || template.gdi || _source == VideoSource::Camera {
        log::info!("gdi:{}, portable:{}", template.gdi, _portable_service);
        VRamEncoder::set_not_use(_name, true);
    }
    #[cfg(feature = "vram")]
    Encoder::update(scrap::codec::EncodingUpdate::Check);
    let keyframe_interval = if record { Some(240) } else { None };
    let negotiated_codec = Encoder::negotiated_codec();
    let usable = Encoder::usable_encoding();
    let prefer_i444 = Encoder::prefer_i444();
    let peer_supports = |codec: CodecFormat| -> bool {
        if codec == negotiated_codec {
            return true;
        }
        match &usable {
            Some(u) => match codec {
                CodecFormat::H264 => u.h264,
                CodecFormat::H265 => u.h265,
                CodecFormat::AV1 => u.av1,
                CodecFormat::VP8 => u.vp8,
                CodecFormat::VP9 => true,
                CodecFormat::Unknown => false,
            },
            None => false,
        }
    };

    let snapshot = scrap::gpu_affinity::build_affinity_snapshot();
    #[cfg(feature = "vram")]
    let capture_luid = template.device.luid;
    #[cfg(not(feature = "vram"))]
    let capture_luid: i64 = 0;

    #[cfg(feature = "vram")]
    let vram_enabled = _allow_vram && scrap::codec::enable_vram_option(true);
    #[cfg(not(feature = "vram"))]
    let vram_enabled = false;

    #[cfg(feature = "vram")]
    let vram_caps: Vec<scrap::gpu_affinity::VramCap> = if vram_enabled {
        let mut caps = Vec::new();
        for codec in [
            CodecFormat::H264,
            CodecFormat::H265,
            CodecFormat::AV1,
            CodecFormat::VP9,
        ] {
            if !peer_supports(codec) {
                continue;
            }
            if prefer_i444 && matches!(codec, CodecFormat::AV1 | CodecFormat::VP9) {
                continue;
            }
            for f in VRamEncoder::available(codec) {
                caps.push(scrap::gpu_affinity::VramCap {
                    luid: f.luid,
                    backend: scrap::gpu_affinity::driver_to_backend(f.vendor.clone()).to_owned(),
                    codec,
                });
            }
        }
        caps
    } else {
        Vec::new()
    };
    #[cfg(not(feature = "vram"))]
    let vram_caps: Vec<scrap::gpu_affinity::VramCap> = Vec::new();

    #[cfg(feature = "hwcodec")]
    let hwram_caps: Vec<scrap::gpu_affinity::HwRamCap> = if scrap::codec::enable_hwcodec_option() {
        let mut caps = Vec::new();
        for codec in [
            CodecFormat::H264,
            CodecFormat::H265,
            CodecFormat::AV1,
            CodecFormat::VP9,
        ] {
            if !peer_supports(codec) {
                continue;
            }
            if prefer_i444 && matches!(codec, CodecFormat::AV1 | CodecFormat::VP9) {
                continue;
            }
            for r in HwRamEncoder::available(codec) {
                let backend = scrap::gpu_affinity::hwram_name_to_backend(&r.name).to_owned();
                caps.push(scrap::gpu_affinity::HwRamCap {
                    name: r.name,
                    backend,
                    codec,
                });
            }
        }
        caps
    } else {
        Vec::new()
    };
    #[cfg(not(feature = "hwcodec"))]
    let hwram_caps: Vec<scrap::gpu_affinity::HwRamCap> = Vec::new();

    let planned = scrap::gpu_affinity::plan_encoder_candidates(
        capture_luid,
        negotiated_codec,
        vram_enabled,
        &snapshot.config,
        &snapshot.gpus,
        &vram_caps,
        &hwram_caps,
        scrap::gpu_affinity::is_candidate_cooled_down,
    );

    let mut configs = Vec::with_capacity(planned.len().max(1));
    for item in planned {
        match item {
            #[cfg(feature = "vram")]
            scrap::gpu_affinity::PlannedEncoder::Vram {
                luid,
                backend,
                codec,
            } => {
                if vram_enabled && luid == template.device.luid {
                    if let Some(feature) =
                        VRamEncoder::try_get_matching(luid, codec, Some(backend.as_str()))
                    {
                        configs.push(EncoderCfg::VRAM(VRamEncoderConfig {
                            device: template.device,
                            width: template.width,
                            height: template.height,
                            quality,
                            fps: target_fps,
                            feature,
                            keyframe_interval,
                            initial_bitrate_kbps,
                        }));
                    }
                }
            }
            #[cfg(not(feature = "vram"))]
            scrap::gpu_affinity::PlannedEncoder::Vram { .. } => {}
            #[cfg(feature = "hwcodec")]
            scrap::gpu_affinity::PlannedEncoder::HwRam { name, codec, .. } => {
                if let Some(hw) = HwRamEncoder::available(codec)
                    .into_iter()
                    .find(|c| c.name == name)
                {
                    configs.push(EncoderCfg::HWRAM(HwRamEncoderConfig {
                        name: hw.name,
                        mc_name: hw.mc_name,
                        width: template.width,
                        height: template.height,
                        quality,
                        fps: target_fps,
                        keyframe_interval,
                        initial_bitrate_kbps,
                    }));
                }
            }
            #[cfg(not(feature = "hwcodec"))]
            scrap::gpu_affinity::PlannedEncoder::HwRam { .. } => {}
            scrap::gpu_affinity::PlannedEncoder::Software { codec } => match codec {
                CodecFormat::AV1 => configs.push(EncoderCfg::AOM(AomEncoderConfig {
                    width: template.width as _,
                    height: template.height as _,
                    quality,
                    keyframe_interval,
                    initial_bitrate_kbps,
                })),
                CodecFormat::VP8 => configs.push(EncoderCfg::VPX(VpxEncoderConfig {
                    width: template.width as _,
                    height: template.height as _,
                    quality,
                    codec: VpxVideoCodecId::VP8,
                    keyframe_interval,
                    initial_bitrate_kbps,
                })),
                _ => configs.push(EncoderCfg::VPX(VpxEncoderConfig {
                    width: template.width as _,
                    height: template.height as _,
                    quality,
                    codec: VpxVideoCodecId::VP9,
                    keyframe_interval,
                    initial_bitrate_kbps,
                })),
            },
        }
    }

    if configs.is_empty() {
        configs.push(EncoderCfg::VPX(VpxEncoderConfig {
            width: template.width as _,
            height: template.height as _,
            quality,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval,
            initial_bitrate_kbps,
        }));
    }
    configs
}

fn resize_encoder_config(config: &mut EncoderCfg, width: u32, height: u32) {
    match config {
        EncoderCfg::VPX(vpx) => { vpx.width = width; vpx.height = height; }
        EncoderCfg::AOM(aom) => { aom.width = width; aom.height = height; }
        #[cfg(feature = "hwcodec")]
        EncoderCfg::HWRAM(hw) => { hw.width = width as _; hw.height = height as _; }
        #[cfg(feature = "vram")]
        EncoderCfg::VRAM(vram) => { vram.width = width as _; vram.height = height as _; }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_custom_video_reply(
    request_id: String,
    accepted: bool,
    reason: String,
    policy: Option<&super::bitrate_policy::CustomVideoPolicy>,
    profile: Option<&ConnectionStreamProfile>,
    applied_fps: Option<u32>,
) -> Message {
    let mut reply = VideoBudgetUpdate::new();
    reply.request_id = request_id;
    reply.accepted = accepted;
    reply.reason = reason;
    reply.source = if policy.is_some() {
        VideoBudgetSource::VIDEO_BUDGET_SOURCE_TARGET
    } else {
        VideoBudgetSource::VIDEO_BUDGET_SOURCE_LEGACY
    }
    .into();
    reply.rate_control = VideoRateControl::VIDEO_RATE_CONTROL_CONSTRAINED_VBR.into();
    if let Some(policy) = policy {
        reply.target_bitrate_kbps = policy.target_bitrate_kbps;
        reply.reference_bitrate_kbps = policy.reference_bitrate_kbps;
        reply.min_fps = policy.min_fps;
        reply.max_fps = policy.max_fps;
        reply.applied_bitrate_kbps = policy.target_bitrate_kbps;
        reply.applied_fps = applied_fps.unwrap_or(policy.max_fps);
    } else if let Some(profile) = profile {
        reply.target_bitrate_kbps = profile.reference_bitrate_kbps;
        reply.reference_bitrate_kbps = profile.reference_bitrate_kbps;
        reply.min_fps = 1;
        reply.max_fps = 120;
    }
    if let Some(profile) = profile {
        let profile_applied = profile
            .encoder_budget
            .as_ref()
            .map_or(0, |budget| budget.applied_kbps);
        if profile_applied > 0 {
            reply.applied_bitrate_kbps = profile_applied;
        }
        reply.applied_fps = applied_fps.unwrap_or(profile.fps);
    }

    let mut option = OptionMessage::new();
    option.custom_video_policy_reply = hbb_common::protobuf::MessageField::some(reply);
    let mut misc = Misc::new();
    misc.set_option(option);
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

fn decode_custom_policy_request(request: &str) -> ResultType<(String, bitrate_policy::CustomVideoPolicy)> {
    const PREFIX: &str = "rustdesk-video-policy-v1|";
    let value = request
        .strip_prefix(PREFIX)
        .ok_or_else(|| anyhow!("video policy request has no supported prefix"))?;
    let mut parts = value.split('|');
    let request_id = parts
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("video policy request has no request id"))?
        .to_owned();
    let fields = parts.collect::<Vec<_>>();
    if fields.len() != 4 {
        return Err(anyhow!("video policy request is incomplete"));
    }
    bitrate_policy::CustomVideoPolicy::parse(
        fields[0],
        fields[1],
        fields[2],
        fields[3],
    )
    .map(|policy| (request_id, policy))
}

pub fn handle_custom_policy_request(
    conn_id: i32,
    request: &str,
    generation: Option<i64>,
) -> Option<Message> {
    if !request.starts_with("rustdesk-video-policy-v1|") {
        return None;
    }
    let request_id = request.split('|').nth(1).unwrap_or_default().to_owned();
    let decoded = decode_custom_policy_request(request);
    let policy = match decoded {
        Ok((id, policy)) => {
            set_custom_video_policy(conn_id, Some(policy.clone()), false);
            let applied_fps = SESSION_BUDGETS
                .lock()
                .unwrap()
                .get(&conn_id)
                .map(|budget| budget.effective_fps());
            let mut profiles = STREAM_PROFILES.lock().unwrap();
            for (key, profile) in profiles.iter_mut() {
                if key.conn_id == conn_id {
                    profile.refresh_custom_budget(&policy);
                    // Network adaptation controls a byte budget. It must not silently replace
                    // the explicit minimum FPS with the old automatic cap.
                    profile.requested_fps = profile.requested_fps.clamp(policy.min_fps, policy.max_fps);
                    profile.encoder_budget = Some(EncoderBudget::new(profile.fec_encoder_kbps()));
                    if let Some(gen) = generation {
                        profile.generation = gen;
                    }
                }
            }
            let profile = profiles
                .iter()
                .find(|(key, _)| key.conn_id == conn_id)
                .map(|(_, profile)| profile.clone());
            return Some(build_custom_video_reply(
                id,
                true,
                "Applied on the host".to_owned(),
                Some(&policy),
                profile.as_ref(),
                applied_fps,
            ));
        }
        Err(error) => error.to_string(),
    };
    Some(build_custom_video_reply(
        request_id,
        false,
        policy,
        None,
        None,
        None,
    ))
}

fn build_stream_telemetry_message(
    display_idx: usize,
    source: VideoSource,
    desktop_width: usize,
    desktop_height: usize,
    encoded_width: usize,
    encoded_height: usize,
    target_fps: u32,
    sampler: &StreamRateSampler,
    target_bitrate_kbps: u32,
    quality: f32,
    codec_format: CodecFormat,
    use_i444: bool,
    generation: i64,
    budget_details: Option<(u32, u32)>,
) -> Message {
    let mut telemetry = StreamTelemetry::new();
    telemetry.display = display_idx as _;
    telemetry.source = source.service_name_prefix().to_owned();
    telemetry.desktop_width = desktop_width as _;
    telemetry.desktop_height = desktop_height as _;
    telemetry.encoded_width = encoded_width as _;
    telemetry.encoded_height = encoded_height as _;
    telemetry.encoder_fps_x100 = sampler.measured_fps_x100;
    telemetry.target_fps_x100 = target_fps.saturating_mul(100);
    telemetry.bitrate_kbps = sampler.measured_bitrate_kbps;
    telemetry.target_bitrate_kbps = target_bitrate_kbps;
    match budget_details {
        Some((reference, adaptive)) => {
            telemetry.reference_bitrate_kbps = reference;
            telemetry.adaptive_bitrate_kbps = adaptive;
            telemetry.quality_ratio_x1000 = 0;
        }
        None => {
            telemetry.quality_ratio_x1000 = (quality.max(0.0) * 1000.0) as u32;
        }
    }
    telemetry.codec = format!("{:?}", codec_format).to_lowercase();
    telemetry.chroma = if use_i444 {
        "4:4:4".to_owned()
    } else {
        "4:2:0".to_owned()
    };
    telemetry.frame_id = sampler.frame_id;
    telemetry.sample_window_ms = 1000;
    telemetry.generation = generation;
    telemetry.encode_time_x10_ms = sampler.measured_encode_time_x10_ms;
    telemetry.transport = "server".to_owned();
    telemetry.telemetry_bridge = true;
    let mut telemetry_misc = Misc::new();
    telemetry_misc.set_stream_telemetry(telemetry);
    let mut telemetry_msg = Message::new();
    telemetry_msg.set_misc(telemetry_misc);
    telemetry_msg
}

fn scaled_buffer_len(format: &scrap::EncodeYuvFormat) -> usize {
    let y_len = format.stride[0].saturating_mul(format.h);
    match format.pixfmt {
        scrap::Pixfmt::NV12 => {
            y_len.saturating_add(format.stride[1].saturating_mul((format.h + 1) / 2))
        }
        scrap::Pixfmt::I444 => y_len
            .saturating_add(format.stride[1].saturating_mul(format.h))
            .saturating_add(format.stride[2].saturating_mul(format.h)),
        _ => {
            let uv_h = (format.h + 1) / 2;
            y_len
                .saturating_add(format.stride[1].saturating_mul(uv_h))
                .saturating_add(format.stride[2].saturating_mul(uv_h))
        }
    }
}

fn current_profiled_conn_ids(source: VideoSource, display: usize) -> HashSet<i32> {
    STREAM_PROFILES
        .lock()
        .unwrap()
        .keys()
        .filter(|key| key.source == source && key.display == display)
        .map(|key| key.conn_id)
        .collect()
}

fn encoder_inputs_texture(_encoder: &Encoder) -> bool {
    #[cfg(feature = "vram")]
    {
        _encoder.input_texture()
    }
    #[cfg(not(feature = "vram"))]
    {
        false
    }
}

fn get_recorder(
    record_incoming: bool,
    display_idx: usize,
    camera: bool,
) -> Arc<Mutex<Option<Recorder>>> {
    #[cfg(windows)]
    let root = crate::platform::is_root();
    #[cfg(not(windows))]
    let root = false;
    let recorder = if record_incoming {
        use crate::hbbs_http::record_upload;

        let tx = if record_upload::is_enable() {
            let (tx, rx) = std::sync::mpsc::channel();
            record_upload::run(rx);
            Some(tx)
        } else {
            None
        };
        Recorder::new(RecorderContext {
            server: true,
            id: Config::get_id(),
            dir: crate::ui_interface::video_save_directory(root),
            display_idx,
            camera,
            tx,
        })
        .map_or(Default::default(), |r| Arc::new(Mutex::new(Some(r))))
    } else {
        Default::default()
    };

    recorder
}

#[cfg(target_os = "android")]
fn check_change_scale(hardware: bool) -> ResultType<()> {
    use base::config::keys::OPTION_ENABLE_ANDROID_SOFTWARE_ENCODING_HALF_SCALE as SCALE_SOFT;

    // isStart flag is set at the end of startCapture() in Android, wait it to be set.
    let n = 60; // 3s
    for i in 0..n {
        if scrap::is_start() == Some(true) {
            log::info!("start flag is set");
            break;
        }
        log::info!("wait for start, {i}");
        std::thread::sleep(Duration::from_millis(50));
        if i == n - 1 {
            log::error!("wait for start timeout");
        }
    }
    let screen_size = scrap::screen_size();
    let scale_soft = hbb_common::config::option2bool(SCALE_SOFT, &Config::get_option(SCALE_SOFT));
    let half_scale = !hardware && scale_soft;
    log::info!("hardware: {hardware}, scale_soft: {scale_soft}, screen_size: {screen_size:?}",);
    scrap::android::call_main_service_set_by_name(
        "half_scale",
        Some(half_scale.to_string().as_str()),
        None,
    )
    .ok();
    let old_scale = screen_size.2;
    let new_scale = scrap::screen_size().2;
    log::info!("old_scale: {old_scale}, new_scale: {new_scale}");
    if old_scale != new_scale {
        log::info!("switch due to scale changed, {old_scale} -> {new_scale}");
        // switch is not a must, but it is better to do so.
        bail!("SWITCH");
    }
    Ok(())
}

fn check_privacy_mode_changed(
    sp: &GenericService,
    display_idx: usize,
    ci: &CapturerInfo,
) -> ResultType<()> {
    let privacy_mode_id_2 = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    if ci.privacy_mode_id != privacy_mode_id_2 {
        if privacy_mode_id_2 != INVALID_PRIVACY_MODE_CONN_ID {
            let msg_out = crate::common::make_privacy_mode_msg(
                back_notification::PrivacyModeState::PrvOnByOther,
                "".to_owned(),
            );
            sp.send_to_others(msg_out, privacy_mode_id_2);
        }
        log::info!("switch due to privacy mode changed");
        try_broadcast_display_changed(&sp, display_idx, ci, true).ok();
        bail!("SWITCH");
    }
    Ok(())
}

// Privacy mode 2 can switch to the virtual display between two runs of this service: one run
// exits before the switch, the next starts on the new display with the new privacy id, and no
// check sees a change. Announce the display whenever capture starts in privacy mode 2.
#[cfg(windows)]
fn announce_privacy_mode_display(
    sp: &GenericService,
    display_idx: usize,
    ci: &CapturerInfo,
) -> ResultType<()> {
    if ci.privacy_mode_id == INVALID_PRIVACY_MODE_CONN_ID
        || !is_current_privacy_mode_impl(crate::privacy_mode::PRIVACY_MODE_IMPL_WIN_VIRTUAL_DISPLAY)
    {
        return Ok(());
    }
    crate::display_service::check_displays_changed().ok();
    let display = display_service::get_display_info(ci.current);
    let Some(msg_out) = make_display_changed_msg(display_idx, display, VideoSource::Monitor) else {
        return Ok(());
    };
    let msg_out = Arc::new(msg_out);
    sp.send_shared(msg_out.clone());
    sp.snapshot(move |sps| {
        sps.send_shared(msg_out.clone());
        Ok(())
    })
}

#[inline]
fn refresh_allowed(unfed: bool, warmed_up: bool, latency_free: bool) -> bool {
    // Only VideoToolbox has been seen to need this; other platforms keep refreshing as before.
    !cfg!(target_os = "macos") || unfed || warmed_up || latency_free
}

#[inline]
fn handle_one_frame(
    display: usize,
    sp: &GenericService,
    frame: EncodeInput,
    ms: i64,
    encoder: &mut Encoder,
    recorder: Arc<Mutex<Option<Recorder>>>,
    encode_fail_counter: &mut usize,
    first_frame: &mut bool,
    encoder_warmed_up: &mut bool,
    width: usize,
    height: usize,
) -> ResultType<static_refresh::FrameEncodeResult> {
    handle_one_frame_without(
        display,
        sp,
        frame,
        ms,
        encoder,
        recorder,
        encode_fail_counter,
        first_frame,
        encoder_warmed_up,
        width,
        height,
        &HashSet::new(),
    )
}

fn video_frame_is_keyframe(vf: &VideoFrame) -> bool {
    match &vf.union {
        Some(video_frame::Union::Vp8s(frames))
        | Some(video_frame::Union::Vp9s(frames))
        | Some(video_frame::Union::H264s(frames))
        | Some(video_frame::Union::H265s(frames))
        | Some(video_frame::Union::Av1s(frames)) => frames.frames.iter().any(|frame| frame.key),
        Some(video_frame::Union::Rgb(_)) | Some(video_frame::Union::Yuv(_)) => true,
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_one_frame_without(
    display: usize,
    sp: &GenericService,
    frame: EncodeInput,
    ms: i64,
    encoder: &mut Encoder,
    recorder: Arc<Mutex<Option<Recorder>>>,
    encode_fail_counter: &mut usize,
    first_frame: &mut bool,
    encoder_warmed_up: &mut bool,
    width: usize,
    height: usize,
    excluded: &HashSet<i32>,
) -> ResultType<static_refresh::FrameEncodeResult> {
    let mut send_conn_ids: HashSet<i32> = Default::default();
    let mut vpx_no_output = false;
    let mut encoded_bytes = 0u64;
    let mut is_keyframe = false;
    let first = *first_frame;
    *first_frame = false;
    let encode_started = Instant::now();
    let encoded = encoder.encode_to_message(frame, ms);
    let encode_duration = encode_started.elapsed();
    match encoded {
        Ok(mut vf) => {
            *encode_fail_counter = 0;
            *encoder_warmed_up = true;
            is_keyframe = video_frame_is_keyframe(&vf);
            vf.display = display as _;
            vf.encoded_width = width as _;
            vf.encoded_height = height as _;
            let mut msg = Message::new();
            msg.set_video_frame(vf);
            encoded_bytes = msg.compute_size() as u64;
            recorder
                .lock()
                .unwrap()
                .as_mut()
                .map(|r| r.write_message(&msg, width, height));
            send_conn_ids = if excluded.is_empty() {
                sp.send_video_frame(msg)
            } else {
                sp.send_video_frame_without(msg, excluded)
            };
        }
        Err(e) => {
            vpx_no_output = e.is::<scrap::VpxNoOutput>();
            *encode_fail_counter += 1;
            if !cfg!(target_os = "android") {
                log::error!("encode fail: {e:?}, times: {}", *encode_fail_counter);
            }
            let max_fail_times = if cfg!(target_os = "android") && encoder.is_hardware() {
                9
            } else {
                3
            };
            let repeat = !encoder.latency_free();
            if (first && !repeat) || *encode_fail_counter >= max_fail_times {
                *encode_fail_counter = 0;
                if encoder.is_hardware() {
                    encoder.disable();
                    log::error!("switch due to encoding fails, first frame: {first}, error: {e:?}");
                    bail!("SWITCH");
                }
            }
            match e.to_string().as_str() {
                scrap::codec::ENCODE_NEED_SWITCH => {
                    encoder.disable();
                    log::error!("switch due to encoder need switch");
                    bail!("SWITCH");
                }
                _ => {}
            }
        }
    }
    Ok(static_refresh::FrameEncodeResult {
        send_conn_ids,
        vpx_no_output,
        encoded_bytes,
        is_keyframe,
        encode_duration,
    })
}

#[cfg(windows)]
fn start_uac_elevation_check() {
    static START: Once = Once::new();
    START.call_once(|| {
        if !crate::platform::is_installed() && !crate::platform::is_root() {
            std::thread::spawn(|| loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if let Ok(uac) = is_process_consent_running() {
                    *IS_UAC_RUNNING.lock().unwrap() = uac;
                }
                if !crate::platform::is_elevated(None).unwrap_or(false) {
                    if let Ok(elevated) = crate::platform::is_foreground_window_elevated() {
                        *IS_FOREGROUND_WINDOW_ELEVATED.lock().unwrap() = elevated;
                    }
                }
            });
        }
    });
}

#[inline]
pub fn refresh() {
    #[cfg(target_os = "android")]
    Display::refresh_size();
}

pub fn apply_stream_config(
    conn_id: i32,
    source: VideoSource,
    display: usize,
    mode: i32,
    width: i32,
    height: i32,
    fps: u32,
) {
    let display_info = source_info(source, display);
    let Some(display_info) = display_info else {
        log::warn!(
            "No {:?} info for stream profile display {display}",
            source
        );
        return;
    };
    let source_width = display_info.width.max(2) as u32;
    let source_height = display_info.height.max(2) as u32;
    let request = stream_profile::StreamRequest {
        display,
        mode: stream_profile::StreamMode::from_proto(mode),
        width: width.max(0) as u32,
        height: height.max(0) as u32,
        fps,
        generation: 0,
        force_keyframe: true,
    };
    let Ok(request) = request.validate(source_width, source_height) else {
        log::warn!("Invalid stream profile for connection {conn_id} display {display}");
        return;
    };
    if request.mode == stream_profile::StreamMode::Native {
        remove_stream_profile_display(conn_id, source, display);
        return;
    }
    let (target_width, target_height) = request.target_size(source_width, source_height);
    let mut profiles = STREAM_PROFILES.lock().unwrap();
    let key = StreamProfileKey {
        conn_id,
        source,
        display,
    };
    if !profiles.contains_key(&key) && profiles.len() >= MAX_INDEPENDENT_ENCODERS {
        log::warn!(
            "refusing independent stream profile for connection {conn_id}: {MAX_INDEPENDENT_ENCODERS} encoders already active"
        );
        return;
    }
    let profile = profiles.entry(key).or_default();
    profile.target_bitrate_kbps = 0;
    let (fps_cap, quality) = {
        let qos = VIDEO_QOS.lock().unwrap();
        (qos.fps_for_user(conn_id), qos.quality_for_user(conn_id))
    };
    let custom_policy = SESSION_BUDGETS
        .lock()
        .unwrap()
        .get(&conn_id)
        .map(|budget| budget.policy.clone());
    profile.fps = match custom_policy.as_ref() {
        Some(policy) => request.fps.clamp(policy.min_fps, policy.max_fps),
        None => request.fps.min(fps_cap).max(1),
    };
    profile.requested_fps = request.fps;
    profile.quality = quality;
    profile.generation = profile.generation.saturating_add(1);
    profile.target_width = target_width as usize;
    profile.target_height = target_height as usize;
    profile.source_height = source_height as usize;
    profile.source_width = source_width as usize;
    profile.auto_tier = (request.mode == stream_profile::StreamMode::Auto).then(|| {
        stream_profile::AutoTierController::from_height(target_height)
    });
    if let Some(policy) = custom_policy {
        profile.customize(&policy);
    } else {
        reset_profile_to_legacy(profile);
        profile.auto_tier = (request.mode == stream_profile::StreamMode::Auto).then(|| {
            stream_profile::AutoTierController::from_height(target_height)
        });
        profile.abr_bitrate_kbps = profile
            .auto_tier
            .as_ref()
            .map(|controller| controller.estimated_budget_kbps());
        profile.rate_guard = stream_profile::EncoderRateGuard::new(
            profile.abr_bitrate_kbps.unwrap_or(profile.target_bitrate_kbps),
            profile.fps,
        );
    }
    profile.encoder_budget = Some(EncoderBudget::new(profile.fec_encoder_kbps()));
}

/// Propagates the active adaptive RS-FEC percentage from the transport layer so encoder
/// bitrate automatically scales down to conserve total wire bandwidth.
pub fn set_stream_fec_percentage(conn_id: i32, fec_percentage: u32) {
    let clamped = fec_percentage.min(100);
    if let Some(budget) = SESSION_BUDGETS.lock().unwrap().get_mut(&conn_id) {
        budget.set_fec_percentage(clamped);
    }
    let mut profiles = STREAM_PROFILES.lock().unwrap();
    for (key, profile) in profiles.iter_mut() {
        if key.conn_id == conn_id {
            profile.fec_percentage = clamped;
        }
    }
}

/// Returns `(measured_kbps, target_kbps, fps)` for intra-frame video pacing on `conn_id`.
pub fn stream_pacing_hint(conn_id: i32) -> (u32, u32, u32) {
    if let Some(budget) = SESSION_BUDGETS.lock().unwrap().get(&conn_id) {
        let measured = STREAM_PROFILES
            .lock()
            .unwrap()
            .iter()
            .find(|(key, _)| key.conn_id == conn_id)
            .map(|(_, profile)| profile.measured_bitrate_kbps)
            .unwrap_or(0);
        return (
            measured,
            budget.adaptive_total_kbps().max(1),
            budget.effective_fps().max(1),
        );
    }
    let profiles = STREAM_PROFILES.lock().unwrap();
    for (key, profile) in profiles.iter() {
        if key.conn_id == conn_id {
            let target = profile
                .abr_bitrate_kbps
                .unwrap_or(profile.target_bitrate_kbps)
                .max(profile.target_bitrate_kbps);
            return (profile.measured_bitrate_kbps, target, profile.fps.max(1));
        }
    }
    let qos = VIDEO_QOS.lock().unwrap();
    (0, qos.bitrate(), qos.fps().max(1))
}

fn source_info(source: VideoSource, display: usize) -> Option<DisplayInfo> {
    match source {
        VideoSource::Monitor => display_service::get_display_info(display),
        VideoSource::Camera => camera::Cameras::get_sync_cameras().get(display).cloned(),
    }
}

pub fn remove_stream_profile_display(conn_id: i32, source: VideoSource, display: usize) {
    STREAM_PROFILES
        .lock()
        .unwrap()
        .remove(&StreamProfileKey {
            conn_id,
            source,
            display,
        });
}

pub fn observe_stream_telemetry(conn_id: i32, telemetry: StreamTelemetry) {
    if telemetry.display < 0 {
        return;
    }
    let custom_adaptive = {
        let mut budgets = SESSION_BUDGETS.lock().unwrap();
        budgets.get_mut(&conn_id).map(|budget| {
            budget.observe_network(super::stream_budget::NetworkObservation {
                raw_loss_ppm: telemetry.raw_loss_ppm,
                repaired_loss_ppm: telemetry.repaired_loss_ppm,
                application_drop_ppm: telemetry.application_drop_ppm,
                rtt_ms: telemetry.rtt_ms,
                queue_frames: telemetry.queue_frames,
                datagram_drops: 0,
            });
            budget.adaptive_total_kbps()
        })
    };
    let mut profiles = STREAM_PROFILES.lock().unwrap();
    for (key, profile) in profiles.iter_mut() {
        let source_matches = telemetry.source.is_empty()
            || (key.source == VideoSource::Camera) == (telemetry.source == "camera");
        if key.conn_id != conn_id || key.display != telemetry.display as usize || !source_matches {
            continue;
        }
        if let Some(adaptive_kbps) = custom_adaptive {
            profile.abr_bitrate_kbps = Some(adaptive_kbps);
            continue;
        }
        let Some(controller) = profile.auto_tier.as_mut() else {
            continue;
        };
        let now = time::Instant::now();
        let sample = stream_profile::TelemetrySample {
            budget_kbps: profile.target_bitrate_kbps.max(1),
            sent_kbps: profile.measured_bitrate_kbps,
            raw_loss_ppm: telemetry.raw_loss_ppm,
            repaired_loss_ppm: telemetry.repaired_loss_ppm,
            application_drop_ppm: telemetry.application_drop_ppm,
            rtt_ms: telemetry.rtt_ms,
            jitter_ms: telemetry.jitter_ms,
            queue_frames: telemetry.queue_frames,
            target_fps: profile.fps.max(1),
            fresh: telemetry.rendered_fps_x100 > 0
                || telemetry.raw_loss_ppm > 0
                || telemetry.repaired_loss_ppm > 0
                || telemetry.application_drop_ppm > 0
                || telemetry.rtt_ms > 0
                || telemetry.queue_frames > 0,
        };
        let decision = controller.observe_window(now, sample, profile.source_height as u32);
        let desired_budget = controller.estimated_budget_kbps();
        if profile.rate_guard.should_apply_bitrate(desired_budget) {
            profile.abr_bitrate_kbps = Some(profile.rate_guard.applied_bitrate_kbps());
        }
        if decision != stream_profile::AutoTierDecision::Hold {
            let height = controller.current_height();
            let (width, height) = stream_profile::fit_to_height(
                profile.source_width as u32,
                profile.source_height as u32,
                height,
            );
            profile.target_width = width as usize;
            profile.target_height = height as usize;
            profile.generation = profile.generation.saturating_add(1);
        }
    }
}

pub fn set_custom_video_policy(
    conn_id: i32,
    policy: Option<super::bitrate_policy::CustomVideoPolicy>,
    restart_encoder: bool,
) {
    let mut profiles = STREAM_PROFILES.lock().unwrap();
    let mut budgets = SESSION_BUDGETS.lock().unwrap();
    match policy {
        Some(policy) => {
            if let Some(existing) = budgets.get_mut(&conn_id) {
                existing.update_policy(policy.clone());
            } else {
                budgets.insert(
                    conn_id,
                    super::stream_budget::SessionBudgetController::new(policy.clone()),
                );
            }
            for (key, profile) in profiles.iter_mut() {
                if key.conn_id == conn_id {
                    profile.customize(&policy);
                    profile.requested_fps = profile.requested_fps.clamp(policy.min_fps, policy.max_fps);
                    profile.encoder_budget = Some(EncoderBudget::new(profile.fec_encoder_kbps()));
                    if restart_encoder {
                        profile.generation = profile.generation.saturating_add(1);
                    }
                }
            }
            drop(budgets);
            drop(profiles);
            let mut qos = VIDEO_QOS.lock().unwrap();
            qos.user_custom_fps(conn_id, policy.max_fps);
            qos.set_user_explicit_policy(conn_id, true);
        }
        None => {
            // Legacy percentage/FPS change must not keep the structured budget active. Clear it
            // before VideoQoS runs, then leave the profile on the original shared quality path.
            budgets.remove(&conn_id);
            for (key, profile) in profiles.iter_mut() {
                if key.conn_id == conn_id {
                    let quality = VIDEO_QOS.lock().unwrap().quality_for_user(conn_id);
                    profile.quality = quality;
                    let (legacy, _) = super::stream_budget::legacy_budget(
                        quality,
                        profile.target_width as u32,
                        profile.target_height as u32,
                        Encoder::negotiated_codec(),
                    );
                    profile.target_bitrate_kbps = legacy;
                    profile.reference_bitrate_kbps = legacy;
                    profile.abr_bitrate_kbps = profile
                        .auto_tier
                        .as_ref()
                        .map(|controller| controller.estimated_budget_kbps());
                    if restart_encoder {
                        profile.generation = profile.generation.saturating_add(1);
                    }
                }
            }
            drop(budgets);
            drop(profiles);
            VIDEO_QOS
                .lock()
                .unwrap()
                .set_user_explicit_policy(conn_id, false);
        }
    }
}

pub fn remove_stream_profile(conn_id: i32) {
    SESSION_BUDGETS.lock().unwrap().remove(&conn_id);
    PENDING_KEYFRAMES
        .lock()
        .unwrap()
        .retain(|(id, _, _)| *id != conn_id);
    STREAM_PROFILES
        .lock()
        .unwrap()
        .retain(|key, _| key.conn_id != conn_id);
}

fn try_broadcast_display_changed(
    sp: &GenericService,
    display_idx: usize,
    cap: &CapturerInfo,
    refresh: bool,
) -> ResultType<()> {
    if refresh {
        // Get display information immediately.
        crate::display_service::check_displays_changed().ok();
    }
    if let Some(display) = check_display_changed(
        cap.ndisplay,
        cap.current,
        (cap.origin.0, cap.origin.1, cap.width, cap.height),
    ) {
        log::info!("Display {} changed", display);
        if let Some(msg_out) =
            make_display_changed_msg(display_idx, Some(display), VideoSource::Monitor)
        {
            let msg_out = Arc::new(msg_out);
            sp.send_shared(msg_out.clone());
            // switch display may occur before the first video frame, add snapshot to send to new subscribers
            sp.snapshot(move |sps| {
                sps.send_shared(msg_out.clone());
                Ok(())
            })?;
            bail!("SWITCH");
        }
    }
    Ok(())
}

pub fn make_display_changed_msg(
    display_idx: usize,
    opt_display: Option<DisplayInfo>,
    source: VideoSource,
) -> Option<Message> {
    let display = match opt_display {
        Some(d) => d,
        None => match source {
            VideoSource::Monitor => display_service::get_display_info(display_idx)?,
            VideoSource::Camera => camera::Cameras::get_sync_cameras()
                .get(display_idx)?
                .clone(),
        },
    };
    let mut misc = Misc::new();
    misc.set_switch_display(SwitchDisplay {
        display: display_idx as _,
        x: display.x,
        y: display.y,
        width: display.width,
        height: display.height,
        cursor_embedded: match source {
            VideoSource::Monitor => display_service::capture_cursor_embedded(),
            VideoSource::Camera => false,
        },
        #[cfg(not(target_os = "android"))]
        resolutions: Some(SupportedResolutions {
            resolutions: match source {
                VideoSource::Monitor => {
                    if display.name.is_empty() {
                        vec![]
                    } else {
                        crate::platform::resolutions(&display.name)
                    }
                }
                VideoSource::Camera => camera::Cameras::get_camera_resolution(display_idx)
                    .ok()
                    .into_iter()
                    .collect(),
            },
            ..SupportedResolutions::default()
        })
        .into(),
        original_resolution: display.original_resolution,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_misc(misc);
    Some(msg_out)
}

#[allow(clippy::too_many_arguments)]
fn check_qos(
    encoder: &mut Encoder,
    ratio: &mut f32,
    target_fps: &mut u32,
    spf: &mut Duration,
    client_record: bool,
    send_counter: &mut usize,
    second_instant: &mut Instant,
    name: &str,
    skip_legacy_rate: bool,
) -> ResultType<()> {
    let mut video_qos = VIDEO_QOS.lock().unwrap();
    if !skip_legacy_rate {
        *spf = video_qos.spf();
        let latest_fps = video_qos.fps();
        if *target_fps != latest_fps {
            *target_fps = latest_fps;
            encoder.set_fps(latest_fps);
        }
        if *ratio != video_qos.ratio() {
            *ratio = video_qos.ratio();
            if encoder.support_changing_quality() {
                allow_err!(encoder.set_quality(*ratio));
                video_qos.store_bitrate(encoder.bitrate());
            } else {
                // Now only vaapi doesn't support changing quality
                if !video_qos.in_vbr_state() && !video_qos.latest_quality().is_custom() {
                    log::info!("switch to change quality");
                    bail!("SWITCH");
                }
            }
        }
    }
    if client_record != video_qos.record() {
        log::info!("switch due to record changed");
        bail!("SWITCH");
    }
    if second_instant.elapsed() > Duration::from_secs(1) {
        *second_instant = Instant::now();
        video_qos.update_display_data(&name, *send_counter);
        *send_counter = 0;
    }
    drop(video_qos);
    Ok(())
}

pub fn set_take_screenshot(source: VideoSource, display_idx: usize, sid: String, tx: Sender) {
    SCREENSHOTS.lock().unwrap().insert(
        (source, display_idx),
        Screenshot {
            sid,
            tx,
            restore_vram: false,
        },
    );
}

// We need to this function, because the `stride` may be larger than `width * 4`.
fn get_rgba_from_pixelbuf<'a>(pixbuf: &scrap::PixelBuffer<'a>) -> ResultType<Vec<u8>> {
    let w = pixbuf.width();
    let h = pixbuf.height();
    let stride = pixbuf.stride();
    let Some(s) = stride.get(0) else {
        bail!("Invalid pixel buf stride.")
    };

    if *s == w * 4 {
        let mut rgba = vec![];
        scrap::convert(pixbuf, scrap::Pixfmt::RGBA, &mut rgba)?;
        Ok(rgba)
    } else {
        let bgra = pixbuf.data();
        let mut bit_flipped = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let i = s * y + 4 * x;
                bit_flipped.extend_from_slice(&[bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]]);
            }
        }
        Ok(bit_flipped)
    }
}

fn handle_screenshot(screenshot: Screenshot, msg: String, w: usize, h: usize, data: Vec<u8>) {
    let mut response = ScreenshotResponse::new();
    response.sid = screenshot.sid;
    if msg.is_empty() {
        if data.is_empty() {
            response.msg = "Failed to take screenshot, please try again later.".to_owned();
        } else {
            fn encode_png(width: usize, height: usize, rgba: Vec<u8>) -> ResultType<Vec<u8>> {
                let mut png = Vec::new();
                let mut encoder =
                    repng::Options::smallest(width as _, height as _).build(&mut png)?;
                encoder.write(&rgba)?;
                encoder.finish()?;
                Ok(png)
            }
            match encode_png(w as _, h as _, data) {
                Ok(png) => {
                    response.data = png.into();
                }
                Err(e) => {
                    response.msg = format!("Error encoding png: {}", e);
                }
            }
        }
    } else {
        response.msg = msg;
    }
    let mut msg_out = Message::new();
    msg_out.set_screenshot_response(response);
    if let Err(e) = screenshot
        .tx
        .send((hbb_common::tokio::time::Instant::now(), Arc::new(msg_out)))
    {
        log::error!("Failed to send screenshot, {}", e);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        needs_amf_bitrate_recreate, needs_fps_recreate, refresh_allowed, scaled_buffer_len,
    };

    #[test]
    fn hardware_reconfig_recreate_rules_cover_amf_and_nvenc_gaps() {
        assert!(needs_amf_bitrate_recreate(true, 1555, 8000));
        assert!(needs_amf_bitrate_recreate(true, 8000, 10000));
        assert!(!needs_amf_bitrate_recreate(true, 8000, 8500));
        assert!(!needs_amf_bitrate_recreate(true, 8000, 8000));
        assert!(!needs_amf_bitrate_recreate(false, 1555, 8000));

        assert!(!needs_fps_recreate(true, false, 60, 56));
        assert!(!needs_fps_recreate(true, false, 60, 50));
        assert!(needs_fps_recreate(true, false, 60, 120));
        assert!(needs_fps_recreate(true, false, 60, 30));
        assert!(needs_fps_recreate(false, true, 15, 50));
        assert!(needs_fps_recreate(false, true, 60, 5));
        assert!(!needs_fps_recreate(false, true, 60, 52));
        assert!(!needs_fps_recreate(false, true, 60, 45));
        assert!(!needs_fps_recreate(false, true, 60, 40));
        assert!(!needs_fps_recreate(false, true, 40, 60));
        assert!(!needs_fps_recreate(false, false, 15, 200));
    }

    #[test]
    fn refresh_waits_for_hw_encoder_warmup() {
        // Deferred on macOS only; everywhere else a refresh is always allowed.
        assert_eq!(
            refresh_allowed(false, false, false),
            !cfg!(target_os = "macos")
        );
        assert!(refresh_allowed(false, true, false));
        assert!(refresh_allowed(false, false, true));
        // Nothing fed yet: no warm-up to lose, and a refresh can restart a stalled capturer.
        assert!(refresh_allowed(true, false, false));
    }

    #[test]
    fn scaled_buffer_len_accounts_for_all_yuv_planes() {
        let i420 = scrap::EncodeYuvFormat {
            pixfmt: scrap::Pixfmt::I420,
            w: 16,
            h: 16,
            stride: vec![16, 8, 8],
            u: 256,
            v: 320,
        };
        assert_eq!(scaled_buffer_len(&i420), 384);

        let i444 = scrap::EncodeYuvFormat {
            pixfmt: scrap::Pixfmt::I444,
            w: 16,
            h: 16,
            stride: vec![16, 16, 16],
            u: 256,
            v: 512,
        };
        assert_eq!(scaled_buffer_len(&i444), 768);

        let nv12 = scrap::EncodeYuvFormat {
            pixfmt: scrap::Pixfmt::NV12,
            w: 16,
            h: 16,
            stride: vec![16, 16],
            u: 256,
            v: 0,
        };
        assert_eq!(scaled_buffer_len(&nv12), 384);
    }

    #[test]
    fn screen_capture_policy_respects_priority_owner_freeze_and_host_gate() {
        use super::{ScreenCaptureMode, ScreenCapturePolicyState};
        let mut s = ScreenCapturePolicyState::default();

        // 1. First controller (e.g. legacy or new) becomes owner.
        s.register_conn(1);
        assert!(s.can_change(1));
        assert_eq!(s.effective_mode_with(true, false), ScreenCaptureMode::Auto);
        assert_eq!(s.effective_mode_with(true, true), ScreenCaptureMode::Dxgi);

        // 2. Host disabled DirectX: controller cannot force DXGI.
        assert!(!s.apply_request(1, "dxgi", false, false));
        assert_eq!(s.effective_mode_with(false, false), ScreenCaptureMode::Gdi);

        // 3. Host enabled Always-DXGI, owner can explicitly downgrade to GDI.
        assert!(s.apply_request(1, "gdi", true, true));
        assert_eq!(s.effective_mode_with(true, true), ScreenCaptureMode::Gdi);

        // 4. Owner switches to DXGI; latecomer #2 cannot change capture policy.
        assert!(s.apply_request(1, "dxgi", true, false));
        assert_eq!(s.effective_mode_with(true, false), ScreenCaptureMode::Dxgi);
        s.register_conn(2);
        assert!(!s.can_change(2));
        assert!(!s.apply_request(2, "gdi", true, false));
        assert_eq!(s.effective_mode_with(true, false), ScreenCaptureMode::Dxgi);

        // 5. Owner #1 disconnects while #2 is still active -> policy freezes until all disconnect.
        s.unregister_conn(1, true, false);
        assert!(!s.can_change(2));
        assert!(!s.apply_request(2, "gdi", true, false));
        assert_eq!(s.effective_mode_with(true, false), ScreenCaptureMode::Dxgi);

        // 6. All controllers disconnect -> state resets cleanly for next session #3.
        s.unregister_conn(2, true, false);
        s.register_conn(3);
        assert!(s.can_change(3));
        assert_eq!(s.effective_mode_with(true, false), ScreenCaptureMode::Auto);

        // 7. Reserved "wgc" falls back cleanly to Auto without panicking.
        assert!(!s.apply_request(3, "wgc", true, false));
        assert_eq!(s.effective_mode_with(true, false), ScreenCaptureMode::Auto);
    }
}
