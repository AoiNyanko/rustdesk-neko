//! Legitimate open-source UMDF 2.x ZakoVirtualMouse HID backend
//! (AlkaidLab `VID=0x1ACE, PID=0x0002`, `HidD_SetFeature` 8-byte report)
//! plus opt-in no-downgrade installer and PrecisionTouchPad compatibility check.
//!
//! Default OFF ("Use at your own risk"). Never auto-installed on startup.

use super::wasapi_audio::{parse_driver_version, parse_inf_driver_version, DriverVersion};
use hbb_common::{
    anyhow::{anyhow, bail},
    log, ResultType,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    io, mem,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
};
use winapi::{
    shared::{
        guiddef::GUID,
        hidpi::{HidP_GetCaps, HIDP_CAPS, HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA},
        hidsdi::{
            HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
            HidD_SetFeature, HIDD_ATTRIBUTES,
        },
        winerror::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS},
    },
    um::{
        fileapi::{CreateFileW, OPEN_EXISTING},
        handleapi::INVALID_HANDLE_VALUE,
        setupapi::{
            SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
            SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
            SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        },
        winnt::{FILE_SHARE_READ, FILE_SHARE_WRITE},
    },
};
use windows::{
    core::{GUID as WinGuid, PCWSTR},
    Win32::Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_DevNode_Status, SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList,
            SetupDiCreateDeviceInfoW, SetupDiDestroyDeviceInfoList as WinSetupDiDestroy,
            SetupDiEnumDeviceInfo, SetupDiGetClassDevsW as WinSetupDiGetClassDevsW,
            SetupDiGetDevicePropertyW, SetupDiGetDeviceRegistryPropertyW,
            SetupDiSetDeviceRegistryPropertyW, CM_DEVNODE_STATUS_FLAGS, CM_PROB, CR_SUCCESS,
            DICD_GENERATE_ID, DIF_REGISTERDEVICE, DIGCF_ALLCLASSES, SPDRP_HARDWAREID,
            SP_DEVINFO_DATA,
        },
        Properties::{DEVPKEY_Device_DriverVersion, DEVPROPTYPE, DEVPROP_TYPE_STRING},
    },
};
use winreg::{enums::HKEY_CURRENT_USER, RegKey};

pub const ZAKO_VMOUSE_VID: u16 = 0x1ACE;
pub const ZAKO_VMOUSE_PID: u16 = 0x0002;
const ZAKO_OUTPUT_REPORT_ID: u8 = 0x02;
const ZAKO_OUTPUT_REPORT_SIZE: usize = 8;
const ZAKO_HWID: &str = "Root\\ZakoVirtualMouse";
const ZAKO_DRIVER_SUBDIR: &str = "drivers\\ZakoVirtualMouse";
const ZAKO_INF_NAME: &str = "ZakoVirtualMouse.inf";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// GUID_DEVCLASS_HIDCLASS = {745a17a0-74d3-11d0-b6fe-00a0c90f57da}
const GUID_DEVCLASS_HIDCLASS: WinGuid = WinGuid::from_u128(0x745a17a0_74d3_11d0_b6fe_00a0c90f57da);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZakoProbeResult {
    Ready,
    NotFound,
    OpenFailed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZakoDriverInstallResult {
    pub ok: bool,
    pub action: String,
    pub requires_elevation: bool,
    pub installed_version: Option<String>,
    pub bundled_version: Option<String>,
    pub message: String,
}

pub fn build_feature_report(
    buttons: u8,
    dx: i16,
    dy: i16,
    scroll_v: i8,
    scroll_h: i8,
) -> [u8; ZAKO_OUTPUT_REPORT_SIZE] {
    let dx_b = dx.to_le_bytes();
    let dy_b = dy.to_le_bytes();
    [
        ZAKO_OUTPUT_REPORT_ID,
        buttons,
        dx_b[0],
        dx_b[1],
        dy_b[0],
        dy_b[1],
        scroll_v as u8,
        scroll_h as u8,
    ]
}

/// Checks `HKCU\Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad\LeaveOnWithMouse`.
/// Returns `Some(false)` when Windows is configured to disable laptop precision touchpads
/// while an external/virtual mouse is attached.
pub fn precision_touchpad_leave_on_with_mouse() -> Option<bool> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\PrecisionTouchPad")
        .ok()?;
    let val: u32 = key.get_value("LeaveOnWithMouse").ok()?;
    Some(val != 0)
}

