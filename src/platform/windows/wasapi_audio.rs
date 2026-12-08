//! Native Windows WASAPI loopback capture, 4-state audio host diagnostics,
//! and opt-in Steam Streaming Speakers driver management (no-downgrade +
//! default-endpoint guard).

use hbb_common::{
    anyhow::{anyhow, bail, Context},
    log, ResultType,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    ffi::{c_void, OsStr, OsString},
    mem,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::{
    core::{implement, Interface, GUID, HRESULT, PCWSTR, PWSTR},
    Win32::{
        Devices::{
            DeviceAndDriverInstallation::{
                CM_Get_DevNode_Status, SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList,
                SetupDiCreateDeviceInfoW, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
                SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW,
                SetupDiGetDeviceRegistryPropertyW, SetupDiSetClassInstallParamsW,
                SetupDiSetDeviceRegistryPropertyW, CM_DEVNODE_STATUS_FLAGS, CM_PROB,
                CM_PROB_DISABLED, CR_SUCCESS, DICS_ENABLE, DICS_FLAG_GLOBAL, DICD_GENERATE_ID,
                DIF_PROPERTYCHANGE, DIF_REGISTERDEVICE, DIGCF_ALLCLASSES, GUID_DEVCLASS_MEDIA,
                HDEVINFO, SPDRP_DEVICEDESC, SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID,
                SP_CLASSINSTALL_HEADER, SP_DEVINFO_DATA, SP_PROPCHANGE_PARAMS,
            },
            FunctionDiscovery::{
                PKEY_DeviceInterface_FriendlyName, PKEY_Device_DeviceDesc,
                PKEY_Device_FriendlyName,
            },
            Properties::{DEVPKEY_Device_DriverVersion, DEVPROPTYPE, DEVPROP_TYPE_STRING},
        },
        Foundation::{
            CloseHandle, HANDLE, PROPERTYKEY, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WAIT_OBJECT_0,
            WAIT_TIMEOUT,
        },
        Media::{
            Audio::{
                eCapture, eCommunications, eConsole, eMultimedia, eRender,
                Endpoints::IAudioEndpointVolume, IAudioCaptureClient, IAudioClient, IMMDevice,
                IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
                MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED,
                AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                DEVICE_STATEMASK_ALL, DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED,
                DEVICE_STATE_NOTPRESENT, DEVICE_STATE_UNPLUGGED, EDataFlow, ERole, WAVEFORMATEX,
                WAVEFORMATEXTENSIBLE, WAVE_FORMAT_PCM,
            },
            KernelStreaming::{
                KSDATAFORMAT_SUBTYPE_PCM, SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT,
                WAVE_FORMAT_EXTENSIBLE,
            },
            Multimedia::WAVE_FORMAT_IEEE_FLOAT,
        },
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
                StructuredStorage::PropVariantClear, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
            },
            Services::{
                CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
                SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
            },
            Threading::{
                AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
                SetEvent, WaitForMultipleObjects,
            },
            Variant::VT_LPWSTR,
        },
    },
};

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const CM_PROB_NONE_VALUE: u32 = 0;

pub const LOOPBACK_DEVICE_PREFIX: &str = "Loopback: ";
const STEAM_SPEAKERS_HWID: &str = "ROOT\\SteamStreamingSpeakers";
const STEAM_SPEAKERS_MARKER: &str = "steam streaming speakers";
const STEAM_DRIVER_SUBDIR: &str = "drivers\\SteamStreamingSpeakers";
const STEAM_DRIVER_INF_NAME: &str = "SteamStreamingSpeakers.inf";

/// Four-state audio host classification for diagnostics & UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioHostState {
    NoAudioService,
    NoPlaybackDevice,
    PhysicalOrGenericVirtual,
    SteamStreamingSpeakers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointState {
    Active,
    Disabled,
    Unplugged,
    NotPresent,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualAudioKind {
    None,
    SteamStreamingSpeakers,
    GenericVirtual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioEndpointInfo {
    pub id: String,
    pub friendly_name: String,
    pub adapter_name: String,
    pub description: String,
    pub state: EndpointState,
    pub is_default: bool,
    pub is_virtual: bool,
    pub is_steam_streaming: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioHostDiagnostics {
    pub state: AudioHostState,
    pub audio_service_running: bool,
    pub default_render_name: Option<String>,
    pub default_render_is_virtual: bool,
    pub active_playback_count: usize,
    pub disabled_playback_count: usize,
    pub unplugged_playback_count: usize,
    pub steam_driver_installed: bool,
    pub steam_driver_version: Option<String>,
    pub steam_device_present: bool,
    pub steam_device_enabled: bool,
    pub steam_bundled_available: bool,
    pub steam_bundled_version: Option<String>,
    pub steam_can_install_or_enable: bool,
    pub render_devices: Vec<AudioEndpointInfo>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteamDriverAction {
    AlreadyActive,
    EnableExistingDisabled,
    InstallOrUpgrade,
    MissingBundledPayload,
    AlreadyInstalledNewerOrEqualNoNode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteamDriverInstallResult {
    pub ok: bool,
    pub action: String,
    pub requires_elevation: bool,
    pub installed_version: Option<String>,
    pub bundled_version: Option<String>,
    pub restored_previous_default: bool,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DriverVersion(pub u16, pub u16, pub u16, pub u16);

impl DriverVersion {
    pub fn to_string_dotted(self) -> String {
        format!("{}.{}.{}.{}", self.0, self.1, self.2, self.3)
    }
}

pub fn parse_driver_version(text: &str) -> Option<DriverVersion> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut nums = [0u16; 4];
    for (idx, part) in parts.iter().enumerate() {
        nums[idx] = part.trim().parse::<u16>().ok()?;
    }
    Some(DriverVersion(nums[0], nums[1], nums[2], nums[3]))
}

pub fn parse_inf_driver_version(inf_content: &str) -> Option<DriverVersion> {
    for line in inf_content.lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        let Some((lhs, rhs)) = line.split_once('=') else {
            continue;
        };
        if lhs.trim().eq_ignore_ascii_case("DriverVer") {
            let ver_part = rhs.split(',').nth(1)?.trim();
            return parse_driver_version(ver_part);
        }
    }
    None
}

pub fn classify_virtual_audio(
    friendly_name: &str,
    adapter_name: &str,
    description: &str,
) -> VirtualAudioKind {
    let combined = format!(
        "{}\n{}\n{}",
        friendly_name.to_ascii_lowercase(),
        adapter_name.to_ascii_lowercase(),
        description.to_ascii_lowercase()
    );
    if combined.contains(STEAM_SPEAKERS_MARKER) {
        return VirtualAudioKind::SteamStreamingSpeakers;
    }
    const GENERIC_VIRTUAL_MARKERS: &[&str] = &[
        "vb-audio",
        "vb-cable",
        "cable input",
        "voicemeeter",
        "virtual audio cable",
        "virtual desktop audio",
        "scream",
        "sunshine",
        "rustdesk",
        "parsec",
    ];
    if GENERIC_VIRTUAL_MARKERS.iter().any(|m| combined.contains(m)) {
        return VirtualAudioKind::GenericVirtual;
    }
    VirtualAudioKind::None
}

/// Pure decision function ensuring we NEVER downgrade an existing Steam or
/// third-party SteamStreamingSpeakers driver.
pub fn decide_steam_driver_action(
    installed_version: Option<DriverVersion>,
    device_present: bool,
    device_enabled: bool,
    bundled_version: Option<DriverVersion>,
) -> SteamDriverAction {
    if device_present && device_enabled {
        match (installed_version, bundled_version) {
            // Existing version is same or newer (or unknown-but-active): never downgrade or disrupt.
            (Some(inst), Some(bund)) if inst >= bund => return SteamDriverAction::AlreadyActive,
            (None, _) => return SteamDriverAction::AlreadyActive,
            (_, None) => return SteamDriverAction::AlreadyActive,
            // Existing version is strictly older than our bundled driver: upgrade allowed on opt-in.
            (Some(_), Some(_)) => return SteamDriverAction::InstallOrUpgrade,
        }
    }

    if device_present && !device_enabled {
        match (installed_version, bundled_version) {
            (Some(inst), Some(bund)) if inst >= bund => {
                return SteamDriverAction::EnableExistingDisabled;
            }
            (None, _) | (_, None) => return SteamDriverAction::EnableExistingDisabled,
            (Some(_), Some(_)) => return SteamDriverAction::InstallOrUpgrade,
        }
    }

    // No device node present.
    if let (Some(inst), Some(bund)) = (installed_version, bundled_version) {
        if inst >= bund {
            return SteamDriverAction::AlreadyInstalledNewerOrEqualNoNode;
        }
    }

    if bundled_version.is_some() {
        SteamDriverAction::InstallOrUpgrade
    } else {
        SteamDriverAction::MissingBundledPayload
    }
}

pub fn classify_host_state(
    audio_service_running: bool,
    enumerator_ok: bool,
    render_devices: &[AudioEndpointInfo],
) -> AudioHostState {
    if !audio_service_running || !enumerator_ok {
        return AudioHostState::NoAudioService;
    }
    let active: Vec<&AudioEndpointInfo> = render_devices
        .iter()
        .filter(|d| d.state == EndpointState::Active)
        .collect();
    if active.is_empty() {
        return AudioHostState::NoPlaybackDevice;
    }
    if let Some(def) = active.iter().find(|d| d.is_default) {
        if def.is_steam_streaming {
            return AudioHostState::SteamStreamingSpeakers;
        }
        return AudioHostState::PhysicalOrGenericVirtual;
    }
    if active.iter().any(|d| d.is_steam_streaming) {
        AudioHostState::SteamStreamingSpeakers
    } else {
        AudioHostState::PhysicalOrGenericVirtual
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn wide_slice_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end])
        .to_string_lossy()
        .into_owned()
}

unsafe fn pwstr_to_string_and_free(raw: PWSTR) -> Option<String> {
    if raw.0.is_null() {
        return None;
    }
    let s = raw.to_string().ok();
    CoTaskMemFree(Some(raw.0 as *const c_void));
    s
}

struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn init() -> ResultType<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { uninit: false })
        } else {
            bail!("CoInitializeEx failed: 0x{:08X}", hr.0 as u32);
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedWinHandle(HANDLE);

impl OwnedWinHandle {
    fn new(handle: HANDLE) -> ResultType<Self> {
        if handle.is_invalid() || handle.0.is_null() {
            bail!("Invalid Windows HANDLE");
        }
        Ok(Self(handle))
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

unsafe impl Send for OwnedWinHandle {}
unsafe impl Sync for OwnedWinHandle {}

pub fn check_audio_service_running() -> bool {
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            // If we cannot open SCM due to restricted policy, assume service check inconclusive
            // and let MMDeviceEnumerator decide.
            return true;
        };
        let svc_name = to_wide_null("Audiosrv");
        let running = match OpenServiceW(scm, PCWSTR(svc_name.as_ptr()), SERVICE_QUERY_STATUS) {
            Ok(svc) => {
                let mut status = SERVICE_STATUS::default();
                let ok = QueryServiceStatus(svc, &mut status).is_ok()
                    && status.dwCurrentState == SERVICE_RUNNING;
                let _ = CloseServiceHandle(svc);
                ok
            }
            Err(_) => false,
        };
        let _ = CloseServiceHandle(scm);
        running
    }
}

unsafe fn read_device_string_prop(device: &IMMDevice, key: &PROPERTYKEY) -> String {
    let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
        return String::new();
    };
    let Ok(mut val) = store.GetValue(key) else {
        return String::new();
    };
    let out = if val.vt() == VT_LPWSTR {
        val.to_string()
    } else {
        String::new()
    };
    let _ = PropVariantClear(&mut val);
    out
}

fn map_endpoint_state(state: DEVICE_STATE) -> EndpointState {
    if state == DEVICE_STATE_ACTIVE {
        EndpointState::Active
    } else if state == DEVICE_STATE_DISABLED {
        EndpointState::Disabled
    } else if state == DEVICE_STATE_UNPLUGGED {
        EndpointState::Unplugged
    } else if state == DEVICE_STATE_NOTPRESENT {
        EndpointState::NotPresent
    } else {
        EndpointState::Unknown
    }
}

fn default_render_id(enumerator: &IMMDeviceEnumerator) -> Option<String> {
    for role in [eConsole, eMultimedia] {
        if let Ok(dev) = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role) } {
            if let Ok(raw) = unsafe { dev.GetId() } {
                if let Some(id) = unsafe { pwstr_to_string_and_free(raw) } {
                    return Some(id);
                }
            }
        }
    }
    None
}

