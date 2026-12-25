use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{
    error::{Error, Result},
    names::is_valid_package_id,
    starter::PROGRAMS,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Selection {
    /// Only the starter programs whose mark differs from the initial one.
    changed: BTreeMap<String, bool>,
    custom: BTreeMap<String, CustomProgram>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomProgram {
    pub name: String,
    pub selected: bool,
}

impl Selection {
    pub fn is_selected(&self, id: &str) -> bool {
        if let Some(program) = self.custom.get(id) {
            return program.selected;
        }
        let initial = PROGRAMS.iter().any(|program| program.id == id && program.selected);
        self.changed.get(id).copied().unwrap_or(initial)
    }

    pub fn set_selected(&mut self, id: &str, selected: bool) {
        match self.custom.get_mut(id) {
            Some(program) => program.selected = selected,
            None => _ = self.changed.insert(id.to_owned(), selected),
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.custom.contains_key(id) || PROGRAMS.iter().any(|program| program.id == id)
    }

    pub fn add(&mut self, id: &str, name: &str) {
        if !self.contains(id) {
            let program = CustomProgram { name: name.to_owned(), selected: true };
            self.custom.insert(id.to_owned(), program);
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.custom.remove(id);
    }

    pub fn custom(&self) -> impl Iterator<Item = (&str, &CustomProgram)> {
        self.custom.iter().map(|(id, program)| (id.as_str(), program))
    }
}

pub struct SelectionFile(PathBuf);

impl SelectionFile {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    /// The flag tells whether a damaged file was set aside.
    pub fn load(&self) -> (Selection, bool) {
        let content = match fs::read(&self.0) {
            Ok(content) => content,
            Err(error) => return (Selection::default(), error.kind() != io::ErrorKind::NotFound),
        };
        match serde_json::from_slice::<Selection>(&content) {
            Ok(mut selection) => {
                selection.custom.retain(|id, _| is_valid_package_id(id));
                (selection, false)
            }
            Err(_) => {
                let _ = fs::rename(&self.0, self.0.with_extension("damaged.json"));
                (Selection::default(), true)
            }
        }
    }

    pub fn save(&self, selection: &Selection) -> Result<()> {
        let save = || {
            let folder = self.0.parent().unwrap_or(Path::new("."));
            fs::create_dir_all(folder)?;
            let mut file = NamedTempFile::new_in(folder)?;
            file.write_all(&serde_json::to_vec_pretty(selection)?)?;
            file.persist(&self.0).map_err(|error| error.error)?;
            Ok(())
        };
        save().map_err(Error::LocalIo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_with_everything_but_hwinfo() {
        let selection = Selection::default();
        assert!(selection.is_selected("7zip.7zip"));
        assert!(!selection.is_selected("REALiX.HWiNFO"));
        assert!(!selection.is_selected("Some.App"));
    }

    #[test]
    fn remembers_marks_and_custom_programs() {
        let folder = tempfile::tempdir().unwrap();
        let file = SelectionFile::new(folder.path().join("data/selection.json"));
        assert_eq!(file.load(), (Selection::default(), false));
        let mut selection = Selection::default();
        selection.set_selected("7zip.7zip", false);
        selection.add("Some.App", "Some app");
        selection.add("7zip.7zip", "duplicate");
        file.save(&selection).unwrap();
        let (loaded, _) = file.load();
        assert_eq!(loaded, selection);
        assert!(!loaded.is_selected("7zip.7zip"));
        assert!(loaded.is_selected("Some.App"));
        assert_eq!(loaded.custom().count(), 1);
    }

    #[test]
    fn sets_a_damaged_file_aside() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("selection.json");
        fs::write(&path, "broken").unwrap();
        assert_eq!(SelectionFile::new(path).load(), (Selection::default(), true));
        assert_eq!(fs::read(folder.path().join("selection.damaged.json")).unwrap(), b"broken");
    }
}
