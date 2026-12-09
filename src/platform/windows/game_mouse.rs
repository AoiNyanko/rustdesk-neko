use super::{
    external_input_pipe::{ExternalInputPipe, ExternalPipeProbe, DEFAULT_UUYC_INPUT_PIPE},
    gvinput_device::{GvInputDevice, ProbeResult, MAX_HID_KEYBOARD_USAGE},
    zako_vmouse::{
        bundled_zako_driver_version, installed_zako_driver_version,
        precision_touchpad_leave_on_with_mouse, ZakoProbeResult, ZakoVirtualMouse,
    },
};
use crate::common::input::*;
use base::{
    config::keys::{
        OPTION_ENABLE_KEYBOARD, OPTION_EXTERNAL_INPUT_PIPE, OPTION_VIRTUAL_KEYBOARD_BACKEND,
        OPTION_VIRTUAL_MOUSE_BACKEND,
    },
    message_proto::{key_event, ControlKey, KeyEvent, KeyboardMode, MouseEvent},
};
use hbb_common::config::Config;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use winapi::um::winuser::{GetKeyState, VK_CAPITAL, VK_NUMLOCK};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HidKey {
    Modifier(u8),
    Usage(u8),
}

const HID_MOD_LCTRL: u8 = 0x01;
const HID_MOD_LSHIFT: u8 = 0x02;
const HID_MOD_LALT: u8 = 0x04;
const HID_MOD_LGUI: u8 = 0x08;
const HID_MOD_RCTRL: u8 = 0x10;
const HID_MOD_RSHIFT: u8 = 0x20;
const HID_MOD_RALT: u8 = 0x40;
const HID_MOD_RGUI: u8 = 0x80;

fn modifier_bit_to_hid_usage(bit: u8) -> u8 {
    match bit {
        HID_MOD_LCTRL => 0xE0,
        HID_MOD_LSHIFT => 0xE1,
        HID_MOD_LALT => 0xE2,
        HID_MOD_LGUI => 0xE3,
        HID_MOD_RCTRL => 0xE4,
        HID_MOD_RSHIFT => 0xE5,
        HID_MOD_RALT => 0xE6,
        HID_MOD_RGUI => 0xE7,
        _ => 0,
    }
}

pub(crate) fn rdev_key_to_hid(key: rdev::Key) -> Option<HidKey> {
    use rdev::Key;
    match key {
        Key::ControlLeft => Some(HidKey::Modifier(HID_MOD_LCTRL)),
        Key::ShiftLeft => Some(HidKey::Modifier(HID_MOD_LSHIFT)),
        Key::Alt => Some(HidKey::Modifier(HID_MOD_LALT)),
        Key::MetaLeft => Some(HidKey::Modifier(HID_MOD_LGUI)),
        Key::ControlRight => Some(HidKey::Modifier(HID_MOD_RCTRL)),
        Key::ShiftRight => Some(HidKey::Modifier(HID_MOD_RSHIFT)),
        Key::AltGr => Some(HidKey::Modifier(HID_MOD_RALT)),
        Key::MetaRight => Some(HidKey::Modifier(HID_MOD_RGUI)),

        Key::KeyA => Some(HidKey::Usage(0x04)),
        Key::KeyB => Some(HidKey::Usage(0x05)),
        Key::KeyC => Some(HidKey::Usage(0x06)),
        Key::KeyD => Some(HidKey::Usage(0x07)),
        Key::KeyE => Some(HidKey::Usage(0x08)),
        Key::KeyF => Some(HidKey::Usage(0x09)),
        Key::KeyG => Some(HidKey::Usage(0x0A)),
        Key::KeyH => Some(HidKey::Usage(0x0B)),
        Key::KeyI => Some(HidKey::Usage(0x0C)),
        Key::KeyJ => Some(HidKey::Usage(0x0D)),
        Key::KeyK => Some(HidKey::Usage(0x0E)),
        Key::KeyL => Some(HidKey::Usage(0x0F)),
        Key::KeyM => Some(HidKey::Usage(0x10)),
        Key::KeyN => Some(HidKey::Usage(0x11)),
        Key::KeyO => Some(HidKey::Usage(0x12)),
        Key::KeyP => Some(HidKey::Usage(0x13)),
        Key::KeyQ => Some(HidKey::Usage(0x14)),
        Key::KeyR => Some(HidKey::Usage(0x15)),
        Key::KeyS => Some(HidKey::Usage(0x16)),
        Key::KeyT => Some(HidKey::Usage(0x17)),
        Key::KeyU => Some(HidKey::Usage(0x18)),
        Key::KeyV => Some(HidKey::Usage(0x19)),
        Key::KeyW => Some(HidKey::Usage(0x1A)),
        Key::KeyX => Some(HidKey::Usage(0x1B)),
        Key::KeyY => Some(HidKey::Usage(0x1C)),
        Key::KeyZ => Some(HidKey::Usage(0x1D)),

        Key::Num1 => Some(HidKey::Usage(0x1E)),
        Key::Num2 => Some(HidKey::Usage(0x1F)),
        Key::Num3 => Some(HidKey::Usage(0x20)),
        Key::Num4 => Some(HidKey::Usage(0x21)),
        Key::Num5 => Some(HidKey::Usage(0x22)),
        Key::Num6 => Some(HidKey::Usage(0x23)),
        Key::Num7 => Some(HidKey::Usage(0x24)),
        Key::Num8 => Some(HidKey::Usage(0x25)),
        Key::Num9 => Some(HidKey::Usage(0x26)),
        Key::Num0 => Some(HidKey::Usage(0x27)),

        Key::Return => Some(HidKey::Usage(0x28)),
        Key::Escape => Some(HidKey::Usage(0x29)),
        Key::Backspace => Some(HidKey::Usage(0x2A)),
        Key::Tab => Some(HidKey::Usage(0x2B)),
        Key::Space => Some(HidKey::Usage(0x2C)),
        Key::Minus => Some(HidKey::Usage(0x2D)),
        Key::Equal => Some(HidKey::Usage(0x2E)),
        Key::LeftBracket => Some(HidKey::Usage(0x2F)),
        Key::RightBracket => Some(HidKey::Usage(0x30)),
        Key::BackSlash => Some(HidKey::Usage(0x31)),
        Key::SemiColon => Some(HidKey::Usage(0x33)),
        Key::Quote => Some(HidKey::Usage(0x34)),
        Key::BackQuote => Some(HidKey::Usage(0x35)),
        Key::Comma => Some(HidKey::Usage(0x36)),
        Key::Dot => Some(HidKey::Usage(0x37)),
        Key::Slash => Some(HidKey::Usage(0x38)),
        Key::CapsLock => Some(HidKey::Usage(0x39)),

        Key::F1 => Some(HidKey::Usage(0x3A)),
        Key::F2 => Some(HidKey::Usage(0x3B)),
        Key::F3 => Some(HidKey::Usage(0x3C)),
        Key::F4 => Some(HidKey::Usage(0x3D)),
        Key::F5 => Some(HidKey::Usage(0x3E)),
        Key::F6 => Some(HidKey::Usage(0x3F)),
        Key::F7 => Some(HidKey::Usage(0x40)),
        Key::F8 => Some(HidKey::Usage(0x41)),
        Key::F9 => Some(HidKey::Usage(0x42)),
        Key::F10 => Some(HidKey::Usage(0x43)),
        Key::F11 => Some(HidKey::Usage(0x44)),
        Key::F12 => Some(HidKey::Usage(0x45)),

        Key::PrintScreen => Some(HidKey::Usage(0x46)),
        Key::ScrollLock => Some(HidKey::Usage(0x47)),
        Key::Pause => Some(HidKey::Usage(0x48)),
        Key::Insert => Some(HidKey::Usage(0x49)),
        Key::Home => Some(HidKey::Usage(0x4A)),
        Key::PageUp => Some(HidKey::Usage(0x4B)),
        Key::Delete => Some(HidKey::Usage(0x4C)),
        Key::End => Some(HidKey::Usage(0x4D)),
        Key::PageDown => Some(HidKey::Usage(0x4E)),
        Key::RightArrow => Some(HidKey::Usage(0x4F)),
        Key::LeftArrow => Some(HidKey::Usage(0x50)),
        Key::DownArrow => Some(HidKey::Usage(0x51)),
        Key::UpArrow => Some(HidKey::Usage(0x52)),

        Key::NumLock => Some(HidKey::Usage(0x53)),
        Key::KpDivide => Some(HidKey::Usage(0x54)),
        Key::KpMultiply => Some(HidKey::Usage(0x55)),
        Key::KpMinus => Some(HidKey::Usage(0x56)),
        Key::KpPlus => Some(HidKey::Usage(0x57)),
        Key::KpReturn => Some(HidKey::Usage(0x58)),
        Key::Kp1 => Some(HidKey::Usage(0x59)),
        Key::Kp2 => Some(HidKey::Usage(0x5A)),
        Key::Kp3 => Some(HidKey::Usage(0x5B)),
        Key::Kp4 => Some(HidKey::Usage(0x5C)),
        Key::Kp5 => Some(HidKey::Usage(0x5D)),
        Key::Kp6 => Some(HidKey::Usage(0x5E)),
        Key::Kp7 => Some(HidKey::Usage(0x5F)),
        Key::Kp8 => Some(HidKey::Usage(0x60)),
        Key::Kp9 => Some(HidKey::Usage(0x61)),
        Key::Kp0 => Some(HidKey::Usage(0x62)),
        Key::KpDecimal => Some(HidKey::Usage(0x63)),
        Key::IntlBackslash => Some(HidKey::Usage(0x64)),
        Key::Apps => Some(HidKey::Usage(0x65)),
        Key::KpEqual => Some(HidKey::Usage(0x67)),
        Key::F13 => Some(HidKey::Usage(0x68)),
        Key::F14 => Some(HidKey::Usage(0x69)),
        Key::F15 => Some(HidKey::Usage(0x6A)),
        Key::F16 => Some(HidKey::Usage(0x6B)),
        Key::F17 => Some(HidKey::Usage(0x6C)),
        Key::F18 => Some(HidKey::Usage(0x6D)),
        Key::F19 => Some(HidKey::Usage(0x6E)),
        Key::F20 => Some(HidKey::Usage(0x6F)),
        Key::F21 => Some(HidKey::Usage(0x70)),
        Key::F22 => Some(HidKey::Usage(0x71)),
        Key::F23 => Some(HidKey::Usage(0x72)),
        Key::F24 => Some(HidKey::Usage(0x73)),
        _ => None,
    }
}

