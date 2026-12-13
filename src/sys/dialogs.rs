//! Common Item Dialogs for File › Open…, Add files…, Add folder…, Load playlist… and
//! Save playlist… (§6.1): `IFileOpenDialog` / `IFileSaveDialog`.
//!
//! Call these on the UI thread (OLE single-threaded apartment, see
//! [`super::com::OleGuard`]) from a [`super::window::defer`]red task: `Show` runs a
//! modal message loop and no event handler may be active meanwhile. Cancelling is
//! not an error.

use std::path::PathBuf;

use windows::core::{Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog, IShellItem,
    FILEOPENDIALOGOPTIONS, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
    FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONINFORMATION, MB_YESNO};

use super::window::WindowId;
use super::{path_from_wide, wide, SysError, SysResult};

/// Shows an Open dialog. `filters` are (display name, pattern list such as
/// `"*.flac;*.mp3"`); the first one is preselected. Returns the chosen files, or an
/// empty list if the user cancelled.
pub fn open_files(
    owner: Option<WindowId>,
    title: &str,
    filters: &[(&str, &str)],
    multi: bool,
) -> SysResult<Vec<PathBuf>> {
    let mut options = FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST;
    if multi {
        options |= FOS_ALLOWMULTISELECT;
    }
    // Declared before the dialog so that the strings outlive it.
    let texts = Texts::new(title, filters, "", "");
    let dlg: IFileOpenDialog = create(&FileOpenDialog)?;
    texts.apply(&dlg, options)?;
    if !show(&dlg, owner)? {
        return Ok(Vec::new());
    }
    // SAFETY: Show succeeded, so the dialog has results.
    let items = unsafe { dlg.GetResults()? };
    // SAFETY: `items` is a live shell item array.
    let count = unsafe { items.GetCount()? };
    let mut paths = Vec::with_capacity(count as usize);
    for i in 0..count {
        // SAFETY: `i` is below the item count.
        let item = unsafe { items.GetItemAt(i)? };
        paths.push(item_path(&item)?);
    }
    Ok(paths)
}

