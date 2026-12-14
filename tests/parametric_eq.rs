//! Faz 26 acceptance: Playback › Parametric EQ… and Headphone crossfeed are
//! bindable window commands listed right after Equalizer…, and a headphone
//! profile found in AutoEQ's index (through a mock transport) travels through
//! `config.toml` to the engine's filters. Nothing is played and nothing goes to
//! the network.

use lorem::app::commands::{self, Cmd, KeyMap};
use lorem::app::controller::Controller;
use lorem::app::menus::{self, MenuEnv};
use lorem::app::model::{Model, PlayStatus};
use lorem::audio::dsp::crossfeed::{Crossfeed, CrossfeedPreset};
use lorem::audio::dsp::peq::{BandKind, ParametricEq};
use lorem::config::autoeq;
use lorem::config::settings::{Settings, Shortcuts};
use lorem::i18n::{text_in, Lang};
use lorem::net::http::{Http, MockHttp};
use lorem::ui::menu::{Action, Check};
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::path::PathBuf;

fn controller() -> Controller {
    let m = Model::demo(PlayStatus::Stopped);
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    Controller::new(m, u)
}

fn env<'a>(c: &'a Controller, keys: &'a KeyMap, crossfeed: bool) -> MenuEnv<'a> {
    MenuEnv {
        m: &c.m,
        u: &c.u,
        keys,
        always_on_top: false,
        exclusive: false,
        crossfeed,
        devices: &[],
        device: None,
        asio: &[],
        asio_device: None,
        can_undo: false,
        can_redo: false,
        lyrics_visible: false,
        sleep_left_ms: None,
        quick_tags: &[],
    }
}

#[test]
fn parametric_eq_and_crossfeed_are_window_commands() {
    let com = lorem::sys::com::ComGuard::mta();
    let gfx = lorem::sys::d2d::Gfx::new().expect("gfx");
    let mut c = controller();
    c.layout(&gfx, 1280, 769);
    c.take_effects();
    c.exec(&gfx, Cmd::ParametricEq);
    assert_eq!(c.take_effects().platform, vec![Cmd::ParametricEq]);
    c.exec(&gfx, Cmd::Crossfeed);
    assert_eq!(c.take_effects().platform, vec![Cmd::Crossfeed]);
    drop(com);
}

#[test]
fn both_can_be_bound_to_keys() {
    assert_eq!(Cmd::ParametricEq.id(), Some("playback.parametric_eq"));
    assert_eq!(Cmd::Crossfeed.id(), Some("playback.crossfeed"));
    assert_eq!(
        Cmd::from_id("playback.parametric_eq"),
        Some(Cmd::ParametricEq)
    );
    assert_eq!(Cmd::from_id("playback.crossfeed"), Some(Cmd::Crossfeed));
    // The window's combo entries are not commands of their own.
    assert_eq!(Cmd::PeqChoice(1).id(), None);
    let (_, cmd) = commands::parse_entry("Ctrl+Alt+E", "playback.parametric_eq").expect("entry");
    assert_eq!(cmd, Some(Cmd::ParametricEq));
    let mut s = Shortcuts::default();
    s.keys
        .insert("Ctrl+Alt+X".to_string(), "playback.crossfeed".to_string());
    let (keys, bad) = KeyMap::from_shortcuts(&s);
    assert!(bad.is_empty(), "{bad:?}");
    assert!(keys.bindings.iter().any(|(_, c)| *c == Cmd::Crossfeed));
}

