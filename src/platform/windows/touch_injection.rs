//! Systematic multi-backend Windows native Multi-Touch & Pen injection engine.
//!
//! Backends (selectable via `touch-injection-backend` = `auto` | `synthetic_pointer`
//! | `touch_injection` | `disabled`):
//! 1. `SyntheticPointer` (Win10 1809+ preferred): `CreateSyntheticPointerDevice` /
//!    `InjectSyntheticPointerInput` / `DestroySyntheticPointerDevice` — supports
//!    10-point multi-touch AND native `PT_PEN`, per-connection handles, zero drivers.
//! 2. `LegacyTouchInjection` (Win8+ / GV 4.48 compatible): `InitializeTouchInjection(10, 1)`
//!    / `InjectTouchInput` — 10-point multi-touch fallback for older OS or app compat.
//!
//! Includes Sunshine's critical Windows invariants: contiguous active-slot compaction,
//! edge-flag clearing, 50 ms stationary keep-alive repeat (preventing ~1 s OS timeout),
//! multi-monitor viewport mapping, UAC desktop sync, and disconnect `cancel_all`.

use base::{
    config::keys::OPTION_TOUCH_INJECTION_BACKEND,
    message_proto::{MultiTouchFrame, PenEvent, TouchContact, TouchPhase},
};
use hbb_common::{config::Config, log};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    ffi::c_void,
    mem,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use winapi::um::libloaderapi::{GetModuleHandleA, GetProcAddress};
use windows::Win32::{
    Foundation::{POINT, RECT},
    UI::{
        Controls::{
            HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_DEFAULT, POINTER_FEEDBACK_MODE,
            POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
        },
        Input::Pointer::{
            POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE,
            POINTER_FLAG_NONE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_FLAGS,
            POINTER_PEN_INFO, POINTER_TOUCH_INFO,
        },
        WindowsAndMessaging::{
            GetSystemMetrics, PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED,
            PEN_MASK_PRESSURE, PEN_MASK_ROTATION, PEN_MASK_TILT_X, PEN_MASK_TILT_Y,
            POINTER_INPUT_TYPE, PT_PEN, PT_TOUCH, SM_CXSCREEN, SM_CYSCREEN,
            TOUCH_MASK_CONTACTAREA, TOUCH_MASK_NONE, TOUCH_MASK_ORIENTATION, TOUCH_MASK_PRESSURE,
        },
    },
};
use windows_core::BOOL;

const TOUCH_FEEDBACK_DEFAULT: u32 = 0x1;

pub const MAX_TOUCH_CONTACTS: usize = 10;
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(50);
const KEEPALIVE_STALE_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_KEEPALIVE_FAILURES: u32 = 10;

const EDGE_TRIGGERED_FLAGS: u32 =
    POINTER_FLAG_DOWN.0 | POINTER_FLAG_UP.0 | POINTER_FLAG_CANCELED.0 | POINTER_FLAG_UPDATE.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchBackendPreference {
    Auto,
    SyntheticPointer,
    LegacyTouchInjection,
    Disabled,
}

