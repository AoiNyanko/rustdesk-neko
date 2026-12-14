#include "raw_mouse_input_plugin.h"

#include <flutter/method_channel.h>
#include <flutter/plugin_registrar_windows.h>
#include <flutter/standard_method_codec.h>
#include <windows.h>

#include <cstddef>
#include <cstdint>
#include <memory>
#include <mutex>
#include <optional>
#include <vector>

namespace {

constexpr USHORT kGenericDesktopUsagePage = 0x01;
constexpr USHORT kMouseUsage = 0x02;
constexpr wchar_t kWindowClassName[] = L"RustDeskRawMouseInputWindow";

class RawMouseInputPlugin;
std::mutex ownership_mutex;
RawMouseInputPlugin* active_owner = nullptr;

bool GetRegistrations(std::vector<RAWINPUTDEVICE>* devices) {
  UINT count = 0;
  if (GetRegisteredRawInputDevices(nullptr, &count, sizeof(RAWINPUTDEVICE)) ==
          static_cast<UINT>(-1) &&
      GetLastError() != ERROR_INSUFFICIENT_BUFFER) {
    return false;
  }
  if (count == 0) {
    devices->clear();
    return true;
  }
  devices->resize(count);
  const UINT copied = GetRegisteredRawInputDevices(
      devices->data(), &count, sizeof(RAWINPUTDEVICE));
  if (copied == static_cast<UINT>(-1) || copied > devices->size()) {
    return false;
  }
  devices->resize(copied);
  return true;
}

bool IncludesMouse(const RAWINPUTDEVICE& device) {
  return device.usUsagePage == kGenericDesktopUsagePage &&
         (device.usUsage == kMouseUsage ||
          (device.usUsage == 0 && (device.dwFlags & RIDEV_PAGEONLY) != 0));
}

class RawMouseInputPlugin : public flutter::Plugin {
 public:
  explicit RawMouseInputPlugin(flutter::PluginRegistrarWindows* registrar)
      : registrar_(registrar),
        view_window_(registrar->GetView()
                         ? registrar->GetView()->GetNativeWindow()
                         : nullptr),
        channel_(std::make_unique<flutter::MethodChannel<>>(
            registrar->messenger(), "org.rustdesk.rustdesk/raw_mouse",
            &flutter::StandardMethodCodec::GetInstance())) {
    channel_->SetMethodCallHandler(
        [this](const flutter::MethodCall<>& call,
               std::unique_ptr<flutter::MethodResult<>> result) {
          if (call.method_name() == "enableRawMouseInput") {
            result->Success(flutter::EncodableValue(Enable()));
          } else if (call.method_name() == "disableRawMouseInput") {
            result->Success(flutter::EncodableValue(Disable()));
          } else {
            result->NotImplemented();
          }
        });
    window_proc_delegate_id_ = registrar_->RegisterTopLevelWindowProcDelegate(
        [this](HWND window, UINT message, WPARAM wparam,
               LPARAM) -> std::optional<LRESULT> {
          if (window == GetAncestor(view_window_, GA_ROOT) &&
              ((message == WM_ACTIVATE && LOWORD(wparam) == WA_INACTIVE) ||
               (message == WM_ACTIVATEAPP && wparam == FALSE) ||
               message == WM_MOVE || message == WM_SIZE)) {
            LoseCapture();
          }
          return std::nullopt;
        });
  }

  ~RawMouseInputPlugin() override {
    registrar_->UnregisterTopLevelWindowProcDelegate(window_proc_delegate_id_);
    // Do NOT call channel_->SetMethodCallHandler(nullptr) here:
    // FlutterWindowsEngine::~FlutterWindowsEngine() detaches messenger->engine
    // (sets it to nullptr) before destroying registered plugins, so calling
    // FlutterDesktopMessengerSetCallback() during plugin destruction crashes
    // with 0xC0000005 inside flutter_windows.dll. The engine already clears
    // all channel callbacks during teardown.
    if (!Disable()) {
      OutputDebugStringW(L"rustdesk: could not release raw mouse input.\n");
    }
    if (input_window_) {
      DestroyWindow(input_window_);
    }
  }

