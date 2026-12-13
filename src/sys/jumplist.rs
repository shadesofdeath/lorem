//! Taskbar jump list (§16): the "Tasks" category of the process's jump list,
//! written with `ICustomDestinationList` (BeginList → AddUserTasks → CommitList).
//! Each task is an `IShellLinkW` whose title is its `PKEY_Title` property.
//!
//! [`commit`] changes what the shell shows for this application (it writes the
//! jump list file under the user's profile): `app::jumplist` calls it once per
//! normal start and never in tests or development runs.

use std::path::PathBuf;

use windows::core::{Interface, GUID, PCWSTR, PROPVARIANT};
use windows::Win32::System::Com::StructuredStorage::{PropVariantChangeType, PVCHF_DEFAULT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
};

use super::{wide, wide_os, SysResult};

/// `PKEY_Title` from propkey.h ({F29F85E0-4FF9-1068-AB91-08002B27B3D9}, 2); defined
/// here so that the large `Win32_Storage_EnhancedStorage` feature is not needed.
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
    pid: 2,
};

/// One entry of the "Tasks" category: a shortcut to `path` with `arguments`,
/// shown as `title` with the icon at (`icon_path`, `icon_index`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub title: String,
    pub path: PathBuf,
    pub arguments: String,
    pub icon_path: PathBuf,
    pub icon_index: i32,
}

/// Replaces the user tasks of this process's jump list (its default or explicit
/// AppUserModelID) with `tasks`. Needs COM on the calling thread (a
/// single-threaded apartment: the destination list is an apartment object).
pub fn commit(tasks: &[Task]) -> SysResult<()> {
    let list: ICustomDestinationList = create(&DestinationList)?;
    let mut slots = 0u32;
    // SAFETY: live object; `slots` is a valid out pointer. The returned array lists
    // destinations the user removed, which only matters for custom categories.
    let _removed: IObjectArray = unsafe { list.BeginList(&mut slots)? };
    match add_tasks(&list, tasks) {
        Ok(()) => {
            // SAFETY: a list is being built on this object.
            unsafe { list.CommitList()? };
            Ok(())
        }
        Err(e) => {
            // SAFETY: a list is being built on this object; it is abandoned.
            let _ = unsafe { list.AbortList() };
            Err(e)
        }
    }
}

fn add_tasks(list: &ICustomDestinationList, tasks: &[Task]) -> SysResult<()> {
    let collection: IObjectCollection = create(&EnumerableObjectCollection)?;
    for t in tasks {
        let link = shell_link(t)?;
        // SAFETY: both objects are live; the collection keeps its own reference.
        unsafe { collection.AddObject(&link)? };
    }
    let array: IObjectArray = collection.cast()?;
    // SAFETY: live objects; BeginList was called on `list`.
    unsafe { list.AddUserTasks(&array)? };
    Ok(())
}

/// A shell link for `task`, its title set through the link's property store.
fn shell_link(task: &Task) -> SysResult<IShellLinkW> {
    let link: IShellLinkW = create(&ShellLink)?;
    let path = wide_os(task.path.as_os_str());
    let arguments = wide(&task.arguments);
    let icon = wide_os(task.icon_path.as_os_str());
    // SAFETY: `link` is live; the strings are NUL-terminated and outlive the calls
    // (the link copies them).
    unsafe {
        link.SetPath(PCWSTR(path.as_ptr()))?;
        link.SetArguments(PCWSTR(arguments.as_ptr()))?;
        link.SetIconLocation(PCWSTR(icon.as_ptr()), task.icon_index)?;
    }
    let store: IPropertyStore = link.cast()?;
    let title = lpwstr(&task.title)?;
    // SAFETY: `store` is live; the key and the PROPVARIANT are valid for the calls
    // (SetValue copies the value).
    unsafe {
        store.SetValue(&PKEY_TITLE, &title)?;
        store.Commit()?;
    }
    Ok(link)
}

/// A `VT_LPWSTR` PROPVARIANT (what `InitPropVariantFromString` makes); freed on drop.
fn lpwstr(s: &str) -> SysResult<PROPVARIANT> {
    let bstr = PROPVARIANT::from(s);
    let mut out = PROPVARIANT::new();
    // SAFETY: both PROPVARIANTs are valid; `out` is empty and receives a newly
    // allocated copy that its Drop (PropVariantClear) frees.
    unsafe { PropVariantChangeType(&mut out, &bstr, PVCHF_DEFAULT, VT_LPWSTR)? };
    Ok(out)
}

/// Creates an in-process COM object.
fn create<T: Interface>(clsid: &GUID) -> SysResult<T> {
    // SAFETY: plain COM activation; fails cleanly when COM is not initialised.
    let object = unsafe { CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER)? };
    Ok(object)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::com::ComGuard;
    use crate::sys::{from_wide, path_from_wide};
    use windows::core::BSTR;

    /// Builds a real shell link in memory and reads it back; nothing is committed
    /// and no jump list is touched.
    #[test]
    fn links_carry_title_arguments_and_icon() {
        let r = std::thread::spawn(|| -> SysResult<()> {
            let _com = ComGuard::sta();
            let task = Task {
                title: "Open files\u{2026}".to_string(),
                path: PathBuf::from(r"C:\Program Files\Lorem\lorem.exe"),
                arguments: "/openfiles".to_string(),
                icon_path: PathBuf::from(r"C:\Program Files\Lorem\lorem.exe"),
                icon_index: 0,
            };
            let link = shell_link(&task)?;
            let store: IPropertyStore = link.cast()?;
            let mut args = [0u16; 260];
            let mut icon = [0u16; 260];
            let mut index = -1;
            // SAFETY: live objects used on the thread that created them; the
            // buffers are writable and their lengths are passed along.
            let title = unsafe {
                link.GetArguments(&mut args)?;
                link.GetIconLocation(&mut icon, &mut index)?;
                let title = store.GetValue(&PKEY_TITLE)?;
                assert_eq!(title.as_raw().Anonymous.Anonymous.vt, VT_LPWSTR.0);
                title
            };
            assert_eq!(BSTR::try_from(&title)?.to_string(), "Open files\u{2026}");
            assert_eq!(from_wide(&args), "/openfiles");
            assert_eq!(path_from_wide(&icon), task.icon_path);
            assert_eq!(index, 0);
            Ok(())
        })
        .join();
        assert!(matches!(r, Ok(Ok(()))), "{r:?}");
    }

    #[test]
    fn title_strings_are_lpwstr() {
        let v = lpwstr("Play/Pause").unwrap();
        // SAFETY: reading the type tag of an initialised PROPVARIANT.
        let vt = unsafe { v.as_raw().Anonymous.Anonymous.vt };
        assert_eq!(vt, VT_LPWSTR.0);
        assert_eq!(BSTR::try_from(&v).unwrap().to_string(), "Play/Pause");
    }
}
