//! Windows controller-side physical gamepad capture (native XInput 1..4 slots)
//! with rumble feedback playback and zero external dependencies.

use base::message_proto::{
    gamepad_feedback, GamepadArrival, GamepadEvent, GamepadFeedback, GamepadKind, GamepadRemove,
    GamepadState,
};
use hbb_common::log;
use std::{
    ffi::c_void,
    mem,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use winapi::um::libloaderapi::{GetProcAddress, LoadLibraryA};
use windows::Win32::UI::Input::XboxController::{XINPUT_STATE, XINPUT_VIBRATION};

use super::gamepad_vigem::{CAP_RUMBLE, MAX_GAMEPAD_SLOTS};

const ERROR_SUCCESS: u32 = 0;
const POLL_INTERVAL: Duration = Duration::from_millis(8); // 125 Hz

type FnXInputGetState = unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32;
type FnXInputSetState = unsafe extern "system" fn(u32, *const XINPUT_VIBRATION) -> u32;

struct XInputApis {
    get_state: Option<FnXInputGetState>,
    set_state: Option<FnXInputSetState>,
}

unsafe impl Send for XInputApis {}
unsafe impl Sync for XInputApis {}

impl XInputApis {
    fn load() -> Self {
        const DLLS: &[&[u8]] = &[
            b"xinput1_4.dll\0",
            b"xinput1_3.dll\0",
            b"xinput9_1_0.dll\0",
        ];
        unsafe {
            for dll in DLLS {
                let hmod = LoadLibraryA(dll.as_ptr() as *const i8);
                if hmod.is_null() {
                    continue;
                }
                let p_get = GetProcAddress(hmod, b"XInputGetState\0".as_ptr() as *const i8)
                    as *const c_void;
                let p_set = GetProcAddress(hmod, b"XInputSetState\0".as_ptr() as *const i8)
                    as *const c_void;
                if !p_get.is_null() {
                    return Self {
                        get_state: Some(mem::transmute(p_get)),
                        set_state: (!p_set.is_null()).then(|| mem::transmute(p_set)),
                    };
                }
            }
            Self {
                get_state: None,
                set_state: None,
            }
        }
    }
}

fn xinput() -> &'static XInputApis {
    static API: OnceLock<XInputApis> = OnceLock::new();
    API.get_or_init(XInputApis::load)
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct RawPadSnapshot {
    buttons: u16,
    lt: u8,
    rt: u8,
    lx: i16,
    ly: i16,
    rx: i16,
    ry: i16,
}

impl RawPadSnapshot {
    fn to_proto(self, slot: u32) -> GamepadState {
        GamepadState {
            slot,
            buttons: self.buttons as u32,
            left_trigger: self.lt as u32,
            right_trigger: self.rt as u32,
            left_stick_x: self.lx as i32,
            left_stick_y: self.ly as i32,
            right_stick_x: self.rx as i32,
            right_stick_y: self.ry as i32,
            ..Default::default()
        }
    }
}

pub struct SessionGamepadCapture {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SessionGamepadCapture {
    pub fn start<F>(mut on_event: F) -> Option<Self>
    where
        F: FnMut(GamepadEvent) + Send + 'static,
    {
        let get_state = xinput().get_state?;
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let paused_bg = paused.clone();

        let thread = thread::Builder::new()
            .name("win-xinput-capture".to_owned())
            .spawn(move || {
                let mut connected = [false; MAX_GAMEPAD_SLOTS as usize];
                let mut last_state = [RawPadSnapshot::default(); MAX_GAMEPAD_SLOTS as usize];

                while !stop_bg.load(Ordering::Acquire) {
                    let is_paused = paused_bg.load(Ordering::Acquire);
                    for slot in 0..MAX_GAMEPAD_SLOTS {
                        let idx = slot as usize;
                        let mut xstate: XINPUT_STATE = unsafe { mem::zeroed() };
                        let rc = unsafe { get_state(slot, &mut xstate) };
                        if rc == ERROR_SUCCESS {
                            if !connected[idx] {
                                connected[idx] = true;
                                last_state[idx] = RawPadSnapshot::default();
                                let mut evt = GamepadEvent::new();
                                evt.set_arrival(GamepadArrival {
                                    slot,
                                    kind: GamepadKind::GAMEPAD_KIND_XBOX360.into(),
                                    capabilities: CAP_RUMBLE,
                                    name: format!("XInput Controller #{}", slot + 1),
                                    ..Default::default()
                                });
                                on_event(evt);
                            }
                            let cur = if is_paused {
                                RawPadSnapshot::default()
                            } else {
                                RawPadSnapshot {
                                    buttons: xstate.Gamepad.wButtons.0,
                                    lt: xstate.Gamepad.bLeftTrigger,
                                    rt: xstate.Gamepad.bRightTrigger,
                                    lx: xstate.Gamepad.sThumbLX,
                                    ly: xstate.Gamepad.sThumbLY,
                                    rx: xstate.Gamepad.sThumbRX,
                                    ry: xstate.Gamepad.sThumbRY,
                                }
                            };
                            if cur != last_state[idx] {
                                last_state[idx] = cur;
                                let mut evt = GamepadEvent::new();
                                evt.set_state(cur.to_proto(slot));
                                on_event(evt);
                            }
                        } else if connected[idx] {
                            connected[idx] = false;
                            last_state[idx] = RawPadSnapshot::default();
                            let mut evt = GamepadEvent::new();
                            evt.set_remove(GamepadRemove {
                                slot,
                                remove_all: false,
                                ..Default::default()
                            });
                            on_event(evt);
                        }
                    }
                    thread::sleep(POLL_INTERVAL);
                }

                // Cleanly detach all slots and stop any active local rumble motors on exit.
                if connected.iter().any(|&c| c) {
                    let mut evt = GamepadEvent::new();
                    evt.set_remove(GamepadRemove {
                        slot: 0,
                        remove_all: true,
                        ..Default::default()
                    });
                    on_event(evt);
                    for slot in 0..MAX_GAMEPAD_SLOTS {
                        if connected[slot as usize] {
                            set_local_rumble(slot, 0, 0);
                        }
                    }
                }
            })
            .ok()?;

        log::info!("Started Windows XInput gamepad capture loop");
        Some(Self {
            stop,
            paused,
            thread: Some(thread),
        })
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn apply_feedback(&self, fb: &GamepadFeedback) {
        if let Some(gamepad_feedback::Union::Rumble(r)) = &fb.union {
            set_local_rumble(
                r.slot,
                r.low_freq.min(u16::MAX as u32) as u16,
                r.high_freq.min(u16::MAX as u32) as u16,
            );
        }
    }
}

impl Drop for SessionGamepadCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn set_local_rumble(slot: u32, left_motor: u16, right_motor: u16) {
    if slot >= MAX_GAMEPAD_SLOTS {
        return;
    }
    if let Some(set_state) = xinput().set_state {
        let vib = XINPUT_VIBRATION {
            wLeftMotorSpeed: left_motor,
            wRightMotorSpeed: right_motor,
        };
        unsafe {
            let _ = set_state(slot, &vib);
        }
    }
}