fn enumerate_render_endpoints(enumerator: &IMMDeviceEnumerator) -> Vec<AudioEndpointInfo> {
    let default_id = default_render_id(enumerator);
    let Ok(collection) =
        (unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE(DEVICE_STATEMASK_ALL)) })
    else {
        return Vec::new();
    };
    let count = unsafe { collection.GetCount().unwrap_or(0) };
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let Ok(dev) = (unsafe { collection.Item(idx) }) else {
            continue;
        };
        let id = unsafe { dev.GetId().ok().and_then(|p| pwstr_to_string_and_free(p)) }
            .unwrap_or_default();
        let state = unsafe { dev.GetState().unwrap_or(DEVICE_STATE(0)) };
        let friendly_name = unsafe { read_device_string_prop(&dev, &PKEY_Device_FriendlyName) };
        let adapter_name =
            unsafe { read_device_string_prop(&dev, &PKEY_DeviceInterface_FriendlyName) };
        let description = unsafe { read_device_string_prop(&dev, &PKEY_Device_DeviceDesc) };
        let kind = classify_virtual_audio(&friendly_name, &adapter_name, &description);
        let is_default = default_id.as_deref() == Some(id.as_str());
        out.push(AudioEndpointInfo {
            id,
            friendly_name,
            adapter_name,
            description,
            state: map_endpoint_state(state),
            is_default,
            is_virtual: kind != VirtualAudioKind::None,
            is_steam_streaming: kind == VirtualAudioKind::SteamStreamingSpeakers,
        });
    }
    out
}

#[derive(Debug, Default)]
struct SteamSetupDiProbe {
    device_present: bool,
    device_enabled: bool,
    driver_version: Option<DriverVersion>,
    instance_ids: Vec<String>,
}

fn probe_steam_speakers_setupdi() -> SteamSetupDiProbe {
    let mut probe = SteamSetupDiProbe::default();
    unsafe {
        let Ok(dev_info) = SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_MEDIA),
            PCWSTR::null(),
            None,
            DIGCF_ALLCLASSES,
        ) else {
            return probe;
        };
        if dev_info.is_invalid() {
            return probe;
        }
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

            let matched = device_matches_steam_speakers(dev_info, &data);
            if !matched {
                continue;
            }

            let mut inst_buf = [0u16; 512];
            if SetupDiGetDeviceInstanceIdW(dev_info, &data, Some(&mut inst_buf), None).is_ok() {
                probe.instance_ids.push(wide_slice_to_string(&inst_buf));
            }

            let mut status = CM_DEVNODE_STATUS_FLAGS(0);
            let mut problem = CM_PROB(0);
            let cr = CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0);
            if cr == CR_SUCCESS {
                probe.device_present = true;
                if problem.0 == CM_PROB_NONE_VALUE {
                    probe.device_enabled = true;
                }
            }

            if let Some(ver) = read_setupdi_driver_version(dev_info, &data) {
                probe.driver_version = match probe.driver_version {
                    Some(prev) if prev >= ver => Some(prev),
                    _ => Some(ver),
                };
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }

    // Fallback: also inspect installed OEM INF files in %SystemRoot%\INF so we
    // never downgrade a newer Steam driver even when its root node was removed.
    if let Some(oem_ver) = find_installed_steam_inf_version() {
        probe.driver_version = match probe.driver_version {
            Some(prev) if prev >= oem_ver => Some(prev),
            _ => Some(oem_ver),
        };
    }

    probe
}

unsafe fn device_matches_steam_speakers(dev_info: HDEVINFO, data: &SP_DEVINFO_DATA) -> bool {
    let mut buf = [0u8; 1024];
    for prop in [SPDRP_HARDWAREID, SPDRP_FRIENDLYNAME, SPDRP_DEVICEDESC] {
        let mut reg_type = 0u32;
        let mut req = 0u32;
        if SetupDiGetDeviceRegistryPropertyW(
            dev_info,
            data,
            prop,
            Some(&mut reg_type),
            Some(&mut buf),
            Some(&mut req),
        )
        .is_ok()
        {
            let byte_len = (req as usize).min(buf.len());
            let wlen = byte_len / 2;
            let mut wbuf = Vec::with_capacity(wlen);
            for chunk in buf[..wlen * 2].chunks_exact(2) {
                wbuf.push(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
            let text = OsString::from_wide(&wbuf)
                .to_string_lossy()
                .to_ascii_lowercase();
            if text.contains("root\\steamstreamingspeakers")
                || text.contains(STEAM_SPEAKERS_MARKER)
            {
                return true;
            }
        }
    }
    false
}

unsafe fn read_setupdi_driver_version(
    dev_info: HDEVINFO,
    data: &SP_DEVINFO_DATA,
) -> Option<DriverVersion> {
    let mut prop_type = DEVPROPTYPE(0);
    let mut buf = [0u8; 256];
    let mut req = 0u32;
    if SetupDiGetDevicePropertyW(
        dev_info,
        data,
        &DEVPKEY_Device_DriverVersion,
        &mut prop_type,
        Some(&mut buf),
        Some(&mut req),
        0,
    )
    .is_ok()
        && prop_type == DEVPROP_TYPE_STRING
    {
        let wlen = ((req as usize).min(buf.len())) / 2;
        let mut wbuf = Vec::with_capacity(wlen);
        for chunk in buf[..wlen * 2].chunks_exact(2) {
            wbuf.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let s = wide_slice_to_string(&wbuf);
        return parse_driver_version(&s);
    }
    None
}

fn find_installed_steam_inf_version() -> Option<DriverVersion> {
    let windir = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)?;
    let inf_dir = windir.join("INF");
    let entries = std::fs::read_dir(inf_dir).ok()?;
    let mut best: Option<DriverVersion> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_low = name.to_string_lossy().to_ascii_lowercase();
        if !name_low.starts_with("oem") || !name_low.ends_with(".inf") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        if !content.to_ascii_lowercase().contains("root\\steamstreamingspeakers") {
            continue;
        }
        if let Some(ver) = parse_inf_driver_version(&content) {
            best = match best {
                Some(prev) if prev >= ver => Some(prev),
                _ => Some(ver),
            };
        }
    }
    best
}

pub fn bundled_steam_driver_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join(STEAM_DRIVER_SUBDIR));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(STEAM_DRIVER_SUBDIR));
        candidates.push(cwd.join("res").join(STEAM_DRIVER_SUBDIR));
    }
    #[cfg(debug_assertions)]
    {
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("res")
                .join(STEAM_DRIVER_SUBDIR),
        );
    }
    for dir in candidates {
        if dir.join(STEAM_DRIVER_INF_NAME).is_file()
            && dir.join("SteamStreamingSpeakers.sys").is_file()
            && dir.join("SteamStreamingSpeakers.cat").is_file()
        {
            return Some(dir);
        }
    }
    None
}

