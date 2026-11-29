# Optional external Windows input components

## Distribution boundary

RustDesk releases must not contain GameViewer application binaries, services, DLLs, drivers, catalogs, INF files or executable sidecar signatures. Do not copy the user's GameViewer directory into the Flutter runner, portable payload, MSI source or CI staging directory. The ordinary release must remain usable without this optional integration.

If an external adapter is implemented, distribute only independently authored adapter code and its own notices as a separate, opt-in package. The user supplies any external component separately and points the adapter at its existing location. Do not download, embed, extract or install GameViewer as a side effect of building, installing or enabling RustDesk.

Suggested local layout:

```text
D:\Applications\RustDesk\                         main application
D:\Applications\RustDesk-ExternalInput\            separate adapter, if implemented
<user-selected GameViewer installation>\           user-supplied external component
```

A separate download and a risk notice do not establish permission to redistribute third-party files or override their access restrictions. This document defines a technical packaging boundary; it does not certify third-party license rights.

## Current integration status

The controller-side Raw Input draft and a native Windows receiver integration are now present in source. An independently written standalone adapter prototype is under `tools/gvinput-adapter`. They target the legacy `gvinput` driver shipped with the locally supplied GameViewer 4.33.0.8907, using its normal vendor HID output interface. Both native implementations completed an authorized six-report local micro-movement test with exact Raw Input observations. Full-client compilation and remote game validation remain pending.

Enable the host's experimental option only after accepting its risk notice. The exact option is `enable-gameviewer-vhid=Y`; an empty value does not enable it. When enabled, relative mouse input prefers a compatible installed legacy device. No GameViewer component is downloaded or installed by this option.

The newer `uuycinput` sample verifies the calling EXE with a vendor sidecar signature and is not supported by this backend. Its restriction must not be confused with the legacy driver's normal vendor interface.

Do not advertise an installed driver as a working RustDesk backend. Report an unavailable or unsupported backend explicitly. Process impersonation, executable replacement, cross-process injection to bypass caller verification, and weakening driver signature enforcement are outside this integration design.

An external adapter may use a documented third-party API or a compatible component's public interface. The adapter must run as its own identifiable process. RustDesk's existing connection authorization and keyboard/mouse permissions remain mandatory before any input is submitted.

## Separate adapter contract

The following is a design for future implementation, not an existing protocol endpoint:

- Use a local named pipe restricted to the intended Windows account and service identity. Do not expose an unauthenticated TCP input server.
- Negotiate protocol version and concrete capabilities before accepting input: relative motion, buttons, vertical/horizontal wheel and keyboard are distinct capabilities.
- Keep movement counts integral and preserve totals when splitting to the backend's range. Keep button state with the backend that owns that device.
- Release all held buttons/keys when permission is revoked, a session disconnects, the adapter stops or the backend changes. Test this with the selected real backend before enabling it by default.
- Check the exact external component's identity and version. Signature validity is one diagnostic, not proof of integration support, safety or game compatibility.
- Keep the external adapter disabled until the user explicitly selects it and accepts a version-specific risk notice. A component or adapter change requires review of that selection.

Risk notice copy for the optional adapter:

> Experimental external input adapter — Use at your own risk. This adapter depends on third-party software that you obtain separately. It may cause stuck input, lost control, driver instability or application incompatibility. Game and anti-cheat compatibility are unverified. RustDesk does not include or maintain the external component. Keep a local way to stop the adapter and recover control.

Chinese copy:

> 实验性外部输入适配器——使用风险由你自行承担。本适配器依赖你自行取得的第三方组件，可能出现输入卡住、失去控制、驱动不稳定或应用不兼容。游戏及反作弊兼容性尚未验证。RustDesk 不附带或维护该外部组件。启用前请保留本地停止适配器和恢复控制的方式。

This notice must describe the actual implementation. It must not imply that a driver was tested, an API is supported or a particular game accepts the device when those checks have not happened.

## Release checks

`res/packaging/check_bundle.py` rejects known GameViewer component filenames/directories and SHA-256 fingerprints of the inspected vendor-specific files, including byte-identical files renamed to another filename. Generic Qt and Microsoft redistributables are not excluded solely because the GameViewer sample also contains them.

The check runs before local Windows build output is returned, portable payload compression, MSI preprocessing, and Windows Flutter/Sciter CI staging uploads. For a direct `flutter build windows`, a manually assembled folder or a manual ZIP, run it against the completed source directory before archiving or distribution:

```powershell
python res/packaging/check_bundle.py 'D:\path\to\completed-rustdesk-bundle'
```

The checker is read-only and has no installer, driver I/O or process-launch behavior beyond running its own Python code. A rejected package is not silently filtered: packaging stops so the staging directory can be corrected.

This is a bounded packaging regression check. It does not inspect nested archives, unpack self-extracting executables, identify every future/modified GameViewer binary, certify provenance or replace a final release inventory review. Do not place prepacked external components inside the RustDesk bundle.
