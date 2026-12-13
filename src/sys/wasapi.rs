//! WASAPI shared-mode render stream (event driven, README §8.1) and MMCSS thread
//! registration for the audio thread.
//!
//! The stream always uses the device's mix format. Rendering goes through
//! [`SharedStream::write`], which hands the caller an interleaved `f32` slice: the
//! device buffer itself when the mix format is 32-bit float (the normal case), or a
//! scratch buffer allocated at open time that is converted to integer PCM afterwards.
//! Nothing here allocates after [`SharedStream::open_default`].

use windows::core::{w, GUID};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_NOPERSIST, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};

use super::sync::Event;
use super::{SysError, SysResult};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// The device's shared-mode format.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MixFormat {
    pub rate: u32,
    pub channels: u16,
    /// Speaker positions (`SPEAKER_*` bits); 0 when the device does not say.
    pub mask: u32,
    pub float: bool,
    /// Container bits per sample (16, 24 or 32).
    pub bits: u16,
    pub valid_bits: u16,
}

/// True for errors that mean the device went away (unplugged, disabled, format change).
pub fn is_device_lost(e: &SysError) -> bool {
    e.code == AUDCLNT_E_DEVICE_INVALIDATED.0
}

/// An initialised (not started) shared-mode stream on the default render device.
pub struct SharedStream {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: Event,
    frames: u32,
    fmt: MixFormat,
    scratch: Vec<f32>,
}

// SAFETY: WASAPI client interfaces are free-threaded (MTA); the stream is created and
// used on the audio thread but may be moved there after creation.
unsafe impl Send for SharedStream {}

fn parse_format(p: *const WAVEFORMATEX) -> SysResult<MixFormat> {
    if p.is_null() {
        return Err(SysError::msg("no mix format"));
    }
    // SAFETY: GetMixFormat returned a valid WAVEFORMATEX (possibly EXTENSIBLE); the
    // structs are packed, so they are read unaligned.
    let wf: WAVEFORMATEX = unsafe { std::ptr::read_unaligned(p) };
    let tag = wf.wFormatTag;
    let mut fmt = MixFormat {
        rate: wf.nSamplesPerSec,
        channels: wf.nChannels,
        mask: 0,
        float: tag == WAVE_FORMAT_IEEE_FLOAT,
        bits: wf.wBitsPerSample,
        valid_bits: wf.wBitsPerSample,
    };
    if tag == WAVE_FORMAT_EXTENSIBLE && wf.cbSize >= 22 {
        // SAFETY: cbSize says the extensible part is present.
        let ext: WAVEFORMATEXTENSIBLE =
            unsafe { std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE) };
        let sub = ext.SubFormat;
        fmt.mask = ext.dwChannelMask;
        // SAFETY: reading a u16 union member of a Copy struct.
        let valid = unsafe { ext.Samples.wValidBitsPerSample };
        if valid != 0 {
            fmt.valid_bits = valid;
        }
        fmt.float = sub == SUBTYPE_IEEE_FLOAT;
        if !fmt.float && sub != SUBTYPE_PCM {
            return Err(SysError::msg("unsupported mix format"));
        }
    } else if tag != WAVE_FORMAT_PCM && tag != WAVE_FORMAT_IEEE_FLOAT {
        return Err(SysError::msg("unsupported mix format"));
    }
    if fmt.channels == 0 || fmt.rate == 0 || !matches!(fmt.bits, 16 | 24 | 32) {
        return Err(SysError::msg("unsupported mix format"));
    }
    if fmt.float && fmt.bits != 32 {
        return Err(SysError::msg("unsupported mix format"));
    }
    Ok(fmt)
}