/// Shows a folder picker. `None` if the user cancelled.
pub fn pick_folder(owner: Option<WindowId>, title: &str) -> SysResult<Option<PathBuf>> {
    let texts = Texts::new(title, &[], "", "");
    let dlg: IFileOpenDialog = create(&FileOpenDialog)?;
    texts.apply(&dlg, FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
    if !show(&dlg, owner)? {
        return Ok(None);
    }
    // SAFETY: Show succeeded, so the dialog has a result.
    let item = unsafe { dlg.GetResult()? };
    item_path(&item).map(Some)
}

/// Shows a Save dialog (asks before overwriting). `default_ext` (with or without the
/// dot) is appended when the user types a name without extension; the dialog
/// switches it to the selected filter's first extension. Returns the path and the
/// 0-based index of the chosen filter, or `None` if the user cancelled.
pub fn save_file(
    owner: Option<WindowId>,
    title: &str,
    filters: &[(&str, &str)],
    default_name: &str,
    default_ext: &str,
) -> SysResult<Option<(PathBuf, usize)>> {
    let texts = Texts::new(title, filters, default_name, default_ext);
    let dlg: IFileSaveDialog = create(&FileSaveDialog)?;
    texts.apply(&dlg, FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM)?;
    if !show(&dlg, owner)? {
        return Ok(None);
    }
    // SAFETY: Show succeeded, so the dialog has a result.
    let item = unsafe { dlg.GetResult()? };
    let path = item_path(&item)?;
    // SAFETY: live dialog after a successful Show.
    let index = unsafe { dlg.GetFileTypeIndex() }.unwrap_or(1);
    Ok(Some((path, filter_index(index, filters.len()))))
}

/// Modal Yes / No question box (information icon); `true` when the user picks
/// Yes. Like the file dialogs, run it from a deferred task.
pub fn ask(owner: Option<WindowId>, title: &str, text: &str) -> bool {
    let t = wide(title);
    let x = wide(text);
    let hwnd = owner.map(|w| w.hwnd()).unwrap_or_default();
    // SAFETY: both strings are NUL-terminated and outlive the call; a NULL owner
    // is allowed.
    let answer = unsafe {
        MessageBoxW(
            hwnd,
            PCWSTR(x.as_ptr()),
            PCWSTR(t.as_ptr()),
            MB_YESNO | MB_ICONINFORMATION,
        )
    };
    answer == IDYES
}

/// UTF-16 copies of everything handed to a dialog, plus the filter specs pointing
/// into them. Must outlive the dialog it is applied to.
struct Texts {
    title: Vec<u16>,
    name: Vec<u16>,
    ext: Vec<u16>,
    /// Owns the strings the `specs` point to (the heap buffers do not move).
    _filters: Vec<(Vec<u16>, Vec<u16>)>,
    specs: Vec<COMDLG_FILTERSPEC>,
}

impl Texts {
    fn new(title: &str, filters: &[(&str, &str)], name: &str, ext: &str) -> Texts {
        let filters: Vec<(Vec<u16>, Vec<u16>)> =
            filters.iter().map(|(n, s)| (wide(n), wide(s))).collect();
        let specs = filters
            .iter()
            .map(|(n, s)| COMDLG_FILTERSPEC {
                pszName: PCWSTR(n.as_ptr()),
                pszSpec: PCWSTR(s.as_ptr()),
            })
            .collect();
        Texts {
            title: wide(title),
            name: wide(name),
            ext: wide(ext.trim_start_matches('.')),
            _filters: filters,
            specs,
        }
    }

    /// Adds `options` to the dialog's defaults and sets title, filters (first one
    /// selected), default extension and file name; empty strings are skipped.
    fn apply(&self, dlg: &IFileDialog, options: FILEOPENDIALOGOPTIONS) -> SysResult<()> {
        // A string is set when it holds more than its NUL terminator.
        let set = |s: &[u16]| s.len() > 1;
        // SAFETY: `dlg` is a live dialog; every string is NUL-terminated and owned by
        // `self`, which outlives the dialog.
        unsafe {
            let defaults = dlg.GetOptions().unwrap_or_default();
            dlg.SetOptions(defaults | options)?;
            if set(&self.title) {
                dlg.SetTitle(PCWSTR(self.title.as_ptr()))?;
            }
            if !self.specs.is_empty() {
                dlg.SetFileTypes(&self.specs)?;
                dlg.SetFileTypeIndex(1)?;
            }
            if set(&self.ext) {
                dlg.SetDefaultExtension(PCWSTR(self.ext.as_ptr()))?;
            }
            if set(&self.name) {
                dlg.SetFileName(PCWSTR(self.name.as_ptr()))?;
            }
        }
        Ok(())
    }
}

/// Creates a dialog object (in-process server).
fn create<T: Interface>(clsid: &GUID) -> SysResult<T> {
    // SAFETY: plain COM activation; fails cleanly (CO_E_NOTINITIALIZED) when COM is
    // not initialised on this thread.
    let dlg = unsafe { CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER)? };
    Ok(dlg)
}

