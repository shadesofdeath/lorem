//! [`plan`]: library tracks → a [`Plan`]. Reads the disk (folder listings, CUE sheets,
//! playlists), changes nothing.
//!
//! Decisions are made in rounds until nothing changes: a file whose destination
//! another file of the plan vacates may take it; when that other file turns out to
//! stay (its own destination exists, say), the round is repeated with it in place.
//! Skips only ever grow, so the rounds end.

use super::{
    ext_lower, fs_key, key_of, path_text, text, Existing, Left, Mode, Note, Op, Options, Plan,
    PlanError, Rewrite, Role, Skip, Unplaced, FOLDER_EXTENSIONS, MAX_NAME_UNITS, MAX_PATH_UNITS,
    SIDE_EXTENSIONS, TEMP_PREFIX,
};
use crate::library::naming;
use crate::library::track::TrackInfo;
use crate::playlist::titleformat::{FieldSource, Format};
use crate::tags::cue as sheets;
use crate::tags::read::is_audio;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

/// Playlists larger than this are moved without rewriting.
const MAX_PLAYLIST_BYTES: u64 = 1 << 20;

/// Plans moving, copying or renaming the files of `tracks` as `options` say. Tracks of
/// one file (a CUE image's) share an op; pass all tracks of an image for the best
/// name (its name comes from the values its tracks share, the album as title).
pub fn plan(tracks: &[TrackInfo], options: &Options) -> Result<Plan, PlanError> {
    let root = match options.mode {
        Mode::Rename => PathBuf::new(),
        Mode::Move | Mode::Copy => {
            let r = &options.root;
            if r.as_os_str().is_empty() || !r.is_absolute() {
                return Err(PlanError::NoRoot);
            }
            r.clone()
        }
    };
    let mut p = Planner {
        opts: options,
        root,
        disk: Disk::default(),
        groups: Vec::new(),
        by_key: HashMap::new(),
        by_stem: HashMap::new(),
        sides: Vec::new(),
        sheets: Vec::new(),
        folders: Vec::new(),
        files: Vec::new(),
        taken: HashSet::new(),
        blocked: HashMap::new(),
        unplaced: Vec::new(),
    };
    p.group(tracks);
    p.destinations(tracks, &Format::parse(&options.template));
    if options.side_files {
        p.find_sides();
        p.find_sheets();
    }
    if options.folder_files {
        p.find_folder_files();
    }
    p.resolve();
    Ok(p.finish())
}

// ---- disk ---------------------------------------------------------------------------

/// One directory entry.
struct Entry {
    name: String,
    dir: bool,
    len: u64,
}

/// Folder listings (by [`fs_key`] of the name), each folder read once. Entries whose
/// names are not valid Unicode are left out: templates cannot produce them.
#[derive(Default)]
struct Disk {
    dirs: HashMap<String, Option<HashMap<String, Entry>>>,
    /// Folder key → the folder in its on-disk case ([`Disk::real_case`]).
    real: HashMap<String, PathBuf>,
}

impl Disk {
    fn load(&mut self, dir: &Path) -> Option<&HashMap<String, Entry>> {
        self.dirs
            .entry(dir_key(dir))
            .or_insert_with(|| read_listing(dir))
            .as_ref()
    }

    fn get(&mut self, path: &Path) -> Option<&Entry> {
        let (dir, name) = (path.parent()?, path.file_name()?);
        let key = fs_key(&name.to_string_lossy());
        self.load(dir)?.get(&key)
    }

    /// Like [`Disk::get`] in a folder already loaded (`None` when it is not).
    fn peek(&self, path: &Path) -> Option<&Entry> {
        let (dir, name) = (path.parent()?, path.file_name()?);
        self.dirs
            .get(&dir_key(dir))?
            .as_ref()?
            .get(&fs_key(&name.to_string_lossy()))
    }

    /// The files of `dir` as (path, key, size), by key.
    fn files(&mut self, dir: &Path) -> Vec<(PathBuf, String, u64)> {
        let mut out: Vec<(PathBuf, String, u64)> = self
            .load(dir)
            .map(|m| {
                m.values()
                    .filter(|e| !e.dir)
                    .map(|e| {
                        let p = dir.join(&e.name);
                        let k = key_of(&p);
                        (p, k, e.len)
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| a.1.cmp(&b.1));
        out
    }

    /// `path` with its existing folders in their on-disk case (the last component is
    /// kept as given).
    fn real_case(&mut self, path: &Path) -> PathBuf {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return path.to_path_buf();
        };
        let key = dir_key(dir);
        if let Some(real) = self.real.get(&key) {
            return real.join(name);
        }
        let mut out = PathBuf::new();
        let mut known = true;
        for c in dir.components() {
            let Component::Normal(part) = c else {
                out.push(c.as_os_str());
                continue;
            };
            if known {
                let key = fs_key(&part.to_string_lossy());
                let found = self
                    .load(&out)
                    .and_then(|m| m.get(&key))
                    .filter(|e| e.dir)
                    .map(|e| e.name.clone());
                if let Some(real) = found {
                    out.push(real);
                    continue;
                }
                known = false;
            }
            out.push(part);
        }
        let path = out.join(name);
        self.real.insert(key, out);
        path
    }
}

fn read_listing(dir: &Path) -> Option<HashMap<String, Entry>> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut out = HashMap::new();
    for e in rd.flatten() {
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        let Ok(meta) = e.metadata() else {
            continue;
        };
        out.insert(
            fs_key(&name),
            Entry {
                name,
                dir: meta.is_dir(),
                len: meta.len(),
            },
        );
    }
    Some(out)
}

/// [`fs_key`] of a folder without a trailing separator (a drive root keeps its own).
pub(super) fn dir_key(dir: &Path) -> String {
    let mut k = key_of(dir);
    while k.len() > 3 && k.ends_with('\\') {
        k.pop();
    }
    k
}

/// More than [`MAX_PATH_UNITS`] UTF-16 units, or a name of more than
/// [`MAX_NAME_UNITS`].
pub(super) fn too_long(p: &Path) -> bool {
    let units = |s: &std::ffi::OsStr| s.to_string_lossy().encode_utf16().count();
    units(p.as_os_str()) > MAX_PATH_UNITS
        || p.components()
            .any(|c| matches!(c, Component::Normal(n) if units(n) > MAX_NAME_UNITS))
}

// ---- fields -------------------------------------------------------------------------

/// A plain file's fields: its track's.
struct TrackFields<'a>(&'a TrackInfo);

