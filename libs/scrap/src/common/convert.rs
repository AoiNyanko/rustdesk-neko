#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]
#![allow(improper_ctypes)]
#![allow(dead_code)]

include!(concat!(env!("OUT_DIR"), "/yuv_ffi.rs"));

#[cfg(not(target_os = "ios"))]
use crate::PixelBuffer;
use crate::{generate_call_macro, EncodeYuvFormat, TraitPixelBuffer, STRIDE_ALIGN};
use hbb_common::{bail, log, ResultType};

generate_call_macro!(call_yuv, false);

#[cfg(not(target_os = "ios"))]
pub fn convert_to_yuv(
    captured: &PixelBuffer,
    dst_fmt: EncodeYuvFormat,
    dst: &mut Vec<u8>,
    mid_data: &mut Vec<u8>,
) -> ResultType<()> {
    let src = captured.data();
    let src_stride = captured.stride();
    let src_pixfmt = captured.pixfmt();
    let src_width = captured.width();
    let src_height = captured.height();
    if src_width > dst_fmt.w || src_height > dst_fmt.h {
        bail!(
            "src rect > dst rect: ({src_width}, {src_height}) > ({},{})",
            dst_fmt.w,
            dst_fmt.h
        );
    }
    if src_pixfmt == crate::Pixfmt::BGRA
        || src_pixfmt == crate::Pixfmt::RGBA
        || src_pixfmt == crate::Pixfmt::RGB565LE
    {
        // stride is calculated, not real, so we need to check it
        if src_stride[0] < src_width * src_pixfmt.bytes_per_pixel() {
            bail!(
                "src_stride too small: {} < {}",
                src_stride[0],
                src_width * src_pixfmt.bytes_per_pixel()
            );
        }
        if src.len() < src_stride[0] * src_height {
            bail!(
                "wrong src len, {} < {} * {}",
                src.len(),
                src_stride[0],
                src_height
            );
        }
    }
    let align = |x: usize| (x + 63) / 64 * 64;
    let unsupported = format!(
        "unsupported pixfmt conversion: {src_pixfmt:?} -> {:?}",
        dst_fmt.pixfmt
    );

    match (src_pixfmt, dst_fmt.pixfmt) {
        (crate::Pixfmt::BGRA, crate::Pixfmt::I420)
        | (crate::Pixfmt::RGBA, crate::Pixfmt::I420)
        | (crate::Pixfmt::RGB565LE, crate::Pixfmt::I420) => {
            let dst_stride_y = dst_fmt.stride[0];
            let dst_stride_uv = dst_fmt.stride[1];
            dst.resize(dst_fmt.h * dst_stride_y * 2, 0); // waste some memory to ensure memory safety
            let dst_y = dst.as_mut_ptr();
            let dst_u = dst[dst_fmt.u..].as_mut_ptr();
            let dst_v = dst[dst_fmt.v..].as_mut_ptr();
            let f = match src_pixfmt {
                crate::Pixfmt::BGRA => ARGBToI420,
                crate::Pixfmt::RGBA => ABGRToI420,
                crate::Pixfmt::RGB565LE => RGB565ToI420,
                _ => bail!(unsupported),
            };
            call_yuv!(f(
                src.as_ptr(),
                src_stride[0] as _,
                dst_y,
                dst_stride_y as _,
                dst_u,
                dst_stride_uv as _,
                dst_v,
                dst_stride_uv as _,
                src_width as _,
                src_height as _,
            ));
        }
        (crate::Pixfmt::BGRA, crate::Pixfmt::NV12)
        | (crate::Pixfmt::RGBA, crate::Pixfmt::NV12)
        | (crate::Pixfmt::RGB565LE, crate::Pixfmt::NV12) => {
            let dst_stride_y = dst_fmt.stride[0];
            let dst_stride_uv = dst_fmt.stride[1];
            dst.resize(
                align(dst_fmt.h) * (align(dst_stride_y) + align(dst_stride_uv / 2)),
                0,
            );
            let dst_y = dst.as_mut_ptr();
            let dst_uv = dst[dst_fmt.u..].as_mut_ptr();
            let (input, input_stride) = match src_pixfmt {
                crate::Pixfmt::BGRA => (src.as_ptr(), src_stride[0]),
                crate::Pixfmt::RGBA => (src.as_ptr(), src_stride[0]),
                crate::Pixfmt::RGB565LE => {
                    let mid_stride = src_width * 4;
                    mid_data.resize(mid_stride * src_height, 0);
                    call_yuv!(RGB565ToARGB(
                        src.as_ptr(),
                        src_stride[0] as _,
                        mid_data.as_mut_ptr(),
                        mid_stride as _,
                        src_width as _,
                        src_height as _,
                    ));
                    (mid_data.as_ptr(), mid_stride)
                }
                _ => bail!(unsupported),
            };
            let f = match src_pixfmt {
                crate::Pixfmt::BGRA => ARGBToNV12,
                crate::Pixfmt::RGBA => ABGRToNV12,
                crate::Pixfmt::RGB565LE => ARGBToNV12,
                _ => bail!(unsupported),
            };
            call_yuv!(f(
                input,
                input_stride as _,
                dst_y,
                dst_stride_y as _,
                dst_uv,
                dst_stride_uv as _,
                src_width as _,
                src_height as _,
            ));
        }
        (crate::Pixfmt::BGRA, crate::Pixfmt::I444)
        | (crate::Pixfmt::RGBA, crate::Pixfmt::I444)
        | (crate::Pixfmt::RGB565LE, crate::Pixfmt::I444) => {
            let dst_stride_y = dst_fmt.stride[0];
            let dst_stride_u = dst_fmt.stride[1];
            let dst_stride_v = dst_fmt.stride[2];
            dst.resize(
                align(dst_fmt.h)
                    * (align(dst_stride_y) + align(dst_stride_u) + align(dst_stride_v)),
                0,
            );
            let dst_y = dst.as_mut_ptr();
            let dst_u = dst[dst_fmt.u..].as_mut_ptr();
            let dst_v = dst[dst_fmt.v..].as_mut_ptr();
            let (input, input_stride) = match src_pixfmt {
                crate::Pixfmt::BGRA => (src.as_ptr(), src_stride[0]),
                crate::Pixfmt::RGBA => {
                    mid_data.resize(src.len(), 0);
                    call_yuv!(ABGRToARGB(
                        src.as_ptr(),
                        src_stride[0] as _,
                        mid_data.as_mut_ptr(),
                        src_stride[0] as _,
                        src_width as _,
                        src_height as _,
                    ));
                    (mid_data.as_ptr(), src_stride[0])
                }
                crate::Pixfmt::RGB565LE => {
                    let mid_stride = src_width * 4;
                    mid_data.resize(mid_stride * src_height, 0);
                    call_yuv!(RGB565ToARGB(
                        src.as_ptr(),
                        src_stride[0] as _,
                        mid_data.as_mut_ptr(),
                        mid_stride as _,
                        src_width as _,
                        src_height as _,
                    ));
                    (mid_data.as_ptr(), mid_stride)
                }
                _ => bail!(unsupported),
            };

            call_yuv!(ARGBToI444(
                input,
                input_stride as _,
                dst_y,
                dst_stride_y as _,
                dst_u,
                dst_stride_u as _,
                dst_v,
                dst_stride_v as _,
                src_width as _,
                src_height as _,
            ));
        }
        _ => {
            bail!(unsupported);
        }
    }
    Ok(())
}