pub fn bundled_steam_driver_version() -> Option<DriverVersion> {
    let dir = bundled_steam_driver_dir()?;
    let content = std::fs::read_to_string(dir.join(STEAM_DRIVER_INF_NAME)).ok()?;
    parse_inf_driver_version(&content)
}

pub fn inspect_audio_host() -> AudioHostDiagnostics {
    let audio_service_running = check_audio_service_running();
    let setup_probe = probe_steam_speakers_setupdi();
    let bundled_ver = bundled_steam_driver_version();
    let bundled_available = bundled_ver.is_some();

    let (enumerator_ok, render_devices) = match ComGuard::init() {
        Ok(_com) => match unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(enumerator) => (true, enumerate_render_endpoints(&enumerator)),
            Err(e) => {
                log::warn!("MMDeviceEnumerator creation failed: {e:?}");
                (false, Vec::new())
            }
        },
        Err(e) => {
            log::warn!("COM init for audio diagnostics failed: {e:#}");
            (false, Vec::new())
        }
    };

    let state = classify_host_state(audio_service_running, enumerator_ok, &render_devices);
    let active_playback_count = render_devices
        .iter()
        .filter(|d| d.state == EndpointState::Active)
        .count();
    let disabled_playback_count = render_devices
        .iter()
        .filter(|d| d.state == EndpointState::Disabled)
        .count();
    let unplugged_playback_count = render_devices
        .iter()
        .filter(|d| d.state == EndpointState::Unplugged)
        .count();

    let default_dev = render_devices
        .iter()
        .find(|d| d.state == EndpointState::Active && d.is_default)
        .or_else(|| {
            render_devices
                .iter()
                .find(|d| d.state == EndpointState::Active && d.is_steam_streaming)
        })
        .or_else(|| {
            render_devices
                .iter()
                .find(|d| d.state == EndpointState::Active)
        });

    let steam_endpoint_active = render_devices
        .iter()
        .any(|d| d.is_steam_streaming && d.state == EndpointState::Active);
    let steam_device_present = setup_probe.device_present || steam_endpoint_active;
    let steam_device_enabled = setup_probe.device_enabled || steam_endpoint_active;
    let steam_driver_installed =
        setup_probe.driver_version.is_some() || steam_device_present;

    let action = decide_steam_driver_action(
        setup_probe.driver_version,
        steam_device_present,
        steam_device_enabled,
        bundled_ver,
    );
    let steam_can_install_or_enable = matches!(
        action,
        SteamDriverAction::InstallOrUpgrade | SteamDriverAction::EnableExistingDisabled
    );

    let message = match state {
        AudioHostState::NoAudioService => {
            "Windows Audio service (Audiosrv) is not running or unavailable.".to_owned()
        }
        AudioHostState::NoPlaybackDevice => {
            if disabled_playback_count > 0 {
                format!(
                    "No active playback device ({disabled_playback_count} disabled playback device(s) found)."
                )
            } else {
                "No active playback device found (headless or speakers unplugged).".to_owned()
            }
        }
        AudioHostState::SteamStreamingSpeakers => {
            format!(
                "Steam Streaming Speakers active ({}).",
                default_dev
                    .map(|d| d.friendly_name.as_str())
                    .unwrap_or("Steam Streaming Speakers")
            )
        }
        AudioHostState::PhysicalOrGenericVirtual => {
            format!(
                "Playback device ready: {}.",
                default_dev
                    .map(|d| d.friendly_name.as_str())
                    .unwrap_or("System Sound")
            )
        }
    };

    AudioHostDiagnostics {
        state,
        audio_service_running,
        default_render_name: default_dev.map(|d| d.friendly_name.clone()),
        default_render_is_virtual: default_dev.map(|d| d.is_virtual).unwrap_or(false),
        active_playback_count,
        disabled_playback_count,
        unplugged_playback_count,
        steam_driver_installed,
        steam_driver_version: setup_probe.driver_version.map(|v| v.to_string_dotted()),
        steam_device_present,
        steam_device_enabled,
        steam_bundled_available: bundled_available,
        steam_bundled_version: bundled_ver.map(|v| v.to_string_dotted()),
        steam_can_install_or_enable,
        render_devices,
        message,
    }
}

/// Returns selectable Windows loopback playback device labels (`"Loopback: <Name>"`).
pub fn list_active_render_loopback_labels() -> Vec<String> {
    let Ok(_com) = ComGuard::init() else {
        return Vec::new();
    };
    let Ok(enumerator) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dev in enumerate_render_endpoints(&enumerator) {
        if dev.state == EndpointState::Active && !dev.friendly_name.is_empty() {
            out.push(format!("{LOOPBACK_DEVICE_PREFIX}{}", dev.friendly_name));
        }
    }
    out
}

fn strip_loopback_prefix(name: &str) -> &str {
    name.strip_prefix(LOOPBACK_DEVICE_PREFIX).unwrap_or(name)
}

/// Decides whether `audio_input` should use the native Windows WASAPI loopback path.
/// - Empty (`""`, System Sound) -> always WASAPI loopback.
/// - `"Loopback: ..."` -> explicit WASAPI loopback target.
/// - Any name matching an active `eRender` endpoint (e.g. `"Steam Streaming Speakers"`)
///   when no active `eCapture` endpoint matches it -> WASAPI loopback.
pub fn should_use_wasapi_loopback(audio_input: &str) -> bool {
    let trimmed = audio_input.trim();
    if trimmed.is_empty() || trimmed.starts_with(LOOPBACK_DEVICE_PREFIX) {
        return true;
    }
    let Ok(_com) = ComGuard::init() else {
        return false;
    };
    let Ok(enumerator) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return false;
    };
    let target_low = trimmed.to_ascii_lowercase();
    let render_matches = enumerate_render_endpoints(&enumerator)
        .iter()
        .any(|d| {
            d.state == EndpointState::Active
                && (d.friendly_name.to_ascii_lowercase() == target_low
                    || d.adapter_name.to_ascii_lowercase() == target_low)
        });
    if !render_matches {
        return false;
    }
    // Check if an active capture (mic) device has the exact same name; if so, keep mic path.
    if let Ok(col) = unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) } {
        let count = unsafe { col.GetCount().unwrap_or(0) };
        for i in 0..count {
            if let Ok(dev) = unsafe { col.Item(i) } {
                let name = unsafe { read_device_string_prop(&dev, &PKEY_Device_FriendlyName) };
                if name.to_ascii_lowercase() == target_low {
                    return false;
                }
            }
        }
    }
    true
}

// ============================================================================
// Native WASAPI Loopback Capture Engine
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasapiLoopbackFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub valid_bits_per_sample: u16,
    pub is_float: bool,
    pub channel_mask: u32,
}

#[implement(IMMNotificationClient)]
struct WasapiNotificationClient {
    follow_default: bool,
    watched_device_id: String,
    notify_event: Arc<OwnedWinHandle>,
    restart_requested: Arc<AtomicBool>,
}

impl IMMNotificationClient_Impl for WasapiNotificationClient_Impl {
    fn OnDeviceStateChanged(
        &self,
        pwstrdeviceid: &PCWSTR,
        dwnewstate: DEVICE_STATE,
    ) -> windows::core::Result<()> {
        let changed_id = unsafe { pwstrdeviceid.to_string().unwrap_or_default() };
        let relevant = changed_id.eq_ignore_ascii_case(&self.watched_device_id)
            || (self.follow_default && dwnewstate == DEVICE_STATE_ACTIVE);
        if relevant {
            log::info!(
                "WASAPI device state changed (id={}, state=0x{:X}); signaling audio restart",
                changed_id,
                dwnewstate.0
            );
            self.restart_requested.store(true, Ordering::Release);
            unsafe {
                let _ = SetEvent(self.notify_event.raw());
            }
        }
        Ok(())
    }

    fn OnDeviceAdded(&self, pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
        if self.follow_default {
            let id = unsafe { pwstrdeviceid.to_string().unwrap_or_default() };
            log::debug!("WASAPI device added: {}", id);
        }
        Ok(())
    }

