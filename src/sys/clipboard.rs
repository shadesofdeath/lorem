//! System clipboard (§15 "Pano"): a `CF_HDROP` file list, `CF_UNICODETEXT` and the
//! registered `Lorem.Tracks` format carrying internal track references.
//!
//! [`set`], [`get`] and [`has_content`] use the real clipboard: call them on the UI
//! thread, with a window that belongs to it. The `DROPFILES` encoders are pure and
//! unit-tested; tests never touch the system clipboard.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::Globalization::{MultiByteToWideChar, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};

use super::window::WindowId;
use super::{wide, SysError, SysResult};

/// Name of the registered clipboard format for Lorem's internal track references.
pub const TRACKS_FORMAT: &str = "Lorem.Tracks";

/// `sizeof(DROPFILES)`: `pFiles` (u32), `pt` (2 × i32), `fNC` and `fWide` (BOOL).
const DROPFILES_SIZE: usize = 20;
/// Byte offset of `DROPFILES::fWide`.
const FWIDE_OFFSET: usize = 16;
/// The private format starts with the payload length (u64 LE): `GlobalSize` may
/// report more bytes than were allocated.
const PRIVATE_HEADER: usize = 8;

/// `OpenClipboard` attempts while another application holds the clipboard.
const OPEN_ATTEMPTS: u32 = 5;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);

/// Clipboard contents as read by [`get`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Clip {
    /// `CF_HDROP` file list (empty when absent).
    pub files: Vec<PathBuf>,
    /// `CF_UNICODETEXT` (Windows synthesises it from `CF_TEXT`).
    pub text: Option<String>,
    /// `Lorem.Tracks` bytes, exactly as passed to [`set`].
    pub private: Option<Vec<u8>>,
}

