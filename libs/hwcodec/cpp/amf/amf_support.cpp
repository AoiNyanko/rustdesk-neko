#include <public/common/AMFFactory.h>
#include <public/common/Thread.h>

#define LOG_MODULE "AMF_SUPPORT"
#include "log.h"
#include "seh_guard.h"

namespace {

static bool amf_driver_support_impl(void *raw) {
  int *ret = static_cast<int *>(raw);
  // Keep the DLL loaded until any driver exception has been handled.
  struct ProbeFactory : AMFFactoryHelper {
    ~ProbeFactory() {
      // Failed Init has loaded the DLL without incrementing m_iRefCount.
      if (m_hDLLHandle && m_iRefCount == 0) {
        amf_free_library(m_hDLLHandle);
        m_hDLLHandle = nullptr;
      }
    }
  } factory;
  try {
    AMF_RESULT res = factory.Init();
    if (res == AMF_OK) {
      factory.Terminate();
      *ret = 0;
      return true;
    }
  } catch (const std::exception &e) {
    LOG_TRACE(std::string("AMF driver unavailable: ") + e.what());
  } catch (...) {
    LOG_ERROR("amf_driver_support: unknown exception");
  }
  *ret = -1;
  return false;
}

} // namespace

extern "C" {

int amf_driver_support() noexcept {
  int ret = -1;
  unsigned long seh_code = 0;
  if (!hwcodec_seh::invoke(amf_driver_support_impl, &ret, &seh_code) && seh_code != 0) {
    LOG_ERROR(std::string("amf_driver_support: SEH exception code=") +
              std::to_string(seh_code));
    return -1;
  }
  return ret;
}
} // extern "C"