    fn OnDeviceRemoved(&self, pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
        let removed_id = unsafe { pwstrdeviceid.to_string().unwrap_or_default() };
        if removed_id.eq_ignore_ascii_case(&self.watched_device_id) {
            log::info!(
                "WASAPI target device removed (id={}); signaling audio restart",
                removed_id
            );
            self.restart_requested.store(true, Ordering::Release);
            unsafe {
                let _ = SetEvent(self.notify_event.raw());
            }
        }
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        pwstrdefaultdeviceid: &PCWSTR,
    ) -> windows::core::Result<()> {
        if self.follow_default && flow == eRender && (role == eConsole || role == eMultimedia) {
            let new_id = unsafe { pwstrdefaultdeviceid.to_string().unwrap_or_default() };
            if !new_id.eq_ignore_ascii_case(&self.watched_device_id) {
                log::info!(
                    "WASAPI default render device changed (role={}, new_id={}); signaling audio restart",
                    role.0,
                    new_id
                );
                self.restart_requested.store(true, Ordering::Release);
                unsafe {
                    let _ = SetEvent(self.notify_event.raw());
                }
            }
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _pwstrdeviceid: &PCWSTR,
        _key: &PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

fn resolve_render_device(
    enumerator: &IMMDeviceEnumerator,
    audio_input: &str,
) -> ResultType<(IMMDevice, String, String, bool)> {
    let trimmed = audio_input.trim();
    if trimmed.is_empty() {
        for role in [eConsole, eMultimedia] {
            if let Ok(dev) = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role) } {
                let id = unsafe { dev.GetId().ok().and_then(|p| pwstr_to_string_and_free(p)) }
                    .unwrap_or_default();
                let name = unsafe { read_device_string_prop(&dev, &PKEY_Device_FriendlyName) };
                return Ok((dev, id, name, true));
            }
        }
        // Headless fallback: if no default role is assigned yet, pick active Steam Streaming
        // Speakers first, otherwise any active render endpoint.
        let endpoints = enumerate_render_endpoints(enumerator);
        let fallback = endpoints
            .iter()
            .find(|d| d.state == EndpointState::Active && d.is_steam_streaming)
            .or_else(|| endpoints.iter().find(|d| d.state == EndpointState::Active));
        if let Some(ep) = fallback {
            let wide_id = to_wide_null(&ep.id);
            let dev = unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }
                .map_err(|e| anyhow!("GetDevice({}) failed: {e:?}", ep.friendly_name))?;
            log::info!(
                "No default render endpoint reported; falling back to active playback endpoint: {}",
                ep.friendly_name
            );
            return Ok((dev, ep.id.clone(), ep.friendly_name.clone(), true));
        }
        bail!("No active Windows playback device available for loopback capture (headless host)");
    }

    let wanted = strip_loopback_prefix(trimmed);
    let wanted_low = wanted.to_ascii_lowercase();
    let endpoints = enumerate_render_endpoints(enumerator);
    let matched = endpoints
        .iter()
        .find(|d| {
            d.state == EndpointState::Active
                && (d.friendly_name.eq_ignore_ascii_case(wanted)
                    || d.adapter_name.eq_ignore_ascii_case(wanted))
        })
        .or_else(|| {
            endpoints.iter().find(|d| {
                d.state == EndpointState::Active
                    && (d.friendly_name.to_ascii_lowercase().contains(&wanted_low)
                        || d.adapter_name.to_ascii_lowercase().contains(&wanted_low))
            })
        })
        .with_context(|| format!("Requested playback loopback device not found: {wanted}"))?;

    let wide_id = to_wide_null(&matched.id);
    let dev = unsafe { enumerator.GetDevice(PCWSTR(wide_id.as_ptr())) }
        .map_err(|e| anyhow!("GetDevice({}) failed: {e:?}", matched.friendly_name))?;
    Ok((dev, matched.id.clone(), matched.friendly_name.clone(), false))
}

unsafe fn describe_waveformat(wf: *const WAVEFORMATEX) -> ResultType<WasapiLoopbackFormat> {
    if wf.is_null() {
        bail!("Null WAVEFORMATEX pointer");
    }
    let base = &*wf;
    let tag = base.wFormatTag as u32;
    if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = &*(wf as *const WAVEFORMATEXTENSIBLE);
        let sub = ext.SubFormat;
        let is_float = sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
        let is_pcm = sub == KSDATAFORMAT_SUBTYPE_PCM;
        if !is_float && !is_pcm {
            bail!("Unsupported WAVEFORMATEXTENSIBLE SubFormat: {:?}", sub);
        }
        let valid_bits = ext.Samples.wValidBitsPerSample;
        Ok(WasapiLoopbackFormat {
            sample_rate: base.nSamplesPerSec,
            channels: base.nChannels,
            bits_per_sample: base.wBitsPerSample,
            valid_bits_per_sample: if valid_bits == 0 {
                base.wBitsPerSample
            } else {
                valid_bits
            },
            is_float,
            channel_mask: ext.dwChannelMask,
        })
    } else if tag == WAVE_FORMAT_IEEE_FLOAT {
        Ok(WasapiLoopbackFormat {
            sample_rate: base.nSamplesPerSec,
            channels: base.nChannels,
            bits_per_sample: base.wBitsPerSample,
            valid_bits_per_sample: base.wBitsPerSample,
            is_float: true,
            channel_mask: 0,
        })
    } else if tag == WAVE_FORMAT_PCM {
        Ok(WasapiLoopbackFormat {
            sample_rate: base.nSamplesPerSec,
            channels: base.nChannels,
            bits_per_sample: base.wBitsPerSample,
            valid_bits_per_sample: base.wBitsPerSample,
            is_float: false,
            channel_mask: 0,
        })
    } else {
        bail!("Unsupported WAVEFORMATEX tag: {}", tag);
    }
}

fn make_stereo_48k_f32_format() -> WAVEFORMATEXTENSIBLE {
    let channels: u16 = 2;
    let sample_rate: u32 = 48_000;
    let bits: u16 = 32;
    let block_align = channels * (bits / 8);
    let mut ext: WAVEFORMATEXTENSIBLE = unsafe { mem::zeroed() };
    ext.Format.wFormatTag = WAVE_FORMAT_EXTENSIBLE as u16;
    ext.Format.nChannels = channels;
    ext.Format.nSamplesPerSec = sample_rate;
    ext.Format.wBitsPerSample = bits;
    ext.Format.nBlockAlign = block_align;
    ext.Format.nAvgBytesPerSec = sample_rate * block_align as u32;
    ext.Format.cbSize =
        (mem::size_of::<WAVEFORMATEXTENSIBLE>() - mem::size_of::<WAVEFORMATEX>()) as u16;
    ext.Samples.wValidBitsPerSample = bits;
    ext.dwChannelMask = SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT;
    ext.SubFormat = KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    ext
}

/// Decodes a raw WASAPI capture buffer into interleaved `f32` samples in `[-1.0, 1.0]`.
pub fn decode_wasapi_packet_to_f32(
    raw: &[u8],
    frames: usize,
    fmt: WasapiLoopbackFormat,
    silent: bool,
    out: &mut Vec<f32>,
) {
    out.clear();
    let total_samples = frames.saturating_mul(fmt.channels as usize);
    if total_samples == 0 {
        return;
    }
    if silent {
        out.resize(total_samples, 0.0);
        return;
    }
    out.reserve(total_samples);
    let bytes_per_sample = (fmt.bits_per_sample / 8) as usize;
    if bytes_per_sample == 0 {
        out.resize(total_samples, 0.0);
        return;
    }
    let usable_bytes = raw.len().min(total_samples * bytes_per_sample);
    let slice = &raw[..usable_bytes];

    if fmt.is_float && fmt.bits_per_sample == 32 {
        for chunk in slice.chunks_exact(4) {
            let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            out.push(if v.is_finite() { v } else { 0.0 });
        }
    } else if !fmt.is_float && fmt.bits_per_sample == 16 {
        for chunk in slice.chunks_exact(2) {
            let v = i16::from_le_bytes([chunk[0], chunk[1]]);
            out.push(v as f32 / 32768.0);
        }
    } else if !fmt.is_float && fmt.bits_per_sample == 24 {
        for chunk in slice.chunks_exact(3) {
            // Sign-extend 24-bit little-endian integer into i32.
            let raw_i32 = ((chunk[0] as i32) << 8)
                | ((chunk[1] as i32) << 16)
                | ((chunk[2] as i32) << 24);
            out.push(raw_i32 as f32 / 2147483648.0);
        }
    } else if !fmt.is_float && fmt.bits_per_sample == 32 {
        for chunk in slice.chunks_exact(4) {
            let v = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            out.push(v as f32 / 2147483648.0);
        }
    } else if !fmt.is_float && fmt.bits_per_sample == 8 {
        for &b in slice {
            out.push((b as f32 - 128.0) / 128.0);
        }
    } else {
        out.resize(total_samples, 0.0);
    }

    if out.len() < total_samples {
        out.resize(total_samples, 0.0);
    }
}

pub struct WasapiLoopbackStream {
    stop_flag: Arc<AtomicBool>,
    stop_event: Arc<OwnedWinHandle>,
    thread: Option<JoinHandle<()>>,
    format: WasapiLoopbackFormat,
    device_name: String,
}