pub struct ZakoVirtualMouse {
    handle: OwnedHandle,
    own_buttons: u8,
}

impl ZakoVirtualMouse {
    pub fn probe() -> ZakoProbeResult {
        match find_device_path() {
            Ok(Some(_)) => ZakoProbeResult::Ready,
            Ok(None) => ZakoProbeResult::NotFound,
            Err(_) => ZakoProbeResult::OpenFailed,
        }
    }

    pub fn open() -> io::Result<Self> {
        let Some(path) = find_device_path()? else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "ZakoVirtualMouse HID device not found",
            ));
        };
        let handle = open_hid_handle(&path)?;
        if !matches_zako_hid(&handle) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ZakoVirtualMouse HID attributes changed while opening",
            ));
        }
        Ok(Self {
            handle,
            own_buttons: 0,
        })
    }

    pub fn send(
        &mut self,
        buttons: u8,
        dx: i32,
        dy: i32,
        wheel_v: i32,
        wheel_h: i32,
    ) -> io::Result<()> {
        let dx16 = dx.clamp(i16::MIN as i32 + 1, i16::MAX as i32) as i16;
        let dy16 = dy.clamp(i16::MIN as i32 + 1, i16::MAX as i32) as i16;
        let sv = wheel_v.clamp(-127, 127) as i8;
        let sh = wheel_h.clamp(-127, 127) as i8;
        let mut report = build_feature_report(buttons, dx16, dy16, sv, sh);
        let ok = unsafe {
            HidD_SetFeature(
                self.handle.as_raw_handle() as _,
                report.as_mut_ptr() as _,
                report.len() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        self.own_buttons = buttons;
        Ok(())
    }

    pub fn release(&mut self) -> io::Result<()> {
        if self.own_buttons == 0 {
            return Ok(());
        }
        self.send(0, 0, 0, 0, 0)
    }
}

impl Drop for ZakoVirtualMouse {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

struct DevInfoGuard(HDEVINFO);
impl Drop for DevInfoGuard {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn open_hid_handle(path: &[u16]) -> io::Result<OwnedHandle> {
    // ZakoVirtualMouse accepts HidD_SetFeature with desired_access = 0 (no exclusive read/write),
    // matching Foundation Sunshine's virtual_mouse.cpp.
    let raw = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null_mut(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw as _) })
}

fn matches_zako_hid(handle: &OwnedHandle) -> bool {
    unsafe {
        let mut attrs: HIDD_ATTRIBUTES = mem::zeroed();
        attrs.Size = mem::size_of::<HIDD_ATTRIBUTES>() as u32;
        if HidD_GetAttributes(handle.as_raw_handle() as _, &mut attrs) == 0 {
            return false;
        }
        if attrs.VendorID != ZAKO_VMOUSE_VID || attrs.ProductID != ZAKO_VMOUSE_PID {
            return false;
        }
        let mut preparsed: PHIDP_PREPARSED_DATA = ptr::null_mut();
        if HidD_GetPreparsedData(handle.as_raw_handle() as _, &mut preparsed) == 0 {
            return false;
        }
        let mut caps: HIDP_CAPS = mem::zeroed();
        let status = HidP_GetCaps(preparsed, &mut caps);
        HidD_FreePreparsedData(preparsed);
        status == HIDP_STATUS_SUCCESS
            && (caps.FeatureReportByteLength as usize) >= ZAKO_OUTPUT_REPORT_SIZE
    }
}

fn find_device_path() -> io::Result<Option<Vec<u16>>> {
    let mut hid_guid: GUID = unsafe { mem::zeroed() };
    unsafe { HidD_GetHidGuid(&mut hid_guid) };
    let dev_info = unsafe {
        SetupDiGetClassDevsW(
            &hid_guid,
            ptr::null(),
            ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if dev_info == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let _guard = DevInfoGuard(dev_info);
    let mut idx = 0u32;
    loop {
        let mut iface: SP_DEVICE_INTERFACE_DATA = unsafe { mem::zeroed() };
        iface.cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        let ok = unsafe {
            SetupDiEnumDeviceInterfaces(dev_info, ptr::null_mut(), &hid_guid, idx, &mut iface)
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                return Ok(None);
            }
            return Err(err);
        }
        idx += 1;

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
            continue;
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
                continue;
            }
            let path_ptr = ptr::addr_of!((*detail).DevicePath) as *const u16;
            let mut len = 0usize;
            while *path_ptr.add(len) != 0 {
                len += 1;
            }
            let path = std::slice::from_raw_parts(path_ptr, len + 1).to_vec();
            if let Ok(handle) = open_hid_handle(&path) {
                if matches_zako_hid(&handle) {
                    return Ok(Some(path));
                }
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn bundled_zako_driver_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join(ZAKO_DRIVER_SUBDIR));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(ZAKO_DRIVER_SUBDIR));
        candidates.push(cwd.join("res").join(ZAKO_DRIVER_SUBDIR));
    }
    #[cfg(debug_assertions)]
    {
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("res")
                .join(ZAKO_DRIVER_SUBDIR),
        );
    }
    for dir in candidates {
        if dir.join(ZAKO_INF_NAME).is_file()
            && dir.join("ZakoVirtualMouse.dll").is_file()
            && dir.join("ZakoVirtualMouse.cat").is_file()
        {
            return Some(dir);
        }
    }
    None
}

