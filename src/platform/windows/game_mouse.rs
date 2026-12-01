use super::gvinput_device::GvInputDevice;
use crate::common::input::*;
use base::{config::keys::OPTION_ENABLE_GAMEVIEWER_VHID, message_proto::MouseEvent};
use hbb_common::config::Config;
use std::{collections::HashMap, sync::Mutex};

#[derive(Default)]
struct Peer {
    relative: bool,
    game_mode: bool,
    hid: bool,
    failed: bool,
    legacy_buttons: u8,
    hid_buttons: u8,
    released_buttons: u8,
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

impl Manager {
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
                        "GameViewer HID input failed; releasing buttons before fallback: {}",
                        error
                    );
                    for peer in self.peers.values_mut().filter(|p| p.hid) {
                        peer.failed = true;
                        peer.released_buttons |= peer.hid_buttons;
                        peer.hid_buttons = 0;
                    }
                    self.recover_failed_device();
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
            peer.relative = false;
            peer.game_mode = false;
            peer.hid = false;
            peer.failed = false;
            if had_buttons {
                self.send(0, 0, 0);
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
}

/// Returns true when the event was consumed, including an ambiguous HID failure.
pub(crate) fn handle(evt: &MouseEvent, conn: i32) -> bool {
    let mut manager = MANAGER.lock().unwrap();
    let enabled = manager.enabled_override.unwrap_or_else(enabled);
    manager.handle(evt, conn, enabled)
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
}
