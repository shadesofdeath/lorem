//! Windows Imaging Component: PNG encoding, image decoding and high-quality scaling.

use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{IStream, STATFLAG_NONAME, STREAM_SEEK_SET};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

use super::d2d::{Gfx, PixelImage};
use super::{wide, SysError, SysResult};

/// Encodes any WIC bitmap source as PNG bytes.
pub(crate) fn encode_png_from_source(gfx: &Gfx, src: &IWICBitmap) -> SysResult<Vec<u8>> {
    // SAFETY: standard WIC encode sequence on an in-memory stream.
    unsafe {
        let stream: IStream = CreateStreamOnHGlobal(None, true)?;
        let enc = gfx
            .wic()?
            .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(|| SysError::msg("no PNG frame"))?;
        frame.Initialize(None)?;
        let (mut w, mut h) = (0u32, 0u32);
        src.GetSize(&mut w, &mut h)?;
        frame.SetSize(w, h)?;
        let mut fmt: GUID = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        // Convert premultiplied → straight alpha as PNG expects.
        let conv = gfx.wic()?.CreateFormatConverter()?;
        conv.Initialize(
            src,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        frame.WriteSource(&conv, std::ptr::null())?;
        frame.Commit()?;
        enc.Commit()?;
        read_stream(&stream)
    }
}

/// Reads all bytes of an HGLOBAL-backed stream.
fn read_stream(stream: &IStream) -> SysResult<Vec<u8>> {
    // SAFETY: the stream was created by CreateStreamOnHGlobal; we lock its memory
    // only for the duration of the copy.
    unsafe {
        let mut stat = Default::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        let len = stat.cbSize as usize;
        let hg = windows::Win32::System::Com::StructuredStorage::GetHGlobalFromStream(stream)?;
        let p = GlobalLock(hg) as *const u8;
        if p.is_null() {
            return Err(SysError::msg("GlobalLock failed"));
        }
        let avail = GlobalSize(hg).min(len);
        let out = std::slice::from_raw_parts(p, avail).to_vec();
        let _ = GlobalUnlock(hg);
        let _ = stream.Seek(0, STREAM_SEEK_SET, None);
        Ok(out)
    }
}

/// Encodes straight-alpha BGRA pixels (`w*h*4` bytes) as PNG.
pub fn encode_png_bgra(gfx: &Gfx, w: u32, h: u32, bgra: &[u8]) -> SysResult<Vec<u8>> {
    if bgra.len() < (w * h * 4) as usize {
        return Err(SysError::msg("pixel buffer too small"));
    }
    // SAFETY: buffer is large enough; WIC copies the memory.
    unsafe {
        let bmp = gfx.wic()?.CreateBitmapFromMemory(
            w,
            h,
            &GUID_WICPixelFormat32bppBGRA,
            w * 4,
            &bgra[..(w * h * 4) as usize],
        )?;
        encode_png_from_source(gfx, &bmp)
    }
}

fn decode_frame(gfx: &Gfx, dec: &IWICBitmapDecoder, max_px: u32, id: u64) -> SysResult<PixelImage> {
    // SAFETY: standard decode → scale → convert → copy sequence.
    unsafe {
        let frame = dec.GetFrame(0)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 {
            return Err(SysError::msg("empty image"));
        }
        let (tw, th) = if max_px > 0 && (w > max_px || h > max_px) {
            if w >= h {
                (
                    max_px,
                    ((h as u64 * max_px as u64) / w as u64).max(1) as u32,
                )
            } else {
                (
                    ((w as u64 * max_px as u64) / h as u64).max(1) as u32,
                    max_px,
                )
            }
        } else {
            (w, h)
        };
        let source: IWICBitmapSource = if (tw, th) != (w, h) {
            let scaler = gfx.wic()?.CreateBitmapScaler()?;
            scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeHighQualityCubic)?;
            windows::core::Interface::cast(&scaler)?
        } else {
            windows::core::Interface::cast(&frame)?
        };
        let conv = gfx.wic()?.CreateFormatConverter()?;
        conv.Initialize(
            &source,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let stride = tw * 4;
        let mut data = vec![0u8; (stride * th) as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut data)?;
        Ok(PixelImage {
            w: tw,
            h: th,
            data,
            id,
        })
    }
}

/// Decodes encoded image bytes (JPEG/PNG/BMP/GIF/WebP when the codec is installed),
/// scaling the longer side down to `max_px` (0 = original size).
pub fn decode_bytes(gfx: &Gfx, bytes: &[u8], max_px: u32, id: u64) -> SysResult<PixelImage> {
    // SAFETY: the WIC stream reads from `bytes`, which outlives the decoder use.
    unsafe {
        let stream = gfx.wic()?.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let dec = gfx.wic()?.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        decode_frame(gfx, &dec, max_px, id)
    }
}

/// Decodes an image file.
pub fn decode_file(
    gfx: &Gfx,
    path: &std::path::Path,
    max_px: u32,
    id: u64,
) -> SysResult<PixelImage> {
    let p = wide(&path.to_string_lossy());
    // SAFETY: NUL-terminated path.
    unsafe {
        let dec = gfx.wic()?.CreateDecoderFromFilename(
            PCWSTR(p.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        decode_frame(gfx, &dec, max_px, id)
    }
}

/// Size (w, h) of an encoded image without decoding the pixels.
pub fn image_size(gfx: &Gfx, bytes: &[u8]) -> SysResult<(u32, u32)> {
    // SAFETY: as in decode_bytes.
    unsafe {
        let stream = gfx.wic()?.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let dec = gfx.wic()?.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = dec.GetFrame(0)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h)?;
        Ok((w, h))
    }
}

/// Whether a WebP decoder is installed.
pub fn has_webp(gfx: &Gfx) -> bool {
    let Ok(wic) = gfx.wic() else {
        return false;
    };
    // SAFETY: creating (and dropping) a decoder instance has no side effects.
    unsafe {
        wic.CreateDecoder(&GUID_ContainerFormatWebp, std::ptr::null())
            .is_ok()
    }
}
