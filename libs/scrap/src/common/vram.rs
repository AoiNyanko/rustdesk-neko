use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{Arc, Mutex},
};

use crate::{
    codec::{enable_vram_option, EncoderApi, EncoderCfg},
    hwcodec::HwCodecConfig,
    AdapterDevice, CodecFormat, EncodeInput, EncodeYuvFormat, Pixfmt,
};
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{
    anyhow::{anyhow, bail, Context},
    bytes::Bytes,
    log, ResultType,
};
pub use hwcodec::common::Driver;
use hwcodec::{
    common::{DataFormat, MAX_GOP},
    vram::{
        decode::{self, DecodeFrame, Decoder},
        encode::{self, EncodeFrame, Encoder},
        Available, DecodeContext, DynamicContext, EncodeContext, FeatureContext,
    },
};

#[cfg(test)]
mod repeat_tests;

// https://www.reddit.com/r/buildapc/comments/d2m4ny/two_graphics_cards_two_monitors/
// https://www.reddit.com/r/techsupport/comments/t2v9u6/dual_monitor_setup_with_dual_gpu/
// https://cybersided.com/two-monitors-two-gpus/
// https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12device-getadapterluid#remarks
lazy_static::lazy_static! {
    static ref ENOCDE_NOT_USE: Arc<Mutex<HashMap<String, bool>>> = Default::default();
    static ref FALLBACK_GDI_DISPLAYS: Arc<Mutex<HashSet<String>>> = Default::default();
}

#[derive(Debug, Clone)]
pub struct VRamEncoderConfig {
    pub device: AdapterDevice,
    pub width: usize,
    pub height: usize,
    pub quality: f32,
    pub feature: FeatureContext,
    pub keyframe_interval: Option<usize>,
    pub fps: u32,
    pub initial_bitrate_kbps: Option<u32>,
}

pub struct VRamEncoder {
    encoder: Encoder,
    pub format: DataFormat,
    ctx: EncodeContext,
    bitrate: u32,
}

impl EncoderApi for VRamEncoder {
    fn new(cfg: EncoderCfg, _i444: bool) -> ResultType<Self>
    where
        Self: Sized,
    {
        match cfg {
            EncoderCfg::VRAM(config) => {
                let bitrate = config
                    .initial_bitrate_kbps
                    .filter(|&kbps| kbps > 0)
                    .unwrap_or_else(|| {
                        Self::bitrate(
                            config.feature.data_format,
                            config.width,
                            config.height,
                            config.quality,
                        )
                    });
                let gop = config.keyframe_interval.unwrap_or(MAX_GOP as _) as i32;
                let framerate = if config.fps > 0 {
                    config.fps.clamp(1, 240) as i32
                } else {
                    30
                };
                let ctx = EncodeContext {
                    f: config.feature.clone(),
                    d: DynamicContext {
                        device: Some(config.device.device),
                        width: config.width as _,
                        height: config.height as _,
                        kbitrate: bitrate as _,
                        framerate,
                        gop,
                    },
                };
                match Encoder::new(ctx.clone()) {
                    Ok(encoder) => Ok(VRamEncoder {
                        encoder,
                        ctx,
                        format: config.feature.data_format,
                        bitrate,
                    }),
                    Err(_) => Err(anyhow!(format!("Failed to create encoder"))),
                }
            }
            _ => Err(anyhow!("encoder type mismatch")),
        }
    }

