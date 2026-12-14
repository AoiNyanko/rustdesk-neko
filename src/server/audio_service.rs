// both soundio and cpal use wasapi on windows and coreaudio on mac, they do not support loopback.
// libpulseaudio support loopback because pulseaudio is a standalone audio service with some
// configuration, but need to install the library and start the service on OS, not a good choice.
// windows: https://docs.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording
// mac: https://github.com/mattingalls/Soundflower
// https://docs.microsoft.com/en-us/windows/win32/api/audioclient/nn-audioclient-iaudioclient
// https://github.com/ExistentialAudio/BlackHole

// if pactl not work, please run
// sudo apt-get --purge --reinstall install pulseaudio
// https://askubuntu.com/questions/403416/how-to-listen-live-sounds-from-input-from-external-sound-card
// https://wiki.debian.org/audio-loopback
// https://github.com/krruzic/pulsectl

use super::*;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use hbb_common::anyhow::anyhow;
use magnum_opus::{Application, Bitrate, Channels::*, Encoder};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

pub const NAME: &'static str = "audio";
pub const AUDIO_DATA_SIZE_U8: usize = 960 * 4; // 10ms in 48000 stereo
static RESTARTING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AudioQualityTier {
    Legacy = 0,
    OpusLow = 1,
    OpusMedium = 2,
    OpusHigh = 3,
    OpusMax = 4,
}

impl Default for AudioQualityTier {
    fn default() -> Self {
        Self::OpusMedium
    }
}

impl AudioQualityTier {
    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "legacy" | "traditional" | "rustdesk-legacy" => Some(Self::Legacy),
            "opus-low" | "low" => Some(Self::OpusLow),
            "opus-medium" | "medium" | "balanced" | "default" => Some(Self::OpusMedium),
            "opus-high" | "high" => Some(Self::OpusHigh),
            "opus-max" | "max" | "ultra" => Some(Self::OpusMax),
            _ => None,
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::OpusLow => "opus-low",
            Self::OpusMedium => "opus-medium",
            Self::OpusHigh => "opus-high",
            Self::OpusMax => "opus-max",
        }
    }

    pub fn packets_per_second(self) -> usize {
        match self {
            Self::Legacy => 100, // 10 ms
            _ => 50,             // 20 ms
        }
    }

    pub fn frame_ms(self) -> u32 {
        match self {
            Self::Legacy => 10,
            _ => 20,
        }
    }

    pub fn bitrate_kbps(self) -> u32 {
        match self {
            Self::Legacy => 64,
            Self::OpusLow => 96,
            Self::OpusMedium => 192,
            Self::OpusHigh => 384,
            Self::OpusMax => 510,
        }
    }

    pub fn fec_enabled(self) -> bool {
        !matches!(self, Self::Legacy)
    }

    pub fn resampler_quality(self) -> crate::audio_resampler::AudioResamplerQuality {
        match self {
            Self::Legacy => crate::audio_resampler::AudioResamplerQuality::Linear,
            _ => crate::audio_resampler::AudioResamplerQuality::Sinc,
        }
    }

    pub fn encode_sample_rate(self, input_rate: u32) -> u32 {
        if matches!(self, Self::Legacy) {
            if input_rate < 12000 {
                8000
            } else if input_rate < 16000 {
                12000
            } else if input_rate < 24000 {
                16000
            } else if input_rate < 48000 {
                24000
            } else {
                48000
            }
        } else {
            // Never downsample 44.1 kHz (or any >24 kHz audio) down to 24 kHz:
            // Opus Fullband native 48 kHz preserves full 20 Hz - 20 kHz spectrum.
            if input_rate <= 8000 {
                8000
            } else if input_rate <= 12000 {
                12000
            } else if input_rate <= 16000 {
                16000
            } else if input_rate <= 24000 {
                24000
            } else {
                48000
            }
        }
    }

    pub fn application(self) -> Application {
        match self {
            Self::Legacy | Self::OpusLow => Application::LowDelay,
            Self::OpusMedium | Self::OpusHigh | Self::OpusMax => Application::Audio,
        }
    }

    pub fn codec_label(self) -> &'static str {
        match self {
            Self::Legacy => "Opus LowDelay",
            Self::OpusLow => "Opus LowDelay + FEC",
            Self::OpusMedium => "Opus Audio + FEC",
            Self::OpusHigh | Self::OpusMax => "Opus Audio (C10) + FEC",
        }
    }

    pub fn build_encoder(self, sample_rate: u32, channels: magnum_opus::Channels) -> ResultType<Encoder> {
        let mut encoder = Encoder::new(sample_rate, channels, self.application())?;
        match self {
            Self::Legacy => {}
            Self::OpusLow => {
                let _ = encoder.set_bitrate(Bitrate::Bits(96_000));
                let _ = encoder.set_vbr(true);
                let _ = encoder.set_inband_fec(true);
                let _ = encoder.set_packet_loss_perc(10);
                let _ = encoder.set_dtx(false);
            }
            Self::OpusMedium => {
                let _ = encoder.set_bitrate(Bitrate::Bits(192_000));
                let _ = encoder.set_vbr(true);
                let _ = encoder.set_inband_fec(true);
                let _ = encoder.set_packet_loss_perc(8);
                let _ = encoder.set_dtx(false);
            }
            Self::OpusHigh => {
                let _ = encoder.set_bitrate(Bitrate::Bits(384_000));
                let _ = encoder.set_vbr(true);
                let _ = encoder.set_inband_fec(true);
                let _ = encoder.set_packet_loss_perc(5);
                let _ = encoder.set_dtx(false);
            }
            Self::OpusMax => {
                let _ = encoder.set_bitrate(Bitrate::Max);
                let _ = encoder.set_vbr(true);
                let _ = encoder.set_inband_fec(true);
                let _ = encoder.set_packet_loss_perc(5);
                let _ = encoder.set_dtx(false);
            }
        }
        Ok(encoder)
    }
}