pub fn bundled_zako_driver_version() -> Option<DriverVersion> {
    let dir = bundled_zako_driver_dir()?;
    let content = std::fs::read_to_string(dir.join(ZAKO_INF_NAME)).ok()?;
    parse_inf_driver_version(&content)
}

pub fn installed_zako_driver_version() -> Option<DriverVersion> {
    unsafe {
        let Ok(dev_info) = WinSetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_HIDCLASS),
            PCWSTR::null(),
            None,
            DIGCF_ALLCLASSES,
        ) else {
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

            let mut hwid_buf = [0u8; 512];
            let mut req = 0u32;
            if SetupDiGetDeviceRegistryPropertyW(
                dev_info,
                &data,
                SPDRP_HARDWAREID,
                None,
                Some(&mut hwid_buf),
                Some(&mut req),
            )
            .is_err()
            {
                continue;
            }
            let wlen = ((req as usize).min(hwid_buf.len())) / 2;
            let mut wbuf = Vec::with_capacity(wlen);
            for c in hwid_buf[..wlen * 2].chunks_exact(2) {
                wbuf.push(u16::from_le_bytes([c[0], c[1]]));
            }
            let text = OsString::from_wide(&wbuf)
                .to_string_lossy()
                .to_ascii_lowercase();
            if !text.contains("root\\zakovirtualmouse") {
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

fn create_zako_root_node() -> ResultType<()> {
    unsafe {
        let dev_info = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_HIDCLASS), None)
            .map_err(|e| anyhow!("SetupDiCreateDeviceInfoList(HIDClass): {e:?}"))?;
        if dev_info.is_invalid() {
            bail!("SetupDiCreateDeviceInfoList returned invalid handle");
        }
        let class_name = to_wide_null("HIDClass");
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let res = (|| -> ResultType<()> {
            SetupDiCreateDeviceInfoW(
                dev_info,
                PCWSTR(class_name.as_ptr()),
                &GUID_DEVCLASS_HIDCLASS,
                PCWSTR::null(),
                None,
                DICD_GENERATE_ID,
                Some(&mut dev_data),
            )
            .map_err(|e| anyhow!("SetupDiCreateDeviceInfoW(ZakoVirtualMouse): {e:?}"))?;
            let mut hwid = to_wide_null(ZAKO_HWID);
            hwid.push(0);
            let bytes =
                std::slice::from_raw_parts(hwid.as_ptr() as *const u8, hwid.len() * 2);
            SetupDiSetDeviceRegistryPropertyW(
                dev_info,
                &mut dev_data,
                SPDRP_HARDWAREID,
                Some(bytes),
            )
            .map_err(|e| anyhow!("SetupDiSetDeviceRegistryPropertyW(ZakoVirtualMouse): {e:?}"))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, dev_info, Some(&mut dev_data))
                .map_err(|e| anyhow!("SetupDiCallClassInstaller(DIF_REGISTERDEVICE): {e:?}"))?;
            Ok(())
        })();
        let _ = WinSetupDiDestroy(dev_info);
        res
    }
}

