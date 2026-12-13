//! Audio endpoints (README §8.1 "Cihaz seçimi"): the active render devices for the
//! `Playback › Output device` menu, the default device, opening a device by id, and
//! endpoint notifications ([`DeviceWatcher`], an `IMMNotificationClient`).
//!
//! Every function needs COM on the calling thread (the UI thread's OLE apartment or
//! [`super::com::ComGuard::mta`]). Nothing here opens an audio stream.
//!
//! Notifications arrive on a system thread of the MMDevice API, so the callback must be
//! `Send + Sync` and must not block (forward the event through a channel and wake the
//! UI with `PostMessageW`). Added/removed/state events are reported for every endpoint,
//! including capture devices: consumers compare ids or re-enumerate.

use windows::core::{Interface, BSTR, HRESULT, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName,
};
use windows::Win32::Media::Audio::{
    eConsole, eRender, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMEndpoint,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator,
    AUDCLNT_E_DEVICE_INVALIDATED, DEVICE_STATE, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

use super::{wide, SysError, SysResult};

/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`: no default device, or an unknown device id.
pub const E_NOTFOUND: HRESULT = HRESULT(0x8007_0490_u32 as i32);

/// An active render endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Endpoint id (stable across sessions; stored as `output.device`).
    pub id: String,
    /// Friendly name shown in menus ("Speakers (Realtek(R) Audio)").
    pub name: String,
}

/// An endpoint change reported by [`DeviceWatcher`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    /// The default render device (console role) changed; `None` = there is no
    /// default device any more.
    DefaultChanged(Option<String>),
    /// An endpoint became available (added, or its state changed to active).
    Added(String),
    /// An endpoint went away (removed, disabled, unplugged or not present).
    Removed(String),
}

/// Receives [`DeviceEvent`]s on an MMDevice API thread.
pub type DeviceCallback = Box<dyn Fn(DeviceEvent) + Send + Sync>;

fn enumerator() -> SysResult<IMMDeviceEnumerator> {
    // SAFETY: plain COM object creation; the interface is owned by the smart pointer.
    Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? })
}

/// The active render endpoints in the system's enumeration order (empty when the
/// machine has no output device).
pub fn render_devices() -> SysResult<Vec<DeviceInfo>> {
    let e = enumerator()?;
    // SAFETY: the collection is owned by a smart pointer; `n` bounds the indices.
    let list = unsafe { e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
    // SAFETY: as above.
    let n = unsafe { list.GetCount()? };
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        // SAFETY: `i < n`; the device is owned by a smart pointer.
        let Ok(dev) = (unsafe { list.Item(i) }) else {
            continue;
        };
        let Ok(id) = device_id(&dev) else {
            continue;
        };
        let name = friendly_name(&dev).unwrap_or_else(|| id.clone());
        out.push(DeviceInfo { id, name });
    }
    Ok(out)
}

/// Id of the default render endpoint (console role); `None` when there is none.
pub fn default_render_id() -> SysResult<Option<String>> {
    let e = enumerator()?;
    // SAFETY: the returned device is owned by a smart pointer.
    match unsafe { e.GetDefaultAudioEndpoint(eRender, eConsole) } {
        Ok(dev) => device_id(&dev).map(Some),
        Err(err) if err.code() == E_NOTFOUND => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Friendly name of the endpoint `id` (the id itself when the device has no name).
pub fn device_name(id: &str) -> SysResult<String> {
    let dev = open_device(Some(id))?;
    Ok(friendly_name(&dev).unwrap_or_else(|| id.to_owned()))
}

/// Opens the render endpoint `id`, or the default one (console role) for `None`.
/// Fails with [`E_NOTFOUND`] for a missing device and `AUDCLNT_E_DEVICE_INVALIDATED`
/// for one that is not active (both count as a lost device).
pub fn open_device(id: Option<&str>) -> SysResult<IMMDevice> {
    let e = enumerator()?;
    let dev = match id {
        // SAFETY: the returned device is owned by a smart pointer.
        None => unsafe { e.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map_err(|err| not_found(err, "no audio output device"))?,
        Some(id) => {
            let w = wide(id);
            // SAFETY: `w` is a NUL-terminated UTF-16 string that outlives the call.
            unsafe { e.GetDevice(PCWSTR(w.as_ptr())) }
                .map_err(|err| not_found(err, "output device not found"))?
        }
    };
    // SAFETY: valid device interface.
    let state = unsafe { dev.GetState()? };
    if state != DEVICE_STATE_ACTIVE {
        return Err(SysError::new(
            AUDCLNT_E_DEVICE_INVALIDATED.0,
            "output device not available",
        ));
    }
    if let Ok(ep) = dev.cast::<IMMEndpoint>() {
        // SAFETY: valid endpoint interface of the same object.
        if let Ok(flow) = unsafe { ep.GetDataFlow() } {
            if flow != eRender {
                return Err(SysError::new(E_NOTFOUND.0, "not an output device"));
            }
        }
    }
    Ok(dev)
}

fn not_found(err: windows::core::Error, message: &str) -> SysError {
    if err.code() == E_NOTFOUND {
        SysError::new(E_NOTFOUND.0, message)
    } else {
        err.into()
    }
}

fn device_id(dev: &IMMDevice) -> SysResult<String> {
    // SAFETY: GetId returns a CoTaskMemAlloc'd, NUL-terminated string; it is copied and
    // freed exactly once.
    unsafe {
        let p = dev.GetId()?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
        s.map_err(|_| SysError::msg("invalid device id"))
    }
}

fn friendly_name(dev: &IMMDevice) -> Option<String> {
    // SAFETY: read-only property store owned by a smart pointer.
    let store = unsafe { dev.OpenPropertyStore(STGM_READ) }.ok()?;
    for key in [PKEY_Device_FriendlyName, PKEY_Device_DeviceDesc] {
        // SAFETY: `key` outlives the call; the PROPVARIANT clears itself on drop.
        let Ok(value) = (unsafe { store.GetValue(&key) }) else {
            continue;
        };
        let text = BSTR::try_from(&value)
            .map(|b| b.to_string())
            .unwrap_or_default();
        let text = text.trim();
        if !text.is_empty() {
            return Some(text.to_owned());
        }
    }
    None
}

/// Registered endpoint notifications; unregistered on drop. Create and drop it on a
/// thread with COM initialised (normally the UI thread).
pub struct DeviceWatcher {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl DeviceWatcher {
    /// Starts forwarding endpoint changes to `callback` (see the module docs for the
    /// threading rules).
    pub fn new(callback: DeviceCallback) -> SysResult<DeviceWatcher> {
        let enumerator = enumerator()?;
        let client: IMMNotificationClient = Notifier { callback }.into();
        // SAFETY: the enumerator keeps its own reference to `client` until it is
        // unregistered in Drop.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&client)? };
        Ok(DeviceWatcher { enumerator, client })
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        // SAFETY: balanced with the registration in `new` (never called from inside a
        // notification, where unregistering is not allowed).
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.client)
        };
    }
}

#[windows::core::implement(IMMNotificationClient)]
struct Notifier {
    callback: DeviceCallback,
}

/// Copies a device id passed to a notification (`None` for a null pointer).
fn read_id(p: &PCWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the MMDevice API passes a valid NUL-terminated string for the duration
    // of the call.
    unsafe { p.to_string() }.ok()
}

// The callbacks only translate and forward: no blocking, no COM calls (README §8.1).
impl IMMNotificationClient_Impl for Notifier_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, state: DEVICE_STATE) -> windows::core::Result<()> {
        if let Some(id) = read_id(id) {
            (self.callback)(if state == DEVICE_STATE_ACTIVE {
                DeviceEvent::Added(id)
            } else {
                DeviceEvent::Removed(id)
            });
        }
        Ok(())
    }

    fn OnDeviceAdded(&self, id: &PCWSTR) -> windows::core::Result<()> {
        if let Some(id) = read_id(id) {
            (self.callback)(DeviceEvent::Added(id));
        }
        Ok(())
    }

    fn OnDeviceRemoved(&self, id: &PCWSTR) -> windows::core::Result<()> {
        if let Some(id) = read_id(id) {
            (self.callback)(DeviceEvent::Removed(id));
        }
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        id: &PCWSTR,
    ) -> windows::core::Result<()> {
        // One notification per role arrives; the console role is the one we open.
        if flow == eRender && role == eConsole {
            (self.callback)(DeviceEvent::DefaultChanged(read_id(id)));
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _id: &PCWSTR,
        _key: &PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::com::ComGuard;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eMultimedia, DEVICE_STATE_DISABLED, DEVICE_STATE_UNPLUGGED,
    };

    /// Enumeration only: no stream is opened, so nothing can be heard.
    #[test]
    fn enumerates_render_devices() {
        let _com = ComGuard::mta();
        let devices = render_devices().expect("enumerate");
        let default = default_render_id().expect("default device");
        eprintln!("render devices: {devices:?}, default: {default:?}");
        for d in &devices {
            assert!(!d.id.is_empty());
            assert!(!d.name.is_empty());
        }
        match &default {
            Some(id) => {
                assert!(devices.iter().any(|d| &d.id == id), "default is listed");
                let dev = open_device(None).expect("default device opens");
                assert_eq!(device_id(&dev).expect("id"), *id);
                assert!(!device_name(id).expect("name").is_empty());
            }
            // A machine without output devices: nothing to open.
            None => assert!(open_device(None).is_err()),
        }
        for d in &devices {
            let dev = open_device(Some(&d.id)).expect("device opens by id");
            assert_eq!(device_id(&dev).expect("id"), d.id);
        }
        let err = open_device(Some("{0.0.0.00000000}.{lorem-no-such-device}"))
            .expect_err("an unknown id fails");
        eprintln!("unknown id: {err}");
        assert_eq!(err.code, E_NOTFOUND.0);
        assert_eq!(err.message, "output device not found");
    }

    #[test]
    fn watcher_registers_and_unregisters() {
        let _com = ComGuard::mta();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let w = DeviceWatcher::new(Box::new(move |e| {
            if let Ok(mut v) = s.lock() {
                v.push(e);
            }
        }))
        .expect("register");
        drop(w);
        // Registering again after the first watcher was removed works too.
        let w = DeviceWatcher::new(Box::new(|_| {})).expect("register again");
        let w2 = DeviceWatcher::new(Box::new(|_| {})).expect("two watchers at once");
        drop(w);
        drop(w2);
    }

    /// Calls the notification interface directly (as the MMDevice API would) and checks
    /// the translation into [`DeviceEvent`]s.
    #[test]
    fn notifications_map_to_events() {
        let _com = ComGuard::mta();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let client: IMMNotificationClient = Notifier {
            callback: Box::new(move |e| s.lock().expect("events").push(e)),
        }
        .into();
        let a = wide("{0.0.0.00000000}.{a}");
        let b = wide("{0.0.0.00000000}.{b}");
        let pa = PCWSTR(a.as_ptr());
        let pb = PCWSTR(b.as_ptr());
        // SAFETY: valid interface; the id strings outlive the calls.
        unsafe {
            client
                .OnDefaultDeviceChanged(eRender, eConsole, pa)
                .expect("call");
            // Other roles and capture devices are ignored.
            client
                .OnDefaultDeviceChanged(eRender, eMultimedia, pb)
                .expect("call");
            client
                .OnDefaultDeviceChanged(eRender, eCommunications, pb)
                .expect("call");
            client
                .OnDefaultDeviceChanged(eCapture, eConsole, pb)
                .expect("call");
            client
                .OnDefaultDeviceChanged(eRender, eConsole, PCWSTR::null())
                .expect("call");
            client.OnDeviceAdded(pb).expect("call");
            client.OnDeviceRemoved(pa).expect("call");
            client
                .OnDeviceStateChanged(pa, DEVICE_STATE_ACTIVE)
                .expect("call");
            client
                .OnDeviceStateChanged(pb, DEVICE_STATE_UNPLUGGED)
                .expect("call");
            client
                .OnDeviceStateChanged(pb, DEVICE_STATE_DISABLED)
                .expect("call");
            client.OnDeviceRemoved(PCWSTR::null()).expect("call");
            client
                .OnPropertyValueChanged(pa, PKEY_Device_FriendlyName)
                .expect("call");
        }
        let a = "{0.0.0.00000000}.{a}".to_owned();
        let b = "{0.0.0.00000000}.{b}".to_owned();
        assert_eq!(
            *seen.lock().expect("events"),
            vec![
                DeviceEvent::DefaultChanged(Some(a.clone())),
                DeviceEvent::DefaultChanged(None),
                DeviceEvent::Added(b.clone()),
                DeviceEvent::Removed(a.clone()),
                DeviceEvent::Added(a),
                DeviceEvent::Removed(b.clone()),
                DeviceEvent::Removed(b),
            ]
        );
    }
}