impl FieldSource for TrackFields<'_> {
    fn field(&self, name: &str) -> Option<String> {
        self.0.field(name)
    }
}

/// A CUE image's fields: the values its tracks share; the album as title, no track
/// number, the album artist (else the shared artist) as artist.
struct ImageFields<'a>(Vec<&'a TrackInfo>);

impl ImageFields<'_> {
    fn common(&self, name: &str) -> Option<String> {
        let first = self.0.first()?.field(name)?;
        self.0
            .iter()
            .all(|t| t.field(name).as_deref() == Some(first.as_str()))
            .then_some(first)
    }
}

impl FieldSource for ImageFields<'_> {
    fn field(&self, name: &str) -> Option<String> {
        match name {
            "title" => self.common("album").or_else(|| {
                let first = self.0.first()?;
                Path::new(&first.path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            }),
            "tracknumber" | "track" => None,
            "artist" => self
                .0
                .iter()
                .all(|t| !t.album_artist.is_empty())
                .then(|| self.common("album artist"))
                .flatten()
                .or_else(|| self.common("artist")),
            _ => self.common(name),
        }
    }
}

// ---- planner ------------------------------------------------------------------------

/// The tracks of one file.
struct Group {
    path: PathBuf,
    key: String,
    /// The file's name on disk (its case may differ from the library's).
    disk_name: String,
    dir: PathBuf,
    dir_key: String,
    stem_key: String,
    tracks: Vec<usize>,
    /// Split into tracks by a CUE sheet (a track with subsong > 0).
    image: bool,
    size: u64,
    /// The template's destination (folders in their on-disk case).
    natural: PathBuf,
    sides: Vec<usize>,
    skip: Option<Skip>,
    dest: PathBuf,
    notes: Vec<Note>,
}

/// A side file of a group: takes its new stem.
struct Side {
    path: PathBuf,
    key: String,
    /// Extension as written.
    ext: String,
    size: u64,
    /// A CUE sheet: (`FILE` name as written, group) of its files (all its group).
    cue: Vec<(String, usize)>,
    dest: PathBuf,
    notes: Vec<Note>,
}

/// A CUE sheet naming several files, or files of other folders.
struct Sheet {
    path: PathBuf,
    key: String,
    size: u64,
    /// (`FILE` name as written, group).
    refs: Vec<(String, usize)>,
    /// Names an existing file that is not planned.
    foreign: bool,
    /// All of its files go to one folder (this round).
    follows: bool,
    skip: Option<Skip>,
    dest: PathBuf,
    notes: Vec<Note>,
}

/// A source folder's audio files and folder files.
struct Folder {
    dir: PathBuf,
    key: String,
    /// Keys of its audio files on disk.
    audio: Vec<String>,
    files: Vec<usize>,
    /// Every audio file goes to `target` (this round).
    active: bool,
    target: Option<PathBuf>,
}

/// A folder file.
struct FolderFile {
    path: PathBuf,
    key: String,
    name: String,
    size: u64,
    playlist: bool,
    skip: Option<Skip>,
    dest: PathBuf,
    notes: Vec<Note>,
}

/// Destinations claimed in a round: files and the folders above them.
#[derive(Default)]
struct Claims {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

impl Claims {
    fn claim(&mut self, dest: &Path) {
        self.files.insert(key_of(dest));
        let mut d = dest.parent();
        while let Some(dir) = d {
            if !self.dirs.insert(dir_key(dir)) {
                break;
            }
            d = dir.parent();
        }
    }
}

/// What occupies a destination.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Obstacle {
    Free,
    /// Another op of this round goes there.
    Plan,
    /// A file not in the plan.
    Disk,
    /// A file of the plan that stays: never replaced.
    Stays,
    /// A folder (on disk, or one this round fills).
    Folder,
}

/// One round's view of what moves away and what the plan holds.
struct Round<'a> {
    vacating: &'a HashSet<String>,
    sources: &'a HashSet<String>,
}

/// How one destination (with its members) was decided.
struct Decision {
    skip: Option<Skip>,
    dest: PathBuf,
    /// Notes of the op; `Overwrites` is per member (see `replaced`).
    notes: Vec<Note>,
    /// Members whose destination exists and is replaced.
    replaced: Vec<bool>,
}

struct Planner<'a> {
    opts: &'a Options,
    root: PathBuf,
    disk: Disk,
    groups: Vec<Group>,
    by_key: HashMap<String, usize>,
    /// (folder key, stem key) → the first group with that stem there.
    by_stem: HashMap<(String, String), usize>,
    sides: Vec<Side>,
    sheets: Vec<Sheet>,
    folders: Vec<Folder>,
    files: Vec<FolderFile>,
    /// Keys of files already given a role (sides, sheets).
    taken: HashSet<String>,
    /// Folder key → a file on disk is in the way of it ([`Planner::folder_blocked`]).
    blocked: HashMap<String, bool>,
    unplaced: Vec<(usize, Unplaced)>,
}