fn control_key_to_hid(ck: ControlKey) -> Option<HidKey> {
    match ck {
        ControlKey::Control => Some(HidKey::Modifier(HID_MOD_LCTRL)),
        ControlKey::Shift => Some(HidKey::Modifier(HID_MOD_LSHIFT)),
        ControlKey::Alt => Some(HidKey::Modifier(HID_MOD_LALT)),
        ControlKey::Meta => Some(HidKey::Modifier(HID_MOD_LGUI)),
        ControlKey::RControl => Some(HidKey::Modifier(HID_MOD_RCTRL)),
        ControlKey::RShift => Some(HidKey::Modifier(HID_MOD_RSHIFT)),
        ControlKey::RAlt => Some(HidKey::Modifier(HID_MOD_RALT)),
        ControlKey::RWin => Some(HidKey::Modifier(HID_MOD_RGUI)),

        ControlKey::Return => Some(HidKey::Usage(0x28)),
        ControlKey::Escape => Some(HidKey::Usage(0x29)),
        ControlKey::Backspace => Some(HidKey::Usage(0x2A)),
        ControlKey::Tab => Some(HidKey::Usage(0x2B)),
        ControlKey::Space => Some(HidKey::Usage(0x2C)),
        ControlKey::CapsLock => Some(HidKey::Usage(0x39)),
        ControlKey::F1 => Some(HidKey::Usage(0x3A)),
        ControlKey::F2 => Some(HidKey::Usage(0x3B)),
        ControlKey::F3 => Some(HidKey::Usage(0x3C)),
        ControlKey::F4 => Some(HidKey::Usage(0x3D)),
        ControlKey::F5 => Some(HidKey::Usage(0x3E)),
        ControlKey::F6 => Some(HidKey::Usage(0x3F)),
        ControlKey::F7 => Some(HidKey::Usage(0x40)),
        ControlKey::F8 => Some(HidKey::Usage(0x41)),
        ControlKey::F9 => Some(HidKey::Usage(0x42)),
        ControlKey::F10 => Some(HidKey::Usage(0x43)),
        ControlKey::F11 => Some(HidKey::Usage(0x44)),
        ControlKey::F12 => Some(HidKey::Usage(0x45)),
        ControlKey::Snapshot => Some(HidKey::Usage(0x46)),
        ControlKey::Scroll => Some(HidKey::Usage(0x47)),
        ControlKey::Pause => Some(HidKey::Usage(0x48)),
        ControlKey::Insert => Some(HidKey::Usage(0x49)),
        ControlKey::Home => Some(HidKey::Usage(0x4A)),
        ControlKey::PageUp => Some(HidKey::Usage(0x4B)),
        ControlKey::Delete => Some(HidKey::Usage(0x4C)),
        ControlKey::End => Some(HidKey::Usage(0x4D)),
        ControlKey::PageDown => Some(HidKey::Usage(0x4E)),
        ControlKey::RightArrow => Some(HidKey::Usage(0x4F)),
        ControlKey::LeftArrow => Some(HidKey::Usage(0x50)),
        ControlKey::DownArrow => Some(HidKey::Usage(0x51)),
        ControlKey::UpArrow => Some(HidKey::Usage(0x52)),
        ControlKey::NumLock => Some(HidKey::Usage(0x53)),
        ControlKey::Divide => Some(HidKey::Usage(0x54)),
        ControlKey::Multiply => Some(HidKey::Usage(0x55)),
        ControlKey::Subtract => Some(HidKey::Usage(0x56)),
        ControlKey::Add => Some(HidKey::Usage(0x57)),
        ControlKey::NumpadEnter => Some(HidKey::Usage(0x58)),
        ControlKey::Numpad1 => Some(HidKey::Usage(0x59)),
        ControlKey::Numpad2 => Some(HidKey::Usage(0x5A)),
        ControlKey::Numpad3 => Some(HidKey::Usage(0x5B)),
        ControlKey::Numpad4 => Some(HidKey::Usage(0x5C)),
        ControlKey::Numpad5 => Some(HidKey::Usage(0x5D)),
        ControlKey::Numpad6 => Some(HidKey::Usage(0x5E)),
        ControlKey::Numpad7 => Some(HidKey::Usage(0x5F)),
        ControlKey::Numpad8 => Some(HidKey::Usage(0x60)),
        ControlKey::Numpad9 => Some(HidKey::Usage(0x61)),
        ControlKey::Numpad0 => Some(HidKey::Usage(0x62)),
        ControlKey::Decimal => Some(HidKey::Usage(0x63)),
        ControlKey::Apps => Some(HidKey::Usage(0x65)),
        // CtrlAltDel, LockScreen, media keys, IME keys, etc. intentionally stay on OS path.
        _ => None,
    }
}

fn legacy_ascii_to_hid(chr: u32) -> Option<HidKey> {
    let ch = char::from_u32(chr)?;
    match ch {
        'a'..='z' => Some(HidKey::Usage((ch as u8 - b'a') + 0x04)),
        'A'..='Z' => Some(HidKey::Usage((ch as u8 - b'A') + 0x04)),
        '1'..='9' => Some(HidKey::Usage((ch as u8 - b'1') + 0x1E)),
        '0' => Some(HidKey::Usage(0x27)),
        '-' => Some(HidKey::Usage(0x2D)),
        '=' => Some(HidKey::Usage(0x2E)),
        '[' => Some(HidKey::Usage(0x2F)),
        ']' => Some(HidKey::Usage(0x30)),
        '\\' => Some(HidKey::Usage(0x31)),
        ';' => Some(HidKey::Usage(0x33)),
        '\'' => Some(HidKey::Usage(0x34)),
        '`' => Some(HidKey::Usage(0x35)),
        ',' => Some(HidKey::Usage(0x36)),
        '.' => Some(HidKey::Usage(0x37)),
        '/' => Some(HidKey::Usage(0x38)),
        _ => None,
    }
}

fn decode_win_scancode(code: u32) -> rdev::Key {
    match code {
        0xE11D | 0xE045 => rdev::Key::Pause,
        0xE037 => rdev::Key::PrintScreen,
        other => rdev::win_key_from_scancode(other),
    }
}

fn decode_win_vk(vk: u32) -> rdev::Key {
    match vk {
        0x13 => rdev::Key::Pause,
        0x2C => rdev::Key::PrintScreen,
        // Generic VK_SHIFT / VK_CONTROL / VK_MENU fall back to left modifiers.
        0x10 => rdev::Key::ShiftLeft,
        0x11 => rdev::Key::ControlLeft,
        0x12 => rdev::Key::Alt,
        other => rdev::win_key_from_keycode(other),
    }
}