#[cfg(not(target_os = "ios"))]
pub fn convert(captured: &PixelBuffer, pixfmt: crate::Pixfmt, dst: &mut Vec<u8>) -> ResultType<()> {
    if captured.pixfmt() == pixfmt {
        dst.extend_from_slice(captured.data());
        return Ok(());
    }

    let src = captured.data();
    let src_stride = captured.stride();
    let src_pixfmt = captured.pixfmt();
    let src_width = captured.width();
    let src_height = captured.height();

    let unsupported = format!(
        "unsupported pixfmt conversion: {src_pixfmt:?} -> {:?}",
        pixfmt
    );

    match (src_pixfmt, pixfmt) {
        (crate::Pixfmt::BGRA, crate::Pixfmt::RGBA) | (crate::Pixfmt::RGBA, crate::Pixfmt::BGRA) => {
            dst.resize(src.len(), 0);
            call_yuv!(ABGRToARGB(
                src.as_ptr(),
                src_stride[0] as _,
                dst.as_mut_ptr(),
                src_stride[0] as _,
                src_width as _,
                src_height as _,
            ));
        }
        _ => {
            bail!(unsupported);
        }
    }
    Ok(())
}

#[cfg(not(target_os = "ios"))]
pub fn scale_i420(
    src: &[u8],
    src_fmt: &EncodeYuvFormat,
    dst: &mut Vec<u8>,
    dst_w: usize,
    dst_h: usize,
) -> ResultType<EncodeYuvFormat> {
    if src_fmt.w == 0 || src_fmt.h == 0 || dst_w < 2 || dst_h < 2 {
        bail!("invalid YUV scale dimensions");
    }
    let required_planes = if src_fmt.pixfmt == crate::Pixfmt::NV12 {
        2
    } else {
        3
    };
    if src_fmt.stride.len() < required_planes {
        bail!("invalid YUV source strides");
    }
    let uv_h = match src_fmt.pixfmt {
        crate::Pixfmt::I420 | crate::Pixfmt::NV12 => (src_fmt.h + 1) / 2,
        crate::Pixfmt::I444 => src_fmt.h,
        pixfmt => bail!("unsupported YUV scaler input {pixfmt:?}"),
    };
    let y_len = src_fmt.stride[0].saturating_mul(src_fmt.h);
    let u_len = src_fmt.stride[1].saturating_mul(uv_h);
    let v_len = if src_fmt.pixfmt == crate::Pixfmt::NV12 {
        src_fmt.stride[1].saturating_mul(uv_h)
    } else {
        src_fmt.stride[2].saturating_mul(uv_h)
    };
    let required = src_fmt
        .u
        .saturating_add(u_len.max(v_len))
        .max(y_len);
    if src.len() < required {
        bail!("YUV source buffer is too short: {} < {}", src.len(), required);
    }
    let dst_stride_y = (dst_w + STRIDE_ALIGN - 1) & !(STRIDE_ALIGN - 1);
    let dst_uv_w = if src_fmt.pixfmt == crate::Pixfmt::I444 {
        dst_w
    } else {
        (dst_w + 1) / 2
    };
    let dst_uv_h = if src_fmt.pixfmt == crate::Pixfmt::I444 {
        dst_h
    } else {
        (dst_h + 1) / 2
    };
    let dst_stride_uv = (dst_uv_w + STRIDE_ALIGN - 1) & !(STRIDE_ALIGN - 1);
    let dst_u = dst_stride_y * dst_h;
    let dst_v = dst_u + dst_stride_uv * dst_uv_h;
    let dst_len = if src_fmt.pixfmt == crate::Pixfmt::NV12 {
        dst_v
    } else {
        dst_v + dst_stride_uv * dst_uv_h
    };
    dst.resize(dst_len, 0);
    let src_y = src.as_ptr();
    let src_u = unsafe { src.as_ptr().add(src_fmt.u) };
    let dst_y_ptr = dst.as_mut_ptr();
    let dst_u_ptr = unsafe { dst.as_mut_ptr().add(dst_u) };
    let filter = if dst_w < src_fmt.w || dst_h < src_fmt.h {
        FilterMode::kFilterBox
    } else {
        FilterMode::kFilterBilinear
    };
    match src_fmt.pixfmt {
        crate::Pixfmt::I420 => {
            let src_v = unsafe { src.as_ptr().add(src_fmt.v) };
            let dst_v_ptr = unsafe { dst.as_mut_ptr().add(dst_v) };
            call_yuv!(I420Scale(
                src_y,
                src_fmt.stride[0] as _,
                src_u,
                src_fmt.stride[1] as _,
                src_v,
                src_fmt.stride[2] as _,
                src_fmt.w as _,
                src_fmt.h as _,
                dst_y_ptr,
                dst_stride_y as _,
                dst_u_ptr,
                dst_stride_uv as _,
                dst_v_ptr,
                dst_stride_uv as _,
                dst_w as _,
                dst_h as _,
                filter,
            ));
        }
        crate::Pixfmt::I444 => {
            let src_v = unsafe { src.as_ptr().add(src_fmt.v) };
            let dst_v_ptr = unsafe { dst.as_mut_ptr().add(dst_v) };
            call_yuv!(I444Scale(
                src_y,
                src_fmt.stride[0] as _,
                src_u,
                src_fmt.stride[1] as _,
                src_v,
                src_fmt.stride[2] as _,
                src_fmt.w as _,
                src_fmt.h as _,
                dst_y_ptr,
                dst_stride_y as _,
                dst_u_ptr,
                dst_stride_uv as _,
                dst_v_ptr,
                dst_stride_uv as _,
                dst_w as _,
                dst_h as _,
                filter,
            ));
        }
        crate::Pixfmt::NV12 => {
            call_yuv!(NV12Scale(
                src_y,
                src_fmt.stride[0] as _,
                src_u,
                src_fmt.stride[1] as _,
                src_fmt.w as _,
                src_fmt.h as _,
                dst_y_ptr,
                dst_stride_y as _,
                dst_u_ptr,
                dst_stride_uv as _,
                dst_w as _,
                dst_h as _,
                filter,
            ));
        }
        _ => unreachable!("validated YUV format"),
    }
    Ok(EncodeYuvFormat {
        pixfmt: src_fmt.pixfmt,
        w: dst_w,
        h: dst_h,
        stride: if src_fmt.pixfmt == crate::Pixfmt::NV12 {
            vec![dst_stride_y, dst_stride_uv]
        } else {
            vec![dst_stride_y, dst_stride_uv, dst_stride_uv]
        },
        u: dst_u,
        v: if src_fmt.pixfmt == crate::Pixfmt::NV12 {
            0
        } else {
            dst_v
        },
    })
}