impl Planner<'_> {
    /// Tracks → files.
    fn group(&mut self, tracks: &[TrackInfo]) {
        for (i, t) in tracks.iter().enumerate() {
            let path = PathBuf::from(&t.path);
            if t.path.trim().is_empty() || t.is_stream() || !path.is_absolute() {
                self.unplaced.push((i, Unplaced::NotAFile));
                continue;
            }
            let key = key_of(&path);
            if let Some(&g) = self.by_key.get(&key) {
                self.groups[g].tracks.push(i);
                self.groups[g].image |= t.subsong > 0;
                continue;
            }
            let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
            let stem_key = path
                .file_stem()
                .map(|s| fs_key(&s.to_string_lossy()))
                .unwrap_or_default();
            self.by_key.insert(key.clone(), self.groups.len());
            self.groups.push(Group {
                disk_name: String::new(),
                dir_key: dir_key(&dir),
                dir,
                key,
                stem_key,
                tracks: vec![i],
                image: t.subsong > 0,
                size: 0,
                natural: PathBuf::new(),
                sides: Vec::new(),
                skip: None,
                dest: PathBuf::new(),
                notes: Vec::new(),
                path,
            });
        }
    }

    /// Template destinations; files missing on disk or without a usable name go.
    fn destinations(&mut self, tracks: &[TrackInfo], format: &Format) {
        let mut live = Vec::with_capacity(self.groups.len());
        let mut spelled: HashMap<String, PathBuf> = HashMap::new();
        for mut g in std::mem::take(&mut self.groups) {
            let (size, disk_name) = match self.disk.get(&g.path) {
                Some(e) if !e.dir => (e.len, e.name.clone()),
                _ => {
                    self.unplaced
                        .extend(g.tracks.iter().map(|&i| (i, Unplaced::Missing)));
                    continue;
                }
            };
            let ext = g
                .path
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_default();
            let first = g.tracks.first().and_then(|&i| tracks.get(i));
            let rel = match first {
                Some(t) if !g.image => naming::relative_path(format, &TrackFields(t), &ext),
                _ => {
                    let all: Vec<&TrackInfo> =
                        g.tracks.iter().filter_map(|&i| tracks.get(i)).collect();
                    naming::relative_path(format, &ImageFields(all), &ext)
                }
            };
            let Some(rel) = rel else {
                self.unplaced
                    .extend(g.tracks.iter().map(|&i| (i, Unplaced::EmptyName)));
                continue;
            };
            let natural = match self.opts.mode {
                Mode::Rename => match rel.file_name() {
                    Some(name) => g.dir.join(name),
                    None => continue,
                },
                Mode::Move | Mode::Copy => {
                    let real = self.disk.real_case(&self.root.join(&rel));
                    spell(&mut spelled, &real)
                }
            };
            g.size = size;
            g.disk_name = disk_name;
            g.natural = natural.clone();
            g.dest = natural;
            live.push(g);
        }
        // Deterministic order: by destination, then source (the first keeps the plain
        // name when several want one).
        live.sort_by(|a, b| {
            key_of(&a.natural)
                .cmp(&key_of(&b.natural))
                .then_with(|| a.key.cmp(&b.key))
        });
        self.by_key = live
            .iter()
            .enumerate()
            .map(|(i, g)| (g.key.clone(), i))
            .collect();
        self.by_stem.clear();
        for (i, g) in live.iter().enumerate() {
            self.by_stem
                .entry((g.dir_key.clone(), g.stem_key.clone()))
                .or_insert(i);
        }
        self.groups = live;
    }

    /// The distinct folders of the groups, by key.
    fn group_dirs(&self) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut dirs: Vec<(String, PathBuf)> = self
            .groups
            .iter()
            .filter(|g| seen.insert(g.dir_key.clone()))
            .map(|g| (g.dir_key.clone(), g.dir.clone()))
            .collect();
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        dirs.into_iter().map(|(_, d)| d).collect()
    }

    /// The group in `dir_key` whose stem is `stem_key`.
    fn group_by_stem(&self, dir_key: &str, stem_key: &str) -> Option<usize> {
        self.by_stem
            .get(&(dir_key.to_owned(), stem_key.to_owned()))
            .copied()
    }

    /// Same-stem lyrics and correction files.
    fn find_sides(&mut self) {
        for dir in self.group_dirs() {
            let dkey = dir_key(&dir);
            for (path, key, size) in self.disk.files(&dir) {
                let ext = ext_lower(&path);
                if !SIDE_EXTENSIONS.contains(&ext.as_str()) || self.by_key.contains_key(&key) {
                    continue;
                }
                let stem = stem_key_of(&path);
                let Some(g) = self.group_by_stem(&dkey, &stem) else {
                    continue;
                };
                self.add_side(g, path, key, size, Vec::new());
            }
        }
    }

    fn add_side(
        &mut self,
        g: usize,
        path: PathBuf,
        key: String,
        size: u64,
        cue: Vec<(String, usize)>,
    ) {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.taken.insert(key.clone());
        let i = self.sides.len();
        self.sides.push(Side {
            path,
            key,
            ext,
            size,
            cue,
            dest: PathBuf::new(),
            notes: Vec::new(),
        });
        if let Some(group) = self.groups.get_mut(g) {
            group.sides.push(i);
        }
    }

    /// CUE sheets in the groups' folders: a sheet naming only its same-stem file is a
    /// side file of it; one naming several files (or files elsewhere) is a sheet; one
    /// naming nothing on disk is a side file by stem, else a folder file.
    fn find_sheets(&mut self) {
        for dir in self.group_dirs() {
            let dkey = dir_key(&dir);
            for (path, key, size) in self.disk.files(&dir) {
                if !sheets::is_cue(&path) || self.taken.contains(&key) {
                    continue;
                }
                let stem = stem_key_of(&path);
                let mut refs: Vec<(String, usize)> = Vec::new();
                let mut foreign = false;
                if let Ok(s) = sheets::read_sheet(&path) {
                    for f in &s.files {
                        let Some(target) = sheets::resolve_file(&dir, &f.path) else {
                            continue;
                        };
                        match self.by_key.get(&key_of(&target)) {
                            Some(&g) => refs.push((f.path.clone(), g)),
                            None => foreign = true,
                        }
                    }
                }
                if refs.is_empty() && !foreign {
                    if let Some(g) = self.group_by_stem(&dkey, &stem) {
                        self.add_side(g, path, key, size, Vec::new());
                    }
                    continue;
                }
                let only = refs.first().map(|r| r.1);
                let single = !foreign && refs.iter().all(|r| Some(r.1) == only);
                let own_stem = |g: usize| {
                    self.groups
                        .get(g)
                        .is_some_and(|x| x.stem_key == stem && x.dir_key == dkey)
                };
                if let Some(g) = only.filter(|&g| single && own_stem(g)) {
                    self.add_side(g, path, key, size, refs);
                    continue;
                }
                self.taken.insert(key.clone());
                self.sheets.push(Sheet {
                    path,
                    key,
                    size,
                    refs,
                    foreign,
                    follows: false,
                    skip: None,
                    dest: PathBuf::new(),
                    notes: Vec::new(),
                });
            }
        }
    }

    /// Folder files of the groups' folders.
    fn find_folder_files(&mut self) {
        for dir in self.group_dirs() {
            let key = dir_key(&dir);
            let mut folder = Folder {
                dir: dir.clone(),
                key,
                audio: Vec::new(),
                files: Vec::new(),
                active: false,
                target: None,
            };
            for (path, fkey, size) in self.disk.files(&dir) {
                if is_audio(&path) && !sheets::is_cue(&path) {
                    folder.audio.push(fkey);
                    continue;
                }
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let ext = ext_lower(&path);
                if !FOLDER_EXTENSIONS.contains(&ext.as_str())
                    || self.taken.contains(&fkey)
                    || self.by_key.contains_key(&fkey)
                    || name.to_lowercase().starts_with(TEMP_PREFIX)
                {
                    continue;
                }
                folder.files.push(self.files.len());
                self.files.push(FolderFile {
                    path,
                    key: fkey,
                    name,
                    size,
                    playlist: matches!(ext.as_str(), "m3u" | "m3u8"),
                    skip: None,
                    dest: PathBuf::new(),
                    notes: Vec::new(),
                });
            }
            self.folders.push(folder);
        }
    }

    /// Sources that move away under the current decisions (none when copying).
    fn vacating(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        if self.opts.mode == Mode::Copy {
            return out;
        }
        for g in self.groups.iter().filter(|g| g.skip.is_none()) {
            if key_of(&g.dest) != g.key {
                out.insert(g.key.clone());
            }
            out.extend(
                g.sides
                    .iter()
                    .filter_map(|&s| self.sides.get(s))
                    .filter(|s| key_of(&s.dest) != s.key)
                    .map(|s| s.key.clone()),
            );
        }
        out.extend(
            self.sheets
                .iter()
                .filter(|s| s.follows && s.skip.is_none() && key_of(&s.dest) != s.key)
                .map(|s| s.key.clone()),
        );
        for f in &self.folders {
            if f.active {
                out.extend(
                    f.files
                        .iter()
                        .filter_map(|&i| self.files.get(i))
                        .filter(|x| x.skip.is_none())
                        .map(|x| x.key.clone()),
                );
            }
        }
        out
    }

    /// Rounds of decisions until they settle (see the module docs).
    fn resolve(&mut self) {
        let mut sources: HashSet<String> = self.groups.iter().map(|g| g.key.clone()).collect();
        sources.extend(self.sides.iter().map(|s| s.key.clone()));
        sources.extend(self.sheets.iter().map(|s| s.key.clone()));
        sources.extend(self.files.iter().map(|f| f.key.clone()));
        // Optimistic start: every sheet that could follow does, every folder qualifies.
        for s in &mut self.sheets {
            s.follows = !s.foreign;
        }
        for f in &mut self.folders {
            f.active = true;
        }
        let limit = self.groups.len() + self.sheets.len() + self.folders.len() + 4;
        for _ in 0..limit {
            let vacating = self.vacating();
            let skipped = self.groups.iter().filter(|g| g.skip.is_some()).count();
            self.round(&vacating, &sources);
            let now = self.groups.iter().filter(|g| g.skip.is_some()).count();
            if now == skipped && self.vacating() == vacating {
                break;
            }
        }
    }

    fn round(&mut self, vacating: &HashSet<String>, sources: &HashSet<String>) {
        let round = Round { vacating, sources };
        let mut claims = Claims::default();
        for gi in 0..self.groups.len() {
            self.resolve_group(gi, &round, &mut claims);
        }
        for si in 0..self.sheets.len() {
            self.resolve_sheet(si, &round, &mut claims);
        }
        for fi in 0..self.folders.len() {
            self.resolve_folder(fi, &round, &mut claims);
        }
    }

    fn resolve_group(&mut self, gi: usize, round: &Round<'_>, claims: &mut Claims) {
        let Some(g) = self.groups.get(gi) else {
            return;
        };
        if g.skip.is_some() {
            return;
        }
        let own = g.key.clone();
        let natural = g.natural.clone();
        let same_key = key_of(&natural) == own;
        let in_place = match self.opts.mode {
            Mode::Copy => same_key,
            Mode::Move | Mode::Rename => {
                same_key
                    && natural
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy() == g.disk_name)
            }
        };
        if in_place {
            self.groups[gi].skip = Some(Skip::InPlace);
            return;
        }
        let members: Vec<(String, String)> = std::iter::once((String::new(), own.clone()))
            .chain(
                g.sides
                    .iter()
                    .filter_map(|&s| self.sides.get(s))
                    .map(|s| (s.ext.clone(), s.key.clone())),
            )
            .collect();
        let d = self.decide(&natural, &members, round, claims);
        if d.skip.is_none() {
            for (m, _) in &members {
                claims.claim(&member_path(&d.dest, m));
            }
        }
        let side_ids = self.groups[gi].sides.clone();
        for (n, &s) in side_ids.iter().enumerate() {
            if let Some(side) = self.sides.get_mut(s) {
                side.dest = member_path(&d.dest, &side.ext);
                side.notes = d.notes.clone();
                if d.replaced.get(n + 1).copied().unwrap_or(false) {
                    side.notes.push(Note::Overwrites);
                }
                if key_of(&side.dest) == side.key && side.dest.file_name() != side.path.file_name()
                {
                    side.notes.push(Note::CaseOnly);
                }
            }
        }
        let g = &mut self.groups[gi];
        g.skip = d.skip;
        g.notes = d.notes;
        if d.replaced.first().copied().unwrap_or(false) {
            g.notes.push(Note::Overwrites);
        }
        if g.skip.is_none() && key_of(&d.dest) == g.key {
            g.notes.push(Note::CaseOnly);
        }
        g.dest = d.dest;
    }

    fn resolve_sheet(&mut self, si: usize, round: &Round<'_>, claims: &mut Claims) {
        let Some(s) = self.sheets.get(si) else {
            return;
        };
        let mut target: Option<PathBuf> = None;
        let mut follows = !s.foreign;
        for &(_, g) in &s.refs {
            let dir = match self.groups.get(g).map(|g| (g.skip, g)) {
                Some((None, g)) => g.dest.parent(),
                Some((Some(Skip::InPlace), g)) => g.path.parent(),
                _ => {
                    follows = false;
                    break;
                }
            };
            let dir = dir.map(Path::to_path_buf).unwrap_or_default();
            match &target {
                None => target = Some(dir),
                Some(t) if dir_key(t) == dir_key(&dir) => {}
                Some(_) => {
                    follows = false;
                    break;
                }
            }
        }
        let name = s
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        let own = s.key.clone();
        let mut decision = None;
        if let (true, Some(t)) = (follows, &target) {
            let natural = t.join(&name);
            let same_key = key_of(&natural) == own;
            let in_place = same_key && natural.file_name() == s.path.file_name();
            if same_key && self.opts.mode == Mode::Copy {
                // Copied next to itself: a numbered copy names the copies, when their
                // names change at all.
                let renamed = !cue_refs(&s.refs, &self.groups).is_empty();
                let d = if renamed {
                    self.decide(&natural, &[(String::new(), String::new())], round, claims)
                } else {
                    Decision {
                        skip: Some(Skip::InPlace),
                        dest: natural,
                        notes: Vec::new(),
                        replaced: vec![false],
                    }
                };
                if d.skip.is_none() {
                    claims.claim(&d.dest);
                }
                decision = Some(d);
            } else if in_place {
                // Its files go to its own folder under the same name: it stays as it is
                // (a rename of its files is still written into it, see `finish`).
                claims.claim(&natural);
                decision = Some(Decision {
                    skip: None,
                    dest: natural,
                    notes: Vec::new(),
                    replaced: vec![false],
                });
            } else {
                let members = [(String::new(), own)];
                let d = self.decide(&natural, &members, round, claims);
                if d.skip.is_none() {
                    claims.claim(&d.dest);
                }
                decision = Some(d);
            }
        }
        let sheet = &mut self.sheets[si];
        sheet.follows = follows;
        match decision {
            Some(d) => {
                sheet.skip = d.skip;
                sheet.notes = d.notes;
                if d.replaced.first().copied().unwrap_or(false) {
                    sheet.notes.push(Note::Overwrites);
                }
                if sheet.skip.is_none()
                    && key_of(&d.dest) == sheet.key
                    && d.dest.file_name() != sheet.path.file_name()
                {
                    sheet.notes.push(Note::CaseOnly);
                }
                sheet.dest = d.dest;
            }
            None => {
                sheet.skip = None;
                sheet.notes.clear();
            }
        }
        // A split image does not go without its sheet.
        if !(sheet.follows && matches!(sheet.skip, None | Some(Skip::InPlace))) {
            let refs: Vec<usize> = sheet.refs.iter().map(|r| r.1).collect();
            for g in refs {
                if let Some(group) = self.groups.get_mut(g) {
                    if group.image && group.skip.is_none() {
                        group.skip = Some(Skip::SheetStays);
                    }
                }
            }
        }
    }

    fn resolve_folder(&mut self, fi: usize, round: &Round<'_>, claims: &mut Claims) {
        let Some(folder) = self.folders.get(fi) else {
            return;
        };
        // Every audio file of the folder goes, all to one other folder.
        let mut target: Option<PathBuf> = None;
        let mut active = !folder.audio.is_empty();
        for k in &folder.audio {
            let Some(g) = self
                .by_key
                .get(k)
                .and_then(|&g| self.groups.get(g))
                .filter(|g| g.skip.is_none())
            else {
                active = false;
                break;
            };
            let dir = g.dest.parent().map(Path::to_path_buf).unwrap_or_default();
            match &target {
                None => target = Some(dir),
                Some(t) if dir_key(t) == dir_key(&dir) => {}
                Some(_) => {
                    active = false;
                    break;
                }
            }
        }
        if target.as_ref().is_some_and(|t| dir_key(t) == folder.key) {
            active = false;
        }
        let files = folder.files.clone();
        let folder = &mut self.folders[fi];
        folder.active = active;
        folder.target = target.clone();
        let Some(target) = target.filter(|_| active) else {
            return;
        };
        for i in files {
            let Some(f) = self.files.get(i) else {
                continue;
            };
            let natural = target.join(&f.name);
            let members = [(String::new(), f.key.clone())];
            let d = self.decide(&natural, &members, round, claims);
            if d.skip.is_none() {
                claims.claim(&d.dest);
            }
            let f = &mut self.files[i];
            f.skip = d.skip;
            f.notes = d.notes;
            if d.replaced.first().copied().unwrap_or(false) {
                f.notes.push(Note::Overwrites);
            }
            f.dest = d.dest;
        }
    }

    /// Decides where `natural` (with its members: extension of a side file as written,
    /// `""` for the file itself, and each member's own source key) goes.
    fn decide(
        &mut self,
        natural: &Path,
        members: &[(String, String)],
        round: &Round<'_>,
        claims: &Claims,
    ) -> Decision {
        let skip = |s: Skip| Decision {
            skip: Some(s),
            dest: natural.to_path_buf(),
            notes: Vec::new(),
            replaced: vec![false; members.len()],
        };
        let Some(dir) = natural.parent() else {
            return skip(Skip::Blocked);
        };
        if self.folder_blocked(dir, claims) {
            return skip(Skip::Blocked);
        }
        self.disk.load(dir);
        let obstacles = |dest: &Path| -> Vec<Obstacle> {
            members
                .iter()
                .map(|(ext, own)| self.obstacle(&member_path(dest, ext), own, round, claims))
                .collect()
        };
        let first = obstacles(natural);
        if first.contains(&Obstacle::Folder) {
            return skip(Skip::Blocked);
        }
        let plan = first
            .iter()
            .any(|o| matches!(o, Obstacle::Plan | Obstacle::Stays));
        let disk = first.contains(&Obstacle::Disk);
        let policy = self.opts.existing;
        let mut notes = Vec::new();
        let mut replaced = vec![false; members.len()];
        let mut dest = natural.to_path_buf();
        if plan || (disk && policy == Existing::KeepBoth) {
            dest = naming::unique(natural, |cand| {
                obstacles(cand).iter().any(|o| *o != Obstacle::Free)
            });
            if obstacles(&dest).iter().any(|o| *o != Obstacle::Free) {
                return skip(Skip::Exists);
            }
            notes.push(if plan { Note::Numbered } else { Note::KeptBoth });
        } else if disk {
            match policy {
                Existing::Skip => return skip(Skip::Exists),
                Existing::Overwrite | Existing::KeepBoth => {
                    replaced = first.iter().map(|o| *o == Obstacle::Disk).collect();
                }
            }
        }
        if members
            .iter()
            .any(|(ext, _)| too_long(&member_path(&dest, ext)))
        {
            return skip(Skip::TooLong);
        }
        Decision {
            skip: None,
            dest,
            notes,
            replaced,
        }
    }

    /// What occupies `dest` for a member whose own source is `own` (its folder must be
    /// loaded).
    fn obstacle(&self, dest: &Path, own: &str, round: &Round<'_>, claims: &Claims) -> Obstacle {
        let key = key_of(dest);
        if claims.files.contains(&key) {
            return Obstacle::Plan;
        }
        if claims.dirs.contains(&key) {
            return Obstacle::Folder;
        }
        if key == own {
            return Obstacle::Free;
        }
        match self.disk.peek(dest) {
            None => Obstacle::Free,
            Some(e) if e.dir => Obstacle::Folder,
            Some(_) if round.vacating.contains(&key) => Obstacle::Free,
            Some(_) if round.sources.contains(&key) => Obstacle::Stays,
            Some(_) => Obstacle::Disk,
        }
    }

    /// A folder on the way to `dir` (or `dir` itself) is a file: on disk, or one of
    /// this round's destinations.
    fn folder_blocked(&mut self, dir: &Path, claims: &Claims) -> bool {
        // Keys map character for character, so the folders on the way are the key's
        // prefixes up to a separator.
        let key = dir_key(dir);
        let claimed = key
            .match_indices('\\')
            .map(|(i, _)| i)
            .chain(std::iter::once(key.len()))
            .any(|i| key.get(..i).is_some_and(|k| claims.files.contains(k)));
        if claimed {
            return true;
        }
        // The disk does not change while planning: once per folder.
        if let Some(&b) = self.blocked.get(&key) {
            return b;
        }
        let mut found = false;
        let mut d = Some(dir);
        while let Some(x) = d {
            if x.file_name().is_none() {
                break;
            }
            if self.disk.get(x).is_some_and(|e| !e.dir) {
                found = true;
                break;
            }
            d = x.parent();
        }
        self.blocked.insert(key, found);
        found
    }

    /// The ops, their order and what stays behind.
    fn finish(mut self) -> Plan {
        let mode = self.opts.mode;
        let mut ops: Vec<Op> = Vec::new();
        let mut audio_op: Vec<usize> = vec![usize::MAX; self.groups.len()];
        for (gi, g) in self.groups.iter().enumerate() {
            audio_op[gi] = ops.len();
            ops.push(Op {
                role: Role::Audio,
                from: g.path.clone(),
                to: if g.skip.is_some() {
                    g.natural.clone()
                } else {
                    g.dest.clone()
                },
                size: g.size,
                skip: g.skip,
                notes: if g.skip.is_some() {
                    Vec::new()
                } else {
                    g.notes.clone()
                },
                owners: Vec::new(),
                tracks: g.tracks.clone(),
                rewrite: None,
                refs: Vec::new(),
                park: false,
            });
            for &si in &g.sides {
                let Some(s) = self.sides.get(si) else {
                    continue;
                };
                let refs = cue_refs(&s.cue, &self.groups);
                let skip = match g.skip {
                    None if refs.is_empty()
                        && key_of(&s.dest) == s.key
                        && s.dest.file_name() == s.path.file_name() =>
                    {
                        Some(Skip::InPlace)
                    }
                    None => None,
                    Some(Skip::InPlace) => Some(Skip::InPlace),
                    Some(_) => Some(Skip::OwnerStays),
                };
                let dest = if skip.is_some() {
                    member_path(&g.natural, &s.ext)
                } else {
                    s.dest.clone()
                };
                ops.push(Op {
                    role: Role::Side,
                    from: s.path.clone(),
                    to: dest,
                    size: s.size,
                    skip,
                    notes: if skip.is_some() {
                        Vec::new()
                    } else {
                        s.notes.clone()
                    },
                    owners: vec![audio_op[gi]],
                    tracks: Vec::new(),
                    rewrite: (!refs.is_empty()).then_some(Rewrite::Cue),
                    refs,
                    park: false,
                });
            }
        }
        let mut left: Vec<(PathBuf, Left)> = Vec::new();
        for s in &self.sheets {
            if !s.follows {
                // Only worth telling when some of its files move.
                if s.refs
                    .iter()
                    .any(|r| self.groups.get(r.1).is_some_and(|g| g.skip.is_none()))
                {
                    left.push((s.path.clone(), Left::SheetSplit));
                }
                continue;
            }
            let refs = cue_refs(&s.refs, &self.groups);
            let mut owners: Vec<usize> = s.refs.iter().map(|r| audio_op[r.1]).collect();
            owners.sort_unstable();
            owners.dedup();
            let unchanged = s.dest == s.path;
            if unchanged && refs.is_empty() {
                continue;
            }
            ops.push(Op {
                role: Role::Sheet,
                from: s.path.clone(),
                to: s.dest.clone(),
                size: s.size,
                skip: s.skip,
                notes: s.notes.clone(),
                owners,
                tracks: Vec::new(),
                rewrite: (!refs.is_empty()).then_some(Rewrite::Cue),
                refs,
                park: false,
            });
        }
        // Folder files: playlists are rewritten against every file's destination.
        let moved: HashMap<String, PathBuf> = ops
            .iter()
            .filter(|o| o.ready())
            .map(|o| (key_of(&o.from), o.to.clone()))
            .chain(
                self.folders
                    .iter()
                    .filter(|f| f.active)
                    .flat_map(|f| f.files.iter())
                    .filter_map(|&i| self.files.get(i))
                    .filter(|f| f.skip.is_none())
                    .map(|f| (f.key.clone(), f.dest.clone())),
            )
            .collect();
        for folder in &self.folders {
            if !folder.active {
                let moving = folder.audio.iter().any(|k| {
                    self.by_key
                        .get(k)
                        .and_then(|&g| self.groups.get(g))
                        .is_some_and(|g| {
                            g.skip.is_none()
                                && dir_key(g.dest.parent().unwrap_or(Path::new(""))) != folder.key
                        })
                });
                if moving {
                    left.extend(
                        folder
                            .files
                            .iter()
                            .filter_map(|&i| self.files.get(i))
                            .map(|f| (f.path.clone(), Left::FolderSplit)),
                    );
                }
                continue;
            }
            let mut owners: Vec<usize> = folder
                .audio
                .iter()
                .filter_map(|k| self.by_key.get(k))
                .map(|&g| audio_op[g])
                .collect();
            owners.sort_unstable();
            for &i in &folder.files {
                let Some(f) = self.files.get(i) else {
                    continue;
                };
                let refs = if f.playlist && f.skip.is_none() {
                    playlist_refs(&f.path, &folder.dir, f.dest.parent(), &moved)
                } else {
                    Vec::new()
                };
                ops.push(Op {
                    role: Role::Folder,
                    from: f.path.clone(),
                    to: f.dest.clone(),
                    size: f.size,
                    skip: f.skip,
                    notes: f.notes.clone(),
                    owners: owners.clone(),
                    tracks: Vec::new(),
                    rewrite: (!refs.is_empty()).then_some(Rewrite::Playlist),
                    refs,
                    park: false,
                });
            }
        }
        // Execution order.
        let moves: Vec<Move> = ops
            .iter()
            .map(|o| Move {
                active: o.ready(),
                from: key_of(&o.from),
                to: key_of(&o.to),
                after: o.owners.clone(),
            })
            .collect();
        let (order, parked) = order(&moves, mode != Mode::Copy);
        for (op, park) in ops.iter_mut().zip(parked) {
            op.park = park;
        }
        self.unplaced.sort_by_key(|u| u.0);
        Plan {
            mode,
            root: self.root,
            ops,
            order,
            unplaced: self.unplaced,
            left,
        }
    }
}