pub(crate) fn key_event_to_hid(evt: &KeyEvent) -> Option<HidKey> {
    let key = match evt.mode.enum_value_or(KeyboardMode::Legacy) {
        KeyboardMode::Map => match &evt.union {
            Some(key_event::Union::Chr(code)) => rdev_key_to_hid(decode_win_scancode(*code)),
            _ => None,
        },
        KeyboardMode::Translate => match &evt.union {
            Some(key_event::Union::Chr(code)) => {
                // In Translate mode `code` packs `(vk << 16) | scancode` (or a bare
                // scancode when high 16 bits are zero). Decode `vk` directly via
                // `win_key_from_code` so extended 0xE0 keys (Arrows, Insert/Delete,
                // Home/End/PgUp/PgDn, Numpad Divide, RCtrl/RAlt, Pause) are never
                // mangled by `vk_to_scancode` stripping the 0xE0 prefix.
                let vk = *code >> 16;
                if vk != 0 {
                    rdev_key_to_hid(decode_win_vk(vk)).or_else(|| {
                        let lo = *code & 0xFFFF;
                        if lo != 0 {
                            rdev_key_to_hid(decode_win_scancode(lo))
                        } else {
                            None
                        }
                    })
                } else {
                    rdev_key_to_hid(decode_win_scancode(*code))
                }
            }
            _ => None,
        },
        _ => match &evt.union {
            Some(key_event::Union::ControlKey(ck)) => control_key_to_hid(ck.enum_value().ok()?),
            Some(key_event::Union::Chr(chr)) => legacy_ascii_to_hid(*chr),
            _ => None,
        },
    };
    match key {
        Some(HidKey::Usage(0)) => None,
        other => other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VhidStatus {
    Ready,
    Disabled,
    DriverMissing,
    AccessError,
}

impl VhidStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Disabled => "disabled",
            Self::DriverMissing => "driver_missing",
            Self::AccessError => "access_error",
        }
    }
}

fn status_for(probe: ProbeResult, is_enabled: bool) -> VhidStatus {
    match probe {
        ProbeResult::NotFound => VhidStatus::DriverMissing,
        ProbeResult::Ready | ProbeResult::OpenFailed if !is_enabled => VhidStatus::Disabled,
        ProbeResult::OpenFailed => VhidStatus::AccessError,
        ProbeResult::Ready => VhidStatus::Ready,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualMouseBackendPref {
    Auto,
    Zako,
    GvInput,
    ExternalPipe,
    SendInput,
}

impl VirtualMouseBackendPref {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zako" | "zako_vmouse" => Self::Zako,
            "gvinput" | "gameviewer" => Self::GvInput,
            "uuycinput" | "uuyc" | "external_pipe" | "pipe" => Self::ExternalPipe,
            "sendinput" | "disabled" | "off" | "none" => Self::SendInput,
            _ => Self::Auto,
        }
    }

    pub fn from_wire_code(code: i32) -> Self {
        match code {
            1 => Self::Zako,
            2 => Self::GvInput,
            3 => Self::ExternalPipe,
            4 => Self::SendInput,
            _ => Self::Auto,
        }
    }

    pub fn as_wire_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Zako => "zako",
            Self::GvInput => "gvinput",
            Self::ExternalPipe => "uuycinput",
            Self::SendInput => "sendinput",
        }
    }

    pub fn from_config() -> Self {
        Self::parse(&Config::get_option(OPTION_VIRTUAL_MOUSE_BACKEND))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualKeyboardBackendPref {
    Auto,
    GvInput,
    ExternalPipe,
    SendInput,
}

impl VirtualKeyboardBackendPref {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gvinput" | "gameviewer" => Self::GvInput,
            "uuycinput" | "uuyc" | "external_pipe" | "pipe" => Self::ExternalPipe,
            "sendinput" | "disabled" | "off" | "none" | "zako" | "zako_vmouse" => Self::SendInput,
            _ => Self::Auto,
        }
    }

    pub fn from_wire_code(code: i32) -> Self {
        match code {
            2 => Self::GvInput,
            3 => Self::ExternalPipe,
            1 | 4 => Self::SendInput,
            _ => Self::Auto,
        }
    }

    pub fn as_wire_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::GvInput => "gvinput",
            Self::ExternalPipe => "uuycinput",
            Self::SendInput => "sendinput",
        }
    }

    pub fn from_config() -> Self {
        Self::parse(&Config::get_option(OPTION_VIRTUAL_KEYBOARD_BACKEND))
    }
}

