use std::{io, mem, ptr, slice};
pub mod gdi;
pub use gdi::CapturerGDI;
pub mod hdr;
pub mod mag;

use winapi::{
    shared::{
        dxgi::*,
        dxgi1_2::*,
        dxgi1_6::*,
        dxgiformat::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT},
        dxgitype::*,
        minwindef::{DWORD, FALSE, TRUE, UINT},
        ntdef::LONG,
        windef::{HMONITOR, RECT},
        winerror::*,
    },
    um::{
        d3d11::*, d3dcommon::D3D_DRIVER_TYPE_UNKNOWN, unknwnbase::IUnknown, wingdi::*,
        winnt::HRESULT, winuser::*,
    },
};

use crate::RotationMode::*;

use crate::{AdapterDevice, Frame, PixelBuffer};
use std::ffi::c_void;

pub struct ComPtr<T>(*mut T);
impl<T> ComPtr<T> {
    fn is_null(&self) -> bool {
        self.0.is_null()
    }
}
impl<T> Drop for ComPtr<T> {
    fn drop(&mut self) {
        unsafe {
            if !self.is_null() {
                (*(self.0 as *mut IUnknown)).Release();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum FrameState {
    Idle,
    Acquired,
    Mapped,
}

pub struct Capturer {
    device: ComPtr<ID3D11Device>,
    display: Display,
    context: ComPtr<ID3D11DeviceContext>,
    duplication: ComPtr<IDXGIOutputDuplication>,
    fastlane: bool,
    mapped_via_fastlane: bool,
    texture: ComPtr<ID3D11Texture2D>,
    staging_texture: ComPtr<ID3D11Texture2D>,
    staging_desc: (UINT, UINT, DXGI_FORMAT),
    width: usize,
    height: usize,
    rotated: Vec<u8>,
    gdi_capturer: Option<CapturerGDI>,
    gdi_buffer: Vec<u8>,
    saved_raw_data: Vec<u8>, // for faster compare and copy
    output_texture: bool,
    adapter_desc1: DXGI_ADAPTER_DESC1,
    rotate: Rotate,
    frame_state: FrameState,
    hdr: Option<hdr::HdrToSdr>,
    dup_mode: &'static str,
    output_color_space: Option<DXGI_COLOR_SPACE_TYPE>,
    last_acquire_hr: HRESULT,
    last_present_time: i64,
    last_accumulated_frames: UINT,
    acquire_would_block_count: u32,
    last_tail_step: &'static str,
    last_tail_hr: HRESULT,
}

impl Capturer {
    pub fn new(display: Display) -> io::Result<Capturer> {
        let mut device = ptr::null_mut();
        let mut context = ptr::null_mut();
        let mut duplication = ptr::null_mut();
        #[allow(invalid_value)]
        let mut desc = unsafe { mem::MaybeUninit::uninit().assume_init() };
        #[allow(invalid_value)]
        let mut adapter_desc1 = unsafe { mem::MaybeUninit::uninit().assume_init() };
        let mut gdi_capturer = None;
        let mut dup_mode: &'static str = "none";
        let mut output_color_space: Option<DXGI_COLOR_SPACE_TYPE> = None;

        let mut res = if display.gdi {
            wrap_hresult(1)
        } else {
            let res = wrap_hresult(unsafe {
                D3D11CreateDevice(
                    display.adapter.0 as *mut _,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    ptr::null_mut(), // No software rasterizer.
                    0,               // No device flags.
                    ptr::null_mut(), // Feature levels.
                    0,               // Feature levels' length.
                    D3D11_SDK_VERSION,
                    &mut device,
                    ptr::null_mut(),
                    &mut context,
                )
            });
            if res.is_ok() {
                wrap_hresult(unsafe { (*display.adapter.0).GetDesc1(&mut adapter_desc1) })
            } else {
                res
            }
        };
        let device = ComPtr(device);
        let context = ComPtr(context);

        if let Err(err) = &res {
            hbb_common::log::warn!(
                "DXGI device init failed (gdi_flag={}): {err:?}, falling back to GDI",
                display.gdi
            );
            gdi_capturer = display.create_gdi();
            println!("Fallback to GDI");
            if gdi_capturer.is_some() {
                res = Ok(());
            }
        } else {
            res = wrap_hresult(unsafe {
                let (hres, mode, color_space) =
                    Self::duplicate_output(&display, device.0, &mut duplication);
                dup_mode = mode;
                output_color_space = color_space;
                if hres != S_OK {
                    hbb_common::log::warn!(
                        "DXGI {mode} failed: hr={:#x}, color_space={color_space:?}, falling back to GDI",
                        hres as u32
                    );
                    gdi_capturer = display.create_gdi();
                    println!("Fallback to GDI");
                    if gdi_capturer.is_some() {
                        S_OK
                    } else {
                        hres
                    }
                } else {
                    hres
                }

                // NVFBC(NVIDIA Capture SDK) which xpra used already deprecated, https://developer.nvidia.com/capture-sdk

                // also try high version DXGI for better performance, e.g.
                // https://docs.microsoft.com/zh-cn/windows/win32/direct3ddxgi/dxgi-1-2-improvements
                // dxgi-1-6 may too high, only support win10 (2018)
                // https://docs.microsoft.com/zh-cn/windows/win32/api/dxgiformat/ne-dxgiformat-dxgi_format
                // DXGI_FORMAT_420_OPAQUE
                // IDXGIOutputDuplication::GetFrameDirtyRects and IDXGIOutputDuplication::GetFrameMoveRects
                // can help us update screen incrementally

                /* // not supported on my PC, try in the future
                use winapi::shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM;

                let format : Vec<DXGI_FORMAT> = vec![DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_420_OPAQUE];
                (*display.inner).DuplicateOutput1(
                    device as *mut _,
                    0 as UINT,
                    2 as UINT,
                    format.as_ptr(),
                    &mut duplication
                )
                */

                // if above not work, I think below should not work either, try later
                // https://developer.nvidia.com/capture-sdk deprecated
                // examples using directx + nvideo sdk for GPU-accelerated video encoding/decoding
                // https://github.com/NVIDIA/video-sdk-samples
            });
        }

        res?;

        if !duplication.is_null() {
            unsafe {
                (*duplication).GetDesc(&mut desc);
            }
        }
        let rotate = Self::create_rotations(device.0, context.0, &display);

        Ok(Capturer {
            device,
            context,
            duplication: ComPtr(duplication),
            fastlane: desc.DesktopImageInSystemMemory == TRUE
                && desc.ModeDesc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT,
            mapped_via_fastlane: false,
            texture: ComPtr(ptr::null_mut()),
            staging_texture: ComPtr(ptr::null_mut()),
            staging_desc: (0, 0, 0),
            width: display.width() as usize,
            height: display.height() as usize,
            display,
            rotated: Vec::new(),
            gdi_capturer,
            gdi_buffer: Vec::new(),
            saved_raw_data: Vec::new(),
            output_texture: false,
            adapter_desc1,
            rotate,
            frame_state: FrameState::Idle,
            hdr: None,
            dup_mode,
            output_color_space,
            last_acquire_hr: S_OK,
            last_present_time: 0,
            last_accumulated_frames: 0,
            acquire_would_block_count: 0,
            last_tail_step: "none",
            last_tail_hr: S_OK,
        })
    }

    // Only HDR (G2084/P2020) and Windows 11 Advanced Color WCG (scRGB G10/P709)
    // desktops compose in R16G16B16A16_FLOAT and need DuplicateOutput1. Keeping
    // ordinary SDR outputs on classic IDXGIOutput1::DuplicateOutput avoids
    // driver-specific DuplicateOutput1 stalls on older iGPU/hybrid-GPU stacks.
    fn color_space_needs_fp16_duplication(color_space: DXGI_COLOR_SPACE_TYPE) -> bool {
        matches!(
            color_space,
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 | DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
        )
    }

    // Asks for the float desktop that HDR/WCG mode composes so it can be tone-mapped;
    // the legacy call would hand back DXGI's clipped BGRA8 conversion instead.
    // Only where IDXGIOutput6 (Windows 10 1703) exists and reports an HDR/WCG
    // color space, since ordinary SDR displays work best with classic DuplicateOutput.
    unsafe fn duplicate_output(
        display: &Display,
        device: *mut ID3D11Device,
        duplication: &mut *mut IDXGIOutputDuplication,
    ) -> (HRESULT, &'static str, Option<DXGI_COLOR_SPACE_TYPE>) {
        let mut color_space = None;
        let mut output6: *mut IDXGIOutput6 = ptr::null_mut();
        (*display.inner.0).QueryInterface(
            &IID_IDXGIOutput6,
            &mut output6 as *mut *mut _ as *mut *mut _,
        );
        if !output6.is_null() {
            let output6 = ComPtr(output6);
            let mut desc1: DXGI_OUTPUT_DESC1 = mem::zeroed();
            if (*output6.0).GetDesc1(&mut desc1) == S_OK {
                color_space = Some(desc1.ColorSpace);
            }
            if !hdr::UNAVAILABLE.load(std::sync::atomic::Ordering::Relaxed)
                && color_space
                    .map(Self::color_space_needs_fp16_duplication)
                    .unwrap_or(false)
            {
                let formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
                let hres = (*output6.0).DuplicateOutput1(
                    device as *mut _,
                    0,
                    formats.len() as UINT,
                    formats.as_ptr(),
                    duplication,
                );
                if hres == S_OK {
                    return (hres, "DuplicateOutput1", color_space);
                }
                hbb_common::log::warn!(
                    "HDR DuplicateOutput1 failed: hr={:#x}, fallback=DuplicateOutput",
                    hres as u32
                );
            }
        }
        let hres = (*display.inner.0).DuplicateOutput(device as *mut _, duplication);
        (hres, "DuplicateOutput", color_space)
    }

    unsafe fn tonemap(
        &mut self,
        source: *mut ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> io::Result<*mut ID3D11Texture2D> {
        if self.hdr.is_none() {
            match hdr::HdrToSdr::new(
                self.device.0,
                self.context.0,
                self.display.inner.0,
                &self.display.desc.DeviceName,
            ) {
                Ok(hdr) => self.hdr = Some(hdr),
                Err(err) => return self.abandon_tonemap(err),
            }
        }
        let converted = match self.hdr.as_mut() {
            Some(hdr) => hdr.convert(source, desc),
            None => Err(io::Error::new(io::ErrorKind::Other, "no tone-map")),
        };
        match converted {
            Ok(texture) => Ok(texture),
            Err(err) => self.abandon_tonemap(err),
        }
    }

    // Drops the tone-map and re-duplicates the output the legacy way, so DXGI
    // hands over clipped BGRA8 (the pre-HDR behaviour). If re-duplication fails,
    // switch to GDI before returning. The caller sees WouldBlock and asks again.
    unsafe fn abandon_tonemap<T>(&mut self, err: io::Error) -> io::Result<T> {
        if hdr::is_permanent(&err) {
            hdr::UNAVAILABLE.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        hbb_common::log::error!("HDR tone-map failed, re-duplicating without it: {err}");
        self.hdr = None;
        if let Err(release_err) = self.release_frame() {
            hbb_common::log::warn!("DXGI frame cleanup failed while disabling HDR: {release_err}");
        }
        self.duplication = ComPtr(ptr::null_mut());
        let mut duplication = ptr::null_mut();
        let result = wrap_hresult(
            (*self.display.inner.0).DuplicateOutput(self.device.0 as *mut _, &mut duplication),
        );
        if let Err(err) = result {
            if self.set_gdi() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            return Err(err);
        }
        self.duplication = ComPtr(duplication);
        self.dup_mode = "DuplicateOutput";
        let mut desc: DXGI_OUTDUPL_DESC = mem::zeroed();
        (*duplication).GetDesc(&mut desc);
        self.fastlane = desc.DesktopImageInSystemMemory == TRUE;
        Err(io::ErrorKind::WouldBlock.into())
    }

    fn create_rotations(
        device: *mut ID3D11Device,
        context: *mut ID3D11DeviceContext,
        display: &Display,
    ) -> Rotate {
        let mut video_context: *mut ID3D11VideoContext = ptr::null_mut();
        let mut video_device: *mut ID3D11VideoDevice = ptr::null_mut();
        let mut video_processor_enum: *mut ID3D11VideoProcessorEnumerator = ptr::null_mut();
        let mut video_processor: *mut ID3D11VideoProcessor = ptr::null_mut();
        let processor_rotation = match display.rotation() {
            DXGI_MODE_ROTATION_ROTATE90 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_90),
            DXGI_MODE_ROTATION_ROTATE180 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_180),
            DXGI_MODE_ROTATION_ROTATE270 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_270),
            _ => None,
        };
        if let Some(processor_rotation) = processor_rotation {
            println!("create rotations");
            if !device.is_null() && !context.is_null() {
                unsafe {
                    (*context).QueryInterface(
                        &IID_ID3D11VideoContext,
                        &mut video_context as *mut *mut _ as *mut *mut _,
                    );
                    if !video_context.is_null() {
                        (*device).QueryInterface(
                            &IID_ID3D11VideoDevice,
                            &mut video_device as *mut *mut _ as *mut *mut _,
                        );
                        if !video_device.is_null() {
                            let (input_width, input_height) = match display.rotation() {
                                DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270 => {
                                    (display.height(), display.width())
                                }
                                _ => (display.width(), display.height()),
                            };
                            let (output_width, output_height) = (display.width(), display.height());
                            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                                InputFrameRate: DXGI_RATIONAL {
                                    Numerator: 30,
                                    Denominator: 1,
                                },
                                InputWidth: input_width as _,
                                InputHeight: input_height as _,
                                OutputFrameRate: DXGI_RATIONAL {
                                    Numerator: 30,
                                    Denominator: 1,
                                },
                                OutputWidth: output_width as _,
                                OutputHeight: output_height as _,
                                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                            };
                            (*video_device).CreateVideoProcessorEnumerator(
                                &content_desc,
                                &mut video_processor_enum,
                            );
                            if !video_processor_enum.is_null() {
                                let mut caps: D3D11_VIDEO_PROCESSOR_CAPS = mem::zeroed();
                                if S_OK == (*video_processor_enum).GetVideoProcessorCaps(&mut caps)
                                {
                                    if caps.FeatureCaps
                                        & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION
                                        != 0
                                    {
                                        (*video_device).CreateVideoProcessor(
                                            video_processor_enum,
                                            0,
                                            &mut video_processor,
                                        );
                                        if !video_processor.is_null() {
                                            (*video_context).VideoProcessorSetStreamRotation(
                                                video_processor,
                                                0,
                                                TRUE,
                                                processor_rotation,
                                            );
                                            (*video_context)
                                                .VideoProcessorSetStreamAutoProcessingMode(
                                                    video_processor,
                                                    0,
                                                    FALSE,
                                                );
                                            (*video_context).VideoProcessorSetStreamFrameFormat(
                                                video_processor,
                                                0,
                                                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                                            );
                                            (*video_context).VideoProcessorSetStreamSourceRect(
                                                video_processor,
                                                0,
                                                TRUE,
                                                &RECT {
                                                    left: 0,
                                                    top: 0,
                                                    right: input_width as _,
                                                    bottom: input_height as _,
                                                },
                                            );
                                            (*video_context).VideoProcessorSetStreamDestRect(
                                                video_processor,
                                                0,
                                                TRUE,
                                                &RECT {
                                                    left: 0,
                                                    top: 0,
                                                    right: output_width as _,
                                                    bottom: output_height as _,
                                                },
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let video_context = ComPtr(video_context);
        let video_device = ComPtr(video_device);
        let video_processor_enum = ComPtr(video_processor_enum);
        let video_processor = ComPtr(video_processor);
        let rotated_texture = ComPtr(ptr::null_mut());
        Rotate {
            video_context,
            video_device,
            video_processor_enum,
            video_processor,
            texture: (rotated_texture, false),
        }
    }

    pub fn is_gdi(&self) -> bool {
        self.gdi_capturer.is_some()
    }

    pub fn set_gdi(&mut self) -> bool {
        self.gdi_capturer = self.display.create_gdi();
        self.is_gdi()
    }

    pub fn cancel_gdi(&mut self) {
        self.gdi_buffer = Vec::new();
        self.gdi_capturer.take();
    }

    #[cfg(feature = "vram")]
    pub fn set_output_texture(&mut self, texture: bool) {
        self.output_texture = texture;
    }

    /// Probe duplication access without copying or mapping desktop pixels.
    pub fn probe_frame(&mut self) -> io::Result<()> {
        const NO_WAIT: UINT = 0;
        if self.is_gdi() || self.duplication.is_null() {
            return Err(io::ErrorKind::AddrNotAvailable.into());
        }
        // Release just before acquiring again to avoid redundant DXGI copies between polls.
        self.release_frame()?;
        let mut info = mem::MaybeUninit::<DXGI_OUTDUPL_FRAME_INFO>::uninit();
        let mut frame = ptr::null_mut();
        wrap_hresult(unsafe {
            (*self.duplication.0).AcquireNextFrame(NO_WAIT, info.as_mut_ptr(), &mut frame)
        })?;
        self.frame_state = FrameState::Acquired;
        drop(ComPtr(frame));
        Ok(())
    }

    unsafe fn load_frame(&mut self, timeout: UINT) -> io::Result<(*const u8, i32)> {
        if self.duplication.0.is_null() {
            return Err(io::ErrorKind::AddrNotAvailable.into());
        }
        let mut frame = ptr::null_mut();
        let mut info: DXGI_OUTDUPL_FRAME_INFO = mem::zeroed();

        let hr = (*self.duplication.0).AcquireNextFrame(timeout, &mut info, &mut frame);
        self.last_acquire_hr = hr;
        if hr != S_OK {
            self.last_tail_step = "acquire";
            self.last_tail_hr = hr;
            if hr == DXGI_ERROR_WAIT_TIMEOUT {
                self.acquire_would_block_count = self.acquire_would_block_count.saturating_add(1);
            }
            wrap_hresult(hr)?;
        }
        self.frame_state = FrameState::Acquired;
        let frame = ComPtr(frame);
        self.last_present_time = *info.LastPresentTime.QuadPart();
        self.last_accumulated_frames = info.AccumulatedFrames;

        if self.last_accumulated_frames == 0 || self.last_present_time == 0 {
            self.last_tail_step = "zero_present";
            self.last_tail_hr = S_OK;
            self.acquire_would_block_count = self.acquire_would_block_count.saturating_add(1);
            return Err(std::io::ErrorKind::WouldBlock.into());
        }

        if self.fastlane {
            let mut rect: DXGI_MAPPED_RECT = mem::zeroed();
            let map_hr = (*self.duplication.0).MapDesktopSurface(&mut rect);
            if map_hr == S_OK && !rect.pBits.is_null() && rect.Pitch > 0 {
                self.frame_state = FrameState::Mapped;
                self.mapped_via_fastlane = true;
                self.last_tail_step = "ok_fastlane";
                self.last_tail_hr = S_OK;
                return Ok((rect.pBits, rect.Pitch));
            }
            hbb_common::log::warn!(
                "DXGI MapDesktopSurface failed (hr={:#x}, pitch={}, null_bits={}), disabling fastlane and falling back to staging readback",
                map_hr as u32,
                rect.Pitch,
                rect.pBits.is_null()
            );
            self.fastlane = false;
        }

        self.copy_to_staging(frame.0)?;
        let mut mapped: D3D11_MAPPED_SUBRESOURCE = mem::zeroed();
        let map_hr = (*self.context.0).Map(
            self.staging_texture.0 as *mut _,
            0,
            D3D11_MAP_READ,
            0,
            &mut mapped,
        );
        if map_hr != S_OK || mapped.pData.is_null() || mapped.RowPitch == 0 {
            self.last_tail_step = "map_staging";
            self.last_tail_hr = map_hr;
            return wrap_hresult(if map_hr != S_OK { map_hr } else { E_FAIL })
                .map(|_| unreachable!());
        }
        self.frame_state = FrameState::Mapped;
        self.mapped_via_fastlane = false;
        self.last_tail_step = "ok_staging";
        self.last_tail_hr = S_OK;
        Ok((mapped.pData as *const u8, mapped.RowPitch as i32))
    }

    // copy from GPU memory to CPU-readable staging texture
    unsafe fn copy_to_staging(&mut self, frame: *mut IDXGIResource) -> io::Result<()> {
        let mut texture: *mut ID3D11Texture2D = ptr::null_mut();
        let qi_hr = (*frame).QueryInterface(
            &IID_ID3D11Texture2D,
            &mut texture as *mut *mut _ as *mut *mut _,
        );
        if qi_hr != S_OK || texture.is_null() {
            self.last_tail_step = "qi_tex";
            self.last_tail_hr = qi_hr;
            return wrap_hresult(if qi_hr != S_OK { qi_hr } else { E_NOINTERFACE });
        }
        let texture = ComPtr(texture);

        let mut texture_desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
        (*texture.0).GetDesc(&mut texture_desc);

        let mut source = texture.0;
        if texture_desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            source = match self.tonemap(texture.0, &texture_desc) {
                Ok(converted) => converted,
                Err(err) => {
                    self.last_tail_step = "tonemap";
                    self.last_tail_hr = E_FAIL;
                    return Err(err);
                }
            };
            (*source).GetDesc(&mut texture_desc);
        }

        let need_desc = (texture_desc.Width, texture_desc.Height, texture_desc.Format);
        if self.staging_texture.is_null() || self.staging_desc != need_desc {
            texture_desc.Usage = D3D11_USAGE_STAGING;
            texture_desc.BindFlags = 0;
            texture_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            texture_desc.MiscFlags = 0;

            let mut readable = ptr::null_mut();
            let create_hr = (*self.device.0).CreateTexture2D(
                &mut texture_desc,
                ptr::null(),
                &mut readable,
            );
            if create_hr != S_OK || readable.is_null() {
                self.last_tail_step = "create_staging";
                self.last_tail_hr = create_hr;
                return wrap_hresult(if create_hr != S_OK {
                    create_hr
                } else {
                    E_FAIL
                });
            }
            (*readable).SetEvictionPriority(DXGI_RESOURCE_PRIORITY_MAXIMUM);
            self.staging_texture = ComPtr(readable);
            self.staging_desc = need_desc;
        }

        (*self.context.0).CopyResource(self.staging_texture.0 as *mut _, source as *mut _);
        Ok(())
    }

    pub fn frame<'a>(&'a mut self, timeout: UINT) -> io::Result<Frame<'a>> {
        if self.output_texture {
            Ok(Frame::Texture(self.get_texture(timeout)?))
        } else {
            let width = self.width;
            let height = self.height;
            Ok(Frame::PixelBuffer(PixelBuffer::with_BGRA(
                self.get_pixelbuffer(timeout)?,
                width,
                height,
            )))
        }
    }

    pub fn dxgi_diag(&self) -> Option<String> {
        Some(format!(
            "dup={}, color_space={:?}, fastlane={}, last_hr={:#x}, last_present={}, accum_frames={}, would_block={}, step={}, tail_hr={:#x}, output_tex={}",
            self.dup_mode,
            self.output_color_space,
            self.fastlane,
            self.last_acquire_hr as u32,
            self.last_present_time,
            self.last_accumulated_frames,
            self.acquire_would_block_count,
            self.last_tail_step,
            self.last_tail_hr as u32,
            self.output_texture,
        ))
    }

    fn get_pixelbuffer<'a>(&'a mut self, timeout: UINT) -> io::Result<&'a [u8]> {
        unsafe {
            // Release last frame.
            // No error checking needed because we don't care.
            // None of the errors crash anyway.
            let result = {
                if let Some(gdi_capturer) = &self.gdi_capturer {
                    match gdi_capturer.frame(&mut self.gdi_buffer) {
                        Ok(_) => {
                            crate::would_block_if_equal(
                                &mut self.saved_raw_data,
                                &self.gdi_buffer,
                            )?;
                            &self.gdi_buffer
                        }
                        Err(err) => {
                            return Err(io::Error::new(io::ErrorKind::Other, err.to_string()));
                        }
                    }
                } else {
                    self.release_frame()?;
                    let r = self.load_frame(timeout)?;
                    let rotate = match self.display.rotation() {
                        DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED => kRotate0,
                        DXGI_MODE_ROTATION_ROTATE90 => kRotate90,
                        DXGI_MODE_ROTATION_ROTATE180 => kRotate180,
                        DXGI_MODE_ROTATION_ROTATE270 => kRotate270,
                        _ => {
                            return Err(io::Error::new(
                                io::ErrorKind::Other,
                                "Unknown rotation".to_string(),
                            ));
                        }
                    };
                    if rotate == kRotate0 {
                        slice::from_raw_parts(r.0, r.1 as usize * self.height)
                    } else {
                        self.rotated.resize(self.width * self.height * 4, 0);
                        crate::common::ARGBRotate(
                            r.0,
                            r.1,
                            self.rotated.as_mut_ptr(),
                            4 * self.width as i32,
                            if rotate == kRotate180 {
                                self.width
                            } else {
                                self.height
                            } as _,
                            if rotate != kRotate180 {
                                self.width
                            } else {
                                self.height
                            } as _,
                            rotate,
                        );
                        &self.rotated[..]
                    }
                }
            };
            Ok(result)
        }
    }

    fn get_texture(&mut self, timeout: UINT) -> io::Result<(*mut c_void, usize)> {
        unsafe {
            if self.duplication.0.is_null() {
                return Err(std::io::ErrorKind::AddrNotAvailable.into());
            }
            self.release_frame()?;
            let mut frame = ptr::null_mut();
            let mut info: DXGI_OUTDUPL_FRAME_INFO = mem::zeroed();

            let hr = (*self.duplication.0).AcquireNextFrame(timeout, &mut info, &mut frame);
            self.last_acquire_hr = hr;
            if hr != S_OK {
                self.last_tail_step = "acquire";
                self.last_tail_hr = hr;
                if hr == DXGI_ERROR_WAIT_TIMEOUT {
                    self.acquire_would_block_count =
                        self.acquire_would_block_count.saturating_add(1);
                }
                wrap_hresult(hr)?;
            }
            self.frame_state = FrameState::Acquired;
            let frame = ComPtr(frame);
            self.last_present_time = *info.LastPresentTime.QuadPart();
            self.last_accumulated_frames = info.AccumulatedFrames;

            if self.last_accumulated_frames == 0 || self.last_present_time == 0 {
                self.last_tail_step = "zero_present";
                self.last_tail_hr = S_OK;
                self.acquire_would_block_count = self.acquire_would_block_count.saturating_add(1);
                return Err(std::io::ErrorKind::WouldBlock.into());
            }

            let mut texture: *mut ID3D11Texture2D = ptr::null_mut();
            let qi_hr = (*frame.0).QueryInterface(
                &IID_ID3D11Texture2D,
                &mut texture as *mut *mut _ as *mut *mut _,
            );
            if qi_hr != S_OK || texture.is_null() {
                self.last_tail_step = "qi_tex";
                self.last_tail_hr = qi_hr;
                return wrap_hresult(if qi_hr != S_OK { qi_hr } else { E_NOINTERFACE })
                    .map(|_| unreachable!());
            }
            let texture = ComPtr(texture);
            self.texture = texture;
            self.last_tail_step = "ok_tex";
            self.last_tail_hr = S_OK;

            let mut frame_desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
            (*self.texture.0).GetDesc(&mut frame_desc);
            if frame_desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                let converted = self.tonemap(self.texture.0, &frame_desc)?;
                (*converted).AddRef();
                self.texture = ComPtr(converted);
            }

            let mut final_texture = self.texture.0 as *mut c_void;
            let mut rotation = match self.display.rotation() {
                DXGI_MODE_ROTATION_ROTATE90 => 90,
                DXGI_MODE_ROTATION_ROTATE180 => 180,
                DXGI_MODE_ROTATION_ROTATE270 => 270,
                _ => 0,
            };
            if rotation != 0
                && !self.texture.is_null()
                && !self.rotate.video_context.is_null()
                && !self.rotate.video_device.is_null()
                && !self.rotate.video_processor_enum.is_null()
                && !self.rotate.video_processor.is_null()
            {
                let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
                (*self.texture.0).GetDesc(&mut desc);
                if rotation == 90 || rotation == 270 {
                    let tmp = desc.Width;
                    desc.Width = desc.Height;
                    desc.Height = tmp;
                }
                if !self.rotate.texture.1 {
                    self.rotate.texture.1 = true;
                    let mut rotated_texture: *mut ID3D11Texture2D = ptr::null_mut();
                    desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED;
                    (*self.device.0).CreateTexture2D(&desc, ptr::null(), &mut rotated_texture);
                    self.rotate.texture.0 = ComPtr(rotated_texture);
                }
                if !self.rotate.texture.0.is_null()
                    && desc.Width == self.width as u32
                    && desc.Height == self.height as u32
                {
                    let input_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                        FourCC: 0,
                        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                        Texture2D: D3D11_TEX2D_VPIV {
                            ArraySlice: 0,
                            MipSlice: 0,
                        },
                    };
                    let mut input_view = ptr::null_mut();
                    (*self.rotate.video_device.0).CreateVideoProcessorInputView(
                        self.texture.0 as *mut _,
                        self.rotate.video_processor_enum.0 as *mut _,
                        &input_view_desc,
                        &mut input_view,
                    );
                    if !input_view.is_null() {
                        let input_view = ComPtr(input_view);
                        let mut output_view_desc: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC =
                            mem::zeroed();
                        output_view_desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
                        output_view_desc.u.Texture2D_mut().MipSlice = 0;
                        let mut output_view = ptr::null_mut();
                        (*self.rotate.video_device.0).CreateVideoProcessorOutputView(
                            self.rotate.texture.0 .0 as *mut _,
                            self.rotate.video_processor_enum.0 as *mut _,
                            &output_view_desc,
                            &mut output_view,
                        );
                        if !output_view.is_null() {
                            let output_view = ComPtr(output_view);
                            let mut stream_data: D3D11_VIDEO_PROCESSOR_STREAM = mem::zeroed();
                            stream_data.Enable = TRUE;
                            stream_data.pInputSurface = input_view.0;
                            (*self.rotate.video_context.0).VideoProcessorBlt(
                                self.rotate.video_processor.0,
                                output_view.0,
                                0,
                                1,
                                &stream_data,
                            );
                            final_texture = self.rotate.texture.0 .0 as *mut c_void;
                            rotation = 0;
                        }
                    }
                }
            }
            Ok((final_texture, rotation))
        }
    }

}

pub struct ScaledTexture {
    texture: ComPtr<ID3D11Texture2D>,
    width: usize,
    height: usize,
}

impl ScaledTexture {
    pub fn as_ptr(&self) -> *mut c_void {
        self.texture.0 as *mut c_void
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }
}

/// Scales one D3D11 BGRA texture to the requested dimensions with the same
/// device's video processor. The returned texture keeps its device alive and
/// stays valid until the value is dropped.
/// A reusable BGRA D3D11 video-processor pipeline. Streaming profiles scale
/// every frame to the same size, so the processor, output texture and output
/// view stay alive for the profile instead of being rebuilt per frame.
pub struct TextureScaler {
    device: ComPtr<ID3D11Device>,
    context: ComPtr<ID3D11DeviceContext>,
    video_device: ComPtr<ID3D11VideoDevice>,
    video_context: ComPtr<ID3D11VideoContext>,
    enumerator: ComPtr<ID3D11VideoProcessorEnumerator>,
    processor: ComPtr<ID3D11VideoProcessor>,
    output: ComPtr<ID3D11Texture2D>,
    output_view: ComPtr<ID3D11VideoProcessorOutputView>,
    input_width: u32,
    input_height: u32,
    output_width: usize,
    output_height: usize,
}

impl TextureScaler {
    /// Builds the pipeline for the first source texture and the requested output size.
    pub fn new(source: *mut c_void, width: usize, height: usize) -> io::Result<Self> {
        if width < 2 || height < 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid texture scale request",
            ));
        }
        let (device, context, video_device, video_context) = scale_device(source)?;
        let desc = texture_desc(source)?;
        let (enumerator, processor, output, output_view) = create_scale_pipeline(
            &device,
            &video_device,
            &video_context,
            desc.Width,
            desc.Height,
            width,
            height,
        )?;
        Ok(Self {
            device,
            context,
            video_device,
            video_context,
            enumerator,
            processor,
            output,
            output_view,
            input_width: desc.Width,
            input_height: desc.Height,
            output_width: width,
            output_height: height,
        })
    }

    /// Scales one source texture and returns the shared output texture pointer.
    /// The pointer stays valid until the next call on this scaler or its drop.
    pub fn scale(&mut self, source: *mut c_void) -> io::Result<*mut c_void> {
        let desc = texture_desc(source)?;
        let device = texture_device(source)?;
        if device.0 != self.device.0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "texture belongs to a different D3D11 device",
            ));
        }
        if desc.Width != self.input_width || desc.Height != self.input_height {
            let (enumerator, processor, output, output_view) = create_scale_pipeline(
                &self.device,
                &self.video_device,
                &self.video_context,
                desc.Width,
                desc.Height,
                self.output_width,
                self.output_height,
            )?;
            self.enumerator = enumerator;
            self.processor = processor;
            self.output = output;
            self.output_view = output_view;
            self.input_width = desc.Width;
            self.input_height = desc.Height;
        }
        blit_scale(
            &self.video_device,
            &self.video_context,
            &self.context,
            &self.enumerator,
            &self.processor,
            &self.output_view,
            source,
        )?;
        Ok(self.as_ptr())
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.output.0 as *mut c_void
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.output_width, self.output_height)
    }
}

