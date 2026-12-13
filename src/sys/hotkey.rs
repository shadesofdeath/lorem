//! System-wide hotkeys (`RegisterHotKey`, README §16). A registered hotkey
//! arrives at its owner window as `WM_HOTKEY` ([`super::window::Event::Hotkey`]
//! with the registration id).

use windows::Win32::Foundation::ERROR_HOTKEY_ALREADY_REGISTERED;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};

use super::window::WindowId;

/// `RegisterHotKey` modifier flags.
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
/// Holding the keys down does not repeat the hotkey.
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Ids an application may use (`0x0000`–`0xBFFF`).
pub const MAX_ID: i32 = 0xBFFF;

/// Why a hotkey could not be registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyError {
    /// Another program (or another registration) already owns the key combination.
    InUse,
    /// Any other failure, with the system's message.
    Failed(String),
}

/// Registers hotkey `id` (1..=[`MAX_ID`]) for `owner`; `mods` are `MOD_*` flags.
pub fn register(owner: WindowId, id: i32, mods: u32, vk: u32) -> Result<(), HotkeyError> {
    // SAFETY: plain registration for our own window; the system validates the arguments.
    let r = unsafe { RegisterHotKey(owner.hwnd(), id, HOT_KEY_MODIFIERS(mods), vk) };
    r.map_err(|e| {
        if e.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() {
            HotkeyError::InUse
        } else {
            let msg = e.message().trim().to_string();
            HotkeyError::Failed(if msg.is_empty() {
                format!("error 0x{:08X}", e.code().0 as u32)
            } else {
                msg
            })
        }
    })
}

/// Releases hotkey `id` of `owner` (ignored if it is not registered).
pub fn unregister(owner: WindowId, id: i32) {
    // SAFETY: plain unregistration; unknown ids fail cleanly.
    unsafe {
        let _ = UnregisterHotKey(owner.hwnd(), id);
    }
}
