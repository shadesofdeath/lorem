//! Optical drives (Faz 39): finding the CD drives, reading a disc's TOC,
//! session data and CD-Text (`IOCTL_CDROM_READ_TOC_EX`), CD-DA sectors with
//! or without C2 error pointers (`IOCTL_CDROM_RAW_READ`), the drive's vendor
//! and product (`IOCTL_STORAGE_QUERY_PROPERTY`), and the media change
//! notifications of `WM_DEVICECHANGE`.
//!
//! The structures and control codes are written out by hand (the `windows`
//! crate features in use do not include the CD-ROM headers). Listing drives
//! only asks the volume manager (`GetLogicalDrives`, `GetDriveTypeW`) and
//! never touches a drive; a device handle is opened only when the user plays
//! or rips a disc — and never in test builds.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetLogicalDrives, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

use super::{wide, SysError, SysResult};

/// `GetDriveTypeW`: a CD-ROM drive.
const DRIVE_CDROM: u32 = 5;
/// `GENERIC_READ`.
const GENERIC_READ: u32 = 0x8000_0000;

/// `CTL_CODE(DeviceType, Function, Method, Access)`.
const fn ctl_code(device: u32, function: u32, method: u32, access: u32) -> u32 {
    (device << 16) | (access << 14) | (function << 2) | method
}
const FILE_DEVICE_CD_ROM: u32 = 0x02;
const IOCTL_STORAGE_BASE: u32 = 0x2D;
const METHOD_BUFFERED: u32 = 0;
const METHOD_OUT_DIRECT: u32 = 2;
const FILE_ANY_ACCESS: u32 = 0;
const FILE_READ_ACCESS: u32 = 1;
/// `IOCTL_CDROM_READ_TOC_EX` (0x24054).
const IOCTL_CDROM_READ_TOC_EX: u32 = ctl_code(
    FILE_DEVICE_CD_ROM,
    0x0015,
    METHOD_BUFFERED,
    FILE_READ_ACCESS,
);
/// `IOCTL_CDROM_RAW_READ` (0x2403E).
const IOCTL_CDROM_RAW_READ: u32 = ctl_code(
    FILE_DEVICE_CD_ROM,
    0x000F,
    METHOD_OUT_DIRECT,
    FILE_READ_ACCESS,
);
/// `IOCTL_STORAGE_QUERY_PROPERTY` (0x2D1400).
const IOCTL_STORAGE_QUERY_PROPERTY: u32 =
    ctl_code(IOCTL_STORAGE_BASE, 0x0500, METHOD_BUFFERED, FILE_ANY_ACCESS);

/// `CDROM_READ_TOC_EX_FORMAT_*`.
const FORMAT_TOC: u8 = 0x00;
const FORMAT_SESSION: u8 = 0x01;
const FORMAT_CDTEXT: u8 = 0x05;

/// `TRACK_MODE_TYPE`: `CDDA` and `RawWithC2`.
const TRACK_MODE_CDDA: u32 = 2;
const TRACK_MODE_RAW_WITH_C2: u32 = 4;

/// Bytes of a CD-DA sector, and of one with C2 information (2352 + 296).
const SECTOR: usize = 2352;
const SECTOR_WITH_C2: usize = 2648;
/// C2 error pointer bytes in the 296 bytes after the audio.
const C2_POINTERS: usize = 294;

/// `HRESULT_FROM_WIN32(ERROR_INVALID_FUNCTION)` and
/// `HRESULT_FROM_WIN32(ERROR_INVALID_PARAMETER)`: what drivers answer for a
/// read mode they do not support.
pub const ERROR_INVALID_FUNCTION: i32 = 0x8007_0001_u32 as i32;
pub const ERROR_INVALID_PARAMETER: i32 = 0x8007_0057_u32 as i32;

/// A read failed because the drive does not support the read mode.
pub fn is_unsupported(code: i32) -> bool {
    code == ERROR_INVALID_FUNCTION || code == ERROR_INVALID_PARAMETER
}

