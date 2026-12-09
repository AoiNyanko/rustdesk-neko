//! Native Windows ViGEmBus virtual gamepad host backend (Xbox 360 + DualShock 4)
//! and opt-in bundled ViGEmBus driver manager (strict no-downgrade).
//!
//! Uses direct Win32 `DeviceIoControl` against `GUID_DEVINTERFACE_BUSENUM_VIGEM`
//! (`{96E42B22-F5E9-42F8-B043-ED0F932F014F}`) matching Nefarius `ViGEmClient`
//! `BusShared.h` / `Common.h` (MIT License) with zero external C++ SDK dependencies.

use super::wasapi_audio::{parse_driver_version, DriverVersion};
use base::{
    config::keys::{OPTION_ENABLE_KEYBOARD, OPTION_GAMEPAD_VIRTUAL_TYPE},
    message_proto::{
        gamepad_event, GamepadArrival, GamepadEvent, GamepadFeedback, GamepadKind, GamepadMotion,
        GamepadMotionType, GamepadRgbLed, GamepadRumble, GamepadState,
        GamepadStatus, GamepadTouch, TouchPhase,
    },
};
use hbb_common::{config::Config, log};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io, mem,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::Command,
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use winapi::{
    shared::{
        guiddef::GUID,
        winerror::{ERROR_INSUFFICIENT_BUFFER, ERROR_IO_PENDING, ERROR_NO_MORE_ITEMS},
    },
    um::{
        fileapi::{CreateFileW, OPEN_EXISTING},
        handleapi::INVALID_HANDLE_VALUE,
        ioapiset::{CancelIoEx, DeviceIoControl, GetOverlappedResult},
        minwinbase::OVERLAPPED,
        setupapi::{
            SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
            SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
            SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        },
        synchapi::{CreateEventW, WaitForSingleObject},
        winbase::{FILE_FLAG_OVERLAPPED, INFINITE},
        winnt::{FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, GENERIC_WRITE},
    },
};
use windows::{
    core::PCWSTR,
    Win32::Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_DevNode_Status, SetupDiDestroyDeviceInfoList as WinSetupDiDestroy,
            SetupDiEnumDeviceInfo, SetupDiGetClassDevsW as WinSetupDiGetClassDevsW,
            SetupDiGetDevicePropertyW, SetupDiGetDeviceRegistryPropertyW,
            CM_DEVNODE_STATUS_FLAGS, CM_PROB, CR_SUCCESS, DIGCF_ALLCLASSES, SPDRP_DEVICEDESC,
            SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID, SP_DEVINFO_DATA,
        },
        Properties::{DEVPKEY_Device_DriverVersion, DEVPROPTYPE, DEVPROP_TYPE_STRING},
    },
};

pub const MAX_GAMEPAD_SLOTS: u32 = 4;
const VIGEM_COMMON_VERSION: u32 = 0x0001;
const VIGEM_DRIVER_SUBDIR: &str = "drivers\\ViGEmBus";
const VIGEM_INSTALLER_NAME: &str = "ViGEmBus_1.22.0_x64_x86_arm64.exe";
const VIGEM_BUNDLED_VERSION: DriverVersion = DriverVersion(1, 22, 0, 0);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// Unified gamepad button bits (Moonlight / XInput compatible + extra PS/Share/Touchpad).
pub const BTN_DPAD_UP: u32 = 0x0001;
pub const BTN_DPAD_DOWN: u32 = 0x0002;
pub const BTN_DPAD_LEFT: u32 = 0x0004;
pub const BTN_DPAD_RIGHT: u32 = 0x0008;
pub const BTN_START: u32 = 0x0010;
pub const BTN_BACK: u32 = 0x0020;
pub const BTN_LEFT_STICK: u32 = 0x0040;
pub const BTN_RIGHT_STICK: u32 = 0x0080;
pub const BTN_LEFT_SHOULDER: u32 = 0x0100;
pub const BTN_RIGHT_SHOULDER: u32 = 0x0200;
pub const BTN_GUIDE: u32 = 0x0400;
pub const BTN_A: u32 = 0x1000;
pub const BTN_B: u32 = 0x2000;
pub const BTN_X: u32 = 0x4000;
pub const BTN_Y: u32 = 0x8000;
pub const BTN_TOUCHPAD: u32 = 1 << 20;
pub const BTN_MISC: u32 = 1 << 21;

pub const CAP_RUMBLE: u32 = 1 << 0;
pub const CAP_TRIGGER_RUMBLE: u32 = 1 << 1;
pub const CAP_GYRO: u32 = 1 << 2;
pub const CAP_ACCEL: u32 = 1 << 3;
pub const CAP_TOUCHPAD: u32 = 1 << 4;
pub const CAP_RGB_LED: u32 = 1 << 5;

// {96E42B22-F5E9-42F8-B043-ED0F932F014F}
const GUID_DEVINTERFACE_BUSENUM_VIGEM: GUID = GUID {
    Data1: 0x96E4_2B22,
    Data2: 0xF5E9,
    Data3: 0x42F8,
    Data4: [0xB0, 0x43, 0xED, 0x0F, 0x93, 0x2F, 0x01, 0x4F],
};

const fn ctl_code(device_type: u32, function: u32, method: u32, access: u32) -> u32 {
    (device_type << 16) | (access << 14) | (function << 2) | method
}

const FILE_DEVICE_BUS_EXTENDER: u32 = 0x0000_002A;
const METHOD_BUFFERED: u32 = 0;
const FILE_READ_DATA: u32 = 1;
const FILE_WRITE_DATA: u32 = 2;
const IOCTL_VIGEM_BASE: u32 = 0x801;

const IOCTL_VIGEM_PLUGIN_TARGET: u32 =
    ctl_code(FILE_DEVICE_BUS_EXTENDER, IOCTL_VIGEM_BASE, METHOD_BUFFERED, FILE_WRITE_DATA);
const IOCTL_VIGEM_UNPLUG_TARGET: u32 =
    ctl_code(FILE_DEVICE_BUS_EXTENDER, IOCTL_VIGEM_BASE + 1, METHOD_BUFFERED, FILE_WRITE_DATA);
const IOCTL_VIGEM_CHECK_VERSION: u32 =
    ctl_code(FILE_DEVICE_BUS_EXTENDER, IOCTL_VIGEM_BASE + 2, METHOD_BUFFERED, FILE_WRITE_DATA);
const IOCTL_VIGEM_WAIT_DEVICE_READY: u32 =
    ctl_code(FILE_DEVICE_BUS_EXTENDER, IOCTL_VIGEM_BASE + 3, METHOD_BUFFERED, FILE_WRITE_DATA);