impl WasapiLoopbackStream {
    pub fn format(&self) -> WasapiLoopbackFormat {
        self.format
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// Probes & opens the target Windows playback device using native WASAPI loopback
    /// (`AUTOCONVERTPCM` with real speaker mask first, falling back to verbatim
    /// `GetMixFormat()` and polling fallback on legacy Windows) and spawns a high-priority
    /// capture loop.
    pub fn start<F, R>(
        audio_input: String,
        mut on_samples: F,
        mut on_restart: R,
    ) -> ResultType<Self>
    where
        F: FnMut(&[f32]) + Send + 'static,
        R: FnMut(&str) + Send + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_event = Arc::new(OwnedWinHandle::new(unsafe {
            CreateEventW(None, true, false, PCWSTR::null())
                .map_err(|e| anyhow!("CreateEventW(stop) failed: {e:?}"))?
        })?);

        let (init_tx, init_rx) =
            std::sync::mpsc::sync_channel::<ResultType<(WasapiLoopbackFormat, String)>>(1);

        let stop_flag_bg = stop_flag.clone();
        let stop_event_bg = stop_event.clone();

        let thread = thread::Builder::new()
            .name("wasapi-loopback".to_owned())
            .spawn(move || {
                let _com = match ComGuard::init() {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };

                let init_res = (|| -> ResultType<(
                    IMMDeviceEnumerator,
                    IAudioClient,
                    IAudioCaptureClient,
                    WasapiLoopbackFormat,
                    String,
                    String,
                    bool,
                    bool,
                    Option<OwnedWinHandle>,
                )> {
                    let enumerator: IMMDeviceEnumerator = unsafe {
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                            .map_err(|e| anyhow!("CoCreateInstance(MMDeviceEnumerator): {e:?}"))?
                    };
                    let (device, device_id, device_name, follow_default) =
                        resolve_render_device(&enumerator, &audio_input)?;

                    let mut audio_client: IAudioClient = unsafe {
                        device
                            .Activate(CLSCTX_ALL, None)
                            .map_err(|e| anyhow!("IMMDevice::Activate(IAudioClient): {e:?}"))?
                    };

                    let mix_ptr = unsafe {
                        audio_client
                            .GetMixFormat()
                            .map_err(|e| anyhow!("IAudioClient::GetMixFormat: {e:?}"))?
                    };
                    let mix_desc = unsafe { describe_waveformat(mix_ptr) };

                    let stereo_48k = make_stereo_48k_f32_format();
                    let base_flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
                    let autoconvert_flags = base_flags
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

                    let (chosen_format, use_event_callback) = unsafe {
                        // Attempt 1: Sunshine-proven AUTOCONVERTPCM stereo 48 kHz F32 with explicit
                        // SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT channel mask.
                        if audio_client
                            .Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                autoconvert_flags,
                                0,
                                0,
                                &stereo_48k.Format as *const WAVEFORMATEX,
                                None,
                            )
                            .is_ok()
                        {
                            let fmt = WasapiLoopbackFormat {
                                sample_rate: 48_000,
                                channels: 2,
                                bits_per_sample: 32,
                                valid_bits_per_sample: 32,
                                is_float: true,
                                channel_mask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
                            };
                            (fmt, true)
                        } else {
                            // Re-activate fresh IAudioClient because a failed Initialize can taint it.
                            audio_client = device
                                .Activate(CLSCTX_ALL, None)
                                .map_err(|e| anyhow!("Re-activate IAudioClient: {e:?}"))?;
                            let native_fmt = mix_desc.as_ref().copied().map_err(|e| anyhow!("{e:#}"))?;
                            // Attempt 2: Verbatim GetMixFormat() with event-driven loopback.
                            if audio_client
                                .Initialize(
                                    AUDCLNT_SHAREMODE_SHARED,
                                    base_flags,
                                    0,
                                    0,
                                    mix_ptr,
                                    None,
                                )
                                .is_ok()
                            {
                                (native_fmt, true)
                            } else {
                                // Attempt 3: Polling fallback (e.g. legacy Win7 / unusual virtual driver).
                                audio_client = device
                                    .Activate(CLSCTX_ALL, None)
                                    .map_err(|e| anyhow!("Re-activate IAudioClient (poll): {e:?}"))?;
                                audio_client
                                    .Initialize(
                                        AUDCLNT_SHAREMODE_SHARED,
                                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                                        200_000, // 20 ms buffer
                                        0,
                                        mix_ptr,
                                        None,
                                    )
                                    .map_err(|e| {
                                        anyhow!(
                                            "IAudioClient::Initialize loopback failed for {} ({:?}): {e:?}",
                                            device_name,
                                            native_fmt
                                        )
                                    })?;
                                (native_fmt, false)
                            }
                        }
                    };

                    unsafe {
                        CoTaskMemFree(Some(mix_ptr as *const c_void));
                    }

                    let sample_ready_event = if use_event_callback {
                        let ev = OwnedWinHandle::new(unsafe {
                            CreateEventW(None, false, false, PCWSTR::null())
                                .map_err(|e| anyhow!("CreateEventW(sample_ready): {e:?}"))?
                        })?;
                        unsafe {
                            audio_client
                                .SetEventHandle(ev.raw())
                                .map_err(|e| anyhow!("IAudioClient::SetEventHandle: {e:?}"))?;
                        }
                        Some(ev)
                    } else {
                        None
                    };

                    let capture_client: IAudioCaptureClient = unsafe {
                        audio_client
                            .GetService()
                            .map_err(|e| anyhow!("IAudioClient::GetService(IAudioCaptureClient): {e:?}"))?
                    };

                    unsafe {
                        audio_client
                            .Start()
                            .map_err(|e| anyhow!("IAudioClient::Start: {e:?}"))?;
                    }

                    log::info!(
                        "Native WASAPI loopback started: device='{}' rate={}Hz ch={} bits={} float={} mask=0x{:X} event_driven={}",
                        device_name,
                        chosen_format.sample_rate,
                        chosen_format.channels,
                        chosen_format.bits_per_sample,
                        chosen_format.is_float,
                        chosen_format.channel_mask,
                        use_event_callback
                    );

                    Ok((
                        enumerator,
                        audio_client,
                        capture_client,
                        chosen_format,
                        device_id,
                        device_name,
                        follow_default,
                        use_event_callback,
                        sample_ready_event,
                    ))
                })();

                let (
                    enumerator,
                    audio_client,
                    capture_client,
                    chosen_format,
                    device_id,
                    device_name,
                    follow_default,
                    use_event_callback,
                    sample_ready_event,
                ) = match init_res {
                    Ok(v) => {
                        let _ = init_tx.send(Ok((v.3, v.5.clone())));
                        v
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };

                // Optional MMCSS real-time priority boost for smooth low-latency capture.
                let mut mmcss_task_index = 0u32;
                let mmcss_name = to_wide_null("Audio");
                let mmcss_handle = unsafe {
                    AvSetMmThreadCharacteristicsW(
                        PCWSTR(mmcss_name.as_ptr()),
                        &mut mmcss_task_index,
                    )
                    .ok()
                };

                // Register IMMNotificationClient so default-device switches or virtual device
                // hot-plug trigger instant restart instead of stalling.
                let notify_event = unsafe {
                    CreateEventW(None, true, false, PCWSTR::null())
                        .ok()
                        .and_then(|h| OwnedWinHandle::new(h).ok())
                        .map(Arc::new)
                };
                let restart_requested = Arc::new(AtomicBool::new(false));
                let registered_client: Option<IMMNotificationClient> =
                    notify_event.as_ref().and_then(|ev| {
                        let client: IMMNotificationClient = WasapiNotificationClient {
                            follow_default,
                            watched_device_id: device_id.clone(),
                            notify_event: ev.clone(),
                            restart_requested: restart_requested.clone(),
                        }
                        .into();
                        unsafe {
                            if enumerator.RegisterEndpointNotificationCallback(&client).is_ok() {
                                Some(client)
                            } else {
                                None
                            }
                        }
                    });

                let mut pcm_f32: Vec<f32> = Vec::with_capacity(
                    (chosen_format.sample_rate as usize / 50) * chosen_format.channels as usize,
                );
                let mut wait_handles: Vec<HANDLE> = Vec::with_capacity(3);
                wait_handles.push(stop_event_bg.raw());
                if let Some(ev) = &notify_event {
                    wait_handles.push(ev.raw());
                }
                if let Some(ev) = &sample_ready_event {
                    wait_handles.push(ev.raw());
                }

                let wait_timeout_ms = if use_event_callback { 20 } else { 10 };

                while !stop_flag_bg.load(Ordering::Acquire) {
                    let wait_res = unsafe {
                        WaitForMultipleObjects(&wait_handles, false, wait_timeout_ms)
                    };
                    if wait_res == WAIT_OBJECT_0 || stop_flag_bg.load(Ordering::Acquire) {
                        break;
                    }
                    if restart_requested.load(Ordering::Acquire) {
                        on_restart("WASAPI endpoint/default-device changed");
                        break;
                    }
                    if wait_res != WAIT_TIMEOUT && wait_res.0 == u32::MAX {
                        on_restart("WASAPI WaitForMultipleObjects failed");
                        break;
                    }

                    // Drain all queued capture packets.
                    let mut fatal_restart: Option<&'static str> = None;
                    loop {
                        if stop_flag_bg.load(Ordering::Acquire) {
                            break;
                        }
                        let next_frames = match unsafe { capture_client.GetNextPacketSize() } {
                            Ok(n) => n,
                            Err(e) => {
                                let code = e.code();
                                if code == AUDCLNT_E_DEVICE_INVALIDATED
                                    || code == AUDCLNT_E_SERVICE_NOT_RUNNING
                                {
                                    fatal_restart = Some("WASAPI device invalidated or audio service stopped");
                                } else {
                                    log::warn!(
                                        "WASAPI GetNextPacketSize failed on '{}': {e:?}",
                                        device_name
                                    );
                                    fatal_restart = Some("WASAPI GetNextPacketSize error");
                                }
                                break;
                            }
                        };
                        if next_frames == 0 {
                            break;
                        }

                        let mut data_ptr: *mut u8 = ptr::null_mut();
                        let mut num_frames: u32 = 0;
                        let mut flags: u32 = 0;
                        match unsafe {
                            capture_client.GetBuffer(
                                &mut data_ptr,
                                &mut num_frames,
                                &mut flags,
                                None,
                                None,
                            )
                        } {
                            Ok(()) => {
                                let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0
                                    || data_ptr.is_null();
                                let byte_len = (num_frames as usize)
                                    .saturating_mul(chosen_format.channels as usize)
                                    .saturating_mul((chosen_format.bits_per_sample / 8) as usize);
                                let raw_slice = if silent || byte_len == 0 {
                                    &[][..]
                                } else {
                                    unsafe { std::slice::from_raw_parts(data_ptr, byte_len) }
                                };
                                decode_wasapi_packet_to_f32(
                                    raw_slice,
                                    num_frames as usize,
                                    chosen_format,
                                    silent,
                                    &mut pcm_f32,
                                );
                                let _ = unsafe { capture_client.ReleaseBuffer(num_frames) };
                                if !pcm_f32.is_empty() {
                                    on_samples(&pcm_f32);
                                }
                            }
                            Err(e) => {
                                let code = e.code();
                                if code == AUDCLNT_E_DEVICE_INVALIDATED
                                    || code == AUDCLNT_E_SERVICE_NOT_RUNNING
                                {
                                    fatal_restart = Some("WASAPI GetBuffer device invalidated");
                                } else {
                                    log::warn!("WASAPI GetBuffer failed on '{}': {e:?}", device_name);
                                    fatal_restart = Some("WASAPI GetBuffer error");
                                }
                                break;
                            }
                        }
                    }

                    if let Some(reason) = fatal_restart {
                        on_restart(reason);
                        break;
                    }
                }

                if let Some(client) = registered_client {
                    unsafe {
                        let _ = enumerator.UnregisterEndpointNotificationCallback(&client);
                    }
                }
                unsafe {
                    let _ = audio_client.Stop();
                }
                if let Some(h) = mmcss_handle {
                    unsafe {
                        let _ = AvRevertMmThreadCharacteristics(h);
                    }
                }
                log::info!("Native WASAPI loopback stopped: device='{}'", device_name);
            })
            .context("Failed to spawn wasapi-loopback thread")?;

        match init_rx.recv() {
            Ok(Ok((format, device_name))) => Ok(Self {
                stop_flag,
                stop_event,
                thread: Some(thread),
                format,
                device_name,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                bail!("wasapi-loopback thread exited during initialization");
            }
        }
    }
}

impl Drop for WasapiLoopbackStream {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        unsafe {
            let _ = SetEvent(self.stop_event.raw());
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

// ============================================================================
// Default Audio Endpoint Guard (IPolicyConfig) & Opt-In Steam Driver Installer
// ============================================================================

const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

#[repr(C)]
struct IPolicyConfigVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    _get_mix_format: *const c_void,
    _get_device_format: *const c_void,
    _reset_device_format: *const c_void,
    _set_device_format: *const c_void,
    _get_processing_period: *const c_void,
    _set_processing_period: *const c_void,
    _get_share_mode: *const c_void,
    _set_share_mode: *const c_void,
    _get_property_value: *const c_void,
    _set_property_value: *const c_void,
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, *const u16, ERole) -> HRESULT,
    _set_endpoint_visibility: *const c_void,
}

#[repr(C)]
struct RawIPolicyConfig {
    vtbl: *const IPolicyConfigVtbl,
}

struct PolicyConfigClient(*mut RawIPolicyConfig);

impl PolicyConfigClient {
    fn new() -> Option<Self> {
        unsafe {
            let unk: windows::core::IUnknown =
                CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL).ok()?;
            let mut raw: *mut c_void = ptr::null_mut();
            let hr = unk.query(&IID_IPOLICY_CONFIG, &mut raw);
            if hr.is_ok() && !raw.is_null() {
                Some(Self(raw as *mut RawIPolicyConfig))
            } else {
                None
            }
        }
    }

