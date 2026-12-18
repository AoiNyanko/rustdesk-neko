use base::message_proto::{Message, VoiceCallRequest, VoiceCallResponse};
use hbb_common::get_time;
use scrap::CodecFormat;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, Default, Clone, Copy)]
struct VideoPipelineWindow {
    elapsed_ms: u64,
    received_frames: u32,
    decoded_frames: u32,
    rendered_frames: u32,
    decode_time_us: u64,
    render_time_us: u64,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct VideoPipelineSnapshot {
    pub window_received_frames: u32,
    pub received_fps_x10: u32,
    pub decoded_fps_x10: u32,
    pub rendered_fps_x10: u32,
    pub decode_time_x10_ms: Option<u32>,
    pub render_time_x10_ms: Option<u32>,
}

/// Rolling two-window (1s + 1s) client video pipeline stats tracker modeled after
/// Moonlight's decoupled Rx / De / Rd counters and microsecond Decode / Render timers.
#[derive(Debug, Default)]
pub struct VideoPipelineTracker {
    prev: VideoPipelineWindow,
    curr: VideoPipelineWindow,
}

impl VideoPipelineTracker {
    #[inline]
    pub fn record_received(&mut self) {
        self.curr.received_frames = self.curr.received_frames.saturating_add(1);
    }

    #[inline]
    pub fn record_decode_and_render(&mut self, decode: Duration, render: Duration) {
        self.curr.decoded_frames = self.curr.decoded_frames.saturating_add(1);
        self.curr.rendered_frames = self.curr.rendered_frames.saturating_add(1);
        self.curr.decode_time_us = self
            .curr
            .decode_time_us
            .saturating_add(decode.as_micros().min(u64::MAX as u128) as u64);
        self.curr.render_time_us = self
            .curr
            .render_time_us
            .saturating_add(render.as_micros().min(u64::MAX as u128) as u64);
    }

