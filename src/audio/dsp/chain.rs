//! The DSP chain (Faz 33): the user-ordered effects between ReplayGain and the
//! speed/resampling stages.
//!
//! The full path of a sample is fixed around the chain:
//!
//! ```text
//! decoder → channel map → ReplayGain → [chain] → speed → resampler → crossfade
//!         → (audio thread) fader → volume → device
//! ```
//!
//! * ReplayGain comes first: it is a per-track level that every effect should see
//!   the same way (a convolver normalized to 0 dB or a limiter-like effect later
//!   would otherwise react to the track's loudness).
//! * The channel map stays before the chain so that every effect sees the output's
//!   channel layout (the crossfeed needs the final stereo pair, a true-stereo
//!   impulse response routes L/R of the output).
//! * Speed and resampling stay after it: the effects run at the source rate (filter
//!   designs and impulse responses are made for that rate) and see unstretched
//!   audio. Moving the resampler in front would make every effect run at the device
//!   rate (more work at 44.1 → 192 kHz) and would not change the result.
//! * Fader and volume stay last, on the audio thread.
//!
//! The chain holds the effects that can be ordered: click removal and hum removal
//! (Faz 48), the graphic equalizer, the parametric equalizer, the crossfeed, the
//! convolver and VST3 plugins (Faz 38, key `vst3:<class id>`, see
//! [`crate::audio::vst3`]). [`DEFAULT_CHAIN`] is the order of the fixed chain before
//! Faz 33, and each stage follows the same rules as then (the equalizer is present
//! while it changes the signal, the parametric equalizer and the crossfeed fade in
//! and out and are dropped once silent), so the default chain gives the same samples
//! bit for bit.
//!
//! A change of order (or an effect leaving the chain) crossfades from the old chain
//! to the new one over [`SWITCH_MS`]: the old stages keep running on a copy of the
//! input for that long. A further change during the crossfade waits for it to end
//! ([`Chain::wants_configure`]).
//!
//! Click removal is the one stage with latency ([`Chain::latency`]): it cannot fade
//! itself in or out, so switching it on or off crossfades the whole chain the same
//! way (switching on, the old chain plays alone until the new one's delayed output
//! begins). The engine skips the initial delay of a run and flushes its tail at the
//! end.
//!
//! A VST3 plugin fades itself in when its instance arrives (the host prepares it on
//! its own thread) and out when it is switched off or leaves the chain, so adding
//! or removing one needs no crossfade of the whole chain. A reorder of the stages
//! that run crossfades as above; a plugin instance cannot run in both chains, so
//! the old chain's copy runs without the plugins during those [`SWITCH_MS`].

use super::convolver::{ConvolverSettings, ConvolverStage, Kernel};
use super::crossfeed::Crossfeed;
use super::declick::Declicker;
use super::dehum::{DeHum, DehumSettings};
use super::eq::Equalizer;
use super::peq::{smoothstep, ParametricEq};
use crate::audio::engine::Dsp;
use crate::audio::vst3::{self, stage, Tuid, Vst3Stage};
use std::sync::Arc;
use std::time::Duration;

/// An effect the user can place in the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Effect {
    /// Click and crackle removal (Faz 48; latency: see [`Chain::latency`]).
    DeClick,
    /// Mains hum and rumble removal (Faz 48).
    DeHum,
    /// The 10-band graphic equalizer.
    Equalizer,
    /// The parametric equalizer (AutoEQ profiles, Faz 26).
    ParametricEq,
    /// Headphone crossfeed (stereo outputs only).
    Crossfeed,
    /// Impulse-response convolution (Faz 33).
    Convolver,
    /// A VST3 effect plugin (Faz 38), by class id.
    Vst3(Tuid),
}

impl Effect {
    /// The built-in effects, in the order a missing one is put back into a chain
    /// (restoration first: it repairs the recording before anything shapes it).
    pub const ALL: [Effect; 6] = [
        Effect::DeClick,
        Effect::DeHum,
        Effect::Equalizer,
        Effect::ParametricEq,
        Effect::Crossfeed,
        Effect::Convolver,
    ];

    /// The name in `config.toml` (`[dsp] chain`): `vst3:<class id in hex>` for a
    /// plugin.
    pub fn key(self) -> String {
        match self {
            Effect::DeClick => "declick".into(),
            Effect::DeHum => "dehum".into(),
            Effect::Equalizer => "equalizer".into(),
            Effect::ParametricEq => "parametric_eq".into(),
            Effect::Crossfeed => "crossfeed".into(),
            Effect::Convolver => "convolver".into(),
            Effect::Vst3(id) => vst3::class_key(&id),
        }
    }

    pub fn from_key(key: &str) -> Option<Effect> {
        let prefix = key
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("vst3:"));
        if let Some(hex) = key.get(5..).filter(|_| prefix) {
            return Tuid::from_hex(hex)
                .filter(|id| !id.is_zero())
                .map(Effect::Vst3);
        }
        Effect::ALL.into_iter().find(|e| e.key() == key)
    }

    /// The plugin's class id, for a VST3 stage.
    pub fn plugin(self) -> Option<Tuid> {
        match self {
            Effect::Vst3(id) => Some(id),
            _ => None,
        }
    }
}