impl TouchBackendPreference {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "synthetic_pointer" | "synthetic" => Self::SyntheticPointer,
            "touch_injection" | "legacy_touch" | "legacy" => Self::LegacyTouchInjection,
            "disabled" | "off" | "none" => Self::Disabled,
            _ => Self::Auto,
        }
    }

    pub fn from_config() -> Self {
        Self::parse(&Config::get_option(OPTION_TOUCH_INJECTION_BACKEND))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveTouchBackendKind {
    SyntheticPointer,
    LegacyTouchInjection,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TouchCapabilities {
    pub multi_touch: bool,
    pub pen: bool,
    pub max_contacts: u32,
    pub active_backend: ActiveTouchBackendKind,
    pub configured_backend: TouchBackendPreference,
    pub synthetic_pointer_available: bool,
    pub legacy_touch_injection_available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl DisplayRect {
    pub fn map_normalized(&self, nx: f32, ny: f32) -> (i32, i32) {
        let cx = nx.clamp(0.0, 1.0);
        let cy = ny.clamp(0.0, 1.0);
        let w = self.width.max(1) as f64;
        let h = self.height.max(1) as f64;
        let px = self.x + (cx as f64 * (w - 1.0)).round() as i32;
        let py = self.y + (cy as f64 * (h - 1.0)).round() as i32;
        (px, py)
    }

    pub fn contact_rect(&self, px: i32, py: i32, norm_w: f32, norm_h: f32) -> Option<RECT> {
        if norm_w <= 0.0 || norm_h <= 0.0 {
            return None;
        }
        let half_w = ((norm_w.clamp(0.0, 1.0) * self.width.max(1) as f32) * 0.5)
            .round()
            .max(1.0) as i32;
        let half_h = ((norm_h.clamp(0.0, 1.0) * self.height.max(1) as f32) * 0.5)
            .round()
            .max(1.0) as i32;
        let min_x = self.x;
        let max_x = self.x + self.width.max(1);
        let min_y = self.y;
        let max_y = self.y + self.height.max(1);
        Some(RECT {
            left: (px - half_w).clamp(min_x, max_x),
            top: (py - half_h).clamp(min_y, max_y),
            right: (px + half_w).clamp(min_x, max_x),
            bottom: (py + half_h).clamp(min_y, max_y),
        })
    }
}

type FnCreateSyntheticPointerDevice =
    unsafe extern "system" fn(POINTER_INPUT_TYPE, u32, POINTER_FEEDBACK_MODE) -> HSYNTHETICPOINTERDEVICE;
type FnInjectSyntheticPointerInput =
    unsafe extern "system" fn(HSYNTHETICPOINTERDEVICE, *const POINTER_TYPE_INFO, u32) -> BOOL;
type FnDestroySyntheticPointerDevice = unsafe extern "system" fn(HSYNTHETICPOINTERDEVICE);
type FnInitializeTouchInjection = unsafe extern "system" fn(u32, u32) -> BOOL;
type FnInjectTouchInput = unsafe extern "system" fn(u32, *const POINTER_TOUCH_INFO) -> BOOL;

struct User32TouchApis {
    create_synthetic: Option<FnCreateSyntheticPointerDevice>,
    inject_synthetic: Option<FnInjectSyntheticPointerInput>,
    destroy_synthetic: Option<FnDestroySyntheticPointerDevice>,
    init_touch_injection: Option<FnInitializeTouchInjection>,
    inject_touch_input: Option<FnInjectTouchInput>,
}

unsafe impl Send for User32TouchApis {}
unsafe impl Sync for User32TouchApis {}

impl User32TouchApis {
    fn load() -> Self {
        unsafe {
            let hmod = GetModuleHandleA(b"user32.dll\0".as_ptr() as *const i8);
            if hmod.is_null() {
                return Self {
                    create_synthetic: None,
                    inject_synthetic: None,
                    destroy_synthetic: None,
                    init_touch_injection: None,
                    inject_touch_input: None,
                };
            }
            let get = |name: &[u8]| -> *const c_void {
                GetProcAddress(hmod, name.as_ptr() as *const i8) as *const c_void
            };
            let p_create = get(b"CreateSyntheticPointerDevice\0");
            let p_inject = get(b"InjectSyntheticPointerInput\0");
            let p_destroy = get(b"DestroySyntheticPointerDevice\0");
            let p_init_ti = get(b"InitializeTouchInjection\0");
            let p_inject_ti = get(b"InjectTouchInput\0");

            Self {
                create_synthetic: (!p_create.is_null()).then(|| mem::transmute(p_create)),
                inject_synthetic: (!p_inject.is_null()).then(|| mem::transmute(p_inject)),
                destroy_synthetic: (!p_destroy.is_null()).then(|| mem::transmute(p_destroy)),
                init_touch_injection: (!p_init_ti.is_null()).then(|| mem::transmute(p_init_ti)),
                inject_touch_input: (!p_inject_ti.is_null()).then(|| mem::transmute(p_inject_ti)),
            }
        }
    }

    fn has_synthetic(&self) -> bool {
        self.create_synthetic.is_some()
            && self.inject_synthetic.is_some()
            && self.destroy_synthetic.is_some()
    }

    fn has_legacy_touch(&self) -> bool {
        self.init_touch_injection.is_some() && self.inject_touch_input.is_some()
    }
}

fn apis() -> &'static User32TouchApis {
    static APIS: OnceLock<User32TouchApis> = OnceLock::new();
    APIS.get_or_init(User32TouchApis::load)
}

pub fn select_touch_backend(
    pref: TouchBackendPreference,
    has_synthetic: bool,
    has_legacy_touch: bool,
) -> ActiveTouchBackendKind {
    match pref {
        TouchBackendPreference::Disabled => ActiveTouchBackendKind::Unavailable,
        TouchBackendPreference::SyntheticPointer => {
            if has_synthetic {
                ActiveTouchBackendKind::SyntheticPointer
            } else {
                ActiveTouchBackendKind::Unavailable
            }
        }
        TouchBackendPreference::LegacyTouchInjection => {
            if has_legacy_touch {
                ActiveTouchBackendKind::LegacyTouchInjection
            } else {
                ActiveTouchBackendKind::Unavailable
            }
        }
        TouchBackendPreference::Auto => {
            if has_synthetic {
                ActiveTouchBackendKind::SyntheticPointer
            } else if has_legacy_touch {
                ActiveTouchBackendKind::LegacyTouchInjection
            } else {
                ActiveTouchBackendKind::Unavailable
            }
        }
    }
}

pub fn capabilities() -> TouchCapabilities {
    let api = apis();
    let configured_backend = TouchBackendPreference::from_config();
    let active_backend =
        select_touch_backend(configured_backend, api.has_synthetic(), api.has_legacy_touch());
    TouchCapabilities {
        multi_touch: active_backend != ActiveTouchBackendKind::Unavailable,
        pen: active_backend == ActiveTouchBackendKind::SyntheticPointer,
        max_contacts: if active_backend != ActiveTouchBackendKind::Unavailable {
            MAX_TOUCH_CONTACTS as u32
        } else {
            0
        },
        active_backend,
        configured_backend,
        synthetic_pointer_available: api.has_synthetic(),
        legacy_touch_injection_available: api.has_legacy_touch(),
    }
}

#[derive(Clone, Copy)]
struct ActiveContactSlot {
    client_id: u32,
    touch_info: POINTER_TOUCH_INFO,
    ended: bool,
}

/// Pure, unit-testable contiguous touch contact table enforcing Windows' slot
/// compaction and edge-triggered flag clearing rules.
#[derive(Default)]
struct ContactTable {
    slots: Vec<ActiveContactSlot>,
}

impl ContactTable {
    fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    fn apply_contact(&mut self, contact: &TouchContact, viewport: DisplayRect) -> bool {
        let phase = contact
            .phase
            .enum_value()
            .unwrap_or(TouchPhase::TOUCH_PHASE_UNKNOWN);
        let (px, py) = viewport.map_normalized(contact.x, contact.y);

        // Find existing slot or allocate new one for DOWN/HOVER.
        let existing_idx = self.slots.iter().position(|s| s.client_id == contact.id);
        let slot_idx = match existing_idx {
            Some(idx) => idx,
            None => {
                if !matches!(
                    phase,
                    TouchPhase::TOUCH_PHASE_DOWN | TouchPhase::TOUCH_PHASE_HOVER
                ) {
                    return false;
                }
                if self.slots.len() >= MAX_TOUCH_CONTACTS {
                    return false;
                }
                let mut ti: POINTER_TOUCH_INFO = unsafe { mem::zeroed() };
                ti.pointerInfo.pointerType = PT_TOUCH;
                ti.pointerInfo.pointerId = contact.id;
                ti.pointerInfo.pointerFlags = POINTER_FLAG_NONE;
                self.slots.push(ActiveContactSlot {
                    client_id: contact.id,
                    touch_info: ti,
                    ended: false,
                });
                self.slots.len() - 1
            }
        };

        let slot = &mut self.slots[slot_idx];
        let pinfo = &mut slot.touch_info.pointerInfo;
        pinfo.pointerType = PT_TOUCH;
        pinfo.pointerId = contact.id;
        // Clear any stale edge flags before applying this frame's transition.
        pinfo.pointerFlags = POINTER_FLAGS(pinfo.pointerFlags.0 & !EDGE_TRIGGERED_FLAGS);

        match phase {
            TouchPhase::TOUCH_PHASE_DOWN => {
                pinfo.pointerFlags = POINTER_FLAGS(
                    pinfo.pointerFlags.0
                        | POINTER_FLAG_INRANGE.0
                        | POINTER_FLAG_INCONTACT.0
                        | POINTER_FLAG_DOWN.0,
                );
                pinfo.ptPixelLocation = POINT { x: px, y: py };
                slot.ended = false;
            }
            TouchPhase::TOUCH_PHASE_MOVE => {
                pinfo.pointerFlags = POINTER_FLAGS(
                    pinfo.pointerFlags.0
                        | POINTER_FLAG_INRANGE.0
                        | POINTER_FLAG_INCONTACT.0
                        | POINTER_FLAG_UPDATE.0,
                );
                pinfo.ptPixelLocation = POINT { x: px, y: py };
                slot.ended = false;
            }
            TouchPhase::TOUCH_PHASE_HOVER => {
                pinfo.pointerFlags = POINTER_FLAGS(
                    (pinfo.pointerFlags.0 & !POINTER_FLAG_INCONTACT.0)
                        | POINTER_FLAG_INRANGE.0
                        | POINTER_FLAG_UPDATE.0,
                );
                pinfo.ptPixelLocation = POINT { x: px, y: py };
                slot.ended = false;
            }
            TouchPhase::TOUCH_PHASE_UP => {
                pinfo.pointerFlags = POINTER_FLAGS(
                    (pinfo.pointerFlags.0 & !(POINTER_FLAG_INCONTACT.0 | POINTER_FLAG_INRANGE.0))
                        | POINTER_FLAG_UP.0,
                );
                slot.ended = true;
            }
            TouchPhase::TOUCH_PHASE_CANCEL => {
                let was_contact = (pinfo.pointerFlags.0 & POINTER_FLAG_INCONTACT.0) != 0;
                let end_edge = if was_contact {
                    POINTER_FLAG_UP.0
                } else {
                    POINTER_FLAG_UPDATE.0
                };
                pinfo.pointerFlags = POINTER_FLAGS(
                    (pinfo.pointerFlags.0 & !(POINTER_FLAG_INCONTACT.0 | POINTER_FLAG_INRANGE.0))
                        | end_edge
                        | POINTER_FLAG_CANCELED.0,
                );
                slot.ended = true;
            }
            TouchPhase::TOUCH_PHASE_UNKNOWN => return false,
        }

        let in_contact = (pinfo.pointerFlags.0 & POINTER_FLAG_INCONTACT.0) != 0;
        let mut mask = TOUCH_MASK_NONE;
        if in_contact {
            if contact.pressure > 0.0 {
                mask |= TOUCH_MASK_PRESSURE;
                slot.touch_info.pressure = (contact.pressure.clamp(0.0, 1.0) * 1024.0).round() as u32;
            } else {
                slot.touch_info.pressure = 512;
            }
            if let Some(rc) =
                viewport.contact_rect(px, py, contact.contact_width, contact.contact_height)
            {
                slot.touch_info.rcContact = rc;
                mask |= TOUCH_MASK_CONTACTAREA;
            } else {
                slot.touch_info.rcContact = RECT::default();
            }
        } else {
            slot.touch_info.pressure = 0;
            slot.touch_info.rcContact = RECT::default();
        }
        if contact.orientation >= 0 {
            mask |= TOUCH_MASK_ORIENTATION;
            slot.touch_info.orientation = (contact.orientation as u32) % 360;
        } else {
            slot.touch_info.orientation = 0;
        }
        slot.touch_info.touchMask = mask;
        true
    }

    fn prepare_cancel_all(&mut self) -> bool {
        if self.slots.is_empty() {
            return false;
        }
        for slot in &mut self.slots {
            let pinfo = &mut slot.touch_info.pointerInfo;
            let was_contact = (pinfo.pointerFlags.0 & POINTER_FLAG_INCONTACT.0) != 0;
            let end_edge = if was_contact {
                POINTER_FLAG_UP.0
            } else {
                POINTER_FLAG_UPDATE.0
            };
            pinfo.pointerFlags = POINTER_FLAGS(
                (pinfo.pointerFlags.0
                    & !(POINTER_FLAG_INCONTACT.0 | POINTER_FLAG_INRANGE.0 | EDGE_TRIGGERED_FLAGS))
                    | end_edge
                    | POINTER_FLAG_CANCELED.0,
            );
            slot.touch_info.touchMask = TOUCH_MASK_NONE;
            slot.ended = true;
        }
        true
    }

    /// Marks held non-updated contacts as `UPDATE` so Windows keeps them alive on
    /// multi-contact frames and during 50 ms stationary keep-alive ticks.
    fn mark_stationary_updates(&mut self) {
        for slot in &mut self.slots {
            let f = slot.touch_info.pointerInfo.pointerFlags.0;
            if (f & EDGE_TRIGGERED_FLAGS) == 0 && (f & POINTER_FLAG_INRANGE.0) != 0 {
                slot.touch_info.pointerInfo.pointerFlags =
                    POINTER_FLAGS(f | POINTER_FLAG_UPDATE.0);
            }
        }
    }

    fn snapshot_pointer_type_infos(&self) -> Vec<POINTER_TYPE_INFO> {
        self.slots
            .iter()
            .map(|slot| POINTER_TYPE_INFO {
                r#type: PT_TOUCH,
                Anonymous: POINTER_TYPE_INFO_0 {
                    touchInfo: slot.touch_info,
                },
            })
            .collect()
    }

    fn snapshot_touch_infos(&self) -> Vec<POINTER_TOUCH_INFO> {
        self.slots.iter().map(|slot| slot.touch_info).collect()
    }

    /// Clears edge-triggered flags after injection and compacts out ended contacts.
    fn post_inject_compact(&mut self) {
        self.slots.retain(|slot| !slot.ended);
        for slot in &mut self.slots {
            slot.touch_info.pointerInfo.pointerFlags = POINTER_FLAGS(
                slot.touch_info.pointerInfo.pointerFlags.0 & !EDGE_TRIGGERED_FLAGS,
            );
        }
    }
}

struct SyntheticHandle(HSYNTHETICPOINTERDEVICE);
unsafe impl Send for SyntheticHandle {}

impl Drop for SyntheticHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            if let Some(destroy) = apis().destroy_synthetic {
                unsafe { destroy(self.0) };
            }
        }
    }
}

