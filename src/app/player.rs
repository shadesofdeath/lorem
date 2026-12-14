//! Connects the model's playback state with the audio engine (§8.1): starts tracks,
//! keeps the engine's gapless follow-up in step with the queue, the order mode and
//! "Stop after current", and turns engine events into model changes (gapless
//! transitions, decoder errors, end of playback, device loss).
//!
//! Without a backend (snapshots, tests of the window logic) every call is a no-op and
//! the model alone describes playback.

use super::model::{Model, PlayStatus};
use super::playback::{self, Rng};
use crate::audio::decoder::Spec;
use crate::audio::dsp::gain::{replaygain_scale, ReplayGainParams};
use crate::audio::engine::{Backend, Event, Source, TOKEN_MASK};
use crate::config::settings::ReplayGainMode;
use crate::library::track::TrackInfo;
use crate::t;

/// How long a seek target may wait for the engine before positions are trusted again.
const SEEK_HOLD_MS: u64 = 2000;
/// Engine positions farther than this from a pending seek target are stale.
const SEEK_WINDOW_MS: u64 = 1500;
/// Recently issued follow-up tokens remembered for late transitions.
const RECENT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    token: u64,
    pl: Option<usize>,
    item: Option<usize>,
    track: u32,
}

/// What the window layer has to refresh after engine events.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Another track plays (or playback stopped): title, art, cursor, everything.
    pub track_changed: bool,
    /// Length / properties / status of the playing track changed.
    pub status_changed: bool,
    /// Track properties in the store were completed (playlist rows show them).
    pub info_changed: bool,
    /// Status bar messages (`Cannot play: …`).
    pub messages: Vec<String>,
    /// Critical error for a message box (no audio device).
    pub device_error: Option<String>,
    /// The playing track came to its end — the engine went on to the next one
    /// or playback ended — rather than the user moving on (plugin events:
    /// `track_finished` instead of `track_skipped`).
    pub finished: bool,
}

pub struct Player {
    backend: Option<Box<dyn Backend>>,
    last_token: u64,
    cur: Option<Entry>,
    pending: Option<Entry>,
    recent: Vec<Entry>,
    /// Items that failed to open; automatic transitions pass over them until the user
    /// starts playback again.
    failed: Vec<(usize, usize)>,
    /// (target ms, deadline) of a seek that is not audible yet.
    seek_hold: Option<(u64, u64)>,
    device_lost: bool,
    /// The device was lost during playback (not while paused).
    lost_playing: bool,
    /// Latest stream metadata (README §14.1) of plays that are not current yet (a
    /// station prefetched for a gapless transition): applied when it starts.
    stream_meta: Vec<(u64, Option<String>, Option<String>)>,
    /// Seeks so far (plugin `state` events follow position jumps).
    seeks: u64,
    /// Stop on error (Faz 43): the follow-up could not be opened, so playback
    /// stops when the playing track ends.
    error_stop: bool,
}

/// Engine source of a track (CUE tracks are regions of their image file), without
/// gain or crossfade.
pub fn source(info: &TrackInfo) -> Source {
    Source {
        path: info.path.clone().into(),
        start_ms: info.start_ms,
        end_ms: info.end_ms,
        gain: 1.0,
        xfade_ms: 0,
    }
}

/// Album identity for Smart ReplayGain and the crossfade rule: album + album artist
/// (artist when empty), case-insensitive; untagged albums never match.
fn album_key(t: &TrackInfo) -> Option<(String, String)> {
    let album = t.album.trim();
    if album.is_empty() {
        return None;
    }
    let artist = if t.album_artist.trim().is_empty() {
        t.artist.trim()
    } else {
        t.album_artist.trim()
    };
    Some((album.to_lowercase(), artist.to_lowercase()))
}

pub fn same_album(a: &TrackInfo, b: &TrackInfo) -> bool {
    album_key(a).is_some_and(|k| Some(k) == album_key(b))
}

/// Smart mode: a playlist neighbour of the item is from the same album and the order
/// keeps album sequences together (not Shuffle).
fn album_context(m: &Model, info: &TrackInfo, pl: Option<usize>, item: Option<usize>) -> bool {
    if m.order.is_shuffle() {
        return false;
    }
    let (Some(pl), Some(i)) = (pl, item) else {
        return false;
    };
    let Some(p) = m.playlists.get(pl) else {
        return false;
    };
    [i.checked_sub(1), i.checked_add(1)]
        .into_iter()
        .flatten()
        .filter_map(|j| p.items.get(j))
        .filter_map(|t| m.store.get(*t))
        .any(|n| same_album(info, n))
}

/// ReplayGain scale of a track (README §8.1): Off · Track · Album · Smart (album gain
/// when the album plays in sequence); a missing gain/peak falls back to the other
/// kind, untagged files get the untagged preamp.
pub fn rg_scale(m: &Model, info: &TrackInfo, pl: Option<usize>, item: Option<usize>) -> f32 {
    let a = &m.audio;
    let album = match a.replaygain {
        ReplayGainMode::Off => return 1.0,
        ReplayGainMode::Track => false,
        ReplayGainMode::Album => true,
        ReplayGainMode::Smart => album_context(m, info, pl, item),
    };
    let (gain_db, peak) = if album {
        (
            info.rg_album_gain.or(info.rg_track_gain),
            info.rg_album_peak.or(info.rg_track_peak),
        )
    } else {
        (
            info.rg_track_gain.or(info.rg_album_gain),
            info.rg_track_peak.or(info.rg_album_peak),
        )
    };
    replaygain_scale(&ReplayGainParams {
        gain_db,
        peak,
        preamp_db: a.rg_preamp_db,
        untagged_preamp_db: a.rg_preamp_untagged_db,
        prevent_clipping: a.rg_prevent_clipping,
    })
}

/// Crossfade length from `from` into `to` on an automatic transition (§8.1): off for
/// streams and, unless allowed, for consecutive tracks of one album; at most half of
/// either track.
pub fn crossfade_ms(m: &Model, from: &TrackInfo, to: &TrackInfo) -> u32 {
    let a = &m.audio;
    if a.crossfade_ms == 0 || from.is_stream() || to.is_stream() {
        return 0;
    }
    if !a.crossfade_same_album && same_album(from, to) {
        return 0;
    }
    let mut ms = u64::from(a.crossfade_ms);
    for d in [from.duration_ms, to.duration_ms] {
        if d > 0 {
            ms = ms.min(d / 2);
        }
    }
    ms as u32
}

/// `Cannot play: <file> (<reason>)` (§8.1), in the interface language (§18).
pub fn cannot_play(path: &str, reason: &str) -> String {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    t!(
        "player.cannot_play",
        name = name,
        reason = reason_text(reason)
    )
}