fn effective_uuyc_pipe_path() -> String {
    let raw = Config::get_option(OPTION_EXTERNAL_INPUT_PIPE);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_UUYC_INPUT_PIPE.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Atomic single-shot probe snapshot sent to the controller in `platform_additions["input_backends"]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputBackendsSnapshot {
    pub zako: String,
    pub gvinput: String,
    pub uuycinput: String,
    pub sendinput: String,
    pub host_mouse_pref: String,
    pub host_keyboard_pref: String,
    pub active_mouse_backend: String,
    pub active_keyboard_backend: String,
    pub vhid_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualMouseHostStatus {
    pub configured_backend: VirtualMouseBackendPref,
    pub configured_keyboard_backend: VirtualKeyboardBackendPref,
    pub enabled: bool,
    pub active_backend: String,
    pub active_keyboard_backend: String,
    pub vhid_status: String,
    pub zako_ready: bool,
    pub zako_installed_version: Option<String>,
    pub zako_bundled_version: Option<String>,
    pub gvinput_ready: bool,
    pub uuyc_pipe_path: String,
    pub uuyc_ready: bool,
    pub precision_touchpad_leave_on_with_mouse: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveBackend {
    Zako,
    GvInput,
    UuycInput,
}

#[derive(Default)]
struct DevicePool {
    zako: Option<ZakoVirtualMouse>,
    gvinput: Option<GvInputDevice>,
    uuyc: Option<ExternalInputPipe>,
}

impl DevicePool {
    fn ensure_open(&mut self, backend: ActiveBackend) -> Result<(), String> {
        match backend {
            ActiveBackend::Zako => {
                if self.zako.is_none() {
                    self.zako = Some(ZakoVirtualMouse::open().map_err(|e| e.to_string())?);
                }
                Ok(())
            }
            ActiveBackend::GvInput => {
                if self.gvinput.is_none() {
                    self.gvinput = Some(GvInputDevice::open().map_err(|e| e.to_string())?);
                }
                Ok(())
            }
            ActiveBackend::UuycInput => {
                if self.uuyc.is_none() {
                    let pipe_path = effective_uuyc_pipe_path();
                    self.uuyc =
                        Some(ExternalInputPipe::open(&pipe_path).map_err(|e| e.to_string())?);
                }
                Ok(())
            }
        }
    }

    fn open_mouse(&mut self, pref: VirtualMouseBackendPref) -> Option<ActiveBackend> {
        let candidates: &[ActiveBackend] = match pref {
            VirtualMouseBackendPref::SendInput => return None,
            VirtualMouseBackendPref::Zako => &[ActiveBackend::Zako],
            VirtualMouseBackendPref::GvInput => &[ActiveBackend::GvInput],
            VirtualMouseBackendPref::ExternalPipe => &[ActiveBackend::UuycInput],
            VirtualMouseBackendPref::Auto => &[
                ActiveBackend::UuycInput,
                ActiveBackend::GvInput,
                ActiveBackend::Zako,
            ],
        };
        for &backend in candidates {
            match self.ensure_open(backend) {
                Ok(()) => return Some(backend),
                Err(error) => {
                    hbb_common::throttled_log!(
                        std::time::Duration::from_secs(60),
                        debug,
                        "Virtual mouse backend {:?} unavailable: {}",
                        backend,
                        error
                    );
                }
            }
        }
        None
    }

    fn open_keyboard(&mut self, pref: VirtualKeyboardBackendPref) -> Option<ActiveBackend> {
        let candidates: &[ActiveBackend] = match pref {
            VirtualKeyboardBackendPref::SendInput => return None,
            VirtualKeyboardBackendPref::GvInput => &[ActiveBackend::GvInput],
            VirtualKeyboardBackendPref::ExternalPipe => &[ActiveBackend::UuycInput],
            VirtualKeyboardBackendPref::Auto => &[ActiveBackend::UuycInput, ActiveBackend::GvInput],
        };
        for &backend in candidates {
            match self.ensure_open(backend) {
                Ok(()) => {
                    if backend == ActiveBackend::UuycInput
                        && !self
                            .uuyc
                            .as_ref()
                            .is_some_and(ExternalInputPipe::supports_keyboard)
                    {
                        continue;
                    }
                    return Some(backend);
                }
                Err(error) => {
                    hbb_common::throttled_log!(
                        std::time::Duration::from_secs(60),
                        debug,
                        "Virtual keyboard backend {:?} unavailable: {}",
                        backend,
                        error
                    );
                }
            }
        }
        None
    }

    fn supports_horizontal_wheel(&self, backend: ActiveBackend) -> bool {
        match backend {
            ActiveBackend::Zako | ActiveBackend::UuycInput => true,
            ActiveBackend::GvInput => false,
        }
    }

    fn supports_keyboard_usage(&self, backend: ActiveBackend, key: HidKey) -> bool {
        match backend {
            ActiveBackend::Zako => false,
            ActiveBackend::GvInput => match key {
                HidKey::Modifier(_) => true,
                HidKey::Usage(u) => u <= MAX_HID_KEYBOARD_USAGE,
            },
            ActiveBackend::UuycInput => {
                let Some(pipe) = self.uuyc.as_ref() else {
                    return true;
                };
                if !pipe.supports_keyboard() {
                    return false;
                }
                match key {
                    HidKey::Modifier(_) => pipe.supports_modifiers(),
                    HidKey::Usage(u) => u > 0 && u <= pipe.max_keyboard_usage(),
                }
            }
        }
    }

    fn send_mouse(
        &mut self,
        backend: ActiveBackend,
        buttons: u8,
        dx: i32,
        dy: i32,
        wheel_v: i32,
        wheel_h: i32,
    ) -> Result<(), String> {
        match backend {
            ActiveBackend::Zako => match self.zako.as_mut() {
                Some(dev) => dev
                    .send(buttons, dx, dy, wheel_v, wheel_h)
                    .map_err(|e| e.to_string()),
                None => Ok(()),
            },
            ActiveBackend::GvInput => match self.gvinput.as_mut() {
                Some(dev) => dev
                    .send(buttons, dx, dy, wheel_v)
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
                None => Ok(()),
            },
            ActiveBackend::UuycInput => match self.uuyc.as_mut() {
                Some(pipe) => pipe
                    .send_mouse(buttons, dx, dy, wheel_v, wheel_h)
                    .map_err(|e| e.to_string()),
                None => Ok(()),
            },
        }
    }

    fn send_keyboard(
        &mut self,
        backend: ActiveBackend,
        modifiers: u8,
        keys: [u8; 6],
    ) -> Result<(), String> {
        match backend {
            ActiveBackend::GvInput => match self.gvinput.as_mut() {
                Some(dev) => dev.send_keyboard(modifiers, keys).map_err(|e| e.to_string()),
                None => Ok(()),
            },
            ActiveBackend::Zako | ActiveBackend::UuycInput => Ok(()),
        }
    }

    fn send_key_edge(
        &mut self,
        backend: ActiveBackend,
        usage: u8,
        down: bool,
        modifiers: u8,
        keys: [u8; 6],
    ) -> Result<bool, String> {
        match backend {
            ActiveBackend::UuycInput => match self.uuyc.as_mut() {
                Some(pipe) => pipe
                    .send_key(usage, down, modifiers, keys)
                    .map_err(|e| e.to_string()),
                None => Ok(true),
            },
            _ => Ok(true),
        }
    }

    fn release_backend(&mut self, backend: ActiveBackend) -> Result<(), String> {
        match backend {
            ActiveBackend::Zako => {
                if let Some(mut dev) = self.zako.take() {
                    return dev.release().map_err(|e| e.to_string());
                }
            }
            ActiveBackend::GvInput => {
                if let Some(mut dev) = self.gvinput.take() {
                    return dev.release().map_err(|e| e.to_string());
                }
            }
            ActiveBackend::UuycInput => {
                if let Some(mut pipe) = self.uuyc.take() {
                    return pipe.release().map_err(|e| e.to_string());
                }
            }
        }
        Ok(())
    }

    fn prune_unused(&mut self, peers: &HashMap<i32, Peer>) {
        let in_use = |b: ActiveBackend| {
            peers
                .values()
                .any(|p| p.mouse_backend == Some(b) || p.kb_backend == Some(b))
        };
        if !in_use(ActiveBackend::Zako) {
            self.zako = None;
        }
        if !in_use(ActiveBackend::GvInput) {
            self.gvinput = None;
        }
        if !in_use(ActiveBackend::UuycInput) {
            self.uuyc = None;
        }
    }
}

fn probe_all_with(
    mouse_pref: VirtualMouseBackendPref,
    kb_pref: VirtualKeyboardBackendPref,
    zako_probe: ZakoProbeResult,
    gv_probe: ProbeResult,
    uuyc_probe: ExternalPipeProbe,
) -> InputBackendsSnapshot {
    let zako_ready = zako_probe == ZakoProbeResult::Ready;
    let gv_ready = gv_probe == ProbeResult::Ready;
    let uuyc_ready = uuyc_probe == ExternalPipeProbe::Ready;

    let zako_str = match zako_probe {
        ZakoProbeResult::Ready => "ready",
        ZakoProbeResult::NotFound => "driver_missing",
        ZakoProbeResult::OpenFailed => "access_error",
    };
    let gv_str = match gv_probe {
        ProbeResult::Ready => "ready",
        ProbeResult::NotFound => "driver_missing",
        ProbeResult::OpenFailed => "access_error",
    };
    let uuyc_str = match uuyc_probe {
        ExternalPipeProbe::Ready => "ready",
        ExternalPipeProbe::NotConfigured => "not_configured",
        ExternalPipeProbe::Unavailable => "not_ready",
    };

    let active_mouse = match mouse_pref {
        VirtualMouseBackendPref::SendInput => "sendinput",
        VirtualMouseBackendPref::Zako if zako_ready => "zako",
        VirtualMouseBackendPref::GvInput if gv_ready => "gvinput",
        VirtualMouseBackendPref::ExternalPipe if uuyc_ready => "uuycinput",
        VirtualMouseBackendPref::Auto if uuyc_ready => "uuycinput",
        VirtualMouseBackendPref::Auto if gv_ready => "gvinput",
        VirtualMouseBackendPref::Auto if zako_ready => "zako",
        _ => "sendinput",
    };

    let active_kb = match kb_pref {
        VirtualKeyboardBackendPref::SendInput => "sendinput",
        VirtualKeyboardBackendPref::GvInput if gv_ready => "gvinput",
        VirtualKeyboardBackendPref::ExternalPipe if uuyc_ready => "uuycinput",
        VirtualKeyboardBackendPref::Auto if uuyc_ready => "uuycinput",
        VirtualKeyboardBackendPref::Auto if gv_ready => "gvinput",
        _ => "sendinput",
    };

    let vhid_status = if active_mouse != "sendinput" || active_kb != "sendinput" {
        VhidStatus::Ready
    } else if mouse_pref == VirtualMouseBackendPref::SendInput
        && kb_pref == VirtualKeyboardBackendPref::SendInput
    {
        VhidStatus::Disabled
    } else if gv_probe == ProbeResult::OpenFailed || zako_probe == ZakoProbeResult::OpenFailed {
        VhidStatus::AccessError
    } else {
        VhidStatus::DriverMissing
    };

    InputBackendsSnapshot {
        zako: zako_str.to_owned(),
        gvinput: gv_str.to_owned(),
        uuycinput: uuyc_str.to_owned(),
        sendinput: "ready".to_owned(),
        host_mouse_pref: mouse_pref.as_wire_str().to_owned(),
        host_keyboard_pref: kb_pref.as_wire_str().to_owned(),
        active_mouse_backend: active_mouse.to_owned(),
        active_keyboard_backend: active_kb.to_owned(),
        vhid_status: vhid_status.as_str().to_owned(),
    }
}

/// Probes all virtual input backends once atomically (using non-intrusive
/// `WaitNamedPipeW` for UUYCInput) and resolves host preferences.
pub fn probe_all_backends() -> InputBackendsSnapshot {
    let mouse_pref = VirtualMouseBackendPref::from_config();
    let kb_pref = VirtualKeyboardBackendPref::from_config();
    let pipe_path = effective_uuyc_pipe_path();
    let zako_probe = ZakoVirtualMouse::probe();
    let gv_probe = GvInputDevice::probe();
    let uuyc_probe = ExternalInputPipe::probe(&pipe_path);
    probe_all_with(mouse_pref, kb_pref, zako_probe, gv_probe, uuyc_probe)
}

pub fn host_status_snapshot() -> VirtualMouseHostStatus {
    let mouse_pref = VirtualMouseBackendPref::from_config();
    let kb_pref = VirtualKeyboardBackendPref::from_config();
    let pipe_path = effective_uuyc_pipe_path();
    let snap = probe_all_backends();
    VirtualMouseHostStatus {
        configured_backend: mouse_pref,
        configured_keyboard_backend: kb_pref,
        enabled: enabled(),
        active_backend: snap.active_mouse_backend,
        active_keyboard_backend: snap.active_keyboard_backend,
        vhid_status: snap.vhid_status,
        zako_ready: snap.zako == "ready",
        zako_installed_version: installed_zako_driver_version().map(|v| v.to_string_dotted()),
        zako_bundled_version: bundled_zako_driver_version().map(|v| v.to_string_dotted()),
        gvinput_ready: snap.gvinput == "ready",
        uuyc_pipe_path: pipe_path,
        uuyc_ready: snap.uuycinput == "ready",
        precision_touchpad_leave_on_with_mouse: precision_touchpad_leave_on_with_mouse(),
    }
}

const HID_USAGE_CAPS_LOCK: u8 = 0x39;
const HID_USAGE_NUM_LOCK: u8 = 0x53;
const LOCK_SYNC_DEBOUNCE: Duration = Duration::from_millis(120);

fn is_numlock_sensitive_usage(usage: u8) -> bool {
    (0x59..=0x63).contains(&usage)
}

fn is_capslock_sensitive_usage(usage: u8) -> bool {
    (0x04..=0x1D).contains(&usage)
}

fn key_event_has_modifier(evt: &KeyEvent, target: ControlKey) -> bool {
    evt.modifiers
        .iter()
        .any(|m| m.enum_value().ok() == Some(target))
}

fn host_vk_toggled(vk: i32) -> bool {
    unsafe { (GetKeyState(vk) & 1) != 0 }
}

fn should_toggle_lock_state(
    desired: bool,
    os_state: bool,
    cached: Option<(bool, Instant)>,
    now: Instant,
) -> bool {
    let effective = match cached {
        Some((expected, at)) if now.saturating_duration_since(at) < LOCK_SYNC_DEBOUNCE => expected,
        _ => os_state,
    };
    effective != desired
}

fn keys_with_usage(mut keys: [u8; 6], usage: u8) -> [u8; 6] {
    if usage == 0 || keys.contains(&usage) {
        return keys;
    }
    if let Some(slot) = keys.iter_mut().find(|k| **k == 0) {
        *slot = usage;
    } else {
        keys[5] = usage;
    }
    keys
}

#[derive(Default)]
struct Peer {
    relative: bool,
    game_mode: bool,
    mouse_backend: Option<ActiveBackend>,
    kb_backend: Option<ActiveBackend>,
    mouse_failed: bool,
    kb_failed: bool,
    legacy_buttons: u8,
    hid_buttons: u8,
    released_buttons: u8,
    hid_modifiers: u8,
    hid_keys: Vec<u8>,
    released_modifiers: u8,
    released_keys: Vec<u8>,
    expected_numlock: Option<(bool, Instant)>,
    expected_capslock: Option<(bool, Instant)>,
}

#[derive(Default)]
struct Manager {
    peers: HashMap<i32, Peer>,
    pool: DevicePool,
    enabled_override: Option<bool>,
}

lazy_static::lazy_static! {
    static ref MANAGER: Mutex<Manager> = Mutex::new(Manager::default());
}

pub(crate) fn enabled() -> bool {
    hbb_common::config::option2bool(
        OPTION_ENABLE_KEYBOARD,
        &Config::get_option(OPTION_ENABLE_KEYBOARD),
    )
}

pub(crate) fn should_reset_for_options(options: &HashMap<String, String>) -> bool {
    let keyboard_enabled =
        |value: &str| hbb_common::config::option2bool(OPTION_ENABLE_KEYBOARD, value);
    let next_mouse_pref = VirtualMouseBackendPref::parse(
        options
            .get(OPTION_VIRTUAL_MOUSE_BACKEND)
            .map(String::as_str)
            .unwrap_or_default(),
    );
    let next_kb_pref = VirtualKeyboardBackendPref::parse(
        options
            .get(OPTION_VIRTUAL_KEYBOARD_BACKEND)
            .map(String::as_str)
            .unwrap_or_default(),
    );
    next_mouse_pref != VirtualMouseBackendPref::from_config()
        || next_kb_pref != VirtualKeyboardBackendPref::from_config()
        || (keyboard_enabled(&Config::get_option(OPTION_ENABLE_KEYBOARD))
            && !keyboard_enabled(
                options
                    .get(OPTION_ENABLE_KEYBOARD)
                    .map(String::as_str)
                    .unwrap_or_default(),
            ))
}

// The authenticated portable IPC sender owns the host setting. The elevated
// process must not depend on its possibly stale in-memory Config snapshot.
pub(crate) fn set_enabled_override(enabled: bool) {
    MANAGER.lock().unwrap().enabled_override = Some(enabled);
}

fn held_buttons_for(peers: &HashMap<i32, Peer>, backend: ActiveBackend) -> u8 {
    peers
        .values()
        .filter(|p| p.mouse_backend == Some(backend))
        .fold(0, |held, peer| held | peer.hid_buttons)
}

fn held_keyboard_for(peers: &HashMap<i32, Peer>, backend: ActiveBackend) -> (u8, [u8; 6]) {
    let mut modifiers = 0u8;
    let mut keys = [0u8; 6];
    let mut count = 0usize;
    for peer in peers.values().filter(|p| p.kb_backend == Some(backend)) {
        modifiers |= peer.hid_modifiers;
        for &usage in &peer.hid_keys {
            if usage != 0 && count < keys.len() && !keys[..count].contains(&usage) {
                keys[count] = usage;
                count += 1;
            }
        }
    }
    (modifiers, keys)
}

fn neutralize_peer_hid_keys(peer: &mut Peer) -> bool {
    let had_keys = peer.hid_modifiers != 0 || !peer.hid_keys.is_empty();
    peer.released_modifiers |= peer.hid_modifiers;
    peer.hid_modifiers = 0;
    for usage in peer.hid_keys.drain(..) {
        if !peer.released_keys.contains(&usage) {
            peer.released_keys.push(usage);
        }
    }
    had_keys
}

impl Manager {
    fn mark_backend_failed(&mut self, backend: ActiveBackend) {
        for peer in self.peers.values_mut() {
            if peer.mouse_backend == Some(backend) {
                peer.mouse_failed = true;
                peer.released_buttons |= peer.hid_buttons;
                peer.hid_buttons = 0;
            }
            if peer.kb_backend == Some(backend) {
                peer.kb_failed = true;
                neutralize_peer_hid_keys(peer);
            }
        }
        self.recover_failed_backend(backend);
    }

    fn recover_failed_backend(&mut self, backend: ActiveBackend) -> bool {
        if let Err(error) = self.pool.release_backend(backend) {
            hbb_common::throttled_log!(
                std::time::Duration::from_secs(60),
                warn,
                "Virtual HID backend {:?} release after failure failed: {}",
                backend,
                error
            );
            return false;
        }
        for peer in self.peers.values_mut() {
            if peer.mouse_failed && peer.mouse_backend == Some(backend) {
                peer.mouse_backend = None;
                peer.mouse_failed = false;
            }
            if peer.kb_failed && peer.kb_backend == Some(backend) {
                peer.kb_backend = None;
                peer.kb_failed = false;
            }
        }
        true
    }

    fn send_mouse(
        &mut self,
        backend: ActiveBackend,
        dx: i32,
        dy: i32,
        wheel_v: i32,
        wheel_h: i32,
    ) -> bool {
        let buttons = held_buttons_for(&self.peers, backend);
        match self
            .pool
            .send_mouse(backend, buttons, dx, dy, wheel_v, wheel_h)
        {
            Ok(()) => true,
            Err(error) => {
                // A failed write can be ambiguous; never replay movement or fall through.
                hbb_common::throttled_log!(
                    std::time::Duration::from_secs(60),
                    warn,
                    "Virtual HID mouse ({:?}) failed; releasing buttons/keys before fallback: {}",
                    backend,
                    error
                );
                self.mark_backend_failed(backend);
                false
            }
        }
    }

    fn send_keyboard(&mut self, backend: ActiveBackend) -> bool {
        let (modifiers, keys) = held_keyboard_for(&self.peers, backend);
        match self.pool.send_keyboard(backend, modifiers, keys) {
            Ok(()) => true,
            Err(error) => {
                hbb_common::throttled_log!(
                    std::time::Duration::from_secs(60),
                    warn,
                    "Virtual HID keyboard ({:?}) failed; releasing keys before fallback: {}",
                    backend,
                    error
                );
                self.mark_backend_failed(backend);
                false
            }
        }
    }

    fn tap_lock_key(&mut self, backend: ActiveBackend, lock_usage: u8) -> bool {
        if !self
            .pool
            .supports_keyboard_usage(backend, HidKey::Usage(lock_usage))
        {
            return false;
        }
        let (modifiers, keys) = held_keyboard_for(&self.peers, backend);
        let keys_down = keys_with_usage(keys, lock_usage);
        match backend {
            ActiveBackend::UuycInput => {
                if let Err(error) = self
                    .pool
                    .send_key_edge(backend, lock_usage, true, modifiers, keys_down)
                    .and_then(|_| {
                        self.pool
                            .send_key_edge(backend, lock_usage, false, modifiers, keys)
                    })
                {
                    hbb_common::throttled_log!(
                        Duration::from_secs(60),
                        warn,
                        "External pipe lock-key sync (0x{:02X}) failed: {}",
                        lock_usage,
                        error
                    );
                    self.mark_backend_failed(ActiveBackend::UuycInput);
                    return false;
                }
                true
            }
            ActiveBackend::GvInput => {
                if let Err(error) = self
                    .pool
                    .send_keyboard(backend, modifiers, keys_down)
                    .and_then(|_| self.pool.send_keyboard(backend, modifiers, keys))
                {
                    hbb_common::throttled_log!(
                        Duration::from_secs(60),
                        warn,
                        "Virtual HID lock-key sync (0x{:02X}) failed: {}",
                        lock_usage,
                        error
                    );
                    self.mark_backend_failed(backend);
                    return false;
                }
                true
            }
            ActiveBackend::Zako => false,
        }
    }

    fn sync_lock_state_for_key(
        &mut self,
        conn: i32,
        backend: ActiveBackend,
        evt: &KeyEvent,
        hid_key: HidKey,
    ) {
        let HidKey::Usage(usage) = hid_key else {
            return;
        };
        if usage == HID_USAGE_NUM_LOCK {
            if let Some(peer) = self.peers.get_mut(&conn) {
                peer.expected_numlock = None;
            }
            return;
        }
        if usage == HID_USAGE_CAPS_LOCK {
            if let Some(peer) = self.peers.get_mut(&conn) {
                peer.expected_capslock = None;
            }
            return;
        }
        if !evt.down {
            return;
        }
        let now = Instant::now();
        if is_numlock_sensitive_usage(usage) {
            let desired = key_event_has_modifier(evt, ControlKey::NumLock);
            let cached = self.peers.get(&conn).and_then(|p| p.expected_numlock);
            if should_toggle_lock_state(desired, host_vk_toggled(VK_NUMLOCK), cached, now) {
                if self.tap_lock_key(backend, HID_USAGE_NUM_LOCK) {
                    if let Some(peer) = self.peers.get_mut(&conn) {
                        peer.expected_numlock = Some((desired, now));
                    }
                }
            }
        } else if is_capslock_sensitive_usage(usage) {
            let desired = key_event_has_modifier(evt, ControlKey::CapsLock);
            let cached = self.peers.get(&conn).and_then(|p| p.expected_capslock);
            if should_toggle_lock_state(desired, host_vk_toggled(VK_CAPITAL), cached, now) {
                if self.tap_lock_key(backend, HID_USAGE_CAPS_LOCK) {
                    if let Some(peer) = self.peers.get_mut(&conn) {
                        peer.expected_capslock = Some((desired, now));
                    }
                }
            }
        }
    }

    fn end(&mut self, conn: i32) {
        let (prev_mouse, prev_kb, had_buttons, had_keys) =
            if let Some(peer) = self.peers.get_mut(&conn) {
                let prev_mouse = peer.mouse_backend.take();
                let prev_kb = peer.kb_backend.take();
                let had_buttons = peer.hid_buttons != 0;
                peer.released_buttons |= peer.hid_buttons;
                peer.hid_buttons = 0;
                let had_keys = neutralize_peer_hid_keys(peer);
                peer.relative = false;
                peer.game_mode = false;
                peer.mouse_failed = false;
                peer.kb_failed = false;
                peer.expected_numlock = None;
                peer.expected_capslock = None;
                (prev_mouse, prev_kb, had_buttons, had_keys)
            } else {
                (None, None, false, false)
            };

        if had_buttons {
            if let Some(backend) = prev_mouse {
                self.send_mouse(backend, 0, 0, 0, 0);
            }
        }
        if had_keys {
            if let Some(backend) = prev_kb {
                match backend {
                    ActiveBackend::UuycInput => {
                        let _ = self.pool.release_backend(ActiveBackend::UuycInput);
                    }
                    _ => {
                        self.send_keyboard(backend);
                    }
                }
            }
        }
        self.pool.prune_unused(&self.peers);
    }

    fn handle(&mut self, evt: &MouseEvent, conn: i32, enabled: bool) -> bool {
        let typ = evt.mask & MOUSE_TYPE_MASK;
        let button = match evt.mask >> 3 {
            MOUSE_BUTTON_LEFT | MOUSE_BUTTON_RIGHT | MOUSE_BUTTON_WHEEL | MOUSE_BUTTON_BACK
            | MOUSE_BUTTON_FORWARD => (evt.mask >> 3) as u8,
            _ => 0,
        };
        if typ == MOUSE_TYPE_MOVE || typ == MOUSE_TYPE_RELATIVE_END || !enabled {
            self.end(conn);
        }
        if typ == MOUSE_TYPE_RELATIVE_END {
            return true;
        }

        // Recover any previously failed backend before handling fresh events.
        for failed_b in [
            ActiveBackend::Zako,
            ActiveBackend::GvInput,
            ActiveBackend::UuycInput,
        ] {
            if self.peers.values().any(|p| {
                (p.mouse_failed && p.mouse_backend == Some(failed_b))
                    || (p.kb_failed && p.kb_backend == Some(failed_b))
            }) {
                let _ = self.recover_failed_backend(failed_b);
            }
        }

        let peer = self.peers.entry(conn).or_default();
        // A release after mode exit belongs to the HID press already neutralized
        // above, and must not release another backend's button.
        if typ == MOUSE_TYPE_UP && peer.released_buttons & button != 0 {
            peer.released_buttons &= !button;
            return true;
        }
        if typ == MOUSE_TYPE_DOWN {
            peer.released_buttons &= !button;
        }
        if typ == MOUSE_TYPE_GAME_MODE_START {
            // Cleanly end any previous relative or game mode session so switching
            // backend combinations never strands buttons or keys.
            if peer.relative || peer.game_mode {
                self.end(conn);
            }
            let req_mouse = VirtualMouseBackendPref::from_wire_code(evt.x);
            let req_kb = VirtualKeyboardBackendPref::from_wire_code(evt.y);
            let eff_mouse = if req_mouse == VirtualMouseBackendPref::Auto {
                VirtualMouseBackendPref::from_config()
            } else {
                req_mouse
            };
            let eff_kb = if req_kb == VirtualKeyboardBackendPref::Auto {
                VirtualKeyboardBackendPref::from_config()
            } else {
                req_kb
            };

            let legacy_buttons = self.peers.entry(conn).or_default().legacy_buttons;
            let mouse_backend = if enabled && legacy_buttons == 0 {
                self.pool.open_mouse(eff_mouse)
            } else {
                None
            };
            let kb_backend = if enabled {
                self.pool.open_keyboard(eff_kb)
            } else {
                None
            };

            let peer = self.peers.entry(conn).or_default();
            peer.relative = true;
            peer.game_mode = true;
            peer.mouse_backend = mouse_backend;
            peer.kb_backend = kb_backend;
            peer.mouse_failed = false;
            peer.kb_failed = false;
            return true;
        }
        if typ == MOUSE_TYPE_MOVE_RELATIVE && !peer.relative {
            peer.relative = true;
            // Plain Relative Mouse Mode (without MOUSE_TYPE_GAME_MODE_START) stays on
            // the original RustDesk SendInput backend so both modes remain distinct.
        }
        let Some(mouse_backend) = peer.mouse_backend else {
            if typ == MOUSE_TYPE_DOWN {
                peer.legacy_buttons |= button;
            } else if typ == MOUSE_TYPE_UP {
                peer.legacy_buttons &= !button;
            }
            return false;
        };
        if peer.mouse_failed {
            return matches!(
                typ,
                MOUSE_TYPE_MOVE_RELATIVE
                    | MOUSE_TYPE_DOWN
                    | MOUSE_TYPE_UP
                    | MOUSE_TYPE_WHEEL
                    | MOUSE_TYPE_TRACKPAD
            );
        }
        let supports_hwheel = self.pool.supports_horizontal_wheel(mouse_backend);
        let (dx, dy, wheel_v, wheel_h) = match typ {
            MOUSE_TYPE_MOVE_RELATIVE => {
                (evt.x.clamp(-10000, 10000), evt.y.clamp(-10000, 10000), 0, 0)
            }
            MOUSE_TYPE_DOWN => {
                peer.hid_buttons |= button;
                (0, 0, 0, 0)
            }
            MOUSE_TYPE_UP => {
                peer.hid_buttons &= !button;
                (0, 0, 0, 0)
            }
            MOUSE_TYPE_WHEEL if evt.x == 0 => (0, 0, evt.y, 0),
            MOUSE_TYPE_WHEEL if supports_hwheel => (0, 0, evt.y, evt.x),
            _ => return false,
        };
        self.send_mouse(mouse_backend, dx, dy, wheel_v, wheel_h);
        true
    }

    fn handle_key(&mut self, evt: &KeyEvent, conn: i32, enabled: bool) -> bool {
        let Some(hid_key) = key_event_to_hid(evt) else {
            return false;
        };
        if !enabled {
            self.end(conn);
        }
        let Some(peer) = self.peers.get_mut(&conn) else {
            return false;
        };
        if !evt.down {
            match hid_key {
                HidKey::Modifier(bit) if peer.released_modifiers & bit != 0 => {
                    peer.released_modifiers &= !bit;
                    return true;
                }
                HidKey::Usage(usage) => {
                    if let Some(pos) = peer.released_keys.iter().position(|&k| k == usage) {
                        peer.released_keys.swap_remove(pos);
                        return true;
                    }
                }
                _ => {}
            }
        } else {
            match hid_key {
                HidKey::Modifier(bit) => peer.released_modifiers &= !bit,
                HidKey::Usage(usage) => peer.released_keys.retain(|&k| k != usage),
            }
        }
        if !peer.game_mode {
            return false;
        }
        let Some(kb_backend) = peer.kb_backend else {
            return false;
        };
        if !self.pool.supports_keyboard_usage(kb_backend, hid_key) {
            // Usage unsupported by this virtual keyboard (e.g. F13..F24 on gvinput, or
            // modifiers on a single-key UUYC bridge) falls back cleanly to OS SendInput.
            return false;
        }
        if peer.kb_failed {
            return true;
        }

        self.sync_lock_state_for_key(conn, kb_backend, evt, hid_key);
        let Some(peer) = self.peers.get_mut(&conn) else {
            return true;
        };
        if peer.kb_failed {
            return true;
        }
        let changed = match hid_key {
            HidKey::Modifier(bit) => {
                let prev = peer.hid_modifiers;
                if evt.down {
                    peer.hid_modifiers |= bit;
                } else {
                    peer.hid_modifiers &= !bit;
                }
                peer.hid_modifiers != prev
            }
            HidKey::Usage(usage) => {
                if evt.down {
                    if !peer.hid_keys.contains(&usage) {
                        if peer.hid_keys.len() >= 6 {
                            peer.hid_keys.remove(0);
                        }
                        peer.hid_keys.push(usage);
                        true
                    } else {
                        false
                    }
                } else {
                    let prev_len = peer.hid_keys.len();
                    peer.hid_keys.retain(|&k| k != usage);
                    peer.hid_keys.len() != prev_len
                }
            }
        };

        if kb_backend == ActiveBackend::UuycInput {
            let (modifiers, keys) = held_keyboard_for(&self.peers, ActiveBackend::UuycInput);
            let edge_usage = match hid_key {
                HidKey::Usage(u) => u,
                HidKey::Modifier(bit) => modifier_bit_to_hid_usage(bit),
            };
            match self
                .pool
                .send_key_edge(kb_backend, edge_usage, evt.down, modifiers, keys)
            {
                Ok(true) => return true,
                Ok(false) => return false,
                Err(error) => {
                    hbb_common::throttled_log!(
                        std::time::Duration::from_secs(60),
                        warn,
                        "External pipe key failed; falling back: {}",
                        error
                    );
                    self.mark_backend_failed(ActiveBackend::UuycInput);
                    return true;
                }
            }
        }
        if changed {
            self.send_keyboard(kb_backend);
        }
        true
    }
}

/// Returns true when the event was consumed, including an ambiguous HID failure.
pub(crate) fn handle(evt: &MouseEvent, conn: i32) -> bool {
    let mut manager = MANAGER.lock().unwrap();
    let enabled = manager.enabled_override.unwrap_or_else(enabled);
    manager.handle(evt, conn, enabled)
}

/// Returns true when the keyboard event was consumed by virtual HID (or neutralized after exit).
pub(crate) fn handle_key(evt: &KeyEvent, conn: i32) -> bool {
    let mut manager = MANAGER.lock().unwrap();
    let enabled = manager.enabled_override.unwrap_or_else(enabled);
    manager.handle_key(evt, conn, enabled)
}

pub(crate) fn reset(conn: i32) {
    let mut manager = MANAGER.lock().unwrap();
    manager.end(conn);
    manager.peers.remove(&conn);
}

pub(crate) fn end_mode(conn: i32) {
    MANAGER.lock().unwrap().end(conn);
}

pub(crate) fn reset_all() {
    let mut manager = MANAGER.lock().unwrap();
    let conns: Vec<_> = manager.peers.keys().copied().collect();
    for conn in conns {
        manager.end(conn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_buttons_preserve_other_connections() {
        let mut peers = HashMap::new();
        peers.insert(
            1,
            Peer {
                mouse_backend: Some(ActiveBackend::GvInput),
                hid_buttons: 1,
                ..Default::default()
            },
        );
        peers.insert(
            2,
            Peer {
                mouse_backend: Some(ActiveBackend::GvInput),
                hid_buttons: 3,
                ..Default::default()
            },
        );
        peers.remove(&2);
        assert_eq!(held_buttons_for(&peers, ActiveBackend::GvInput), 1);
    }

    #[test]
    fn preexisting_press_stays_on_legacy_backend_until_mode_exit() {
        let mut manager = Manager::default();
        let event = |typ| MouseEvent {
            mask: typ | (MOUSE_BUTTON_LEFT << 3),
            ..Default::default()
        };
        assert!(!manager.handle(&event(MOUSE_TYPE_DOWN), 1, false));
        // No HID open occurs: the outstanding legacy press pins this mode.
        assert!(!manager.handle(&event(MOUSE_TYPE_MOVE_RELATIVE), 1, true));
        assert!(!manager.handle(&event(MOUSE_TYPE_UP), 1, true));
        assert!(!manager.handle(&event(MOUSE_TYPE_MOVE_RELATIVE), 1, true));
        assert!(manager.handle(&event(MOUSE_TYPE_RELATIVE_END), 1, true));
    }

    #[test]
    fn mode_exit_consumes_the_up_for_a_neutralized_hid_press() {
        let mut manager = Manager::default();
        manager.peers.insert(
            1,
            Peer {
                relative: true,
                mouse_backend: Some(ActiveBackend::GvInput),
                hid_buttons: 1,
                ..Default::default()
            },
        );
        manager.handle(
            &MouseEvent {
                mask: MOUSE_TYPE_RELATIVE_END,
                ..Default::default()
            },
            1,
            true,
        );
        assert!(manager.handle(
            &MouseEvent {
                mask: MOUSE_TYPE_UP | (MOUSE_BUTTON_LEFT << 3),
                ..Default::default()
            },
            1,
            false
        ));
    }

    #[test]
    fn failed_hid_mode_falls_back_after_cleanup_without_replaying_the_press() {
        let mut manager = Manager::default();
        manager.peers.insert(
            1,
            Peer {
                relative: true,
                mouse_backend: Some(ActiveBackend::GvInput),
                mouse_failed: true,
                released_buttons: MOUSE_BUTTON_LEFT as u8,
                ..Default::default()
            },
        );
        let event = |typ| MouseEvent {
            mask: typ | (MOUSE_BUTTON_LEFT << 3),
            ..Default::default()
        };
        assert!(manager.handle(&event(MOUSE_TYPE_UP), 1, true));
        assert!(!manager.handle(&event(MOUSE_TYPE_MOVE_RELATIVE), 1, true));
        assert!(!manager.handle(&event(MOUSE_TYPE_DOWN), 1, true));
        assert!(!manager.handle(&event(MOUSE_TYPE_UP), 1, true));
    }

    #[test]
    fn plain_relative_mode_stays_on_legacy_while_game_mode_is_explicit() {
        let mut manager = Manager::default();
        let rel = MouseEvent {
            mask: MOUSE_TYPE_MOVE_RELATIVE,
            x: 10,
            y: -5,
            ..Default::default()
        };
        assert!(!manager.handle(&rel, 1, true));
        assert!(manager
            .peers
            .get(&1)
            .is_some_and(|p| p.relative && !p.game_mode && p.mouse_backend.is_none()));

        let start = MouseEvent {
            mask: MOUSE_TYPE_GAME_MODE_START,
            ..Default::default()
        };
        assert!(manager.handle(&start, 1, false));
        assert!(manager
            .peers
            .get(&1)
            .is_some_and(|p| p.relative && p.game_mode));

        let end = MouseEvent {
            mask: MOUSE_TYPE_RELATIVE_END,
            ..Default::default()
        };
        assert!(manager.handle(&end, 1, true));
        assert!(manager.peers.get(&1).is_some_and(|p| {
            !p.relative && !p.game_mode && p.mouse_backend.is_none() && p.kb_backend.is_none()
        }));
    }

    #[test]
    fn vhid_status_distinguishes_missing_disabled_error_and_ready() {
        assert_eq!(status_for(ProbeResult::NotFound, false), VhidStatus::DriverMissing);
        assert_eq!(status_for(ProbeResult::NotFound, true), VhidStatus::DriverMissing);
        assert_eq!(status_for(ProbeResult::Ready, false), VhidStatus::Disabled);
        assert_eq!(status_for(ProbeResult::OpenFailed, false), VhidStatus::Disabled);
        assert_eq!(status_for(ProbeResult::OpenFailed, true), VhidStatus::AccessError);
        assert_eq!(status_for(ProbeResult::Ready, true), VhidStatus::Ready);
    }

    #[test]
    fn key_event_to_hid_maps_standard_keys_and_excludes_unicode_and_system_functions() {
        let mut w_map = KeyEvent::new();
        w_map.mode = KeyboardMode::Map.into();
        w_map.down = true;
        w_map.set_chr(0x11); // Windows scan code for W
        assert_eq!(key_event_to_hid(&w_map), Some(HidKey::Usage(0x1A)));

        let mut shift_legacy = KeyEvent::new();
        shift_legacy.mode = KeyboardMode::Legacy.into();
        shift_legacy.set_control_key(ControlKey::Shift);
        assert_eq!(
            key_event_to_hid(&shift_legacy),
            Some(HidKey::Modifier(HID_MOD_LSHIFT))
        );

        let mut cad = KeyEvent::new();
        cad.mode = KeyboardMode::Legacy.into();
        cad.set_control_key(ControlKey::CtrlAltDel);
        assert_eq!(key_event_to_hid(&cad), None);

        let mut unicode = KeyEvent::new();
        unicode.mode = KeyboardMode::Translate.into();
        unicode.set_seq("你好".to_owned());
        assert_eq!(key_event_to_hid(&unicode), None);
    }

    #[test]
    fn game_mode_keyboard_tracks_and_neutralizes_held_keys_on_exit() {
        let mut manager = Manager::default();
        manager.peers.insert(
            1,
            Peer {
                relative: true,
                game_mode: true,
                mouse_backend: Some(ActiveBackend::Zako),
                kb_backend: Some(ActiveBackend::GvInput),
                ..Default::default()
            },
        );
        let mut w_down = KeyEvent::new();
        w_down.mode = KeyboardMode::Map.into();
        w_down.down = true;
        w_down.set_chr(0x11); // W
        assert!(manager.handle_key(&w_down, 1, true));

        let mut shift_down = KeyEvent::new();
        shift_down.mode = KeyboardMode::Legacy.into();
        shift_down.down = true;
        shift_down.set_control_key(ControlKey::Shift);
        assert!(manager.handle_key(&shift_down, 1, true));

        assert_eq!(
            held_keyboard_for(&manager.peers, ActiveBackend::GvInput),
            (HID_MOD_LSHIFT, [0x1A, 0, 0, 0, 0, 0])
        );

        manager.end(1);
        assert_eq!(
            held_keyboard_for(&manager.peers, ActiveBackend::GvInput),
            (0, [0; 6])
        );

        // Subsequent key-up after mode exit is consumed without falling through to SendInput.
        let mut w_up = w_down.clone();
        w_up.down = false;
        assert!(manager.handle_key(&w_up, 1, true));
        // Second press after mode exit falls back to SendInput because peer.kb_backend is None.
        assert!(!manager.handle_key(&w_down, 1, true));
    }

    #[test]
    fn split_mouse_sendinput_and_keyboard_vhid_work_independently() {
        let mut manager = Manager::default();
        manager.peers.insert(
            1,
            Peer {
                relative: true,
                game_mode: true,
                mouse_backend: None, // SendInput mouse
                kb_backend: Some(ActiveBackend::GvInput),
                ..Default::default()
            },
        );
        let rel = MouseEvent {
            mask: MOUSE_TYPE_MOVE_RELATIVE,
            x: 15,
            y: -8,
            ..Default::default()
        };
        // Mouse falls through to SendInput...
        assert!(!manager.handle(&rel, 1, true));

        // ...while keyboard is still routed via GvInput VHID!
        let mut a_down = KeyEvent::new();
        a_down.mode = KeyboardMode::Map.into();
        a_down.down = true;
        a_down.set_chr(0x1E); // A
        assert!(manager.handle_key(&a_down, 1, true));
        assert_eq!(
            held_keyboard_for(&manager.peers, ActiveBackend::GvInput),
            (0, [0x04, 0, 0, 0, 0, 0])
        );
    }

    #[test]
    fn atomic_probe_snapshot_and_wire_codes_are_consistent() {
        assert_eq!(
            VirtualMouseBackendPref::from_wire_code(1),
            VirtualMouseBackendPref::Zako
        );
        assert_eq!(
            VirtualMouseBackendPref::from_wire_code(2),
            VirtualMouseBackendPref::GvInput
        );
        assert_eq!(
            VirtualMouseBackendPref::from_wire_code(3),
            VirtualMouseBackendPref::ExternalPipe
        );
        assert_eq!(
            VirtualMouseBackendPref::from_wire_code(4),
            VirtualMouseBackendPref::SendInput
        );
        // Zako is mouse-only, so wire code 1 for keyboard degrades safely to SendInput.
        assert_eq!(
            VirtualKeyboardBackendPref::from_wire_code(1),
            VirtualKeyboardBackendPref::SendInput
        );

        let snap = probe_all_with(
            VirtualMouseBackendPref::Zako,
            VirtualKeyboardBackendPref::Auto,
            ZakoProbeResult::Ready,
            ProbeResult::Ready,
            ExternalPipeProbe::Unavailable,
        );
        assert_eq!(snap.zako, "ready");
        assert_eq!(snap.gvinput, "ready");
        assert_eq!(snap.uuycinput, "not_ready");
        assert_eq!(snap.host_mouse_pref, "zako");
        assert_eq!(snap.host_keyboard_pref, "auto");
        assert_eq!(snap.active_mouse_backend, "zako");
        assert_eq!(snap.active_keyboard_backend, "gvinput");
        assert_eq!(snap.vhid_status, "ready");
    }

    #[test]
    fn translate_mode_maps_numpad_extended_navigation_pause_and_f24_accurately() {
        let make_translate = |vk: u32, sc: u32| {
            let mut e = KeyEvent::new();
            e.mode = KeyboardMode::Translate.into();
            e.down = true;
            e.set_chr((vk << 16) | sc);
            e
        };
        // Numpad 0..9 + Decimal + Divide
        assert_eq!(key_event_to_hid(&make_translate(0x60, 0x52)), Some(HidKey::Usage(0x62))); // Kp0
        assert_eq!(key_event_to_hid(&make_translate(0x65, 0x4C)), Some(HidKey::Usage(0x5D))); // Kp5
        assert_eq!(key_event_to_hid(&make_translate(0x6E, 0x53)), Some(HidKey::Usage(0x63))); // KpDecimal
        assert_eq!(key_event_to_hid(&make_translate(0x6F, 0x35)), Some(HidKey::Usage(0x54))); // KpDivide
        // Extended navigation keys must NOT be confused with Numpad when Translate sends VK
        assert_eq!(key_event_to_hid(&make_translate(0x2E, 0x53)), Some(HidKey::Usage(0x4C))); // Delete
        assert_eq!(key_event_to_hid(&make_translate(0x2D, 0x52)), Some(HidKey::Usage(0x49))); // Insert
        assert_eq!(key_event_to_hid(&make_translate(0x26, 0x48)), Some(HidKey::Usage(0x52))); // UpArrow
        assert_eq!(key_event_to_hid(&make_translate(0x13, 0x45)), Some(HidKey::Usage(0x48))); // Pause
        assert_eq!(key_event_to_hid(&make_translate(0x2C, 0x37)), Some(HidKey::Usage(0x46))); // PrintScreen
        // F24 maps to 0x73 (usable on UUYCInput; gracefully falls back on gvinput's 0x65 cap)
        assert_eq!(key_event_to_hid(&make_translate(0x87, 0x76)), Some(HidKey::Usage(0x73)));
    }

    #[test]
    fn hid_lock_sync_identifies_sensitive_usages_and_debounces_rapid_repeats() {
        assert!(is_numlock_sensitive_usage(0x59)); // Kp1
        assert!(is_numlock_sensitive_usage(0x62)); // Kp0
        assert!(is_numlock_sensitive_usage(0x63)); // KpDecimal
        assert!(!is_numlock_sensitive_usage(0x53)); // NumLock itself
        assert!(!is_numlock_sensitive_usage(0x54)); // KpDivide
        assert!(!is_numlock_sensitive_usage(0x58)); // KpEnter
        assert!(is_capslock_sensitive_usage(0x04)); // A
        assert!(is_capslock_sensitive_usage(0x1D)); // Z
        assert!(!is_capslock_sensitive_usage(0x1E)); // 1

        let t0 = Instant::now();
        // Host NumLock ON, controller NumLock OFF -> needs one persistent toggle.
        assert!(should_toggle_lock_state(false, true, None, t0));
        // Rapid repeat 30ms later while OS GetKeyState still reads true -> debounced!
        assert!(!should_toggle_lock_state(
            false,
            true,
            Some((false, t0)),
            t0 + Duration::from_millis(30)
        ));
        // After OS updates to false (or after debounce expires), stays aligned with zero toggle.
        assert!(!should_toggle_lock_state(
            false,
            false,
            Some((false, t0)),
            t0 + Duration::from_millis(200)
        ));
        // Mid-session controller turns NumLock ON while host is OFF -> toggles once to ON.
        assert!(should_toggle_lock_state(
            true,
            false,
            Some((false, t0)),
            t0 + Duration::from_millis(200)
        ));
        // Both ON or both OFF -> no-op.
        assert!(!should_toggle_lock_state(true, true, None, t0));
        assert!(!should_toggle_lock_state(false, false, None, t0));
    }
}