fn texture_desc(source: *mut c_void) -> io::Result<D3D11_TEXTURE2D_DESC> {
    if source.is_null() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "null texture"));
    }
    unsafe {
        let texture = source as *mut ID3D11Texture2D;
        let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
        (*texture).GetDesc(&mut desc);
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "texture scaling requires BGRA8 input",
            ));
        }
        Ok(desc)
    }
}

fn texture_device(source: *mut c_void) -> io::Result<ComPtr<ID3D11Device>> {
    if source.is_null() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "null texture"));
    }
    unsafe {
        let texture = source as *mut ID3D11Texture2D;
        let mut device: *mut ID3D11Device = ptr::null_mut();
        (*texture).GetDevice(&mut device);
        if device.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "texture has no D3D11 device",
            ));
        }
        Ok(ComPtr(device))
    }
}

fn scale_device(
    source: *mut c_void,
) -> io::Result<(
    ComPtr<ID3D11Device>,
    ComPtr<ID3D11DeviceContext>,
    ComPtr<ID3D11VideoDevice>,
    ComPtr<ID3D11VideoContext>,
)> {
    let device = texture_device(source)?;
    unsafe {
        let mut context: *mut ID3D11DeviceContext = ptr::null_mut();
        (*device.0).GetImmediateContext(&mut context);
        if context.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "texture has no immediate D3D11 context",
            ));
        }
        let context = ComPtr(context);
        let mut video_context: *mut ID3D11VideoContext = ptr::null_mut();
        wrap_hresult((*context.0).QueryInterface(
            &IID_ID3D11VideoContext,
            &mut video_context as *mut *mut _ as *mut *mut _,
        ))?;
        let video_context = ComPtr(video_context);
        let mut video_device: *mut ID3D11VideoDevice = ptr::null_mut();
        wrap_hresult((*device.0).QueryInterface(
            &IID_ID3D11VideoDevice,
            &mut video_device as *mut *mut _ as *mut *mut _,
        ))?;
        Ok((device, context, ComPtr(video_device), video_context))
    }
}

