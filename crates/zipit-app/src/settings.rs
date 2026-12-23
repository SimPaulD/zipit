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

impl Theme {
    /// The window's background in this theme. `dark` says what Windows uses.
    pub fn background(self, dark: bool) -> [u8; 3] {
        let name = match self {
            Theme::System if dark => "dark",
            Theme::System | Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::Midnight => "midnight",
            Theme::Sand => "sand",
            Theme::Pine => "pine",
        };
        colour(name, "bg").unwrap_or([255; 3])
    }
}

/// Reads one of a theme's colours from the page's own list.
fn colour(theme: &str, name: &str) -> Option<[u8; 3]> {
    let themes = include_str!("../ui/themes.css");
    let (_, values) = themes.split_once(&format!("[data-theme=\"{theme}\"]"))?;
    let (_, value) = values.split_once('}')?.0.split_once(&format!("--{name}: #"))?;
    let part = |i: usize| u8::from_str_radix(value.get(i..i + 2)?, 16).ok();
    Some([part(0)?, part(2)?, part(4)?])
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    /// Whether the user has answered if zipit should open archives by default.
    pub asked: bool,
}

impl Settings {
    /// Settings that are missing or can't be read are no reason to bother anyone.
    pub fn load(folder: &Path) -> Self {
        let text = fs::read(folder.join(FILE)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    /// Reads them again first, because another window may have changed something.
    pub fn change(folder: &Path, change: impl FnOnce(&mut Self)) -> io::Result<()> {
        let mut settings = Self::load(folder);
        change(&mut settings);
        settings.save(folder)
    }

    fn save(&self, folder: &Path) -> io::Result<()> {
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

    /// As the accessibility guidelines (WCAG 2) define it.
    fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
        let light = |colour: [u8; 3]| {
            let [r, g, b] = colour.map(|part| {
                let part = f64::from(part) / 255.0;
                if part <= 0.04045 { part / 12.92 } else { ((part + 0.055) / 1.055).powf(2.4) }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn text_is_easy_to_read_in_every_theme() {
        assert!((contrast([0; 3], [255; 3]) - 21.0).abs() < 0.01);
        let css = include_str!("../ui/themes.css");
        assert_eq!(css.matches("[data-theme=").count(), 5);
        assert_eq!(css.matches("--").count(), 5 * 8);
        for theme in ["light", "dark", "midnight", "sand", "pine"] {
            let get = |name| colour(theme, name).unwrap_or_else(|| panic!("{theme}: {name}"));
            get("line");
            let mut pairs = vec![("on-accent", "accent"), ("text", "hover"), ("muted", "hover")];
            for text in ["text", "muted", "accent"] {
                pairs.extend([(text, "bg"), (text, "surface")]);
            }
            for (text, behind) in pairs {
                let contrast = contrast(get(text), get(behind));
                assert!(contrast >= 4.5, "{theme}: {text} on {behind} has {contrast:.2}");
            }
        }
    }

    #[test]
    fn the_window_has_the_themes_background() {
        assert_eq!(Theme::Pine.background(false), [0x12, 0x20, 0x1b]);
        assert_eq!(Theme::System.background(true), Theme::Dark.background(false));
        assert_eq!(Theme::System.background(false), Theme::Light.background(true));
    }

    #[test]
    fn every_theme_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("not there yet");
        for theme in
            [Theme::Light, Theme::Dark, Theme::Midnight, Theme::Sand, Theme::Pine, Theme::System]
        {
            let settings = Settings { theme, asked: theme == Theme::Dark };
            settings.save(&folder).unwrap();
            assert_eq!(Settings::load(&folder), settings);
        }
        // No temporary file is left.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn changing_one_thing_keeps_the_others() {
        let dir = tempfile::tempdir().unwrap();
        Settings::change(dir.path(), |settings| settings.theme = Theme::Sand).unwrap();
        Settings::change(dir.path(), |settings| settings.asked = true).unwrap();
        assert_eq!(Settings::load(dir.path()), Settings { theme: Theme::Sand, asked: true });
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
