//! What can be chosen for a new archive besides its mode, and the sentences about it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zipit_core::names::another_name;
use zipit_core::words::{part_size, size};
use zipit_core::{PackKind, Password};

/// The types the window offers. The command line can create more.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Type {
    #[default]
    Zipit,
    Zip,
    SevenZip,
    TarGz,
}

impl From<Type> for PackKind {
    fn from(kind: Type) -> Self {
        match kind {
            Type::Zipit => PackKind::Zipit,
            Type::Zip => PackKind::Zip,
            Type::SevenZip => PackKind::SevenZip,
            Type::TarGz => PackKind::TarGz,
        }
    }
}

/// What the page shows about a type.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct About {
    kind: &'static str,
    password: &'static str,
    can_have_password: bool,
}

impl Type {
    pub fn about(self) -> About {
        let (kind, password) = match self {
            Self::Zipit => (
                "Smallest and fastest. Choose .zip for people without zipit.",
                "Hides the names too. A lost password can't be recovered, not even by zipit.",
            ),
            Self::Zip => (
                "Opens on every PC, without any other program.",
                "The names stay visible, and Explorer can't open it. A lost password can't be recovered.",
            ),
            Self::SevenZip => (
                "Small, and opens with 7-Zip, NanaZip and many other programs.",
                "Hides the names too. A lost password can't be recovered, not even by zipit.",
            ),
            Self::TarGz => ("For Linux and Mac.", "A .tar.gz can't have a password."),
        };
        About { kind, password, can_have_password: PackKind::from(self).can_have_password() }
    }

    fn of(path: &Path) -> Option<Self> {
        let kind = PackKind::from_name(path)?;
        [Self::Zipit, Self::Zip, Self::SevenZip, Self::TarGz]
            .into_iter()
            .find(|offered| PackKind::from(*offered) == kind)
    }

    /// This name with the ending of this type. Without it, a double click wouldn't open it.
    fn named(self, path: PathBuf) -> PathBuf {
        if Self::of(&path) == Some(self) {
            return path;
        }
        let mut name = path.into_os_string();
        name.push(format!(".{}", PackKind::from(self).ending()));
        name.into()
    }
}

/// What was chosen.
#[derive(Clone, Default)]
pub struct Options {
    pub kind: Type,
    pub password: Option<Password>,
    pub split: Option<u64>,
    pub recycle: bool,
    /// With a program in front, so that nobody needs zipit. Only for `.zipit`.
    pub exe: bool,
}

/// What the page sends.
#[derive(Default, Deserialize)]
pub struct Choices {
    pub kind: Type,
    pub password: String,
    /// The password once more, unless it could be read while it was typed.
    pub again: Option<String>,
    /// How large each part should be, if there should be several.
    pub split: Option<String>,
    pub recycle: bool,
    pub exe: bool,
}

/// Why the choices can't be used. Both are empty if they can.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Problems {
    pub password: &'static str,
    pub split: &'static str,
}

impl TryFrom<Choices> for Options {
    type Error = Problems;

    fn try_from(chosen: Choices) -> Result<Self, Problems> {
        let Choices { kind, password, again, split, recycle, exe } = chosen;
        let exe = exe && kind == Type::Zipit;
        let password = if kind.about().can_have_password { password } else { String::new() };
        let mut problems = Problems::default();
        match again {
            Some(again) if password != again && kind.about().can_have_password => {
                problems.password = match &*again {
                    "" => "Type the password again",
                    _ => "The two passwords are different",
                };
            }
            _ => {}
        }
        let parts = split.map(|text| part_size(&text));
        if parts == Some(None) {
            problems.split = "Enter a size, such as 700 MB";
        }
        if problems != Problems::default() {
            return Err(problems);
        }
        let password = (!password.is_empty()).then(|| Password::new(password));
        Ok(Self { kind, password, split: parts.flatten(), recycle, exe })
    }
}

impl Options {
    /// The line under the archive's name.
    pub fn in_words(&self) -> String {
        let mut words = Vec::new();
        if self.password.is_some() {
            words.push("With a password".to_owned());
        }
        if let Some(bytes) = self.split {
            // "4 GB" is one byte less.
            let size = size(bytes).replace(".0 ", " ");
            let start = if words.is_empty() { "In" } else { "in" };
            words.push(format!("{start} parts of {size}"));
        }
        let archive = words.join(", ");
        let originals = if self.recycle { "The originals go to the recycle bin" } else { "" };
        let both = [&archive, originals];
        both.into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join(". ")
    }