 private:
  bool Enable() {
    if (!IsForeground()) {
      LoseCapture();
      return false;
    }
    if (!EnsureInputWindow()) {
      return false;
    }
    if (enabled_) {
      return true;
    }
    if (!ReleaseCursor()) {
      return false;
    }
    // Registration is process-wide and last-writer-wins. Never replace a
    // registration owned by another engine or another component.
    {
      std::lock_guard<std::mutex> lock(ownership_mutex);
      if (active_owner && active_owner != this) {
        return false;
      }
      std::vector<RAWINPUTDEVICE> devices;
      if (!GetRegistrations(&devices)) {
        return false;
      }
      for (const auto& device : devices) {
        if (IncludesMouse(device) &&
            (device.usUsage != kMouseUsage ||
             device.hwndTarget != input_window_)) {
          return false;
        }
      }
      RAWINPUTDEVICE device = {kGenericDesktopUsagePage, kMouseUsage,
                               RIDEV_INPUTSINK, input_window_};
      // Keep normal Flutter button, wheel, and pointer messages enabled.
      if (!RegisterRawInputDevices(&device, 1, sizeof(device))) {
        return false;
      }
      active_owner = this;
    }
    if (!LockCursor() || !IsForeground()) {
      Disable();
      return false;
    }
    enabled_ = true;
    return true;
  }

  bool Disable() {
    enabled_ = false;
    bool succeeded = ReleaseCursor();
    if (!input_window_) {
      return succeeded;
    }
    std::lock_guard<std::mutex> lock(ownership_mutex);
    std::vector<RAWINPUTDEVICE> devices;
    if (!GetRegistrations(&devices)) {
      succeeded = false;
    } else {
      for (const auto& device : devices) {
        // Another component may have replaced our registration since enable.
        if (device.usUsagePage == kGenericDesktopUsagePage &&
            device.usUsage == kMouseUsage &&
            device.hwndTarget == input_window_) {
          RAWINPUTDEVICE remove = {kGenericDesktopUsagePage, kMouseUsage,
                                   RIDEV_REMOVE, nullptr};
          succeeded =
              (RegisterRawInputDevices(&remove, 1, sizeof(remove)) != FALSE) &&
              succeeded;
          break;
        }
      }
    }
    if (active_owner == this) {
      active_owner = nullptr;
    }
    return succeeded;
  }

  bool IsForeground() const {
    const HWND root = GetAncestor(view_window_, GA_ROOT);
    return root && GetForegroundWindow() == root;
  }