    pub fn snapshot_and_roll(&mut self, elapsed_ms: u128) -> VideoPipelineSnapshot {
        let mut curr = self.curr;
        curr.elapsed_ms = elapsed_ms.min(u64::MAX as u128) as u64;
        let total_ms = self.prev.elapsed_ms.saturating_add(curr.elapsed_ms);
        let received = self
            .prev
            .received_frames
            .saturating_add(curr.received_frames);
        let decoded = self.prev.decoded_frames.saturating_add(curr.decoded_frames);
        let rendered = self
            .prev
            .rendered_frames
            .saturating_add(curr.rendered_frames);
        let decode_us = self.prev.decode_time_us.saturating_add(curr.decode_time_us);
        let render_us = self.prev.render_time_us.saturating_add(curr.render_time_us);

        let fps_x10 = |frames: u32| -> u32 {
            if total_ms == 0 {
                0
            } else {
                ((frames as u128 * 10_000 + (total_ms as u128 / 2)) / total_ms as u128)
                    .min(u32::MAX as u128) as u32
            }
        };
        let avg_x10_ms = |total_us: u64, count: u32| -> Option<u32> {
            if count == 0 {
                None
            } else {
                let avg_us = total_us / count as u64;
                Some(((avg_us.saturating_add(50)) / 100).min(u32::MAX as u64) as u32)
            }
        };

        let snapshot = VideoPipelineSnapshot {
            window_received_frames: curr.received_frames,
            received_fps_x10: fps_x10(received),
            decoded_fps_x10: fps_x10(decoded),
            rendered_fps_x10: fps_x10(rendered),
            decode_time_x10_ms: avg_x10_ms(decode_us, decoded),
            render_time_x10_ms: avg_x10_ms(render_us, rendered),
        };

        self.prev = curr;
        self.curr = VideoPipelineWindow::default();
        snapshot
    }
}

#[derive(Debug, Default)]
pub struct QualityStatus {
    pub speed: Option<String>,
    pub fps: HashMap<usize, i32>,
    pub delay: Option<i32>,
    pub target_bitrate: Option<i32>,
    pub reference_bitrate_kbps: Option<u32>,
    pub adaptive_bitrate_kbps: Option<u32>,
    pub budget_source: Option<String>,
    pub rate_control: Option<String>,
    pub codec_format: Option<CodecFormat>,
    pub chroma: Option<String>,
    pub loss: Option<f64>,
    pub transport: Option<String>,
    pub direct: Option<bool>,
    pub ipv6: Option<bool>,
    pub frame_id: Option<u64>,
    pub desktop_size: Option<(i32, i32)>,
    pub encoded_size: Option<(i32, i32)>,
    pub target_fps: Option<u32>,
    pub encoded_fps: Option<u32>,
    pub rendered_fps: Option<u32>,
    pub received_fps_x10: Option<u32>,
    pub decoded_fps_x10: Option<u32>,
    pub rendered_fps_x10: Option<u32>,
    pub encode_time_x10_ms: Option<u32>,
    pub decode_time_x10_ms: Option<u32>,
    pub render_time_x10_ms: Option<u32>,
    pub actual_bitrate_kbps: Option<u32>,
    pub rtt_ms: Option<u32>,
    pub jitter_ms: Option<u32>,
    pub queue_frames: Option<u32>,
    pub repaired_loss_ppm: Option<u32>,
    pub application_drop_ppm: Option<u32>,
    pub transport_epoch: Option<u32>,
    pub generation: Option<i64>,
    pub quality_ratio_x1000: Option<u32>,
    pub udp_relay_sent_datagrams: Option<u64>,
    pub udp_relay_received_datagrams: Option<u64>,
    pub udp_relay_sent_bytes: Option<u64>,
    pub udp_relay_received_bytes: Option<u64>,
    pub udp_relay_dropped_datagrams: Option<u64>,
}

#[inline]
pub fn new_voice_call_request(is_connect: bool) -> Message {
    let mut req = VoiceCallRequest::new();
    req.is_connect = is_connect;
    req.req_timestamp = get_time();
    let mut msg = Message::new();
    msg.set_voice_call_request(req);
    msg
}

#[inline]
pub fn new_voice_call_response(request_timestamp: i64, accepted: bool) -> Message {
    let mut resp = VoiceCallResponse::new();
    resp.accepted = accepted;
    resp.req_timestamp = request_timestamp;
    resp.ack_timestamp = get_time();
    let mut msg = Message::new();
    msg.set_voice_call_response(resp);
    msg
}

#[cfg(test)]
mod tests {
    use super::VideoPipelineTracker;
    use std::time::Duration;

    #[test]
    fn pipeline_tracker_rolls_two_windows_and_separates_decode_render() {
        let mut tracker = VideoPipelineTracker::default();
        for _ in 0..60 {
            tracker.record_received();
            tracker.record_decode_and_render(
                Duration::from_micros(700),
                Duration::from_micros(400),
            );
        }
        let s1 = tracker.snapshot_and_roll(1000);
        assert_eq!(s1.window_received_frames, 60);
        assert_eq!(s1.received_fps_x10, 600);
        assert_eq!(s1.decoded_fps_x10, 600);
        assert_eq!(s1.rendered_fps_x10, 600);
        assert_eq!(s1.decode_time_x10_ms, Some(7));
        assert_eq!(s1.render_time_x10_ms, Some(4));

        // Second 1s window: 40 received, 30 decoded+rendered at 1.3ms decode / 0.6ms render.
        for _ in 0..40 {
            tracker.record_received();
        }
        for _ in 0..30 {
            tracker.record_decode_and_render(
                Duration::from_micros(1300),
                Duration::from_micros(600),
            );
        }
        let s2 = tracker.snapshot_and_roll(1000);
        assert_eq!(s2.window_received_frames, 40);
        // Rolling 2s average: 100/2s = 50.0 Rx, 90/2s = 45.0 De/Rd.
        assert_eq!(s2.received_fps_x10, 500);
        assert_eq!(s2.decoded_fps_x10, 450);
        assert_eq!(s2.rendered_fps_x10, 450);
        // Weighted average: (60*700 + 30*1300)/90 = 900us -> 0.9ms, (60*400 + 30*600)/90 = 466us -> 0.5ms.
        assert_eq!(s2.decode_time_x10_ms, Some(9));
        assert_eq!(s2.render_time_x10_ms, Some(5));
    }
}