fn create_scale_pipeline(
    device: &ComPtr<ID3D11Device>,
    video_device: &ComPtr<ID3D11VideoDevice>,
    video_context: &ComPtr<ID3D11VideoContext>,
    input_width: u32,
    input_height: u32,
    output_width: usize,
    output_height: usize,
) -> io::Result<(
    ComPtr<ID3D11VideoProcessorEnumerator>,
    ComPtr<ID3D11VideoProcessor>,
    ComPtr<ID3D11Texture2D>,
    ComPtr<ID3D11VideoProcessorOutputView>,
)> {
    unsafe {
        let mut content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: input_width,
            InputHeight: input_height,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: output_width as u32,
            OutputHeight: output_height as u32,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
        };
        let mut enumerator: *mut ID3D11VideoProcessorEnumerator = ptr::null_mut();
        if wrap_hresult((*video_device.0).CreateVideoProcessorEnumerator(
            &content_desc,
            &mut enumerator,
        ))
        .is_err()
        {
            content_desc.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
            wrap_hresult((*video_device.0).CreateVideoProcessorEnumerator(
                &content_desc,
                &mut enumerator,
            ))?;
        }
        let enumerator = ComPtr(enumerator);
        let mut processor: *mut ID3D11VideoProcessor = ptr::null_mut();
        wrap_hresult((*video_device.0).CreateVideoProcessor(
            enumerator.0,
            0,
            &mut processor,
        ))?;
        let processor = ComPtr(processor);
        (*video_context.0).VideoProcessorSetStreamAutoProcessingMode(processor.0, 0, FALSE);
        (*video_context.0).VideoProcessorSetStreamFrameFormat(
            processor.0,
            0,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        );
        (*video_context.0).VideoProcessorSetStreamSourceRect(
            processor.0,
            0,
            TRUE,
            &RECT {
                left: 0,
                top: 0,
                right: input_width as _,
                bottom: input_height as _,
            },
        );
        (*video_context.0).VideoProcessorSetStreamDestRect(
            processor.0,
            0,
            TRUE,
            &RECT {
                left: 0,
                top: 0,
                right: output_width as _,
                bottom: output_height as _,
            },
        );
        let output_desc = D3D11_TEXTURE2D_DESC {
            Width: output_width as u32,
            Height: output_height as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_SHARED,
        };
        let mut output: *mut ID3D11Texture2D = ptr::null_mut();
        wrap_hresult((*device.0).CreateTexture2D(
            &output_desc,
            ptr::null(),
            &mut output,
        ))?;
        let output = ComPtr(output);
        let mut output_view_desc: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC = mem::zeroed();
        output_view_desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
        output_view_desc.u.Texture2D_mut().MipSlice = 0;
        let mut output_view: *mut ID3D11VideoProcessorOutputView = ptr::null_mut();
        wrap_hresult((*video_device.0).CreateVideoProcessorOutputView(
            output.0 as *mut ID3D11Resource,
            enumerator.0,
            &output_view_desc,
            &mut output_view,
        ))?;
        Ok((enumerator, processor, output, ComPtr(output_view)))
    }
}