#[test]
fn both_follow_the_equalizer_in_the_playback_menu() {
    let c = controller();
    let keys = KeyMap::defaults();
    for crossfeed in [false, true] {
        let menu = menus::menubar(3, &env(&c, &keys, crossfeed));
        let at = menu
            .items
            .iter()
            .position(|i| i.action == Action::Cmd(Cmd::Equalizer))
            .expect("Equalizer… in the Playback menu");
        let peq = &menu.items[at + 1];
        assert_eq!(peq.action, Action::Cmd(Cmd::ParametricEq));
        assert_eq!(peq.label.replace('&', ""), "Parametric EQ\u{2026}");
        assert!(peq.enabled);
        let cf = &menu.items[at + 2];
        assert_eq!(cf.action, Action::Cmd(Cmd::Crossfeed));
        assert_eq!(cf.label.replace('&', ""), "Headphone crossfeed");
        let want = if crossfeed {
            Check::Checked
        } else {
            Check::None
        };
        assert_eq!(cf.check, want);
    }
    assert_eq!(
        text_in(Lang::Tr, "menu.playback.parametric_eq").replace('&', ""),
        "Parametrik EQ\u{2026}"
    );
    assert_eq!(
        text_in(Lang::Tr, "menu.playback.crossfeed").replace('&', ""),
        "Kulaklık çapraz beslemesi"
    );
}

const INDEX: &str = "# Index\n\n\
    - [Sennheiser HD 600](./oratory1990/over-ear/Sennheiser%20HD%20600) by oratory1990\n\
    - [Sennheiser HD 650](./oratory1990/over-ear/Sennheiser%20HD%20650) by oratory1990\n\
    - [AKG K371](./crinacle/GRAS%2043AG-7%20over-ear/AKG%20K371) by crinacle on GRAS 43AG-7\n";

const HD650: &str = "Preamp: -6.1 dB\n\
    Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70\n\
    Filter 2: ON PK Fc 8800 Hz Gain 5.1 dB Q 1.42\n\
    Filter 3: ON PK Fc 118 Hz Gain -3.1 dB Q 0.50\n\
    Filter 4: ON HSC Fc 10000 Hz Gain -2.1 dB Q 0.70\n";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("lorem-peq-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        TempDir(d)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn an_autoeq_profile_reaches_the_engine_through_the_settings_file() {
    let mock = MockHttp::new();
    mock.on(autoeq::INDEX_URL, 200, INDEX);
    let text = autoeq::fetch_index_text(&mock).expect("index");
    let entries = autoeq::parse_index(&text);
    let hits = autoeq::search(&entries, "hd 650", 10);
    let entry = &entries[hits[0]];
    assert_eq!(entry.name, "Sennheiser HD 650");
    mock.on(&autoeq::profile_url(entry), 200, HD650);
    let http: &dyn Http = &mock;
    let profile = autoeq::fetch_profile(http, entry).expect("profile");
    assert!(profile.warnings.is_empty(), "{:?}", profile.warnings);
    assert_eq!(mock.request_count(), 2);

    // Applied as the window applies it, kept, read back.
    let peq = profile.to_settings();
    let mut settings = Settings::default();
    settings.dsp.set_peq(&peq);
    settings.dsp.peq_profile = "Sennheiser HD 650 (oratory1990)".into();
    settings
        .dsp
        .set_crossfeed(&CrossfeedPreset::ChuMoy.settings());
    assert!(settings.dsp.shapes_sound());
    let dir = TempDir::new("settings");
    let path = dir.0.join("config.toml");
    settings.save(&path).expect("save");
    let loaded = Settings::load(&path);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let d = &loaded.settings.dsp;
    assert_eq!(d.peq(), peq);
    assert_eq!(d.peq_profile, "Sennheiser HD 650 (oratory1990)");
    assert_eq!(d.crossfeed(), CrossfeedPreset::ChuMoy.settings());
    assert_eq!(d.peq_bands[0].kind, BandKind::LowShelf);

    // The engine's stages are built from what was read.
    let mut eq = ParametricEq::with_settings(48_000, &d.peq());
    assert!(eq.is_active());
    let mut xf = Crossfeed::with_settings(48_000, &d.crossfeed());
    assert!(xf.is_active());
    let mut buf = vec![0.25f32; 2 * 4800];
    eq.process(&mut buf, 2);
    xf.process(&mut buf, 2);
    assert!(buf.iter().all(|s| s.is_finite()));
    // Both switched off (the graphic equalizer is off by default): bit-perfect
    // playback is possible again.
    let mut off = loaded.settings.dsp.clone();
    assert!(!off.eq_enabled);
    off.peq_enabled = false;
    assert!(off.shapes_sound(), "the crossfeed is still on");
    off.crossfeed_enabled = false;
    assert!(!off.shapes_sound());
}