/// A reason the decoders, the engine and the output give in English (`file not
/// found`, `corrupt data`, `shared mode`, …) in the interface language (§18).
/// Other reasons — system messages, texts already translated — stay as they are.
pub fn reason_text(reason: &str) -> &str {
    use crate::audio::asio;
    match reason {
        // Opening and reading files.
        "file not found" => t!("error.file_not_found"),
        "access denied" => t!("player.access_denied"),
        "read error" => t!("player.read_error"),
        "is a folder" => t!("player.is_folder"),
        "unexpected end of file" => t!("player.unexpected_eof"),
        // Decoders.
        "unsupported format" => t!("player.unsupported_format"),
        "corrupt data" => t!("player.corrupt_data"),
        "no audio track" => t!("player.no_audio_track"),
        "no audio data" => t!("player.no_audio_data"),
        "cannot seek" => t!("player.cannot_seek"),
        "stream changed" => t!("player.stream_changed"),
        "stream format changed" => t!("player.stream_format_changed"),
        "stream too large" => t!("player.stream_too_large"),
        "unknown sample rate" => t!("player.unknown_sample_rate"),
        "unknown channel layout" => t!("player.unknown_channel_layout"),
        "channel layout changed" => t!("player.channel_layout_changed"),
        "out of memory" => t!("player.out_of_memory"),
        // Streams (§14.1).
        "stream ended" => t!("player.stream_ended"),
        "cannot start the stream" => t!("player.cannot_start_stream"),
        "connection timed out" => t!("player.connection_timed_out"),
        "connection lost" => t!("player.connection_lost"),
        "playlist contains no stream URL" => t!("player.no_stream_url"),
        // Engine and output.
        "audio thread stopped" => t!("player.audio_thread_stopped"),
        "audio device does not respond" => t!("player.device_not_responding"),
        "no output" => t!("player.no_output"),
        // Bit-perfect verdict (§8.1, `Model::bit_perfect_text`).
        "shared mode" => t!("player.shared_mode"),
        "nothing is playing" => t!("player.nothing_playing"),
        "volume is not 0 dB" => t!("player.volume_not_0db"),
        "ReplayGain is on" => t!("player.replaygain_on"),
        "equalizer is on" => t!("player.equalizer_on"),
        "speed is not 1.00\u{d7}" => t!("player.speed_not_1"),
        "crossfade is on" => t!("player.crossfade_on"),
        "sample rate is converted" => t!("player.rate_converted"),
        "channels are remixed" => t!("player.channels_remixed"),
        "device format is narrower than the source" => t!("player.format_narrower"),
        "source is wider than 24 bits" => t!("player.source_wider"),
        // DSD (Faz 27).
        "DSD is converted to PCM" => t!("player.dsd_converted"),
        "unsupported DSD rate" => t!("player.dsd_rate"),
        // Exclusive mode refused (WASAPI).
        "device in use" => t!("player.device_in_use"),
        "not allowed for this device" => t!("player.exclusive_not_allowed"),
        "no supported format" => t!("player.no_supported_format"),
        "buffer size not supported" => t!("player.buffer_not_supported"),
        "CPU usage too high" => t!("player.cpu_too_high"),
        "audio service not running" => t!("player.audio_service"),
        "device not available" => t!("player.device_not_available"),
        "device not found" => t!("player.device_not_found"),
        "device error" => t!("player.device_error"),
        // ASIO (Faz 34).
        asio::REASON_START => t!("asio.driver_failed"),
        asio::REASON_RATE => t!("asio.rate_unsupported"),
        asio::REASON_IN_USE => t!("asio.device_in_use"),
        asio::REASON_MISSING => t!("asio.not_installed"),
        asio::REASON_FORMAT => t!("asio.unsupported_format"),
        asio::REASON_CHANNELS => t!("asio.channels_unavailable"),
        asio::REASON_TIMEOUT => t!("asio.not_responding"),
        asio::REASON_RESET => t!("asio.reset"),
        other => other,
    }
}

/// An output warning of the engine in the interface language: exclusive mode,
/// DoP or the ASIO driver refused (with the reason), the chosen device missing.
pub fn warning_text(w: &str) -> String {
    use crate::audio::{asio, dop, engine, output};
    let reason = |prefix: &str| {
        w.strip_prefix(prefix)
            .and_then(|r| r.strip_prefix(": "))
            .map(|r| reason_text(r).to_string())
    };
    if let Some(r) = reason(output::EXCLUSIVE_UNAVAILABLE) {
        t!("player.exclusive_unavailable", reason = r)
    } else if let Some(r) = reason(dop::DOP_UNAVAILABLE) {
        t!("player.dop_unavailable", reason = r)
    } else if let Some(r) = reason(asio::ASIO_UNAVAILABLE) {
        t!("asio.unavailable", reason = r)
    } else if w == engine::DEVICE_MISSING {
        t!("player.device_missing").to_string()
    } else {
        w.to_string()
    }
}

/// Why the output failed while playing, in the interface language: an ASIO
/// driver's reason after `ASIO: ` (Faz 34), other reasons as [`reason_text`].
pub fn output_failure_text(reason: &str) -> String {
    use crate::audio::asio;
    match reason
        .strip_prefix(asio::ASIO_UNAVAILABLE)
        .and_then(|r| r.strip_prefix(": "))
    {
        Some(r) => format!("ASIO: {}", reason_text(r)),
        None => reason_text(reason).to_string(),
    }
}

impl Player {
    pub fn new(backend: Option<Box<dyn Backend>>) -> Player {
        Player {
            backend,
            last_token: 0,
            cur: None,
            pending: None,
            recent: Vec::new(),
            failed: Vec::new(),
            seek_hold: None,
            device_lost: false,
            lost_playing: false,
            stream_meta: Vec::new(),
            seeks: 0,
            error_stop: false,
        }
    }

    /// Number of seeks of the playing track so far: a plugin `state` event
    /// follows each change.
    pub fn seeks(&self) -> u64 {
        self.seeks
    }

    /// Playback was paused because the device went away while it played: a new
    /// device continues it (§8.1).
    pub fn lost_while_playing(&self) -> bool {
        self.device_lost && self.lost_playing
    }

    /// Switches the output (device, exclusive mode, buffer): the open device closes and
    /// a loaded track goes on on the new one from its position, playing or paused.
    pub fn set_output(&mut self, kind: crate::audio::output::OutputKind, m: &Model, rng: &mut Rng) {
        if let Some(b) = self.backend.as_mut() {
            b.set_output(kind);
        }
        if self.cur.is_some() && m.now.is_some() && m.status != PlayStatus::Stopped {
            self.start_now(m, rng);
        }
    }

    pub fn has_backend(&self) -> bool {
        self.backend.is_some()
    }

    /// The engine's copy of what reaches the device (Faz 32, visualization panels).
    pub fn tap(&self) -> Option<std::sync::Arc<crate::audio::tap::Tap>> {
        self.backend.as_ref().and_then(|b| b.tap())
    }

    /// DSD playback (Faz 27): tracks opened from now on; a following
    /// [`Player::set_output`] restarts a loaded track with it.
    pub fn set_dsd_output(&mut self, mode: crate::audio::dop::DsdOutput) {
        if let Some(b) = self.backend.as_mut() {
            b.set_dsd_output(mode);
        }
    }

    /// How the audible track reaches the device when it is a DSD file.
    pub fn dsd_path(&self) -> Option<crate::audio::dop::DsdPath> {
        let token = self.cur?.token;
        self.backend.as_ref()?.dsd_path(token)
    }

    /// Identity of the current play: changes whenever playback (re)starts or
    /// moves to another track (play counts use it).
    pub fn serial(&self) -> u64 {
        self.cur.map(|c| c.token).unwrap_or(0)
    }

    fn token(&mut self) -> u64 {
        self.last_token += 1;
        if self.last_token & TOKEN_MASK == 0 {
            self.last_token += 1;
        }
        self.last_token
    }

    /// Starts the model's playing track from its position (paused if the model is).
    pub fn start(&mut self, m: &Model, rng: &mut Rng) {
        self.failed.clear();
        self.error_stop = false;
        self.start_now(m, rng);
    }

    fn start_now(&mut self, m: &Model, rng: &mut Rng) {
        let Some(n) = m.now.as_ref() else {
            self.stop();
            return;
        };
        let token = self.token();
        self.cur = Some(Entry {
            token,
            pl: n.playlist,
            item: n.item,
            track: n.track,
        });
        self.pending = None;
        self.recent.clear();
        self.seek_hold = None;
        self.device_lost = false;
        self.lost_playing = false;
        let paused = m.status == PlayStatus::Paused;
        let mut src = source(&n.info);
        src.gain = rg_scale(m, &n.info, n.playlist, n.item);
        if let Some(b) = self.backend.as_mut() {
            b.set_volume_db(m.engine_volume_db());
            b.play(token, src, n.position_ms, paused);
            // The same play again (new device, output settings): its A-B loop
            // goes on (Faz 43).
            if let Some(span) = m.ab_span() {
                b.set_loop(token, Some(span));
            }
        }
        self.refresh_next(m, rng);
    }

    /// The model's A-B loop (Faz 43) for the engine: repeated, changed or ended.
    pub fn set_loop(&mut self, m: &Model) {
        let (Some(cur), Some(b)) = (self.cur, self.backend.as_mut()) else {
            return;
        };
        b.set_loop(cur.token, m.ab_span());
    }

    /// Follows the model's playing ⇄ paused state.
    pub fn pause(&mut self, m: &Model, rng: &mut Rng) {
        let paused = m.status == PlayStatus::Paused;
        if !paused && (self.device_lost || self.cur.is_none()) {
            // The device went away (or nothing was started): open it again here.
            self.start_now(m, rng);
            return;
        }
        if let Some(b) = self.backend.as_mut() {
            b.pause(paused);
        }
    }