fn blit_scale(
    video_device: &ComPtr<ID3D11VideoDevice>,
    video_context: &ComPtr<ID3D11VideoContext>,
    context: &ComPtr<ID3D11DeviceContext>,
    enumerator: &ComPtr<ID3D11VideoProcessorEnumerator>,
    processor: &ComPtr<ID3D11VideoProcessor>,
    output_view: &ComPtr<ID3D11VideoProcessorOutputView>,
    source: *mut c_void,
) -> io::Result<()> {
    unsafe {
        let texture = source as *mut ID3D11Texture2D;
        let input_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Texture2D: D3D11_TEX2D_VPIV {
                ArraySlice: 0,
                MipSlice: 0,
            },
        };
        let mut input_view: *mut ID3D11VideoProcessorInputView = ptr::null_mut();
        wrap_hresult((*video_device.0).CreateVideoProcessorInputView(
            texture as *mut ID3D11Resource,
            enumerator.0,
            &input_view_desc,
            &mut input_view,
        ))?;
        let input_view = ComPtr(input_view);
        let mut stream_data: D3D11_VIDEO_PROCESSOR_STREAM = mem::zeroed();
        stream_data.Enable = TRUE;
        stream_data.pInputSurface = input_view.0;
        wrap_hresult((*video_context.0).VideoProcessorBlt(
            processor.0,
            output_view.0,
            0,
            1,
            &stream_data,
        ))?;
        (*context.0).Flush();
    }
    Ok(())
}