    fn encode_to_message(
        &mut self,
        frame: EncodeInput,
        ms: i64,
    ) -> ResultType<base::message_proto::VideoFrame> {
        #[cfg(all(windows, feature = "vram"))]
        let repeated = matches!(&frame, EncodeInput::Repeat);
        #[cfg(not(all(windows, feature = "vram")))]
        let repeated = false;
        let (texture, rotation) = if repeated {
            (std::ptr::null_mut(), 0)
        } else {
            frame.texture()?
        };
        if rotation != 0 {
            // to-do: support rotation
            // Both the encoder and display(w,h) information need to be changed.
            bail!("rotation not supported");
        }
        let mut vf = VideoFrame::new();
        let mut frames = Vec::new();
        let result = if repeated {
            self.encode_repeat(ms)
        } else {
            self.encode(texture, ms)
        };
        for frame in result.with_context(|| "Failed to encode")? {
            frames.push(EncodedVideoFrame {
                data: Bytes::from(frame.data),
                pts: frame.pts,
                key: frame.key == 1,
                ..Default::default()
            });
        }
        if repeated && frames.is_empty() {
            return Ok(vf);
        }
        if frames.len() > 0 {
            let frames = EncodedVideoFrames {
                frames: frames.into(),
                ..Default::default()
            };
            match self.format {
                DataFormat::H264 => vf.set_h264s(frames),
                DataFormat::H265 => vf.set_h265s(frames),
                DataFormat::AV1 => vf.set_av1s(frames),
                DataFormat::VP9 => vf.set_vp9s(frames),
                _ => bail!("{:?} not supported", self.format),
            }
            Ok(vf)
        } else {
            Err(anyhow!("no valid frame"))
        }
    }

    fn yuvfmt(&self) -> EncodeYuvFormat {
        // useless
        EncodeYuvFormat {
            pixfmt: Pixfmt::BGRA,
            w: self.ctx.d.width as _,
            h: self.ctx.d.height as _,
            stride: Vec::new(),
            u: 0,
            v: 0,
        }
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        true
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        let bitrate = Self::bitrate(
            self.ctx.f.data_format,
            self.ctx.d.width as _,
            self.ctx.d.height as _,
            ratio,
        );
        if bitrate > 0 {
            if self.encoder.set_bitrate((bitrate) as _).is_ok() {
                self.bitrate = bitrate;
            }
        }
        Ok(())
    }

    fn set_bitrate_kbps(&mut self, kbps: u32) -> ResultType<u32> {
        let bitrate = kbps.max(1);
        if self.encoder.set_bitrate(bitrate as _).is_ok() {
            self.bitrate = bitrate;
        }
        Ok(self.bitrate)
    }

    fn set_fps(&mut self, fps: u32) {
        let clamped = fps.clamp(1, 240) as i32;
        if clamped != self.ctx.d.framerate {
            if self.encoder.set_framerate(clamped).is_ok() {
                self.ctx.d.framerate = clamped;
            }
        }
    }

    fn request_keyframe(&mut self) {
        self.encoder.request_keyframe().ok();
    }

    fn bitrate(&self) -> u32 {
        self.bitrate
    }

    fn support_changing_quality(&self) -> bool {
        true
    }

    fn latency_free(&self) -> bool {
        true
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn is_amf(&self) -> bool {
        self.ctx.f.vendor == Driver::AMF
    }

    fn is_nvenc(&self) -> bool {
        self.ctx.f.vendor == Driver::NV
    }

    fn disable(&self) {
        let codec = match self.format {
            DataFormat::H264 => CodecFormat::H264,
            DataFormat::H265 => CodecFormat::H265,
            DataFormat::AV1 => CodecFormat::AV1,
            _ => CodecFormat::Unknown,
        };
        let backend = crate::gpu_affinity::driver_to_backend(self.ctx.f.vendor.clone());
        crate::gpu_affinity::mark_candidate_failed(self.ctx.f.luid, backend, codec, true);
    }
}

impl VRamEncoder {
    pub fn try_get(device: &AdapterDevice, format: CodecFormat) -> Option<FeatureContext> {
        Self::try_get_matching(device.luid, format, None)
    }

    pub fn try_get_matching(
        luid: i64,
        format: CodecFormat,
        backend: Option<&str>,
    ) -> Option<FeatureContext> {
        let v: Vec<_> = Self::available(format)
            .drain(..)
            .filter(|e| e.luid == luid)
            .filter(|e| match backend {
                Some(b) if b != crate::gpu_affinity::BACKEND_AUTO => {
                    crate::gpu_affinity::driver_to_backend(e.vendor.clone())
                        .eq_ignore_ascii_case(b)
                }
                _ => true,
            })
            .collect();
        if !v.is_empty() {
            if let Some(ctx) = v.iter().find(|c| c.driver == Driver::FFMPEG) {
                return Some(ctx.clone());
            }
            Some(v[0].clone())
        } else {
            None
        }
    }

