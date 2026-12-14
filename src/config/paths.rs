//! Data and cache directory resolution (normal, portable and test modes).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// config.toml, state.toml, playlists\, library.db, eq\, logs\
    pub data: PathBuf,
    /// Disk caches (album art, …)
    pub cache: PathBuf,
    pub portable: bool,
}

impl Paths {
    /// Resolution order: `LOREM_HOME` (tests) → `portable.txt` next to the exe →
    /// `%APPDATA%\Lorem` + `%LOCALAPPDATA%\Lorem`.
    pub fn resolve() -> Paths {
        let exe = std::env::current_exe().ok();
        let exe_dir = exe.as_deref().and_then(Path::parent);
        let portable_txt = exe_dir.is_some_and(|d| d.join("portable.txt").is_file());
        Paths::resolve_with(
            std::env::var_os("LOREM_HOME").as_deref(),
            exe_dir,
            portable_txt,
            std::env::var_os("APPDATA").as_deref(),
            std::env::var_os("LOCALAPPDATA").as_deref(),
        )
    }

    /// [`Paths::resolve`] with its inputs given: `LOREM_HOME`, the folder of
    /// the executable and whether `portable.txt` is in it, `APPDATA` and
    /// `LOCALAPPDATA`. Portable mode (README §17.1) keeps everything — the
    /// caches too — under `<exe folder>\data\`.
    pub fn resolve_with(
        lorem_home: Option<&OsStr>,
        exe_dir: Option<&Path>,
        portable_txt: bool,
        appdata: Option<&OsStr>,
        local_appdata: Option<&OsStr>,
    ) -> Paths {
        if let Some(home) = lorem_home {
            let data = PathBuf::from(home);
            return Paths {
                cache: data.join("cache"),
                data,
                portable: false,
            };
        }
        if let Some(dir) = exe_dir.filter(|_| portable_txt) {
            let data = dir.join("data");
            return Paths {
                cache: data.join("cache"),
                data,
                portable: true,
            };
        }
        let appdata = appdata
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let local = local_appdata
            .map(PathBuf::from)
            .unwrap_or_else(|| appdata.clone());
        Paths {
            data: appdata.join("Lorem"),
            cache: local.join("Lorem"),
            portable: false,
        }
    }