/// Scales one D3D11 BGRA texture to the requested dimensions with the same
/// device's video processor. The returned texture keeps its device alive and
/// stays valid until the value is dropped.
pub fn scale_texture(
    source: *mut c_void,
    width: usize,
    height: usize,
) -> io::Result<ScaledTexture> {
    let mut scaler = TextureScaler::new(source, width, height)?;
    scaler.scale(source)?;
    Ok(ScaledTexture {
        texture: scaler.output,
        width,
        height,
    })
}

pub fn download_texture_bgra(
    source: *mut c_void,
    output: &mut Vec<u8>,
) -> io::Result<(usize, usize)> {
    if source.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "null texture",
        ));
    }
    unsafe {
        let texture = source as *mut ID3D11Texture2D;
        let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
        (*texture).GetDesc(&mut desc);
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "texture download requires BGRA8 input",
            ));
        }
        let mut device: *mut ID3D11Device = ptr::null_mut();
        (*texture).GetDevice(&mut device);
        let device = ComPtr(device);
        let mut context: *mut ID3D11DeviceContext = ptr::null_mut();
        (*device.0).GetImmediateContext(&mut context);
        if context.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "texture has no immediate D3D11 context",
            ));
        }
        let context = ComPtr(context);
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ,
            MiscFlags: 0,
        };
        let mut staging: *mut ID3D11Texture2D = ptr::null_mut();
        wrap_hresult((*device.0).CreateTexture2D(
            &staging_desc,
            ptr::null(),
            &mut staging,
        ))?;
        let staging = ComPtr(staging);
        (*context.0).CopyResource(staging.0 as *mut _, texture as *mut _);
        let mut mapped: D3D11_MAPPED_SUBRESOURCE = mem::zeroed();
        wrap_hresult((*context.0).Map(
            staging.0 as *mut _,
            0,
            D3D11_MAP_READ,
            0,
            &mut mapped,
        ))?;
        let width = desc.Width as usize;
        let height = desc.Height as usize;
        let row_bytes = width
            .checked_mul(4)
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "texture row overflow"))?;
        output.resize(row_bytes.saturating_mul(height), 0);
        let pitch = mapped.RowPitch as usize;
        for row in 0..height {
            let src = (mapped.pData as *const u8).add(row * pitch);
            let dst = output.as_mut_ptr().add(row * row_bytes);
            ptr::copy_nonoverlapping(src, dst, row_bytes);
        }
        (*context.0).Unmap(staging.0 as *mut _, 0);
        Ok((width, height))
    }
}

