#ifndef HWCODEC_COMMON_SEH_GUARD_H
#define HWCODEC_COMMON_SEH_GUARD_H

#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>

namespace hwcodec_seh {

inline int filter(unsigned long code, unsigned long *out_code) {
  if (out_code) {
    *out_code = code;
  }
  return EXCEPTION_EXECUTE_HANDLER;
}

// POD-only wrapper so MSVC /EHs does not hit C2712 (cannot use __try in
// functions with C++ objects requiring unwinding). Catches Windows SEH faults
// such as 0xc0000005 inside vendor GPU drivers (e.g. amdxx64.dll on Hyper-V
// GPU-PV) so one failing adapter/codec probe never aborts the whole process.
inline bool invoke(bool (*fn)(void *), void *ctx, unsigned long *out_code) {
  __try {
    return fn(ctx);
  } __except (filter(GetExceptionCode(), out_code)) {
    return false;
  }
}

} // namespace hwcodec_seh

#else

namespace hwcodec_seh {

inline bool invoke(bool (*fn)(void *), void *ctx, unsigned long *out_code) {
  if (out_code) {
    *out_code = 0;
  }
  return fn(ctx);
}

} // namespace hwcodec_seh

#endif

#endif // HWCODEC_COMMON_SEH_GUARD_H