/// `dest` for a member: the file itself (`ext` empty) or a side file with that
/// extension.
fn member_path(dest: &Path, ext: &str) -> PathBuf {
    if ext.is_empty() {
        dest.to_path_buf()
    } else {
        dest.with_extension(ext)
    }
}

/// `path` with each new folder spelled as the first destination naming it
/// (case-insensitively) spelled it, so that one folder gets one spelling.
fn spell(spelled: &mut HashMap<String, PathBuf>, path: &Path) -> PathBuf {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    let mut out = PathBuf::new();
    for c in dir.components() {
        out.push(c.as_os_str());
        if let Component::Normal(_) = c {
            let key = dir_key(&out);
            match spelled.get(&key) {
                Some(first) => out = first.clone(),
                None => {
                    spelled.insert(key, out.clone());
                }
            }
        }
    }
    out.push(name);
    out
}

fn stem_key_of(path: &Path) -> String {
    path.file_stem()
        .map(|s| fs_key(&s.to_string_lossy()))
        .unwrap_or_default()
}

/// (`FILE` name as written, new file name) for the files of a sheet whose name
/// changes (the sheet ends up next to them).
fn cue_refs(refs: &[(String, usize)], groups: &[Group]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (written, g) in refs {
        let Some(group) = groups.get(*g).filter(|g| g.skip.is_none()) else {
            continue;
        };
        let Some(name) = group
            .dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            continue;
        };
        if *written != name && !out.iter().any(|(w, _)| w == written) {
            out.push((written.clone(), name));
        }
    }
    out
}