impl Capturer {
    fn release_frame(&mut self) -> io::Result<()> {
        if self.duplication.is_null() {
            return Ok(());
        }
        let mut first_error = None;
        // Unmap before ReleaseFrame invalidates the desktop surface; use the same
        // order for staging surfaces. Cleanup advances Mapped -> Acquired -> Idle,
        // while Idle is a no-op. Advance state even on errors to avoid retrying
        // cleanup, but still attempt ReleaseFrame if unmapping fails.
        unsafe {
            if self.frame_state == FrameState::Mapped {
                let result = if self.mapped_via_fastlane {
                    wrap_hresult((*self.duplication.0).UnMapDesktopSurface())
                } else if !self.staging_texture.is_null() && !self.context.is_null() {
                    (*self.context.0).Unmap(self.staging_texture.0 as *mut _, 0);
                    Ok(())
                } else {
                    Ok(())
                };
                self.mapped_via_fastlane = false;
                self.frame_state = FrameState::Acquired;
                if let Err(err) = result {
                    first_error = Some(err);
                }
            }
            if self.frame_state == FrameState::Acquired {
                let result = wrap_hresult((*self.duplication.0).ReleaseFrame());
                self.frame_state = FrameState::Idle;
                if first_error.is_none() {
                    if let Err(err) = result {
                        first_error = Some(err);
                    }
                }
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub fn device(&self) -> AdapterDevice {
        AdapterDevice {
            device: self.device.0 as _,
            vendor_id: self.adapter_desc1.VendorId,
            luid: ((self.adapter_desc1.AdapterLuid.HighPart as i64) << 32)
                | self.adapter_desc1.AdapterLuid.LowPart as i64,
        }
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        if let Err(err) = self.release_frame() {
            eprintln!("DXGI frame cleanup failed: {err}");
        }
    }
}

pub struct Displays {
    factory: ComPtr<IDXGIFactory1>,
    adapter: ComPtr<IDXGIAdapter1>,
    /// Index of the CURRENT adapter.
    nadapter: UINT,
    /// Index of the NEXT display to fetch.
    ndisplay: UINT,
}

impl Displays {
    pub fn new() -> io::Result<Displays> {
        let mut factory = ptr::null_mut();
        wrap_hresult(unsafe { CreateDXGIFactory1(&IID_IDXGIFactory1, &mut factory) })?;

        let factory = factory as *mut IDXGIFactory1;
        let mut adapter = ptr::null_mut();
        unsafe {
            // On error, our adapter is null, so it's fine.
            (*factory).EnumAdapters1(0, &mut adapter);
        };

        Ok(Displays {
            factory: ComPtr(factory),
            adapter: ComPtr(adapter),
            nadapter: 0,
            ndisplay: 0,
        })
    }

    pub fn get_from_gdi() -> Vec<Display> {
        let mut all = Vec::new();
        let mut i: DWORD = 0;
        loop {
            #[allow(invalid_value)]
            let mut d: DISPLAY_DEVICEW = unsafe { std::mem::MaybeUninit::uninit().assume_init() };
            d.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as _;
            let ok = unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut d as _, 0) };
            if ok == FALSE {
                break;
            }
            i += 1;
            if 0 == (d.StateFlags & DISPLAY_DEVICE_ACTIVE)
                || (d.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER) > 0
            {
                continue;
            }
            // let is_primary = (d.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE) > 0;
            let mut disp = Display {
                inner: ComPtr(std::ptr::null_mut()),
                adapter: ComPtr(std::ptr::null_mut()),
                desc: unsafe { std::mem::zeroed() },
                gdi: true,
            };
            disp.desc.DeviceName = d.DeviceName;
            #[allow(invalid_value)]
            let mut m: DEVMODEW = unsafe { std::mem::MaybeUninit::uninit().assume_init() };
            m.dmSize = std::mem::size_of::<DEVMODEW>() as _;
            m.dmDriverExtra = 0;
            let ok = unsafe {
                EnumDisplaySettingsExW(
                    disp.desc.DeviceName.as_ptr(),
                    ENUM_CURRENT_SETTINGS,
                    &mut m as _,
                    0,
                )
            };
            if ok == FALSE {
                continue;
            }
            disp.desc.DesktopCoordinates.left = unsafe { m.u1.s2().dmPosition.x };
            disp.desc.DesktopCoordinates.top = unsafe { m.u1.s2().dmPosition.y };
            disp.desc.DesktopCoordinates.right =
                disp.desc.DesktopCoordinates.left + m.dmPelsWidth as i32;
            disp.desc.DesktopCoordinates.bottom =
                disp.desc.DesktopCoordinates.top + m.dmPelsHeight as i32;
            disp.desc.AttachedToDesktop = 1;
            all.push(disp);
        }
        all
    }

    // No Adapter => Some(None)
    // Non-Empty Adapter => Some(Some(OUTPUT))
    // End of Adapter => None
    fn read_and_invalidate(&mut self) -> Option<Option<Display>> {
        // If there is no adapter, there is nothing left for us to do.

        if self.adapter.is_null() {
            return Some(None);
        }

        // Otherwise, we get the next output of the current adapter.

        let output = unsafe {
            let mut output = ptr::null_mut();
            (*self.adapter.0).EnumOutputs(self.ndisplay, &mut output);
            ComPtr(output)
        };

        // If the current adapter is done, we free it.
        // We return None so the caller gets the next adapter and tries again.

        if output.is_null() {
            self.adapter = ComPtr(ptr::null_mut());
            return None;
        }

        // Advance to the next display.

        self.ndisplay += 1;

        // We get the display's details.

        let desc = unsafe {
            #[allow(invalid_value)]
            let mut desc = mem::MaybeUninit::uninit().assume_init();
            (*output.0).GetDesc(&mut desc);
            desc
        };

        // We cast it up to the version needed for desktop duplication.

        let mut inner: *mut IDXGIOutput1 = ptr::null_mut();
        unsafe {
            (*output.0).QueryInterface(&IID_IDXGIOutput1, &mut inner as *mut *mut _ as *mut *mut _);
        }

        // If it's null, we have an error.
        // So we act like the adapter is done.

        if inner.is_null() {
            self.adapter = ComPtr(ptr::null_mut());
            return None;
        }

        unsafe {
            (*self.adapter.0).AddRef();
        }

        Some(Some(Display {
            inner: ComPtr(inner),
            adapter: ComPtr(self.adapter.0),
            desc,
            gdi: false,
        }))
    }
}

impl Iterator for Displays {
    type Item = Display;
    fn next(&mut self) -> Option<Display> {
        if let Some(res) = self.read_and_invalidate() {
            res
        } else {
            // We need to replace the adapter.

            self.ndisplay = 0;
            self.nadapter += 1;

            self.adapter = unsafe {
                let mut adapter = ptr::null_mut();
                (*self.factory.0).EnumAdapters1(self.nadapter, &mut adapter);
                ComPtr(adapter)
            };

            if let Some(res) = self.read_and_invalidate() {
                res
            } else {
                // All subsequent adapters will also be empty.
                None
            }
        }
    }
}

pub struct Display {
    inner: ComPtr<IDXGIOutput1>,
    adapter: ComPtr<IDXGIAdapter1>,
    desc: DXGI_OUTPUT_DESC,
    gdi: bool,
}

// optimized for updated region
// https://github.com/dchapyshev/aspia/blob/master/source/base/desktop/win/dxgi_output_duplicator.cc
// rotation
// https://github.com/bryal/dxgcap-rs/blob/master/src/lib.rs

impl Display {
    pub fn width(&self) -> LONG {
        self.desc.DesktopCoordinates.right - self.desc.DesktopCoordinates.left
    }

    pub fn height(&self) -> LONG {
        self.desc.DesktopCoordinates.bottom - self.desc.DesktopCoordinates.top
    }

    pub fn attached_to_desktop(&self) -> bool {
        self.desc.AttachedToDesktop != 0
    }

    pub fn rotation(&self) -> DXGI_MODE_ROTATION {
        self.desc.Rotation
    }

    fn create_gdi(&self) -> Option<CapturerGDI> {
        if let Ok(res) = CapturerGDI::new(self.name(), self.width(), self.height()) {
            Some(res)
        } else {
            None
        }
    }

    pub fn hmonitor(&self) -> HMONITOR {
        self.desc.Monitor
    }