    fn set_default_endpoint(&self, device_id: &str, role: ERole) -> bool {
        let wide = to_wide_null(device_id);
        unsafe {
            let vtbl = &*(*self.0).vtbl;
            let hr = (vtbl.set_default_endpoint)(self.0 as *mut c_void, wide.as_ptr(), role);
            hr.is_ok()
        }
    }
}

impl Drop for PolicyConfigClient {
    fn drop(&mut self) {
        unsafe {
            let vtbl = &*(*self.0).vtbl;
            (vtbl.release)(self.0 as *mut c_void);
        }
    }
}

#[derive(Clone)]
struct SavedDefaultEndpoint {
    flow: EDataFlow,
    role: ERole,
    id: String,
}

fn snapshot_default_endpoints() -> (Vec<SavedDefaultEndpoint>, HashSet<String>) {
    let mut defaults = Vec::new();
    let mut active_ids = HashSet::new();
    let Ok(_com) = ComGuard::init() else {
        return (defaults, active_ids);
    };
    let Ok(enumerator) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return (defaults, active_ids);
    };
    for flow in [eRender, eCapture] {
        for role in [eConsole, eMultimedia, eCommunications] {
            if let Ok(dev) = unsafe { enumerator.GetDefaultAudioEndpoint(flow, role) } {
                if let Ok(raw) = unsafe { dev.GetId() } {
                    if let Some(id) = unsafe { pwstr_to_string_and_free(raw) } {
                        defaults.push(SavedDefaultEndpoint { flow, role, id });
                    }
                }
            }
        }
        if let Ok(col) = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) } {
            let count = unsafe { col.GetCount().unwrap_or(0) };
            for i in 0..count {
                if let Ok(dev) = unsafe { col.Item(i) } {
                    if let Ok(raw) = unsafe { dev.GetId() } {
                        if let Some(id) = unsafe { pwstr_to_string_and_free(raw) } {
                            active_ids.insert(id);
                        }
                    }
                }
            }
        }
    }
    (defaults, active_ids)
}

fn restore_defaults_if_hijacked_by_steam(
    original: &[SavedDefaultEndpoint],
    pre_existing_ids: &HashSet<String>,
) -> bool {
    if original.is_empty() {
        return false;
    }
    let Ok(_com) = ComGuard::init() else {
        return false;
    };
    let Ok(enumerator) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return false;
    };
    let Some(policy) = PolicyConfigClient::new() else {
        return false;
    };

    let mut restored = false;
    for saved in original {
        let Ok(cur) = (unsafe { enumerator.GetDefaultAudioEndpoint(saved.flow, saved.role) }) else {
            continue;
        };
        let cur_id = unsafe { cur.GetId().ok().and_then(|p| pwstr_to_string_and_free(p)) }
            .unwrap_or_default();
        if cur_id.eq_ignore_ascii_case(&saved.id) || pre_existing_ids.contains(&cur_id) {
            continue;
        }
        let friendly = unsafe { read_device_string_prop(&cur, &PKEY_Device_FriendlyName) };
        let adapter = unsafe { read_device_string_prop(&cur, &PKEY_DeviceInterface_FriendlyName) };
        let desc = unsafe { read_device_string_prop(&cur, &PKEY_Device_DeviceDesc) };
        if classify_virtual_audio(&friendly, &adapter, &desc)
            == VirtualAudioKind::SteamStreamingSpeakers
        {
            if policy.set_default_endpoint(&saved.id, saved.role) {
                restored = true;
            }
        }
    }
    restored
}

fn ensure_steam_endpoint_unmuted_for_headless() {
    let Ok(_com) = ComGuard::init() else {
        return;
    };
    let Ok(enumerator) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return;
    };
    let endpoints = enumerate_render_endpoints(&enumerator);
    for ep in endpoints
        .iter()
        .filter(|d| d.state == EndpointState::Active && d.is_steam_streaming)
    {
        let wide = to_wide_null(&ep.id);
        if let Ok(dev) = unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) } {
            if let Ok(vol) = unsafe { dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) } {
                unsafe {
                    if let Ok(muted) = vol.GetMute() {
                        if muted.as_bool() {
                            let _ = vol.SetMute(false, ptr::null());
                        }
                    }
                    if let Ok(level) = vol.GetMasterVolumeLevelScalar() {
                        if level <= 0.001 {
                            let _ = vol.SetMasterVolumeLevelScalar(1.0, ptr::null());
                        }
                    }
                }
            }
        }
    }
}

fn enable_existing_steam_devices() -> ResultType<usize> {
    let mut enabled_count = 0usize;
    unsafe {
        let dev_info = SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_MEDIA),
            PCWSTR::null(),
            None,
            DIGCF_ALLCLASSES,
        )
        .map_err(|e| anyhow!("SetupDiGetClassDevsW failed: {e:?}"))?;
        if dev_info.is_invalid() {
            bail!("SetupDiGetClassDevsW returned invalid handle");
        }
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
            if !device_matches_steam_speakers(dev_info, &data) {
                continue;
            }
            let mut status = CM_DEVNODE_STATUS_FLAGS(0);
            let mut problem = CM_PROB(0);
            if CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0) == CR_SUCCESS
                && problem == CM_PROB_DISABLED
            {
                let params = SP_PROPCHANGE_PARAMS {
                    ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                        cbSize: mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                        InstallFunction: DIF_PROPERTYCHANGE,
                    },
                    StateChange: DICS_ENABLE,
                    Scope: DICS_FLAG_GLOBAL,
                    HwProfile: 0,
                };
                if SetupDiSetClassInstallParamsW(
                    dev_info,
                    Some(&data),
                    Some(&params.ClassInstallHeader),
                    mem::size_of::<SP_PROPCHANGE_PARAMS>() as u32,
                )
                .is_ok()
                    && SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, dev_info, Some(&mut data))
                        .is_ok()
                {
                    enabled_count += 1;
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    Ok(enabled_count)
}

