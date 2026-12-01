use super::gvinput_device::{GvInputDevice, ProbeResult, MAX_HID_KEYBOARD_USAGE};
use crate::common::input::*;
use base::{
    config::keys::OPTION_ENABLE_GAMEVIEWER_VHID,
    message_proto::{key_event, ControlKey, KeyEvent, KeyboardMode, MouseEvent},
};
use hbb_common::config::Config;
use std::{collections::HashMap, sync::Mutex};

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
        _ => None,
    }
}

pub(crate) fn key_event_to_hid(evt: &KeyEvent) -> Option<HidKey> {
    let key = match evt.mode.enum_value_or(KeyboardMode::Legacy) {
        KeyboardMode::Map => match &evt.union {
            Some(key_event::Union::Chr(code)) => rdev_key_to_hid(rdev::win_key_from_scancode(*code)),
            _ => None,
        },
        KeyboardMode::Translate => match &evt.union {
            Some(key_event::Union::Chr(code)) => {
                let scan = match code >> 16 {
                    0 => *code,
                    vk => rdev::vk_to_scancode(vk as _),
                };
                if scan == 0 {
                    None
                } else {
                    rdev_key_to_hid(rdev::win_key_from_scancode(scan))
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
        Some(HidKey::Usage(u)) if u == 0 || u > MAX_HID_KEYBOARD_USAGE => None,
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

pub(crate) fn status() -> VhidStatus {
    status_for(GvInputDevice::probe(), enabled())
}

#[derive(Default)]
struct Peer {
    relative: bool,
    game_mode: bool,
    hid: bool,
    failed: bool,
    legacy_buttons: u8,
    hid_buttons: u8,
    released_buttons: u8,
    hid_modifiers: u8,
    hid_keys: Vec<u8>,
    released_modifiers: u8,
    released_keys: Vec<u8>,
}

#[derive(Default)]
struct Manager {
    peers: HashMap<i32, Peer>,
    device: Option<GvInputDevice>,
    enabled_override: Option<bool>,
}

lazy_static::lazy_static! {
    static ref MANAGER: Mutex<Manager> = Mutex::new(Manager::default());
}

pub(crate) fn enabled() -> bool {
    Config::get_option(OPTION_ENABLE_GAMEVIEWER_VHID) == "Y"
}

pub(crate) fn should_reset_for_options(options: &HashMap<String, String>) -> bool {
    use base::config::keys::OPTION_ENABLE_KEYBOARD;
    let keyboard_enabled =
        |value: &str| hbb_common::config::option2bool(OPTION_ENABLE_KEYBOARD, value);
    enabled()
        && (options
            .get(OPTION_ENABLE_GAMEVIEWER_VHID)
            .map(String::as_str)
            != Some("Y")
            || (keyboard_enabled(&Config::get_option(OPTION_ENABLE_KEYBOARD))
                && !keyboard_enabled(
                    options
                        .get(OPTION_ENABLE_KEYBOARD)
                        .map(String::as_str)
                        .unwrap_or_default(),
                )))
}

// The authenticated portable IPC sender owns the host setting. The elevated
// process must not depend on its possibly stale in-memory Config snapshot.
pub(crate) fn set_enabled_override(enabled: bool) {
    MANAGER.lock().unwrap().enabled_override = Some(enabled);
}

fn held_buttons(peers: &HashMap<i32, Peer>) -> u8 {
    peers.values().fold(0, |held, peer| held | peer.hid_buttons)
}

fn held_keyboard(peers: &HashMap<i32, Peer>) -> (u8, [u8; 6]) {
    let mut modifiers = 0u8;
    let mut keys = [0u8; 6];
    let mut count = 0usize;
    for peer in peers.values() {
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
    fn mark_hid_failed(&mut self) {
        for peer in self.peers.values_mut().filter(|p| p.hid) {
            peer.failed = true;
            peer.released_buttons |= peer.hid_buttons;
            peer.hid_buttons = 0;
            neutralize_peer_hid_keys(peer);
        }
        self.recover_failed_device();
    }

    fn send(&mut self, dx: i32, dy: i32, wheel: i32) -> bool {
        let buttons = held_buttons(&self.peers);
        if let Some(device) = self.device.as_mut() {
            match device.send(buttons, dx, dy, wheel) {
                Ok(_) => return true,
                Err(error) => {
                    // A failed WriteFile can be ambiguous, even with no completed
                    // reports. Never replay movement or fall through to SendInput.
                    hbb_common::throttled_log!(
                        std::time::Duration::from_secs(60),
                        warn,
                        "GameViewer HID input failed; releasing buttons/keys before fallback: {}",
                        error
                    );
                    self.mark_hid_failed();
                }
            }
        }
        false
    }

    fn send_keyboard(&mut self) -> bool {
        let (modifiers, keys) = held_keyboard(&self.peers);
        if let Some(device) = self.device.as_mut() {
            match device.send_keyboard(modifiers, keys) {
                Ok(()) => return true,
                Err(error) => {
                    hbb_common::throttled_log!(
                        std::time::Duration::from_secs(60),
                        warn,
                        "GameViewer HID keyboard failed; releasing buttons/keys before fallback: {}",
                        error
                    );
                    self.mark_hid_failed();
                }
            }
        }
        false
    }

    fn recover_failed_device(&mut self) -> bool {
        if let Some(device) = self.device.as_mut() {
            if let Err(error) = device.release() {
                hbb_common::throttled_log!(
                    std::time::Duration::from_secs(60),
                    warn,
                    "GameViewer HID release after failure failed: {}",
                    error
                );
                return false;
            }
        }
        self.device = None;
        // Keep the current relative mode on the legacy path after retiring its
        // HID handle. Its next fresh mode entry may try opening the driver again.
        for peer in self.peers.values_mut().filter(|peer| peer.failed) {
            peer.hid = false;
            peer.failed = false;
        }
        true
    }

    fn end(&mut self, conn: i32) {
        if let Some(peer) = self.peers.get_mut(&conn) {
            let had_buttons = peer.hid_buttons != 0;
            peer.released_buttons |= peer.hid_buttons;
            peer.hid_buttons = 0;
            let had_keys = neutralize_peer_hid_keys(peer);
            peer.relative = false;
            peer.game_mode = false;
            peer.hid = false;
            peer.failed = false;
            if had_buttons {
                self.send(0, 0, 0);
            }
            if had_keys {
                self.send_keyboard();
            }
        }
        if !self.peers.values().any(|peer| peer.hid) {
            self.device = None;
        }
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

        let hid_available =
            !self.peers.values().any(|peer| peer.failed) || self.recover_failed_device();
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
            // Game Mouse Mode explicitly requests gvinput VHID while keeping plain
            // Relative Mouse Mode on the original SendInput backend.
            if peer.relative && !peer.game_mode {
                self.end(conn);
            }
            let peer = self.peers.entry(conn).or_default();
            peer.relative = true;
            peer.game_mode = true;
            if enabled && hid_available && peer.legacy_buttons == 0 && !peer.hid {
                if self.device.is_none() {
                    match GvInputDevice::open() {
                        Ok(device) => self.device = Some(device),
                        Err(error) => hbb_common::throttled_log!(
                            std::time::Duration::from_secs(60),
                            debug,
                            "GameViewer HID unavailable for game mouse mode: {}",
                            error
                        ),
                    }
                }
                peer.hid = self.device.is_some();
            }
            return true;
        }
        if typ == MOUSE_TYPE_MOVE_RELATIVE && !peer.relative {
            peer.relative = true;
            // Plain Relative Mouse Mode (without MOUSE_TYPE_GAME_MODE_START) stays on the
            // original RustDesk SendInput backend so both modes remain distinct.
        }
        if !peer.hid {
            if typ == MOUSE_TYPE_DOWN {
                peer.legacy_buttons |= button;
            } else if typ == MOUSE_TYPE_UP {
                peer.legacy_buttons &= !button;
            }
            return false;
        }
        if peer.failed {
            return matches!(
                typ,
                MOUSE_TYPE_MOVE_RELATIVE
                    | MOUSE_TYPE_DOWN
                    | MOUSE_TYPE_UP
                    | MOUSE_TYPE_WHEEL
                    | MOUSE_TYPE_TRACKPAD
            );
        }
        let (dx, dy, wheel) = match typ {
            MOUSE_TYPE_MOVE_RELATIVE => (evt.x.clamp(-10000, 10000), evt.y.clamp(-10000, 10000), 0),
            MOUSE_TYPE_DOWN => {
                peer.hid_buttons |= button;
                (0, 0, 0)
            }
            MOUSE_TYPE_UP => {
                peer.hid_buttons &= !button;
                (0, 0, 0)
            }
            // Legacy gvinput has no horizontal wheel or trackpad report. Keep
            // those events on the existing path; vertical wheel uses steps.
            MOUSE_TYPE_WHEEL if evt.x == 0 => (0, 0, evt.y),
            _ => return false,
        };
        self.send(dx, dy, wheel);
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
        if !peer.hid || !peer.game_mode {
            return false;
        }
        if peer.failed {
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
        if changed {
            self.send_keyboard();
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

/// Returns true when the keyboard event was consumed by gvinput VHID (or neutralized after exit).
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
                hid_buttons: 1,
                ..Default::default()
            },
        );
        peers.insert(
            2,
            Peer {
                hid_buttons: 3,
                ..Default::default()
            },
        );
        peers.remove(&2);
        assert_eq!(held_buttons(&peers), 1);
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
                hid: true,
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
                hid: true,
                failed: true,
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
        assert!(manager.peers.get(&1).is_some_and(|p| p.relative && !p.game_mode && !p.hid));

        let start = MouseEvent {
            mask: MOUSE_TYPE_GAME_MODE_START,
            ..Default::default()
        };
        assert!(manager.handle(&start, 1, false));
        assert!(manager.peers.get(&1).is_some_and(|p| p.relative && p.game_mode));

        let end = MouseEvent {
            mask: MOUSE_TYPE_RELATIVE_END,
            ..Default::default()
        };
        assert!(manager.handle(&end, 1, true));
        assert!(manager.peers.get(&1).is_some_and(|p| !p.relative && !p.game_mode && !p.hid));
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
                hid: true,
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
            held_keyboard(&manager.peers),
            (HID_MOD_LSHIFT, [0x1A, 0, 0, 0, 0, 0])
        );

        manager.end(1);
        assert_eq!(held_keyboard(&manager.peers), (0, [0; 6]));

        // Subsequent key-up after mode exit is consumed without falling through to SendInput.
        let mut w_up = w_down.clone();
        w_up.down = false;
        assert!(manager.handle_key(&w_up, 1, true));
        // Second press after mode exit falls back to SendInput because peer.hid is now false.
        assert!(!manager.handle_key(&w_down, 1, true));
    }
}
