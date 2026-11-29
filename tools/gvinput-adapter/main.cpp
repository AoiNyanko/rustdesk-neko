#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <setupapi.h>
#include <hidsdi.h>

#include "protocol.h"

#include <cstdio>
#include <cwchar>
#include <string>

namespace {
class Handle {
public:
    explicit Handle(HANDLE handle = INVALID_HANDLE_VALUE) : value(handle) {}
    ~Handle() { if (valid()) { CloseHandle(value); } }
    Handle(const Handle&) = delete;
    Handle& operator=(const Handle&) = delete;
    bool valid() const { return value != INVALID_HANDLE_VALUE && value != nullptr; }
    HANDLE get() const { return value; }
private:
    HANDLE value;
};

struct Inventory {
    std::vector<std::wstring> paths;
    DWORD error = ERROR_SUCCESS;
};

Inventory enumerate() {
    Inventory result;
    GUID hidGuid{};
    HidD_GetHidGuid(&hidGuid);
    const HDEVINFO devices = SetupDiGetClassDevsW(&hidGuid, nullptr, nullptr,
                                                 DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
    if (devices == INVALID_HANDLE_VALUE) {
        result.error = GetLastError();
        return result;
    }
    for (DWORD index = 0;; ++index) {
        SP_DEVICE_INTERFACE_DATA interfaceData{};
        interfaceData.cbSize = sizeof(interfaceData);
        if (!SetupDiEnumDeviceInterfaces(devices, nullptr, &hidGuid, index, &interfaceData)) {
            const DWORD error = GetLastError();
            if (error != ERROR_NO_MORE_ITEMS) { result.error = error; }
            break;
        }
        DWORD required = 0;
        SetupDiGetDeviceInterfaceDetailW(devices, &interfaceData, nullptr, 0, &required, nullptr);
        if (GetLastError() != ERROR_INSUFFICIENT_BUFFER || required == 0) {
            result.error = ERROR_INVALID_DATA;
            break;
        }
        std::vector<BYTE> storage(required);
        auto* detail = reinterpret_cast<SP_DEVICE_INTERFACE_DETAIL_DATA_W*>(storage.data());
        detail->cbSize = sizeof(SP_DEVICE_INTERFACE_DETAIL_DATA_W);
        if (!SetupDiGetDeviceInterfaceDetailW(devices, &interfaceData, detail, required, nullptr, nullptr)) {
            result.error = GetLastError();
            break;
        }
        Handle query(CreateFileW(detail->DevicePath, 0, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                 nullptr, OPEN_EXISTING, 0, nullptr));
        if (!query.valid()) { continue; }
        HIDD_ATTRIBUTES attributes{};
        attributes.Size = sizeof(attributes);
        if (!HidD_GetAttributes(query.get(), &attributes) || attributes.VendorID != 0x00ff ||
            attributes.ProductID != 0xbacc || attributes.VersionNumber != 1) {
            continue;
        }
        PHIDP_PREPARSED_DATA preparsed = nullptr;
        if (!HidD_GetPreparsedData(query.get(), &preparsed)) {
            result.error = ERROR_INVALID_DATA;
            break;
        }
        HIDP_CAPS caps{};
        const NTSTATUS status = HidP_GetCaps(preparsed, &caps);
        HidD_FreePreparsedData(preparsed);
        if (status != HIDP_STATUS_SUCCESS) {
            result.error = ERROR_INVALID_DATA;
            break;
        }
        if (caps.UsagePage == 0xffee && caps.Usage == 0x00cc && caps.OutputReportByteLength == 65) {
            result.paths.emplace_back(detail->DevicePath);
        }
    }
    SetupDiDestroyDeviceInfoList(devices);
    return result;
}

HANDLE open_device(const std::wstring& path) {
    return CreateFileW(path.c_str(), GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
                       nullptr, OPEN_EXISTING, 0, nullptr);
}

int check() {
    const auto inventory = enumerate();
    std::size_t opened = 0;
    DWORD error = inventory.error;
    for (const auto& path : inventory.paths) {
        Handle device(open_device(path));
        if (device.valid()) { ++opened; }
        else if (error == ERROR_SUCCESS) { error = GetLastError(); }
    }
    if (error == ERROR_SUCCESS && inventory.paths.empty()) { error = ERROR_NOT_FOUND; }
    if (error == ERROR_SUCCESS && inventory.paths.size() != 1) { error = ERROR_DUP_NAME; }
    std::printf("matches=%zu writable=%zu status=%lu\n", inventory.paths.size(), opened, error);
    return error == ERROR_SUCCESS ? 0 : 1;
}

bool write_response(HANDLE output, std::uint8_t command, DWORD error, DWORD submitted) {
    const auto frame = gvinput::response(command, error, submitted);
    DWORD offset = 0;
    while (offset < static_cast<DWORD>(frame.size())) {
        DWORD written = 0;
        if (!WriteFile(output, frame.data() + offset, static_cast<DWORD>(frame.size()) - offset,
                       &written, nullptr) || written == 0) {
            return false;
        }
        offset += written;
    }
    return true;
}

DWORD submit(HANDLE device, const gvinput::Report& report, std::uint8_t& ownButtons) {
    DWORD written = 0;
    if (!WriteFile(device, report.data(), static_cast<DWORD>(report.size()), &written, nullptr)) {
        return GetLastError();
    }
    // Even an unexpected completion count may have delivered the button snapshot.
    ownButtons = report[3];
    return written == 5 || written == 65 ? ERROR_SUCCESS : ERROR_WRITE_FAULT;
}

DWORD release(HANDLE device, std::uint8_t& ownButtons, DWORD& submitted) {
    if (ownButtons == 0) { return ERROR_SUCCESS; }
    gvinput::Report report{};
    report[0] = 0x40;
    report[1] = 5;
    report[2] = 4;
    const DWORD error = submit(device, report, ownButtons);
    if (error == ERROR_SUCCESS) { ++submitted; }
    return error;
}

DWORD read_frame(HANDLE input, gvinput::Frame& frame, bool& eof) {
    DWORD offset = 0;
    eof = false;
    while (offset < static_cast<DWORD>(frame.size())) {
        DWORD received = 0;
        if (!ReadFile(input, frame.data() + offset, static_cast<DWORD>(frame.size()) - offset,
                      &received, nullptr)) {
            const DWORD error = GetLastError();
            if (error == ERROR_BROKEN_PIPE && offset == 0) { eof = true; return ERROR_SUCCESS; }
            return error;
        }
        if (received == 0) {
            eof = offset == 0;
            return eof ? ERROR_SUCCESS : ERROR_INVALID_DATA;
        }
        offset += received;
    }
    return ERROR_SUCCESS;
}

int serve() {
    const HANDLE input = GetStdHandle(STD_INPUT_HANDLE);
    const HANDLE output = GetStdHandle(STD_OUTPUT_HANDLE);
    if (GetFileType(input) != FILE_TYPE_PIPE || GetFileType(output) != FILE_TYPE_PIPE) {
        std::fputs("serve requires inherited stdin and stdout pipes\n", stderr);
        return 1;
    }
    const auto inventory = enumerate();
    DWORD error = inventory.error;
    if (error == ERROR_SUCCESS && inventory.paths.empty()) { error = ERROR_NOT_FOUND; }
    if (error == ERROR_SUCCESS && inventory.paths.size() != 1) { error = ERROR_DUP_NAME; }
    if (error != ERROR_SUCCESS) {
        write_response(output, 0, error, 0);
        return 1;
    }
    Handle device(open_device(inventory.paths.front()));
    if (!device.valid()) {
        error = GetLastError();
        write_response(output, 0, error, 0);
        return 1;
    }
    if (!write_response(output, 0, ERROR_SUCCESS, 0)) { return 1; }
    std::uint8_t ownButtons = 0;
    for (;;) {
        gvinput::Frame frame{};
        bool eof = false;
        error = read_frame(input, frame, eof);
        if (eof || error != ERROR_SUCCESS) {
            DWORD submitted = 0;
            const DWORD cleanup = release(device.get(), ownButtons, submitted);
            if (!eof) { write_response(output, 0, error, submitted); }
            if (cleanup != ERROR_SUCCESS) {
                std::fprintf(stderr, "button release failed: %lu\n", cleanup);
            }
            return error == ERROR_SUCCESS && cleanup == ERROR_SUCCESS ? 0 : 1;
        }
        gvinput::Request request;
        std::vector<gvinput::Report> reports;
        if (!gvinput::prepare(frame, request, reports)) {
            DWORD submitted = 0;
            const DWORD cleanup = release(device.get(), ownButtons, submitted);
            write_response(output, frame[5], ERROR_INVALID_DATA, submitted);
            if (cleanup != ERROR_SUCCESS) {
                std::fprintf(stderr, "button release failed: %lu\n", cleanup);
            }
            return 1;
        }
        DWORD submitted = 0;
        if (request.command == gvinput::Command::state) {
            for (const auto& report : reports) {
                error = submit(device.get(), report, ownButtons);
                if (error != ERROR_SUCCESS) { break; }
                ++submitted;
            }
        } else {
            error = release(device.get(), ownButtons, submitted);
        }
        // Do not replay any relative report after a failed write.
        if (error != ERROR_SUCCESS) {
            const DWORD cleanup = request.command == gvinput::Command::state
                ? release(device.get(), ownButtons, submitted) : error;
            write_response(output, frame[5], error, submitted);
            if (cleanup != ERROR_SUCCESS) {
                std::fprintf(stderr, "button release failed: %lu\n", cleanup);
            }
            return 1;
        }
        if (!write_response(output, frame[5], ERROR_SUCCESS, submitted)) {
            DWORD cleanupSubmitted = 0;
            const DWORD cleanup = release(device.get(), ownButtons, cleanupSubmitted);
            if (cleanup != ERROR_SUCCESS) {
                std::fprintf(stderr, "button release failed: %lu\n", cleanup);
            }
            return 1;
        }
        if (request.command == gvinput::Command::quit) { return 0; }
    }
}
} // namespace

int wmain(int argc, wchar_t** argv) {
    if (argc == 2 && std::wcscmp(argv[1], L"--check") == 0) { return check(); }
    if (argc == 3 && std::wcscmp(argv[1], L"--serve") == 0 &&
        std::wcscmp(argv[2], L"--accept-risk") == 0) {
        return serve();
    }
    std::fputs("Usage: gvinput-adapter --check | --serve --accept-risk\n", stderr);
    return 2;
}
