//! What the app remembers: which archive to open.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

const NAME: &str = "settings.json";

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub archive: Option<PathBuf>,
}

impl Settings {
    /// Without readable settings, the app starts as if it were new.
    pub fn load(folder: &Path) -> Self {
        fs::read(folder.join(NAME))
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder)?;
        // In one step, so a crash or a full disk can't leave half of it.
        let new = folder.join("settings.json.new");
        fs::write(&new, serde_json::to_vec_pretty(self)?)?;
        fs::rename(new, folder.join(NAME))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn are_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("new");
        assert_eq!(Settings::load(&folder), Settings::default());
        let settings = Settings {
            archive: Some("/Volumes/Drive/Hermes Archive".into()),
        };
        settings.save(&folder).unwrap();
        assert_eq!(Settings::load(&folder), settings);
        fs::write(folder.join(NAME), "nonsense").unwrap();
        assert_eq!(Settings::load(&folder), Settings::default());
    }
}