/// The order of the fixed chain before Faz 33 (what a new config gets).
pub const DEFAULT_CHAIN: [Effect; 3] = [Effect::Equalizer, Effect::ParametricEq, Effect::Crossfeed];

/// `chain` without repeats (the first place counts).
pub fn members(chain: &[Effect]) -> Vec<Effect> {
    let mut out: Vec<Effect> = Vec::with_capacity(chain.len());
    for e in chain {
        if !out.contains(e) {
            out.push(*e);
        }
    }
    out
}

/// Puts `e` into `chain` if it is missing: before the first effect that comes after
/// it in [`Effect::ALL`], else at the end. True if it was added.
pub fn ensure(chain: &mut Vec<Effect>, e: Effect) -> bool {
    if chain.contains(&e) {
        return false;
    }
    let rank = |x: &Effect| {
        Effect::ALL
            .iter()
            .position(|a| a == x)
            .unwrap_or(usize::MAX)
    };
    let at = chain
        .iter()
        .position(|x| rank(x) > rank(&e))
        .unwrap_or(chain.len());
    chain.insert(at, e);
    true
}

/// Crossfade of an order change (ms).
pub const SWITCH_MS: u32 = 30;
/// Frames processed per piece during a crossfade.
const PIECE: usize = 1024;

/// The effects' processing state (each present only while it is needed).
#[derive(Default)]
struct Stages {
    declick: Option<Box<Declicker>>,
    dehum: Option<Box<DeHum>>,
    eq: Option<Equalizer>,
    peq: Option<Box<ParametricEq>>,
    crossfeed: Option<Crossfeed>,
    conv: Option<Box<ConvolverStage>>,
    /// The plugin stages of the chain, and those leaving it (fading out).
    vst: Vec<Vst3Stage>,
}

impl Stages {
    /// A copy of the built-in stages (a plugin instance cannot be copied).
    fn fork(&self) -> Stages {
        Stages {
            declick: self.declick.clone(),
            dehum: self.dehum.clone(),
            eq: self.eq.clone(),
            peq: self.peq.clone(),
            crossfeed: self.crossfeed.clone(),
            conv: self.conv.clone(),
            vst: Vec::new(),
        }
    }

    fn plugin(&self, id: Tuid) -> Option<&Vst3Stage> {
        self.vst.iter().find(|s| s.id == id && !s.is_leaving())
    }

    fn present(&self, e: Effect) -> bool {
        match e {
            Effect::DeClick => self.declick.is_some(),
            Effect::DeHum => self.dehum.is_some(),
            Effect::Equalizer => self.eq.is_some(),
            Effect::ParametricEq => self.peq.is_some(),
            Effect::Crossfeed => self.crossfeed.is_some(),
            Effect::Convolver => self.conv.is_some(),
            Effect::Vst3(id) => self.plugin(id).is_some_and(Vst3Stage::is_present),
        }
    }

    fn drop(&mut self, e: Effect) {
        match e {
            Effect::DeClick => self.declick = None,
            Effect::DeHum => self.dehum = None,
            Effect::Equalizer => self.eq = None,
            Effect::ParametricEq => self.peq = None,
            Effect::Crossfeed => self.crossfeed = None,
            Effect::Convolver => self.conv = None,
            // Fades out first.
            Effect::Vst3(id) => {
                for s in self.vst.iter_mut().filter(|s| s.id == id) {
                    s.leave();
                }
            }
        }
    }

    fn process(&mut self, order: &[Effect], data: &mut [f32], ch: usize) {
        for e in order {
            match e {
                Effect::DeClick => {
                    if let Some(d) = self.declick.as_mut() {
                        d.process(data);
                    }
                }
                Effect::DeHum => {
                    if let Some(h) = self.dehum.as_mut() {
                        h.process(data, ch);
                    }
                }
                Effect::Equalizer => {
                    if let Some(eq) = self.eq.as_mut() {
                        eq.process(data);
                    }
                }
                Effect::ParametricEq => {
                    if let Some(p) = self.peq.as_mut() {
                        p.process(data, ch);
                    }
                }
                Effect::Crossfeed => {
                    if let Some(c) = self.crossfeed.as_mut() {
                        c.process(data, ch);
                    }
                }
                Effect::Convolver => {
                    if let Some(c) = self.conv.as_mut() {
                        c.process(data);
                    }
                }
                Effect::Vst3(id) => {
                    if let Some(s) = self.vst.iter_mut().find(|s| s.id == *id && !s.is_leaving()) {
                        s.process(data);
                    }
                }
            }
        }
        // Plugins leaving the chain fade out at its end.
        for s in self.vst.iter_mut().filter(|s| s.is_leaving()) {
            s.process(data);
        }
    }