struct PeerTouchContext {
    backend: ActiveTouchBackendKind,
    touch_device: Option<SyntheticHandle>,
    pen_device: Option<SyntheticHandle>,
    contacts: ContactTable,
    pen_info: Option<POINTER_PEN_INFO>,
    last_activity: Instant,
    consecutive_keepalive_failures: u32,
}

impl PeerTouchContext {
    fn new(backend: ActiveTouchBackendKind) -> Self {
        Self {
            backend,
            touch_device: None,
            pen_device: None,
            contacts: ContactTable::default(),
            pen_info: None,
            last_activity: Instant::now(),
            consecutive_keepalive_failures: 0,
        }
    }

    fn has_active_state(&self) -> bool {
        !self.contacts.is_empty() || self.pen_info.is_some()
    }

    fn touch_activity(&mut self) {
        self.last_activity = Instant::now();
        self.consecutive_keepalive_failures = 0;
    }

    fn should_watchdog_expire(&self, now: Instant) -> bool {
        self.has_active_state()
            && (now.saturating_duration_since(self.last_activity) >= KEEPALIVE_STALE_TIMEOUT
                || self.consecutive_keepalive_failures >= MAX_KEEPALIVE_FAILURES)
    }
}

struct TouchManager {
    peers: HashMap<i32, PeerTouchContext>,
    legacy_initialized: bool,
}