    pub fn for_dir(dir: &Path) -> Paths {
        Paths {
            data: dir.to_path_buf(),
            cache: dir.join("cache"),
            portable: false,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.data.join("config.toml")
    }

    pub fn state_file(&self) -> PathBuf {
        self.data.join("state.toml")
    }

    pub fn playlists_dir(&self) -> PathBuf {
        self.data.join("playlists")
    }

    pub fn library_db(&self) -> PathBuf {
        self.data.join("library.db")
    }

    pub fn eq_dir(&self) -> PathBuf {
        self.data.join("eq")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data.join("logs")
    }

    pub fn art_cache_dir(&self) -> PathBuf {
        self.cache.join("art")
    }

    /// Undo journals of the file organizer (Faz 22): a run's journal stays
    /// until its window closes; startup keeps the result of any left over.
    pub fn organize_dir(&self) -> PathBuf {
        self.data.join("organize")
    }

    /// Resume points of long tracks (Faz 24).
    pub fn positions_file(&self) -> PathBuf {
        self.data.join("positions.tsv")
    }

    /// Results of the health center's file checks (Faz 23).
    pub fn health_cache_file(&self) -> PathBuf {
        self.cache.join("health.tsv")
    }

    /// Radio browser country and tag lists (README §14.2: 24-hour cache).
    pub fn radio_cache_dir(&self) -> PathBuf {
        self.cache.join("radio")
    }

    /// Seekbar waveforms (`audio::waveform::WaveformCache`).
    pub fn waveform_dir(&self) -> PathBuf {
        self.cache.join("waveforms")
    }

    /// AutoEQ's headphone index for the Parametric EQ window (Faz 26: 7-day cache).
    pub fn autoeq_cache_dir(&self) -> PathBuf {
        self.cache.join("autoeq")
    }

    /// Creates the directories that must exist.
    pub fn ensure(&self) {
        for d in [
            self.data.clone(),
            self.playlists_dir(),
            self.eq_dir(),
            self.logs_dir(),
            self.cache.clone(),
        ] {
            let _ = std::fs::create_dir_all(d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_dir_layout() {
        let p = Paths::for_dir(Path::new("C:\\x"));
        assert_eq!(p.config_file(), PathBuf::from("C:\\x\\config.toml"));
        assert_eq!(p.art_cache_dir(), PathBuf::from("C:\\x\\cache\\art"));
        assert_eq!(p.waveform_dir(), PathBuf::from("C:\\x\\cache\\waveforms"));
    }

    /// Every file and folder Lorem keeps (the lyrics cache is a table in
    /// `library.db`).
    fn all(p: &Paths) -> Vec<PathBuf> {
        vec![
            p.data.clone(),
            p.cache.clone(),
            p.config_file(),
            p.state_file(),
            p.playlists_dir(),
            p.library_db(),
            p.eq_dir(),
            p.logs_dir(),
            p.art_cache_dir(),
            p.radio_cache_dir(),
            p.waveform_dir(),
            p.autoeq_cache_dir(),
        ]
    }

    const EXE_DIR: &str = r"D:\Apps\Lorem Portable";
    const APPDATA: &str = r"C:\Users\u\AppData\Roaming";
    const LOCAL: &str = r"C:\Users\u\AppData\Local";

    #[test]
    fn portable_mode_keeps_everything_next_to_the_exe() {
        let p = Paths::resolve_with(
            None,
            Some(Path::new(EXE_DIR)),
            true,
            Some(OsStr::new(APPDATA)),
            Some(OsStr::new(LOCAL)),
        );
        assert!(p.portable);
        let data = Path::new(EXE_DIR).join("data");
        assert_eq!(p.data, data);
        assert_eq!(p.cache, data.join("cache"));
        for path in all(&p) {
            assert!(path.starts_with(&data), "{}", path.display());
            assert!(!path.starts_with(APPDATA) && !path.starts_with(LOCAL));
        }
        assert_eq!(p.config_file(), data.join("config.toml"));
        assert_eq!(p.library_db(), data.join("library.db"));
        assert_eq!(p.logs_dir(), data.join("logs"));
        assert_eq!(p.art_cache_dir(), data.join(r"cache\art"));
        assert_eq!(p.radio_cache_dir(), data.join(r"cache\radio"));
        assert_eq!(p.waveform_dir(), data.join(r"cache\waveforms"));
        assert_eq!(p.autoeq_cache_dir(), data.join(r"cache\autoeq"));
    }

    #[test]
    fn normal_mode_uses_the_profile_folders() {
        // Without portable.txt the exe folder plays no part.
        let p = Paths::resolve_with(
            None,
            Some(Path::new(EXE_DIR)),
            false,
            Some(OsStr::new(APPDATA)),
            Some(OsStr::new(LOCAL)),
        );
        assert!(!p.portable);
        assert_eq!(p.data, Path::new(APPDATA).join("Lorem"));
        assert_eq!(p.cache, Path::new(LOCAL).join("Lorem"));
        assert_eq!(
            p.config_file(),
            Path::new(APPDATA).join(r"Lorem\config.toml")
        );
        assert_eq!(p.art_cache_dir(), Path::new(LOCAL).join(r"Lorem\art"));
        assert_eq!(p.waveform_dir(), Path::new(LOCAL).join(r"Lorem\waveforms"));
        for path in all(&p) {
            assert!(!path.starts_with(EXE_DIR), "{}", path.display());
        }
        // No LOCALAPPDATA: the cache goes with the data.
        let p = Paths::resolve_with(None, None, false, Some(OsStr::new(APPDATA)), None);
        assert_eq!(p.cache, Path::new(APPDATA).join("Lorem"));
        // portable.txt without a known exe folder cannot be honoured.
        let p = Paths::resolve_with(None, None, true, Some(OsStr::new(APPDATA)), None);
        assert!(!p.portable);
    }

    #[test]
    fn lorem_home_wins_over_portable_mode() {
        let home = r"C:\Temp\lorem-test";
        let p = Paths::resolve_with(
            Some(OsStr::new(home)),
            Some(Path::new(EXE_DIR)),
            true,
            Some(OsStr::new(APPDATA)),
            Some(OsStr::new(LOCAL)),
        );
        assert_eq!(p, Paths::for_dir(Path::new(home)));
        assert!(!p.portable);
        for path in all(&p) {
            assert!(path.starts_with(home), "{}", path.display());
        }
    }
}
