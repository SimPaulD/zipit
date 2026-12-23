//! What zipit remembers between starts.

use std::path::Path;
use std::{fs, io};

use serde::{Deserialize, Serialize};

const FILE: &str = "settings.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Light or dark, like Windows.
    #[default]
    System,
    Light,
    Dark,
    Midnight,
    Sand,
    Pine,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
}

impl Settings {
    /// Settings that are missing or can't be read are no reason to bother anyone.
    pub fn load(folder: &Path) -> Self {
        let text = fs::read(folder.join(FILE)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder)?;
        // Written completely first, so that a crash can't damage the old settings.
        let new = folder.join(format!("{FILE}.new"));
        fs::write(&new, serde_json::to_vec_pretty(self)?)?;
        fs::rename(new, folder.join(FILE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("not there yet");
        for theme in
            [Theme::Light, Theme::Dark, Theme::Midnight, Theme::Sand, Theme::Pine, Theme::System]
        {
            Settings { theme }.save(&folder).unwrap();
            assert_eq!(Settings::load(&folder), Settings { theme });
        }
        // No temporary file is left.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn unusable_settings_give_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Settings::load(dir.path()), Settings::default());
        for text in ["", "{", "[]", r#"{"theme":"neon"}"#, r#"{"theme":7}"#] {
            fs::write(dir.path().join("settings.json"), text).unwrap();
            assert_eq!(Settings::load(dir.path()), Settings::default(), "{text}");
        }
    }

    #[test]
    fn settings_from_a_newer_version_are_used_as_far_as_possible() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"theme":"pine","language":"ro"}"#;
        fs::write(dir.path().join("settings.json"), text).unwrap();
        assert_eq!(Settings::load(dir.path()).theme, Theme::Pine);
    }
}