// SAFETY: `POINTER_TOUCH_INFO` / `POINTER_PEN_INFO` contain a Win32 `HANDLE`
// field (`sourceDevice`) that is always zeroed/null and never dereferenced.
// All access to `TouchManager` is serialized by `Mutex<TouchManager>`.
unsafe impl Send for TouchManager {}

impl Default for TouchManager {
    fn default() -> Self {
        Self {
            peers: HashMap::new(),
            legacy_initialized: false,
        }
    }
}

struct TouchRuntime {
    manager: Mutex<TouchManager>,
    wake: Condvar,
    keepalive_started: AtomicBool,
}

fn runtime() -> &'static Arc<TouchRuntime> {
    static RT: OnceLock<Arc<TouchRuntime>> = OnceLock::new();
    RT.get_or_init(|| {
        Arc::new(TouchRuntime {
            manager: Mutex::new(TouchManager::default()),
            wake: Condvar::new(),
            keepalive_started: AtomicBool::new(false),
        })
    })
}

fn ensure_keepalive_thread() {
    let rt = runtime();
    if rt
        .keepalive_started
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let rt_bg = rt.clone();
        if let Err(e) = thread::Builder::new()
            .name("win-touch-keepalive".to_owned())
            .spawn(move || keepalive_loop(rt_bg))
        {
            log::warn!("Failed to spawn Windows touch keepalive thread: {e}");
            rt.keepalive_started.store(false, Ordering::Release);
        }
    }
}

