use hbb_common::thiserror;

#[cfg(test)]
pub(crate) mod allocation_tests;

#[cfg(all(feature = "use_samplerate", not(feature = "use_dasp")))]
mod sinc;

const INTERPOLATION_MARGIN_FRAMES: usize = 2;
const PENDING_PACKET_CAPACITY: usize = 2;
const SINC_HALF_TAPS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AudioResamplerQuality {
    Linear,
    Sinc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AudioResamplerConfig {
    pub input_rate: u32,
    pub output_rate: u32,
    pub channels: u16,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum AudioResamplerError {
    #[error(
        "invalid audio resampler configuration: input_rate={}, output_rate={}, channels={}",
        .0.input_rate, .0.output_rate, .0.channels
    )]
    InvalidConfig(AudioResamplerConfig),
    #[error("invalid resampler output frame size: {output_frames}")]
    InvalidOutputFrameSize { output_frames: usize },
    #[error("audio resampler input length {samples} is not divisible by channel count {channels}")]
    IncompleteFrame { samples: usize, channels: usize },
    #[error("audio resampler output capacity overflow")]
    CapacityOverflow,
    #[cfg(all(feature = "use_samplerate", not(feature = "use_dasp")))]
    #[error("audio resampler backend failed: {0}")]
    Backend(String),
}

pub(crate) struct FixedFrameAudioResampler {
    resampler: AudioResampler,
    output_samples: usize,
    pending_samples: Vec<f32>,
}

#[cfg(all(feature = "use_samplerate", not(feature = "use_dasp")))]
// SAFETY: libsamplerate's src_new state owns heap data and has no thread affinity.
// This wrapper never exposes or shares that state; processing requires &mut self.
unsafe impl Send for FixedFrameAudioResampler {}

impl FixedFrameAudioResampler {
    pub(crate) fn new(
        config: AudioResamplerConfig,
        output_frames: usize,
    ) -> Result<Self, AudioResamplerError> {
        Self::new_with_quality(config, output_frames, AudioResamplerQuality::Sinc)
    }

    pub(crate) fn new_with_quality(
        config: AudioResamplerConfig,
        output_frames: usize,
        quality: AudioResamplerQuality,
    ) -> Result<Self, AudioResamplerError> {
        if output_frames == 0 {
            return Err(AudioResamplerError::InvalidOutputFrameSize { output_frames });
        }
        let channels = validate_config(config)?;
        let output_samples = output_frames
            .checked_mul(channels)
            .ok_or(AudioResamplerError::CapacityOverflow)?;
        let input_frames = output_frames
            .checked_mul(config.input_rate as usize)
            .ok_or(AudioResamplerError::CapacityOverflow)?
            .div_ceil(config.output_rate as usize);
        let capacity = output_samples
            .checked_mul(PENDING_PACKET_CAPACITY)
            .and_then(|samples| samples.checked_add(channels * INTERPOLATION_MARGIN_FRAMES))
            .ok_or(AudioResamplerError::CapacityOverflow)?;
        let mut resampler = AudioResampler::new_with_quality(config, quality)?;
        resampler.reserve_input(input_frames)?;
        Ok(Self {
            resampler,
            output_samples,
            pending_samples: Vec::with_capacity(capacity),
        })
    }

    pub(crate) fn process_with(
        &mut self,
        input: &[f32],
        mut on_packet: impl FnMut(&[f32]),
    ) -> Result<(), AudioResamplerError> {
        self.resampler
            .process_into(input, &mut self.pending_samples)?;
        let complete_samples =
            self.pending_samples.len() / self.output_samples * self.output_samples;
        for packet in self.pending_samples[..complete_samples].chunks_exact(self.output_samples) {
            on_packet(packet);
        }
        self.pending_samples.drain(..complete_samples);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn process(&mut self, input: &[f32]) -> Result<Vec<Vec<f32>>, AudioResamplerError> {
        let mut packets = Vec::new();
        self.process_with(input, |packet| packets.push(packet.to_owned()))?;
        Ok(packets)
    }
}

#[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
enum PureRustResamplerBackend {
    Linear(StreamingLinearAudioResampler),
    Sinc(StreamingSincAudioResampler),
}

#[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
impl PureRustResamplerBackend {
    fn process_into(
        &mut self,
        input: &[f32],
        output: &mut Vec<f32>,
    ) -> Result<(), AudioResamplerError> {
        match self {
            Self::Linear(r) => r.process_into(input, output),
            Self::Sinc(r) => r.process_into(input, output),
        }
    }