    pub fn name(&self) -> &[u16] {
        let s = &self.desc.DeviceName;
        let i = s.iter().position(|&x| x == 0).unwrap_or(s.len());
        &s[..i]
    }

    pub fn is_online(&self) -> bool {
        self.desc.AttachedToDesktop != 0
    }

    pub fn origin(&self) -> (LONG, LONG) {
        (
            self.desc.DesktopCoordinates.left,
            self.desc.DesktopCoordinates.top,
        )
    }

    #[cfg(feature = "vram")]
    pub fn adapter_luid(&self) -> Option<i64> {
        unsafe {
            if !self.adapter.is_null() {
                #[allow(invalid_value)]
                let mut adapter_desc1 = mem::MaybeUninit::uninit().assume_init();
                if wrap_hresult((*self.adapter.0).GetDesc1(&mut adapter_desc1)).is_ok() {
                    let luid = ((adapter_desc1.AdapterLuid.HighPart as i64) << 32)
                        | adapter_desc1.AdapterLuid.LowPart as i64;
                    return Some(luid);
                }
            }
            None
        }
    }
}

fn query_adapter_device_path(luid: winapi::shared::ntdef::LUID) -> Option<String> {
    #[repr(C)]
    struct DisplayConfigAdapterName {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        adapter_device_path: [u16; 128],
    }
    #[link(name = "user32")]
    extern "system" {
        fn DisplayConfigGetDeviceInfo(
            requestPacket: *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
        ) -> LONG;
    }

    let mut info = DisplayConfigAdapterName {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            _type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            size: mem::size_of::<DisplayConfigAdapterName>() as u32,
            adapterId: luid,
            id: 0,
        },
        adapter_device_path: [0u16; 128],
    };
    let status = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    if status != 0 {
        return None;
    }
    let len = info
        .adapter_device_path
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.adapter_device_path.len());
    let path = String::from_utf16_lossy(&info.adapter_device_path[..len])
        .trim()
        .to_owned();
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

fn read_hklm_enum_string(subkey: &str, value_name: &str) -> Option<String> {
    use winapi::shared::minwindef::{DWORD, HKEY, LPBYTE};
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: HKEY,
            sub_key: *const u16,
            ul_options: DWORD,
            sam_desired: DWORD,
            phk_result: *mut HKEY,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: HKEY,
            value_name: *const u16,
            reserved: *mut DWORD,
            value_type: *mut DWORD,
            data: LPBYTE,
            data_len: *mut DWORD,
        ) -> i32;
        fn RegCloseKey(hkey: HKEY) -> i32;
    }

    const HKEY_LOCAL_MACHINE: HKEY = 0x8000_0002usize as HKEY;
    const KEY_READ: DWORD = 0x20019;
    const REG_SZ: DWORD = 1;
    const REG_EXPAND_SZ: DWORD = 2;

    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut handle: HKEY = ptr::null_mut();
    let open_rc = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey_w.as_ptr(),
            0,
            KEY_READ,
            &mut handle,
        )
    };
    if open_rc != 0 || handle.is_null() {
        return None;
    }

    let mut reg_type: DWORD = 0;
    let mut buf_bytes: DWORD = 0;
    let query_len_rc = unsafe {
        RegQueryValueExW(
            handle,
            val_w.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            ptr::null_mut(),
            &mut buf_bytes,
        )
    };
    let result = if query_len_rc == 0
        && (reg_type == REG_SZ || reg_type == REG_EXPAND_SZ)
        && buf_bytes >= 2
        && buf_bytes <= 4096
    {
        let mut buf: Vec<u16> = vec![0u16; (buf_bytes as usize + 1) / 2];
        let mut out_len = buf_bytes;
        let rc = unsafe {
            RegQueryValueExW(
                handle,
                val_w.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr() as LPBYTE,
                &mut out_len,
            )
        };
        if rc == 0 {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let raw = String::from_utf16_lossy(&buf[..end]).trim().to_owned();
            // Registry DeviceDesc / Mfg may be "@oem47.inf,%dev%;Friendly Name"
            let cleaned = raw.rsplit(';').next().unwrap_or(&raw).trim().to_owned();
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        } else {
            None
        }
    } else {
        None
    };

    unsafe {
        RegCloseKey(handle);
    }
    result
}

fn format_vram_bytes(bytes: usize) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{} MB", bytes / (1024 * 1024))
    } else {
        "0 MB".to_owned()
    }
}

fn describe_adapter_source(
    desc: &DXGI_ADAPTER_DESC1,
    luid: i64,
    output_names: &[String],
) -> (String, bool) {
    let luid_hex = format!("LUID 0x{:X}", luid as u64);
    let vram = format_vram_bytes(desc.DedicatedVideoMemory);
    let out_tag = if output_names.is_empty() {
        None
    } else {
        Some(output_names.join(", "))
    };

    if let Some(path) = query_adapter_device_path(desc.AdapterLuid) {
        let trimmed = path
            .trim_start_matches("\\\\?\\")
            .trim_start_matches("\\\\.\\");
        let segs: Vec<&str> = trimmed.split('#').collect();
        if segs.len() >= 3 {
            let bus = segs[0].to_ascii_uppercase();
            let reg_subkey = format!(
                "SYSTEM\\CurrentControlSet\\Enum\\{}\\{}\\{}",
                segs[0], segs[1], segs[2]
            );
            let dev_name = read_hklm_enum_string(&reg_subkey, "FriendlyName")
                .or_else(|| read_hklm_enum_string(&reg_subkey, "DeviceDesc"));
            let mfg = read_hklm_enum_string(&reg_subkey, "Mfg");

            let is_virtual = bus != "PCI";
            let mut parts = Vec::new();
            if !is_virtual {
                parts.push("PCI".to_owned());
                if let Some(m) = mfg {
                    parts.push(m);
                }
                if desc.DedicatedVideoMemory > 0 {
                    parts.push(vram);
                }
            } else {
                // Virtual display / Indirect Display Driver (ROOT\DISPLAY, SWD, UMB, etc.)
                parts.push(format!("VDD ({})", bus));
                if let Some(name) = dev_name {
                    parts.push(name);
                } else if let Some(m) = mfg {
                    parts.push(m);
                }
            }
            if let Some(outs) = out_tag {
                parts.push(outs);
            }
            parts.push(luid_hex);
            return (parts.join(" · "), is_virtual);
        }
    }

    let is_virtual = desc.DedicatedVideoMemory == 0;
    let mut fallback = vec!["DXGI".to_owned()];
    if !is_virtual {
        fallback.push(vram);
    } else {
        fallback.push("Shared / Virtual".to_owned());
    }
    if let Some(outs) = out_tag {
        fallback.push(outs);
    }
    fallback.push(luid_hex);
    (fallback.join(" · "), is_virtual)
}

/// Enumerate physical DXGI hardware adapters (skipping Microsoft Basic Render Driver)
/// with stable `GpuKey` fingerprints, live LUIDs, active output status, and creation source metadata.
pub fn enumerate_dxgi_adapters() -> Vec<crate::gpu_affinity::DxgiAdapterInfo> {
    let mut result = Vec::new();
    let mut seen_same_model: std::collections::HashMap<(bool, u32, u32, u32), u32> =
        std::collections::HashMap::new();
    unsafe {
        let mut factory_ptr: *mut IDXGIFactory1 = ptr::null_mut();
        if CreateDXGIFactory1(
            &IID_IDXGIFactory1,
            &mut factory_ptr as *mut *mut IDXGIFactory1 as *mut *mut winapi::ctypes::c_void,
        ) != S_OK
            || factory_ptr.is_null()
        {
            return result;
        }
        let factory = ComPtr(factory_ptr);
        let mut index: UINT = 0;
        loop {
            let mut adapter_ptr: *mut IDXGIAdapter1 = ptr::null_mut();
            let hr = (*factory.0).EnumAdapters1(index, &mut adapter_ptr);
            index += 1;
            if hr == DXGI_ERROR_NOT_FOUND {
                break;
            }
            if hr != S_OK || adapter_ptr.is_null() {
                continue;
            }
            let adapter = ComPtr(adapter_ptr);
            let mut desc: DXGI_ADAPTER_DESC1 = mem::zeroed();
            if (*adapter.0).GetDesc1(&mut desc) != S_OK {
                continue;
            }
            // Skip WARP / Microsoft Basic Render Driver
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0 {
                continue;
            }
            let name_len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..name_len])
                .trim()
                .to_owned();
            let luid = ((desc.AdapterLuid.HighPart as i64) << 32)
                | (desc.AdapterLuid.LowPart as u32 as i64);

            let mut has_active_output = false;
            let mut output_names: Vec<String> = Vec::new();
            let mut out_idx: UINT = 0;
            loop {
                let mut output_ptr: *mut IDXGIOutput = ptr::null_mut();
                let ohr = (*adapter.0).EnumOutputs(out_idx, &mut output_ptr);
                out_idx += 1;
                if ohr == DXGI_ERROR_NOT_FOUND {
                    break;
                }
                if ohr == S_OK && !output_ptr.is_null() {
                    let output = ComPtr(output_ptr);
                    let mut odesc: DXGI_OUTPUT_DESC = mem::zeroed();
                    if (*output.0).GetDesc(&mut odesc) == S_OK && odesc.AttachedToDesktop != 0 {
                        has_active_output = true;
                        let olen = odesc
                            .DeviceName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(odesc.DeviceName.len());
                        let oname = String::from_utf16_lossy(&odesc.DeviceName[..olen])
                            .trim_start_matches("\\\\.\\")
                            .trim()
                            .to_owned();
                        if !oname.is_empty() {
                            output_names.push(oname);
                        }
                    }
                }
            }

            let (source, is_virtual) = describe_adapter_source(&desc, luid, &output_names);
            // Count physical PCI adapters independently from virtual display drivers (VDD)
            // so plugging/unplugging virtual screens never shifts physical GPU instance indices.
            let model_tuple = (is_virtual, desc.VendorId, desc.DeviceId, desc.SubSysId);
            let instance_index = {
                let entry = seen_same_model.entry(model_tuple).or_insert(0);
                let cur = *entry;
                *entry += 1;
                cur
            };

            result.push(crate::gpu_affinity::DxgiAdapterInfo {
                key: crate::gpu_affinity::GpuKey {
                    vendor_id: desc.VendorId,
                    device_id: desc.DeviceId,
                    subsys_id: desc.SubSysId,
                    instance_index,
                    name,
                },
                luid,
                has_active_output,
                source,
                is_virtual,
            });
        }
    }
    result
}