/// The letters of the drives Windows reports as CD-ROM drives. Asks the
/// volume manager only: no drive is opened or spun up.
pub fn cd_drives() -> Vec<char> {
    // SAFETY: GetLogicalDrives has no preconditions.
    let mask = unsafe { GetLogicalDrives() };
    mask_letters(mask)
        .into_iter()
        .filter(|&letter| {
            let root = wide(&format!("{letter}:\\"));
            // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call.
            unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_CDROM }
        })
        .collect()
}

/// The letters of a drive bit mask (bit 0 = `A`).
pub fn mask_letters(mask: u32) -> Vec<char> {
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| char::from(b'A' + i))
        .collect()
}

/// `WM_DEVICECHANGE`.
pub const WM_DEVICECHANGE: u32 = 0x0219;
const DBT_DEVICEARRIVAL: usize = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
const DBT_DEVTYP_VOLUME: u32 = 2;
/// `DBTF_MEDIA`: a disc was inserted or removed (not a drive).
const DBTF_MEDIA: u16 = 1;

/// A volume arrived or left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeChange {
    /// Arrival (a disc inserted); `false`: removal.
    pub arrival: bool,
    /// The drive letters, as a bit mask (bit 0 = `A`).
    pub drives: u32,
    /// A medium changed (`DBTF_MEDIA`), not a drive.
    pub media: bool,
}

/// `DEV_BROADCAST_HDR`.
#[repr(C)]
struct DevBroadcastHdr {
    size: u32,
    device_type: u32,
    reserved: u32,
}

/// `DEV_BROADCAST_VOLUME`.
#[repr(C)]
struct DevBroadcastVolume {
    hdr: DevBroadcastHdr,
    unit_mask: u32,
    flags: u16,
}

/// The volume change a `WM_DEVICECHANGE` reports, if it is one.
pub fn volume_change(wparam: usize, lparam: isize) -> Option<VolumeChange> {
    let arrival = match wparam {
        DBT_DEVICEARRIVAL => true,
        DBT_DEVICEREMOVECOMPLETE => false,
        _ => return None,
    };
    if lparam == 0 {
        return None;
    }
    let hdr = lparam as *const DevBroadcastHdr;
    // SAFETY: for DBT_DEVICEARRIVAL and DBT_DEVICEREMOVECOMPLETE, `lparam` points to a
    // DEV_BROADCAST_HDR that stays valid while the message is handled; it is only read.
    let (size, device_type) = unsafe { ((*hdr).size, (*hdr).device_type) };
    if device_type != DBT_DEVTYP_VOLUME
        || (size as usize) < std::mem::size_of::<DevBroadcastVolume>() - 2
    {
        return None;
    }
    let vol = lparam as *const DevBroadcastVolume;
    // SAFETY: the header says the structure is a DEV_BROADCAST_VOLUME of at least this
    // size (`flags` is its last field; the size check allows for its trailing padding).
    let (drives, flags) = unsafe { ((*vol).unit_mask, (*vol).flags) };
    Some(VolumeChange {
        arrival,
        drives,
        media: flags & DBTF_MEDIA != 0,
    })
}

/// `CDROM_READ_TOC_EX`.
#[repr(C)]
#[derive(Clone, Copy)]
struct ReadTocEx {
    /// Format (bits 0–3), reserved, Msf (bit 7).
    format_msf: u8,
    session_track: u8,
    reserved2: u8,
    reserved3: u8,
}

/// `RAW_READ_INFO`.
#[repr(C)]
#[derive(Clone, Copy)]
struct RawReadInfo {
    disk_offset: i64,
    sector_count: u32,
    track_mode: u32,
}

/// `STORAGE_PROPERTY_QUERY` for `StorageDeviceProperty`, `PropertyStandardQuery`.
#[repr(C)]
#[derive(Clone, Copy)]
struct PropertyQuery {
    property_id: u32,
    query_type: u32,
    additional: [u8; 4],
}

/// An open CD drive (`\\.\D:`, read access, shared).
pub struct Device {
    handle: HANDLE,
    model: String,
}

