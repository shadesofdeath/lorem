//! Data and cache directory resolution (normal, portable and test modes).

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
        if let Some(home) = std::env::var_os("LOREM_HOME") {
            let data = PathBuf::from(home);
            return Paths {
                cache: data.join("cache"),
                data,
                portable: false,
            };
        }
        let exe = std::env::current_exe().unwrap_or_default();
        if let Some(dir) = exe.parent() {
            if dir.join("portable.txt").is_file() {
                let data = dir.join("data");
                return Paths {
                    cache: data.join("cache"),
                    data,
                    portable: true,
                };
            }
        }
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let local = std::env::var_os("LOCALAPPDATA")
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

    /// Radio browser country and tag lists (README §14.2: 24-hour cache).
    pub fn radio_cache_dir(&self) -> PathBuf {
        self.cache.join("radio")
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
    }
}