pub fn scale_bgra(
    source: &[u8],
    src_width: usize,
    src_height: usize,
    destination: &mut Vec<u8>,
    dst_width: usize,
    dst_height: usize,
) -> ResultType<()> {
    if src_width == 0 || src_height == 0 || dst_width == 0 || dst_height == 0 {
        bail!("invalid BGRA scale dimensions");
    }
    let src_stride = src_width
        .checked_mul(4)
        .ok_or_else(|| hbb_common::anyhow::anyhow!("BGRA source stride overflow"))?;
    let required = src_stride
        .checked_mul(src_height)
        .ok_or_else(|| hbb_common::anyhow::anyhow!("BGRA source size overflow"))?;
    if source.len() < required {
        bail!("BGRA source buffer is too short: {} < {}", source.len(), required);
    }
    let dst_stride = dst_width
        .checked_mul(4)
        .ok_or_else(|| hbb_common::anyhow::anyhow!("BGRA destination stride overflow"))?;
    let dst_len = dst_stride
        .checked_mul(dst_height)
        .ok_or_else(|| hbb_common::anyhow::anyhow!("BGRA destination size overflow"))?;
    destination.resize(dst_len, 0);
    let filter = if dst_width < src_width || dst_height < src_height {
        FilterMode::kFilterBox
    } else {
        FilterMode::kFilterBilinear
    };
    call_yuv!(ARGBScale(
        source.as_ptr(),
        src_stride as _,
        src_width as _,
        src_height as _,
        destination.as_mut_ptr(),
        dst_stride as _,
        dst_width as _,
        dst_height as _,
        filter,
    ));
    Ok(())
}