    pub fn available(format: CodecFormat) -> Vec<FeatureContext> {
        let fallbacks = FALLBACK_GDI_DISPLAYS.lock().unwrap().clone();
        if !fallbacks.is_empty() {
            log::info!("fallback gdi displays not empty: {fallbacks:?}");
            return vec![];
        }
        let not_use = ENOCDE_NOT_USE.lock().unwrap().clone();
        if not_use.values().any(|not_use| *not_use) {
            log::info!("currently not use vram encoders: {not_use:?}");
            return vec![];
        }
        let data_format = match format {
            CodecFormat::H264 => DataFormat::H264,
            CodecFormat::H265 => DataFormat::H265,
            CodecFormat::AV1 => DataFormat::AV1,
            CodecFormat::VP9 => DataFormat::VP9,
            _ => return vec![],
        };
        // Evaluate VRAM eligibility per display (`try_get_matching` checks the display's own LUID)
        // instead of disabling VRAM globally when another display sits on a different GPU.
        let cached = crate::hwcodec::HwCodecConfig::get().vram_encode;
        #[cfg(dxgi)]
        let mut entries = crate::gpu_affinity::remap_vram_encode_to_live_luids(
            &cached,
            &crate::dxgi::enumerate_dxgi_adapters(),
        );
        #[cfg(not(dxgi))]
        let mut entries = cached;
        entries
            .drain(..)
            .filter(|c| c.driver == Driver::FFMPEG)
            .filter(|c| c.data_format == data_format)
            .collect()
    }

    pub fn encode(
        &mut self,
        texture: *mut c_void,
        ms: i64,
    ) -> ResultType<std::vec::Drain<'_, EncodeFrame>> {
        match self.encoder.encode(texture, ms) {
            Ok(frames) => Ok(frames.drain(..)),
            Err(code) => Err(anyhow!("VRAM encode failed: {}", code)),
        }
    }

    fn encode_repeat(&mut self, ms: i64) -> ResultType<std::vec::Drain<'_, EncodeFrame>> {
        match self.encoder.encode_repeat(ms) {
            Ok(frames) => Ok(frames.drain(..)),
            Err(code) => Err(anyhow!("VRAM repeat encode failed: {}", code)),
        }
    }

    pub fn bitrate(fmt: DataFormat, width: usize, height: usize, ratio: f32) -> u32 {
        crate::hwcodec::HwRamEncoder::calc_bitrate(width, height, ratio, fmt == DataFormat::H264)
    }

    pub fn set_not_use(video_service_name: String, not_use: bool) {
        log::info!("set {video_service_name} not use vram encode to {not_use}");
        ENOCDE_NOT_USE
            .lock()
            .unwrap()
            .insert(video_service_name, not_use);
    }

    pub fn set_fallback_gdi(video_service_name: String, fallback: bool) {
        if fallback {
            FALLBACK_GDI_DISPLAYS
                .lock()
                .unwrap()
                .insert(video_service_name);
        } else {
            FALLBACK_GDI_DISPLAYS
                .lock()
                .unwrap()
                .remove(&video_service_name);
        }
    }
}

pub struct VRamDecoder {
    decoder: Decoder,
}

impl VRamDecoder {
    pub fn try_get(format: CodecFormat, luid: Option<i64>) -> Option<DecodeContext> {
        let v: Vec<_> = Self::available(format, luid);
        if v.len() > 0 {
            // prefer ffmpeg
            if let Some(ctx) = v.iter().find(|c| c.driver == Driver::FFMPEG) {
                return Some(ctx.clone());
            }
            Some(v[0].clone())
        } else {
            None
        }
    }