    fn reserve_input(&mut self, frames: usize) -> Result<(), AudioResamplerError> {
        match self {
            Self::Linear(r) => {
                let capacity = frames
                    .checked_add(INTERPOLATION_MARGIN_FRAMES)
                    .and_then(|f| f.checked_mul(r.channels))
                    .ok_or(AudioResamplerError::CapacityOverflow)?;
                r.buffered_samples.reserve(capacity);
            }
            Self::Sinc(r) => {
                let capacity = frames
                    .checked_add(SINC_HALF_TAPS * 2 + 2)
                    .and_then(|f| f.checked_mul(r.channels))
                    .ok_or(AudioResamplerError::CapacityOverflow)?;
                r.buffered_samples.reserve(capacity);
            }
        }
        Ok(())
    }
}

pub(crate) struct AudioResampler {
    #[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
    backend: PureRustResamplerBackend,
    #[cfg(all(feature = "use_samplerate", not(feature = "use_dasp")))]
    backend: sinc::SincAudioResampler,
}

impl AudioResampler {
    pub(crate) fn new(config: AudioResamplerConfig) -> Result<Self, AudioResamplerError> {
        Self::new_with_quality(config, AudioResamplerQuality::Sinc)
    }

    pub(crate) fn new_with_quality(
        config: AudioResamplerConfig,
        quality: AudioResamplerQuality,
    ) -> Result<Self, AudioResamplerError> {
        Ok(Self {
            #[cfg(all(feature = "use_samplerate", not(feature = "use_dasp")))]
            backend: {
                let _ = quality;
                sinc::SincAudioResampler::new(config)?
            },
            #[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
            backend: match quality {
                AudioResamplerQuality::Linear => {
                    PureRustResamplerBackend::Linear(StreamingLinearAudioResampler::new(config)?)
                }
                AudioResamplerQuality::Sinc => {
                    PureRustResamplerBackend::Sinc(StreamingSincAudioResampler::new(config)?)
                }
            },
        })
    }

    pub(crate) fn process(&mut self, input: &[f32]) -> Result<Vec<f32>, AudioResamplerError> {
        let mut output = Vec::new();
        self.process_into(input, &mut output)?;
        Ok(output)
    }

    // Append samples so capture can retain an incomplete output packet in the same buffer.
    fn process_into(
        &mut self,
        input: &[f32],
        output: &mut Vec<f32>,
    ) -> Result<(), AudioResamplerError> {
        self.backend.process_into(input, output)
    }

    fn reserve_input(&mut self, frames: usize) -> Result<(), AudioResamplerError> {
        #[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
        {
            self.backend.reserve_input(frames)?;
        }
        #[cfg(all(feature = "use_samplerate", not(feature = "use_dasp")))]
        {
            let _ = frames;
        }
        Ok(())
    }
}

#[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
struct StreamingLinearAudioResampler {
    config: AudioResamplerConfig,
    channels: usize,
    buffered_samples: Vec<f32>,
    next_position: u64,
}

#[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
impl StreamingLinearAudioResampler {
    fn new(config: AudioResamplerConfig) -> Result<Self, AudioResamplerError> {
        Ok(Self {
            config,
            channels: validate_config(config)?,
            buffered_samples: Vec::new(),
            next_position: 0,
        })
    }