fn install_zako_inf(dir: &Path) -> ResultType<()> {
    let cert = dir.join("ZakoVirtualMouse.cer");
    if cert.is_file() {
        for store in ["root", "TrustedPublisher"] {
            let status = Command::new("certutil.exe")
                .args(["-addstore", "-f", store])
                .arg(&cert)
                .creation_flags(CREATE_NO_WINDOW)
                .status();
            if let Ok(st) = status {
                if !st.success() {
                    log::warn!("certutil -addstore {store} exited with {st}");
                }
            }
        }
    }
    if ZakoVirtualMouse::probe() != ZakoProbeResult::Ready {
        create_zako_root_node()?;
    }
    let inf = dir.join(ZAKO_INF_NAME);
    let status = Command::new("pnputil.exe")
        .args(["/add-driver"])
        .arg(&inf)
        .args(["/install"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| anyhow!("Failed to run pnputil for ZakoVirtualMouse: {e}"))?;
    if !status.success() {
        bail!("pnputil failed for ZakoVirtualMouse with status {status}");
    }
    Ok(())
}

/// Opt-in installation of `ZakoVirtualMouse`. Never auto-called and never downgrades
/// an existing equal/newer installation (such as one installed by Foundation Sunshine).
pub fn install_zako_vmouse() -> ZakoDriverInstallResult {
    let installed_ver = installed_zako_driver_version();
    let bundled_ver = bundled_zako_driver_version();
    let installed_str = installed_ver.map(|v| v.to_string_dotted());
    let bundled_str = bundled_ver.map(|v| v.to_string_dotted());

    if ZakoVirtualMouse::probe() == ZakoProbeResult::Ready {
        let should_keep = match (installed_ver, bundled_ver) {
            (Some(inst), Some(bund)) => inst >= bund,
            _ => true,
        };
        if should_keep {
            return ZakoDriverInstallResult {
                ok: true,
                action: "already_active".to_owned(),
                requires_elevation: false,
                installed_version: installed_str,
                bundled_version: bundled_str,
                message: "ZakoVirtualMouse is already installed and active (kept existing driver without downgrade).".to_owned(),
            };
        }
    }

    if !crate::platform::windows::is_elevated(None).unwrap_or(false) {
        return ZakoDriverInstallResult {
            ok: false,
            action: "requires_elevation".to_owned(),
            requires_elevation: true,
            installed_version: installed_str,
            bundled_version: bundled_str,
            message: "Administrator elevation is required to install ZakoVirtualMouse.".to_owned(),
        };
    }

    let Some(dir) = bundled_zako_driver_dir() else {
        return ZakoDriverInstallResult {
            ok: false,
            action: "missing_payload".to_owned(),
            requires_elevation: false,
            installed_version: installed_str,
            bundled_version: bundled_str,
            message: format!("Bundled ZakoVirtualMouse files not found under {ZAKO_DRIVER_SUBDIR}."),
        };
    };

    match install_zako_inf(&dir) {
        Ok(()) => ZakoDriverInstallResult {
            ok: true,
            action: "installed".to_owned(),
            requires_elevation: false,
            installed_version: installed_zako_driver_version()
                .map(|v| v.to_string_dotted())
                .or(bundled_str.clone()),
            bundled_version: bundled_str,
            message: "Installed ZakoVirtualMouse UMDF driver successfully.".to_owned(),
        },
        Err(e) => ZakoDriverInstallResult {
            ok: false,
            action: "failed".to_owned(),
            requires_elevation: false,
            installed_version: installed_str,
            bundled_version: bundled_str,
            message: format!("{e:#}"),
        },
    }
}

pub fn trigger_zako_vmouse_install_from_ui() -> ZakoDriverInstallResult {
    if crate::platform::windows::is_elevated(None).unwrap_or(false) {
        return install_zako_vmouse();
    }
    let Ok(exe) = std::env::current_exe() else {
        return ZakoDriverInstallResult {
            ok: false,
            action: "failed".to_owned(),
            requires_elevation: true,
            installed_version: installed_zako_driver_version().map(|v| v.to_string_dotted()),
            bundled_version: bundled_zako_driver_version().map(|v| v.to_string_dotted()),
            message: "Unable to locate RustDesk executable for elevation.".to_owned(),
        };
    };

    use winapi::um::{
        processthreadsapi::GetExitCodeProcess,
        shellapi::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW},
        synchapi::WaitForSingleObject,
    };

    let verb = to_wide_null("runas");
    let file = to_wide_null(&exe.to_string_lossy());
    let params = to_wide_null("--install-zako-vmouse");
    let mut sei: SHELLEXECUTEINFOW = unsafe { mem::zeroed() };
    sei.cbSize = mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS;
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = file.as_ptr();
    sei.lpParameters = params.as_ptr();
    sei.nShow = winapi::um::winuser::SW_HIDE;

    if unsafe { ShellExecuteExW(&mut sei) } == 0 {
        let err = unsafe { winapi::um::errhandlingapi::GetLastError() };
        return ZakoDriverInstallResult {
            ok: false,
            action: "elevation_cancelled".to_owned(),
            requires_elevation: true,
            installed_version: installed_zako_driver_version().map(|v| v.to_string_dotted()),
            bundled_version: bundled_zako_driver_version().map(|v| v.to_string_dotted()),
            message: format!("UAC elevation cancelled or failed (error {err})."),
        };
    }

    let mut exit_code = 1u32;
    if !sei.hProcess.is_null() {
        unsafe {
            WaitForSingleObject(sei.hProcess, 60_000);
            GetExitCodeProcess(sei.hProcess, &mut exit_code);
            winapi::um::handleapi::CloseHandle(sei.hProcess);
        }
    }
    let ok = exit_code == 0 || ZakoVirtualMouse::probe() == ZakoProbeResult::Ready;
    ZakoDriverInstallResult {
        ok,
        action: if ok { "installed_elevated" } else { "elevated_failed" }.to_owned(),
        requires_elevation: false,
        installed_version: installed_zako_driver_version().map(|v| v.to_string_dotted()),
        bundled_version: bundled_zako_driver_version().map(|v| v.to_string_dotted()),
        message: if ok {
            "ZakoVirtualMouse driver ready.".to_owned()
        } else {
            format!("Elevated ZakoVirtualMouse installation exited with code {exit_code}.")
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_zako_feature_report_correctly() {
        let report = build_feature_report(0x05, -256, 300, -1, 2);
        assert_eq!(report[0], 0x02);
        assert_eq!(report[1], 0x05);
        assert_eq!(i16::from_le_bytes([report[2], report[3]]), -256);
        assert_eq!(i16::from_le_bytes([report[4], report[5]]), 300);
        assert_eq!(report[6] as i8, -1);
        assert_eq!(report[7] as i8, 2);
    }

    #[test]
    fn parses_bundled_zako_inf_when_present() {
        if let Some(ver) = bundled_zako_driver_version() {
            assert_eq!(ver, DriverVersion(10, 17, 39, 409));
        }
    }
}