    pub fn available(format: CodecFormat, luid: Option<i64>) -> Vec<DecodeContext> {
        let luid = luid.unwrap_or_default();
        let data_format = match format {
            CodecFormat::H264 => DataFormat::H264,
            CodecFormat::H265 => DataFormat::H265,
            CodecFormat::AV1 => DataFormat::AV1,
            CodecFormat::VP9 => DataFormat::VP9,
            _ => return vec![],
        };
        let cached = crate::hwcodec::HwCodecConfig::get().vram_decode;
        #[cfg(dxgi)]
        let mut entries = crate::gpu_affinity::remap_vram_decode_to_live_luids(
            &cached,
            &crate::dxgi::enumerate_dxgi_adapters(),
        );
        #[cfg(not(dxgi))]
        let mut entries = cached;
        entries
            .drain(..)
            .filter(|c| c.driver == Driver::FFMPEG)
            .filter(|c| c.data_format == data_format && c.luid == luid && luid != 0)
            .collect()
    }

    pub fn alternate_luids(format: CodecFormat, exclude_luid: Option<i64>) -> Vec<i64> {
        let exclude = exclude_luid.unwrap_or_default();
        let data_format = match format {
            CodecFormat::H264 => DataFormat::H264,
            CodecFormat::H265 => DataFormat::H265,
            CodecFormat::AV1 => DataFormat::AV1,
            CodecFormat::VP9 => DataFormat::VP9,
            _ => return vec![],
        };
        let cached = crate::hwcodec::HwCodecConfig::get().vram_decode;
        #[cfg(dxgi)]
        let entries = crate::gpu_affinity::remap_vram_decode_to_live_luids(
            &cached,
            &crate::dxgi::enumerate_dxgi_adapters(),
        );
        #[cfg(not(dxgi))]
        let entries = cached;
        let mut luids = Vec::new();
        for c in entries {
            if c.driver == Driver::FFMPEG
                && c.data_format == data_format
                && c.luid != 0
                && c.luid != exclude
                && !luids.contains(&c.luid)
            {
                luids.push(c.luid);
            }
        }
        luids
    }

    pub fn possible_available_without_check() -> (bool, bool) {
        if !enable_vram_option(false) {
            return (false, false);
        }
        let v = crate::hwcodec::HwCodecConfig::get().vram_decode;
        (
            v.iter()
                .any(|d| d.driver == Driver::FFMPEG && d.data_format == DataFormat::H264),
            v.iter()
                .any(|d| d.driver == Driver::FFMPEG && d.data_format == DataFormat::H265),
        )
    }

    pub fn new(format: CodecFormat, luid: Option<i64>) -> ResultType<Self> {
        let ctx = Self::try_get(format, luid).ok_or(anyhow!("Failed to get decode context"))?;
        log::info!("try create vram decoder: {ctx:?}");
        match Decoder::new(ctx) {
            Ok(decoder) => Ok(Self { decoder }),
            Err(_) => {
                // Avoid wiping global HwCodecConfig on transient TDR/device-reset failures.
                #[cfg(any(windows, target_os = "macos"))]
                {
                    let cfg = HwCodecConfig::get();
                    let cur_sig = hwcodec::common::get_gpu_signature();
                    if cfg.signature != 0 && cfg.signature != cur_sig {
                        crate::hwcodec::trigger_recheck_async();
                    }
                }
                Err(anyhow!(format!(
                    "Failed to create decoder, format: {:?}",
                    format
                )))
            }
        }
    }
    pub fn decode<'a>(&'a mut self, data: &[u8]) -> ResultType<Vec<VRamDecoderImage<'a>>> {
        match self.decoder.decode(data) {
            Ok(v) => Ok(v.iter().map(|f| VRamDecoderImage { frame: f }).collect()),
            Err(e) => Err(anyhow!(e)),
        }
    }
}

pub struct VRamDecoderImage<'a> {
    pub frame: &'a DecodeFrame,
}

impl VRamDecoderImage<'_> {}

pub(crate) fn check_available_vram() -> (Vec<FeatureContext>, Vec<DecodeContext>, String) {
    let d = DynamicContext {
        device: None,
        width: 1280,
        height: 720,
        kbitrate: 5000,
        framerate: 60,
        gop: MAX_GOP as _,
    };
    let encoders = encode::available(d);
    let decoders = decode::available();
    let available = Available {
        e: encoders.clone(),
        d: decoders.clone(),
    };
    (
        encoders,
        decoders,
        available.serialize().unwrap_or_default(),
    )
}
