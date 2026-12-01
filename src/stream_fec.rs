//! Adaptive GF(2^8) Reed-Solomon FEC, bitrate budget conservation, and intra-frame
//! video pacing adapted from Foundation-Sunshine and GameViewer streaming architectures.

use std::time::{Duration, Instant};

/// Maximum total shards (data + parity) in one GF(2^8) Reed-Solomon block.
pub const RS_MAX_SHARDS: usize = 255;
/// Maximum independent RS blocks per video frame (matching Sunshine's 4-block cap).
pub const RS_MAX_BLOCKS: usize = 4;
/// Maximum RS parity shards generated for one block.
pub const RS_MAX_PARITY: usize = 64;
/// Default maximum automatic FEC percentage (50%).
pub const FEC_DEFAULT_MAX_PERCENT: u32 = 50;
/// Windows UDP batches above 64 KiB can bypass `SO_SNDBUF` and stall on kernel completion.
pub const WINDOWS_MAX_UDP_BATCH_BYTES: usize = 64 * 1024;
/// Target sustained pacing headroom when no higher measured path rate is known.
pub const VIDEO_PACING_HEADROOM_PERCENT: u64 = 80;
/// Maximum share of one capture frame interval a paced frame may occupy (50%).
pub const VIDEO_PACING_FRAME_SHARE_PERCENT: u64 = 50;

// ---------------------------------------------------------------------------
// GF(2^8) arithmetic with primitive polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11d)
// ---------------------------------------------------------------------------

struct GfTables {
    exp: [u8; 512],
    log: [u8; 256],
}

fn build_gf_tables() -> GfTables {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    for i in 0..255usize {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11d;
        }
    }
    for i in 255..512usize {
        exp[i] = exp[i - 255];
    }
    GfTables { exp, log }
}

lazy_static::lazy_static! {
    static ref GF: GfTables = build_gf_tables();
}

#[inline]
pub fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let idx = GF.log[a as usize] as usize + GF.log[b as usize] as usize;
    GF.exp[idx]
}

#[inline]
pub fn gf_inv(a: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    GF.exp[255 - GF.log[a as usize] as usize]
}

/// Cauchy matrix entry `M[parity_row][data_col] = inv((k + parity_row) ^ data_col)`.
/// Every square submatrix over GF(2^8) is guaranteed invertible when `k + m <= 255`.
#[inline]
fn cauchy_coeff(data_count: usize, parity_row: usize, data_col: usize) -> u8 {
    let x = (data_count + parity_row) as u8;
    let y = data_col as u8;
    gf_inv(x ^ y)
}

#[inline]
fn gf_mul_add_slice(dst: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        return;
    }
    if coeff == 1 {
        for (d, s) in dst.iter_mut().zip(src.iter()) {
            *d ^= *s;
        }
        return;
    }
    let log_c = GF.log[coeff as usize] as usize;
    let exp = &GF.exp;
    let log = &GF.log;
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        if s != 0 {
            *d ^= exp[log[s as usize] as usize + log_c];
        }
    }
}

/// Encodes `parity_count` systematic GF(2^8) Cauchy RS parity shards from `data_shards`.
/// Shorter data shards (such as the final fragment of a frame) are logically zero-padded
/// to `shard_len`. Returns `None` if parameters exceed GF(2^8) limits.
pub fn rs_encode_block(
    data_shards: &[&[u8]],
    parity_count: usize,
    shard_len: usize,
) -> Option<Vec<Vec<u8>>> {
    let k = data_shards.len();
    if k == 0 || parity_count == 0 || parity_count > RS_MAX_PARITY || k + parity_count > RS_MAX_SHARDS
    {
        return None;
    }
    let mut parities = Vec::with_capacity(parity_count);
    for p in 0..parity_count {
        let mut parity = vec![0u8; shard_len];
        for (j, shard) in data_shards.iter().enumerate() {
            let coeff = cauchy_coeff(k, p, j);
            let len = shard.len().min(shard_len);
            gf_mul_add_slice(&mut parity[..len], &shard[..len], coeff);
        }
        parities.push(parity);
    }
    Some(parities)
}