    pub fn stop(&mut self) {
        self.cur = None;
        self.error_stop = false;
        self.pending = None;
        self.recent.clear();
        self.seek_hold = None;
        if let Some(b) = self.backend.as_mut() {
            b.stop();
        }
    }

    /// Moves playback to the model's position; a seek out of the A-B loop ends
    /// it (Faz 43), one inside it keeps it.
    pub fn seek(&mut self, m: &mut Model, now_ms: u64) {
        let (Some(cur), Some(pos)) = (self.cur, m.now.as_ref().map(|n| n.position_ms)) else {
            return;
        };
        let unloop = super::playmodes::seek_out_of_loop(m, pos);
        let Some(n) = m.now.as_ref() else {
            return;
        };
        self.seeks += 1;
        self.seek_hold = Some((n.position_ms, now_ms + SEEK_HOLD_MS));
        let mut src = source(&n.info);
        src.gain = rg_scale(m, &n.info, n.playlist, n.item);
        if let Some(b) = self.backend.as_mut() {
            if unloop {
                b.set_loop(cur.token, None);
            }
            b.seek(cur.token, src, n.position_ms);
        }
    }

    pub fn set_volume(&mut self, db: f32) {
        if let Some(b) = self.backend.as_mut() {
            b.set_volume_db(db);
        }
    }

    /// Equalizer, speed and fade settings for the engine.
    pub fn set_dsp(&mut self, dsp: crate::audio::engine::Dsp) {
        if let Some(b) = self.backend.as_mut() {
            b.set_dsp(dsp);
        }
    }

    /// ReplayGain / crossfade settings or tags changed: the playing track gets its new
    /// gain and the follow-up is prepared again with its own.
    pub fn refresh_audio(&mut self, m: &Model, rng: &mut Rng) {
        let (Some(cur), Some(n)) = (self.cur, m.now.as_ref()) else {
            return;
        };
        let gain = rg_scale(m, &n.info, n.playlist, n.item);
        let dropped = self.pending.take().is_some();
        if let Some(b) = self.backend.as_mut() {
            b.set_gain(cur.token, gain);
            if dropped {
                b.set_next(None);
            }
        }
        self.refresh_next(m, rng);
    }

    /// The follow-up the engine should continue with gaplessly: none when a stop
    /// mode ends playback with the playing track (Faz 43: album, queue, error).
    fn want_next(&self, m: &Model, rng: &mut Rng) -> Option<(usize, usize, u32)> {
        if m.stop_after_current || m.sleep.after_track || self.error_stop {
            return None;
        }
        let next = self.next_pick(m, rng)?;
        (!super::playmodes::stops_before(m, (next.0, next.1))).then_some(next)
    }

    /// What follows the playing track by queue and order.
    fn next_pick(&self, m: &Model, rng: &mut Rng) -> Option<(usize, usize, u32)> {
        // A shuffle pick stays while it is valid (no reshuffle on every refresh).
        if m.order.is_shuffle() && m.queue.is_empty() {
            if let Some(Entry {
                pl: Some(pl),
                item: Some(i),
                track,
                ..
            }) = self.pending
            {
                let exists = m.playlists.get(pl).and_then(|p| p.items.get(i)) == Some(&track);
                let other = playback::playing(m).is_some_and(|(cp, ci)| cp == pl && ci != i);
                if exists && other && !self.failed.contains(&(pl, i)) {
                    return Some((pl, i, track));
                }
            }
        }
        let (pl, i) = playback::auto_next_target(m, rng, &self.failed)?;
        let track = *m.playlists.get(pl)?.items.get(i)?;
        Some((pl, i, track))
    }

    /// Track of the prepared gapless follow-up.
    pub fn next_track(&self) -> Option<u32> {
        self.pending.map(|p| p.track)
    }

    /// Recomputes the gapless follow-up after the model changed (queue, order mode,
    /// stop after current, playlist edits).
    pub fn refresh_next(&mut self, m: &Model, rng: &mut Rng) {
        if self.cur.is_none() || m.status == PlayStatus::Stopped {
            return;
        }
        let want = self.want_next(m, rng);
        let have = self.pending.map(|p| (p.pl, p.item, p.track));
        match want {
            Some((pl, i, track)) if have == Some((Some(pl), Some(i), track)) => {}
            Some((pl, i, track)) => {
                let Some(info) = m.store.get(track) else {
                    return;
                };
                let mut src = source(info);
                src.gain = rg_scale(m, info, Some(pl), Some(i));
                if let Some(now) = m.now.as_ref() {
                    src.xfade_ms = crossfade_ms(m, &now.info, info);
                }
                let token = self.token();
                let e = Entry {
                    token,
                    pl: Some(pl),
                    item: Some(i),
                    track,
                };
                self.pending = Some(e);
                self.recent.push(e);
                if self.recent.len() > RECENT {
                    self.recent.remove(0);
                }
                if let Some(b) = self.backend.as_mut() {
                    b.set_next(Some((token, src)));
                }
            }
            None => {
                if self.pending.take().is_some() {
                    if let Some(b) = self.backend.as_mut() {
                        b.set_next(None);
                    }
                }
            }
        }
    }

    /// Files of the prepared follow-up changed on disk (tags written): the engine
    /// drops what it may have opened and prepares the track again.
    pub fn reload_next(&mut self, paths: &[String], m: &Model, rng: &mut Rng) {
        let Some(p) = self.pending else {
            return;
        };
        let changed = m
            .store
            .get(p.track)
            .is_some_and(|t| paths.iter().any(|x| x.eq_ignore_ascii_case(&t.path)));
        if !changed {
            return;
        }
        self.pending = None;
        if let Some(b) = self.backend.as_mut() {
            b.set_next(None);
        }
        self.refresh_next(m, rng);
    }

    /// Handles everything the engine reported since the last call.
    pub fn poll(&mut self, m: &mut Model, rng: &mut Rng) -> Outcome {
        let mut out = Outcome::default();
        let events = match self.backend.as_mut() {
            Some(b) => b.poll(),
            None => return out,
        };
        for e in events {
            self.event(e, m, rng, &mut out);
        }
        out
    }

    fn known(&self, token: u64) -> Option<Entry> {
        self.cur
            .iter()
            .chain(self.recent.iter())
            .find(|e| e.token == token)
            .copied()
    }

    fn event(&mut self, e: Event, m: &mut Model, rng: &mut Rng, out: &mut Outcome) {
        match e {
            Event::Opened {
                token,
                spec,
                duration_ms,
            } => {
                if let Some(entry) = self.known(token) {
                    out.info_changed |= fill_info(m, entry.track, &spec, duration_ms);
                    out.status_changed = true;
                }
            }
            Event::Error { token, reason } => self.failed_to_open(token, &reason, m, rng, out),
            Event::TrackChanged { token } => {
                if self.cur.is_some_and(|c| c.token == token) {
                    return;
                }
                let Some(entry) = self.recent.iter().find(|e| e.token == token).copied() else {
                    return;
                };
                // The engine continued gaplessly: the model follows.
                let status = m.status;
                let moved = match (entry.pl, entry.item) {
                    (Some(pl), Some(i))
                        if m.playlists.get(pl).and_then(|p| p.items.get(i))
                            == Some(&entry.track) =>
                    {
                        playback::play_item(m, pl, i)
                    }
                    _ => false,
                };
                if !moved {
                    set_detached(m, entry.track);
                }
                if status != PlayStatus::Stopped {
                    m.status = status;
                }
                self.cur = Some(entry);
                self.pending = None;
                self.recent.retain(|e| e.token > token);
                self.seek_hold = None;
                self.apply_stream_meta(token, m, out);
                self.stream_meta.retain(|(t, ..)| *t > token);
                self.refresh_next(m, rng);
                out.track_changed = true;
                out.finished = true;
            }
            Event::Ended { token } => {
                if !self.cur.is_some_and(|c| c.token == token) {
                    return;
                }
                self.track_ended(m, rng, out, false);
                out.finished = true;
            }
            Event::DeviceError { reason } => {
                out.device_error = Some(reason);
                self.lost_playing = m.status == PlayStatus::Playing;
                if m.status == PlayStatus::Playing {
                    m.status = PlayStatus::Paused;
                }
                self.device_lost = true;
                out.track_changed = true;
            }
            Event::Output { device, warning } => {
                if m.device != Some(device) {
                    m.device = Some(device);
                    out.status_changed = true;
                }
                out.messages.extend(warning.map(|w| warning_text(&w)));
            }
            Event::Stream { token, name, title } => {
                let Some(entry) = self.known(token) else {
                    return;
                };
                if self.cur.is_some_and(|c| c.token == token) {
                    let (shown, item) =
                        m.set_stream_meta(entry.track, name.as_deref(), title.as_deref());
                    out.info_changed |= item;
                    out.status_changed |= shown || item;
                } else {
                    self.stream_meta.retain(|(t, ..)| *t != token);
                    self.stream_meta.push((token, name, title));
                    let keep = self.stream_meta.len().saturating_sub(4);
                    self.stream_meta.drain(..keep);
                }
            }
        }
    }