#[cfg(test)]
mod scale_tests {
    use super::*;

    fn format(pixfmt: crate::Pixfmt, w: usize, h: usize) -> EncodeYuvFormat {
        match pixfmt {
            crate::Pixfmt::I444 => EncodeYuvFormat {
                pixfmt,
                w,
                h,
                stride: vec![w, w, w],
                u: w * h,
                v: w * h * 2,
            },
            crate::Pixfmt::NV12 => EncodeYuvFormat {
                pixfmt,
                w,
                h,
                stride: vec![w, w],
                u: w * h,
                v: 0,
            },
            _ => EncodeYuvFormat {
                pixfmt,
                w,
                h,
                stride: vec![w, (w + 1) / 2, (w + 1) / 2],
                u: w * h,
                v: w * h + (w + 1) / 2 * ((h + 1) / 2),
            },
        }
    }

    #[test]
    fn scales_i420_i444_and_nv12() {
        for pixfmt in [
            crate::Pixfmt::I420,
            crate::Pixfmt::I444,
            crate::Pixfmt::NV12,
        ] {
            let source_format = format(pixfmt, 16, 16);
            let source_len = source_format
                .v
                .max(source_format.u)
                + source_format.stride[source_format.stride.len() - 1] * 16;
            let source = vec![128u8; source_len];
            let mut destination = Vec::new();
            let result = scale_i420(&source, &source_format, &mut destination, 8, 8)
                .expect("scale supported YUV format");
            assert_eq!(result.pixfmt, pixfmt);
            assert_eq!((result.w, result.h), (8, 8));
            assert!(!destination.is_empty());
        }
    }

    #[test]
    fn scales_bgra_and_rejects_short_input() {
        let source = vec![32u8; 16 * 16 * 4];
        let mut destination = Vec::new();
        scale_bgra(&source, 16, 16, &mut destination, 8, 8).expect("scale BGRA");
        assert_eq!(destination.len(), 8 * 8 * 4);
        assert!(scale_bgra(&source[..source.len() - 1], 16, 16, &mut destination, 8, 8).is_err());
    }

    #[test]
    fn rejects_missing_planar_stride() {
        let source_format = EncodeYuvFormat {
            pixfmt: crate::Pixfmt::I420,
            w: 16,
            h: 16,
            stride: vec![16, 8],
            u: 256,
            v: 320,
        };
        let mut destination = Vec::new();
        assert!(scale_i420(&vec![0u8; 512], &source_format, &mut destination, 8, 8).is_err());
    }
}