fn keepalive_loop(rt: Arc<TouchRuntime>) {
    loop {
        let mgr = rt.manager.lock().unwrap();
        let any_active = mgr.peers.values().any(|p| p.has_active_state());
        if !any_active {
            let _guard = rt.wake.wait(mgr).unwrap();
            continue;
        }
        let (mut mgr, _) = rt.wake.wait_timeout(mgr, KEEPALIVE_INTERVAL).unwrap();
        let now = Instant::now();
        let peer_ids: Vec<i32> = mgr
            .peers
            .iter()
            .filter(|(_, p)| p.has_active_state())
            .map(|(&id, _)| id)
            .collect();
        for conn_id in peer_ids {
            let expire = mgr
                .peers
                .get(&conn_id)
                .map(|p| p.should_watchdog_expire(now))
                .unwrap_or(false);
            if expire {
                if let Some(mut peer) = mgr.peers.remove(&conn_id) {
                    hbb_common::throttled_log!(
                        Duration::from_secs(10),
                        warn,
                        "Touch keepalive watchdog expiring stale/failing peer #{} (idle={:?}, failures={})",
                        conn_id,
                        now.saturating_duration_since(peer.last_activity),
                        peer.consecutive_keepalive_failures
                    );
                    cancel_peer_state(&mut peer);
                }
                continue;
            }
            if let Some(peer) = mgr.peers.get_mut(&conn_id) {
                if refresh_peer_keepalive(peer) {
                    peer.consecutive_keepalive_failures = 0;
                } else {
                    peer.consecutive_keepalive_failures =
                        peer.consecutive_keepalive_failures.saturating_add(1);
                }
            }
        }
    }
}

fn resolve_display_rect(display_idx: i32) -> DisplayRect {
    let displays = crate::server::display_service::get_sync_displays();
    if !displays.is_empty() {
        let idx = if display_idx >= 0 && (display_idx as usize) < displays.len() {
            display_idx as usize
        } else {
            0
        };
        let d = &displays[idx];
        if d.width > 0 && d.height > 0 {
            return DisplayRect {
                x: d.x,
                y: d.y,
                width: d.width,
                height: d.height,
            };
        }
    }
    unsafe {
        DisplayRect {
            x: 0,
            y: 0,
            width: GetSystemMetrics(SM_CXSCREEN).max(1),
            height: GetSystemMetrics(SM_CYSCREEN).max(1),
        }
    }
}

fn ensure_touch_backend_ready(mgr: &mut TouchManager, conn: i32) -> Option<ActiveTouchBackendKind> {
    let cap = capabilities();
    if cap.active_backend == ActiveTouchBackendKind::Unavailable {
        return None;
    }

    if cap.active_backend == ActiveTouchBackendKind::LegacyTouchInjection && !mgr.legacy_initialized
    {
        if let Some(init_fn) = apis().init_touch_injection {
            crate::platform::windows::try_change_desktop();
            let ok = unsafe { init_fn(MAX_TOUCH_CONTACTS as u32, TOUCH_FEEDBACK_DEFAULT) }.as_bool();
            if !ok {
                log::warn!("InitializeTouchInjection(10) failed");
                return None;
            }
            mgr.legacy_initialized = true;
        } else {
            return None;
        }
    }

    let peer = mgr
        .peers
        .entry(conn)
        .or_insert_with(|| PeerTouchContext::new(cap.active_backend));
    peer.backend = cap.active_backend;

    if peer.backend == ActiveTouchBackendKind::SyntheticPointer && peer.touch_device.is_none() {
        if let Some(create_fn) = apis().create_synthetic {
            crate::platform::windows::try_change_desktop();
            let handle =
                unsafe { create_fn(PT_TOUCH, MAX_TOUCH_CONTACTS as u32, POINTER_FEEDBACK_DEFAULT) };
            if handle.is_invalid() {
                // Automatic fallback to legacy InitializeTouchInjection if Auto mode!
                if cap.configured_backend == TouchBackendPreference::Auto
                    && apis().has_legacy_touch()
                {
                    if let Some(init_fn) = apis().init_touch_injection {
                        let ok = unsafe { init_fn(MAX_TOUCH_CONTACTS as u32, TOUCH_FEEDBACK_DEFAULT) }
                            .as_bool();
                        if ok {
                            mgr.legacy_initialized = true;
                            peer.backend = ActiveTouchBackendKind::LegacyTouchInjection;
                            log::info!(
                                "CreateSyntheticPointerDevice failed; fell back to InitializeTouchInjection"
                            );
                            return Some(peer.backend);
                        }
                    }
                }
                hbb_common::throttled_log!(
                    Duration::from_secs(30),
                    warn,
                    "CreateSyntheticPointerDevice(PT_TOUCH) failed"
                );
                return None;
            }
            peer.touch_device = Some(SyntheticHandle(handle));
        }
    }

    Some(peer.backend)
}

