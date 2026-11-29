# Standalone gvinput adapter prototype

This is independently written Windows C++17 code that uses the normal vendor HID
output route of an **already installed** legacy GameViewer `gvinput` device. It
does not load GameViewer executables or DLLs, change the driver, or install,
remove, load, or restart any device or service. No GameViewer binary is included.
Build and distribute this helper separately from RustDesk. RustDesk's receiver is
**not wired to this helper yet**; no RustDesk build or packaging path uses it.

The target is VID `00FF`, PID `BACC`, version `1`, control collection usage page
`FFEE`, usage `00CC`, output report length `65`. Other driver variants are not
supported. Identity and report layout come from the local static analysis in
`analysis/game_mouse/legacy_gvinput/STATIC_PROTOCOL.md` outside this checkout.
Matching identity alone does not establish runtime compatibility.

From an x64 MSVC developer command prompt, in this directory:

```bat
cl /nologo /std:c++17 /EHsc /W4 /WX main.cpp /Fe:gvinput-adapter.exe /link hid.lib setupapi.lib
cl /nologo /std:c++17 /EHsc /W4 /WX protocol_tests.cpp /Fe:protocol-tests.exe
protocol-tests.exe
gvinput-adapter.exe --check
```

The three pure protocol tests perform no device I/O. `--check` enumerates HID,
queries attributes and capabilities, and opens matching devices with
`GENERIC_WRITE` and read/write sharing. It prints only `matches`, `writable`, and
numeric Win32 `status`. It never sends input or a release report. Success requires
one exact match and a successful open. Open success does not prove input delivery.

`--serve --accept-risk` is an explicit input-capable mode for a trusted parent
process. Both inherited standard handles must be pipes (`GetFileType`); no TCP
or other listener is created. The helper treats its inherited pipes as the trust
boundary and does not authenticate a peer. The parent must restrict inherited
handles and must not forward untrusted callers directly. Launching with a console
or ordinary file redirection is refused. Diagnostics go to stderr; stdout is
binary protocol only. Serve refuses zero or multiple matching devices.

Each request is exactly 16 bytes, little endian:

| Offset | Field |
| --- | --- |
| 0..3 | ASCII `RDGM` |
| 4 | Version `1` |
| 5 | Command: `1` state, `2` release, `3` quit |
| 6 | Complete button snapshot, bits 0..4 = HID buttons 1..5 |
| 7 | Reserved, must be zero |
| 8..9 | Signed 16-bit relative X |
| 10..11 | Signed 16-bit relative Y |
| 12..13 | Signed 16-bit wheel |
| 14..15 | Signed 16-bit horizontal pan; **must be zero** |

Release and quit require zero buttons and axes. Invalid frames, including any
horizontal pan, are rejected before submitting any report from that frame and
terminate the session. Pan/horizontal wheel is unsupported. A state frame emits
at least one report, splitting each axis and wheel into chunks in `-127..127`
while preserving totals and the button snapshot in every chunk. Wheel units are
device report units; the caller is responsible for converting its source units.

Responses are also 16 bytes:

| Offset | Field |
| --- | --- |
| 0..3 | ASCII `RDGA` |
| 4 | Version `1` |
| 5 | Request command; `0` for startup or an incomplete-frame/read error |
| 6 | Status: `0` success, `1` error |
| 7 | Reserved zero |
| 8..11 | Win32 error code, unsigned 32-bit |
| 12..15 | Number of successfully submitted reports, unsigned 32-bit |

The initial command-0 response reports device-open success or failure. Request
acknowledgements follow synchronous HID writes, accepting successful completion
counts of either `5` (the driver's inner report count) or `65` (HID normalization).
Other counts fail. An acknowledgement confirms write completion, not application
consumption. Counts include any successful cleanup release for that response.

Each HID output is the padded 65-byte envelope
`[40, 05, 04, buttons, dx, dy, wheel, 00, ...]`. There is no relative-motion retry:
the driver fails if no input read is pending, and replay could duplicate input.
Failure after some chunks can leave partial movement; the response reports
completed reports. The process terminates after a device-write error.

The helper tracks its last successfully written button snapshot and attempts a
zero-button release on quit, EOF, protocol or transport failure only when its
own snapshot has held buttons. An unexpected successful write count is treated
as possibly delivered for button cleanup. A release can fail; abrupt termination
cannot run cleanup. The driver uses global button snapshots: concurrent input
from GameViewer or another writer can interfere with state, and releasing this
helper's snapshot may affect those writers. Do not use concurrent writers during
validation. There is no device timeout, reconnect, or recovery worker; a blocked
synchronous HID operation can delay shutdown. Runtime input delivery requires
separate explicit validation; pure tests and `--check` do not validate it.
