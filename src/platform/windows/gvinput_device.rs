use std::{
    fmt, io, mem,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use winapi::{
    shared::{
        guiddef::GUID,
        hidpi::{HidP_GetCaps, HIDP_CAPS, HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA},
        hidsdi::{
            HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
            HIDD_ATTRIBUTES,
        },
        winerror::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS},
    },
    um::{
        fileapi::{CreateFileW, WriteFile, OPEN_EXISTING},
        handleapi::INVALID_HANDLE_VALUE,
        setupapi::{
            SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
            SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
            SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        },
        winnt::{FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_WRITE},
    },
};

type Report = [u8; 65];

#[derive(Debug)]
pub(crate) struct SendError {
    pub(crate) error: io::Error,
    /// Accepted reports preceding the failure. The failed report must never be replayed.
    pub(crate) completed_reports: u32,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({} completed reports)",
            self.error, self.completed_reports
        )
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeResult {
    Ready,
    NotFound,
    OpenFailed,
}

pub(crate) struct GvInputDevice {
    handle: OwnedHandle,
    own_buttons: u8,
    own_modifiers: u8,
    own_keys: [u8; 6],
}

impl GvInputDevice {
    pub(crate) fn probe() -> ProbeResult {
        match unique_device_path() {
            Ok(path) => match open_path(&path, GENERIC_WRITE) {
                Ok(handle) => match matches_device(&handle) {
                    Ok(true) => ProbeResult::Ready,
                    _ => ProbeResult::OpenFailed,
                },
                Err(_) => ProbeResult::OpenFailed,
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => ProbeResult::NotFound,
            Err(_) => ProbeResult::OpenFailed,
        }
    }

    pub(crate) fn open() -> io::Result<Self> {
        let path = unique_device_path()?;
        let handle = open_path(&path, GENERIC_WRITE)?;
        if !matches_device(&handle)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "gvinput identity changed while opening",
            ));
        }
        Ok(Self {
            handle,
            own_buttons: 0,
            own_modifiers: 0,
            own_keys: [0; 6],
        })
    }

    pub(crate) fn send(
        &mut self,
        buttons: u8,
        dx: i32,
        dy: i32,
        wheel: i32,
    ) -> Result<u32, SendError> {
        let reports = Reports::new(buttons, dx, dy, wheel).map_err(|error| SendError {
            error,
            completed_reports: 0,
        })?;
        let mut completed_reports = 0;
        for report in reports {
            self.submit_mouse(&report).map_err(|error| SendError {
                error,
                completed_reports,
            })?;
            completed_reports += 1;
        }
        Ok(completed_reports)
    }

    pub(crate) fn send_keyboard(&mut self, modifiers: u8, keys: [u8; 6]) -> io::Result<()> {
        if keys.iter().any(|&usage| usage > MAX_HID_KEYBOARD_USAGE) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "gvinput keyboard usage exceeds legacy descriptor range (0x00..=0x65)",
            ));
        }
        let report = encode_keyboard_report(modifiers, &keys);
        self.submit_keyboard(&report)
    }

    pub(crate) fn release(&mut self) -> io::Result<()> {
        let mut first_err = None;
        if self.own_buttons != 0 {
            if let Err(err) = self.submit_mouse(&encode_report(0, 0, 0, 0)) {
                first_err = Some(err);
            }
        }
        if self.own_modifiers != 0 || self.own_keys != [0; 6] {
            if let Err(err) = self.submit_keyboard(&encode_keyboard_report(0, &[0; 6])) {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    fn write_report(&mut self, report: &Report) -> io::Result<()> {
        let mut written = 0;
        let inner_len = u32::from(report[1]);
        // This is a synchronous normal HID output report; no buffer outlives the call.
        let success = unsafe {
            WriteFile(
                self.handle.as_raw_handle().cast(),
                report.as_ptr().cast(),
                report.len() as u32,
                &mut written,
                ptr::null_mut(),
            )
        };
        if success == 0 {
            return Err(io::Error::last_os_error());
        }
        if written != inner_len && written != 65 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!(
                    "unexpected gvinput report completion length: {written} (expected {inner_len} or 65)"
                ),
            ));
        }
        Ok(())
    }

    fn submit_mouse(&mut self, report: &Report) -> io::Result<()> {
        // A failed write can still be ambiguous; retain any possibly pressed buttons
        // until a successful state snapshot confirms their release.
        self.own_buttons |= report[3];
        self.write_report(report)?;
        self.own_buttons = report[3];
        Ok(())
    }

    fn submit_keyboard(&mut self, report: &Report) -> io::Result<()> {
        self.own_modifiers |= report[3];
        for &usage in &report[5..11] {
            if usage != 0 && !self.own_keys.contains(&usage) {
                if let Some(slot) = self.own_keys.iter_mut().find(|k| **k == 0) {
                    *slot = usage;
                }
            }
        }
        self.write_report(report)?;
        self.own_modifiers = report[3];
        self.own_keys.copy_from_slice(&report[5..11]);
        Ok(())
    }
}

