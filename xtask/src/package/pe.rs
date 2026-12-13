//! Just enough of the PE format for the release checks of `cargo xtask package`: the
//! machine type, the imported DLLs (a statically linked C runtime imports no
//! VCRUNTIME/UCRT DLL) and the numbers and strings of the VERSIONINFO resource.

pub const MACHINE_X86: u16 = 0x014c;
pub const MACHINE_X64: u16 = 0x8664;
pub const MACHINE_ARM64: u16 = 0xaa64;

pub fn machine_name(machine: u16) -> String {
    match machine {
        MACHINE_X86 => "x86".to_string(),
        MACHINE_X64 => "x64".to_string(),
        MACHINE_ARM64 => "arm64".to_string(),
        other => format!("machine 0x{other:04x}"),
    }
}

/// A DLL of the dynamically linked Microsoft C runtime.
pub fn is_dynamic_crt(dll: &str) -> bool {
    let dll = dll.to_ascii_lowercase();
    ["vcruntime", "msvcp", "msvcr", "ucrtbase", "api-ms-win-crt-"]
        .iter()
        .any(|prefix| dll.starts_with(prefix))
}

fn u16_at(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

struct Section {
    va: u32,
    raw_offset: u32,
    raw_size: u32,
}

pub struct Pe<'a> {
    data: &'a [u8],
    pub machine: u16,
    sections: Vec<Section>,
    import_rva: u32,
    resource_rva: u32,
}