fn inject_contacts_for_peer(peer: &mut PeerTouchContext) -> bool {
    if peer.contacts.is_empty() {
        return true;
    }
    peer.contacts.mark_stationary_updates();
    crate::platform::windows::try_change_desktop();

    let ok = match peer.backend {
        ActiveTouchBackendKind::SyntheticPointer => {
            let Some(dev) = peer.touch_device.as_ref() else {
                return false;
            };
            let Some(inject_fn) = apis().inject_synthetic else {
                return false;
            };
            let items = peer.contacts.snapshot_pointer_type_infos();
            let first = unsafe { inject_fn(dev.0, items.as_ptr(), items.len() as u32).as_bool() };
            if first {
                true
            } else {
                crate::platform::windows::try_change_desktop();
                unsafe { inject_fn(dev.0, items.as_ptr(), items.len() as u32).as_bool() }
            }
        }
        ActiveTouchBackendKind::LegacyTouchInjection => {
            let Some(inject_fn) = apis().inject_touch_input else {
                return false;
            };
            let items = peer.contacts.snapshot_touch_infos();
            let first = unsafe { inject_fn(items.len() as u32, items.as_ptr()).as_bool() };
            if first {
                true
            } else {
                crate::platform::windows::try_change_desktop();
                unsafe { inject_fn(items.len() as u32, items.as_ptr()).as_bool() }
            }
        }
        ActiveTouchBackendKind::Unavailable => false,
    };

    peer.contacts.post_inject_compact();
    if !ok {
        hbb_common::throttled_log!(
            Duration::from_secs(10),
            warn,
            "Windows multi-touch injection failed on backend {:?}",
            peer.backend
        );
    }
    ok
}

fn refresh_peer_keepalive(peer: &mut PeerTouchContext) -> bool {
    let mut all_ok = true;
    if !peer.contacts.is_empty() {
        all_ok &= inject_contacts_for_peer(peer);
    }
    if let (Some(pen_info), Some(pen_dev), Some(inject_fn)) =
        (peer.pen_info.as_mut(), peer.pen_device.as_ref(), apis().inject_synthetic)
    {
        let flags = pen_info.pointerInfo.pointerFlags.0;
        if (flags & POINTER_FLAG_INRANGE.0) != 0 {
            pen_info.pointerInfo.pointerFlags =
                POINTER_FLAGS((flags & !EDGE_TRIGGERED_FLAGS) | POINTER_FLAG_UPDATE.0);
            let item = POINTER_TYPE_INFO {
                r#type: PT_PEN,
                Anonymous: POINTER_TYPE_INFO_0 { penInfo: *pen_info },
            };
            crate::platform::windows::try_change_desktop();
            let ok = unsafe { inject_fn(pen_dev.0, &item, 1) }.as_bool();
            all_ok &= ok;
            pen_info.pointerInfo.pointerFlags =
                POINTER_FLAGS(pen_info.pointerInfo.pointerFlags.0 & !EDGE_TRIGGERED_FLAGS);
        }
    }
    all_ok
}

fn cancel_peer_state(peer: &mut PeerTouchContext) {
    if peer.contacts.prepare_cancel_all() {
        let _ = inject_contacts_for_peer(peer);
    }
    if let (Some(mut pen_info), Some(pen_dev), Some(inject_fn)) = (
        peer.pen_info.take(),
        peer.pen_device.as_ref(),
        apis().inject_synthetic,
    ) {
        let was_contact = (pen_info.pointerInfo.pointerFlags.0 & POINTER_FLAG_INCONTACT.0) != 0;
        let end_edge = if was_contact {
            POINTER_FLAG_UP.0
        } else {
            POINTER_FLAG_UPDATE.0
        };
        pen_info.pointerInfo.pointerFlags = POINTER_FLAGS(
            (pen_info.pointerInfo.pointerFlags.0
                & !(POINTER_FLAG_INCONTACT.0 | POINTER_FLAG_INRANGE.0 | EDGE_TRIGGERED_FLAGS))
                | end_edge
                | POINTER_FLAG_CANCELED.0,
        );
        let item = POINTER_TYPE_INFO {
            r#type: PT_PEN,
            Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen_info },
        };
        crate::platform::windows::try_change_desktop();
        unsafe {
            let _ = inject_fn(pen_dev.0, &item, 1);
        }
    }
}

pub fn handle_multi_touch(frame: &MultiTouchFrame, conn: i32) {
    let rt = runtime();
    let mut mgr = rt.manager.lock().unwrap();

    if frame.cancel_all {
        if let Some(peer) = mgr.peers.get_mut(&conn) {
            if peer.contacts.prepare_cancel_all() {
                let _ = inject_contacts_for_peer(peer);
            }
        }
        return;
    }

    if frame.contacts.is_empty() {
        return;
    }

    if ensure_touch_backend_ready(&mut mgr, conn).is_none() {
        return;
    }

    let viewport = resolve_display_rect(frame.display);
    let mut any_applied = false;
    let has_active_after = if let Some(peer) = mgr.peers.get_mut(&conn) {
        peer.touch_activity();
        for contact in &frame.contacts {
            if peer.contacts.apply_contact(contact, viewport) {
                any_applied = true;
            }
        }
        if any_applied {
            let _ = inject_contacts_for_peer(peer);
        }
        peer.has_active_state()
    } else {
        false
    };

    if has_active_after {
        ensure_keepalive_thread();
        rt.wake.notify_all();
    }
}