/// Reconstructs all missing data shards in a `k`-shard RS block using any `r == missing.len()`
/// available parity shards `(parity_index, payload)`. Returns `(data_col, reconstructed_bytes)`.
pub fn rs_reconstruct_block(
    data_count: usize,
    present_data: &[(usize, &[u8])],
    missing_indices: &[usize],
    available_parities: &[(usize, &[u8])],
    shard_len: usize,
) -> Option<Vec<(usize, Vec<u8>)>> {
    let r = missing_indices.len();
    if r == 0 || data_count == 0 || available_parities.len() < r {
        return None;
    }
    let chosen_parities = &available_parities[..r];
    for &(p_idx, _) in chosen_parities {
        if data_count + p_idx >= RS_MAX_SHARDS {
            return None;
        }
    }
    for &m_idx in missing_indices {
        if m_idx >= data_count {
            return None;
        }
    }

    // Build r x r submatrix A[a][b] = cauchy(k, p_idx[a], missing[b]) and invert via Gauss-Jordan.
    let mut mat = vec![vec![0u8; r]; r];
    let mut inv = vec![vec![0u8; r]; r];
    for a in 0..r {
        inv[a][a] = 1;
        let p_idx = chosen_parities[a].0;
        for b in 0..r {
            mat[a][b] = cauchy_coeff(data_count, p_idx, missing_indices[b]);
        }
    }

    for col in 0..r {
        let pivot_row = (col..r).find(|&row| mat[row][col] != 0)?;
        if pivot_row != col {
            mat.swap(col, pivot_row);
            inv.swap(col, pivot_row);
        }
        let pivot_inv = gf_inv(mat[col][col]);
        if pivot_inv == 0 {
            return None;
        }
        for c in 0..r {
            mat[col][c] = gf_mul(mat[col][c], pivot_inv);
            inv[col][c] = gf_mul(inv[col][c], pivot_inv);
        }
        for row in 0..r {
            if row == col {
                continue;
            }
            let factor = mat[row][col];
            if factor == 0 {
                continue;
            }
            for c in 0..r {
                let m_piv = mat[col][c];
                let i_piv = inv[col][c];
                mat[row][c] ^= gf_mul(factor, m_piv);
                inv[row][c] ^= gf_mul(factor, i_piv);
            }
        }
    }

    // rhs[a] = parity[a] ^ XOR_{j present} cauchy(k, p_idx[a], j) * data[j]
    let mut rhs = Vec::with_capacity(r);
    for &(p_idx, p_bytes) in chosen_parities {
        let mut row_buf = vec![0u8; shard_len];
        let copy_len = p_bytes.len().min(shard_len);
        row_buf[..copy_len].copy_from_slice(&p_bytes[..copy_len]);
        for &(d_idx, d_bytes) in present_data {
            if d_idx >= data_count {
                continue;
            }
            let coeff = cauchy_coeff(data_count, p_idx, d_idx);
            let len = d_bytes.len().min(shard_len);
            gf_mul_add_slice(&mut row_buf[..len], &d_bytes[..len], coeff);
        }
        rhs.push(row_buf);
    }

    // recovered[b] = XOR_a inv[b][a] * rhs[a]
    let mut out = Vec::with_capacity(r);
    for b in 0..r {
        let mut rebuilt = vec![0u8; shard_len];
        for a in 0..r {
            gf_mul_add_slice(&mut rebuilt, &rhs[a], inv[b][a]);
        }
        out.push((missing_indices[b], rebuilt));
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// RS Frame Planner & Binomial CDF Adaptive FEC Controller (Sunshine-derived)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FecBlockPlan {
    pub data: usize,
    pub parity: usize,
    pub percentage: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FecFramePlan {
    pub blocks: Vec<FecBlockPlan>,
    pub skipped: bool,
}

impl FecFramePlan {
    pub fn total_packets(&self) -> usize {
        self.blocks.iter().map(|b| b.data + b.parity).sum()
    }
}

pub fn plan_fec_block(
    data: usize,
    percentage: u32,
    minimum_parity: usize,
) -> Option<FecBlockPlan> {
    if data == 0 || data > RS_MAX_SHARDS || percentage > 255 {
        return None;
    }
    if percentage == 0 {
        return Some(FecBlockPlan {
            data,
            parity: 0,
            percentage: 0,
        });
    }
    let mut ratio = percentage;
    let mut parity = (data * ratio as usize).div_ceil(100);
    if parity < minimum_parity {
        parity = minimum_parity;
        ratio = ((100 * parity).div_ceil(data)).min(255) as u32;
    }
    if parity > RS_MAX_PARITY || data + parity > RS_MAX_SHARDS {
        return None;
    }
    Some(FecBlockPlan {
        data,
        parity,
        percentage: ratio,
    })
}

pub fn plan_fec_frame(
    data_shards: usize,
    percentage: u32,
    minimum_parity: usize,
) -> Option<FecFramePlan> {
    if data_shards == 0 || data_shards > RS_MAX_BLOCKS * RS_MAX_SHARDS {
        return None;
    }
    if percentage > 0 {
        for count in 1..=RS_MAX_BLOCKS {
            if data_shards < count || data_shards > count * RS_MAX_SHARDS {
                continue;
            }
            let mut blocks = Vec::with_capacity(count);
            let mut valid = true;
            for i in 0..count {
                let block_data = data_shards / count + usize::from(i < data_shards % count);
                match plan_fec_block(block_data, percentage, minimum_parity) {
                    Some(b) => blocks.push(b),
                    None => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                return Some(FecFramePlan {
                    blocks,
                    skipped: false,
                });
            }
        }
    }
    let count = data_shards.div_ceil(RS_MAX_SHARDS).clamp(1, RS_MAX_BLOCKS);
    let mut blocks = Vec::with_capacity(count);
    for i in 0..count {
        let block_data = data_shards / count + usize::from(i < data_shards % count);
        blocks.push(FecBlockPlan {
            data: block_data,
            parity: 0,
            percentage: 0,
        });
    }
    Some(FecFramePlan {
        blocks,
        skipped: percentage > 0,
    })
}

/// Computes `P(Binomial(n, p) > k)` stably in log/linear space.
fn binomial_upper_tail(n: usize, k: usize, p: f64) -> f64 {
    if k >= n || p <= 0.0 {
        return 0.0;
    }
    if p >= 1.0 {
        return 1.0;
    }
    // Sum PMF for i = 0..=k using log-domain start and stable recurrence, then 1 - cdf.
    let q = 1.0 - p;
    let mut log_pmf = (n as f64) * q.ln();
    let mut cdf = log_pmf.exp();
    let log_ratio_base = (p / q).ln();
    for i in 0..k {
        log_pmf += ((n - i) as f64).ln() - ((i + 1) as f64).ln() + log_ratio_base;
        cdf += log_pmf.exp();
        if cdf >= 1.0 {
            return 0.0;
        }
    }
    (1.0 - cdf).clamp(0.0, 1.0)
}

/// Chooses the smallest FEC percentage `1..=max_pct` whose independent-loss union-bound
/// frame failure probability is `<= 0.001`.
pub fn select_fec_percentage(
    loss: f64,
    data_shards: usize,
    minimum_parity: usize,
    max_pct: u32,
) -> u32 {
    const FRAME_FAILURE_TARGET: f64 = 0.001;
    if loss <= 0.0 || data_shards == 0 || max_pct == 0 {
        return 0;
    }
    let loss = loss.clamp(0.0, 0.95);
    let mut best = 0u32;
    for ratio in 1..=max_pct.min(100) {
        let Some(frame) = plan_fec_frame(data_shards, ratio, minimum_parity) else {
            continue;
        };
        if frame.skipped {
            continue;
        }
        best = ratio;
        let per_block_target = FRAME_FAILURE_TARGET / frame.blocks.len().max(1) as f64;
        let sufficient = frame.blocks.iter().all(|b| {
            binomial_upper_tail(b.data + b.parity, b.parity, loss) <= per_block_target
        });
        if sufficient {
            return ratio;
        }
    }
    best
}

#[derive(Clone, Copy, Debug, Default)]
struct LossBucket {
    second: i64,
    data: u64,
    missing: u64,
}

#[derive(Clone, Debug)]
struct LossWindow {
    buckets: [LossBucket; 10],
}

impl Default for LossWindow {
    fn default() -> Self {
        Self {
            buckets: [LossBucket {
                second: -1,
                data: 0,
                missing: 0,
            }; 10],
        }
    }
}

impl LossWindow {
    const DURATION_MS: i64 = 10_000;

    fn record(&mut self, data: u32, missing: u32, now_ms: i64) {
        if now_ms < 0 || data == 0 {
            return;
        }
        let sec = now_ms / 1000;
        let slot = (sec as usize) % self.buckets.len();
        if self.buckets[slot].second != sec {
            self.buckets[slot] = LossBucket {
                second: sec,
                data: 0,
                missing: 0,
            };
        }
        self.buckets[slot].data = self.buckets[slot].data.saturating_add(data as u64);
        self.buckets[slot].missing = self
            .buckets[slot]
            .missing
            .saturating_add(missing.min(data) as u64);
    }

    fn estimate(&self, now_ms: i64) -> Option<f64> {
        if now_ms < 0 {
            return None;
        }
        let sec = now_ms / 1000;
        let mut worst: Option<f64> = None;
        for b in &self.buckets {
            if b.data > 0 && b.second >= 0 && b.second <= sec && sec - b.second < 10 {
                let rate = b.missing as f64 / b.data as f64;
                worst = Some(worst.map_or(rate, |prev| prev.max(rate)));
            }
        }
        worst
    }
}

/// Adaptive RS-FEC controller with premature-release exponential backoff (Sunshine model).
#[derive(Clone, Debug)]
pub struct AdaptiveFecController {
    enabled: bool,
    fallback_pct: u32,
    max_pct: u32,
    last_report_ms: i64,
    loss_window: LossWindow,
    clean_since_ms: i64,
    released_ms: i64,
    decay_at_ms: i64,
    release_delay_ms: i64,
    epoch_loss: f64,
    released_loss: f64,
}

impl Default for AdaptiveFecController {
    fn default() -> Self {
        Self::new(false, 12, FEC_DEFAULT_MAX_PERCENT)
    }
}

impl AdaptiveFecController {
    const FEEDBACK_TIMEOUT_MS: i64 = 4_000;
    const PREMATURE_RELEASE_MS: i64 = 4_000;
    const RELEASE_BACKOFF_MAX_MS: i64 = 160_000;

    pub fn new(enabled: bool, fallback_pct: u32, max_pct: u32) -> Self {
        Self {
            enabled,
            fallback_pct: fallback_pct.min(100),
            max_pct: max_pct.min(100),
            last_report_ms: -1,
            loss_window: LossWindow::default(),
            clean_since_ms: -1,
            released_ms: -1,
            decay_at_ms: -1,
            release_delay_ms: 0,
            epoch_loss: 0.0,
            released_loss: 0.0,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Feeds one 1-second telemetry loss observation (`raw_loss_ppm`, `repaired_loss_ppm`,
    /// `application_drop_ppm`). Using `max(raw, repaired, drop)` guarantees parity-absorbed
    /// loss still reflects underlying link loss when transport counters are available.
    pub fn record_telemetry_ppm(
        &mut self,
        raw_loss_ppm: u32,
        repaired_loss_ppm: u32,
        application_drop_ppm: u32,
        now_ms: i64,
    ) {
        if now_ms < 0 {
            return;
        }
        let worst_ppm = raw_loss_ppm
            .max(repaired_loss_ppm)
            .max(application_drop_ppm)
            .min(1_000_000);
        // Scale to 1000-unit virtual packets so fractional ppm retains 0.1% precision.
        let data = 1_000u32;
        let missing = (worst_ppm + 500) / 1_000;
        self.record_packets(data, missing.min(data), now_ms);
    }

    pub fn record_packets(&mut self, data: u32, missing: u32, now_ms: i64) {
        if data == 0 || now_ms < 0 {
            return;
        }
        if self.last_report_ms >= 0 && now_ms < self.last_report_ms {
            return;
        }
        if self.last_report_ms >= 0 && now_ms - self.last_report_ms > Self::FEEDBACK_TIMEOUT_MS {
            self.loss_window = LossWindow::default();
            self.clean_since_ms = -1;
            self.released_ms = -1;
        }
        self.loss_window.record(data, missing.min(data), now_ms);
        self.last_report_ms = now_ms;
    }

    /// Computes the target RS-FEC percentage for a frame of `data_shards` fragments.
    pub fn percentage(&mut self, data_shards: usize, minimum_parity: usize, now_ms: i64) -> u32 {
        if !self.enabled || data_shards == 0 {
            return 0;
        }
        let fresh = self.last_report_ms >= 0
            && now_ms >= self.last_report_ms
            && now_ms - self.last_report_ms <= Self::FEEDBACK_TIMEOUT_MS;
        if !fresh {
            return self.fallback_pct;
        }
        let Some(estimate) = self.loss_window.estimate(now_ms) else {
            return self.fallback_pct;
        };

        let loss = if estimate > 0.0 {
            if self.released_ms >= 0 {
                if now_ms - self.released_ms <= Self::PREMATURE_RELEASE_MS {
                    self.release_delay_ms = if self.release_delay_ms > 0 {
                        (self.release_delay_ms * 2).min(Self::RELEASE_BACKOFF_MAX_MS)
                    } else {
                        LossWindow::DURATION_MS
                    };
                    self.epoch_loss = estimate.max(self.released_loss);
                } else {
                    self.epoch_loss = estimate;
                }
                self.released_ms = -1;
            } else {
                // While protected, follow loss upward only; falling data-shard loss may only
                // reflect parity absorbing packet loss rather than link recovery.
                self.epoch_loss = self.epoch_loss.max(estimate);
            }
            self.clean_since_ms = -1;
            self.epoch_loss
        } else if self.released_ms >= 0 {
            if self.release_delay_ms > 0 && now_ms >= self.decay_at_ms {
                self.release_delay_ms /= 2;
                self.decay_at_ms = now_ms + self.release_delay_ms + LossWindow::DURATION_MS;
            }
            return 0;
        } else {
            if self.epoch_loss <= 0.0 {
                return 0;
            }
            if self.clean_since_ms < 0 {
                self.clean_since_ms = now_ms;
            }
            if now_ms - self.clean_since_ms < self.release_delay_ms {
                self.epoch_loss
            } else {
                self.released_ms = now_ms;
                self.released_loss = self.epoch_loss;
                self.decay_at_ms = now_ms + self.release_delay_ms + LossWindow::DURATION_MS;
                return 0;
            }
        };

        select_fec_percentage(loss, data_shards, minimum_parity, self.max_pct)
    }

    pub fn release_delay_ms(&self) -> i64 {
        self.release_delay_ms
    }
}

// ---------------------------------------------------------------------------
// Bitrate Budget Conservation (Sunshine `bitrate.cpp` port)
// ---------------------------------------------------------------------------

/// Conserves total wire bandwidth when adding FEC parity:
/// `encoder_kbps = video_budget_kbps * 100 / (100 + fec_pct)`.
#[inline]
pub fn encoder_bitrate_for_fec(video_budget_kbps: u32, fec_percentage: u32) -> u32 {
    let denom = 100u64 + fec_percentage.min(255) as u64;
    ((video_budget_kbps as u64 * 100) / denom).max(1) as u32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitrateAllocation {
    pub total_kbps: u32,
    pub encoder_kbps: u32,
    pub fec_percentage: u32,
}

/// Coordinates encoder bitrate reduction with FEC parity increases so total link bitrate
/// stays bounded and small per-frame FEC fluctuations do not trigger encoder reconfigs.
#[derive(Clone, Debug)]
pub struct BitrateBudget {
    requested_total_kbps: u32,
    audio_kbps: u32,
    overhead_kbps: u32,
    requested_fec: u32,
    window_fec: u32,
    window_ms: i64,
    applied: BitrateAllocation,
}

impl BitrateBudget {
    const UPDATE_INTERVAL_MS: i64 = 1_000;

    pub fn new(total_kbps: u32, audio_kbps: u32, overhead_kbps: u32, initial_fec: u32) -> Self {
        let total = total_kbps.max(1);
        let fec = initial_fec.min(100);
        let mut budget = Self {
            requested_total_kbps: total,
            audio_kbps,
            overhead_kbps,
            requested_fec: fec,
            window_fec: fec,
            window_ms: -1,
            applied: BitrateAllocation {
                total_kbps: total,
                encoder_kbps: total,
                fec_percentage: fec,
            },
        };
        budget.applied = budget.allocate();
        budget
    }

    pub fn allocate(&self) -> BitrateAllocation {
        let video_budget = self
            .requested_total_kbps
            .saturating_sub(self.audio_kbps.min(self.requested_total_kbps / 5));
        let video_budget = video_budget
            .saturating_sub(self.overhead_kbps.min(video_budget / 10))
            .max(1);
        BitrateAllocation {
            total_kbps: self.requested_total_kbps,
            encoder_kbps: encoder_bitrate_for_fec(video_budget, self.requested_fec),
            fec_percentage: self.requested_fec,
        }
    }

    pub fn set_total_kbps(&mut self, total_kbps: u32) {
        self.requested_total_kbps = total_kbps.max(1);
    }

    pub fn observe_fec(&mut self, percentage: u32, now_ms: i64) {
        if now_ms < 0 {
            return;
        }
        let percentage = percentage.min(100);
        if self.window_ms >= 0 && now_ms < self.window_ms {
            return;
        }
        // Immediate arming when transitioning from 0% to >0% protection.
        let arming = self.requested_fec == 0 && percentage > 0;
        if self.window_ms < 0 || arming {
            self.window_ms = now_ms;
            self.window_fec = percentage;
            if arming {
                self.requested_fec = percentage;
            }
            return;
        }
        if now_ms - self.window_ms >= Self::UPDATE_INTERVAL_MS {
            self.requested_fec = self.window_fec;
            self.window_ms = now_ms;
            self.window_fec = percentage;
        } else {
            self.window_fec = self.window_fec.max(percentage);
        }
    }

    /// Returns a new allocation when the change is significant enough to reconfigure the encoder.
    pub fn pending(&self) -> Option<BitrateAllocation> {
        let next = self.allocate();
        if next == self.applied {
            return None;
        }
        if next.total_kbps == self.applied.total_kbps
            && next.fec_percentage != 0
            && self.applied.fec_percentage != 0
        {
            let applied = self.applied.fec_percentage as i32;
            let delta = next.fec_percentage as i32 - applied;
            let min_raise = 5.max((applied + 4) / 5);
            if (delta > 0 && delta < min_raise) || (delta < 0 && delta > -2) {
                return None;
            }
        }
        Some(next)
    }

    pub fn commit(&mut self, allocation: BitrateAllocation) {
        self.applied = allocation;
    }

    pub fn applied(&self) -> BitrateAllocation {
        self.applied
    }
}

// ---------------------------------------------------------------------------
// Intra-Frame Video Pacer (Sunshine `video_pacing.h` port)
// ---------------------------------------------------------------------------

#[inline]
pub fn video_pacing_rate_bps(measured_kbps: u32, configured_kbps: u32) -> u64 {
    if measured_kbps > configured_kbps && measured_kbps > 0 {
        return measured_kbps as u64 * 1000;
    }
    if configured_kbps == 0 {
        return 0;
    }
    configured_kbps as u64 * 1000 * VIDEO_PACING_HEADROOM_PERCENT / 100
}

#[inline]
pub fn video_pacing_frame_rate_bps(
    sustained_bps: u64,
    wire_bytes: usize,
    frame_interval: Duration,
) -> u64 {
    if sustained_bps == 0 || frame_interval.is_zero() {
        return 0;
    }
    let budget_secs =
        frame_interval.as_secs_f64() * (VIDEO_PACING_FRAME_SHARE_PERCENT as f64 / 100.0);
    if budget_secs <= 0.0 {
        return sustained_bps;
    }
    let needed = (wire_bytes as f64 * 8.0 / budget_secs).round() as u64;
    sustained_bps.max(needed)
}

#[inline]
pub fn video_packet_slot(packet_index: usize, packet_bytes: usize, rate_bps: u64) -> Duration {
    if rate_bps == 0 || packet_bytes == 0 || packet_index == 0 {
        return Duration::ZERO;
    }
    let bits_ns = (packet_index as u128)
        .saturating_mul(packet_bytes as u128)
        .saturating_mul(8_000_000_000u128);
    let ns = (bits_ns / rate_bps as u128).min(u64::MAX as u128) as u64;
    Duration::from_nanos(ns)
}

#[derive(Clone, Copy, Debug)]
pub struct PacedFrame {
    pub paced: bool,
    pub start: Instant,
    pub rate_bps: u64,
    pub interval: Duration,
    pub batch_packets: usize,
}

/// Spreads large video frames over at most 50% of one capture interval in sub-64 KiB
/// batches, and immediately disables pacing whenever another frame is already waiting.
#[derive(Clone, Debug)]
pub struct VideoPacer {
    next_frame_start: Instant,
    burst_threshold_bytes: usize,
}

impl Default for VideoPacer {
    fn default() -> Self {
        Self::new(Instant::now(), 16 * 1024)
    }
}

impl VideoPacer {
    pub fn new(now: Instant, burst_threshold_bytes: usize) -> Self {
        Self {
            next_frame_start: now,
            burst_threshold_bytes,
        }
    }

    pub fn begin_frame(
        &self,
        now: Instant,
        frame_waiting: bool,
        wire_bytes: usize,
        packet_bytes: usize,
        sustained_bps: u64,
        frame_interval: Duration,
    ) -> PacedFrame {
        let rate_bps = video_pacing_frame_rate_bps(sustained_bps, wire_bytes, frame_interval);
        let large_enough = self.burst_threshold_bytes > 0 && wire_bytes >= self.burst_threshold_bytes;
        let paced = large_enough && !frame_waiting && rate_bps > 0;
        let start = if paced {
            self.next_frame_start.max(now)
        } else {
            now
        };
        let batch_packets = if packet_bytes > 0 {
            (WINDOWS_MAX_UDP_BATCH_BYTES / packet_bytes).clamp(1, 32)
        } else {
            16
        };
        PacedFrame {
            paced,
            start,
            rate_bps,
            interval: frame_interval,
            batch_packets,
        }
    }

    pub fn due(&self, frame: &PacedFrame, packets_sent: usize, packet_bytes: usize) -> Instant {
        frame.start + video_packet_slot(packets_sent, packet_bytes, frame.rate_bps)
    }

    pub fn end_frame(
        &mut self,
        frame: &PacedFrame,
        packets_sent: usize,
        packet_bytes: usize,
        now: Instant,
    ) {
        if !frame.paced {
            self.next_frame_start = now;
            return;
        }
        let end = frame.start + video_packet_slot(packets_sent, packet_bytes, frame.rate_bps);
        let max_end = frame.start + frame.interval;
        self.next_frame_start = end.min(max_end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rs_recovers_multiple_arbitrary_erasures_including_short_tail() {
        let shard_len = 1160;
        let mut owned: Vec<Vec<u8>> = (0..12)
            .map(|i| {
                let len = if i == 11 { 437 } else { shard_len };
                (0..len).map(|b| ((i * 37 + b * 13) & 0xff) as u8).collect()
            })
            .collect();
        let refs: Vec<&[u8]> = owned.iter().map(|v| v.as_slice()).collect();
        let parities = rs_encode_block(&refs, 4, shard_len).expect("encode");
        assert_eq!(parities.len(), 4);

        // Drop 4 arbitrary shards (including first and short final shard).
        let dropped = [0usize, 3, 7, 11];
        let present: Vec<(usize, &[u8])> = refs
            .iter()
            .enumerate()
            .filter(|(idx, _)| !dropped.contains(idx))
            .map(|(idx, s)| (idx, *s))
            .collect();
        let avail_parities: Vec<(usize, &[u8])> = parities
            .iter()
            .enumerate()
            .map(|(idx, p)| (idx, p.as_slice()))
            .collect();

        let recovered =
            rs_reconstruct_block(12, &present, &dropped, &avail_parities, shard_len)
                .expect("reconstruct");
        assert_eq!(recovered.len(), 4);
        for (idx, mut bytes) in recovered {
            bytes.truncate(owned[idx].len());
            assert_eq!(bytes, owned[idx], "mismatch on shard {idx}");
        }
        owned.clear();
    }

    #[test]
    fn adaptive_fec_binomial_selection_and_premature_release_backoff() {
        let pct_zero = select_fec_percentage(0.0, 20, 1, 50);
        assert_eq!(pct_zero, 0);
        let pct_2 = select_fec_percentage(0.02, 20, 1, 50);
        let pct_10 = select_fec_percentage(0.10, 20, 1, 50);
        assert!(pct_2 > 0 && pct_2 < pct_10 && pct_10 <= 50);

        let mut ctl = AdaptiveFecController::new(true, 10, 50);
        // Observe 5% loss at t=1000ms.
        ctl.record_packets(1000, 50, 1_000);
        let armed = ctl.percentage(20, 1, 1_000);
        assert!(armed >= 20, "expected strong FEC for 5% loss, got {armed}");

        // Clean reports for 11 seconds expire the 10s loss window and release protection.
        for sec in 2..=12 {
            ctl.record_packets(1000, 0, sec * 1_000);
        }
        assert_eq!(ctl.percentage(20, 1, 12_000), 0);

        // Loss returns 2 seconds after release (<= 4s premature threshold) -> 10s extra hold.
        ctl.record_packets(1000, 20, 14_000);
        let rearmed = ctl.percentage(20, 1, 14_000);
        assert_eq!(rearmed, armed, "premature release should re-arm at released strength");
        assert_eq!(ctl.release_delay_ms(), 10_000);

        // After 10s clean window expires, protection must STILL be held for extra 10s delay.
        for sec in 15..=25 {
            ctl.record_packets(1000, 0, sec * 1_000);
        }
        assert!(ctl.percentage(20, 1, 25_000) > 0);
    }

    #[test]
    fn bitrate_budget_conserves_total_wire_rate_and_debounces_small_fec_jitter() {
        let mut budget = BitrateBudget::new(20_000, 128, 200, 0);
        let initial = budget.applied();
        assert_eq!(initial.fec_percentage, 0);
        // Arm immediately on 0 -> 20%.
        budget.observe_fec(20, 1_000);
        let armed = budget.pending().expect("immediate arming");
        assert_eq!(armed.fec_percentage, 20);
        assert!(armed.encoder_kbps < initial.encoder_kbps);
        // Wire rate (encoder * 1.20) must stay <= video budget.
        assert!((armed.encoder_kbps as u64 * 120) / 100 <= 20_000);
        budget.commit(armed);

        // Small +2% jitter (20 -> 22%) should be debounced (< max(5, 20/5)=5).
        budget.observe_fec(22, 1_500);
        budget.observe_fec(22, 2_500);
        assert!(budget.pending().is_none());
    }

    #[test]
    fn video_pacer_caps_frame_to_half_interval_and_bypasses_when_waiting() {
        let start = Instant::now();
        let pacer = VideoPacer::new(start, 16 * 1024);
        let interval = Duration::from_millis(16); // ~60fps
        let frame = pacer.begin_frame(start, false, 120_000, 1200, 20_000_000, interval);
        assert!(frame.paced);
        let last_slot = video_packet_slot(100, 1200, frame.rate_bps);
        assert!(last_slot <= Duration::from_millis(9), "last slot was {last_slot:?}");

        // If a newer frame is already waiting, pacing must disable immediately (zero queue).
        let waiting = pacer.begin_frame(start, true, 120_000, 1200, 20_000_000, interval);
        assert!(!waiting.paced);
    }
}
