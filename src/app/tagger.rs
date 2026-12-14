//! Tag writer thread (§11): reads the fields shown by the Properties window and
//! writes tag edits away from the UI thread. Results come back through
//! `APP_TAGS`; written files are read again so the library and the open
//! playlists can show the new tags.

use crate::app::quick_tags::{self, QuickOp};
use crate::library::track::TrackInfo;
use crate::sys::window::Poster;
use crate::tags::fields::{self, Fields};
use crate::tags::write::{self, Edit};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Window message that wakes the UI for [`TagEvent`]s.
pub const APP_TAGS: u32 = 5;

/// Tag edits for some files: (path, edits).
pub type Batch = Vec<(String, Vec<Edit>)>;

#[derive(Debug)]
pub enum TagEvent {
    /// The fields of the files asked for by read request `seq`.
    Fields {
        seq: u64,
        files: Vec<(String, Result<Fields, String>)>,
    },
    /// A write batch finished: every file's fresh information, or the error;
    /// `unwritable`: the failed files that cannot be tagged at all
    /// ([`write::cannot_be_tagged`]) with their edits, for the library to keep
    /// as external tags (Faz 47).
    Written {
        results: Vec<(String, Result<TrackInfo, String>)>,
        unwritable: Vec<(String, Vec<Edit>)>,
    },
    /// A quick tag preset was planned (Faz 45): the edits of the files that
    /// change, and the files whose tags could not be read (path, reason).
    Planned {
        batch: Batch,
        errors: Vec<(String, String)>,
    },
}

enum Job {
    Read {
        seq: u64,
        paths: Vec<String>,
    },
    Write(Batch),
    Quick {
        op: QuickOp,
        paths: Vec<String>,
        known: Known,
    },
    Quit,
}

/// Handle owned by the UI thread; dropping it stops the thread after the jobs
/// already sent.
pub struct Tagger {
    tx: Sender<Job>,
    events: Receiver<TagEvent>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Tagger {
    /// Starts the thread; `poster` wakes the UI (none in tests).
    pub fn start(poster: Option<Poster>) -> Tagger {
        let (tx, rx) = mpsc::channel::<Job>();
        let (etx, erx) = mpsc::channel::<TagEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: TagEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_TAGS, 0, 0);
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("lorem-tags".into())
            .spawn(move || worker(rx, send))
            .ok();
        Tagger {
            tx,
            events: erx,
            posted,
            thread,
        }
    }

    /// Reads the fields of `paths` (answered with [`TagEvent::Fields`]).
    pub fn read(&self, seq: u64, paths: Vec<String>) {
        let _ = self.tx.send(Job::Read { seq, paths });
    }

    /// Writes a batch (answered with [`TagEvent::Written`]).
    pub fn write(&self, batch: Batch) {
        if !batch.is_empty() {
            let _ = self.tx.send(Job::Write(batch));
        }
    }