impl Drop for GvInputDevice {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            eprintln!("gvinput button release failed: {error}");
        }
    }
}

pub(crate) const MAX_HID_KEYBOARD_USAGE: u8 = 0x65;

fn encode_report(buttons: u8, dx: i8, dy: i8, wheel: i8) -> Report {
    let mut report = [0; 65];
    report[..7].copy_from_slice(&[0x40, 5, 4, buttons, dx as u8, dy as u8, wheel as u8]);
    report
}

fn encode_keyboard_report(modifiers: u8, keys: &[u8; 6]) -> Report {
    let mut report = [0; 65];
    report[..5].copy_from_slice(&[0x40, 9, 7, modifiers, 0]);
    report[5..11].copy_from_slice(keys);
    report
}

struct Reports {
    buttons: u8,
    remaining: [i32; 3],
    done: bool,
}

impl Reports {
    fn new(buttons: u8, dx: i32, dy: i32, wheel: i32) -> io::Result<Self> {
        if buttons > 31
            || [dx, dy, wheel]
                .iter()
                .any(|v| !(-10_000..=10_000).contains(v))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "gvinput input exceeds supported range",
            ));
        }
        Ok(Self {
            buttons,
            remaining: [dx, dy, wheel],
            done: false,
        })
    }
}

impl Iterator for Reports {
    type Item = Report;

    fn next(&mut self) -> Option<Report> {
        if self.done {
            return None;
        }
        let mut chunk = [0; 3];
        for (value, remaining) in chunk.iter_mut().zip(self.remaining.iter_mut()) {
            *value = (*remaining).clamp(-127, 127) as i8;
            *remaining -= i32::from(*value);
        }
        self.done = self.remaining == [0; 3];
        Some(encode_report(self.buttons, chunk[0], chunk[1], chunk[2]))
    }
}

fn open_path(path: &[u16], access: u32) -> io::Result<OwnedHandle> {
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null_mut(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // CreateFileW returned a new owned handle and both invalid values were excluded.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.cast()) })
}

struct Preparsed(PHIDP_PREPARSED_DATA);

impl Drop for Preparsed {
    fn drop(&mut self) {
        if unsafe { HidD_FreePreparsedData(self.0) } == 0 {
            eprintln!(
                "gvinput HID metadata cleanup failed: {}",
                io::Error::last_os_error()
            );
        }
    }
}

fn matches_device(handle: &OwnedHandle) -> io::Result<bool> {
    let mut attributes: HIDD_ATTRIBUTES = unsafe { mem::zeroed() };
    attributes.Size = mem::size_of::<HIDD_ATTRIBUTES>() as u32;
    if unsafe { HidD_GetAttributes(handle.as_raw_handle().cast(), &mut attributes) } == 0 {
        // Attribute queries are unsupported by some unrelated HID collections.
        return Ok(false);
    }
    if attributes.VendorID != 0x00ff
        || attributes.ProductID != 0xbacc
        || attributes.VersionNumber != 1
    {
        return Ok(false);
    }
    let mut data = ptr::null_mut();
    if unsafe { HidD_GetPreparsedData(handle.as_raw_handle().cast(), &mut data) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let preparsed = Preparsed(data);
    let mut caps: HIDP_CAPS = unsafe { mem::zeroed() };
    if unsafe { HidP_GetCaps(preparsed.0, &mut caps) } != HIDP_STATUS_SUCCESS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cannot read gvinput HID capabilities",
        ));
    }
    Ok(caps.UsagePage == 0xffee && caps.Usage == 0x00cc && caps.OutputReportByteLength == 65)
}

struct DeviceInfo(HDEVINFO);

impl Drop for DeviceInfo {
    fn drop(&mut self) {
        if unsafe { SetupDiDestroyDeviceInfoList(self.0) } == 0 {
            eprintln!(
                "gvinput device enumeration cleanup failed: {}",
                io::Error::last_os_error()
            );
        }
    }
}