/// Builds a `CF_HDROP` block: a `DROPFILES` header with `fWide = TRUE`, every path as
/// NUL-terminated UTF-16 (little endian) and one extra NUL. Empty paths and paths
/// containing NUL are skipped, since they would end the list early.
pub fn encode_hdrop(paths: &[PathBuf]) -> Vec<u8> {
    let estimate: usize = paths.iter().map(|p| p.as_os_str().len() + 1).sum();
    let mut out = Vec::with_capacity(DROPFILES_SIZE + 2 * (estimate + 2));
    out.extend_from_slice(&(DROPFILES_SIZE as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide
    let mut written = 0usize;
    for p in paths {
        let units: Vec<u16> = p.as_os_str().encode_wide().collect();
        if units.is_empty() || units.contains(&0) {
            continue;
        }
        for u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&[0, 0]);
        written += 1;
    }
    if written == 0 {
        // An empty list is still double-NUL terminated.
        out.extend_from_slice(&[0, 0]);
    }
    out.extend_from_slice(&[0, 0]);
    out
}

/// Reads the file list of a `CF_HDROP` block. Accepts the wide layout and the ANSI
/// one (`fWide = FALSE`, converted from the active code page like `DragQueryFileW`
/// does). Stops at the double NUL or at the end of the data; malformed input yields
/// the paths that could be read.
pub fn decode_hdrop(bytes: &[u8]) -> Vec<PathBuf> {
    let (Some(offset), Some(fwide)) = (le_u32(bytes, 0), le_u32(bytes, FWIDE_OFFSET)) else {
        return Vec::new();
    };
    let offset = offset as usize;
    if offset < DROPFILES_SIZE {
        return Vec::new();
    }
    let Some(list) = bytes.get(offset..) else {
        return Vec::new();
    };
    if fwide != 0 {
        let units: Vec<u16> = list
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        units
            .split(|&u| u == 0)
            .take_while(|s| !s.is_empty())
            .map(|s| PathBuf::from(OsString::from_wide(s)))
            .collect()
    } else {
        list.split(|&b| b == 0)
            .take_while(|s| !s.is_empty())
            .map(|s| PathBuf::from(OsString::from_wide(&ansi_to_wide(s))))
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    }
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// ANSI to UTF-16, in the system's ANSI code page (old programs' `CF_HDROP`
/// lists; this process's own `CP_ACP` is UTF-8).
fn ansi_to_wide(s: &[u8]) -> Vec<u16> {
    if s.is_ascii() {
        return s.iter().map(|&b| u16::from(b)).collect();
    }
    if i32::try_from(s.len()).is_err() {
        return Vec::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let cp = super::text::system_code_page();
    // SAFETY: size query on a valid byte slice whose length fits in an i32.
    let n = unsafe { MultiByteToWideChar(cp, flags, s, None) };
    if n <= 0 {
        return Vec::new();
    }
    let mut buf = vec![0u16; n as usize];
    // SAFETY: `buf` has room for the `n` units reported by the size query.
    let n = unsafe { MultiByteToWideChar(cp, flags, s, Some(&mut buf)) };
    buf.truncate(n.max(0) as usize);
    buf
}

/// Frames `Lorem.Tracks` bytes: payload length (u64 LE), then the payload.
fn frame_private(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PRIVATE_HEADER + payload.len());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Payload of a framed `Lorem.Tracks` block (`None` if truncated or malformed).
fn unframe_private(block: &[u8]) -> Option<Vec<u8>> {
    let header: [u8; PRIVATE_HEADER] = block.get(..PRIVATE_HEADER)?.try_into().ok()?;
    let len = usize::try_from(u64::from_le_bytes(header)).ok()?;
    let end = PRIVATE_HEADER.checked_add(len)?;
    block.get(PRIVATE_HEADER..end).map(<[u8]>::to_vec)
}

/// `CF_UNICODETEXT` block: UTF-16 LE with a terminating NUL.
fn encode_text(text: &str) -> Vec<u8> {
    wide(text).iter().flat_map(|u| u.to_le_bytes()).collect()
}

/// Text of a `CF_UNICODETEXT` block, up to the first NUL.
fn decode_text(block: &[u8]) -> String {
    let units: Vec<u16> = block
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Puts files (`CF_HDROP`), text (`CF_UNICODETEXT`, skipped when empty) and private
/// bytes (`Lorem.Tracks`) on the clipboard, replacing its contents. `owner` must be a
/// window of the calling thread. No "Preferred DropEffect" is set, so pasting in
/// Explorer copies the files and never moves them. If one format fails, the others
/// are still set and the first error is returned.
pub fn set(
    owner: WindowId,
    files: &[PathBuf],
    text: &str,
    private: Option<&[u8]>,
) -> SysResult<()> {
    if owner.is_null() {
        // EmptyClipboard with a NULL owner makes every SetClipboardData call fail.
        return Err(SysError::msg("clipboard: an owner window is required"));
    }
    let tracks = match private {
        Some(_) => Some(tracks_format()?),
        None => None,
    };
    let _open = OpenGuard::open(owner)?;
    // SAFETY: the clipboard is open on this thread (`_open`) with `owner` as owner.
    unsafe { EmptyClipboard()? };
    let mut blocks: Vec<(u32, Vec<u8>)> = Vec::with_capacity(3);
    if !files.is_empty() {
        blocks.push((u32::from(CF_HDROP.0), encode_hdrop(files)));
    }
    if !text.is_empty() {
        blocks.push((u32::from(CF_UNICODETEXT.0), encode_text(text)));
    }
    if let (Some(format), Some(payload)) = (tracks, private) {
        blocks.push((format, frame_private(payload)));
    }
    let mut first_err = None;
    for (format, block) in blocks {
        if let Err(e) = put_block(format, &block) {
            first_err.get_or_insert(e);
        }
    }
    first_err.map_or(Ok(()), Err)
}

/// `CF_DIB` block of a top-down BGRA image: a `BITMAPINFOHEADER` (32 bpp, `BI_RGB`,
/// bottom-up rows, as most programs expect) followed by the pixels.
pub fn encode_dib(w: u32, h: u32, bgra: &[u8]) -> Vec<u8> {
    let stride = w as usize * 4;
    let size = stride * h as usize;
    let mut out = Vec::with_capacity(40 + size);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    if stride > 0 {
        for row in bgra[..size.min(bgra.len())].chunks_exact(stride).rev() {
            out.extend_from_slice(row);
        }
    }
    out
}

/// Puts a picture on the clipboard as `CF_DIB` (top-down BGRA, `w`×`h`), replacing
/// its contents. `owner` must be a window of the calling thread.
pub fn set_image(owner: WindowId, w: u32, h: u32, bgra: &[u8]) -> SysResult<()> {
    if owner.is_null() {
        return Err(SysError::msg("clipboard: an owner window is required"));
    }
    if w == 0 || h == 0 || bgra.len() < w as usize * h as usize * 4 {
        return Err(SysError::msg("clipboard: empty image"));
    }
    let block = encode_dib(w, h, bgra);
    let _open = OpenGuard::open(owner)?;
    // SAFETY: the clipboard is open on this thread (`_open`) with `owner` as owner.
    unsafe { EmptyClipboard()? };
    put_block(u32::from(CF_DIB.0), &block)
}

/// Reads files, text and private bytes from the clipboard. Missing formats are
/// empty/`None`; only failing to open the clipboard is an error.
pub fn get(owner: WindowId) -> SysResult<Clip> {
    let tracks = tracks_format().ok();
    let _open = OpenGuard::open(owner)?;
    let files = read_format(u32::from(CF_HDROP.0))
        .map(|b| decode_hdrop(&b))
        .unwrap_or_default();
    let text = read_format(u32::from(CF_UNICODETEXT.0)).map(|b| decode_text(&b));
    let private = tracks
        .and_then(read_format)
        .and_then(|b| unframe_private(&b));
    Ok(Clip {
        files,
        text,
        private,
    })
}

/// True if the clipboard holds files, text or Lorem tracks (for the Paste command's
/// enabled state). Does not open the clipboard.
pub fn has_content() -> bool {
    let tracks = tracks_format().ok();
    let available = |format: u32| {
        // SAFETY: IsClipboardFormatAvailable only inspects a format id.
        unsafe { IsClipboardFormatAvailable(format).is_ok() }
    };
    available(u32::from(CF_HDROP.0))
        || available(u32::from(CF_UNICODETEXT.0))
        || tracks.is_some_and(available)
}

/// Id of the [`TRACKS_FORMAT`] clipboard format (the same id on every call).
fn tracks_format() -> SysResult<u32> {
    let name = wide(TRACKS_FORMAT);
    // SAFETY: NUL-terminated name that outlives the call.
    let id = unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) };
    if id == 0 {
        Err(windows::core::Error::from_win32().into())
    } else {
        Ok(id)
    }
}

/// The clipboard, open on this thread; closed on drop.
struct OpenGuard;

impl OpenGuard {
    /// Opens the clipboard, retrying briefly while another window holds it.
    fn open(owner: WindowId) -> SysResult<OpenGuard> {
        let mut attempt = 1;
        loop {
            // SAFETY: OpenClipboard only takes a window handle (NULL is allowed).
            match unsafe { OpenClipboard(owner.hwnd()) } {
                Ok(()) => return Ok(OpenGuard),
                Err(e) if attempt >= OPEN_ATTEMPTS => {
                    return Err(SysError::new(
                        e.code().0,
                        "the clipboard is in use by another application",
                    ));
                }
                Err(_) => {
                    attempt += 1;
                    std::thread::sleep(OPEN_RETRY_DELAY);
                }
            }
        }
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        // SAFETY: balanced with the successful OpenClipboard in `OpenGuard::open`.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Copies `block` into movable global memory and hands it to the clipboard (which
/// must be open and emptied by this thread).
fn put_block(format: u32, block: &[u8]) -> SysResult<()> {
    let mem = alloc_global(block)?;
    // SAFETY: the clipboard is open and owned by this thread; on success the system
    // takes ownership of `mem`.
    match unsafe { SetClipboardData(format, HANDLE(mem.0)) } {
        Ok(_) => Ok(()),
        Err(e) => {
            // SAFETY: SetClipboardData failed, so `mem` (unlocked) is still ours. The
            // wrapper reports GlobalFree's NULL success value as an error: ignored.
            unsafe {
                let _ = GlobalFree(mem);
            }
            Err(e.into())
        }
    }
}

/// `GMEM_MOVEABLE` copy of `block` (at least one byte, so it is never "discarded").
/// The caller owns the block (`GlobalFree`) unless it hands it to the system.
pub(crate) fn alloc_global(block: &[u8]) -> SysResult<HGLOBAL> {
    // SAFETY: plain allocation.
    let mem = unsafe { GlobalAlloc(GMEM_MOVEABLE, block.len().max(1))? };
    // SAFETY: `mem` is a live movable block of at least `block.len()` bytes; it is
    // locked only for the copy and freed if locking fails.
    unsafe {
        let dst = GlobalLock(mem).cast::<u8>();
        if dst.is_null() {
            let err = windows::core::Error::from_win32();
            let _ = GlobalFree(mem);
            return Err(err.into());
        }
        std::ptr::copy_nonoverlapping(block.as_ptr(), dst, block.len());
        // Reports FALSE once the lock count drops to zero, which is the expected result.
        let _ = GlobalUnlock(mem);
    }
    Ok(mem)
}

/// Copy of the clipboard data in `format` (the clipboard must be open).
fn read_format(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open on this thread. The handle stays owned by the
    // clipboard; it is only locked and read, never freed.
    unsafe {
        IsClipboardFormatAvailable(format).ok()?;
        let handle = GetClipboardData(format).ok()?;
        read_hglobal(HGLOBAL(handle.0))
    }
}

/// Copy of the bytes of a global memory block (`None` if it cannot be locked).
///
/// # Safety
///
/// `mem` must be NULL or a valid global memory handle that nobody frees during the
/// call (clipboard data, an `STGMEDIUM`'s `hGlobal`).
pub(crate) unsafe fn read_hglobal(mem: HGLOBAL) -> Option<Vec<u8>> {
    if mem.is_invalid() {
        return None;
    }
    // Per the contract `mem` is live: a successful GlobalLock yields at least
    // GlobalSize readable bytes until the matching GlobalUnlock.
    let size = GlobalSize(mem);
    let src = GlobalLock(mem).cast::<u8>().cast_const();
    if src.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(src, size).to_vec();
    let _ = GlobalUnlock(mem);
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn utf16le(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    #[test]
    fn dib_is_bottom_up_32_bpp() {
        // 2×2: top row red, green; bottom row blue, white (BGRA).
        let px = [
            0, 0, 255, 255, 0, 255, 0, 255, //
            255, 0, 0, 255, 255, 255, 255, 255,
        ];
        let dib = encode_dib(2, 2, &px);
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(&dib[..4], &40u32.to_le_bytes());
        assert_eq!(&dib[4..8], &2i32.to_le_bytes());
        assert_eq!(
            &dib[8..12],
            &2i32.to_le_bytes(),
            "positive height: bottom-up"
        );
        assert_eq!(&dib[14..16], &32u16.to_le_bytes());
        assert_eq!(&dib[16..20], &0u32.to_le_bytes(), "BI_RGB");
        assert_eq!(&dib[20..24], &16u32.to_le_bytes());
        assert_eq!(&dib[40..48], &px[8..16], "bottom row first");
        assert_eq!(&dib[48..56], &px[..8]);
    }

    #[test]
    fn hdrop_header_is_wide_dropfiles() {
        let b = encode_hdrop(&[p(r"C:\a.flac")]);
        assert_eq!(&b[0..4], &20u32.to_le_bytes()); // pFiles
        assert_eq!(&b[4..12], &[0u8; 8]); // pt
        assert_eq!(&b[12..16], &0i32.to_le_bytes()); // fNC
        assert_eq!(&b[16..20], &1i32.to_le_bytes()); // fWide
        assert_eq!(
            DROPFILES_SIZE,
            std::mem::size_of::<windows::Win32::UI::Shell::DROPFILES>()
        );
    }

    #[test]
    fn hdrop_list_layout() {
        let b = encode_hdrop(&[p(r"C:\a.flac"), p(r"D:\b c\ş.mp3")]);
        let mut want = utf16le(r"C:\a.flac");
        want.extend_from_slice(&[0, 0]);
        want.extend_from_slice(&utf16le(r"D:\b c\ş.mp3"));
        want.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(&b[20..], &want[..]);
    }

    #[test]
    fn hdrop_round_trip() {
        let paths = vec![
            p(r"C:\Music\Northern Static\01 Harbour Lights.flac"),
            p(r"\\nas\müzik\Çağrı – Ünlü.mp3"),
            p(r"C:\Emoji 🎵\x.ogg"),
            p(r"C:\Music"),
        ];
        assert_eq!(decode_hdrop(&encode_hdrop(&paths)), paths);
    }

    #[test]
    fn hdrop_keeps_unpaired_surrogates() {
        let odd = PathBuf::from(OsString::from_wide(&[
            u16::from(b'C'),
            u16::from(b':'),
            0xD800,
            u16::from(b'x'),
        ]));
        assert_eq!(
            decode_hdrop(&encode_hdrop(std::slice::from_ref(&odd))),
            vec![odd]
        );
    }

    #[test]
    fn hdrop_skips_paths_that_would_end_the_list() {
        let nul = PathBuf::from(OsString::from_wide(&[u16::from(b'a'), 0, u16::from(b'b')]));
        let b = encode_hdrop(&[p(r"C:\a"), PathBuf::new(), nul, p(r"C:\b")]);
        assert_eq!(decode_hdrop(&b), vec![p(r"C:\a"), p(r"C:\b")]);
    }

    #[test]
    fn hdrop_empty_list() {
        let b = encode_hdrop(&[]);
        assert_eq!(b.len(), DROPFILES_SIZE + 4);
        assert_eq!(&b[20..], &[0, 0, 0, 0]);
        assert!(decode_hdrop(&b).is_empty());
    }

    fn ansi_block(offset: u32, list: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&offset.to_le_bytes());
        b.extend_from_slice(&[0u8; 12]); // pt, fNC
        b.extend_from_slice(&0i32.to_le_bytes()); // fWide = FALSE
        if b.len() < offset as usize {
            b.resize(offset as usize, 0);
        }
        b.extend_from_slice(list);
        b
    }

    #[test]
    fn hdrop_decodes_ansi_layout() {
        let b = ansi_block(20, b"C:\\Music\\a.mp3\0D:\\b.flac\0\0");
        assert_eq!(
            decode_hdrop(&b),
            vec![p(r"C:\Music\a.mp3"), p(r"D:\b.flac")]
        );
    }

    #[test]
    fn hdrop_decodes_non_ascii_ansi_without_panicking() {
        // The result depends on the active code page; it is always one path.
        let b = ansi_block(20, b"C:\\\xE7.mp3\0\0");
        let paths = decode_hdrop(&b);
        assert_eq!(paths.len(), 1);
        assert!(paths[0].to_string_lossy().starts_with("C:\\"));
    }

    #[test]
    fn hdrop_honours_pfiles_offset() {
        // Some producers leave a gap after the header.
        let mut b = ansi_block(24, b"");
        b[16..20].copy_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(&utf16le(r"C:\x.wav"));
        b.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(decode_hdrop(&b), vec![p(r"C:\x.wav")]);
    }

    #[test]
    fn hdrop_tolerates_malformed_input() {
        assert!(decode_hdrop(&[]).is_empty());
        assert!(decode_hdrop(&[20, 0, 0]).is_empty());
        // pFiles inside the header or past the end.
        assert!(decode_hdrop(&ansi_block(4, b"x\0\0")).is_empty());
        let mut far = encode_hdrop(&[p(r"C:\a")]);
        far[0..4].copy_from_slice(&1000u32.to_le_bytes());
        assert!(decode_hdrop(&far).is_empty());
        // Missing terminators and an odd trailing byte.
        let mut open = encode_hdrop(&[p(r"C:\a")]);
        open.truncate(open.len() - 4);
        open.push(b'z');
        assert_eq!(decode_hdrop(&open), vec![p(r"C:\a")]);
        // Garbage after the double NUL (GlobalSize may round up) is ignored.
        let mut padded = encode_hdrop(&[p(r"C:\a")]);
        padded.extend_from_slice(&utf16le("junk"));
        assert_eq!(decode_hdrop(&padded), vec![p(r"C:\a")]);
    }

    #[test]
    fn private_framing_round_trip() {
        for payload in [&b""[..], &[1, 2, 3, 0, 255][..], &[7u8; 1000][..]] {
            let framed = frame_private(payload);
            assert_eq!(framed.len(), PRIVATE_HEADER + payload.len());
            assert_eq!(unframe_private(&framed).as_deref(), Some(payload));
            // Trailing padding from GlobalSize does not leak into the payload.
            let mut padded = framed.clone();
            padded.extend_from_slice(&[0xAA; 13]);
            assert_eq!(unframe_private(&padded).as_deref(), Some(payload));
        }
    }

    #[test]
    fn private_framing_rejects_truncated_blocks() {
        assert_eq!(unframe_private(&[]), None);
        assert_eq!(unframe_private(&[3, 0, 0]), None);
        let mut framed = frame_private(&[1, 2, 3]);
        framed.pop();
        assert_eq!(unframe_private(&framed), None);
        let mut huge = u64::MAX.to_le_bytes().to_vec();
        huge.push(1);
        assert_eq!(unframe_private(&huge), None);
    }

    #[test]
    fn text_round_trip() {
        let s = "C:\\Music\\a.flac\r\nÇağrı 🎵";
        let b = encode_text(s);
        assert_eq!(&b[b.len() - 2..], &[0, 0]);
        assert_eq!(decode_text(&b), s);
        // Data after the terminator and odd lengths are ignored.
        let mut padded = b.clone();
        padded.extend_from_slice(&[b'x', 0, b'y']);
        assert_eq!(decode_text(&padded), s);
        assert_eq!(decode_text(&[]), "");
    }
}