impl SharedStream {
    /// Opens the default console render endpoint in shared, event-driven mode with a
    /// buffer of about `buffer_ms` (50–500).
    pub fn open_default(buffer_ms: u32) -> SysResult<SharedStream> {
        // SAFETY: standard WASAPI activation sequence; every returned interface is owned
        // by a smart pointer, the mix format block is freed with CoTaskMemFree.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let pwfx = client.GetMixFormat()?;
            let fmt = parse_format(pwfx);
            let hns = i64::from(buffer_ms.clamp(50, 500)) * 10_000;
            let init = match &fmt {
                Ok(_) => client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
                    hns,
                    0,
                    pwfx,
                    None,
                ),
                Err(_) => Ok(()),
            };
            CoTaskMemFree(Some(pwfx as *const core::ffi::c_void));
            let fmt = fmt?;
            init?;
            let event = Event::new()?;
            client.SetEventHandle(event.handle())?;
            let frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            // Used for integer formats (and a misaligned float buffer, which WASAPI
            // never hands out in practice).
            let scratch = vec![0.0; frames as usize * fmt.channels as usize];
            Ok(SharedStream {
                client,
                render,
                event,
                frames,
                fmt,
                scratch,
            })
        }
    }

    pub fn format(&self) -> MixFormat {
        self.fmt
    }

    /// Device buffer size in frames.
    pub fn buffer_frames(&self) -> u32 {
        self.frames
    }

    /// Signalled by the device each period while the stream runs.
    pub fn event(&self) -> &Event {
        &self.event
    }

    /// Frames queued in the device buffer that have not been played yet.
    pub fn padding(&self) -> SysResult<u32> {
        // SAFETY: initialised client.
        Ok(unsafe { self.client.GetCurrentPadding()? })
    }

    /// Lets `fill` write `frames` interleaved frames into the device buffer.
    pub fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> SysResult<()> {
        if frames == 0 {
            return Ok(());
        }
        let frames = frames.min(self.frames);
        let ch = self.fmt.channels as usize;
        let n = frames as usize * ch;
        // SAFETY: GetBuffer returns a writable block of `frames * block_align` bytes that
        // stays valid until ReleaseBuffer; nothing else aliases it meanwhile.
        unsafe {
            let p = self.render.GetBuffer(frames)?;
            if p.is_null() {
                return Err(SysError::msg("no device buffer"));
            }
            if self.fmt.float && (p as usize).is_multiple_of(std::mem::align_of::<f32>()) {
                let out = std::slice::from_raw_parts_mut(p as *mut f32, n);
                fill(out);
            } else {
                let m = n.min(self.scratch.len());
                let tmp = &mut self.scratch[..m];
                fill(tmp);
                let bytes = (self.fmt.bits / 8) as usize;
                let out = std::slice::from_raw_parts_mut(p, n * bytes);
                encode(tmp, out, self.fmt);
            }
            self.render.ReleaseBuffer(frames, 0)?;
        }
        Ok(())
    }

    /// Queues `frames` frames of silence (the device treats the block as silent).
    pub fn write_silence(&mut self, frames: u32) -> SysResult<()> {
        let frames = frames.min(self.frames);
        if frames == 0 {
            return Ok(());
        }
        // SAFETY: as in `write`; the SILENT flag means the contents are ignored.
        unsafe {
            self.render.GetBuffer(frames)?;
            self.render
                .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        }
        Ok(())
    }

    pub fn start(&self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Start()? };
        Ok(())
    }

    pub fn stop(&self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Stop()? };
        Ok(())
    }

    /// Drops everything queued in the device buffer (stream must be stopped).
    pub fn reset(&self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Reset()? };
        Ok(())
    }
}

/// Float → little-endian device samples (integer mix formats are rare in shared mode).
fn encode(src: &[f32], out: &mut [u8], fmt: MixFormat) {
    if fmt.float {
        for (s, o) in src.iter().zip(out.chunks_exact_mut(4)) {
            o.copy_from_slice(&s.to_le_bytes());
        }
        return;
    }
    match fmt.bits {
        16 => {
            for (s, o) in src.iter().zip(out.chunks_exact_mut(2)) {
                let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                o.copy_from_slice(&v.to_le_bytes());
            }
        }
        24 => {
            for (s, o) in src.iter().zip(out.chunks_exact_mut(3)) {
                let v = (f64::from(s.clamp(-1.0, 1.0)) * 8_388_607.0).round() as i32;
                o.copy_from_slice(&v.to_le_bytes()[..3]);
            }
        }
        _ => {
            for (s, o) in src.iter().zip(out.chunks_exact_mut(4)) {
                let v = (f64::from(s.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32;
                o.copy_from_slice(&v.to_le_bytes());
            }
        }
    }
}

/// Registers the calling thread with MMCSS as "Pro Audio" until dropped.
pub struct MmcssGuard(HANDLE);

pub fn pro_audio_thread() -> Option<MmcssGuard> {
    let mut index = 0u32;
    // SAFETY: registers the current thread; the handle is reverted in Drop.
    unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }
        .ok()
        .map(MmcssGuard)
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        // SAFETY: handle from AvSetMmThreadCharacteristicsW on this thread.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_encoding_clamps_and_rounds() {
        let fmt = |bits| MixFormat {
            rate: 48000,
            channels: 1,
            mask: 0,
            float: false,
            bits,
            valid_bits: bits,
        };
        let mut o16 = [0u8; 6];
        encode(&[1.5, -1.0, 0.5], &mut o16, fmt(16));
        assert_eq!(i16::from_le_bytes([o16[0], o16[1]]), 32767);
        assert_eq!(i16::from_le_bytes([o16[2], o16[3]]), -32767);
        assert_eq!(i16::from_le_bytes([o16[4], o16[5]]), 16384);
        let mut o24 = [0u8; 3];
        encode(&[-0.5], &mut o24, fmt(24));
        let v = i32::from_le_bytes([o24[0], o24[1], o24[2], 0xFF]);
        assert_eq!(v, -4_194_304);
    }
}