pub fn handle_pen(evt: &PenEvent, conn: i32) {
    let cap = capabilities();
    if !cap.pen {
        return;
    }
    let rt = runtime();
    let mut mgr = rt.manager.lock().unwrap();
    let peer = mgr
        .peers
        .entry(conn)
        .or_insert_with(|| PeerTouchContext::new(ActiveTouchBackendKind::SyntheticPointer));
    peer.touch_activity();

    let phase = evt
        .phase
        .enum_value()
        .unwrap_or(TouchPhase::TOUCH_PHASE_UNKNOWN);
    if phase == TouchPhase::TOUCH_PHASE_CANCEL {
        if let (Some(mut pen_info), Some(pen_dev), Some(inject_fn)) = (
            peer.pen_info.take(),
            peer.pen_device.as_ref(),
            apis().inject_synthetic,
        ) {
            let was_contact = (pen_info.pointerInfo.pointerFlags.0 & POINTER_FLAG_INCONTACT.0) != 0;
            let end_edge = if was_contact {
                POINTER_FLAG_UP.0
            } else {
                POINTER_FLAG_UPDATE.0
            };
            pen_info.pointerInfo.pointerFlags = POINTER_FLAGS(
                (pen_info.pointerInfo.pointerFlags.0
                    & !(POINTER_FLAG_INCONTACT.0 | POINTER_FLAG_INRANGE.0 | EDGE_TRIGGERED_FLAGS))
                    | end_edge
                    | POINTER_FLAG_CANCELED.0,
            );
            let item = POINTER_TYPE_INFO {
                r#type: PT_PEN,
                Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen_info },
            };
            crate::platform::windows::try_change_desktop();
            unsafe {
                let _ = inject_fn(pen_dev.0, &item, 1);
            }
        }
        peer.pen_device = None;
        return;
    }

    if peer.pen_device.is_none() {
        if let Some(create_fn) = apis().create_synthetic {
            crate::platform::windows::try_change_desktop();
            let h = unsafe { create_fn(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) };
            if h.is_invalid() {
                return;
            }
            peer.pen_device = Some(SyntheticHandle(h));
        } else {
            return;
        }
    }

    let viewport = resolve_display_rect(evt.display);
    let (px, py) = viewport.map_normalized(evt.x, evt.y);
    let mut pen_info = peer.pen_info.unwrap_or_else(|| unsafe {
        let mut p: POINTER_PEN_INFO = mem::zeroed();
        p.pointerInfo.pointerType = PT_PEN;
        p.pointerInfo.pointerId = 0;
        p
    });
    let pinfo = &mut pen_info.pointerInfo;
    pinfo.pointerFlags = POINTER_FLAGS(pinfo.pointerFlags.0 & !EDGE_TRIGGERED_FLAGS);
    let mut ended = false;
    match phase {
        TouchPhase::TOUCH_PHASE_DOWN => {
            pinfo.pointerFlags = POINTER_FLAGS(
                pinfo.pointerFlags.0
                    | POINTER_FLAG_INRANGE.0
                    | POINTER_FLAG_INCONTACT.0
                    | POINTER_FLAG_DOWN.0,
            );
            pinfo.ptPixelLocation = POINT { x: px, y: py };
        }
        TouchPhase::TOUCH_PHASE_MOVE => {
            pinfo.pointerFlags = POINTER_FLAGS(
                pinfo.pointerFlags.0
                    | POINTER_FLAG_INRANGE.0
                    | POINTER_FLAG_INCONTACT.0
                    | POINTER_FLAG_UPDATE.0,
            );
            pinfo.ptPixelLocation = POINT { x: px, y: py };
        }
        TouchPhase::TOUCH_PHASE_HOVER => {
            pinfo.pointerFlags = POINTER_FLAGS(
                (pinfo.pointerFlags.0 & !POINTER_FLAG_INCONTACT.0)
                    | POINTER_FLAG_INRANGE.0
                    | POINTER_FLAG_UPDATE.0,
            );
            pinfo.ptPixelLocation = POINT { x: px, y: py };
        }
        TouchPhase::TOUCH_PHASE_UP => {
            pinfo.pointerFlags = POINTER_FLAGS(
                (pinfo.pointerFlags.0 & !(POINTER_FLAG_INCONTACT.0 | POINTER_FLAG_INRANGE.0))
                    | POINTER_FLAG_UP.0,
            );
            ended = !evt.in_range;
        }
        _ => return,
    }

    let mut pen_flags = 0u32;
    if (evt.buttons & 0x01) != 0 {
        pen_flags |= PEN_FLAG_BARREL;
    }
    if (evt.buttons & 0x02) != 0 {
        pen_flags |= PEN_FLAG_ERASER;
    }
    if (evt.buttons & 0x04) != 0 {
        pen_flags |= PEN_FLAG_INVERTED;
    }
    pen_info.penFlags = pen_flags;

    let mut pen_mask = 0u32;
    if (pinfo.pointerFlags.0 & POINTER_FLAG_INCONTACT.0) != 0 && evt.pressure > 0.0 {
        pen_mask |= PEN_MASK_PRESSURE;
        pen_info.pressure = (evt.pressure.clamp(0.0, 1.0) * 1024.0).round() as u32;
    } else {
        pen_info.pressure = 0;
    }
    if evt.tilt_x != 0 || evt.tilt_y != 0 {
        pen_mask |= PEN_MASK_TILT_X | PEN_MASK_TILT_Y;
        pen_info.tiltX = evt.tilt_x.clamp(-90, 90);
        pen_info.tiltY = evt.tilt_y.clamp(-90, 90);
    }
    if evt.rotation >= 0 {
        pen_mask |= PEN_MASK_ROTATION;
        pen_info.rotation = (evt.rotation as u32) % 360;
    }
    pen_info.penMask = pen_mask;

    if let (Some(pen_dev), Some(inject_fn)) = (peer.pen_device.as_ref(), apis().inject_synthetic) {
        let item = POINTER_TYPE_INFO {
            r#type: PT_PEN,
            Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen_info },
        };
        crate::platform::windows::try_change_desktop();
        unsafe {
            let _ = inject_fn(pen_dev.0, &item, 1);
        }
    }

    pen_info.pointerInfo.pointerFlags =
        POINTER_FLAGS(pen_info.pointerInfo.pointerFlags.0 & !EDGE_TRIGGERED_FLAGS);
    if ended {
        peer.pen_info = None;
    } else {
        peer.pen_info = Some(pen_info);
        ensure_keepalive_thread();
        rt.wake.notify_all();
    }
}