    fn reset(&mut self) {
        if let Some(d) = self.declick.as_mut() {
            d.reset();
        }
        if let Some(h) = self.dehum.as_mut() {
            h.reset();
        }
        if let Some(eq) = self.eq.as_mut() {
            eq.reset();
        }
        if let Some(p) = self.peq.as_mut() {
            p.reset();
        }
        if let Some(c) = self.crossfeed.as_mut() {
            c.reset();
        }
        if let Some(c) = self.conv.as_mut() {
            c.reset();
        }
        for s in &mut self.vst {
            s.reset();
        }
    }

    /// Drops the stages that faded out (hum removal, parametric equalizer,
    /// crossfeed, convolver): the chain is bit-identical without them.
    fn drop_idle(&mut self) {
        if self.dehum.as_ref().is_some_and(|h| !h.is_active()) {
            self.dehum = None;
        }
        if self.peq.as_ref().is_some_and(|p| !p.is_active()) {
            self.peq = None;
        }
        if self.crossfeed.as_ref().is_some_and(|c| !c.is_active()) {
            self.crossfeed = None;
        }
        if let Some(c) = self.conv.as_mut() {
            c.maintain();
        }
        if self.conv.as_ref().is_some_and(|c| c.is_idle()) {
            self.conv = None;
        }
        // Plugin stages lease and give back instances; one that left is dropped
        // once it faded out.
        for s in &mut self.vst {
            s.maintain();
        }
        self.vst.retain(|s| !s.is_leaving() || s.is_leased());
    }
}

/// The chain before an order change, fading out: alone for `delay` frames, then
/// crossfading over `total`.
struct Switch {
    order: Vec<Effect>,
    stages: Stages,
    pos: u32,
    delay: u32,
    total: u32,
    scratch: Vec<f32>,
}

impl Switch {
    fn done(&self) -> bool {
        self.pos >= self.delay + self.total
    }
}

/// The chain of one run (one source format): its effects in order.
pub struct Chain {
    rate: u32,
    channels: usize,
    order: Vec<Effect>,
    stages: Stages,
    old: Option<Box<Switch>>,
    /// An order change waits for the running crossfade.
    pending: bool,
}

impl Chain {
    /// The chain for `channels` interleaved channels at `rate`, at the settings
    /// without fading in (`kernel`: the convolver's kernel for this rate).
    pub fn new(rate: u32, channels: usize, dsp: &Dsp, kernel: Option<&Arc<Kernel>>) -> Chain {
        let mut c = Chain {
            rate,
            channels: channels.max(1),
            order: members(&dsp.chain),
            stages: Stages::default(),
            old: None,
            pending: false,
        };
        c.configure(dsp, kernel);
        // A new run starts at the settings: no fade-in at the start of a track (nor a
        // crossfade for click removal: the engine skips its delay).
        c.old = None;
        c.pending = false;
        if let Some(h) = c.stages.dehum.as_mut() {
            h.reset();
        }
        if let Some(p) = c.stages.peq.as_mut() {
            p.reset();
        }
        if let Some(x) = c.stages.crossfeed.as_mut() {
            x.reset();
        }
        if let Some(x) = c.stages.conv.as_mut() {
            x.reset();
        }
        // Plugins whose instance is ready start wet.
        c.start_plugins(Duration::ZERO);
        c
    }

    /// The start of a run: plugin stages whose instance is ready, or gets ready
    /// within `wait` (for all of them), start at the plugin's output.
    pub fn start_plugins(&mut self, wait: Duration) {
        stage::start_all(self.stages.vst.iter_mut(), wait);
    }

    /// A plugin stage that is on waits for its instance.
    pub fn wants_plugins(&self) -> bool {
        self.stages.vst.iter().any(Vst3Stage::wants_lease)
    }

    /// The plugins' latency in frames (reported, not compensated: Faz 38).
    pub fn plugin_latency(&self) -> u32 {
        self.stages
            .vst
            .iter()
            .filter(|s| s.is_present())
            .map(Vst3Stage::latency)
            .sum()
    }

    /// A chain without effects (DoP: payload bits pass untouched).
    pub fn empty(rate: u32, channels: usize) -> Chain {
        Chain {
            rate,
            channels: channels.max(1),
            order: Vec::new(),
            stages: Stages::default(),
            old: None,
            pending: false,
        }
    }

    /// The effects in processing order.
    pub fn order(&self) -> &[Effect] {
        &self.order
    }

