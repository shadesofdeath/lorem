//! Shell helpers: Show in Explorer (§6.4, §15), opening web pages (§14.2).

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, Prefix};

use windows::core::PCWSTR;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::{wide, wide_os, SysError, SysResult};

/// Opens an `http://` / `https://` address in the default browser (Radio browser ›
/// Open homepage). Other schemes are refused, so a station's data can never start a
/// program.
pub fn open_url(url: &str) -> SysResult<()> {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(SysError::msg("not a web address"));
    }
    let target = wide(url);
    let verb = wide("open");
    // SAFETY: both strings are NUL-terminated and outlive the call; no window owns
    // the operation (NULL HWND) and the remaining parameters are optional.
    let r = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute returns a value greater than 32 on success.
    if r.0 as isize > 32 {
        Ok(())
    } else {
        Err(SysError::msg(format!(
            "cannot open the page (error {})",
            r.0 as isize
        )))
    }
}

/// Opens Explorer on the folder containing `path` (a file or a folder) and selects
/// it; an Explorer window already showing that folder is reused. Fails if the item
/// does not exist. Needs COM on the calling thread (the UI thread has OLE
/// initialised) and may block briefly while Explorer starts.
pub fn show_in_explorer(path: &Path) -> SysResult<()> {
    let name = wide_os(shell_path(path).as_os_str());
    let mut raw: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated and outlives the call; `raw` is a valid out
    // pointer whose PIDL is owned (and freed) by `Pidl` below.
    unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut raw, 0, None)? };
    let pidl = Pidl(raw);
    // SAFETY: `pidl` holds the absolute PIDL of the item; with no child items the
    // parent folder is opened and the item selected.
    unsafe { SHOpenFolderAndSelectItems(pidl.0, None, 0)? };
    Ok(())
}

/// Absolute PIDL allocated by the shell, freed on drop.
struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: allocated by SHParseDisplayName and freed exactly once.
            unsafe { ILFree(Some(self.0.cast_const())) };
        }
    }
}

/// The path in a form the shell parser accepts: absolute, and without the `\\?\`
/// verbatim prefix (`\\?\C:\x` → `C:\x`, `\\?\UNC\srv\share\x` → `\\srv\share\x`).
pub fn shell_path(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut components = abs.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return abs;
    };
    let mut plain = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:\\", char::from(drive))),
        Prefix::VerbatimUNC(server, share) => {
            let mut s = OsString::from(r"\\");
            s.push(server);
            s.push(r"\");
            s.push(share);
            s.push(r"\");
            PathBuf::from(s)
        }
        _ => return abs,
    };
    // The rest starts at the root, which replaces everything but the new prefix.
    plain.push(components.as_path());
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefixes_are_removed() {
        assert_eq!(
            shell_path(Path::new(r"\\?\C:\Music\Northern Static\a.flac")),
            PathBuf::from(r"C:\Music\Northern Static\a.flac")
        );
        assert_eq!(
            shell_path(Path::new(r"\\?\d:\x.mp3")),
            PathBuf::from(r"D:\x.mp3")
        );
        assert_eq!(
            shell_path(Path::new(r"\\?\UNC\nas\müzik\Çağrı\b.mp3")),
            PathBuf::from(r"\\nas\müzik\Çağrı\b.mp3")
        );
        assert_eq!(shell_path(Path::new(r"\\?\C:\")), PathBuf::from(r"C:\"));
    }

    #[test]
    fn plain_paths_are_kept() {
        for s in [r"C:\Music\a.flac", r"\\nas\music\a.flac", r"C:\"] {
            assert_eq!(shell_path(Path::new(s)), PathBuf::from(s));
        }
    }

    #[test]
    fn relative_paths_become_absolute() {
        let p = shell_path(Path::new("a.flac"));
        assert!(p.is_absolute());
        assert!(p.ends_with("a.flac"));
    }
}