fn wrap_hresult(x: HRESULT) -> io::Result<()> {
    use std::io::ErrorKind::*;
    Err((match x {
        S_OK => return Ok(()),
        DXGI_ERROR_ACCESS_LOST => ConnectionReset,
        DXGI_ERROR_WAIT_TIMEOUT => TimedOut,
        DXGI_ERROR_INVALID_CALL => InvalidData,
        E_ACCESSDENIED => PermissionDenied,
        DXGI_ERROR_UNSUPPORTED => ConnectionRefused,
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => Interrupted,
        DXGI_ERROR_SESSION_DISCONNECTED => ConnectionAborted,
        E_INVALIDARG => InvalidInput,
        _ => {
            // 0x8000ffff https://www.auslogics.com/en/articles/windows-10-update-error-0x8000ffff-fixed/
            return Err(io::Error::new(Other, format!("Error code: {:#X}", x)));
        }
    })
    .into())
}

struct Rotate {
    video_context: ComPtr<ID3D11VideoContext>,
    video_device: ComPtr<ID3D11VideoDevice>,
    video_processor_enum: ComPtr<ID3D11VideoProcessorEnumerator>,
    video_processor: ComPtr<ID3D11VideoProcessor>,
    texture: (ComPtr<ID3D11Texture2D>, bool),
}

#[cfg(test)]
mod texture_scale_tests {
    use super::*;
    use winapi::um::d3dcommon::D3D_DRIVER_TYPE_HARDWARE;

    #[test]
    fn scales_bgra_texture_and_downloads_target() {
        unsafe {
            let mut raw_device: *mut ID3D11Device = ptr::null_mut();
            let mut raw_context: *mut ID3D11DeviceContext = ptr::null_mut();
            let result = D3D11CreateDevice(
                ptr::null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                ptr::null_mut(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &mut raw_device,
                ptr::null_mut(),
                &mut raw_context,
            );
            assert_eq!(result, 0, "D3D11 hardware device creation failed");
            let device = ComPtr(raw_device);
            let context = ComPtr(raw_context);
            let texels = [32u8, 64, 128, 255].repeat(16 * 16);
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 16,
                Height: 16,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_SHARED,
            };
            let data = D3D11_SUBRESOURCE_DATA {
                pSysMem: texels.as_ptr() as _,
                SysMemPitch: 16 * 4,
                SysMemSlicePitch: 0,
            };
            let mut raw_source: *mut ID3D11Texture2D = ptr::null_mut();
            assert_eq!(
                (*device.0).CreateTexture2D(&desc, &data, &mut raw_source),
                0
            );
            let source = ComPtr(raw_source);
            let scaled = scale_texture(source.0 as *mut c_void, 8, 8)
                .expect("D3D11 video processor scale");
            assert_eq!(scaled.dimensions(), (8, 8));
            let mut output = Vec::new();
            let dimensions = download_texture_bgra(scaled.as_ptr(), &mut output)
                .expect("download scaled texture");
            assert_eq!(dimensions, (8, 8));
            assert_eq!(output.len(), 8 * 8 * 4);
            for pixel in output.chunks_exact(4) {
                assert!((pixel[0] as i16 - 32).abs() <= 4);
                assert!((pixel[1] as i16 - 64).abs() <= 4);
                assert!((pixel[2] as i16 - 128).abs() <= 4);
                assert_eq!(pixel[3], 255);
            }
            let mut scaler = TextureScaler::new(source.0 as *mut c_void, 8, 8)
                .expect("create reusable D3D11 scaler");
            for _ in 0..2 {
                let pointer = scaler.scale(source.0 as *mut c_void).expect("reused scale");
                assert_eq!(pointer, scaler.as_ptr());
                let mut reused = Vec::new();
                let dimensions =
                    download_texture_bgra(pointer, &mut reused).expect("download reused texture");
                assert_eq!(dimensions, (8, 8));
                assert_eq!(reused.len(), 8 * 8 * 4);
            }
            assert_eq!(scaler.dimensions(), (8, 8));
            drop(context);
            drop(device);
        }
    }

    #[test]
    fn color_space_fp16_gate_matches_hdr_and_wcg_only() {
        assert!(!Capturer::color_space_needs_fp16_duplication(
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        ));
        assert!(Capturer::color_space_needs_fp16_duplication(
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        ));
        assert!(Capturer::color_space_needs_fp16_duplication(
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
        ));
    }

    #[test]
    fn staging_readback_maps_and_unmaps_via_device_context() {
        unsafe {
            let mut raw_device: *mut ID3D11Device = ptr::null_mut();
            let mut raw_context: *mut ID3D11DeviceContext = ptr::null_mut();
            assert_eq!(
                D3D11CreateDevice(
                    ptr::null_mut(),
                    D3D_DRIVER_TYPE_HARDWARE,
                    ptr::null_mut(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    ptr::null(),
                    0,
                    D3D11_SDK_VERSION,
                    &mut raw_device,
                    ptr::null_mut(),
                    &mut raw_context,
                ),
                S_OK
            );
            let device = ComPtr(raw_device);
            let context = ComPtr(raw_context);
            let texels = [11u8, 22, 33, 255].repeat(8 * 8);
            let mut desc = D3D11_TEXTURE2D_DESC {
                Width: 8,
                Height: 8,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: texels.as_ptr() as _,
                SysMemPitch: 8 * 4,
                SysMemSlicePitch: 0,
            };
            let mut raw_src: *mut ID3D11Texture2D = ptr::null_mut();
            assert_eq!((*device.0).CreateTexture2D(&desc, &init, &mut raw_src), S_OK);
            let src = ComPtr(raw_src);

            desc.Usage = D3D11_USAGE_STAGING;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            let mut raw_staging: *mut ID3D11Texture2D = ptr::null_mut();
            assert_eq!(
                (*device.0).CreateTexture2D(&desc, ptr::null(), &mut raw_staging),
                S_OK
            );
            let staging = ComPtr(raw_staging);
            (*context.0).CopyResource(staging.0 as *mut _, src.0 as *mut _);

            let mut mapped: D3D11_MAPPED_SUBRESOURCE = mem::zeroed();
            assert_eq!(
                (*context.0).Map(staging.0 as *mut _, 0, D3D11_MAP_READ, 0, &mut mapped),
                S_OK
            );
            assert!(!mapped.pData.is_null());
            assert!(mapped.RowPitch >= 8 * 4);
            let first_row = slice::from_raw_parts(mapped.pData as *const u8, 8 * 4);
            assert_eq!(&first_row[0..4], &[11, 22, 33, 255]);
            (*context.0).Unmap(staging.0 as *mut _, 0);
            drop(staging);
            drop(src);
            drop(context);
            drop(device);
        }
    }
}