    fn process_into(
        &mut self,
        input: &[f32],
        output: &mut Vec<f32>,
    ) -> Result<(), AudioResamplerError> {
        validate_input(input, self.channels)?;
        let capacity = self.output_capacity(input.len())?;
        output.reserve(capacity);
        self.buffered_samples.extend_from_slice(input);
        while self.write_next_frame(output) {
            self.next_position += self.config.input_rate as u64;
        }
        self.discard_consumed_frames();
        Ok(())
    }

    fn output_capacity(&self, input_samples: usize) -> Result<usize, AudioResamplerError> {
        let input_frames = input_samples / self.channels;
        let scaled_frames = input_frames
            .checked_mul(self.config.output_rate as usize)
            .ok_or(AudioResamplerError::CapacityOverflow)?
            / self.config.input_rate as usize;
        scaled_frames
            .checked_add(INTERPOLATION_MARGIN_FRAMES)
            .and_then(|frames| frames.checked_mul(self.channels))
            .ok_or(AudioResamplerError::CapacityOverflow)
    }

    fn write_next_frame(&self, output: &mut Vec<f32>) -> bool {
        let output_rate = self.config.output_rate as u64;
        let frame_count = self.buffered_samples.len() / self.channels;
        let frame = (self.next_position / output_rate) as usize;
        let fraction = self.next_position % output_rate;
        if frame >= frame_count || (fraction != 0 && frame + 1 >= frame_count) {
            return false;
        }
        let weight = fraction as f32 / output_rate as f32;
        for channel in 0..self.channels {
            let current = self.buffered_samples[frame * self.channels + channel];
            let next_frame = frame + usize::from(fraction != 0);
            let next = self.buffered_samples[next_frame * self.channels + channel];
            output.push(current + (next - current) * weight);
        }
        true
    }

    fn discard_consumed_frames(&mut self) {
        let output_rate = self.config.output_rate as u64;
        let available_frames = self.buffered_samples.len() / self.channels;
        let consumed_frames = ((self.next_position / output_rate) as usize).min(available_frames);
        self.buffered_samples
            .drain(0..consumed_frames * self.channels);
        self.next_position -= consumed_frames as u64 * output_rate;
    }
}

/// Pure-Rust 32-tap Blackman-Harris windowed-Sinc streaming resampler.
/// Eliminates the severe high-frequency aliasing and roll-off of linear interpolation
/// (especially for 44.1 kHz <-> 48 kHz and 96 kHz -> 48 kHz conversion) without requiring
/// external native C libraries.
#[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
struct StreamingSincAudioResampler {
    config: AudioResamplerConfig,
    channels: usize,
    cutoff: f64,
    buffered_samples: Vec<f32>,
    next_position: u64,
    weights_scratch: [f32; SINC_HALF_TAPS * 2],
    acc_scratch: Vec<f32>,
}

#[cfg(not(all(feature = "use_samplerate", not(feature = "use_dasp"))))]
impl StreamingSincAudioResampler {
    fn new(config: AudioResamplerConfig) -> Result<Self, AudioResamplerError> {
        let channels = validate_config(config)?;
        // Scale low-pass cutoff below Nyquist when downsampling to prevent aliasing;
        // keep a 0.94 guard band when upsampling for clean stopband attenuation.
        let ratio = config.output_rate as f64 / config.input_rate as f64;
        let cutoff = ratio.min(1.0) * 0.94;
        // Pre-fill SINC_HALF_TAPS zero history frames so the initial output starts centered at t=0.
        let buffered_samples = vec![0.0; SINC_HALF_TAPS * channels];
        let next_position = (SINC_HALF_TAPS as u64) * (config.output_rate as u64);
        Ok(Self {
            config,
            channels,
            cutoff,
            buffered_samples,
            next_position,
            weights_scratch: [0.0; SINC_HALF_TAPS * 2],
            acc_scratch: vec![0.0; channels],
        })
    }