const IOCTL_XUSB_REQUEST_NOTIFICATION: u32 = ctl_code(
    FILE_DEVICE_BUS_EXTENDER,
    IOCTL_VIGEM_BASE + 0x200,
    METHOD_BUFFERED,
    FILE_READ_DATA | FILE_WRITE_DATA,
);
const IOCTL_XUSB_SUBMIT_REPORT: u32 = ctl_code(
    FILE_DEVICE_BUS_EXTENDER,
    IOCTL_VIGEM_BASE + 0x201,
    METHOD_BUFFERED,
    FILE_WRITE_DATA,
);
const IOCTL_DS4_SUBMIT_REPORT: u32 = ctl_code(
    FILE_DEVICE_BUS_EXTENDER,
    IOCTL_VIGEM_BASE + 0x202,
    METHOD_BUFFERED,
    FILE_WRITE_DATA,
);
const IOCTL_DS4_REQUEST_NOTIFICATION: u32 = ctl_code(
    FILE_DEVICE_BUS_EXTENDER,
    IOCTL_VIGEM_BASE + 0x203,
    METHOD_BUFFERED,
    FILE_WRITE_DATA,
);

const VIGEM_TARGET_XBOX360_WIRED: u32 = 0;
const VIGEM_TARGET_DS4_WIRED: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct VigemCheckVersion {
    size: u32,
    version: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VigemPluginTarget {
    size: u32,
    serial_no: u32,
    target_type: u32,
    vendor_id: u16,
    product_id: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VigemUnplugTarget {
    size: u32,
    serial_no: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VigemWaitDeviceReady {
    size: u32,
    serial_no: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct XusbReport {
    pub w_buttons: u16,
    pub b_left_trigger: u8,
    pub b_right_trigger: u8,
    pub s_thumb_lx: i16,
    pub s_thumb_ly: i16,
    pub s_thumb_rx: i16,
    pub s_thumb_ry: i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XusbSubmitReport {
    size: u32,
    serial_no: u32,
    report: XusbReport,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XusbRequestNotification {
    size: u32,
    serial_no: u32,
    large_motor: u8,
    small_motor: u8,
    led_number: u8,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct Ds4Touch {
    b_packet_counter: u8,
    b_is_up_tracking_num1: u8,
    b_touch_data1: [u8; 3],
    b_is_up_tracking_num2: u8,
    b_touch_data2: [u8; 3],
}

impl Default for Ds4Touch {
    fn default() -> Self {
        Self {
            b_packet_counter: 0,
            b_is_up_tracking_num1: 0x80,
            b_touch_data1: [0; 3],
            b_is_up_tracking_num2: 0x80,
            b_touch_data2: [0; 3],
        }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct Ds4ReportEx {
    pub b_thumb_lx: u8,
    pub b_thumb_ly: u8,
    pub b_thumb_rx: u8,
    pub b_thumb_ry: u8,
    pub w_buttons: u16,
    pub b_special: u8,
    pub b_trigger_l: u8,
    pub b_trigger_r: u8,
    pub w_timestamp: u16,
    pub b_battery_lvl: u8,
    pub w_gyro_x: i16,
    pub w_gyro_y: i16,
    pub w_gyro_z: i16,
    pub w_accel_x: i16,
    pub w_accel_y: i16,
    pub w_accel_z: i16,
    pub _unknown1: [u8; 5],
    pub b_battery_lvl_special: u8,
    pub _unknown2: [u8; 2],
    pub b_touch_packets_n: u8,
    pub s_current_touch: Ds4Touch,
    pub s_previous_touch: [Ds4Touch; 2],
    pub _padding: [u8; 3],
}

impl Default for Ds4ReportEx {
    fn default() -> Self {
        Self {
            b_thumb_lx: 0x80,
            b_thumb_ly: 0x80,
            b_thumb_rx: 0x80,
            b_thumb_ry: 0x80,
            w_buttons: 0x08, // DS4_BUTTON_DPAD_NONE
            b_special: 0,
            b_trigger_l: 0,
            b_trigger_r: 0,
            w_timestamp: 0,
            b_battery_lvl: 0xFF,
            w_gyro_x: 0,
            w_gyro_y: 0,
            w_gyro_z: 0,
            w_accel_x: 0,
            w_accel_y: 0,
            w_accel_z: 0,
            _unknown1: [0; 5],
            b_battery_lvl_special: 0x1B, // USB connected, full battery
            _unknown2: [0; 2],
            b_touch_packets_n: 1,
            s_current_touch: Ds4Touch::default(),
            s_previous_touch: [Ds4Touch::default(); 2],
            _padding: [0; 3],
        }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct Ds4SubmitReportEx {
    size: u32,
    serial_no: u32,
    report: Ds4ReportEx,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Ds4LightbarColor {
    red: u8,
    green: u8,
    blue: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Ds4OutputReport {
    small_motor: u8,
    large_motor: u8,
    lightbar: Ds4LightbarColor,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Ds4RequestNotification {
    size: u32,
    serial_no: u32,
    report: Ds4OutputReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GamepadVirtualPreference {
    Auto,
    Xbox360,
    DualShock4,
    Disabled,
}

impl GamepadVirtualPreference {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "x360" | "xbox360" | "xbox" => Self::Xbox360,
            "ds4" | "dualshock4" | "ps4" => Self::DualShock4,
            "disabled" | "off" | "none" => Self::Disabled,
            _ => Self::Auto,
        }
    }

    pub fn from_config() -> Self {
        Self::parse(&Config::get_option(OPTION_GAMEPAD_VIRTUAL_TYPE))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GamepadHostStatus {
    pub enabled: bool,
    pub vigem_bus_ready: bool,
    pub vigem_installed_version: Option<String>,
    pub vigem_bundled_available: bool,
    pub vigem_bundled_version: String,
    pub preferred_type: GamepadVirtualPreference,
    pub active_controllers: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViGEmInstallResult {
    pub ok: bool,
    pub action: String,
    pub requires_elevation: bool,
    pub installed_version: Option<String>,
    pub bundled_version: String,
    pub message: String,
}

/// Gamepad input directly follows the host "Enable keyboard/mouse" permission
/// rather than introducing a redundant toggle.
pub fn host_enabled() -> bool {
    if GamepadVirtualPreference::from_config() == GamepadVirtualPreference::Disabled {
        return false;
    }
    hbb_common::config::option2bool(
        OPTION_ENABLE_KEYBOARD,
        &Config::get_option(OPTION_ENABLE_KEYBOARD),
    )
}

struct DevInfoGuard(HDEVINFO);
impl Drop for DevInfoGuard {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn find_vigem_bus_path() -> io::Result<Option<Vec<u16>>> {
    let dev_info = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_BUSENUM_VIGEM,
            ptr::null(),
            ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if dev_info == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let _guard = DevInfoGuard(dev_info);
    let mut iface: SP_DEVICE_INTERFACE_DATA = unsafe { mem::zeroed() };
    iface.cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
    let ok = unsafe {
        SetupDiEnumDeviceInterfaces(
            dev_info,
            ptr::null_mut(),
            &GUID_DEVINTERFACE_BUSENUM_VIGEM,
            0,
            &mut iface,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
            return Ok(None);
        }
        return Err(err);
    }

    let mut required = 0u32;
    unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            dev_info,
            &mut iface,
            ptr::null_mut(),
            0,
            &mut required,
            ptr::null_mut(),
        );
    }
    let err = io::Error::last_os_error();
    if required == 0 || err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Ok(None);
    }

    let mut buf = vec![0u8; required as usize];
    let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
    unsafe {
        (*detail).cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        if SetupDiGetDeviceInterfaceDetailW(
            dev_info,
            &mut iface,
            detail,
            required,
            ptr::null_mut(),
            ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let path_ptr = ptr::addr_of!((*detail).DevicePath) as *const u16;
        let mut len = 0usize;
        while *path_ptr.add(len) != 0 {
            len += 1;
        }
        Ok(Some(std::slice::from_raw_parts(path_ptr, len + 1).to_vec()))
    }
}

fn overlapped_ioctl<TIn, TOut>(
    handle: &OwnedHandle,
    ioctl: u32,
    input: &TIn,
    output: Option<&mut TOut>,
) -> io::Result<u32> {
    unsafe {
        let ev = CreateEventW(ptr::null_mut(), 1, 0, ptr::null());
        if ev.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _ev_guard = OwnedHandle::from_raw_handle(ev as _);
        let mut ov: OVERLAPPED = mem::zeroed();
        ov.hEvent = ev;

        let (out_ptr, out_len) = match output {
            Some(o) => (
                o as *mut TOut as *mut winapi::ctypes::c_void,
                mem::size_of::<TOut>() as u32,
            ),
            None => (ptr::null_mut(), 0),
        };
        let mut transferred = 0u32;
        let ok = DeviceIoControl(
            handle.as_raw_handle() as _,
            ioctl,
            input as *const TIn as *mut winapi::ctypes::c_void,
            mem::size_of::<TIn>() as u32,
            out_ptr,
            out_len,
            &mut transferred,
            &mut ov,
        );
        if ok != 0 {
            return Ok(transferred);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return Err(err);
        }
        let _ = WaitForSingleObject(ev, INFINITE);
        if GetOverlappedResult(handle.as_raw_handle() as _, &mut ov, &mut transferred, 1) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(transferred)
    }
}

struct ViGEmBusHandle {
    handle: Arc<OwnedHandle>,
}

impl ViGEmBusHandle {
    fn open() -> io::Result<Self> {
        let Some(path) = find_vigem_bus_path()? else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "ViGEmBus device interface not found",
            ));
        };
        let raw = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let handle = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw as _) });
        let check = VigemCheckVersion {
            size: mem::size_of::<VigemCheckVersion>() as u32,
            version: VIGEM_COMMON_VERSION,
        };
        overlapped_ioctl::<_, ()>(&handle, IOCTL_VIGEM_CHECK_VERSION, &check, None)?;
        Ok(Self { handle })
    }

    fn plugin(&self, serial_no: u32, target_type: u32) -> io::Result<()> {
        let req = VigemPluginTarget {
            size: mem::size_of::<VigemPluginTarget>() as u32,
            serial_no,
            target_type,
            vendor_id: 0,
            product_id: 0,
        };
        overlapped_ioctl::<_, ()>(&self.handle, IOCTL_VIGEM_PLUGIN_TARGET, &req, None)?;
        let wait = VigemWaitDeviceReady {
            size: mem::size_of::<VigemWaitDeviceReady>() as u32,
            serial_no,
        };
        let _ = overlapped_ioctl::<_, ()>(&self.handle, IOCTL_VIGEM_WAIT_DEVICE_READY, &wait, None);
        Ok(())
    }

    fn unplug(&self, serial_no: u32) -> io::Result<()> {
        let req = VigemUnplugTarget {
            size: mem::size_of::<VigemUnplugTarget>() as u32,
            serial_no,
        };
        overlapped_ioctl::<_, ()>(&self.handle, IOCTL_VIGEM_UNPLUG_TARGET, &req, None)?;
        Ok(())
    }

    fn submit_xusb(&self, serial_no: u32, report: XusbReport) -> io::Result<()> {
        let req = XusbSubmitReport {
            size: mem::size_of::<XusbSubmitReport>() as u32,
            serial_no,
            report,
        };
        overlapped_ioctl::<_, ()>(&self.handle, IOCTL_XUSB_SUBMIT_REPORT, &req, None)?;
        Ok(())
    }

    fn submit_ds4_ex(&self, serial_no: u32, report: Ds4ReportEx) -> io::Result<()> {
        let req = Ds4SubmitReportEx {
            size: mem::size_of::<Ds4SubmitReportEx>() as u32,
            serial_no,
            report,
        };
        overlapped_ioctl::<_, ()>(&self.handle, IOCTL_DS4_SUBMIT_REPORT, &req, None)?;
        Ok(())
    }
}

pub fn encode_xusb_report(state: &GamepadState) -> XusbReport {
    let f = state.buttons;
    let mut b = 0u16;
    if (f & BTN_DPAD_UP) != 0 { b |= 0x0001; }
    if (f & BTN_DPAD_DOWN) != 0 { b |= 0x0002; }
    if (f & BTN_DPAD_LEFT) != 0 { b |= 0x0004; }
    if (f & BTN_DPAD_RIGHT) != 0 { b |= 0x0008; }
    if (f & BTN_START) != 0 { b |= 0x0010; }
    if (f & BTN_BACK) != 0 { b |= 0x0020; }
    if (f & BTN_LEFT_STICK) != 0 { b |= 0x0040; }
    if (f & BTN_RIGHT_STICK) != 0 { b |= 0x0080; }
    if (f & BTN_LEFT_SHOULDER) != 0 { b |= 0x0100; }
    if (f & BTN_RIGHT_SHOULDER) != 0 { b |= 0x0200; }
    if (f & (BTN_GUIDE | BTN_MISC)) != 0 { b |= 0x0400; }
    if (f & BTN_A) != 0 { b |= 0x1000; }
    if (f & BTN_B) != 0 { b |= 0x2000; }
    if (f & BTN_X) != 0 { b |= 0x4000; }
    if (f & BTN_Y) != 0 { b |= 0x8000; }
    XusbReport {
        w_buttons: b,
        b_left_trigger: state.left_trigger.min(255) as u8,
        b_right_trigger: state.right_trigger.min(255) as u8,
        s_thumb_lx: state.left_stick_x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        s_thumb_ly: state.left_stick_y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        s_thumb_rx: state.right_stick_x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        s_thumb_ry: state.right_stick_y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
    }
}

fn ds4_dpad_nibble(buttons: u32) -> u16 {
    let up = (buttons & BTN_DPAD_UP) != 0;
    let down = (buttons & BTN_DPAD_DOWN) != 0;
    let left = (buttons & BTN_DPAD_LEFT) != 0;
    let right = (buttons & BTN_DPAD_RIGHT) != 0;
    match (up, right, down, left) {
        (true, true, false, false) => 0x1,
        (true, false, false, true) => 0x7,
        (true, false, false, false) => 0x0,
        (false, true, true, false) => 0x3,
        (false, false, true, true) => 0x5,
        (false, false, true, false) => 0x4,
        (false, true, false, false) => 0x2,
        (false, false, false, true) => 0x6,
        _ => 0x8,
    }
}

fn to_ds4_axis_x(v: i32) -> u8 {
    let clamped = v.clamp(-32768, 32767);
    (((clamped + 32768) * 255) / 65535) as u8
}

fn to_ds4_axis_y(v: i32) -> u8 {
    // DS4 Y axis is inverted relative to XInput (0 = up, 255 = down).
    255u8.saturating_sub(to_ds4_axis_x(v))
}

pub fn apply_state_to_ds4(report: &mut Ds4ReportEx, state: &GamepadState) {
    let f = state.buttons;
    let mut b = ds4_dpad_nibble(f);
    if (f & BTN_X) != 0 { b |= 1 << 4; } // Square
    if (f & BTN_A) != 0 { b |= 1 << 5; } // Cross
    if (f & BTN_B) != 0 { b |= 1 << 6; } // Circle
    if (f & BTN_Y) != 0 { b |= 1 << 7; } // Triangle
    if (f & BTN_LEFT_SHOULDER) != 0 { b |= 1 << 8; }
    if (f & BTN_RIGHT_SHOULDER) != 0 { b |= 1 << 9; }
    if state.left_trigger > 0 { b |= 1 << 10; }
    if state.right_trigger > 0 { b |= 1 << 11; }
    if (f & BTN_BACK) != 0 { b |= 1 << 12; } // Share
    if (f & BTN_START) != 0 { b |= 1 << 13; } // Options
    if (f & BTN_LEFT_STICK) != 0 { b |= 1 << 14; }
    if (f & BTN_RIGHT_STICK) != 0 { b |= 1 << 15; }

    let mut special = 0u8;
    if (f & BTN_GUIDE) != 0 { special |= 1 << 0; }
    if (f & (BTN_TOUCHPAD | BTN_MISC)) != 0 { special |= 1 << 1; }

    report.w_buttons = b;
    report.b_special = special;
    report.b_trigger_l = state.left_trigger.min(255) as u8;
    report.b_trigger_r = state.right_trigger.min(255) as u8;
    report.b_thumb_lx = to_ds4_axis_x(state.left_stick_x);
    report.b_thumb_ly = to_ds4_axis_y(state.left_stick_y);
    report.b_thumb_rx = to_ds4_axis_x(state.right_stick_x);
    report.b_thumb_ry = to_ds4_axis_y(state.right_stick_y);
}

pub fn encode_ds4_touch_coords(nx: f32, ny: f32) -> [u8; 3] {
    let x = (nx.clamp(0.0, 1.0) * 1920.0).round() as u16;
    let y = (ny.clamp(0.0, 1.0) * 943.0).round() as u16;
    [
        (x & 0xFF) as u8,
        (((x >> 8) & 0x0F) | ((y & 0x0F) << 4)) as u8,
        ((y >> 4) & 0xFF) as u8,
    ]
}

pub fn select_virtual_kind(
    pref: GamepadVirtualPreference,
    arrival: &GamepadArrival,
) -> GamepadKind {
    match pref {
        GamepadVirtualPreference::Xbox360 | GamepadVirtualPreference::Disabled => {
            GamepadKind::GAMEPAD_KIND_XBOX360
        }
        GamepadVirtualPreference::DualShock4 => GamepadKind::GAMEPAD_KIND_DS4,
        GamepadVirtualPreference::Auto => {
            let requested = arrival
                .kind
                .enum_value()
                .unwrap_or(GamepadKind::GAMEPAD_KIND_AUTO);
            match requested {
                GamepadKind::GAMEPAD_KIND_DS4 | GamepadKind::GAMEPAD_KIND_DS5 => {
                    GamepadKind::GAMEPAD_KIND_DS4
                }
                GamepadKind::GAMEPAD_KIND_XBOX360 => GamepadKind::GAMEPAD_KIND_XBOX360,
                GamepadKind::GAMEPAD_KIND_AUTO => {
                    if (arrival.capabilities & (CAP_GYRO | CAP_ACCEL | CAP_TOUCHPAD)) != 0 {
                        GamepadKind::GAMEPAD_KIND_DS4
                    } else {
                        GamepadKind::GAMEPAD_KIND_XBOX360
                    }
                }
            }
        }
    }
}

pub type FeedbackCallback = Arc<dyn Fn(GamepadFeedback) + Send + Sync>;

struct AttachedController {
    serial_no: u32,
    kind: GamepadKind,
    ds4_report: Ds4ReportEx,
    ds4_last_ts: Instant,
    ds4_pointer_map: HashMap<u32, u8>,
    ds4_available_fingers: u8,
    stop_notify: Arc<AtomicBool>,
    notify_thread: Option<JoinHandle<()>>,
    notify_handle: Option<Arc<OwnedHandle>>,
}

impl AttachedController {
    fn stop_notifications(&mut self) {
        self.stop_notify.store(true, Ordering::Release);
        if let Some(h) = &self.notify_handle {
            unsafe {
                let _ = CancelIoEx(h.as_raw_handle() as _, ptr::null_mut());
            }
        }
        if let Some(t) = self.notify_thread.take() {
            let _ = t.join();
        }
    }
}

struct ViGEmManager {
    bus: Option<ViGEmBusHandle>,
    /// Keyed by `(conn_id, client_slot)`.
    slots: HashMap<(i32, u32), AttachedController>,
    callbacks: HashMap<i32, FeedbackCallback>,
    next_serial: AtomicU32,
}

impl Default for ViGEmManager {
    fn default() -> Self {
        Self {
            bus: None,
            slots: HashMap::new(),
            callbacks: HashMap::new(),
            next_serial: AtomicU32::new(1),
        }
    }
}

fn manager() -> &'static Mutex<ViGEmManager> {
    static MGR: OnceLock<Mutex<ViGEmManager>> = OnceLock::new();
    MGR.get_or_init(|| Mutex::new(ViGEmManager::default()))
}

pub fn register_feedback_callback(conn: i32, cb: FeedbackCallback) {
    manager().lock().unwrap().callbacks.insert(conn, cb);
}

pub fn unregister_feedback_callback(conn: i32) {
    manager().lock().unwrap().callbacks.remove(&conn);
}

fn send_feedback(mgr: &ViGEmManager, conn: i32, fb: GamepadFeedback) {
    if let Some(cb) = mgr.callbacks.get(&conn) {
        cb(fb);
    }
}

fn spawn_notification_listener(
    bus_handle: Arc<OwnedHandle>,
    serial_no: u32,
    slot: u32,
    kind: GamepadKind,
    stop: Arc<AtomicBool>,
    cb: Option<FeedbackCallback>,
) -> Option<JoinHandle<()>> {
    let cb = cb?;
    thread::Builder::new()
        .name(format!("vigem-notify-{serial_no}"))
        .spawn(move || {
            let mut last_rgb = (0u8, 0u8, 0u8);
            while !stop.load(Ordering::Acquire) {
                match kind {
                    GamepadKind::GAMEPAD_KIND_XBOX360 => {
                        let req = XusbRequestNotification {
                            size: mem::size_of::<XusbRequestNotification>() as u32,
                            serial_no,
                            large_motor: 0,
                            small_motor: 0,
                            led_number: 0,
                        };
                        let mut resp = req;
                        match overlapped_ioctl(
                            &bus_handle,
                            IOCTL_XUSB_REQUEST_NOTIFICATION,
                            &req,
                            Some(&mut resp),
                        ) {
                            Ok(_) if !stop.load(Ordering::Acquire) => {
                                let mut fb = GamepadFeedback::new();
                                fb.set_rumble(GamepadRumble {
                                    slot,
                                    low_freq: (resp.large_motor as u32) * 257,
                                    high_freq: (resp.small_motor as u32) * 257,
                                    ..Default::default()
                                });
                                cb(fb);
                            }
                            _ => break,
                        }
                    }
                    GamepadKind::GAMEPAD_KIND_DS4 => {
                        let req = Ds4RequestNotification {
                            size: mem::size_of::<Ds4RequestNotification>() as u32,
                            serial_no,
                            report: Ds4OutputReport {
                                small_motor: 0,
                                large_motor: 0,
                                lightbar: Ds4LightbarColor {
                                    red: 0,
                                    green: 0,
                                    blue: 0,
                                },
                            },
                        };
                        let mut resp = req;
                        match overlapped_ioctl(
                            &bus_handle,
                            IOCTL_DS4_REQUEST_NOTIFICATION,
                            &req,
                            Some(&mut resp),
                        ) {
                            Ok(_) if !stop.load(Ordering::Acquire) => {
                                let mut fb = GamepadFeedback::new();
                                fb.set_rumble(GamepadRumble {
                                    slot,
                                    low_freq: (resp.report.large_motor as u32) * 257,
                                    high_freq: (resp.report.small_motor as u32) * 257,
                                    ..Default::default()
                                });
                                cb(fb);

                                let rgb = (
                                    resp.report.lightbar.red,
                                    resp.report.lightbar.green,
                                    resp.report.lightbar.blue,
                                );
                                if rgb != last_rgb {
                                    last_rgb = rgb;
                                    let mut led_fb = GamepadFeedback::new();
                                    led_fb.set_rgb_led(GamepadRgbLed {
                                        slot,
                                        r: rgb.0 as u32,
                                        g: rgb.1 as u32,
                                        b: rgb.2 as u32,
                                        ..Default::default()
                                    });
                                    cb(led_fb);
                                }
                            }
                            _ => break,
                        }
                    }
                    _ => break,
                }
            }
        })
        .ok()
}

fn ensure_bus_open(mgr: &mut ViGEmManager) -> io::Result<()> {
    if mgr.bus.is_none() {
        mgr.bus = Some(ViGEmBusHandle::open()?);
    }
    Ok(())
}

fn detach_slot(mgr: &mut ViGEmManager, conn: i32, slot: u32) {
    if let Some(mut ctrl) = mgr.slots.remove(&(conn, slot)) {
        // Zero report before unplugging so games see a clean release.
        if let Some(bus) = mgr.bus.as_ref() {
            match ctrl.kind {
                GamepadKind::GAMEPAD_KIND_XBOX360 => {
                    let _ = bus.submit_xusb(ctrl.serial_no, XusbReport::default());
                }
                GamepadKind::GAMEPAD_KIND_DS4 => {
                    let _ = bus.submit_ds4_ex(ctrl.serial_no, Ds4ReportEx::default());
                }
                _ => {}
            }
            ctrl.stop_notifications();
            let _ = bus.unplug(ctrl.serial_no);
        } else {
            ctrl.stop_notifications();
        }
        log::info!(
            "Unplugged virtual gamepad (conn={}, slot={}, serial={})",
            conn,
            slot,
            ctrl.serial_no
        );
    }
    if mgr.slots.is_empty() {
        mgr.bus = None;
    }
}

pub fn handle_gamepad_event(evt: &GamepadEvent, conn: i32) {
    if !host_enabled() {
        reset_conn(conn);
        return;
    }
    let mut mgr = manager().lock().unwrap();
    match &evt.union {
        Some(gamepad_event::Union::Arrival(arrival)) => {
            if arrival.slot >= MAX_GAMEPAD_SLOTS {
                return;
            }
            detach_slot(&mut mgr, conn, arrival.slot);
            if let Err(e) = ensure_bus_open(&mut mgr) {
                let mut fb = GamepadFeedback::new();
                fb.set_status(GamepadStatus {
                    slot: arrival.slot,
                    ready: false,
                    error: format!("ViGEmBus unavailable: {e}"),
                    ..Default::default()
                });
                send_feedback(&mgr, conn, fb);
                return;
            }
            let virtual_kind = select_virtual_kind(GamepadVirtualPreference::from_config(), arrival);
            let target_type = match virtual_kind {
                GamepadKind::GAMEPAD_KIND_DS4 => VIGEM_TARGET_DS4_WIRED,
                _ => VIGEM_TARGET_XBOX360_WIRED,
            };
            let serial_no = mgr.next_serial.fetch_add(1, Ordering::Relaxed).max(1);
            let bus_handle = mgr.bus.as_ref().unwrap().handle.clone();
            if let Err(e) = mgr.bus.as_ref().unwrap().plugin(serial_no, target_type) {
                let mut fb = GamepadFeedback::new();
                fb.set_status(GamepadStatus {
                    slot: arrival.slot,
                    ready: false,
                    error: format!("ViGEmBus plugin failed: {e}"),
                    ..Default::default()
                });
                send_feedback(&mgr, conn, fb);
                return;
            }
            let stop_notify = Arc::new(AtomicBool::new(false));
            let cb = mgr.callbacks.get(&conn).cloned();
            let notify_thread = spawn_notification_listener(
                bus_handle.clone(),
                serial_no,
                arrival.slot,
                virtual_kind,
                stop_notify.clone(),
                cb,
            );
            mgr.slots.insert(
                (conn, arrival.slot),
                AttachedController {
                    serial_no,
                    kind: virtual_kind,
                    ds4_report: Ds4ReportEx::default(),
                    ds4_last_ts: Instant::now(),
                    ds4_pointer_map: HashMap::new(),
                    ds4_available_fingers: 0x3,
                    stop_notify,
                    notify_thread,
                    notify_handle: Some(bus_handle),
                },
            );
            log::info!(
                "Attached virtual {:?} gamepad (conn={}, slot={}, serial={})",
                virtual_kind,
                conn,
                arrival.slot,
                serial_no
            );
            let mut fb = GamepadFeedback::new();
            fb.set_status(GamepadStatus {
                slot: arrival.slot,
                ready: true,
                virtual_kind: virtual_kind.into(),
                ..Default::default()
            });
            send_feedback(&mgr, conn, fb);
        }
        Some(gamepad_event::Union::State(state)) => {
            if state.slot >= MAX_GAMEPAD_SLOTS {
                return;
            }
            let Some(bus) = mgr.bus.as_ref() else {
                return;
            };
            let bus_handle = bus.handle.clone();
            let Some(ctrl) = mgr.slots.get_mut(&(conn, state.slot)) else {
                return;
            };
            let tmp_bus = ViGEmBusHandle { handle: bus_handle };
            match ctrl.kind {
                GamepadKind::GAMEPAD_KIND_XBOX360 => {
                    let rep = encode_xusb_report(state);
                    if let Err(e) = tmp_bus.submit_xusb(ctrl.serial_no, rep) {
                        hbb_common::throttled_log!(
                            Duration::from_secs(10),
                            warn,
                            "ViGEm X360 submit failed: {e}"
                        );
                    }
                }
                GamepadKind::GAMEPAD_KIND_DS4 => {
                    apply_state_to_ds4(&mut ctrl.ds4_report, state);
                    let now = Instant::now();
                    let delta_ns = now.duration_since(ctrl.ds4_last_ts).as_nanos();
                    ctrl.ds4_last_ts = now;
                    let ts = ctrl.ds4_report.w_timestamp;
                    ctrl.ds4_report.w_timestamp = ts.wrapping_add((delta_ns / 5333) as u16);
                    if let Err(e) = tmp_bus.submit_ds4_ex(ctrl.serial_no, ctrl.ds4_report) {
                        hbb_common::throttled_log!(
                            Duration::from_secs(10),
                            warn,
                            "ViGEm DS4 submit failed: {e}"
                        );
                    }
                }
                _ => {}
            }
        }
        Some(gamepad_event::Union::Touch(touch)) => {
            handle_ds4_touch(&mut mgr, conn, touch);
        }
        Some(gamepad_event::Union::Motion(motion)) => {
            handle_ds4_motion(&mut mgr, conn, motion);
        }
        Some(gamepad_event::Union::Remove(rem)) => {
            if rem.remove_all {
                let slots: Vec<u32> = mgr
                    .slots
                    .keys()
                    .filter(|(c, _)| *c == conn)
                    .map(|(_, s)| *s)
                    .collect();
                for s in slots {
                    detach_slot(&mut mgr, conn, s);
                }
            } else {
                detach_slot(&mut mgr, conn, rem.slot);
            }
        }
        _ => {}
    }
}

fn handle_ds4_touch(mgr: &mut ViGEmManager, conn: i32, touch: &GamepadTouch) {
    let Some(bus_handle) = mgr.bus.as_ref().map(|b| b.handle.clone()) else {
        return;
    };
    let Some(ctrl) = mgr.slots.get_mut(&(conn, touch.slot)) else {
        return;
    };
    if ctrl.kind != GamepadKind::GAMEPAD_KIND_DS4 {
        return;
    }
    let phase = touch
        .phase
        .enum_value()
        .unwrap_or(TouchPhase::TOUCH_PHASE_UNKNOWN);
    let finger_idx = match phase {
        TouchPhase::TOUCH_PHASE_DOWN => {
            if (ctrl.ds4_available_fingers & 0x1) != 0 {
                ctrl.ds4_available_fingers &= !0x1;
                ctrl.ds4_pointer_map.insert(touch.pointer_id, 0);
                let prev = ctrl.ds4_report.s_current_touch.b_is_up_tracking_num1;
                ctrl.ds4_report.s_current_touch.b_is_up_tracking_num1 =
                    (prev.wrapping_add(1)) & 0x7F;
                0
            } else if (ctrl.ds4_available_fingers & 0x2) != 0 {
                ctrl.ds4_available_fingers &= !0x2;
                ctrl.ds4_pointer_map.insert(touch.pointer_id, 1);
                let prev = ctrl.ds4_report.s_current_touch.b_is_up_tracking_num2;
                ctrl.ds4_report.s_current_touch.b_is_up_tracking_num2 =
                    (prev.wrapping_add(1)) & 0x7F;
                1
            } else {
                return;
            }
        }
        TouchPhase::TOUCH_PHASE_MOVE => {
            let Some(&idx) = ctrl.ds4_pointer_map.get(&touch.pointer_id) else {
                return;
            };
            idx
        }
        TouchPhase::TOUCH_PHASE_UP | TouchPhase::TOUCH_PHASE_CANCEL => {
            let Some(idx) = ctrl.ds4_pointer_map.remove(&touch.pointer_id) else {
                return;
            };
            ctrl.ds4_available_fingers |= 1 << idx;
            if idx == 0 {
                ctrl.ds4_report.s_current_touch.b_is_up_tracking_num1 |= 0x80;
            } else {
                ctrl.ds4_report.s_current_touch.b_is_up_tracking_num2 |= 0x80;
            }
            idx
        }
        _ => return,
    };

    let coords = encode_ds4_touch_coords(touch.x, touch.y);
    let cnt = ctrl.ds4_report.s_current_touch.b_packet_counter;
    ctrl.ds4_report.s_current_touch.b_packet_counter = cnt.wrapping_add(1);
    if finger_idx == 0 {
        ctrl.ds4_report.s_current_touch.b_touch_data1 = coords;
    } else {
        ctrl.ds4_report.s_current_touch.b_touch_data2 = coords;
    }
    let tmp_bus = ViGEmBusHandle { handle: bus_handle };
    let _ = tmp_bus.submit_ds4_ex(ctrl.serial_no, ctrl.ds4_report);
}

fn handle_ds4_motion(mgr: &mut ViGEmManager, conn: i32, motion: &GamepadMotion) {
    let Some(bus_handle) = mgr.bus.as_ref().map(|b| b.handle.clone()) else {
        return;
    };
    let Some(ctrl) = mgr.slots.get_mut(&(conn, motion.slot)) else {
        return;
    };
    if ctrl.kind != GamepadKind::GAMEPAD_KIND_DS4 {
        return;
    }
    match motion
        .motion_type
        .enum_value()
        .unwrap_or(GamepadMotionType::GAMEPAD_MOTION_UNKNOWN)
    {
        GamepadMotionType::GAMEPAD_MOTION_GYRO => {
            // Degrees/sec -> DS4 16 LSB/(deg/s)
            ctrl.ds4_report.w_gyro_x = (motion.x * 16.0).clamp(-32768.0, 32767.0) as i16;
            ctrl.ds4_report.w_gyro_y = (motion.y * 16.0).clamp(-32768.0, 32767.0) as i16;
            ctrl.ds4_report.w_gyro_z = (motion.z * 16.0).clamp(-32768.0, 32767.0) as i16;
        }
        GamepadMotionType::GAMEPAD_MOTION_ACCEL => {
            // m/s^2 -> DS4 ~8192 LSB/g (g = 9.80665)
            const SCALE: f32 = 8192.0 / 9.80665;
            ctrl.ds4_report.w_accel_x = (motion.x * SCALE).clamp(-32768.0, 32767.0) as i16;
            ctrl.ds4_report.w_accel_y = (motion.y * SCALE).clamp(-32768.0, 32767.0) as i16;
            ctrl.ds4_report.w_accel_z = (motion.z * SCALE).clamp(-32768.0, 32767.0) as i16;
        }
        _ => return,
    }
    let tmp_bus = ViGEmBusHandle { handle: bus_handle };
    let _ = tmp_bus.submit_ds4_ex(ctrl.serial_no, ctrl.ds4_report);
}

pub fn reset_conn(conn: i32) {
    let mut mgr = manager().lock().unwrap();
    let slots: Vec<u32> = mgr
        .slots
        .keys()
        .filter(|(c, _)| *c == conn)
        .map(|(_, s)| *s)
        .collect();
    for s in slots {
        detach_slot(&mut mgr, conn, s);
    }
    mgr.callbacks.remove(&conn);
}

pub fn reset_all() {
    let mut mgr = manager().lock().unwrap();
    let keys: Vec<(i32, u32)> = mgr.slots.keys().copied().collect();
    for (conn, slot) in keys {
        detach_slot(&mut mgr, conn, slot);
    }
    mgr.callbacks.clear();
}

// ============================================================================
// ViGEmBus Diagnostics & Opt-In No-Downgrade Installer
// ============================================================================

pub fn is_vigem_bus_ready() -> bool {
    matches!(find_vigem_bus_path(), Ok(Some(_)))
}

pub fn installed_vigem_version() -> Option<DriverVersion> {
    unsafe {
        let Ok(dev_info) =
            WinSetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_ALLCLASSES)
        else {
            return None;
        };
        if dev_info.is_invalid() {
            return None;
        }
        let mut best: Option<DriverVersion> = None;
        let mut idx = 0u32;
        loop {
            let mut data = SP_DEVINFO_DATA {
                cbSize: mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(dev_info, idx, &mut data).is_err() {
                break;
            }
            idx += 1;

            let mut matched = false;
            let mut buf = [0u8; 512];
            for prop in [SPDRP_HARDWAREID, SPDRP_FRIENDLYNAME, SPDRP_DEVICEDESC] {
                let mut req = 0u32;
                if SetupDiGetDeviceRegistryPropertyW(
                    dev_info,
                    &data,
                    prop,
                    None,
                    Some(&mut buf),
                    Some(&mut req),
                )
                .is_ok()
                {
                    let wlen = ((req as usize).min(buf.len())) / 2;
                    let mut wbuf = Vec::with_capacity(wlen);
                    for c in buf[..wlen * 2].chunks_exact(2) {
                        wbuf.push(u16::from_le_bytes([c[0], c[1]]));
                    }
                    let text = OsString::from_wide(&wbuf)
                        .to_string_lossy()
                        .to_ascii_lowercase();
                    if text.contains("vigembus")
                        || text.contains("virtual gamepad emulation bus")
                    {
                        matched = true;
                        break;
                    }
                }
            }
            if !matched {
                continue;
            }
            let mut status = CM_DEVNODE_STATUS_FLAGS(0);
            let mut problem = CM_PROB(0);
            if CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0) != CR_SUCCESS {
                continue;
            }
            let mut ptype = DEVPROPTYPE(0);
            let mut vbuf = [0u8; 256];
            let mut vreq = 0u32;
            if SetupDiGetDevicePropertyW(
                dev_info,
                &data,
                &DEVPKEY_Device_DriverVersion,
                &mut ptype,
                Some(&mut vbuf),
                Some(&mut vreq),
                0,
            )
            .is_ok()
                && ptype == DEVPROP_TYPE_STRING
            {
                let vwlen = ((vreq as usize).min(vbuf.len())) / 2;
                let mut vw = Vec::with_capacity(vwlen);
                for c in vbuf[..vwlen * 2].chunks_exact(2) {
                    vw.push(u16::from_le_bytes([c[0], c[1]]));
                }
                let end = vw.iter().position(|&ch| ch == 0).unwrap_or(vw.len());
                let s = OsString::from_wide(&vw[..end]).to_string_lossy().into_owned();
                if let Some(v) = parse_driver_version(&s) {
                    best = match best {
                        Some(prev) if prev >= v => Some(prev),
                        _ => Some(v),
                    };
                }
            }
        }
        let _ = WinSetupDiDestroy(dev_info);
        best
    }
}

pub fn bundled_vigem_installer_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join(VIGEM_DRIVER_SUBDIR).join(VIGEM_INSTALLER_NAME));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(VIGEM_DRIVER_SUBDIR).join(VIGEM_INSTALLER_NAME));
        candidates.push(
            cwd.join("res")
                .join(VIGEM_DRIVER_SUBDIR)
                .join(VIGEM_INSTALLER_NAME),
        );
    }
    #[cfg(debug_assertions)]
    {
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("res")
                .join(VIGEM_DRIVER_SUBDIR)
                .join(VIGEM_INSTALLER_NAME),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn host_status_snapshot() -> GamepadHostStatus {
    let active_controllers = manager().lock().unwrap().slots.len();
    GamepadHostStatus {
        enabled: host_enabled(),
        vigem_bus_ready: is_vigem_bus_ready(),
        vigem_installed_version: installed_vigem_version().map(|v| v.to_string_dotted()),
        vigem_bundled_available: bundled_vigem_installer_path().is_some(),
        vigem_bundled_version: VIGEM_BUNDLED_VERSION.to_string_dotted(),
        preferred_type: GamepadVirtualPreference::from_config(),
        active_controllers,
    }
}

pub fn should_skip_vigem_install(
    bus_ready: bool,
    installed: Option<DriverVersion>,
    bundled: DriverVersion,
) -> bool {
    bus_ready && installed.map(|v| v >= bundled).unwrap_or(true)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Opt-in installation of bundled `ViGEmBus`. Never auto-called and never downgrades
/// an existing equal/newer ViGEmBus installation.
pub fn install_vigembus() -> ViGEmInstallResult {
    let bus_ready = is_vigem_bus_ready();
    let installed = installed_vigem_version();
    let installed_str = installed.map(|v| v.to_string_dotted());
    let bundled_str = VIGEM_BUNDLED_VERSION.to_string_dotted();

    if should_skip_vigem_install(bus_ready, installed, VIGEM_BUNDLED_VERSION) {
        return ViGEmInstallResult {
            ok: true,
            action: "already_active".to_owned(),
            requires_elevation: false,
            installed_version: installed_str,
            bundled_version: bundled_str,
            message: "ViGEmBus is already installed and active (kept existing driver without downgrade).".to_owned(),
        };
    }

    if !crate::platform::windows::is_elevated(None).unwrap_or(false) {
        return ViGEmInstallResult {
            ok: false,
            action: "requires_elevation".to_owned(),
            requires_elevation: true,
            installed_version: installed_str,
            bundled_version: bundled_str,
            message: "Administrator elevation is required to install ViGEmBus.".to_owned(),
        };
    }

    let Some(installer) = bundled_vigem_installer_path() else {
        return ViGEmInstallResult {
            ok: false,
            action: "missing_payload".to_owned(),
            requires_elevation: false,
            installed_version: installed_str,
            bundled_version: bundled_str,
            message: format!("Bundled ViGEmBus installer not found under {VIGEM_DRIVER_SUBDIR}."),
        };
    };

    match Command::new(&installer)
        .args(["/qn", "/norestart"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
    {
        Ok(st) if st.success() || st.code() == Some(3010) => ViGEmInstallResult {
            ok: true,
            action: "installed".to_owned(),
            requires_elevation: false,
            installed_version: installed_vigem_version()
                .map(|v| v.to_string_dotted())
                .or(Some(bundled_str.clone())),
            bundled_version: bundled_str,
            message: "Installed ViGEmBus driver successfully.".to_owned(),
        },
        Ok(st) => ViGEmInstallResult {
            ok: false,
            action: "failed".to_owned(),
            requires_elevation: false,
            installed_version: installed_str,
            bundled_version: bundled_str,
            message: format!("ViGEmBus installer exited with status {st}."),
        },
        Err(e) => ViGEmInstallResult {
            ok: false,
            action: "failed".to_owned(),
            requires_elevation: false,
            installed_version: installed_str,
            bundled_version: bundled_str,
            message: format!("Failed to launch ViGEmBus installer: {e}"),
        },
    }
}

pub fn trigger_vigembus_install_from_ui() -> ViGEmInstallResult {
    if crate::platform::windows::is_elevated(None).unwrap_or(false) {
        return install_vigembus();
    }
    let Ok(exe) = std::env::current_exe() else {
        return ViGEmInstallResult {
            ok: false,
            action: "failed".to_owned(),
            requires_elevation: true,
            installed_version: installed_vigem_version().map(|v| v.to_string_dotted()),
            bundled_version: VIGEM_BUNDLED_VERSION.to_string_dotted(),
            message: "Unable to locate RustDesk executable for elevation.".to_owned(),
        };
    };

    use winapi::um::{
        processthreadsapi::GetExitCodeProcess,
        shellapi::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW},
        synchapi::WaitForSingleObject as WinWait,
    };

    let verb = to_wide_null("runas");
    let file = to_wide_null(&exe.to_string_lossy());
    let params = to_wide_null("--install-vigembus");
    let mut sei: SHELLEXECUTEINFOW = unsafe { mem::zeroed() };
    sei.cbSize = mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS;
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = file.as_ptr();
    sei.lpParameters = params.as_ptr();
    sei.nShow = winapi::um::winuser::SW_HIDE;

    if unsafe { ShellExecuteExW(&mut sei) } == 0 {
        let err = unsafe { winapi::um::errhandlingapi::GetLastError() };
        return ViGEmInstallResult {
            ok: false,
            action: "elevation_cancelled".to_owned(),
            requires_elevation: true,
            installed_version: installed_vigem_version().map(|v| v.to_string_dotted()),
            bundled_version: VIGEM_BUNDLED_VERSION.to_string_dotted(),
            message: format!("UAC elevation cancelled or failed (error {err})."),
        };
    }

    let mut exit_code = 1u32;
    if !sei.hProcess.is_null() {
        unsafe {
            WinWait(sei.hProcess, 90_000);
            GetExitCodeProcess(sei.hProcess, &mut exit_code);
            winapi::um::handleapi::CloseHandle(sei.hProcess);
        }
    }
    let ok = exit_code == 0 || is_vigem_bus_ready();
    ViGEmInstallResult {
        ok,
        action: if ok { "installed_elevated" } else { "elevated_failed" }.to_owned(),
        requires_elevation: false,
        installed_version: installed_vigem_version().map(|v| v.to_string_dotted()),
        bundled_version: VIGEM_BUNDLED_VERSION.to_string_dotted(),
        message: if ok {
            "ViGEmBus driver ready.".to_owned()
        } else {
            format!("Elevated ViGEmBus installation exited with code {exit_code}.")
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vigem_abi_struct_sizes_and_ioctls_match_bus_shared_h() {
        assert_eq!(mem::size_of::<VigemCheckVersion>(), 8);
        assert_eq!(mem::size_of::<VigemPluginTarget>(), 16);
        assert_eq!(mem::size_of::<VigemUnplugTarget>(), 8);
        assert_eq!(mem::size_of::<XusbReport>(), 12);
        assert_eq!(mem::size_of::<XusbSubmitReport>(), 20);
        assert_eq!(mem::size_of::<Ds4Touch>(), 9);
        assert_eq!(mem::size_of::<Ds4ReportEx>(), 63);
        assert_eq!(mem::size_of::<Ds4SubmitReportEx>(), 71);
        assert_eq!(IOCTL_VIGEM_PLUGIN_TARGET, 0x002A_A004);
        assert_eq!(IOCTL_VIGEM_UNPLUG_TARGET, 0x002A_A008);
        assert_eq!(IOCTL_VIGEM_CHECK_VERSION, 0x002A_A00C);
        assert_eq!(IOCTL_XUSB_SUBMIT_REPORT, 0x002A_A808);
        assert_eq!(IOCTL_DS4_SUBMIT_REPORT, 0x002A_A80C);
    }

    #[test]
    fn encodes_x360_and_ds4_reports_accurately() {
        let state = GamepadState {
            slot: 0,
            buttons: BTN_A | BTN_DPAD_UP | BTN_DPAD_RIGHT | BTN_TOUCHPAD,
            left_trigger: 128,
            right_trigger: 255,
            left_stick_x: 32767,
            left_stick_y: 32767,
            right_stick_x: -32768,
            right_stick_y: -32768,
            ..Default::default()
        };
        let xusb = encode_xusb_report(&state);
        assert_eq!(xusb.w_buttons, 0x1000 | 0x0001 | 0x0008);
        assert_eq!(xusb.b_left_trigger, 128);
        assert_eq!(xusb.b_right_trigger, 255);
        assert_eq!(xusb.s_thumb_lx, 32767);

        let mut ds4 = Ds4ReportEx::default();
        apply_state_to_ds4(&mut ds4, &state);
        let w_buttons = ds4.w_buttons;
        assert_eq!(w_buttons & 0x0F, 0x1); // NE dpad
        assert_ne!(w_buttons & (1 << 5), 0); // Cross
        assert_ne!(w_buttons & (1 << 10), 0); // LT digital
        assert_ne!(ds4.b_special & (1 << 1), 0); // Touchpad click
        assert_eq!(ds4.b_thumb_lx, 255);
        assert_eq!(ds4.b_thumb_ly, 0); // Up is 0 on DS4
        assert_eq!(ds4.b_thumb_rx, 0);
        assert_eq!(ds4.b_thumb_ry, 255); // Down is 255 on DS4
    }

    #[test]
    fn never_downgrades_existing_vigem_driver() {
        assert!(should_skip_vigem_install(
            true,
            Some(DriverVersion(1, 22, 0, 0)),
            VIGEM_BUNDLED_VERSION
        ));
        assert!(should_skip_vigem_install(
            true,
            Some(DriverVersion(1, 23, 0, 1)),
            VIGEM_BUNDLED_VERSION
        ));
        assert!(!should_skip_vigem_install(
            false,
            None,
            VIGEM_BUNDLED_VERSION
        ));
        assert!(!should_skip_vigem_install(
            true,
            Some(DriverVersion(1, 17, 333, 0)),
            VIGEM_BUNDLED_VERSION
        ));
    }

    #[test]
    fn parses_disabled_gamepad_preference() {
        assert_eq!(
            GamepadVirtualPreference::parse("disabled"),
            GamepadVirtualPreference::Disabled
        );
        assert_eq!(
            GamepadVirtualPreference::parse("off"),
            GamepadVirtualPreference::Disabled
        );
        assert_eq!(
            GamepadVirtualPreference::parse("auto"),
            GamepadVirtualPreference::Auto
        );
    }
}
