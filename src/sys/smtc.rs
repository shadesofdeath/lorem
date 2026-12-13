//! System Media Transport Controls (§16): the window's media session, which the
//! Windows media flyout, the lock screen and the keyboard media keys talk to.
//!
//! A thin layer over the WinRT objects: what to show is decided by
//! `app::shell_media`; this module only forwards it. Button presses and seek
//! requests arrive on a system worker thread and are handed to the callback given
//! to [`Smtc::for_window`] as [`Request`]s.

use std::sync::Arc;

use windows::core::{factory, HSTRING};
use windows::Foundation::{EventRegistrationToken, TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsDisplayUpdater,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::Streams::{
    DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference,
};
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;

use super::window::WindowId;
use super::SysResult;

/// `PlaybackStatus` of the session.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// No media (the flyout shows no session).
    Closed,
    Stopped,
    Playing,
    Paused,
}

/// Transport buttons the session reports.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Button {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
}

/// What the user asked for in the flyout, on the lock screen or with a media key.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Button(Button),
    /// Seek to this position (the flyout's timeline).
    Seek {
        ms: u64,
    },
}

/// Music metadata shown by the flyout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MusicInfo {
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
}

/// Timeline of the playing item; `end_ms == 0` hides it (streams, stopped).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Timeline {
    pub end_ms: u64,
    pub position_ms: u64,
    /// The flyout may seek (`MaxSeekTime` = end).
    pub seekable: bool,
}

/// The window's SMTC session. Dropping it removes the event handlers, closes the
/// session and disables it.
pub struct Smtc {
    controls: SystemMediaTransportControls,
    updater: SystemMediaTransportControlsDisplayUpdater,
    button_token: Option<EventRegistrationToken>,
    seek_token: Option<EventRegistrationToken>,
}

/// 100 ns units.
fn span(ms: u64) -> TimeSpan {
    TimeSpan {
        Duration: (ms.min(i64::MAX as u64 / 10_000) * 10_000) as i64,
    }
}

impl Smtc {
    /// Opens the session of the top-level window `win` with Play, Pause, Stop,
    /// Previous and Next enabled. `on_request` runs on a system thread.
    pub fn for_window(
        win: WindowId,
        on_request: impl Fn(Request) + Send + Sync + 'static,
    ) -> SysResult<Smtc> {
        let interop =
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        // SAFETY: `win` is a live top-level window owned by this thread; the call only
        // reads the handle and returns a new reference to the session object.
        let controls: SystemMediaTransportControls = unsafe { interop.GetForWindow(win.hwnd())? };
        controls.SetIsEnabled(true)?;
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsStopEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        let updater = controls.DisplayUpdater()?;
        let mut smtc = Smtc {
            controls,
            updater,
            button_token: None,
            seek_token: None,
        };
        let notify: Arc<dyn Fn(Request) + Send + Sync> = Arc::new(on_request);
        let n = Arc::clone(&notify);
        let buttons = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args.as_ref() {
                if let Some(b) = button(args.Button()?) {
                    n(Request::Button(b));
                }
            }
            Ok(())
        });
        smtc.button_token = Some(smtc.controls.ButtonPressed(&buttons)?);
        let seeks = TypedEventHandler::<
            SystemMediaTransportControls,
            PlaybackPositionChangeRequestedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args.as_ref() {
                let d = args.RequestedPlaybackPosition()?.Duration.max(0) as u64;
                notify(Request::Seek { ms: d / 10_000 });
            }
            Ok(())
        });
        // Older systems lack the seek request (ISystemMediaTransportControls2):
        // the session works without it.
        smtc.seek_token = smtc.controls.PlaybackPositionChangeRequested(&seeks).ok();
        Ok(smtc)
    }

    pub fn set_status(&self, status: Status) -> SysResult<()> {
        let s = match status {
            Status::Closed => MediaPlaybackStatus::Closed,
            Status::Stopped => MediaPlaybackStatus::Stopped,
            Status::Playing => MediaPlaybackStatus::Playing,
            Status::Paused => MediaPlaybackStatus::Paused,
        };
        Ok(self.controls.SetPlaybackStatus(s)?)
    }

    /// Shows music metadata and the cover (encoded image bytes; `None`: none).
    pub fn show(&self, info: &MusicInfo, cover: Option<&[u8]>) -> SysResult<()> {
        let u = &self.updater;
        u.SetType(MediaPlaybackType::Music)?;
        let music = u.MusicProperties()?;
        music.SetTitle(&HSTRING::from(info.title.as_str()))?;
        music.SetArtist(&HSTRING::from(info.artist.as_str()))?;
        music.SetAlbumArtist(&HSTRING::from(info.album_artist.as_str()))?;
        music.SetAlbumTitle(&HSTRING::from(info.album.as_str()))?;
        let thumb = match cover {
            Some(bytes) if !bytes.is_empty() => Some(image_stream(bytes)?),
            _ => None,
        };
        u.SetThumbnail(thumb.as_ref())?;
        Ok(u.Update()?)
    }

    /// Removes the metadata and the cover.
    pub fn clear(&self) -> SysResult<()> {
        self.updater.ClearAll()?;
        Ok(self.updater.Update()?)
    }

    pub fn set_timeline(&self, t: Timeline) -> SysResult<()> {
        let p = SystemMediaTransportControlsTimelineProperties::new()?;
        p.SetStartTime(span(0))?;
        p.SetEndTime(span(t.end_ms))?;
        p.SetPosition(span(t.position_ms.min(t.end_ms)))?;
        p.SetMinSeekTime(span(0))?;
        p.SetMaxSeekTime(span(if t.seekable { t.end_ms } else { 0 }))?;
        Ok(self.controls.UpdateTimelineProperties(&p)?)
    }

    /// Playback speed the flyout advances the position with.
    pub fn set_rate(&self, rate: f64) -> SysResult<()> {
        Ok(self.controls.SetPlaybackRate(rate)?)
    }
}

impl Drop for Smtc {
    fn drop(&mut self) {
        if let Some(t) = self.button_token.take() {
            let _ = self.controls.RemoveButtonPressed(t);
        }
        if let Some(t) = self.seek_token.take() {
            let _ = self.controls.RemovePlaybackPositionChangeRequested(t);
        }
        let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = self.clear();
        let _ = self.controls.SetIsEnabled(false);
    }
}

fn button(b: SystemMediaTransportControlsButton) -> Option<Button> {
    if b == SystemMediaTransportControlsButton::Play {
        Some(Button::Play)
    } else if b == SystemMediaTransportControlsButton::Pause {
        Some(Button::Pause)
    } else if b == SystemMediaTransportControlsButton::Stop {
        Some(Button::Stop)
    } else if b == SystemMediaTransportControlsButton::Next {
        Some(Button::Next)
    } else if b == SystemMediaTransportControlsButton::Previous {
        Some(Button::Previous)
    } else {
        None
    }
}

/// An in-memory stream holding `bytes` (the cover), positioned at its start.
fn image_stream(bytes: &[u8]) -> windows::core::Result<RandomAccessStreamReference> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    // An in-memory store completes at once; `get` only waits if it has not.
    writer.StoreAsync()?.get()?;
    // The writer would close the stream when it goes away.
    writer.DetachStream()?;
    stream.Seek(0)?;
    RandomAccessStreamReference::CreateFromStream(&stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_are_100ns_units() {
        assert_eq!(span(0).Duration, 0);
        assert_eq!(span(1).Duration, 10_000);
        assert_eq!(span(296_000).Duration, 2_960_000_000);
        // Saturates instead of overflowing.
        assert!(span(u64::MAX).Duration > 0);
    }
}