pub fn reset_conn(conn: i32) {
    let rt = runtime();
    let mut mgr = rt.manager.lock().unwrap();
    if let Some(mut peer) = mgr.peers.remove(&conn) {
        cancel_peer_state(&mut peer);
    }
}

pub fn reset_all() {
    let rt = runtime();
    let conn_ids: Vec<i32> = rt.manager.lock().unwrap().peers.keys().copied().collect();
    for conn in conn_ids {
        reset_conn(conn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_touch_backend_systematically() {
        assert_eq!(
            select_touch_backend(TouchBackendPreference::Auto, true, true),
            ActiveTouchBackendKind::SyntheticPointer
        );
        assert_eq!(
            select_touch_backend(TouchBackendPreference::Auto, false, true),
            ActiveTouchBackendKind::LegacyTouchInjection
        );
        assert_eq!(
            select_touch_backend(TouchBackendPreference::LegacyTouchInjection, true, true),
            ActiveTouchBackendKind::LegacyTouchInjection
        );
        assert_eq!(
            select_touch_backend(TouchBackendPreference::Disabled, true, true),
            ActiveTouchBackendKind::Unavailable
        );
    }

    #[test]
    fn maps_normalized_coords_across_multi_monitor_rect() {
        let secondary = DisplayRect {
            x: 1920,
            y: -100,
            width: 2560,
            height: 1440,
        };
        assert_eq!(secondary.map_normalized(0.0, 0.0), (1920, -100));
        assert_eq!(secondary.map_normalized(1.0, 1.0), (1920 + 2559, -100 + 1439));
        // Out-of-range inputs are clamped cleanly.
        assert_eq!(secondary.map_normalized(-0.5, 2.0), (1920, -100 + 1439));
    }

    #[test]
    fn compacts_touch_slots_and_clears_edge_flags() {
        let vp = DisplayRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let mut table = ContactTable::default();
        let c1 = TouchContact {
            id: 10,
            phase: TouchPhase::TOUCH_PHASE_DOWN.into(),
            x: 0.25,
            y: 0.5,
            pressure: 0.5,
            orientation: 90,
            ..Default::default()
        };
        let c2 = TouchContact {
            id: 20,
            phase: TouchPhase::TOUCH_PHASE_DOWN.into(),
            x: 0.75,
            y: 0.5,
            ..Default::default()
        };
        assert!(table.apply_contact(&c1, vp));
        assert!(table.apply_contact(&c2, vp));
        assert_eq!(table.slots.len(), 2);
        assert_ne!(
            table.slots[0].touch_info.pointerInfo.pointerFlags.0 & POINTER_FLAG_DOWN.0,
            0
        );

        table.post_inject_compact();
        assert_eq!(table.slots.len(), 2);
        assert_eq!(
            table.slots[0].touch_info.pointerInfo.pointerFlags.0 & EDGE_TRIGGERED_FLAGS,
            0
        );

        // Lift contact 10 -> compacted out after post_inject_compact; contact 20 stays!
        let c1_up = TouchContact {
            id: 10,
            phase: TouchPhase::TOUCH_PHASE_UP.into(),
            ..Default::default()
        };
        assert!(table.apply_contact(&c1_up, vp));
        table.mark_stationary_updates();
        assert_ne!(
            table.slots[1].touch_info.pointerInfo.pointerFlags.0 & POINTER_FLAG_UPDATE.0,
            0
        );
        table.post_inject_compact();
        assert_eq!(table.slots.len(), 1);
        assert_eq!(table.slots[0].client_id, 20);

        // Cancel all removes remaining contacts cleanly.
        assert!(table.prepare_cancel_all());
        table.post_inject_compact();
        assert!(table.is_empty());
    }

    #[test]
    fn watchdog_expires_stale_or_failing_peer() {
        let vp = DisplayRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let mut peer = PeerTouchContext::new(ActiveTouchBackendKind::SyntheticPointer);
        let c = TouchContact {
            id: 1,
            phase: TouchPhase::TOUCH_PHASE_DOWN.into(),
            x: 0.5,
            y: 0.5,
            ..Default::default()
        };
        assert!(peer.contacts.apply_contact(&c, vp));
        let now = peer.last_activity;
        assert!(!peer.should_watchdog_expire(now));
        assert!(peer.should_watchdog_expire(now + KEEPALIVE_STALE_TIMEOUT));

        peer.consecutive_keepalive_failures = MAX_KEEPALIVE_FAILURES;
        assert!(peer.should_watchdog_expire(now));

        peer.touch_activity();
        assert!(!peer.should_watchdog_expire(peer.last_activity));
    }

    #[test]
    fn probes_live_windows_touch_apis() {
        let cap = capabilities();
        // On Windows 10/11 desktop, at least one native touch API must be loadable from user32.dll.
        assert!(cap.synthetic_pointer_available || cap.legacy_touch_injection_available);
    }
}