    /// Plans quick tag preset `op` for `paths` from their current tags
    /// (answered with [`TagEvent::Planned`]; nothing is written).
    /// Plans preset `op` for `paths` ([`TagEvent::Planned`]); `known`: the
    /// field's values the library keeps for some of them (external tags,
    /// Faz 47), which count instead of the file's.
    pub fn plan_quick(&self, op: QuickOp, paths: Vec<String>, known: Known) {
        if !paths.is_empty() {
            let _ = self.tx.send(Job::Quick { op, paths, known });
        }
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<TagEvent> {
        self.posted.store(false, Ordering::Release);
        self.events.try_iter().collect()
    }
}

impl Drop for Tagger {
    fn drop(&mut self) {
        let _ = self.tx.send(Job::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn worker(rx: Receiver<Job>, send: impl Fn(TagEvent)) {
    while let Ok(job) = rx.recv() {
        match job {
            Job::Quit => break,
            Job::Read { seq, paths } => {
                let files = paths
                    .into_iter()
                    .map(|p| {
                        let f = fields::read_fields(Path::new(&p));
                        (p, f)
                    })
                    .collect();
                send(TagEvent::Fields { seq, files });
            }
            Job::Write(batch) => {
                let mut unwritable = Vec::new();
                let results = batch
                    .into_iter()
                    .map(|(p, edits)| {
                        let path = Path::new(&p);
                        let r = write::write(path, &edits);
                        if r.is_err() && write::cannot_be_tagged(path) {
                            unwritable.push((p.clone(), edits));
                        }
                        let r = r.and_then(|()| crate::tags::read::read(path));
                        (p, r)
                    })
                    .collect();
                send(TagEvent::Written {
                    results,
                    unwritable,
                });
            }
            Job::Quick { op, paths, known } => {
                let (batch, errors) =
                    plan_files(&op, paths, |p| match known.get(&p.to_lowercase()) {
                        Some(values) => Ok(values.clone()),
                        None => fields::read_fields(Path::new(p))
                            .map(|f| quick_tags::values_in(&f, &op.field)),
                    });
                send(TagEvent::Planned { batch, errors });
            }
        }
    }
}

/// Values of a field by lower-case path (external tags, Faz 47).
pub type Known = std::collections::HashMap<String, Vec<String>>;

/// The edits of preset `op` for `paths`, from their current values of the
/// field as `read` gives them; files that cannot be read are left out (and
/// listed with the reason).
fn plan_files(
    op: &QuickOp,
    paths: Vec<String>,
    read: impl Fn(&str) -> Result<Vec<String>, String>,
) -> (Batch, Vec<(String, String)>) {
    let mut files = Vec::new();
    let mut current = Vec::new();
    let mut errors = Vec::new();
    for p in paths {
        match read(&p) {
            Ok(values) => {
                files.push(p);
                current.push(values);
            }
            Err(e) => errors.push((p, e)),
        }
    }
    let batch = files
        .into_iter()
        .zip(quick_tags::plan(op, &current))
        .filter_map(|(p, edit)| edit.map(|e| (p, vec![e])))
        .collect();
    (batch, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::settings::QuickMode;

    /// Faz 47: a write that fails because the file cannot be tagged (here a
    /// read-only file, then a format without a tag writer) comes back with
    /// its edits for the library; a missing file does not.
    #[test]
    fn files_that_cannot_be_tagged_come_back_with_their_edits() {
        let dir = std::env::temp_dir().join(format!("lorem-tagger-ro-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let wav = dir.join("ro.wav");
        crate::audio::fixtures::write_wav(
            &wav,
            8000,
            1,
            crate::audio::fixtures::Pcm::I16,
            &[0.0; 800],
        )
        .expect("wav");
        let other = dir.join("notes.txt");
        std::fs::write(&other, "not audio").expect("txt");
        let set_ro = |on: bool| {
            let mut perm = std::fs::metadata(&wav).expect("meta").permissions();
            perm.set_readonly(on);
            std::fs::set_permissions(&wav, perm).expect("perm");
        };
        assert!(fields::read_fields(&wav).expect("read").writable);
        set_ro(true);
        assert!(write::cannot_be_tagged(&wav));
        // Properties sees it before any write.
        assert!(!fields::read_fields(&wav).expect("read").writable);
        assert!(write::cannot_be_tagged(&other));
        assert!(!write::cannot_be_tagged(&dir.join("missing.wav")));
        let t = Tagger::start(None);
        let edit = || {
            vec![Edit::Set {
                name: "Genre".into(),
                values: vec!["Jazz".into()],
            }]
        };
        let text = |p: &std::path::Path| p.to_string_lossy().into_owned();
        t.write(vec![
            (text(&wav), edit()),
            (text(&other), edit()),
            (text(&dir.join("missing.wav")), edit()),
        ]);
        let mut got = None;
        for _ in 0..500 {
            if let Some(e) = t.take().into_iter().next() {
                got = Some(e);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        set_ro(false);
        let Some(TagEvent::Written {
            results,
            unwritable,
        }) = got
        else {
            panic!("no answer");
        };
        assert!(results.iter().all(|(_, r)| r.is_err()));
        let paths: Vec<&str> = unwritable.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, [text(&wav), text(&other)]);
        assert_eq!(unwritable[0].1.len(), 1);
        drop(t);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_toggle_plan_looks_at_every_readable_file() {
        let op = QuickOp {
            field: "MOOD".into(),
            values: vec!["Calm".into()],
            mode: QuickMode::Toggle,
        };
        let read = |p: &str| match p {
            "a" | "b" => Ok(vec!["Calm".to_string()]),
            _ => Err("unreadable".to_string()),
        };
        // Both readable files have it: it goes from both.
        let (batch, errors) = plan_files(&op, vec!["a".into(), "b".into(), "x".into()], read);
        assert_eq!(batch.len(), 2);
        assert!(matches!(&batch[0].1[0], Edit::Remove { name } if name == "MOOD"));
        assert_eq!(errors, vec![("x".to_string(), "unreadable".to_string())]);
        let read = |p: &str| match p {
            "a" => Ok(vec!["Calm".to_string()]),
            _ => Ok(Vec::new()),
        };
        let (batch, _) = plan_files(&op, vec!["a".into(), "b".into()], read);
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].0, "b");
    }
}