    fn process_into(
        &mut self,
        input: &[f32],
        output: &mut Vec<f32>,
    ) -> Result<(), AudioResamplerError> {
        validate_input(input, self.channels)?;
        let input_frames = input.len() / self.channels;
        let scaled_frames = input_frames
            .checked_mul(self.config.output_rate as usize)
            .ok_or(AudioResamplerError::CapacityOverflow)?
            / self.config.input_rate as usize;
        let capacity = scaled_frames
            .checked_add(INTERPOLATION_MARGIN_FRAMES)
            .and_then(|frames| frames.checked_mul(self.channels))
            .ok_or(AudioResamplerError::CapacityOverflow)?;
        output.reserve(capacity);
        self.buffered_samples.extend_from_slice(input);
        while self.write_next_frame(output) {
            self.next_position += self.config.input_rate as u64;
        }
        self.discard_consumed_frames();
        Ok(())
    }

    fn write_next_frame(&mut self, output: &mut Vec<f32>) -> bool {
        let output_rate = self.config.output_rate as u64;
        let frame_count = self.buffered_samples.len() / self.channels;
        let center_frame = (self.next_position / output_rate) as usize;
        let frac = (self.next_position % output_rate) as f64 / output_rate as f64;
        // Need [center_frame - (SINC_HALF_TAPS - 1) ..= center_frame + SINC_HALF_TAPS].
        if center_frame + SINC_HALF_TAPS >= frame_count {
            return false;
        }
        let start_frame = center_frame + 1 - SINC_HALF_TAPS;
        let taps = SINC_HALF_TAPS * 2;
        let half = SINC_HALF_TAPS as f64;
        let pi = std::f64::consts::PI;
        let mut weight_sum = 0.0f64;

        for idx in 0..taps {
            let offset = (idx as isize - (SINC_HALF_TAPS as isize - 1)) as f64;
            let x = offset - frac;
            // Normalized position u in [0, 1] across the 32-tap Blackman-Harris window.
            let u = (x + half) / (taps as f64);
            let w = if !(0.0..=1.0).contains(&u) {
                0.0
            } else {
                let a = 2.0 * pi * u;
                let window = 0.35875 - 0.48829 * a.cos() + 0.14128 * (2.0 * a).cos()
                    - 0.01168 * (3.0 * a).cos();
                let arg = pi * x * self.cutoff;
                let sinc = if arg.abs() < 1e-12 {
                    1.0
                } else {
                    arg.sin() / arg
                };
                sinc * window
            };
            self.weights_scratch[idx] = w as f32;
            weight_sum += w;
        }
        let inv_sum = if weight_sum.abs() > 1e-12 {
            (1.0 / weight_sum) as f32
        } else {
            1.0
        };

        self.acc_scratch.fill(0.0);
        let channels = self.channels;
        for idx in 0..taps {
            let weight = self.weights_scratch[idx] * inv_sum;
            let base = (start_frame + idx) * channels;
            for ch in 0..channels {
                self.acc_scratch[ch] += self.buffered_samples[base + ch] * weight;
            }
        }
        output.extend_from_slice(&self.acc_scratch);
        true
    }

    fn discard_consumed_frames(&mut self) {
        let output_rate = self.config.output_rate as u64;
        let center_frame = (self.next_position / output_rate) as usize;
        let keep_from = center_frame.saturating_sub(SINC_HALF_TAPS - 1);
        if keep_from > 0 {
            let available_frames = self.buffered_samples.len() / self.channels;
            let drop_frames = keep_from.min(available_frames);
            self.buffered_samples.drain(0..drop_frames * self.channels);
            self.next_position -= drop_frames as u64 * output_rate;
        }
    }
}

fn validate_config(config: AudioResamplerConfig) -> Result<usize, AudioResamplerError> {
    if config.input_rate == 0 || config.output_rate == 0 || config.channels == 0 {
        return Err(AudioResamplerError::InvalidConfig(config));
    }
    Ok(config.channels as usize)
}

fn validate_input(input: &[f32], channels: usize) -> Result<(), AudioResamplerError> {
    if input.len() % channels != 0 {
        return Err(AudioResamplerError::IncompleteFrame {
            samples: input.len(),
            channels,
        });
    }
    Ok(())
}

#[cfg(all(test, not(all(feature = "use_samplerate", not(feature = "use_dasp")))))]
mod tests;