#[derive(Debug, Clone, Default)]
struct AudioRuntimeSnapshot {
    input_sample_rate: u32,
    encode_sample_rate: u32,
    channels: u16,
    resampler: &'static str,
    active_tier: AudioQualityTier,
    running: bool,
}

lazy_static::lazy_static! {
    static ref VOICE_CALL_INPUT_DEVICE: Arc::<Mutex::<Option<String>>> = Default::default();
    static ref CONTROLLER_AUDIO_TIERS: Mutex<HashMap<i32, AudioQualityTier>> = Default::default();
    static ref AUDIO_RUNTIME_SNAPSHOT: Mutex<AudioRuntimeSnapshot> = Default::default();
}

pub fn host_audio_quality_tier() -> AudioQualityTier {
    let raw = Config::get_option("audio-quality");
    AudioQualityTier::from_key(&raw).unwrap_or_default()
}

pub fn effective_audio_quality_tier() -> AudioQualityTier {
    let host_tier = host_audio_quality_tier();
    let max_peer = CONTROLLER_AUDIO_TIERS
        .lock()
        .unwrap()
        .values()
        .copied()
        .max();
    match max_peer {
        Some(peer_tier) => host_tier.max(peer_tier),
        None => host_tier,
    }
}

pub fn set_controller_audio_quality(conn_id: i32, raw_request: &str) -> String {
    let before = effective_audio_quality_tier();
    let requested = AudioQualityTier::from_key(raw_request);
    {
        let mut map = CONTROLLER_AUDIO_TIERS.lock().unwrap();
        if let Some(tier) = requested {
            map.insert(conn_id, tier);
        } else {
            map.remove(&conn_id);
        }
    }
    let after = effective_audio_quality_tier();
    if after != before {
        log::info!(
            "Audio quality effective tier changed: {:?} -> {:?} (conn_id={}, request={:?})",
            before,
            after,
            conn_id,
            raw_request
        );
        restart();
    }
    audio_quality_status_json_for_conn(Some(conn_id))
}

pub fn remove_controller_audio_quality(conn_id: i32) {
    let before = effective_audio_quality_tier();
    let removed = CONTROLLER_AUDIO_TIERS.lock().unwrap().remove(&conn_id).is_some();
    if removed {
        let after = effective_audio_quality_tier();
        if after != before {
            log::info!(
                "Audio quality effective tier changed after disconnect: {:?} -> {:?} (conn_id={})",
                before,
                after,
                conn_id
            );
            restart();
        }
    }
}

pub fn audio_quality_status_json_for_conn(conn_id: Option<i32>) -> String {
    let host_tier = host_audio_quality_tier();
    let requested_tier = conn_id.and_then(|id| CONTROLLER_AUDIO_TIERS.lock().unwrap().get(&id).copied());
    let effective_tier = effective_audio_quality_tier();
    let snap = AUDIO_RUNTIME_SNAPSHOT.lock().unwrap().clone();
    let upgraded_by_host = requested_tier
        .map(|req| host_tier > req && effective_tier >= host_tier)
        .unwrap_or(false);
    let upgraded_by_controller = requested_tier
        .map(|req| req > host_tier && effective_tier == req)
        .unwrap_or(false);
    let upgraded_by_other_peer = requested_tier
        .map(|req| effective_tier > host_tier && effective_tier > req)
        .unwrap_or(effective_tier > host_tier);
    let resampler = if snap.running {
        snap.resampler
    } else if matches!(effective_tier, AudioQualityTier::Legacy) {
        "linear"
    } else {
        "sinc"
    };
    serde_json::json!({
        "host_tier": host_tier.as_key(),
        "requested_tier": requested_tier.map(|t| t.as_key()).unwrap_or("follow"),
        "effective_tier": effective_tier.as_key(),
        "upgraded_by_host": upgraded_by_host,
        "upgraded_by_controller": upgraded_by_controller,
        "upgraded_by_other_peer": upgraded_by_other_peer,
        "input_sample_rate": snap.input_sample_rate,
        "encode_sample_rate": if snap.encode_sample_rate > 0 { snap.encode_sample_rate } else { 48000 },
        "channels": if snap.channels > 0 { snap.channels } else { 2 },
        "resampler": resampler,
        "codec": effective_tier.codec_label(),
        "bitrate_kbps": effective_tier.bitrate_kbps(),
        "frame_ms": effective_tier.frame_ms(),
        "fec": effective_tier.fec_enabled(),
        "running": snap.running,
    })
    .to_string()
}