  bool LockCursor() {
    RECT client = {};
    if (!GetClientRect(view_window_, &client) ||
        client.right - client.left < 2 || client.bottom - client.top < 2) {
      return false;
    }
    POINT center = {(client.left + client.right) / 2,
                    (client.top + client.bottom) / 2};
    RECT previous = {};
    if (!ClientToScreen(view_window_, &center) || !GetClipCursor(&previous)) {
      return false;
    }
    const RECT desktop = {
        GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN),
        GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
        GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN)};
    const RECT clip = {center.x - 1, center.y - 1, center.x + 1, center.y + 1};
    if (clip.left < desktop.left || clip.top < desktop.top ||
        clip.right > desktop.right || clip.bottom > desktop.bottom) {
      return false;
    }
    if (!EqualRect(&previous, &desktop)) {
      previous_clip_ = previous;
    } else {
      previous_clip_.reset();
    }
    if (!ClipCursor(&clip)) {
      previous_clip_.reset();
      return false;
    }
    owned_clip_ = clip;
    return SetCursorPos(center.x, center.y) != FALSE;
  }

  bool ReleaseCursor() {
    if (!owned_clip_) {
      return true;
    }
    RECT current = {};
    if (!GetClipCursor(&current)) {
      return false;
    }
    // ClipCursor is desktop-wide. Do not overwrite a later owner's clip.
    if (EqualRect(&current, &*owned_clip_) &&
        !ClipCursor(previous_clip_ ? &*previous_clip_ : nullptr)) {
      return false;
    }
    owned_clip_.reset();
    previous_clip_.reset();
    return true;
  }

  void LoseCapture() {
    if (!enabled_) {
      return;
    }
    Disable();
    channel_->InvokeMethod("onRawMouseCaptureLost", nullptr);
  }

  bool EnsureInputWindow() {
    if (input_window_) {
      return true;
    }
    static const bool registered = []() {
      WNDCLASSW window_class = {};
      window_class.lpfnWndProc = WindowProc;
      window_class.hInstance = GetModuleHandleW(nullptr);
      window_class.lpszClassName = kWindowClassName;
      return RegisterClassW(&window_class) != 0;
    }();
    if (!registered) {
      return false;
    }
    input_window_ = CreateWindowExW(
        0, kWindowClassName, L"", 0, 0, 0, 0, 0, HWND_MESSAGE, nullptr,
        GetModuleHandleW(nullptr), this);
    return input_window_ != nullptr;
  }

  void HandleInput(HRAWINPUT handle) {
    // INPUTSINK also delivers background input to the message-only window.
    // A different RustDesk window must not control this engine's session.
    if (!enabled_) {
      return;
    }
    if (!IsForeground()) {
      LoseCapture();
      return;
    }
    UINT size = 0;
    constexpr UINT kMouseInputSize =
        static_cast<UINT>(offsetof(RAWINPUT, data) + sizeof(RAWMOUSE));
    if (GetRawInputData(handle, RID_INPUT, nullptr, &size,
                        sizeof(RAWINPUTHEADER)) != 0 ||
        size < kMouseInputSize || size > sizeof(RAWINPUT)) {
      return;
    }
    RAWINPUT input = {};
    UINT capacity = size;
    const UINT copied = GetRawInputData(handle, RID_INPUT, &input, &capacity,
                                       sizeof(RAWINPUTHEADER));
    if (copied != size || capacity != size || input.header.dwSize != size ||
        input.header.dwType != RIM_TYPEMOUSE ||
        (input.data.mouse.usFlags & MOUSE_MOVE_ABSOLUTE) != 0) {
      return;
    }
    const auto& mouse = input.data.mouse;
    if (mouse.lLastX == 0 && mouse.lLastY == 0) {
      return;
    }
    flutter::EncodableMap delta = {
        {flutter::EncodableValue("dx"),
         flutter::EncodableValue(static_cast<int32_t>(mouse.lLastX))},
        {flutter::EncodableValue("dy"),
         flutter::EncodableValue(static_cast<int32_t>(mouse.lLastY))}};
    channel_->InvokeMethod("onRawMouseDelta",
                           std::make_unique<flutter::EncodableValue>(delta));
  }

  static LRESULT CALLBACK WindowProc(HWND window, UINT message, WPARAM wparam,
                                     LPARAM lparam) {
    auto* plugin = reinterpret_cast<RawMouseInputPlugin*>(
        GetWindowLongPtrW(window, GWLP_USERDATA));
    if (message == WM_NCCREATE) {
      auto* create = reinterpret_cast<CREATESTRUCTW*>(lparam);
      plugin = static_cast<RawMouseInputPlugin*>(create->lpCreateParams);
      SetWindowLongPtrW(window, GWLP_USERDATA,
                        reinterpret_cast<LONG_PTR>(plugin));
    } else if (message == WM_INPUT && plugin) {
      plugin->HandleInput(reinterpret_cast<HRAWINPUT>(lparam));
    } else if (message == WM_NCDESTROY) {
      SetWindowLongPtrW(window, GWLP_USERDATA, 0);
      if (plugin) {
        plugin->input_window_ = nullptr;
      }
    }
    // WM_INPUT must reach DefWindowProc for Windows to clean up the packet.
    return DefWindowProcW(window, message, wparam, lparam);
  }

  flutter::PluginRegistrarWindows* registrar_;
  int window_proc_delegate_id_ = -1;
  HWND view_window_ = nullptr;
  HWND input_window_ = nullptr;
  bool enabled_ = false;
  std::optional<RECT> previous_clip_;
  std::optional<RECT> owned_clip_;
  std::unique_ptr<flutter::MethodChannel<>> channel_;
};

}  // namespace

void RegisterRawMouseInputPlugin(FlutterDesktopPluginRegistrarRef registrar) {
  auto* windows_registrar =
      flutter::PluginRegistrarManager::GetInstance()
          ->GetRegistrar<flutter::PluginRegistrarWindows>(registrar);
  windows_registrar->AddPlugin(
      std::make_unique<RawMouseInputPlugin>(windows_registrar));
}
