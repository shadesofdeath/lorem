//! Audio CD tracks through the engine (Faz 39) from a mock drive: no drive is
//! opened and nothing is heard (capture output).

use lorem::audio::engine::{Backend, Engine, Event, Source};
use lorem::audio::output::{OutFormat, OutputKind};
use lorem::cd::access::CdAccess;
use lorem::cd::drive::{MockDisc, MockDrive, MockOpener};
use lorem::cd::uri::CdUri;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn engine(disc: MockDisc) -> (Engine, Arc<Mutex<Vec<f32>>>, String) {
    let access = Arc::new(CdAccess::new(Box::new(MockOpener {
        drives: vec![MockDrive::new('D', Some(disc))],
    })));
    let disc_id = access.session('D').expect("session").disc_id.clone();
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Capture {
        format: OutFormat {
            rate: 44_100,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&sink),
    };
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.set_cd_access(access);
    (e, sink, disc_id)
}

fn run_until(e: &mut Engine, done: impl Fn(&Event) -> bool) -> Vec<Event> {
    let start = Instant::now();
    let mut all = Vec::new();
    loop {
        let evs = e.poll();
        let hit = evs.iter().any(&done);
        all.extend(evs);
        if hit {
            return all;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timeout; events: {all:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn samples(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32_768.0)
        .collect()
}

#[test]
fn two_tracks_play_gaplessly_and_bit_exact() {
    let disc = MockDisc::new(&[30, 40], 7);
    let want = samples(&disc.frames(0, 70 * 588));
    let (mut e, sink, id) = engine(disc);
    let first = CdUri::new('D', 1, &id).to_string();
    let second = CdUri::new('D', 2, &id).to_string();
    e.play(1, Source::file(&first), 0, false);
    e.set_next(Some((2, Source::file(&second))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    assert!(
        !events.iter().any(|ev| matches!(ev, Event::Error { .. })),
        "{events:?}"
    );
    let got = sink.lock().expect("sink").clone();
    // The capture may hold a little silence after the end.
    assert!(got.len() >= want.len(), "{} < {}", got.len(), want.len());
    assert_eq!(&got[..want.len()], &want[..]);
}

#[test]
fn a_track_of_another_disc_is_an_error() {
    let (mut e, _, _) = engine(MockDisc::new(&[20], 3));
    let other = CdUri::new('D', 1, "not-this-disc").to_string();
    e.play(1, Source::file(&other), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Error { .. }));
    assert!(events
        .iter()
        .any(|ev| matches!(ev, Event::Error { token: 1, .. })));
}
