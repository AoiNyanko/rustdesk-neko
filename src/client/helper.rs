use base::message_proto::{Message, VoiceCallRequest, VoiceCallResponse};
use hbb_common::get_time;
use scrap::CodecFormat;
use std::collections::HashMap;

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