/// (entry as written, new entry) of a playlist's entries whose target moves or whose
/// relative path changes with the playlist's folder.
fn playlist_refs(
    path: &Path,
    from_dir: &Path,
    to_dir: Option<&Path>,
    moved: &HashMap<String, PathBuf>,
) -> Vec<(String, String)> {
    let Some(to_dir) = to_dir else {
        return Vec::new();
    };
    let too_big = std::fs::metadata(path).map_or(true, |m| m.len() > MAX_PLAYLIST_BYTES);
    if too_big {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let (content, _) = text::decode(&bytes);
    text::playlist_refs(&content, from_dir, to_dir, &|abs: &str| {
        moved.get(&fs_key(abs)).map(|p| path_text(p))
    })
}

// ---- order --------------------------------------------------------------------------

/// A node of [`order`]'s walk: the move, its dependencies (with "waits for its
/// source to vacate"), the next dependency to visit.
type Frame = (usize, Vec<(usize, bool)>, usize);

/// A move for [`order`].
pub(super) struct Move {
    /// Takes part (inactive moves are left out, and nothing waits for them).
    pub active: bool,
    /// [`fs_key`] of its source and destination.
    pub from: String,
    pub to: String,
    /// Moves that must run first.
    pub after: Vec<usize>,
}

/// The active moves in an order where each runs after those in its `after` and, with
/// `vacate`, after the move whose source is its destination; and which moves park
/// their source under a temporary name first, to break cycles of such waits (a swap
/// `a → b`, `b → a` parks one of them).
pub(super) fn order(moves: &[Move], vacate: bool) -> (Vec<usize>, Vec<bool>) {
    let mut source: HashMap<&str, usize> = HashMap::new();
    if vacate {
        for (i, m) in moves.iter().enumerate().filter(|(_, m)| m.active) {
            source.insert(m.from.as_str(), i);
        }
    }
    let deps = |i: usize| -> Vec<(usize, bool)> {
        let Some(m) = moves.get(i) else {
            return Vec::new();
        };
        let mut out: Vec<(usize, bool)> = m
            .after
            .iter()
            .filter(|&&a| moves.get(a).is_some_and(|x| x.active))
            .map(|&a| (a, false))
            .collect();
        if let Some(&b) = source.get(m.to.as_str()) {
            if b != i {
                out.push((b, true));
            }
        }
        out
    };
    // 0 = new, 1 = on the stack, 2 = placed.
    let mut state = vec![0u8; moves.len()];
    let mut parked = vec![false; moves.len()];
    let mut out = Vec::with_capacity(moves.len());
    for start in 0..moves.len() {
        if state[start] != 0 || !moves[start].active {
            continue;
        }
        state[start] = 1;
        let mut stack: Vec<Frame> = vec![(start, deps(start), 0)];
        while let Some(top) = stack.last_mut() {
            let (node, list, next) = (top.0, &top.1, top.2);
            if let Some(&(d, vacates)) = list.get(next) {
                top.2 += 1;
                match state[d] {
                    0 => {
                        state[d] = 1;
                        stack.push((d, deps(d), 0));
                    }
                    // A cycle: `d` moves its source aside first, so `node` need not
                    // wait for it.
                    1 if vacates => parked[d] = true,
                    _ => {}
                }
            } else {
                state[node] = 2;
                out.push(node);
                stack.pop();
            }
        }
    }
    (out, parked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mv(from: &str, to: &str, after: &[usize]) -> Move {
        Move {
            active: true,
            from: from.into(),
            to: to.into(),
            after: after.to_vec(),
        }
    }

    #[test]
    fn chains_run_from_their_free_end() {
        // a → b, b → c, c → d: c first, then b, then a.
        let moves = [mv("a", "b", &[]), mv("b", "c", &[]), mv("c", "d", &[])];
        let (order, parked) = order(&moves, true);
        assert_eq!(order, vec![2, 1, 0]);
        assert!(parked.iter().all(|p| !p));
        // Copying never waits for sources.
        let (order, _) = super::order(&moves, false);
        assert_eq!(order, vec![0, 1, 2]);
    }

    #[test]
    fn cycles_park_one_source() {
        let moves = [mv("a", "b", &[]), mv("b", "a", &[])];
        let (order, parked) = order(&moves, true);
        assert_eq!(order, vec![1, 0]);
        assert_eq!(parked, vec![true, false]);
        let moves = [mv("a", "b", &[]), mv("b", "c", &[]), mv("c", "a", &[])];
        let (order, parked) = super::order(&moves, true);
        assert_eq!(order.len(), 3);
        assert_eq!(parked.iter().filter(|p| **p).count(), 1);
        // The parked one runs last of its cycle.
        let p = parked.iter().position(|p| *p).unwrap();
        assert_eq!(order.last(), Some(&p));
        // A case-only rename does not wait for itself.
        let (order, parked) = super::order(&[mv("x", "x", &[])], true);
        assert_eq!((order, parked), (vec![0], vec![false]));
    }

    #[test]
    fn owners_go_first_and_inactive_moves_are_left_out() {
        let mut side = mv("s", "t", &[1]);
        side.active = true;
        let mut skipped = mv("q", "r", &[]);
        skipped.active = false;
        let moves = [side, mv("a", "b", &[]), skipped, mv("z", "q", &[2])];
        let (order, _) = order(&moves, true);
        assert_eq!(order, vec![1, 0, 3]);
    }

    #[test]
    fn long_paths_and_names() {
        let ok = format!(r"C:\{}", "a".repeat(250));
        assert!(!too_long(Path::new(&ok)));
        let name = format!(r"C:\{}", "a".repeat(256));
        assert!(too_long(Path::new(&name)));
        let deep = format!(r"C:\{0}\{0}", "b".repeat(130));
        assert!(too_long(Path::new(&deep)));
        // UTF-16 units: a character outside the BMP counts twice.
        let astral = format!(r"C:\{}", "\u{1F3B5}".repeat(128));
        assert!(too_long(Path::new(&astral)));
    }

    #[test]
    fn image_names_come_from_shared_values() {
        let t = |n: u32, title: &str, artist: &str| TrackInfo {
            path: r"C:\M\CDImage.flac".into(),
            subsong: n,
            title: title.into(),
            artist: artist.into(),
            album: "Low Tide Radio".into(),
            date: "2019".into(),
            track_no: n,
            ..Default::default()
        };
        let tracks = [
            t(1, "One", "Northern Static"),
            t(2, "Two", "Northern Static"),
        ];
        let f = ImageFields(tracks.iter().collect());
        assert_eq!(f.field("title").as_deref(), Some("Low Tide Radio"));
        assert_eq!(f.field("tracknumber"), None);
        assert_eq!(f.field("artist").as_deref(), Some("Northern Static"));
        assert_eq!(f.field("date").as_deref(), Some("2019"));
        let mixed = [t(1, "One", "A"), t(2, "Two", "B")];
        let f = ImageFields(mixed.iter().collect());
        assert_eq!(f.field("artist"), None);
        let various = [
            TrackInfo {
                album_artist: "Various".into(),
                ..t(1, "One", "A")
            },
            TrackInfo {
                album_artist: "Various".into(),
                ..t(2, "Two", "B")
            },
        ];
        let f = ImageFields(various.iter().collect());
        assert_eq!(f.field("artist").as_deref(), Some("Various"));
        let untitled = [TrackInfo {
            album: String::new(),
            ..t(1, "One", "A")
        }];
        let f = ImageFields(untitled.iter().collect());
        assert_eq!(f.field("title").as_deref(), Some("CDImage"));
    }
}