    /// Follows the settings (see the module docs).
    pub fn configure(&mut self, dsp: &Dsp, kernel: Option<&Arc<Kernel>>) {
        let members = members(&dsp.chain);
        let mut fresh = false;
        if members != self.order {
            if self.old.is_some() {
                self.pending = true;
            } else {
                self.reorder(dsp, members);
                fresh = self.old.is_some();
            }
        }
        self.configure_declick(dsp, fresh);
        let (rate, ch) = (self.rate, self.channels);
        let order = &self.order;
        let m = |e: Effect| order.contains(&e);
        let s = &mut self.stages;
        if dsp.dehum_active() && m(Effect::DeHum) {
            s.dehum
                .get_or_insert_with(|| Box::new(DeHum::new(rate)))
                .configure(&dsp.dehum);
        } else if let Some(h) = s.dehum.as_mut() {
            h.configure(&DehumSettings {
                enabled: false,
                ..dsp.dehum
            });
        }
        if dsp.eq_active() && m(Effect::Equalizer) {
            s.eq.get_or_insert_with(|| Equalizer::new(rate, ch))
                .set_gains(dsp.eq_preamp_db, &dsp.eq_bands_db);
        } else {
            s.eq = None;
        }
        if dsp.peq_active() && m(Effect::ParametricEq) {
            s.peq
                .get_or_insert_with(|| Box::new(ParametricEq::new(rate)))
                .configure(&dsp.peq);
        } else if let Some(p) = s.peq.as_mut() {
            p.configure(&dsp.peq);
        }
        if dsp.crossfeed_active() && ch == 2 && m(Effect::Crossfeed) {
            s.crossfeed
                .get_or_insert_with(|| Crossfeed::new(rate))
                .configure(&dsp.crossfeed);
        } else if let Some(c) = s.crossfeed.as_mut() {
            c.set_enabled(false);
        }
        if dsp.convolver.is_active() && m(Effect::Convolver) {
            s.conv
                .get_or_insert_with(|| Box::new(ConvolverStage::new(rate, ch)))
                .configure(&dsp.convolver, kernel);
        } else if let Some(c) = s.conv.as_mut() {
            let off = ConvolverSettings {
                enabled: false,
                ..dsp.convolver.clone()
            };
            c.configure(&off, None);
        }
        // Plugin stages: one per plugin of the chain that the settings name.
        for e in order.iter() {
            let Effect::Vst3(id) = *e else {
                continue;
            };
            let Some(p) = dsp.plugins.iter().find(|p| p.id == id) else {
                continue;
            };
            if let Some(st) = s.vst.iter_mut().find(|x| x.id == id && !x.is_leaving()) {
                if Arc::ptr_eq(st.slot(), &p.slot) {
                    st.set_on(p.on);
                    continue;
                }
                st.leave();
            }
            s.vst
                .push(Vst3Stage::new(Arc::clone(&p.slot), rate, ch, p.on));
        }
        for st in s.vst.iter_mut().filter(|x| !x.is_leaving()) {
            let named =
                order.contains(&Effect::Vst3(st.id)) && dsp.plugins.iter().any(|p| p.id == st.id);
            if !named {
                st.leave();
            }
        }
    }

    /// Click removal follows the settings: its settings change in place, switching
    /// it on or off crossfades the chain (one that just started crossfading for a
    /// new order, `fresh`, takes the change too; another waits for its end).
    fn configure_declick(&mut self, dsp: &Dsp, fresh: bool) {
        let want = dsp.declick_active() && self.order.contains(&Effect::DeClick);
        match (want, self.stages.declick.as_mut()) {
            (true, Some(d)) => {
                d.configure(&dsp.declick);
                return;
            }
            (false, None) => return,
            _ => {}
        }
        if self.old.is_some() && !fresh {
            self.pending = true;
            return;
        }
        if self.old.is_none() {
            self.old = Some(Box::new(self.switch_from_here()));
        }
        if want {
            let d = Declicker::new(self.rate, self.channels, &dsp.declick);
            if let Some(sw) = self.old.as_mut() {
                // The old chain alone until the delayed output begins.
                sw.delay = u32::try_from(d.latency()).unwrap_or(u32::MAX);
            }
            self.stages.declick = Some(Box::new(d));
        } else {
            self.stages.declick = None;
        }
    }

    /// A crossfade from the chain as it is now.
    fn switch_from_here(&self) -> Switch {
        let total = (u64::from(self.rate) * u64::from(SWITCH_MS) / 1000).max(1) as u32;
        Switch {
            order: self.order.clone(),
            stages: self.stages.fork(),
            pos: 0,
            delay: 0,
            total,
            scratch: vec![0.0; PIECE * self.channels],
        }
    }

    /// Takes the order `members`, crossfading when the stages that change the
    /// signal come in another sequence (a plugin coming or leaving fades itself).
    fn reorder(&mut self, dsp: &Dsp, members: Vec<Effect>) {
        let leaving: Vec<Effect> = self
            .order
            .iter()
            .copied()
            .filter(|e| e.plugin().is_some() && !members.contains(e))
            .collect();
        let before: Vec<Effect> = self
            .order
            .iter()
            .copied()
            .filter(|e| self.stages.present(*e))
            .filter(|e| e.plugin().is_none() || members.contains(e))
            .collect();
        let s = &self.stages;
        let after: Vec<Effect> = members
            .iter()
            .copied()
            .filter(|e| match e {
                Effect::DeClick => dsp.declick_active(),
                Effect::DeHum => dsp.dehum_active() || s.dehum.is_some(),
                Effect::Equalizer => dsp.eq_active(),
                Effect::ParametricEq => dsp.peq_active() || s.peq.is_some(),
                Effect::Crossfeed => {
                    (dsp.crossfeed_active() && self.channels == 2) || s.crossfeed.is_some()
                }
                Effect::Convolver => dsp.convolver.is_active() || s.conv.is_some(),
                Effect::Vst3(_) => s.present(*e),
            })
            .collect();
        if before != after && !before.is_empty() {
            self.old = Some(Box::new(self.switch_from_here()));
        }
        for e in Effect::ALL {
            if !members.contains(&e) {
                self.stages.drop(e);
            }
        }
        for e in leaving {
            self.stages.drop(e);
        }
        self.order = members;
        self.pending = false;
    }