pub fn host_audio_quality_status_json() -> String {
    audio_quality_status_json_for_conn(None)
}

fn update_runtime_snapshot(
    input_sample_rate: u32,
    encode_sample_rate: u32,
    channels: u16,
    tier: AudioQualityTier,
    running: bool,
) {
    let resampler = if !running {
        if matches!(tier, AudioQualityTier::Legacy) {
            "linear"
        } else {
            "sinc"
        }
    } else if input_sample_rate == encode_sample_rate {
        "direct"
    } else if matches!(tier, AudioQualityTier::Legacy) {
        "linear"
    } else {
        "sinc"
    };
    *AUDIO_RUNTIME_SNAPSHOT.lock().unwrap() = AudioRuntimeSnapshot {
        input_sample_rate,
        encode_sample_rate,
        channels,
        resampler,
        active_tier: tier,
        running,
    };
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn new() -> GenericService {
    let svc = EmptyExtraFieldService::new(NAME.to_owned(), true);
    GenericService::repeat::<cpal_impl::State, _, _>(&svc.clone(), 33, cpal_impl::run);
    svc.sp
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn new() -> GenericService {
    let svc = EmptyExtraFieldService::new(NAME.to_owned(), true);
    GenericService::run(&svc.clone(), pa_impl::run);
    svc.sp
}

#[inline]
pub fn get_voice_call_input_device() -> Option<String> {
    VOICE_CALL_INPUT_DEVICE.lock().unwrap().clone()
}

#[inline]
pub fn set_voice_call_input_device(device: Option<String>, set_if_present: bool) {
    if !set_if_present && VOICE_CALL_INPUT_DEVICE.lock().unwrap().is_some() {
        return;
    }

    if *VOICE_CALL_INPUT_DEVICE.lock().unwrap() == device {
        return;
    }
    *VOICE_CALL_INPUT_DEVICE.lock().unwrap() = device;
    restart();
}

#[inline]
fn get_audio_input() -> String {
    VOICE_CALL_INPUT_DEVICE
        .lock()
        .unwrap()
        .clone()
        .unwrap_or(Config::get_option("audio-input"))
}

pub fn restart() {
    log::info!("restart the audio service, freezing now...");
    if RESTARTING.load(Ordering::SeqCst) {
        return;
    }
    RESTARTING.store(true, Ordering::SeqCst);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod pa_impl {
    use super::*;

    /// Reading the sample bytes back as `f32` needs a 4-byte aligned pointer.
    /// Returns an aligned copy only when `data` is not already aligned; `None`
    /// means the caller can reinterpret `data` where it is, with no copy.
    fn align_to_32_if_needed(data: &[u8]) -> Option<hbb_common::mem::AlignedU8Vec> {
        if (data.as_ptr() as usize & 3) == 0 {
            return None;
        }
        let mut buf = hbb_common::mem::aligned_u8_vec(data.len(), 4);
        buf.extend_from_slice(data);
        Some(buf)
    }

    #[tokio::main(flavor = "current_thread")]
    pub async fn run(sp: EmptyExtraFieldService) -> ResultType<()> {
        hbb_common::sleep(0.1).await; // one moment to wait for _pa ipc
        RESTARTING.store(false, Ordering::SeqCst);
        // The `_pa` ipc is served by the cm, which is not started at a login
        // screen, so connecting there fails and logs an error every second.
        // Wait here instead; audio starts once a user logs in. Poll slowly,
        // `is_prelogin` spawns a process on every call.
        #[cfg(target_os = "linux")]
        while crate::platform::is_prelogin() {
            if !sp.ok() {
                return Ok(());
            }
            hbb_common::sleep(3.).await;
        }
        #[cfg(target_os = "linux")]
        let mut stream = crate::ipc::connect(1000, "_pa").await?;
        let mut encoder = AudioEncoder::new(Encoder::new(
            crate::platform::PA_SAMPLE_RATE,
            Stereo,
            LowDelay,
        )?);
        #[cfg(target_os = "linux")]
        allow_err!(
            stream
                .send(&crate::ipc::Data::Config((
                    "audio-input".to_owned(),
                    Some(super::get_audio_input())
                )))
                .await
        );
        #[cfg(target_os = "linux")]
        let zero_audio_frame: Vec<f32> = vec![0.; AUDIO_DATA_SIZE_U8 / 4];
        #[cfg(target_os = "android")]
        let mut android_data = vec![];
        while sp.ok() && !RESTARTING.load(Ordering::SeqCst) {
            sp.snapshot(|sps| {
                sps.send(create_format_msg(crate::platform::PA_SAMPLE_RATE, 2));
                Ok(())
            })?;

            #[cfg(target_os = "linux")]
            {
                // The `_pa` peer closing surfaces as `Err` here. Dropping it left the loop polling
                // a dead socket -- one 0-byte read per poll, ready at once and never `Pending` --
                // which burned a full core for the rest of the process lifetime.
                let data = stream.next_raw().await?;
                if data.len() == 0 {
                    send_f32(&zero_audio_frame, &mut encoder, &sp);
                    continue;
                }

                if data.len() != AUDIO_DATA_SIZE_U8 {
                    continue;
                }

                let data: Vec<u8> = data.into();
                let aligned = align_to_32_if_needed(&data);
                let bytes = aligned.as_deref().unwrap_or(&data[..]);
                // SAFETY: `bytes` is 4-byte aligned (either checked above or freshly
                // allocated with align 4), and only whole f32s are read from it.
                let data = unsafe {
                    std::slice::from_raw_parts::<f32>(bytes.as_ptr() as _, bytes.len() / 4)
                };
                send_f32(data, &mut encoder, &sp);
            }

            #[cfg(target_os = "android")]
            if scrap::android::ffi::get_audio_raw(&mut android_data, &mut vec![]).is_some() {
                // Keep `android_data` as the reusable receive buffer: overwriting it with
                // an exact-capacity aligned buffer only made the next `get_audio_raw`
                // reallocate it, which dropped the alignment again.
                let aligned = align_to_32_if_needed(&android_data);
                let bytes = aligned.as_deref().unwrap_or(&android_data[..]);
                // SAFETY: `bytes` is 4-byte aligned (either checked above or freshly
                // allocated with align 4), and only whole f32s are read from it.
                let data = unsafe {
                    std::slice::from_raw_parts::<f32>(bytes.as_ptr() as _, bytes.len() / 4)
                };
                send_f32(data, &mut encoder, &sp);
            } else {
                hbb_common::sleep(0.1).await;
            }
        }
        Ok(())
    }
}

#[inline]
#[cfg(feature = "screencapturekit")]
pub fn is_screen_capture_kit_available() -> bool {
    cpal::available_hosts()
        .iter()
        .any(|host| *host == cpal::HostId::ScreenCaptureKit)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod audio_capture;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod audio_capture_error;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod audio_capture_queue;

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod cpal_impl {
    use self::service::{Reset, ServiceSwap};
    use super::audio_capture_error::CaptureErrorHandler;
    use super::*;
    use cpal::{
        traits::{DeviceTrait, HostTrait, StreamTrait},
        Device, Host, InputCallbackInfo, SupportedStreamConfig,
    };

    lazy_static::lazy_static! {
        static ref HOST: Host = cpal::default_host();
    }

    #[cfg(feature = "screencapturekit")]
    lazy_static::lazy_static! {
        static ref HOST_SCREEN_CAPTURE_KIT: Result<Host, cpal::HostUnavailable> = cpal::host_from_id(cpal::HostId::ScreenCaptureKit);
    }

    #[derive(Default)]
    pub struct State {
        stream: Option<ActiveCaptureStream>,
    }

    #[allow(dead_code)]
    enum ActiveStreamHandle {
        Cpal(Box<dyn StreamTrait>),
        #[cfg(windows)]
        WasapiLoopback(crate::platform::windows::wasapi_audio::WasapiLoopbackStream),
    }

    struct ActiveCaptureStream {
        stream: Option<ActiveStreamHandle>,
        format: Arc<Message>,
        _encoder_worker: audio_capture_queue::CaptureEncoderWorker,
        errors: CaptureErrorHandler,
    }

    impl Drop for ActiveCaptureStream {
        fn drop(&mut self) {
            self.stream.take();
        }
    }

    impl super::service::Reset for State {
        fn reset(&mut self) {
            self.stream.take();
            let tier = super::effective_audio_quality_tier();
            super::update_runtime_snapshot(0, 48000, 2, tier, false);
        }
    }

    fn run_restart(sp: EmptyExtraFieldService, state: &mut State) -> ResultType<()> {
        state.reset();
        sp.snapshot(|_sps: ServiceSwap<_>| Ok(()))?;
        match &state.stream {
            None => {
                state.stream = Some(play(&sp)?);
            }
            _ => {}
        }
        if let Some(stream) = &state.stream {
            sp.send_shared(stream.format.clone());
            #[cfg(target_os = "macos")]
            log::info!("Audio capture stream recreated; replacement format sent");
        }
        RESTARTING.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn run_serv_snapshot(sp: EmptyExtraFieldService, state: &mut State) -> ResultType<()> {
        sp.snapshot(|sps| {
            match &state.stream {
                None => {
                    state.stream = Some(play(&sp)?);
                }
                _ => {}
            }
            if let Some(stream) = &state.stream {
                sps.send_shared(stream.format.clone());
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn run(sp: EmptyExtraFieldService, state: &mut State) -> ResultType<()> {
        if let Some(stream) = &state.stream {
            if stream.errors.needs_restart() {
                // Recreate on the service thread, outside the capture callbacks.
                log::warn!("Recreating audio capture stream after an error");
                super::restart();
            }
        }
        if !RESTARTING.load(Ordering::SeqCst) {
            run_serv_snapshot(sp, state)
        } else {
            run_restart(sp, state)
        }
    }

    #[derive(Clone, Copy)]
    struct CaptureFrameProcessorConfig {
        input_rate: u32,
        output_rate: u32,
        device_channel: u16,
        encode_channel: u16,
        packets_per_second: usize,
        resampler_quality: crate::audio_resampler::AudioResamplerQuality,
    }

    struct CaptureFrameProcessor {
        config: CaptureFrameProcessorConfig,
        resampler: Option<crate::audio_resampler::FixedFrameAudioResampler>,
        sender: audio_capture_queue::CapturePcmSender,
        rechannel_buffer: Vec<f32>,
    }

    struct CaptureStreamOutput {
        sender: audio_capture_queue::CapturePcmSender,
        sample_rate: u32,
        encode_channel: magnum_opus::Channels,
        tier: AudioQualityTier,
    }

    impl CaptureFrameProcessor {
        fn new(
            config: CaptureFrameProcessorConfig,
            sender: audio_capture_queue::CapturePcmSender,
        ) -> ResultType<Self> {
            let resampler = if config.input_rate == config.output_rate {
                None
            } else {
                let output_frames = config.output_rate as usize / config.packets_per_second;
                Some(crate::audio_resampler::FixedFrameAudioResampler::new_with_quality(
                    crate::audio_resampler::AudioResamplerConfig {
                        input_rate: config.input_rate,
                        output_rate: config.output_rate,
                        channels: config.device_channel,
                    },
                    output_frames,
                    config.resampler_quality,
                )?)
            };
            Ok(Self {
                config,
                resampler,
                sender,
                rechannel_buffer: Vec::with_capacity(
                    capture_packet_layout(
                        config.output_rate,
                        config.encode_channel,
                        config.packets_per_second,
                    )?
                    .1,
                ),
            })
        }

        fn process(&mut self, data: &[f32]) -> ResultType<()> {
            let config = self.config;
            let sender = &mut self.sender;
            let rechannel_buffer = &mut self.rechannel_buffer;
            let mut send_packet = |packet: &[f32]| {
                let packet =
                    audio_capture::rechannel(packet, config.device_channel, rechannel_buffer);
                sender.submit(packet);
            };
            if let Some(resampler) = self.resampler.as_mut() {
                resampler.process_with(data, send_packet).with_context(|| {
                    format!(
                        "Failed to resample captured audio from {} Hz to {} Hz",
                        config.input_rate, config.output_rate
                    )
                })?;
            } else {
                send_packet(data);
            }
            Ok(())
        }
    }

    fn capture_packet_layout(
        sample_rate: u32,
        channels: u16,
        packets_per_second: usize,
    ) -> ResultType<(usize, usize)> {
        if sample_rate < packets_per_second as u32 || channels == 0 || packets_per_second == 0 {
            bail!("Invalid audio capture layout: sample_rate={sample_rate}, channels={channels}, pps={packets_per_second}");
        }
        let frames = sample_rate as usize / packets_per_second;
        let samples = frames.checked_mul(channels as usize).with_context(|| {
            format!(
                "Audio capture frame size overflow: sample_rate={sample_rate}, channels={channels}"
            )
        })?;
        Ok((frames, samples))
    }

    #[cfg(feature = "screencapturekit")]
    fn get_device() -> ResultType<(Device, SupportedStreamConfig)> {
        let audio_input = super::get_audio_input();
        if !audio_input.is_empty() {
            return get_audio_input(&audio_input);
        }
        if !is_screen_capture_kit_available() {
            return get_audio_input("");
        }
        let device = HOST_SCREEN_CAPTURE_KIT
            .as_ref()?
            .default_input_device()
            .with_context(|| "Failed to get default input device for loopback")?;
        let format = device
            .default_input_config()
            .map_err(|e| anyhow!(e))
            .with_context(|| "Failed to get input output format")?;
        log::info!("Default input format: {:?}", format);
        Ok((device, format))
    }

    #[cfg(windows)]
    fn get_device() -> ResultType<(Device, SupportedStreamConfig)> {
        let audio_input = super::get_audio_input();
        if !audio_input.is_empty() {
            return get_audio_input(&audio_input);
        }
        // The pinned CPAL uses event-driven WASAPI loopback here. Windows versions
        // before Windows 10 1703 do not signal capture events, so system audio does
        // not work on Win7. #16095 kept the same CPAL revision and loopback path;
        // this limitation predates that PR.
        // Ordinary microphone input is supported on Win7 and uses the branch above.
        // #16095 added its callback-to-encoder wake dependency; see CapturePcmSender::wake
        // for the new scheduling risk, whose audible impact on Win7 is unmeasured.
        // https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording
        // https://learn.microsoft.com/en-us/windows/win32/coreaudio/capturesharedeventdriven
        let device = HOST
            .default_output_device()
            .with_context(|| "Failed to get default output device for loopback")?;
        log::info!(
            "Default output device: {}",
            device.name().unwrap_or("".to_owned())
        );
        let format = device
            .default_output_config()
            .map_err(|e| anyhow!(e))
            .with_context(|| "Failed to get default output format")?;
        log::info!("Default output format: {:?}", format);
        Ok((device, format))
    }

    #[cfg(not(any(windows, feature = "screencapturekit")))]
    fn get_device() -> ResultType<(Device, SupportedStreamConfig)> {
        let audio_input = super::get_audio_input();
        get_audio_input(&audio_input)
    }

    fn get_audio_input(audio_input: &str) -> ResultType<(Device, SupportedStreamConfig)> {
        let mut device = None;
        #[cfg(feature = "screencapturekit")]
        if !audio_input.is_empty() && is_screen_capture_kit_available() {
            for d in HOST_SCREEN_CAPTURE_KIT
                .as_ref()?
                .devices()
                .with_context(|| "Failed to get audio devices")?
            {
                if d.name().unwrap_or("".to_owned()) == audio_input {
                    device = Some(d);
                    break;
                }
            }
        }
        if device.is_none() && !audio_input.is_empty() {
            for d in HOST
                .input_devices()
                .with_context(|| "Failed to get audio devices")?
            {
                if d.name().unwrap_or("".to_owned()) == audio_input {
                    device = Some(d);
                    break;
                }
            }
        }
        let device = device.unwrap_or(
            HOST.default_input_device()
                .with_context(|| "Failed to get default input device for loopback")?,
        );
        log::info!("Input device: {}", device.name().unwrap_or("".to_owned()));
        let format = device
            .default_input_config()
            .map_err(|e| anyhow!(e))
            .with_context(|| "Failed to get default input format")?;
        log::info!("Default input format: {:?}", format);
        Ok((device, format))
    }

    fn play(sp: &GenericService) -> ResultType<ActiveCaptureStream> {
        #[cfg(windows)]
        {
            let audio_input = super::get_audio_input();
            if crate::platform::windows::wasapi_audio::should_use_wasapi_loopback(&audio_input) {
                return play_windows_wasapi_loopback(sp, audio_input);
            }
        }
        use cpal::SampleFormat::*;
        let (device, config) = get_device()?;
        let sp = sp.clone();
        let tier = super::effective_audio_quality_tier();
        let pps = tier.packets_per_second();
        // Sample rate must be one of 8000, 12000, 16000, 24000, or 48000.
        let sample_rate_0 = config.sample_rate().0;
        let sample_rate = tier.encode_sample_rate(sample_rate_0);
        let ch = if config.channels() > 1 { Stereo } else { Mono };
        let max_channels = config.channels().max(ch as u16);
        let (_, max_packet_samples) = capture_packet_layout(sample_rate, max_channels, pps)?;
        let encoder_config = audio_capture_queue::CaptureEncoderConfig {
            sample_rate,
            encode_channel: ch,
            max_packet_samples,
            tier,
        };
        let (sender, encoder_worker) =
            audio_capture_queue::start_capture_encoder(encoder_config, sp)?;
        let output = CaptureStreamOutput {
            sender,
            sample_rate,
            encode_channel: ch,
            tier,
        };
        let (stream, errors) = match config.sample_format() {
            I8 => build_input_stream::<i8>(device, &config, output)?,
            I16 => build_input_stream::<i16>(device, &config, output)?,
            I32 => build_input_stream::<i32>(device, &config, output)?,
            I64 => build_input_stream::<i64>(device, &config, output)?,
            U8 => build_input_stream::<u8>(device, &config, output)?,
            U16 => build_input_stream::<u16>(device, &config, output)?,
            U32 => build_input_stream::<u32>(device, &config, output)?,
            U64 => build_input_stream::<u64>(device, &config, output)?,
            F32 => build_input_stream::<f32>(device, &config, output)?,
            F64 => build_input_stream::<f64>(device, &config, output)?,
            f => bail!("unsupported audio format: {:?}", f),
        };
        stream.play()?;
        super::update_runtime_snapshot(sample_rate_0, sample_rate, ch as u16, tier, true);
        log::info!(
            "Audio capture started: tier={} ({} kbps, {} ms, fec={}), {} Hz -> {} Hz ({})",
            tier.as_key(),
            tier.bitrate_kbps(),
            tier.frame_ms(),
            tier.fec_enabled(),
            sample_rate_0,
            sample_rate,
            if sample_rate_0 == sample_rate { "direct" } else if matches!(tier, AudioQualityTier::Legacy) { "linear" } else { "sinc" },
        );
        #[cfg(target_os = "macos")]
        log::info!("Audio capture start call succeeded");
        Ok(ActiveCaptureStream {
            stream: Some(ActiveStreamHandle::Cpal(Box::new(stream))),
            format: Arc::new(create_format_msg(sample_rate, ch as _)),
            _encoder_worker: encoder_worker,
            errors,
        })
    }

    #[cfg(windows)]
    fn play_windows_wasapi_loopback(
        sp: &GenericService,
        audio_input: String,
    ) -> ResultType<ActiveCaptureStream> {
        use crate::platform::windows::wasapi_audio::WasapiLoopbackStream;

        let errors = CaptureErrorHandler::default();
        let restart_errors = errors.clone();
        let processor_errors = errors.clone();

        // Start capture with a lazy pipeline initialized on the first format-known state.
        // We probe/initialize WASAPI first via a small channel handshake inside `start`.
        let sp_clone = sp.clone();
        struct WasapiPipeline {
            frame: audio_capture::CaptureFrameBuffer,
            processor: CaptureFrameProcessor,
        }
        let pipeline_slot: Arc<Mutex<Option<WasapiPipeline>>> = Arc::new(Mutex::new(None));
        let pipeline_cb = pipeline_slot.clone();

        let stream = WasapiLoopbackStream::start(
            audio_input,
            move |samples: &[f32]| {
                if processor_errors.needs_restart() {
                    return;
                }
                if let Ok(mut guard) = pipeline_cb.lock() {
                    if let Some(pipe) = guard.as_mut() {
                        pipe.frame.process(samples.iter().copied(), |frame| {
                            processor_errors.process_frame(|| pipe.processor.process(frame));
                        });
                    }
                }
            },
            move |reason: &str| {
                restart_errors.request_restart(reason);
            },
        )?;

        let tier = super::effective_audio_quality_tier();
        let pps = tier.packets_per_second();
        let fmt = stream.format();
        let sample_rate_0 = fmt.sample_rate;
        let sample_rate = tier.encode_sample_rate(sample_rate_0);
        let ch = if fmt.channels > 1 { Stereo } else { Mono };
        let max_channels = fmt.channels.max(ch as u16);
        let (_, max_packet_samples) = capture_packet_layout(sample_rate, max_channels, pps)?;
        let encoder_config = audio_capture_queue::CaptureEncoderConfig {
            sample_rate,
            encode_channel: ch,
            max_packet_samples,
            tier,
        };
        let (sender, encoder_worker) =
            audio_capture_queue::start_capture_encoder(encoder_config, sp_clone)?;

        let (_, capture_frame_samples) = capture_packet_layout(sample_rate_0, fmt.channels, pps)?;
        let frame = audio_capture::CaptureFrameBuffer::new(capture_frame_samples)?;
        let processor = CaptureFrameProcessor::new(
            CaptureFrameProcessorConfig {
                input_rate: sample_rate_0,
                output_rate: sample_rate,
                device_channel: fmt.channels,
                encode_channel: ch as u16,
                packets_per_second: pps,
                resampler_quality: tier.resampler_quality(),
            },
            sender,
        )?;
        *pipeline_slot.lock().unwrap() = Some(WasapiPipeline { frame, processor });
        super::update_runtime_snapshot(sample_rate_0, sample_rate, ch as u16, tier, true);
        log::info!(
            "WASAPI loopback capture started: tier={} ({} kbps, {} ms, fec={}), {} Hz -> {} Hz ({})",
            tier.as_key(),
            tier.bitrate_kbps(),
            tier.frame_ms(),
            tier.fec_enabled(),
            sample_rate_0,
            sample_rate,
            if sample_rate_0 == sample_rate { "direct" } else if matches!(tier, AudioQualityTier::Legacy) { "linear" } else { "sinc" },
        );

        Ok(ActiveCaptureStream {
            stream: Some(ActiveStreamHandle::WasapiLoopback(stream)),
            format: Arc::new(create_format_msg(sample_rate, ch as _)),
            _encoder_worker: encoder_worker,
            errors,
        })
    }

    fn convert_input_samples<T>(data: &[T]) -> impl Iterator<Item = f32> + '_
    where
        T: cpal::SizedSample,
        f32: cpal::FromSample<T>,
    {
        data.iter()
            .map(|sample| <f32 as cpal::FromSample<T>>::from_sample_(*sample))
    }

    #[cfg(target_os = "macos")]
    fn log_capture_startup<T>(
        data: &[T],
        received_samples: bool,
        received_signal: bool,
    ) -> (bool, bool)
    where
        T: cpal::SizedSample,
        f32: cpal::FromSample<T>,
    {
        // Starting capture does not guarantee sample delivery or audible data.
        if !received_samples && !data.is_empty() {
            log::info!(
                "Audio capture received first PCM block: {} samples",
                data.len()
            );
        }
        let has_signal = received_signal
            || convert_input_samples(data).any(|sample| sample.is_finite() && sample != 0.0);
        if !received_signal && has_signal {
            log::info!("Audio capture received first nonzero PCM");
        }
        (received_samples || !data.is_empty(), has_signal)
    }

    fn build_input_stream<T>(
        device: cpal::Device,
        config: &cpal::SupportedStreamConfig,
        output: CaptureStreamOutput,
    ) -> ResultType<(cpal::Stream, CaptureErrorHandler)>
    where
        T: cpal::SizedSample,
        f32: cpal::FromSample<T>,
    {
        let errors = CaptureErrorHandler::default();
        let callback_errors = errors.clone();
        let err_fn = move |err| callback_errors.handle(err);
        let processor_errors = errors.clone();
        #[cfg(target_os = "macos")]
        let (mut received_samples, mut received_signal) = (false, false);
        let sample_rate_0 = config.sample_rate().0;
        log::debug!("Audio sample rate : {}", output.sample_rate);
        let device_channel = config.channels();
        let pps = output.tier.packets_per_second();
        let (_, capture_frame_samples) = capture_packet_layout(sample_rate_0, device_channel, pps)?;
        let mut frame = audio_capture::CaptureFrameBuffer::new(capture_frame_samples)?;
        let processor_config = CaptureFrameProcessorConfig {
            input_rate: sample_rate_0,
            output_rate: output.sample_rate,
            device_channel,
            encode_channel: output.encode_channel as _,
            packets_per_second: pps,
            resampler_quality: output.tier.resampler_quality(),
        };
        let mut processor = CaptureFrameProcessor::new(processor_config, output.sender)?;
        let timeout = None;
        let stream = device.build_input_stream(
            &config.config(),
            move |data: &[T], _: &InputCallbackInfo| {
                if processor_errors.needs_restart() {
                    return;
                }
                #[cfg(target_os = "macos")]
                {
                    (received_samples, received_signal) =
                        log_capture_startup(data, received_samples, received_signal);
                }
                frame.process(convert_input_samples(data), |frame| {
                    processor_errors.process_frame(|| processor.process(frame));
                });
            },
            err_fn,
            timeout,
        )?;
        Ok((stream, errors))
    }
}

fn create_format_msg(sample_rate: u32, channels: u16) -> Message {
    let format = AudioFormat {
        sample_rate,
        channels: channels as _,
        ..Default::default()
    };
    let mut misc = Misc::new();
    misc.set_audio_format(format);
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

// Use a per-encoder counter for the Noise(Zero) Gate Attack Time.
// every audio data length is set to 480
// MAX_AUDIO_ZERO_COUNT=800 is similar as Gate Attack Time 3~5s(Linux) || 6~8s(Windows)
const MAX_AUDIO_ZERO_COUNT: u16 = 800;

struct AudioEncoder {
    encoder: Encoder,
    zero_count: u16,
    limiter_buf: Vec<f32>,
}

impl AudioEncoder {
    fn new(encoder: Encoder) -> Self {
        Self {
            encoder,
            zero_count: 0,
            limiter_buf: Vec::new(),
        }
    }

    fn sanitize_and_limit(&mut self, data: &[f32]) -> &[f32] {
        self.limiter_buf.clear();
        self.limiter_buf.reserve(data.len());
        for &s in data {
            let v = if !s.is_finite() {
                0.0
            } else if s.abs() > 0.98 {
                let excess = (s.abs() - 0.98) / 0.02;
                s.signum() * (0.98 + 0.02 * excess.tanh())
            } else {
                s
            };
            self.limiter_buf.push(v);
        }
        &self.limiter_buf
    }

    fn should_encode(&mut self, data: &[f32]) -> bool {
        if data.iter().filter(|x| **x != 0.).next().is_some() {
            self.zero_count = 0;
        } else if self.zero_count > MAX_AUDIO_ZERO_COUNT {
            if self.zero_count == MAX_AUDIO_ZERO_COUNT + 1 {
                log::debug!("Audio Zero Gate Attack");
                self.zero_count += 1;
            }
            return false;
        } else {
            self.zero_count += 1;
        }
        true
    }
}

fn send_f32(data: &[f32], encoder: &mut AudioEncoder, sp: &GenericService) {
    if !encoder.should_encode(data) {
        return;
    }
    #[cfg(target_os = "android")]
    {
        // the permitted opus data size are 120, 240, 480, 960, 1920, and 2880
        // if data size is bigger than BATCH_SIZE, AND is an integer multiple of BATCH_SIZE
        // then upload in batches
        const BATCH_SIZE: usize = 960;
        let input_size = data.len();
        if input_size > BATCH_SIZE && input_size % BATCH_SIZE == 0 {
            let n = input_size / BATCH_SIZE;
            for i in 0..n {
                match encoder
                    .encoder
                    .encode_vec_float(&data[i * BATCH_SIZE..(i + 1) * BATCH_SIZE], BATCH_SIZE)
                {
                    Ok(data) => {
                        let mut msg_out = Message::new();
                        msg_out.set_audio_frame(AudioFrame {
                            data: data.into(),
                            ..Default::default()
                        });
                        sp.send(msg_out);
                    }
                    Err(error) => log::warn!("Failed to encode audio frame: {error:?}"),
                }
            }
        } else {
            log::debug!("invalid audio data size:{} ", input_size);
            return;
        }
    }

    #[cfg(not(target_os = "android"))]
    {
        let limited = encoder.sanitize_and_limit(data).to_vec();
        match encoder.encoder.encode_vec_float(&limited, limited.len() * 6) {
            Ok(data) => {
                let mut msg_out = Message::new();
                msg_out.set_audio_frame(AudioFrame {
                    data: data.into(),
                    ..Default::default()
                });
                sp.send(msg_out);
            }
            Err(error) => log::warn!("Failed to encode audio frame: {error:?}"),
        }
    }
}