fn create_root_steam_device_node_if_missing() -> ResultType<()> {
    let probe = probe_steam_speakers_setupdi();
    if probe.device_present {
        return Ok(());
    }
    unsafe {
        let dev_info = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_MEDIA), None)
            .map_err(|e| anyhow!("SetupDiCreateDeviceInfoList failed: {e:?}"))?;
        if dev_info.is_invalid() {
            bail!("SetupDiCreateDeviceInfoList returned invalid handle");
        }
        let class_name = to_wide_null("MEDIA");
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let res = (|| -> ResultType<()> {
            SetupDiCreateDeviceInfoW(
                dev_info,
                PCWSTR(class_name.as_ptr()),
                &GUID_DEVCLASS_MEDIA,
                PCWSTR::null(),
                None,
                DICD_GENERATE_ID,
                Some(&mut dev_data),
            )
            .map_err(|e| anyhow!("SetupDiCreateDeviceInfoW failed: {e:?}"))?;

            // Multi-SZ hardware ID list: "ROOT\SteamStreamingSpeakers\0\0"
            let mut hwid_wide = to_wide_null(STEAM_SPEAKERS_HWID);
            hwid_wide.push(0);
            let hwid_bytes = std::slice::from_raw_parts(
                hwid_wide.as_ptr() as *const u8,
                hwid_wide.len() * 2,
            );
            SetupDiSetDeviceRegistryPropertyW(
                dev_info,
                &mut dev_data,
                SPDRP_HARDWAREID,
                Some(hwid_bytes),
            )
            .map_err(|e| anyhow!("SetupDiSetDeviceRegistryPropertyW(HARDWAREID) failed: {e:?}"))?;

            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, dev_info, Some(&mut dev_data))
                .map_err(|e| anyhow!("SetupDiCallClassInstaller(DIF_REGISTERDEVICE) failed: {e:?}"))?;
            Ok(())
        })();
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
        res
    }
}

fn install_inf_via_newdev(inf_path: &Path) -> ResultType<()> {
    use winapi::um::libloaderapi::{FreeLibrary, GetProcAddress, LoadLibraryW};
    type UpdateDriverFn = unsafe extern "system" fn(
        hwnd_parent: *mut c_void,
        hardware_id: *const u16,
        full_inf_path: *const u16,
        install_flags: u32,
        b_reboot_required: *mut i32,
    ) -> i32;
    type DiInstallDriverFn = unsafe extern "system" fn(
        hwnd_parent: *mut c_void,
        full_inf_path: *const u16,
        flags: u32,
        need_reboot: *mut i32,
    ) -> i32;

    const INSTALLFLAG_FORCE: u32 = 0x00000001;
    const DIIRFLAG_FORCE_INF: u32 = 0x00000002;

    let dll_name = to_wide_null("newdev.dll");
    let hmod = unsafe { LoadLibraryW(dll_name.as_ptr()) };
    if hmod.is_null() {
        bail!("Failed to load newdev.dll");
    }

    let inf_wide = to_wide_null(&inf_path.to_string_lossy());
    let hwid_wide = to_wide_null(STEAM_SPEAKERS_HWID);
    let mut reboot_required = 0i32;

    let res = unsafe {
        let update_proc = GetProcAddress(
            hmod,
            b"UpdateDriverForPlugAndPlayDevicesW\0".as_ptr() as *const i8,
        );
        let di_proc = GetProcAddress(hmod, b"DiInstallDriverW\0".as_ptr() as *const i8);

        let mut ok = false;
        let mut last_err = 0u32;

        // First try DiInstallDriverW which installs the package and processes [DeviceInstall32].
        if !di_proc.is_null() {
            let f: DiInstallDriverFn = mem::transmute(di_proc);
            if f(ptr::null_mut(), inf_wide.as_ptr(), DIIRFLAG_FORCE_INF, &mut reboot_required) != 0
            {
                ok = true;
            } else {
                last_err = winapi::um::errhandlingapi::GetLastError();
            }
        }

        // Ensure ROOT\SteamStreamingSpeakers node exists and is bound via UpdateDriverForPlugAndPlayDevicesW.
        if !ok || !probe_steam_speakers_setupdi().device_present {
            if let Err(e) = create_root_steam_device_node_if_missing() {
                log::warn!("create_root_steam_device_node_if_missing: {e:#}");
            }
            if !update_proc.is_null() {
                let f: UpdateDriverFn = mem::transmute(update_proc);
                if f(
                    ptr::null_mut(),
                    hwid_wide.as_ptr(),
                    inf_wide.as_ptr(),
                    INSTALLFLAG_FORCE,
                    &mut reboot_required,
                ) != 0
                {
                    ok = true;
                } else {
                    last_err = winapi::um::errhandlingapi::GetLastError();
                }
            }
        }

        FreeLibrary(hmod);
        if ok {
            Ok(())
        } else {
            bail!(
                "Steam Streaming Speakers driver installation failed (Win32 error {})",
                last_err
            )
        }
    };
    res
}

/// Executes opt-in installation or enabling of `Steam Streaming Speakers`.
/// MUST only be invoked after explicit user action; never auto-runs on startup,
/// never downgrades an existing Steam/third-party driver, and preserves prior
/// default playback devices on non-headless systems.
pub fn install_or_enable_steam_streaming_speakers() -> SteamDriverInstallResult {
    let probe = probe_steam_speakers_setupdi();
    let bundled_dir = bundled_steam_driver_dir();
    let bundled_ver = bundled_steam_driver_version();
    let installed_ver_str = probe.driver_version.map(|v| v.to_string_dotted());
    let bundled_ver_str = bundled_ver.map(|v| v.to_string_dotted());

    let action = decide_steam_driver_action(
        probe.driver_version,
        probe.device_present,
        probe.device_enabled,
        bundled_ver,
    );

    if action == SteamDriverAction::AlreadyActive {
        crate::audio_service::restart();
        return SteamDriverInstallResult {
            ok: true,
            action: "already_active".to_owned(),
            requires_elevation: false,
            installed_version: installed_ver_str,
            bundled_version: bundled_ver_str,
            restored_previous_default: false,
            message: "Steam Streaming Speakers is already installed and active (kept existing driver without downgrade).".to_owned(),
        };
    }

    if !crate::platform::windows::is_elevated(None).unwrap_or(false) {
        return SteamDriverInstallResult {
            ok: false,
            action: "requires_elevation".to_owned(),
            requires_elevation: true,
            installed_version: installed_ver_str,
            bundled_version: bundled_ver_str,
            restored_previous_default: false,
            message: "Administrator elevation is required to install or enable Steam Streaming Speakers.".to_owned(),
        };
    }

    let (saved_defaults, pre_existing_ids) = snapshot_default_endpoints();
    let had_render_default = saved_defaults.iter().any(|d| d.flow == eRender);

    let result = match action {
        SteamDriverAction::EnableExistingDisabled => match enable_existing_steam_devices() {
            Ok(n) => Ok((
                "enabled_existing",
                format!("Enabled existing Steam Streaming Speakers device ({n} node(s), kept existing driver version)."),
            )),
            Err(e) => Err(e),
        },
        SteamDriverAction::AlreadyInstalledNewerOrEqualNoNode => {
            // Never force our older INF over a newer DriverStore version; only create root node
            // and let PnP bind to the existing newer driver in DriverStore.
            match create_root_steam_device_node_if_missing() {
                Ok(()) => Ok((
                    "bound_existing_newer",
                    "Created Steam Streaming Speakers device node using existing newer/equal driver without downgrade.".to_owned(),
                )),
                Err(e) => Err(e),
            }
        }
        SteamDriverAction::InstallOrUpgrade => match bundled_dir {
            Some(dir) => {
                let inf = dir.join(STEAM_DRIVER_INF_NAME);
                match install_inf_via_newdev(&inf) {
                    Ok(()) => Ok((
                        "installed",
                        "Installed Steam Streaming Speakers driver successfully.".to_owned(),
                    )),
                    Err(e) => Err(e),
                }
            }
            None => Err(anyhow!(
                "Bundled SteamStreamingSpeakers driver files not found under {}",
                STEAM_DRIVER_SUBDIR
            )),
        },
        SteamDriverAction::MissingBundledPayload => Err(anyhow!(
            "Bundled SteamStreamingSpeakers driver files not found under {}",
            STEAM_DRIVER_SUBDIR
        )),
        SteamDriverAction::AlreadyActive => unreachable!(),
    };

    match result {
        Ok((act, msg)) => {
            let mut restored_default = false;
            if had_render_default {
                // Non-headless machine: guard against Steam Streaming Speakers hijacking
                // the user's physical speakers during delayed PnP endpoint publication.
                for delay_ms in [250u64, 750, 1500] {
                    thread::sleep(Duration::from_millis(delay_ms));
                    if restore_defaults_if_hijacked_by_steam(&saved_defaults, &pre_existing_ids) {
                        restored_default = true;
                    }
                }
            } else {
                // Headless machine: wait briefly for endpoint publication and ensure unmuted.
                thread::sleep(Duration::from_millis(800));
                ensure_steam_endpoint_unmuted_for_headless();
            }
            crate::audio_service::restart();
            let refreshed = probe_steam_speakers_setupdi();
            SteamDriverInstallResult {
                ok: true,
                action: act.to_owned(),
                requires_elevation: false,
                installed_version: refreshed
                    .driver_version
                    .map(|v| v.to_string_dotted())
                    .or(installed_ver_str),
                bundled_version: bundled_ver_str,
                restored_previous_default: restored_default,
                message: msg,
            }
        }
        Err(e) => SteamDriverInstallResult {
            ok: false,
            action: "failed".to_owned(),
            requires_elevation: false,
            installed_version: installed_ver_str,
            bundled_version: bundled_ver_str,
            restored_previous_default: false,
            message: format!("{e:#}"),
        },
    }
}

