//! Shell helpers: Show in Explorer (§6.4, §15), opening a folder (§17.2 Open
//! data folder), opening web pages (§14.2, §16).

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, Prefix};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::{wide, wide_os, SysError, SysResult};

/// Opens a web page in the default browser (`ShellExecuteW` "open"). Only
/// `http://` and `https://` addresses are accepted, so nothing else (files,
/// programs, other protocols) can be started through it. Call it on a thread
/// with COM initialised (the UI thread), e.g. from a deferred task.
pub fn open_url(url: &str) -> SysResult<()> {
    if !is_web_url(url) {
        return Err(SysError::msg(format!("not a web address: {url}")));
    }
    let verb = wide("open");
    let file = wide(url);
    // SAFETY: both strings are NUL-terminated and outlive the call; no owner
    // window, parameters or working folder.
    let r = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns a value greater than 32 on success, an error code otherwise.
    let code = r.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(SysError::new(code as i32, format!("cannot open {url}")))
    }
}

/// `http://` or `https://` (any case) followed by a host, with no whitespace or
/// control characters anywhere.
fn is_web_url(url: &str) -> bool {
    let scheme_len = if starts_with_ignore_case(url, "https://") {
        8
    } else if starts_with_ignore_case(url, "http://") {
        7
    } else {
        return false;
    };
    let rest = url.get(scheme_len..).unwrap_or_default();
    !rest.is_empty()
        && !rest.starts_with('/')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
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

/// Opens a folder in Explorer. Only an existing folder is opened — never a
/// file or a program. Call it on a thread with COM initialised (the UI
/// thread), e.g. from a deferred task: it may block briefly while Explorer
/// starts.
pub fn open_folder(path: &Path) -> SysResult<()> {
    let path = shell_path(path);
    if !path.is_dir() {
        return Err(SysError::msg(format!("not a folder: {}", path.display())));
    }
    let verb = wide("open");
    let file = wide_os(path.as_os_str());
    // SAFETY: both strings are NUL-terminated and outlive the call; no owner
    // window, parameters or working folder.
    let r = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns a value greater than 32 on success, an error code otherwise.
    let code = r.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(SysError::new(
            code as i32,
            format!("cannot open {}", path.display()),
        ))
    }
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
    fn only_web_addresses_are_opened() {
        for ok in [
            "https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0",
            "http://example.org",
            "HTTPS://Example.org/a?b=c#d",
            "https://www.last.fm/api/auth/?api_key=k&token=t",
            "http://example.com",
            "HTTPS://EXAMPLE.COM/x",
        ] {
            assert!(is_web_url(ok), "{ok}");
        }
        for bad in [
            "",
            "https://",
            "http:///etc/passwd",
            "file:///C:/Windows/notepad.exe",
            r"C:\Windows\notepad.exe",
            "javascript:alert(1)",
            "ftp://example.org",
            "https://exa mple.org",
            "https://example.org/\n",
            "httpx://example.org",
            " https://example.org",
            "ş",
            "ms-settings:privacy",
            "https://example.com/\nsecond",
        ] {
            assert!(!is_web_url(bad), "{bad:?}");
            // Rejected before anything is started.
            assert!(open_url(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn relative_paths_become_absolute() {
        let p = shell_path(Path::new("a.flac"));
        assert!(p.is_absolute());
        assert!(p.ends_with("a.flac"));
    }

    #[test]
    fn only_folders_are_opened() {
        // Refused before anything is started (no Explorer window in tests).
        let missing = std::env::temp_dir().join(format!("lorem-shell-none-{}", std::process::id()));
        assert!(open_folder(&missing).is_err());
        let file = std::env::temp_dir().join(format!("lorem-shell-{}.txt", std::process::id()));
        std::fs::write(&file, b"x").expect("write");
        let r = open_folder(&file);
        let _ = std::fs::remove_file(&file);
        assert!(r.is_err());
    }
}