fn unique_device_path() -> io::Result<Vec<u16>> {
    let mut guid: GUID = unsafe { mem::zeroed() };
    unsafe { HidD_GetHidGuid(&mut guid) };
    let raw = unsafe {
        SetupDiGetClassDevsW(
            &guid,
            ptr::null(),
            ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let devices = DeviceInfo(raw);
    let mut found = None;
    for index in 0..u32::MAX {
        let mut interface: SP_DEVICE_INTERFACE_DATA = unsafe { mem::zeroed() };
        interface.cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if unsafe {
            SetupDiEnumDeviceInterfaces(devices.0, ptr::null_mut(), &guid, index, &mut interface)
        } == 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                break;
            }
            return Err(error);
        }
        let path = interface_path(&devices, &mut interface)?;
        let query = match open_path(&path, 0) {
            Ok(handle) => handle,
            Err(_) => continue, // Other HID collections can deny access to query handles.
        };
        if matches_device(&query)? {
            if found.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "multiple gvinput vendor HID devices found",
                ));
            }
            found = Some(path);
        }
    }
    found.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "gvinput vendor HID device not found",
        )
    })
}

fn interface_path(
    devices: &DeviceInfo,
    interface: &mut SP_DEVICE_INTERFACE_DATA,
) -> io::Result<Vec<u16>> {
    let mut required = 0;
    let result = unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            devices.0,
            interface,
            ptr::null_mut(),
            0,
            &mut required,
            ptr::null_mut(),
        )
    };
    let error = io::Error::last_os_error();
    if result != 0
        || error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || required < mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid HID interface path size",
        ));
    }
    // usize storage provides the structure's required alignment, unlike a byte vector.
    let mut storage = vec![0usize; (required as usize).div_ceil(mem::size_of::<usize>())];
    let detail = storage
        .as_mut_ptr()
        .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    unsafe { (*detail).cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
    if unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            devices.0,
            interface,
            detail,
            required,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let offset = mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
    let path = unsafe {
        std::slice::from_raw_parts(
            ptr::addr_of!((*detail).DevicePath).cast::<u16>(),
            (required as usize - offset) / 2,
        )
    };
    let end = path.iter().position(|v| *v == 0).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "unterminated HID interface path",
        )
    })?;
    Ok(path[..=end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_signed_report_and_button_only_state() {
        let report = Reports::new(31, -127, 127, -1).unwrap().next().unwrap();
        assert_eq!(&report[..7], &[0x40, 5, 4, 31, 129, 127, 255]);
        assert!(report[7..].iter().all(|v| *v == 0));
        let reports: Vec<_> = Reports::new(1, 0, 0, 0).unwrap().collect();
        assert_eq!(reports.len(), 1);
        assert_eq!(&reports[0][..7], &[0x40, 5, 4, 1, 0, 0, 0]);
    }

    #[test]
    fn encodes_keyboard_report_with_modifiers_and_6kro_keys() {
        let report = encode_keyboard_report(0x03, &[0x1A, 0x04, 0x16, 0x07, 0x2C, 0x00]);
        assert_eq!(
            &report[..11],
            &[0x40, 9, 7, 0x03, 0x00, 0x1A, 0x04, 0x16, 0x07, 0x2C, 0x00]
        );
        assert!(report[11..].iter().all(|v| *v == 0));
    }

    #[test]
    fn chunking_preserves_totals_and_buttons() {
        for values in [[10_000, -10_000, 255], [-128, 128, -255], [0, 0, 0]] {
            let reports: Vec<_> = Reports::new(17, values[0], values[1], values[2])
                .unwrap()
                .collect();
            assert!(reports.len() <= 79);
            let mut totals = [0i32; 3];
            for report in reports {
                assert_eq!(report[3], 17);
                for (sum, value) in totals.iter_mut().zip(&report[4..7]) {
                    let signed = *value as i8;
                    assert_ne!(signed, -128);
                    *sum += i32::from(signed);
                }
            }
            assert_eq!(totals, values);
        }
    }

    #[test]
    fn rejects_whole_request_before_encoding() {
        for values in [
            [10_001, 0, 0],
            [0, -10_001, 0],
            [0, 0, i32::MIN],
            [i32::MAX, 0, 0],
        ] {
            assert_eq!(
                Reports::new(0, values[0], values[1], values[2])
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(
            Reports::new(32, 0, 0, 0).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