    /// An order change is waiting: call [`Chain::configure`] again (between
    /// buffers).
    pub fn wants_configure(&self) -> bool {
        self.pending && self.old.is_none()
    }

    /// Processes interleaved frames in place. Never allocates.
    pub fn process(&mut self, data: &mut [f32]) {
        let ch = self.channels;
        let Chain {
            order, stages, old, ..
        } = self;
        let Some(sw) = old.as_mut() else {
            stages.process(order, data, ch);
            return;
        };
        let piece = sw.scratch.len().max(ch);
        let mut at = 0;
        while at < data.len() {
            if sw.done() {
                stages.process(order, &mut data[at..], ch);
                return;
            }
            let n = piece.min(data.len() - at);
            let cur = &mut data[at..at + n];
            let prev = &mut sw.scratch[..n];
            prev.copy_from_slice(cur);
            sw.stages.process(&sw.order, prev, ch);
            stages.process(order, cur, ch);
            let total = f64::from(sw.total);
            let end = sw.delay.saturating_add(sw.total);
            for (frame, before) in cur.chunks_mut(ch).zip(prev.chunks(ch)) {
                sw.pos = (sw.pos + 1).min(end);
                let t = smoothstep(f64::from(sw.pos.saturating_sub(sw.delay)) / total) as f32;
                for (s, b) in frame.iter_mut().zip(before) {
                    *s = t * *s + (1.0 - t) * b;
                }
            }
            at += n;
        }
    }

    /// Between buffers: ends a finished crossfade and drops the stages that faded
    /// out (this frees memory).
    pub fn maintain(&mut self) {
        if self.old.as_ref().is_some_and(|s| s.done()) {
            self.old = None;
        }
        self.stages.drop_idle();
    }

    /// A stage changes the samples (or a crossfade runs).
    pub fn processed(&self) -> bool {
        self.old.is_some()
            || self.order.iter().any(|e| self.stages.present(*e))
            || self.stages.vst.iter().any(Vst3Stage::is_present)
    }

    /// The convolver's kernel in use.
    pub fn kernel(&self) -> Option<&Arc<Kernel>> {
        self.stages.conv.as_ref().and_then(|c| c.kernel())
    }

    /// The convolver wants a kernel it does not have yet.
    pub fn wants_kernel(&self) -> bool {
        self.stages
            .conv
            .as_ref()
            .is_some_and(|c| c.is_wanted() && c.kernel().is_none())
    }

    /// Forgets the input (seek, new track in the same run); a crossfade ends.
    pub fn reset(&mut self) {
        self.stages.reset();
        self.old = None;
        self.stages.drop_idle();
    }

    /// Frames the chain delays the signal now: click removal's look-ahead while it
    /// is present (the convolver and the filters add none).
    pub fn latency(&self) -> usize {
        self.stages.declick.as_ref().map_or(0, |d| d.latency())
    }