/// Runs `install_or_enable_steam_streaming_speakers()` directly when elevated,
/// or spawns `<current_exe> --install-steam-audio` via UAC `runas` when called
/// from the non-elevated Flutter settings UI.
pub fn trigger_steam_audio_install_from_ui() -> SteamDriverInstallResult {
    if crate::platform::windows::is_elevated(None).unwrap_or(false) {
        return install_or_enable_steam_streaming_speakers();
    }
    let Ok(exe) = std::env::current_exe() else {
        return SteamDriverInstallResult {
            ok: false,
            action: "failed".to_owned(),
            requires_elevation: true,
            installed_version: None,
            bundled_version: bundled_steam_driver_version().map(|v| v.to_string_dotted()),
            restored_previous_default: false,
            message: "Unable to locate current RustDesk executable for elevation.".to_owned(),
        };
    };

    use winapi::um::shellapi::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use winapi::um::processthreadsapi::GetExitCodeProcess;
    use winapi::um::synchapi::WaitForSingleObject;

    let verb = to_wide_null("runas");
    let file = to_wide_null(&exe.to_string_lossy());
    let params = to_wide_null("--install-steam-audio");
    let mut sei: SHELLEXECUTEINFOW = unsafe { mem::zeroed() };
    sei.cbSize = mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS;
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = file.as_ptr();
    sei.lpParameters = params.as_ptr();
    sei.nShow = winapi::um::winuser::SW_HIDE;

    let launched = unsafe { ShellExecuteExW(&mut sei) } != 0;
    if !launched {
        let err = unsafe { winapi::um::errhandlingapi::GetLastError() };
        return SteamDriverInstallResult {
            ok: false,
            action: "elevation_cancelled".to_owned(),
            requires_elevation: true,
            installed_version: probe_steam_speakers_setupdi()
                .driver_version
                .map(|v| v.to_string_dotted()),
            bundled_version: bundled_steam_driver_version().map(|v| v.to_string_dotted()),
            restored_previous_default: false,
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

    // Notify running service/local audio capture to re-evaluate endpoints.
    crate::audio_service::restart();
    let diag = inspect_audio_host();
    let ok = exit_code == 0 || diag.steam_device_enabled;
    SteamDriverInstallResult {
        ok,
        action: if ok { "installed_elevated" } else { "elevated_failed" }.to_owned(),
        requires_elevation: false,
        installed_version: diag.steam_driver_version,
        bundled_version: diag.steam_bundled_version,
        restored_previous_default: false,
        message: if ok {
            "Steam Streaming Speakers ready.".to_owned()
        } else {
            format!("Elevated Steam audio driver installation exited with code {exit_code}.")
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_driver_versions_and_compares_strictly() {
        let v1 = parse_driver_version("17.56.13.764").unwrap();
        let v2 = parse_driver_version("17.56.13.765").unwrap();
        let v3 = parse_driver_version("18.0.0.1").unwrap();
        assert_eq!(v1, DriverVersion(17, 56, 13, 764));
        assert!(v1 < v2);
        assert!(v2 < v3);
        assert_eq!(v1.to_string_dotted(), "17.56.13.764");
        assert!(parse_driver_version("").is_none());
        assert!(parse_driver_version("1.2.3.4.5").is_none());
    }

    #[test]
    fn parses_steam_inf_driver_ver() {
        let inf = r#"
[Version]
Signature="$CHICAGO$"
Class=MEDIA
DriverVer=07/20/2017,17.56.13.764 ; comment
CatalogFile=SteamStreamingSpeakers.cat
"#;
        assert_eq!(
            parse_inf_driver_version(inf),
            Some(DriverVersion(17, 56, 13, 764))
        );
    }

    #[test]
    fn never_downgrades_newer_or_equal_steam_driver() {
        let bundled = Some(DriverVersion(17, 56, 13, 764));
        let newer = Some(DriverVersion(18, 1, 0, 100));

        // Active & newer -> keep untouched.
        assert_eq!(
            decide_steam_driver_action(newer, true, true, bundled),
            SteamDriverAction::AlreadyActive
        );
        // Active & equal -> keep untouched.
        assert_eq!(
            decide_steam_driver_action(bundled, true, true, bundled),
            SteamDriverAction::AlreadyActive
        );
        // Disabled & newer -> only enable, never overwrite/downgrade.
        assert_eq!(
            decide_steam_driver_action(newer, true, false, bundled),
            SteamDriverAction::EnableExistingDisabled
        );
        // No node & newer in DriverStore -> bind existing newer, never force older INF.
        assert_eq!(
            decide_steam_driver_action(newer, false, false, bundled),
            SteamDriverAction::AlreadyInstalledNewerOrEqualNoNode
        );
        // Not installed & bundled present -> install allowed.
        assert_eq!(
            decide_steam_driver_action(None, false, false, bundled),
            SteamDriverAction::InstallOrUpgrade
        );
        // Strictly older installed -> upgrade allowed on explicit opt-in.
        assert_eq!(
            decide_steam_driver_action(Some(DriverVersion(17, 0, 0, 1)), true, true, bundled),
            SteamDriverAction::InstallOrUpgrade
        );
    }

    #[test]
    fn classifies_four_audio_host_states() {
        let steam_ep = AudioEndpointInfo {
            id: "steam".into(),
            friendly_name: "Speakers (Steam Streaming Speakers)".into(),
            adapter_name: "Steam Streaming Speakers".into(),
            description: "Steam Streaming Speakers".into(),
            state: EndpointState::Active,
            is_default: true,
            is_virtual: true,
            is_steam_streaming: true,
        };
        let phys_ep = AudioEndpointInfo {
            id: "realtek".into(),
            friendly_name: "Speakers (Realtek High Definition Audio)".into(),
            adapter_name: "Realtek High Definition Audio".into(),
            description: "Speakers".into(),
            state: EndpointState::Active,
            is_default: true,
            is_virtual: false,
            is_steam_streaming: false,
        };
        let disabled_ep = AudioEndpointInfo {
            state: EndpointState::Disabled,
            is_default: false,
            ..phys_ep.clone()
        };

        assert_eq!(
            classify_host_state(false, true, std::slice::from_ref(&phys_ep)),
            AudioHostState::NoAudioService
        );
        assert_eq!(
            classify_host_state(true, false, &[]),
            AudioHostState::NoAudioService
        );
        assert_eq!(
            classify_host_state(true, true, &[disabled_ep]),
            AudioHostState::NoPlaybackDevice
        );
        assert_eq!(
            classify_host_state(true, true, &[phys_ep]),
            AudioHostState::PhysicalOrGenericVirtual
        );
        assert_eq!(
            classify_host_state(true, true, &[steam_ep]),
            AudioHostState::SteamStreamingSpeakers
        );
    }

    #[test]
    fn decodes_wasapi_packets_correctly() {
        let mut out = Vec::new();
        let fmt_f32 = WasapiLoopbackFormat {
            sample_rate: 48_000,
            channels: 2,
            bits_per_sample: 32,
            valid_bits_per_sample: 32,
            is_float: true,
            channel_mask: 0x3,
        };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0.5f32.to_le_bytes());
        bytes.extend_from_slice(&(-0.25f32).to_le_bytes());
        decode_wasapi_packet_to_f32(&bytes, 1, fmt_f32, false, &mut out);
        assert_eq!(out, vec![0.5, -0.25]);

        // Silent flag must output exact zero frames even with empty slice.
        decode_wasapi_packet_to_f32(&[], 3, fmt_f32, true, &mut out);
        assert_eq!(out, vec![0.0; 6]);

        // 16-bit PCM decoding.
        let fmt_i16 = WasapiLoopbackFormat {
            bits_per_sample: 16,
            valid_bits_per_sample: 16,
            is_float: false,
            ..fmt_f32
        };
        let mut i16_bytes = Vec::new();
        i16_bytes.extend_from_slice(&16384i16.to_le_bytes());
        i16_bytes.extend_from_slice(&(-32768i16).to_le_bytes());
        decode_wasapi_packet_to_f32(&i16_bytes, 1, fmt_i16, false, &mut out);
        assert!((out[0] - 0.5).abs() < 1e-4);
        assert!((out[1] - (-1.0)).abs() < 1e-4);
    }

    #[test]
    fn inspects_live_windows_audio_host_without_panicking() {
        let diag = inspect_audio_host();
        assert!(!diag.message.is_empty());
        // If bundled driver files are present in res/drivers, version must parse cleanly.
        if diag.steam_bundled_available {
            assert_eq!(
                diag.steam_bundled_version.as_deref(),
                Some("17.56.13.764")
            );
        }
    }
}