    /// The playing track is over (its end, or the end of its `intro`): the one
    /// a track end picks starts, or a stop mode ends playback.
    fn track_ended(&mut self, m: &mut Model, rng: &mut Rng, out: &mut Outcome, intro: bool) {
        let stop_after = m.stop_after_current || m.sleep.after_track;
        // It switches itself off unless Preferences keeps it on (§17.2).
        if !m.keep_stop_after_current {
            m.stop_after_current = false;
        }
        // Sleep timer › End of current track: once.
        if m.sleep.after_track {
            m.sleep.after_track = false;
            out.messages
                .push(crate::t!("main.sleep_stopped").to_string());
        }
        let late = if stop_after {
            None
        } else if intro {
            self.intro_next(m, rng)
        } else {
            self.want_next(m, rng)
        };
        match late {
            // A follow-up appeared after the engine had finished (queue edit), or
            // intro scan moves on.
            Some((pl, i, _)) if playback::play_item(m, pl, i) => self.start_now(m, rng),
            _ => {
                // Stop after › Current album / End of queue: once (Faz 43).
                super::playmodes::stopped_at_track_end(m);
                playback::stop(m);
                self.stop();
            }
        }
        out.track_changed = true;
    }

    /// Intro scan (Faz 43): the playing track has played its intro; the one its
    /// end would pick starts now (Repeat track moves on too, or the scan would
    /// stay on one intro). A skip, not a finished track.
    pub fn end_intro(&mut self, m: &mut Model, rng: &mut Rng) -> Outcome {
        let mut out = Outcome::default();
        if self.cur.is_some() {
            self.track_ended(m, rng, &mut out, true);
        }
        out
    }

    /// What intro scan plays next: what a track end would, Repeat track read
    /// as Default.
    fn intro_next(&self, m: &mut Model, rng: &mut Rng) -> Option<(usize, usize, u32)> {
        use crate::app::model::Order;
        let order = m.order;
        if order == Order::RepeatTrack {
            m.order = Order::Default;
        }
        let next = self.want_next(m, rng);
        m.order = order;
        next
    }

    /// Metadata a stream reported before it became the current play.
    fn apply_stream_meta(&mut self, token: u64, m: &mut Model, out: &mut Outcome) {
        let Some(i) = self.stream_meta.iter().position(|(t, ..)| *t == token) else {
            return;
        };
        let (_, name, title) = self.stream_meta.remove(i);
        if let Some(entry) = self.known(token) {
            let (shown, item) = m.set_stream_meta(entry.track, name.as_deref(), title.as_deref());
            out.info_changed |= item;
            out.status_changed |= shown || item;
        }
    }

    fn failed_to_open(
        &mut self,
        token: u64,
        reason: &str,
        m: &mut Model,
        rng: &mut Rng,
        out: &mut Outcome,
    ) {
        let path = |m: &Model, track: u32| {
            m.store
                .get(track)
                .map(|t| t.path.clone())
                .unwrap_or_default()
        };
        if let Some(p) = self.pending.filter(|p| p.token == token) {
            // The follow-up cannot be opened: name another one (or let the engine
            // end; Stop on error ends playback with the playing track, Faz 43).
            out.messages.push(cannot_play(&path(m, p.track), reason));
            if let (Some(pl), Some(i)) = (p.pl, p.item) {
                self.failed.push((pl, i));
            }
            self.pending = None;
            self.error_stop |= m.extras.stop_on_error;
            self.refresh_next(m, rng);
            if self.pending.is_none() {
                if let Some(b) = self.backend.as_mut() {
                    b.set_next(None);
                }
            }
            return;
        }
        let Some(c) = self.cur.filter(|c| c.token == token) else {
            return;
        };
        // The track the user started cannot be opened: skip to the next one
        // (Stop on error stops, Faz 43).
        out.messages.push(cannot_play(&path(m, c.track), reason));
        if let (Some(pl), Some(i)) = (c.pl, c.item) {
            self.failed.push((pl, i));
        }
        self.cur = None;
        let status = m.status;
        let next = if m.extras.stop_on_error {
            out.messages
                .push(crate::t!("modes.stopped_on_error").to_string());
            None
        } else {
            playback::auto_next_target(m, rng, &self.failed)
        };
        match next {
            Some((pl, i)) if playback::play_item(m, pl, i) => {
                m.status = status;
                self.start_now(m, rng);
            }
            _ => {
                playback::stop(m);
                self.stop();
            }
        }
        out.track_changed = true;
    }

    /// Item indices of playlist `pl` changed (`map[old] = new`, `None` = removed).
    pub fn remap_items(&mut self, pl: usize, map: &[Option<usize>]) {
        let f = |i: usize| map.get(i).copied().flatten();
        let fix = |e: &mut Entry| {
            if e.pl == Some(pl) {
                e.item = e.item.and_then(f);
            }
        };
        self.cur.iter_mut().for_each(fix);
        self.pending.iter_mut().for_each(fix);
        self.recent.iter_mut().for_each(fix);
        self.failed = self
            .failed
            .iter()
            .filter_map(|&(p, i)| {
                if p == pl {
                    f(i).map(|j| (p, j))
                } else {
                    Some((p, i))
                }
            })
            .collect();
    }

    /// Playlists moved or closed (`map[old] = new`, `None` = closed).
    pub fn remap_playlists(&mut self, map: &[Option<usize>]) {
        let f = |i: usize| map.get(i).copied().flatten();
        let fix = |e: &mut Entry| {
            if let Some(p) = e.pl {
                e.pl = f(p);
                if e.pl.is_none() {
                    e.item = None;
                }
            }
        };
        self.cur.iter_mut().for_each(fix);
        self.pending.iter_mut().for_each(fix);
        self.recent.iter_mut().for_each(fix);
        self.failed = self
            .failed
            .iter()
            .filter_map(|&(p, i)| f(p).map(|q| (q, i)))
            .collect();
    }

    /// Applies the engine position to the model; true when the shown second changed.
    pub fn tick(&mut self, m: &mut Model, now_ms: u64) -> bool {
        let (Some(b), Some(cur)) = (self.backend.as_ref(), self.cur) else {
            return false;
        };
        let (tok, ms) = b.position();
        if tok != cur.token & TOKEN_MASK {
            return false;
        }
        if let Some((target, deadline)) = self.seek_hold {
            if ms.abs_diff(target) > SEEK_WINDOW_MS && now_ms < deadline {
                return false;
            }
            self.seek_hold = None;
        }
        let Some(n) = m.now.as_mut() else {
            return false;
        };
        let ms = if n.duration_ms > 0 {
            ms.min(n.duration_ms)
        } else {
            ms
        };
        let changed = n.position_ms / 1000 != ms / 1000;
        n.position_ms = ms;
        changed
    }
}

/// The playing track is no longer at its playlist position (edited meanwhile).
fn set_detached(m: &mut Model, track: u32) {
    let Some(info) = m.store.get(track).cloned() else {
        return;
    };
    m.starts += 1;
    m.now = Some(super::model::NowPlaying {
        playlist: None,
        item: None,
        track,
        duration_ms: info.duration_ms,
        info,
        position_ms: 0,
        stream_title: None,
    });
}