impl<'a> Pe<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Pe<'a>, String> {
        let bad = || "not a PE executable".to_string();
        if data.get(..2) != Some(b"MZ".as_slice()) {
            return Err(bad());
        }
        let pe = u32_at(data, 0x3c).ok_or_else(bad)? as usize;
        if data.get(pe..pe.saturating_add(4)) != Some(b"PE\0\0".as_slice()) {
            return Err(bad());
        }
        let coff = pe + 4;
        let machine = u16_at(data, coff).ok_or_else(bad)?;
        let section_count = u16_at(data, coff + 2).ok_or_else(bad)? as usize;
        let optional_size = u16_at(data, coff + 16).ok_or_else(bad)? as usize;
        let optional = coff + 20;
        // PE32 / PE32+: offsets of NumberOfRvaAndSizes and of the data directories.
        let (count_at, dirs_at) = match u16_at(data, optional).ok_or_else(bad)? {
            0x10b => (92, 96),
            0x20b => (108, 112),
            magic => return Err(format!("unknown optional header magic 0x{magic:x}")),
        };
        let dir_count = u32_at(data, optional + count_at).ok_or_else(bad)?;
        let directory = |index: u32| {
            if index < dir_count {
                u32_at(data, optional + dirs_at + 8 * index as usize).unwrap_or(0)
            } else {
                0
            }
        };
        let mut sections = Vec::with_capacity(section_count);
        for i in 0..section_count {
            let s = optional + optional_size + 40 * i;
            sections.push(Section {
                va: u32_at(data, s + 12).ok_or_else(bad)?,
                raw_size: u32_at(data, s + 16).ok_or_else(bad)?,
                raw_offset: u32_at(data, s + 20).ok_or_else(bad)?,
            });
        }
        Ok(Pe {
            data,
            machine,
            sections,
            import_rva: directory(1),
            resource_rva: directory(2),
        })
    }

    /// File offset of `rva` and the end of its section's raw data.
    fn locate(&self, rva: u32) -> Option<(usize, usize)> {
        if rva == 0 {
            return None;
        }
        let s = self
            .sections
            .iter()
            .find(|s| rva >= s.va && rva - s.va < s.raw_size)?;
        let start = s.raw_offset as usize + (rva - s.va) as usize;
        let end = (s.raw_offset as usize + s.raw_size as usize).min(self.data.len());
        (start < end).then_some((start, end))
    }

    fn c_string(&self, rva: u32) -> Option<String> {
        let (start, end) = self.locate(rva)?;
        let bytes = &self.data[start..end];
        let len = bytes.iter().position(|&b| b == 0)?;
        Some(String::from_utf8_lossy(&bytes[..len]).into_owned())
    }

    /// Names of the imported DLLs (import directory, not delay-loaded imports).
    pub fn imports(&self) -> Vec<String> {
        let mut out = Vec::new();
        let Some((mut at, end)) = self.locate(self.import_rva) else {
            return out;
        };
        // IMAGE_IMPORT_DESCRIPTOR: 20 bytes, Name RVA at +12; an all-zero entry ends the list.
        while at + 20 <= end && out.len() < 4096 {
            let name = u32_at(self.data, at + 12).unwrap_or(0);
            let thunks = u32_at(self.data, at + 16).unwrap_or(0);
            if name == 0 && thunks == 0 {
                break;
            }
            if let Some(dll) = self.c_string(name) {
                out.push(dll);
            }
            at += 20;
        }
        out
    }

    /// The VERSIONINFO resource, found in the resource section.
    pub fn version_info(&self) -> Option<VersionInfo> {
        let (start, end) = self.locate(self.resource_rva)?;
        version_info(&self.data[start..end])
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct VersionInfo {
    /// FILEVERSION and PRODUCTVERSION of VS_FIXEDFILEINFO.
    pub file: [u16; 4],
    pub product: [u16; 4],
    /// The "FileVersion" and "ProductVersion" strings of StringFileInfo.
    pub file_version: Option<String>,
    pub product_version: Option<String>,
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(|u| u.to_le_bytes())
        .collect()
}

/// First 2-byte aligned occurrence of `needle` in `data`.
fn find_aligned(data: &[u8], needle: &[u8]) -> Option<usize> {
    (0..data.len().checked_sub(needle.len())? + 1)
        .step_by(2)
        .find(|&i| data[i..].starts_with(needle))
}

fn split_version(ms: u32, ls: u32) -> [u16; 4] {
    [(ms >> 16) as u16, ms as u16, (ls >> 16) as u16, ls as u16]
}

/// Parses VS_VERSIONINFO out of resource data: the key "VS_VERSION_INFO" is followed (on
/// a 32-bit boundary) by VS_FIXEDFILEINFO, signature 0xFEEF04BD; each String of
/// StringFileInfo is its key, zero padding to a 32-bit boundary and the value.
pub fn version_info(rsrc: &[u8]) -> Option<VersionInfo> {
    let key = utf16z("VS_VERSION_INFO");
    let after_key = find_aligned(rsrc, &key)? + key.len();
    let window = rsrc.get(after_key..(after_key + 8).min(rsrc.len()))?;
    let fixed = after_key + find_aligned(window, &0xFEEF04BDu32.to_le_bytes())?;
    let field = |i: usize| u32_at(rsrc, fixed + 4 * i);
    Some(VersionInfo {
        file: split_version(field(2)?, field(3)?),
        product: split_version(field(4)?, field(5)?),
        file_version: string_value(rsrc, "FileVersion"),
        product_version: string_value(rsrc, "ProductVersion"),
    })
}

fn string_value(rsrc: &[u8], key: &str) -> Option<String> {
    let key = utf16z(key);
    let mut at = find_aligned(rsrc, &key)? + key.len();
    let mut padding = 0;
    while u16_at(rsrc, at)? == 0 {
        at += 2;
        padding += 1;
        if padding > 1 {
            return None;
        }
    }
    let mut units = Vec::new();
    loop {
        let unit = u16_at(rsrc, at)?;
        if unit == 0 {
            break;
        }
        units.push(unit);
        at += 2;
    }
    String::from_utf16(&units).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_own_test_binary() {
        let exe = std::env::current_exe().unwrap();
        let data = std::fs::read(exe).unwrap();
        let pe = Pe::parse(&data).unwrap();
        let want = if cfg!(target_arch = "x86_64") {
            MACHINE_X64
        } else if cfg!(target_arch = "aarch64") {
            MACHINE_ARM64
        } else {
            MACHINE_X86
        };
        assert_eq!(pe.machine, want);
        let imports = pe.imports();
        assert!(
            imports
                .iter()
                .any(|d| d.eq_ignore_ascii_case("kernel32.dll")),
            "{imports:?}"
        );
    }

    #[test]
    fn rejects_non_pe() {
        assert!(Pe::parse(b"").is_err());
        assert!(Pe::parse(b"MZ").is_err());
        let mut fake = vec![0u8; 0x100];
        fake[..2].copy_from_slice(b"MZ");
        fake[0x3c] = 0x80;
        assert!(Pe::parse(&fake).is_err());
    }

    #[test]
    fn dynamic_crt_names() {
        for dll in [
            "VCRUNTIME140.dll",
            "vcruntime140_1.dll",
            "MSVCP140.dll",
            "ucrtbase.dll",
            "api-ms-win-crt-runtime-l1-1-0.dll",
        ] {
            assert!(is_dynamic_crt(dll), "{dll}");
        }
        for dll in [
            "KERNEL32.dll",
            "USER32.dll",
            "api-ms-win-core-synch-l1-2-0.dll",
            "bcryptprimitives.dll",
        ] {
            assert!(!is_dynamic_crt(dll), "{dll}");
        }
    }

    fn push_u16(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    fn align4(v: &mut Vec<u8>) {
        while !v.len().is_multiple_of(4) {
            v.push(0);
        }
    }

    /// A String entry of StringFileInfo: wLength, wValueLength, wType, key, padding, value.
    fn push_string(v: &mut Vec<u8>, key: &str, value: &str) {
        align4(v);
        push_u16(v, 0);
        push_u16(v, value.encode_utf16().count() as u16 + 1);
        push_u16(v, 1);
        v.extend(utf16z(key));
        align4(v);
        v.extend(utf16z(value));
    }

    #[test]
    fn version_resource() {
        let mut v = vec![0xAA, 0xBB, 0xCC, 0xDD];
        push_u16(&mut v, 0);
        push_u16(&mut v, 52);
        push_u16(&mut v, 0);
        v.extend(utf16z("VS_VERSION_INFO"));
        align4(&mut v);
        for x in [
            0xFEEF04BDu32,
            0x0001_0000,
            0x0001_0002,
            0x0003_0004,
            0x0005_0006,
            0x0007_0000,
        ] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.extend_from_slice(&[0; 28]);
        push_string(&mut v, "CompanyName", "Lorem");
        push_string(&mut v, "FileVersion", "1.2.3-beta.1");
        push_string(&mut v, "InternalName", "lorem");
        push_string(&mut v, "ProductVersion", "5.6.7");
        let info = version_info(&v).unwrap();
        assert_eq!(
            info,
            VersionInfo {
                file: [1, 2, 3, 4],
                product: [5, 6, 7, 0],
                file_version: Some("1.2.3-beta.1".to_string()),
                product_version: Some("5.6.7".to_string()),
            }
        );
        assert_eq!(version_info(&v[..40]), None);
    }
}