// SAFETY: a device handle may be used from any thread; `Device` owns it exclusively
// and every use goes through `&mut self` (reads) or `&self` (the cached model text).
unsafe impl Send for Device {}

impl Device {
    /// Opens drive `letter`. Test builds never open a real drive.
    pub fn open(letter: char) -> SysResult<Device> {
        if cfg!(test) {
            return Err(SysError::msg("test builds never open a real drive"));
        }
        if !letter.is_ascii_alphabetic() {
            return Err(SysError::msg("not a drive letter"));
        }
        let path = wide(&format!("\\\\.\\{}:", letter.to_ascii_uppercase()));
        // SAFETY: `path` is NUL-terminated UTF-16 and outlives the call; no security
        // attributes or template handle are passed.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }?;
        let mut device = Device {
            handle,
            model: String::new(),
        };
        device.model = device.query_model().unwrap_or_default();
        Ok(device)
    }

    /// Vendor and product, e.g. `HL-DT-ST DVDRAM GH24NSD1`.
    pub fn model(&self) -> String {
        self.model.clone()
    }

    /// One `DeviceIoControl` with `input` and an output buffer of `out_len`
    /// bytes; the bytes returned.
    fn ioctl<T: Copy>(&self, code: u32, input: &T, out: &mut [u8]) -> SysResult<usize> {
        let mut returned = 0u32;
        let out_len = u32::try_from(out.len()).map_err(|_| SysError::msg("buffer too large"))?;
        // SAFETY: `input` is a plain #[repr(C)] value of the size passed, `out` is a
        // writable buffer of `out_len` bytes, both outlive the synchronous call (the
        // handle was opened without FILE_FLAG_OVERLAPPED), and `returned` receives the
        // byte count.
        unsafe {
            DeviceIoControl(
                self.handle,
                code,
                Some(std::ptr::from_ref(input).cast()),
                std::mem::size_of::<T>() as u32,
                Some(out.as_mut_ptr().cast()),
                out_len,
                Some(&mut returned),
                None,
            )
        }?;
        Ok((returned as usize).min(out.len()))
    }

    fn query_model(&self) -> SysResult<String> {
        let query = PropertyQuery {
            property_id: 0,
            query_type: 0,
            additional: [0; 4],
        };
        let mut out = vec![0u8; 1024];
        let n = self.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, &query, &mut out)?;
        let out = &out[..n];
        let field = |at: usize| -> String {
            let Some(b) = out.get(at..at + 4) else {
                return String::new();
            };
            let offset = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
            if offset == 0 || offset >= out.len() {
                return String::new();
            }
            let text = &out[offset..];
            let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
            String::from_utf8_lossy(&text[..end]).trim().to_string()
        };
        let (vendor, product) = (field(12), field(16));
        Ok([vendor, product]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "))
    }