    fn ending(&self) -> &'static str {
        if self.exe { "exe" } else { PackKind::from(self.kind).ending() }
    }

    /// The archive's name after `self` replaced `old`. It is never one of the `inputs`.
    pub fn rename(&self, old: &Self, dest: &Path, inputs: &[PathBuf]) -> PathBuf {
        if self.ending() == old.ending() {
            return dest.to_path_buf();
        }
        let name = dest.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let ending = format!(".{}", old.ending());
        let at = name.len().saturating_sub(ending.len());
        let stem = match (name.get(at..), Type::of(dest)) {
            (Some(end), _) if end.eq_ignore_ascii_case(&ending) => dest.with_file_name(&name[..at]),
            // `.tgz`
            (_, Some(kind)) if kind == old.kind => dest.with_extension(""),
            _ => dest.to_path_buf(),
        };
        let mut path = stem.into_os_string();
        path.push(format!(".{}", self.ending()));
        let path = PathBuf::from(path);
        let is_input = |input: &PathBuf| input.as_os_str().eq_ignore_ascii_case(path.as_os_str());
        if inputs.iter().any(is_input) { another_name(&path) } else { path }
    }

    /// Uses this name. If it has the ending of another type, that is what the user wants.
    pub fn use_name(&mut self, path: PathBuf) -> PathBuf {
        if self.exe {
            if path.extension().is_some_and(|ending| ending.eq_ignore_ascii_case("exe")) {
                return path;
            }
            let mut name = path.into_os_string();
            name.push(".exe");
            return name.into();
        }
        if let Some(kind) = Type::of(&path)
            && (self.password.is_none() || kind.about().can_have_password)
        {
            self.kind = kind;
        }
        self.kind.named(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(chosen: Choices) -> Result<Options, Problems> {
        chosen.try_into()
    }

    fn choices(password: &str, again: Option<&str>, split: Option<&str>) -> Choices {
        let (again, split) = (again.map(str::to_owned), split.map(str::to_owned));
        Choices { password: password.to_owned(), again, split, ..Choices::default() }
    }

    #[test]
    fn choices_are_put_in_words() {
        for (chosen, want) in [
            (choices("", Some(""), None), ""),
            (choices("x", None, None), "With a password"),
            (choices("x", Some("x"), Some("4 GB")), "With a password, in parts of 4 GB"),
            (choices("", None, Some("1.5 MB")), "In parts of 1.5 MB"),
            (
                Choices { recycle: true, ..choices("", None, Some("25 MB")) },
                "In parts of 25 MB. The originals go to the recycle bin",
            ),
        ] {
            assert_eq!(options(chosen).ok().unwrap().in_words(), want);
        }
    }

    #[test]
    fn what_cant_be_used_is_refused() {
        let problems = |chosen| options(chosen).err().unwrap();
        assert_eq!(problems(choices("x", Some(""), None)).password, "Type the password again");
        for (password, again) in [("x", "X"), ("", "x"), ("x", "x ")] {
            let problem = problems(choices(password, Some(again), None)).password;
            assert_eq!(problem, "The two passwords are different");
        }
        for size in ["", "0", "x", "-1 MB"] {
            let both = problems(choices("x", Some("y"), Some(size)));
            assert_eq!(both.split, "Enter a size, such as 700 MB", "{size}");
            assert_ne!(both.password, "");
        }
        // Where there can be no password, what was typed before doesn't matter.
        let tar = Choices { kind: Type::TarGz, ..choices("x", Some("y"), None) };
        assert!(options(tar).ok().unwrap().password.is_none());
    }

    #[test]
    fn the_name_follows_the_type() {
        let to = |kind| Options { kind, ..Options::default() };
        let exe = || Options { exe: true, ..Options::default() };
        for (old, name, new, want) in [
            (Type::Zipit, "a.zipit", Type::Zip, "a.zip"),
            (Type::Zipit, "a.v2.ZIPIT", Type::TarGz, "a.v2.tar.gz"),
            (Type::TarGz, "a.tar.gz", Type::SevenZip, "a.7z"),
            (Type::TarGz, "a.tgz", Type::Zipit, "a.zipit"),
            (Type::Zip, "日本.zip", Type::Zipit, "日本.zipit"),
            (Type::Zip, "a.tgz", Type::Zip, "a.tgz"),
        ] {
            let path = to(new).rename(&to(old), &Path::new(r"C:\x").join(name), &[]);
            assert_eq!(path, Path::new(r"C:\x").join(want));
        }
        let path = exe().rename(&to(Type::Zip), Path::new(r"C:\x\a.zip"), &[]);
        assert_eq!(path, Path::new(r"C:\x\a.exe"));
        let path = to(Type::SevenZip).rename(&exe(), &path, &[]);
        assert_eq!(path, Path::new(r"C:\x\a.7z"));
        assert_eq!(exe().use_name("a.zip".into()), Path::new("a.zip.exe"));
        assert_eq!(exe().use_name("a.EXE".into()), Path::new("a.EXE"));
        // It would be packed into itself.
        let inputs = [PathBuf::from(r"C:\nowhere\A.zip")];
        let path =
            to(Type::Zip).rename(&to(Type::Zipit), Path::new(r"C:\nowhere\a.zipit"), &inputs);
        assert_eq!(path, Path::new(r"C:\nowhere\a (2).zip"));
    }

    #[test]
    fn a_name_can_choose_the_type() {
        for (name, want, kind) in [
            ("a", "a.zipit", Type::Zipit),
            ("a.ZIP", "a.ZIP", Type::Zip),
            ("a.tgz", "a.tgz", Type::TarGz),
            // The window doesn't offer these.
            ("a.txt.gz", "a.txt.gz.zipit", Type::Zipit),
            ("a.rar", "a.rar.zipit", Type::Zipit),
        ] {
            let mut options = Options::default();
            assert_eq!(options.use_name(name.into()), Path::new(want));
            assert_eq!(options.kind, kind);
        }
        // The password must not disappear.
        let mut options = options(choices("x", None, None)).ok().unwrap();
        assert_eq!(options.use_name("a.tar.gz".into()), Path::new("a.tar.gz.zipit"));
        assert!(options.password.is_some());
    }
}