/// Completes missing technical properties from what the decoder reported.
fn fill_info(m: &mut Model, track: u32, spec: &Spec, duration_ms: Option<u64>) -> bool {
    let Some(info) = m.store.get(track) else {
        return false;
    };
    let missing = info.codec.is_empty()
        || info.samplerate == 0
        || info.channels == 0
        || (info.duration_ms == 0 && duration_ms.is_some());
    if !missing {
        return false;
    }
    let mut t = (**info).clone();
    if t.codec.is_empty() {
        t.codec = spec.codec.clone();
        t.lossless = spec.lossless;
    }
    if t.samplerate == 0 {
        t.samplerate = spec.rate;
    }
    if t.channels == 0 {
        t.channels = spec.channels;
    }
    if t.bits == 0 && spec.lossless {
        t.bits = spec.bits;
    }
    if t.bitrate == 0 {
        t.bitrate = spec.bitrate_kbps;
    }
    if t.duration_ms == 0 {
        t.duration_ms = duration_ms.unwrap_or(0);
    }
    let id = m.store.upsert(t);
    let Some(arc) = m.store.get(id).cloned() else {
        return false;
    };
    if let Some(n) = m.now.as_mut().filter(|n| n.track == id) {
        if n.duration_ms == 0 {
            n.duration_ms = arc.duration_ms;
        }
        n.info = arc;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::Order;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn output_warnings_are_translated() {
        use crate::i18n::{text_in, Lang};
        // The tests run in English (the process language is shared); the
        // Turkish table has the same keys.
        assert_eq!(
            warning_text("Exclusive mode unavailable: device in use"),
            "Exclusive mode unavailable: device in use"
        );
        assert_eq!(
            warning_text("DoP unavailable: unsupported DSD rate"),
            "DoP unavailable: unsupported DSD rate"
        );
        assert_eq!(
            warning_text(crate::audio::engine::DEVICE_MISSING),
            crate::audio::engine::DEVICE_MISSING
        );
        // Unknown reasons and texts pass through.
        assert_eq!(
            warning_text("DoP unavailable: something new"),
            "DoP unavailable: something new"
        );
        assert_eq!(warning_text("Something else"), "Something else");
        // ASIO (Faz 34): the driver's failure and the default device instead.
        assert_eq!(
            warning_text("ASIO unavailable: sample rate not supported"),
            "ASIO unavailable (sample rate not supported): playing on the default device"
        );
        assert_eq!(
            reason_text(crate::audio::asio::REASON_IN_USE),
            "device in use by another program"
        );
        assert_eq!(
            output_failure_text("ASIO unavailable: driver requested a reset"),
            "ASIO: driver requested a reset"
        );
        assert_eq!(output_failure_text("device error"), "device error");
        for key in [
            "player.exclusive_unavailable",
            "player.dop_unavailable",
            "player.device_missing",
            "player.device_in_use",
            "player.dsd_converted",
            "asio.unavailable",
            "asio.driver_failed",
            "asio.rate_unsupported",
            "asio.device_in_use",
        ] {
            assert_ne!(text_in(Lang::Tr, key), text_in(Lang::En, key), "{key}");
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Play(u64, String, u64, bool),
        Next(Option<(u64, String)>),
        Seek(u64, u64),
        Pause(bool),
        Stop,
        Loop(u64, Option<(u64, u64)>),
    }

    #[derive(Default)]
    struct Log {
        calls: Vec<Call>,
        events: Vec<Event>,
        position: (u64, u64),
    }

    struct Fake(Rc<RefCell<Log>>);

    fn name(s: &Source) -> String {
        s.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    impl Backend for Fake {
        fn play(&mut self, token: u64, src: Source, start_ms: u64, paused: bool) {
            let c = Call::Play(token, name(&src), start_ms, paused);
            self.0.borrow_mut().calls.push(c);
        }
        fn set_next(&mut self, next: Option<(u64, Source)>) {
            let c = Call::Next(next.map(|(t, s)| (t, name(&s))));
            self.0.borrow_mut().calls.push(c);
        }
        fn seek(&mut self, token: u64, _src: Source, ms: u64) {
            self.0.borrow_mut().calls.push(Call::Seek(token, ms));
        }
        fn pause(&mut self, paused: bool) {
            self.0.borrow_mut().calls.push(Call::Pause(paused));
        }
        fn stop(&mut self) {
            self.0.borrow_mut().calls.push(Call::Stop);
        }
        fn set_volume_db(&mut self, _db: f32) {}
        fn position(&self) -> (u64, u64) {
            self.0.borrow().position
        }
        fn set_loop(&mut self, token: u64, span: Option<(u64, u64)>) {
            self.0.borrow_mut().calls.push(Call::Loop(token, span));
        }
        fn poll(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.0.borrow_mut().events)
        }
    }

    fn setup() -> (Player, Rc<RefCell<Log>>, Model, Rng) {
        let log = Rc::new(RefCell::new(Log::default()));
        let p = Player::new(Some(Box::new(Fake(Rc::clone(&log)))));
        let m = Model::demo(PlayStatus::Stopped);
        (p, log, m, Rng::new(5))
    }

    fn file_of(m: &Model, i: usize) -> String {
        let id = m.playlists[0].items[i];
        let path = m.store.get(id).map(|t| t.path.clone()).unwrap_or_default();
        path.rsplit(['\\', '/']).next().unwrap_or("").to_string()
    }

    fn take(log: &Rc<RefCell<Log>>) -> Vec<Call> {
        std::mem::take(&mut log.borrow_mut().calls)
    }

    fn item(m: &Model) -> Option<usize> {
        m.now.as_ref().and_then(|n| n.item)
    }

    fn track(path: &str, album: &str, gains: Option<(f32, f32, f32, f32)>) -> TrackInfo {
        let mut t = TrackInfo {
            path: path.into(),
            album: album.into(),
            artist: "Artist".into(),
            duration_ms: 200_000,
            ..Default::default()
        };
        if let Some((tg, tp, ag, ap)) = gains {
            t.rg_track_gain = Some(tg);
            t.rg_track_peak = Some(tp);
            t.rg_album_gain = Some(ag);
            t.rg_album_peak = Some(ap);
        }
        t
    }

    /// Playlist 0: two tracks of album X, then one of album Y.
    fn rg_model() -> (Model, [u32; 3]) {
        let mut m = Model::new();
        let a = m
            .store
            .upsert(track("C:\\m\\a.flac", "X", Some((-6.0, 0.5, -8.0, 0.9))));
        let b = m
            .store
            .upsert(track("C:\\m\\b.flac", "X", Some((-4.0, 0.6, -8.0, 0.9))));
        let c = m.store.upsert(track("C:\\m\\c.flac", "Y", None));
        m.playlists[0].insert(0, &[a, b, c]);
        (m, [a, b, c])
    }

    fn db(scale: f32) -> f32 {
        (20.0 * scale.log10() * 100.0).round() / 100.0
    }

    #[test]
    fn replaygain_modes_pick_track_or_album_gain() {
        let (mut m, [a, _, c]) = rg_model();
        let info = |m: &Model, id: u32| m.store.get(id).cloned().expect("track");
        let ta = info(&m, a);
        let tc = info(&m, c);
        m.audio.rg_prevent_clipping = false;
        m.audio.replaygain = ReplayGainMode::Off;
        assert_eq!(rg_scale(&m, &ta, Some(0), Some(0)), 1.0);
        m.audio.replaygain = ReplayGainMode::Track;
        assert_eq!(db(rg_scale(&m, &ta, Some(0), Some(0))), -6.0);
        m.audio.replaygain = ReplayGainMode::Album;
        assert_eq!(db(rg_scale(&m, &ta, Some(0), Some(0))), -8.0);
        // Smart: album gain while the album plays in sequence…
        m.audio.replaygain = ReplayGainMode::Smart;
        assert_eq!(db(rg_scale(&m, &ta, Some(0), Some(0))), -8.0);
        // … track gain alone in the list, in Shuffle or outside a playlist.
        assert_eq!(db(rg_scale(&m, &ta, None, None)), -6.0);
        m.order = Order::Shuffle;
        assert_eq!(db(rg_scale(&m, &ta, Some(0), Some(0))), -6.0);
        m.order = Order::Default;
        // Untagged: only the untagged preamp; the tagged preamp adds to the gain.
        m.audio.rg_preamp_untagged_db = -3.0;
        m.audio.rg_preamp_db = 2.0;
        assert_eq!(db(rg_scale(&m, &tc, Some(0), Some(2))), -3.0);
        assert_eq!(db(rg_scale(&m, &ta, Some(0), Some(0))), -6.0);
        // Clipping prevention limits the scale to 1 / peak.
        m.audio.rg_preamp_db = 15.0;
        m.audio.rg_prevent_clipping = true;
        let s = rg_scale(&m, &ta, Some(0), Some(0));
        assert!((s - 1.0 / 0.9).abs() < 1e-5, "{s}");
    }

    #[test]
    fn crossfade_skips_album_sequences_streams_and_short_tracks() {
        let (mut m, [a, b, c]) = rg_model();
        let info = |m: &Model, id: u32| m.store.get(id).cloned().expect("track");
        let (ta, tb, tc) = (info(&m, a), info(&m, b), info(&m, c));
        assert_eq!(crossfade_ms(&m, &ta, &tc), 0, "off by default");
        m.audio.crossfade_ms = 4000;
        assert_eq!(crossfade_ms(&m, &tb, &tc), 4000);
        assert_eq!(crossfade_ms(&m, &ta, &tb), 0, "same album stays gapless");
        m.audio.crossfade_same_album = true;
        assert_eq!(crossfade_ms(&m, &ta, &tb), 4000);
        let mut radio = (*tc).clone();
        radio.path = "http://radio.example/stream".into();
        assert_eq!(crossfade_ms(&m, &ta, &radio), 0);
        let mut short = (*tc).clone();
        short.duration_ms = 3000;
        assert_eq!(crossfade_ms(&m, &ta, &short), 1500, "at most half a track");
    }

    #[test]
    fn follow_up_carries_gain_and_crossfade() {
        struct Rec(Rc<RefCell<Vec<(u64, f32, u32)>>>);
        impl Backend for Rec {
            fn play(&mut self, token: u64, src: Source, _: u64, _: bool) {
                self.0.borrow_mut().push((token, src.gain, src.xfade_ms));
            }
            fn set_next(&mut self, next: Option<(u64, Source)>) {
                if let Some((t, s)) = next {
                    self.0.borrow_mut().push((t, s.gain, s.xfade_ms));
                }
            }
            fn seek(&mut self, _: u64, _: Source, _: u64) {}
            fn pause(&mut self, _: bool) {}
            fn stop(&mut self) {}
            fn set_volume_db(&mut self, _: f32) {}
            fn position(&self) -> (u64, u64) {
                (0, 0)
            }
            fn poll(&mut self) -> Vec<Event> {
                Vec::new()
            }
            fn set_gain(&mut self, token: u64, gain: f32) {
                self.0.borrow_mut().push((token, gain, u32::MAX));
            }
        }
        let (mut m, _) = rg_model();
        m.audio.replaygain = ReplayGainMode::Track;
        m.audio.rg_prevent_clipping = false;
        m.audio.crossfade_ms = 2000;
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut p = Player::new(Some(Box::new(Rec(Rc::clone(&log)))));
        let mut rng = Rng::new(1);
        playback::play_item(&mut m, 0, 1);
        p.start(&m, &mut rng);
        let calls = log.borrow().clone();
        // b (album X, −4 dB) plays; c (album Y, untagged) follows with a crossfade.
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(db(calls[0].1), -4.0);
        assert_eq!(calls[0].2, 0);
        assert_eq!((calls[1].1, calls[1].2), (1.0, 2000));
        // New settings: the playing track gets its gain, the follow-up is prepared again.
        log.borrow_mut().clear();
        m.audio.replaygain = ReplayGainMode::Album;
        m.audio.crossfade_ms = 0;
        p.refresh_audio(&m, &mut rng);
        let calls = log.borrow().clone();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!((db(calls[0].1), calls[0].2), (-8.0, u32::MAX));
        assert_eq!((calls[1].1, calls[1].2), (1.0, 0));
    }

    #[test]
    fn start_sends_play_and_follow_up() {
        let (mut p, log, mut m, mut rng) = setup();
        playback::play_item(&mut m, 0, 3);
        p.start(&m, &mut rng);
        assert_eq!(
            take(&log),
            vec![
                Call::Play(1, file_of(&m, 3), 0, false),
                Call::Next(Some((2, file_of(&m, 4)))),
            ]
        );
        // Refreshing with nothing changed sends nothing.
        p.refresh_next(&m, &mut rng);
        assert!(take(&log).is_empty());
        // Stop after current: no follow-up.
        m.stop_after_current = true;
        p.refresh_next(&m, &mut rng);
        assert_eq!(take(&log), vec![Call::Next(None)]);
        // Repeat track: the same file again.
        m.stop_after_current = false;
        m.order = Order::RepeatTrack;
        p.refresh_next(&m, &mut rng);
        assert_eq!(take(&log), vec![Call::Next(Some((3, file_of(&m, 3))))]);
        // The queue comes first.
        m.queue.push((0, 7));
        p.refresh_next(&m, &mut rng);
        assert_eq!(take(&log), vec![Call::Next(Some((4, file_of(&m, 7))))]);
    }

    #[test]
    fn gapless_transition_moves_the_model() {
        let (mut p, log, mut m, mut rng) = setup();
        m.queue.push((0, 9));
        playback::play_item(&mut m, 0, 3);
        p.start(&m, &mut rng);
        take(&log);
        log.borrow_mut()
            .events
            .push(Event::TrackChanged { token: 1 });
        log.borrow_mut()
            .events
            .push(Event::TrackChanged { token: 2 });
        let out = p.poll(&mut m, &mut rng);
        assert!(out.track_changed);
        assert!(out.finished, "the previous track played to its end");
        assert_eq!(item(&m), Some(9));
        assert!(m.queue.is_empty(), "queued item left the queue");
        assert_eq!(m.status, PlayStatus::Playing);
        // Follow-up after the queue: back to the playlist order.
        assert_eq!(take(&log), vec![Call::Next(Some((3, file_of(&m, 10))))]);
        // Position applies only for the audible token.
        log.borrow_mut().position = (1, 5000);
        assert!(!p.tick(&mut m, 0));
        log.borrow_mut().position = (2, 5000);
        assert!(p.tick(&mut m, 0));
        assert_eq!(m.now.as_ref().map(|n| n.position_ms), Some(5000));
    }

    #[test]
    fn errors_skip_and_end_stops() {
        let (mut p, log, mut m, mut rng) = setup();
        let last = m.playlists[0].len() - 1;
        playback::play_item(&mut m, 0, last - 2);
        p.start(&m, &mut rng);
        take(&log);
        // The current track cannot be opened: message + next one starts.
        log.borrow_mut().events.push(Event::Error {
            token: 1,
            reason: "file not found".into(),
        });
        let out = p.poll(&mut m, &mut rng);
        assert_eq!(
            out.messages,
            vec![format!(
                "Cannot play: {} (file not found)",
                file_of(&m, last - 2)
            )]
        );
        assert_eq!(item(&m), Some(last - 1));
        assert!(!out.finished, "a track that failed did not finish");
        assert_eq!(
            take(&log),
            vec![
                Call::Play(3, file_of(&m, last - 1), 0, false),
                Call::Next(Some((4, file_of(&m, last)))),
            ]
        );
        // The follow-up fails too: Default order has nothing after it.
        log.borrow_mut().events.push(Event::Error {
            token: 4,
            reason: "unsupported format".into(),
        });
        let out = p.poll(&mut m, &mut rng);
        assert_eq!(out.messages.len(), 1);
        assert_eq!(take(&log), vec![Call::Next(None)]);
        // The end of playback stops the model; stop after current switches itself off.
        m.stop_after_current = true;
        log.borrow_mut().events.push(Event::Ended { token: 3 });
        let out = p.poll(&mut m, &mut rng);
        assert!(out.track_changed && out.finished);
        assert_eq!(m.status, PlayStatus::Stopped);
        assert!(m.now.is_none());
        assert!(!m.stop_after_current);
        assert_eq!(take(&log), vec![Call::Stop]);
    }

    /// Sleep timer › End of current track (Faz 24): no follow-up, playback
    /// stops at the end with a message, and the setting switches itself off.
    #[test]
    fn sleep_after_track_stops_once() {
        let (mut p, log, mut m, mut rng) = setup();
        m.sleep.after_track = true;
        playback::play_item(&mut m, 0, 3);
        p.start(&m, &mut rng);
        assert_eq!(take(&log), vec![Call::Play(1, file_of(&m, 3), 0, false)]);
        log.borrow_mut().events.push(Event::Ended { token: 1 });
        let out = p.poll(&mut m, &mut rng);
        assert_eq!(m.status, PlayStatus::Stopped);
        assert!(!m.sleep.after_track);
        assert_eq!(
            out.messages,
            vec!["Sleep timer: playback stopped".to_string()]
        );
        assert_eq!(take(&log), vec![Call::Stop]);
        // Off again: the next start has its follow-up.
        playback::play_item(&mut m, 0, 5);
        p.start(&m, &mut rng);
        assert_eq!(
            take(&log),
            vec![
                Call::Play(2, file_of(&m, 5), 0, false),
                Call::Next(Some((3, file_of(&m, 6)))),
            ]
        );
    }

    #[test]
    fn kept_stop_after_current_stays_on() {
        let (mut p, log, mut m, mut rng) = setup();
        m.keep_stop_after_current = true;
        m.stop_after_current = true;
        playback::play_item(&mut m, 0, 3);
        p.start(&m, &mut rng);
        // No follow-up while it is on.
        assert_eq!(take(&log), vec![Call::Play(1, file_of(&m, 3), 0, false)]);
        log.borrow_mut().events.push(Event::Ended { token: 1 });
        let out = p.poll(&mut m, &mut rng);
        assert!(out.track_changed);
        assert_eq!(m.status, PlayStatus::Stopped);
        assert!(m.stop_after_current, "kept on for the next track");
        assert_eq!(take(&log), vec![Call::Stop]);
        // The next start stops after its track again: still no follow-up.
        playback::play_item(&mut m, 0, 5);
        p.start(&m, &mut rng);
        assert_eq!(take(&log), vec![Call::Play(2, file_of(&m, 5), 0, false)]);
        // Switched off by hand, the follow-up comes back.
        m.stop_after_current = false;
        p.refresh_next(&m, &mut rng);
        assert_eq!(take(&log), vec![Call::Next(Some((3, file_of(&m, 6))))]);
    }

    fn info(m: &Model, i: usize) -> std::sync::Arc<TrackInfo> {
        m.store
            .get(m.playlists[0].items[i])
            .cloned()
            .expect("track")
    }

    /// Faz 43: Stop after › Current album: the same album's next track follows
    /// gaplessly; after the album's last one nothing is prepared, its end
    /// stops playback and the mode switches itself off.
    #[test]
    fn stop_after_album_stops_where_the_album_ends() {
        let (mut p, log, mut m, mut rng) = setup();
        let n = m.playlists[0].len();
        let last = (1..n - 1)
            .find(|&i| {
                same_album(&info(&m, i - 1), &info(&m, i))
                    && !same_album(&info(&m, i), &info(&m, i + 1))
            })
            .expect("the end of an album");
        m.extras.stop_after_album = true;
        playback::play_item(&mut m, 0, last - 1);
        p.start(&m, &mut rng);
        assert_eq!(
            take(&log),
            vec![
                Call::Play(1, file_of(&m, last - 1), 0, false),
                Call::Next(Some((2, file_of(&m, last)))),
            ]
        );
        log.borrow_mut()
            .events
            .push(Event::TrackChanged { token: 2 });
        p.poll(&mut m, &mut rng);
        assert_eq!(item(&m), Some(last));
        assert_eq!(take(&log), vec![], "another album: no follow-up");
        assert!(m.extras.stop_after_album);
        log.borrow_mut().events.push(Event::Ended { token: 2 });
        let out = p.poll(&mut m, &mut rng);
        assert!(out.track_changed && out.finished);
        assert_eq!(m.status, PlayStatus::Stopped);
        assert!(!m.extras.stop_after_album, "once");
        assert_eq!(take(&log), vec![Call::Stop]);
    }

    /// Faz 43: Stop after › End of queue: the queued tracks play, and playback
    /// stops after the last of them.
    #[test]
    fn stop_after_queue_stops_after_the_last_queued_track() {
        let (mut p, log, mut m, mut rng) = setup();
        m.queue = vec![(0, 7), (0, 9)];
        m.extras.stop_after_queue = true;
        playback::play_item(&mut m, 0, 2);
        p.start(&m, &mut rng);
        assert_eq!(
            take(&log),
            vec![
                Call::Play(1, file_of(&m, 2), 0, false),
                Call::Next(Some((2, file_of(&m, 7)))),
            ]
        );
        log.borrow_mut()
            .events
            .push(Event::TrackChanged { token: 2 });
        p.poll(&mut m, &mut rng);
        assert_eq!(take(&log), vec![Call::Next(Some((3, file_of(&m, 9))))]);
        log.borrow_mut()
            .events
            .push(Event::TrackChanged { token: 3 });
        p.poll(&mut m, &mut rng);
        assert_eq!(item(&m), Some(9));
        assert!(m.queue.is_empty());
        assert_eq!(take(&log), vec![], "the queue ran out: no follow-up");
        log.borrow_mut().events.push(Event::Ended { token: 3 });
        p.poll(&mut m, &mut rng);
        assert_eq!(m.status, PlayStatus::Stopped);
        assert!(!m.extras.stop_after_queue, "once");
        assert_eq!(take(&log), vec![Call::Stop]);
    }

    /// Faz 43: Stop on error: a track that cannot be opened stops playback
    /// instead of being skipped; a follow-up that cannot be opened lets the
    /// playing track finish, then playback stops.
    #[test]
    fn stop_on_error_stops_instead_of_skipping() {
        let (mut p, log, mut m, mut rng) = setup();
        m.extras.stop_on_error = true;
        playback::play_item(&mut m, 0, 2);
        p.start(&m, &mut rng);
        take(&log);
        log.borrow_mut().events.push(Event::Error {
            token: 1,
            reason: "file not found".into(),
        });
        let out = p.poll(&mut m, &mut rng);
        assert_eq!(m.status, PlayStatus::Stopped);
        assert!(m.now.is_none());
        assert_eq!(out.messages.len(), 2);
        assert_eq!(out.messages[1], "Playback stopped (Stop on error)");
        assert_eq!(take(&log), vec![Call::Stop]);
        playback::play_item(&mut m, 0, 4);
        p.start(&m, &mut rng);
        assert_eq!(
            take(&log),
            vec![
                Call::Play(3, file_of(&m, 4), 0, false),
                Call::Next(Some((4, file_of(&m, 5)))),
            ]
        );
        log.borrow_mut().events.push(Event::Error {
            token: 4,
            reason: "unsupported format".into(),
        });
        let out = p.poll(&mut m, &mut rng);
        assert_eq!(out.messages.len(), 1);
        assert_eq!(item(&m), Some(4), "the playing track plays on");
        assert_eq!(take(&log), vec![Call::Next(None)]);
        log.borrow_mut().events.push(Event::Ended { token: 3 });
        p.poll(&mut m, &mut rng);
        assert_eq!(m.status, PlayStatus::Stopped);
        assert_eq!(take(&log), vec![Call::Stop]);
        // Off: a failing track is skipped again.
        m.extras.stop_on_error = false;
        playback::play_item(&mut m, 0, 4);
        p.start(&m, &mut rng);
        take(&log);
        log.borrow_mut().events.push(Event::Error {
            token: 5,
            reason: "x".into(),
        });
        p.poll(&mut m, &mut rng);
        assert_eq!(item(&m), Some(5));
    }

    /// Faz 43: intro scan moves on to what a track end would play (Repeat
    /// track moves on too) and keeps the order; at the end of the playlist it
    /// stops. A skip, not a finished track.
    #[test]
    fn intro_scan_moves_on_like_a_track_end() {
        let (mut p, log, mut m, mut rng) = setup();
        m.order = Order::RepeatTrack;
        playback::play_item(&mut m, 0, 2);
        p.start(&m, &mut rng);
        take(&log);
        let out = p.end_intro(&mut m, &mut rng);
        assert!(out.track_changed && !out.finished);
        assert_eq!(item(&m), Some(3));
        assert_eq!(m.order, Order::RepeatTrack);
        assert_eq!(
            take(&log),
            vec![
                Call::Play(3, file_of(&m, 3), 0, false),
                Call::Next(Some((4, file_of(&m, 3)))),
            ]
        );
        // The queue comes first.
        m.order = Order::Default;
        m.queue = vec![(0, 8)];
        p.refresh_next(&m, &mut rng);
        take(&log);
        p.end_intro(&mut m, &mut rng);
        assert_eq!(item(&m), Some(8));
        // The last row: playback stops.
        let last = m.playlists[0].len() - 1;
        playback::play_item(&mut m, 0, last);
        p.start(&m, &mut rng);
        take(&log);
        p.end_intro(&mut m, &mut rng);
        assert_eq!(m.status, PlayStatus::Stopped);
        assert_eq!(take(&log), vec![Call::Stop]);
    }

    /// Faz 43: the A-B loop goes to the engine with the play's token; a seek
    /// inside it keeps it, one out of it ends it; a restart of the same play
    /// (another device) sends it again.
    #[test]
    fn ab_loop_reaches_the_engine() {
        use crate::app::playmodes;
        let (mut p, log, mut m, mut rng) = setup();
        playback::play_item(&mut m, 0, 2);
        p.start(&m, &mut rng);
        take(&log);
        let at = |m: &mut Model, ms: u64| {
            if let Some(n) = m.now.as_mut() {
                n.position_ms = ms;
            }
        };
        at(&mut m, 10_000);
        playmodes::set_a(&mut m);
        at(&mut m, 20_000);
        playmodes::set_b(&mut m);
        p.set_loop(&m);
        assert_eq!(take(&log), vec![Call::Loop(1, Some((10_000, 20_000)))]);
        at(&mut m, 15_000);
        p.seek(&mut m, 0);
        assert_eq!(take(&log), vec![Call::Seek(1, 15_000)]);
        p.set_output(
            crate::audio::output::OutputKind::Wasapi {
                buffer_ms: 100,
                device: None,
                exclusive: false,
            },
            &m,
            &mut rng,
        );
        let calls = take(&log);
        assert_eq!(calls[0], Call::Play(3, file_of(&m, 2), 15_000, false));
        assert_eq!(calls[1], Call::Loop(3, Some((10_000, 20_000))));
        at(&mut m, 25_000);
        p.seek(&mut m, 0);
        assert_eq!(take(&log), vec![Call::Loop(3, None), Call::Seek(3, 25_000)]);
        assert_eq!(m.ab(), None);
    }

    #[test]
    fn repeat_playlist_skips_failed_items() {
        let (mut p, log, mut m, mut rng) = setup();
        m.order = Order::RepeatPlaylist;
        let last = m.playlists[0].len() - 1;
        playback::play_item(&mut m, 0, last);
        p.start(&m, &mut rng);
        assert_eq!(take(&log)[1], Call::Next(Some((2, file_of(&m, 0)))));
        log.borrow_mut().events.push(Event::Error {
            token: 2,
            reason: "x".into(),
        });
        p.poll(&mut m, &mut rng);
        assert_eq!(take(&log), vec![Call::Next(Some((3, file_of(&m, 1))))]);
    }

    #[test]
    fn seek_ignores_stale_positions() {
        let (mut p, log, mut m, mut rng) = setup();
        playback::play_item(&mut m, 0, 0);
        p.start(&m, &mut rng);
        log.borrow_mut().position = (1, 10_000);
        p.tick(&mut m, 0);
        playback::seek_frac(&mut m, 0.5);
        let target = m.now.as_ref().map(|n| n.position_ms).unwrap_or(0);
        assert_eq!(p.seeks(), 0);
        p.seek(&mut m, 100);
        assert_eq!(p.seeks(), 1, "plugins see the jump");
        assert!(take(&log).contains(&Call::Seek(1, target)));
        // The old position is still reported: ignored.
        p.tick(&mut m, 200);
        assert_eq!(m.now.as_ref().map(|n| n.position_ms), Some(target));
        log.borrow_mut().position = (1, target + 300);
        p.tick(&mut m, 300);
        assert_eq!(m.now.as_ref().map(|n| n.position_ms), Some(target + 300));
    }

    #[test]
    fn device_loss_pauses_and_resume_reopens() {
        let (mut p, log, mut m, mut rng) = setup();
        playback::play_item(&mut m, 0, 1);
        p.start(&m, &mut rng);
        take(&log);
        log.borrow_mut().events.push(Event::DeviceError {
            reason: "no audio device".into(),
        });
        let out = p.poll(&mut m, &mut rng);
        assert_eq!(out.device_error.as_deref(), Some("no audio device"));
        assert_eq!(m.status, PlayStatus::Paused);
        playback::pause(&mut m);
        p.pause(&m, &mut rng);
        assert!(matches!(
            take(&log).first(),
            Some(Call::Play(_, _, _, false))
        ));
    }

    #[test]
    fn stream_metadata_titles_the_playing_station() {
        let (mut p, log, mut m, mut rng) = setup();
        let id = m.store.upsert(TrackInfo {
            path: "http://radio.example/live".into(),
            ..Default::default()
        });
        m.playlists[0].items.insert(0, id);
        playback::play_item(&mut m, 0, 0);
        p.start(&m, &mut rng);
        log.borrow_mut().events.push(Event::Stream {
            token: 1,
            name: Some("Night Ferry FM".into()),
            title: Some("Aster Lane - Porch Light".into()),
        });
        let out = p.poll(&mut m, &mut rng);
        assert!(out.status_changed && out.info_changed);
        let now = m.now.as_ref().expect("now");
        assert_eq!(
            now.stream_title.as_deref(),
            Some("Aster Lane \u{2013} Porch Light")
        );
        assert_eq!(now.info.title, "Night Ferry FM");
        // A new title only changes the shown text; another play's metadata waits.
        log.borrow_mut().events.push(Event::Stream {
            token: 1,
            name: Some("Night Ferry FM".into()),
            title: Some("News".into()),
        });
        let out = p.poll(&mut m, &mut rng);
        assert!(out.status_changed && !out.info_changed);
        assert_eq!(
            m.now.as_ref().and_then(|n| n.stream_title.as_deref()),
            Some("News")
        );
        log.borrow_mut().events.push(Event::Stream {
            token: 99,
            name: None,
            title: Some("Other".into()),
        });
        let out = p.poll(&mut m, &mut rng);
        assert!(!out.status_changed);
    }

    #[test]
    fn opened_fills_missing_properties() {
        let (mut p, log, mut m, mut rng) = setup();
        let id = m.playlists[0].items[0];
        let mut t = (**m.store.get(id).expect("track")).clone();
        t.codec.clear();
        t.samplerate = 0;
        m.store.upsert(t);
        playback::play_item(&mut m, 0, 0);
        p.start(&m, &mut rng);
        log.borrow_mut().events.push(Event::Opened {
            token: 1,
            spec: Spec {
                rate: 96000,
                channels: 2,
                mask: 3,
                bits: 24,
                codec: "FLAC".into(),
                bitrate_kbps: 2400,
                lossless: true,
            },
            duration_ms: Some(1000),
        });
        let out = p.poll(&mut m, &mut rng);
        assert!(out.status_changed);
        let info = &m.now.as_ref().expect("now").info;
        assert_eq!((info.codec.as_str(), info.samplerate), ("FLAC", 96000));
    }

    #[test]
    fn reasons_are_translated_when_shown() {
        use crate::i18n::{format, text_in, Lang};
        // English stays as the engine words it (§18 rule: English unchanged).
        assert_eq!(
            cannot_play("C:\\M\\a.flac", "corrupt data"),
            "Cannot play: a.flac (corrupt data)"
        );
        assert_eq!(
            reason_text("speed is not 1.00\u{d7}"),
            "speed is not 1.00\u{d7}"
        );
        // A system message or a translated text passes through.
        assert_eq!(reason_text("Erişim engellendi."), "Erişim engellendi.");
        // Turkish texts and placeholders.
        let tr = |key: &'static str| text_in(Lang::Tr, key);
        assert_eq!(
            format(
                tr("player.cannot_play"),
                &[("name", &"a.flac"), ("reason", &tr("error.file_not_found"))]
            ),
            "Çalınamıyor: a.flac (dosya bulunamadı)"
        );
        assert_eq!(tr("player.speed_not_1"), "hız 1.00\u{d7} değil");
        assert_eq!(
            tr("player.no_stream_url"),
            "çalma listesinde yayın adresi yok"
        );
    }
}