    /// Clicks repaired since the run started or was reset.
    pub fn clicks(&self) -> u64 {
        self.stages.declick.as_ref().map_or(0, |d| d.clicks())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{
        channel, max_abs_step, music_like, sine, tone_amplitude, white_noise,
    };
    use crate::audio::dsp::convolver::{prepare, ImpulseResponse};
    use crate::audio::dsp::crossfeed::CrossfeedPreset;
    use crate::audio::dsp::declick::{DeclickSettings, Geometry};
    use crate::audio::dsp::dehum::Mains;
    use crate::audio::dsp::peq::{Band, BandKind, PeqSettings};
    use std::path::PathBuf;

    fn shaped() -> Dsp {
        let mut bands = [0.0; 10];
        bands[1] = 6.0;
        bands[6] = -4.5;
        bands[9] = 3.0;
        Dsp {
            eq_enabled: true,
            eq_preamp_db: -3.0,
            eq_bands_db: bands,
            peq: PeqSettings {
                enabled: true,
                preamp_db: -2.5,
                bands: vec![
                    Band::new(BandKind::LowShelf, 105.0, 4.0, 0.7),
                    Band::new(BandKind::Peak, 2950.0, -3.1, 2.25),
                ],
            },
            crossfeed: CrossfeedPreset::JanMeier.settings(),
            ..Dsp::default()
        }
    }

    /// The fixed chain of before Faz 33, called directly.
    struct Fixed {
        eq: Option<Equalizer>,
        peq: Option<Box<ParametricEq>>,
        crossfeed: Option<Crossfeed>,
    }

    impl Fixed {
        fn new(rate: u32, dsp: &Dsp) -> Fixed {
            let mut f = Fixed {
                eq: None,
                peq: None,
                crossfeed: None,
            };
            f.configure(rate, dsp);
            if let Some(p) = f.peq.as_mut() {
                p.reset();
            }
            if let Some(c) = f.crossfeed.as_mut() {
                c.reset();
            }
            f
        }

        fn configure(&mut self, rate: u32, dsp: &Dsp) {
            if dsp.eq_active() {
                self.eq
                    .get_or_insert_with(|| Equalizer::new(rate, 2))
                    .set_gains(dsp.eq_preamp_db, &dsp.eq_bands_db);
            } else {
                self.eq = None;
            }
            if dsp.peq_active() {
                self.peq
                    .get_or_insert_with(|| Box::new(ParametricEq::new(rate)))
                    .configure(&dsp.peq);
            } else if let Some(p) = self.peq.as_mut() {
                p.configure(&dsp.peq);
            }
            if dsp.crossfeed_active() {
                self.crossfeed
                    .get_or_insert_with(|| Crossfeed::new(rate))
                    .configure(&dsp.crossfeed);
            } else if let Some(c) = self.crossfeed.as_mut() {
                c.set_enabled(false);
            }
        }

        fn process(&mut self, data: &mut [f32]) {
            if let Some(eq) = self.eq.as_mut() {
                eq.process(data);
            }
            if let Some(p) = self.peq.as_mut() {
                p.process(data, 2);
            }
            if let Some(c) = self.crossfeed.as_mut() {
                c.process(data, 2);
            }
            if self.peq.as_ref().is_some_and(|p| !p.is_active()) {
                self.peq = None;
            }
            if self.crossfeed.as_ref().is_some_and(|c| !c.is_active()) {
                self.crossfeed = None;
            }
        }
    }

    #[test]
    fn keys_round_trip_and_the_default_is_the_old_order() {
        for e in Effect::ALL {
            assert_eq!(Effect::from_key(&e.key()), Some(e));
        }
        assert_eq!(Effect::from_key("vst3:foo"), None);
        // A VST3 plugin: its class id in hex (Faz 38), any case; never zero.
        let id = Tuid::new(0x0123_4567, 0x89AB_CDEF, 0x0011_2233, 0x4455_6677);
        let e = Effect::Vst3(id);
        assert_eq!(e.key(), "vst3:0123456789ABCDEF0011223344556677");
        assert_eq!(Effect::from_key(&e.key()), Some(e));
        assert_eq!(
            Effect::from_key("VST3:0123456789abcdef0011223344556677"),
            Some(e)
        );
        assert_eq!(Effect::from_key(&format!("vst3:{}", "0".repeat(32))), None);
        assert_eq!(e.plugin(), Some(id));
        assert_eq!(Dsp::default().chain, DEFAULT_CHAIN);
        let dup = [Effect::Crossfeed, Effect::Equalizer, Effect::Crossfeed];
        assert_eq!(members(&dup), [Effect::Crossfeed, Effect::Equalizer]);
    }

    #[test]
    fn a_missing_effect_goes_back_to_its_usual_place() {
        let mut c = vec![Effect::ParametricEq, Effect::Convolver];
        assert!(ensure(&mut c, Effect::Equalizer));
        assert!(ensure(&mut c, Effect::Crossfeed));
        assert!(!ensure(&mut c, Effect::Crossfeed));
        assert_eq!(
            c,
            [
                Effect::Equalizer,
                Effect::ParametricEq,
                Effect::Crossfeed,
                Effect::Convolver
            ]
        );
        let mut c = vec![Effect::Crossfeed];
        ensure(&mut c, Effect::Convolver);
        assert_eq!(c, [Effect::Crossfeed, Effect::Convolver]);
    }

    #[test]
    fn the_default_chain_matches_the_fixed_order_through_live_changes() {
        let rate = 44_100;
        let x = white_noise(2 * 48_000, 0.5, 3);
        let mut dsp = shaped();
        let mut fixed = Fixed::new(rate, &dsp);
        let mut chain = Chain::new(rate, 2, &dsp, None);
        let (mut a, mut b) = (x.clone(), x.clone());
        for (i, (pa, pb)) in a
            .chunks_mut(2 * 2048)
            .zip(b.chunks_mut(2 * 2048))
            .enumerate()
        {
            // Changes the old chain also took: switching each effect off and on.
            match i {
                3 => dsp.eq_bands_db[2] = -2.0,
                6 => dsp.peq.enabled = false,
                9 => dsp.crossfeed.enabled = false,
                12 => dsp.eq_enabled = false,
                15 => dsp = shaped(),
                _ => {}
            }
            if matches!(i, 3 | 6 | 9 | 12 | 15) {
                fixed.configure(rate, &dsp);
                chain.configure(&dsp, None);
            }
            fixed.process(pa);
            chain.process(pb);
            chain.maintain();
            assert_eq!(
                chain.processed(),
                fixed.eq.is_some() || fixed.peq.is_some() || fixed.crossfeed.is_some()
            );
        }
        assert!(a.iter().zip(&b).all(|(p, q)| p.to_bits() == q.to_bits()));
    }

    #[test]
    fn an_empty_or_neutral_chain_leaves_the_samples_untouched() {
        let x = white_noise(2 * 10_000, 0.7, 5);
        let mut dsp = shaped();
        dsp.chain.clear();
        let mut chain = Chain::new(48_000, 2, &dsp, None);
        assert!(!chain.processed());
        let mut y = x.clone();
        chain.process(&mut y);
        assert_eq!(y, x);
        // Everything in the chain but switched off.
        let mut dsp = Dsp {
            chain: Effect::ALL.to_vec(),
            ..Dsp::default()
        };
        dsp.convolver.enabled = true;
        let mut chain = Chain::new(48_000, 2, &dsp, None);
        assert!(!chain.processed());
        chain.process(&mut y);
        assert_eq!(y, x);
    }

    #[test]
    fn a_reorder_crossfades_without_a_click() {
        let rate = 48_000;
        let ir =
            Arc::new(ImpulseResponse::new(PathBuf::new(), rate, vec![vec![-0.5, 0.25]]).unwrap());
        let k = Arc::new(prepare(&ir, rate, false).unwrap());
        let mut dsp = shaped();
        dsp.chain = vec![
            Effect::Equalizer,
            Effect::ParametricEq,
            Effect::Crossfeed,
            Effect::Convolver,
        ];
        dsp.convolver.enabled = true;
        dsp.convolver.ir = Some(Arc::clone(&ir));
        let x = sine(997.0, rate, 1.0, 0.4, 2);
        let natural = max_abs_step(&x, 2);
        let mut chain = Chain::new(rate, 2, &dsp, Some(&k));
        let mut y = x.clone();
        let mut changes = 0;
        for (i, piece) in y.chunks_mut(2 * 1000).enumerate() {
            let order = match i {
                10 => Some(vec![
                    Effect::Convolver,
                    Effect::Crossfeed,
                    Effect::Equalizer,
                ]),
                // Within the crossfade: waits for it.
                11 => Some(vec![Effect::Crossfeed, Effect::Equalizer]),
                30 => Some(Vec::new()),
                _ => None,
            };
            if let Some(o) = order {
                dsp.chain = o;
                chain.configure(&dsp, Some(&k));
                changes += 1;
            }
            chain.process(piece);
            chain.maintain();
            if chain.wants_configure() {
                chain.configure(&dsp, Some(&k));
                assert_eq!(chain.order(), dsp.chain.as_slice());
            }
        }
        assert_eq!(changes, 3);
        let step = max_abs_step(&y, 2);
        assert!(step < natural * 1.5, "step {step} natural {natural}");
        // The last change emptied the chain: untouched once the crossfade is over.
        assert!(!chain.processed());
        let tail = 2 * 40_000;
        assert_eq!(&y[tail..], &x[tail..]);
    }

    #[test]
    fn the_convolver_runs_where_the_chain_puts_it() {
        let rate = 48_000;
        let ir = Arc::new(ImpulseResponse::new(PathBuf::new(), rate, vec![vec![0.5]]).unwrap());
        let k = Arc::new(prepare(&ir, rate, false).unwrap());
        let mut dsp = Dsp {
            chain: vec![Effect::Convolver],
            ..Dsp::default()
        };
        dsp.convolver.enabled = true;
        dsp.convolver.normalize = false;
        dsp.convolver.ir = Some(Arc::clone(&ir));
        let x = white_noise(2 * 4000, 0.5, 8);
        let mut chain = Chain::new(rate, 2, &dsp, Some(&k));
        assert!(chain.processed() && !chain.wants_kernel());
        assert!(Arc::ptr_eq(chain.kernel().unwrap(), &k));
        let mut y = x.clone();
        chain.process(&mut y);
        assert!(y.iter().zip(&x).all(|(a, b)| (a - 0.5 * b).abs() < 1e-6));
        // Out of the chain it is not created at all.
        dsp.chain = DEFAULT_CHAIN.to_vec();
        let chain = Chain::new(rate, 2, &dsp, Some(&k));
        assert!(!chain.processed() && chain.kernel().is_none());
        // In the chain without its kernel: waits for it.
        dsp.chain = vec![Effect::Convolver];
        let chain = Chain::new(rate, 2, &dsp, None);
        assert!(chain.wants_kernel());
        assert_eq!(chain.latency(), 0);
    }

    /// Click removal on, hum removal on at 50 Hz (no rumble filter), in `chain`.
    fn restoration(chain: &[Effect]) -> Dsp {
        Dsp {
            chain: chain.to_vec(),
            declick: DeclickSettings {
                enabled: true,
                ..DeclickSettings::default()
            },
            dehum: DehumSettings {
                enabled: true,
                mains: Mains::Hz50,
                rumble: false,
                ..DehumSettings::default()
            },
            ..Dsp::default()
        }
    }

    #[test]
    fn click_removal_delays_the_chain_and_switches_without_a_click() {
        let rate = 44_100;
        let mut dsp = restoration(&[Effect::DeClick]);
        let mut chain = Chain::new(rate, 2, &dsp, None);
        let lat = chain.latency();
        assert_eq!(lat, Geometry::for_rate(rate).latency());
        assert!(lat > 0 && chain.processed());
        // Clean music: the same samples, `lat` frames later.
        let x = music_like(rate, 2.0, 2, 4);
        let mut y = x.clone();
        for piece in y.chunks_mut(2 * 1000) {
            chain.process(piece);
            chain.maintain();
        }
        assert!(y[..2 * lat].iter().all(|s| *s == 0.0));
        assert!(y[2 * lat..]
            .iter()
            .zip(&x)
            .all(|(a, b)| a.to_bits() == b.to_bits()));
        assert_eq!(chain.clicks(), 0);

        // Off, on again during that crossfade (waits for it), off once more.
        let x = sine(997.0, rate, 1.5, 0.4, 2);
        let natural = max_abs_step(&x, 2);
        let mut chain = Chain::new(rate, 2, &dsp, None);
        let mut y = x.clone();
        let mut latency = Vec::new();
        for (i, piece) in y.chunks_mut(2 * 1000).enumerate() {
            let on = match i {
                10 | 30 => Some(false),
                11 => Some(true),
                _ => None,
            };
            if let Some(on) = on {
                dsp.declick.enabled = on;
                chain.configure(&dsp, None);
            }
            if i == 11 {
                assert_eq!(chain.latency(), 0, "waits for the running crossfade");
            }
            chain.process(piece);
            chain.maintain();
            if chain.wants_configure() {
                chain.configure(&dsp, None);
            }
            latency.push(chain.latency());
        }
        assert_eq!((latency[9], latency[10], latency[11]), (lat, 0, lat));
        assert_eq!((latency[29], latency[30]), (lat, 0));
        let step = max_abs_step(&y[2 * lat..], 2);
        assert!(step < natural * 1.5, "step {step} natural {natural}");
        // Off at the end: untouched once the crossfade is over.
        assert!(!chain.processed());
        let tail = 2 * 33_000;
        assert!(y[tail..]
            .iter()
            .zip(&x[tail..])
            .all(|(a, b)| a.to_bits() == b.to_bits()));
    }

    #[test]
    fn hum_removal_works_anywhere_in_the_chain_and_leaves_when_switched_off() {
        let rate = 48_000;
        let tone = sine(1000.0, rate, 3.0, 0.3, 2);
        let hum = sine(50.0, rate, 3.0, 0.1, 2);
        let x: Vec<f32> = tone.iter().zip(&hum).map(|(a, b)| a + b).collect();
        let level = |y: &[f32], f: f32| {
            let late = channel(&y[y.len() / 2..], 2, 0);
            tone_amplitude(&late, rate as f32, f)
        };
        let shaping = shaped();
        let mut reference = x.clone();
        let mut plain = Chain::new(rate, 2, &shaping, None);
        plain.process(&mut reference);
        for order in [
            vec![Effect::DeHum, Effect::Equalizer, Effect::ParametricEq],
            vec![Effect::Equalizer, Effect::DeHum, Effect::ParametricEq],
            vec![Effect::Equalizer, Effect::ParametricEq, Effect::DeHum],
        ] {
            let mut dsp = Dsp {
                dehum: restoration(&[]).dehum,
                chain: order.clone(),
                ..shaped()
            };
            dsp.crossfeed.enabled = false;
            let mut chain = Chain::new(rate, 2, &dsp, None);
            assert_eq!(chain.latency(), 0, "no delay");
            let mut y = x.clone();
            for piece in y.chunks_mut(2 * 777) {
                chain.process(piece);
            }
            let mut flat = dsp.clone();
            flat.dehum.enabled = false;
            let mut r = x.clone();
            Chain::new(rate, 2, &flat, None).process(&mut r);
            let gone = 20.0 * (level(&r, 50.0) / level(&y, 50.0)).log10();
            assert!(gone >= 40.0, "{order:?}: hum down {gone:.1} dB");
            let kept = 20.0 * (level(&y, 1000.0) / level(&r, 1000.0)).log10();
            assert!(kept.abs() < 0.1, "{order:?}: tone {kept:.3} dB");
            // Switched off: fades out and leaves the chain.
            dsp.dehum.enabled = false;
            chain.configure(&dsp, None);
            let mut z = x.clone();
            for piece in z.chunks_mut(2 * 4800) {
                chain.process(piece);
                chain.maintain();
            }
            assert!(chain.stages.dehum.is_none(), "{order:?}");
        }
        // Without its effects switched on the chain only shapes as before.
        let mut dsp = Dsp {
            chain: Effect::ALL.to_vec(),
            ..shaping.clone()
        };
        dsp.chain.retain(|e| *e != Effect::Convolver);
        let mut y = x.clone();
        Chain::new(rate, 2, &dsp, None).process(&mut y);
        assert_eq!(y, reference);
    }
}