    fn read_toc_format(&mut self, format: u8, len: usize) -> SysResult<Vec<u8>> {
        let input = ReadTocEx {
            format_msf: format & 0x0F,
            session_track: u8::from(format == FORMAT_TOC),
            reserved2: 0,
            reserved3: 0,
        };
        let mut out = vec![0u8; len];
        let n = self.ioctl(IOCTL_CDROM_READ_TOC_EX, &input, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    /// The TOC (LBA addresses), as `CDROM_TOC`.
    pub fn read_toc(&mut self) -> SysResult<Vec<u8>> {
        self.read_toc_format(FORMAT_TOC, 4 + 101 * 8)
    }

    /// The session data, as `CDROM_TOC_SESSION_DATA`.
    pub fn read_session(&mut self) -> SysResult<Vec<u8>> {
        self.read_toc_format(FORMAT_SESSION, 12)
    }

    /// The CD-Text, as `CDROM_TOC_CD_TEXT_DATA` (header and packs).
    pub fn read_cd_text(&mut self) -> SysResult<Vec<u8>> {
        self.read_toc_format(FORMAT_CDTEXT, 4 + 18 * 8 * 255)
    }

    fn raw_read(&mut self, lba: u32, count: u32, mode: u32, out: &mut [u8]) -> SysResult<usize> {
        let input = RawReadInfo {
            disk_offset: i64::from(lba) * 2048,
            sector_count: count,
            track_mode: mode,
        };
        self.ioctl(IOCTL_CDROM_RAW_READ, &input, out)
    }

    /// `count` CD-DA sectors from `lba` into `out` (`count` × 2352 bytes).
    pub fn read_cdda(&mut self, lba: u32, count: u32, out: &mut [u8]) -> SysResult<()> {
        let want = count as usize * SECTOR;
        let buf = out
            .get_mut(..want)
            .ok_or_else(|| SysError::msg("buffer too small"))?;
        let n = self.raw_read(lba, count, TRACK_MODE_CDDA, buf)?;
        if n < want {
            return Err(SysError::msg("short read"));
        }
        Ok(())
    }

    /// Like [`Device::read_cdda`], with the C2 error pointers of each sector
    /// (294 bytes per sector) into `c2`.
    pub fn read_cdda_c2(
        &mut self,
        lba: u32,
        count: u32,
        out: &mut [u8],
        c2: &mut [u8],
    ) -> SysResult<()> {
        let n = count as usize;
        if out.len() < n * SECTOR || c2.len() < n * C2_POINTERS {
            return Err(SysError::msg("buffer too small"));
        }
        let mut raw = vec![0u8; n * SECTOR_WITH_C2];
        let got = self.raw_read(lba, count, TRACK_MODE_RAW_WITH_C2, &mut raw)?;
        if got < raw.len() {
            return Err(SysError::msg("short read"));
        }
        for (i, sector) in raw.chunks_exact(SECTOR_WITH_C2).enumerate() {
            out[i * SECTOR..(i + 1) * SECTOR].copy_from_slice(&sector[..SECTOR]);
            c2[i * C2_POINTERS..(i + 1) * C2_POINTERS]
                .copy_from_slice(&sector[SECTOR..SECTOR + C2_POINTERS]);
        }
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateFileW and is closed exactly once, here.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_codes_match_the_headers() {
        assert_eq!(IOCTL_CDROM_READ_TOC_EX, 0x0002_4054);
        assert_eq!(IOCTL_CDROM_RAW_READ, 0x0002_403E);
        assert_eq!(IOCTL_STORAGE_QUERY_PROPERTY, 0x002D_1400);
        assert_eq!(std::mem::size_of::<RawReadInfo>(), 16);
        assert_eq!(std::mem::size_of::<ReadTocEx>(), 4);
        assert_eq!(std::mem::size_of::<PropertyQuery>(), 12);
    }

    #[test]
    fn drive_masks() {
        assert_eq!(mask_letters(0b1_0000_0100), vec!['C', 'I']);
        assert!(mask_letters(0).is_empty());
    }

    #[test]
    fn device_change_messages() {
        let vol = DevBroadcastVolume {
            hdr: DevBroadcastHdr {
                size: std::mem::size_of::<DevBroadcastVolume>() as u32,
                device_type: DBT_DEVTYP_VOLUME,
                reserved: 0,
            },
            unit_mask: 1 << 3,
            flags: DBTF_MEDIA,
        };
        let lp = std::ptr::from_ref(&vol) as isize;
        assert_eq!(
            volume_change(DBT_DEVICEARRIVAL, lp),
            Some(VolumeChange {
                arrival: true,
                drives: 8,
                media: true
            })
        );
        assert_eq!(
            volume_change(DBT_DEVICEREMOVECOMPLETE, lp).map(|v| v.arrival),
            Some(false)
        );
        assert_eq!(volume_change(0x0007, lp), None);
        assert_eq!(volume_change(DBT_DEVICEARRIVAL, 0), None);
        let other = DevBroadcastHdr {
            size: 12,
            device_type: 5,
            reserved: 0,
        };
        assert_eq!(
            volume_change(DBT_DEVICEARRIVAL, std::ptr::from_ref(&other) as isize),
            None
        );
    }

    #[test]
    fn tests_never_open_a_drive() {
        assert!(Device::open('D').is_err());
    }
}