/// Runs the modal dialog; `Ok(false)` when the user cancelled.
fn show(dlg: &IFileDialog, owner: Option<WindowId>) -> SysResult<bool> {
    let hwnd = owner.map(|w| w.hwnd()).unwrap_or_default();
    // SAFETY: modal call on the thread that created the dialog; a NULL owner is allowed.
    match unsafe { dlg.Show(hwnd) } {
        Ok(()) => Ok(true),
        Err(e) if is_cancel(e.code()) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// `Show` reports a cancelled dialog as `HRESULT_FROM_WIN32(ERROR_CANCELLED)`.
fn is_cancel(code: HRESULT) -> bool {
    code == ERROR_CANCELLED.to_hresult()
}

/// `GetFileTypeIndex` is 1-based; clamped into the filter list (0 without filters).
fn filter_index(one_based: u32, count: usize) -> usize {
    (one_based as usize)
        .saturating_sub(1)
        .min(count.saturating_sub(1))
}

/// File system path of a shell item.
fn item_path(item: &IShellItem) -> SysResult<PathBuf> {
    // SAFETY: GetDisplayName returns a CoTaskMemAlloc'ed, NUL-terminated string that is
    // copied and then freed exactly once.
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        if name.is_null() {
            return Err(SysError::msg("the selected item has no file system path"));
        }
        let path = path_from_wide(name.as_wide());
        CoTaskMemFree(Some(name.as_ptr().cast_const().cast()));
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::com::OleGuard;
    use windows::Win32::UI::Shell::FOS_NOCHANGEDIR;

    #[test]
    fn cancel_is_recognised() {
        assert!(is_cancel(HRESULT(0x800704C7_u32 as i32)));
        assert!(!is_cancel(HRESULT(0x80004005_u32 as i32))); // E_FAIL
        assert!(!is_cancel(HRESULT(0)));
    }

    #[test]
    fn filter_index_is_zero_based_and_clamped() {
        assert_eq!(filter_index(1, 3), 0);
        assert_eq!(filter_index(3, 3), 2);
        assert_eq!(filter_index(9, 3), 2);
        assert_eq!(filter_index(0, 3), 0);
        assert_eq!(filter_index(1, 0), 0);
    }

    #[test]
    fn texts_point_into_owned_strings() {
        let t = Texts::new(
            "Open",
            &[("Audio", "*.flac;*.mp3"), ("All", "*.*")],
            "",
            ".m3u8",
        );
        assert_eq!(t.specs.len(), 2);
        // SAFETY: the specs point into `t`, which is alive and NUL-terminated.
        unsafe {
            assert_eq!(t.specs[0].pszName.to_string().unwrap(), "Audio");
            assert_eq!(t.specs[0].pszSpec.to_string().unwrap(), "*.flac;*.mp3");
            assert_eq!(t.specs[1].pszSpec.to_string().unwrap(), "*.*");
        }
        assert_eq!(t.ext, wide("m3u8"));
        assert_eq!(t.name, vec![0]);
    }

    /// Creates and configures real dialog objects on an STA thread without ever
    /// calling `Show`: no window is created.
    #[test]
    fn dialogs_configure_without_showing() {
        let r = std::thread::spawn(|| -> SysResult<()> {
            let _ole = OleGuard::init();
            let texts = Texts::new("Add files", &[("Audio", "*.flac"), ("All", "*.*")], "", "");
            let open: IFileOpenDialog = create(&FileOpenDialog)?;
            texts.apply(&open, FOS_FORCEFILESYSTEM | FOS_ALLOWMULTISELECT)?;
            // SAFETY: live dialog objects, used on the thread that created them.
            unsafe {
                let o = open.GetOptions()?;
                assert_eq!(o & FOS_ALLOWMULTISELECT, FOS_ALLOWMULTISELECT);
                assert_eq!(o & FOS_FORCEFILESYSTEM, FOS_FORCEFILESYSTEM);
                // Defaults are kept (the working directory must not change).
                assert_eq!(o & FOS_NOCHANGEDIR, FOS_NOCHANGEDIR);
                assert_eq!(open.GetFileTypeIndex()?, 1);
            }

            let texts = Texts::new("", &[], "", "");
            let folder: IFileOpenDialog = create(&FileOpenDialog)?;
            texts.apply(&folder, FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            // SAFETY: live dialog object, used on the thread that created it.
            unsafe {
                assert_eq!(folder.GetOptions()? & FOS_PICKFOLDERS, FOS_PICKFOLDERS);
            }

            let filters = [("M3U8 playlist", "*.m3u8"), ("PLS playlist", "*.pls")];
            let texts = Texts::new("Save playlist", &filters, "Default.m3u8", "m3u8");
            let save: IFileSaveDialog = create(&FileSaveDialog)?;
            texts.apply(&save, FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM)?;
            // SAFETY: live dialog object, used on the thread that created it; the
            // GetFileName string is freed once, after the copy.
            unsafe {
                assert_eq!(
                    save.GetOptions()? & FOS_OVERWRITEPROMPT,
                    FOS_OVERWRITEPROMPT
                );
                let name = save.GetFileName()?;
                let s = name.to_string().unwrap_or_default();
                CoTaskMemFree(Some(name.as_ptr().cast_const().cast()));
                assert_eq!(s, "Default.m3u8");
            }
            Ok(())
        })
        .join();
        match r {
            Ok(res) => res.unwrap(),
            Err(_) => panic!("dialog thread panicked"),
        }
    }
}
