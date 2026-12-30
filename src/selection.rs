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
    files,
    github::GithubTool,
    local::LocalTool,
    names::is_valid_package_id,
    rst::{self, Branch},
    starter::PROGRAMS,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Selection {
    /// Only the starter programs whose mark differs from the initial one.
    changed: BTreeMap<String, bool>,
    custom: BTreeMap<String, CustomProgram>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    local: BTreeMap<String, LocalTool>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    github: BTreeMap<String, GithubTool>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    rst: BTreeMap<String, Branch>,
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
        if let Some(tool) = self.local.get(id) {
            return tool.selected;
        }
        if let Some(tool) = self.github.get(id) {
            return tool.selected;
        }
        if let Some(branch) = self.rst.get(id) {
            return branch.selected;
        }
        let initial = PROGRAMS.iter().any(|program| program.id == id && program.selected);
        self.changed.get(id).copied().unwrap_or(initial)
    }

    pub fn set_selected(&mut self, id: &str, selected: bool) {
        if let Some(program) = self.custom.get_mut(id) {
            program.selected = selected;
        } else if let Some(tool) = self.local.get_mut(id) {
            tool.selected = selected;
        } else if let Some(tool) = self.github.get_mut(id) {
            tool.selected = selected;
        } else if let Some(branch) = self.rst.get_mut(id) {
            branch.selected = selected;
        } else {
            self.changed.insert(id.to_owned(), selected);
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.is_custom(id) || PROGRAMS.iter().any(|program| program.id == id)
    }

    pub fn add(&mut self, id: &str, name: &str) {
        if !self.contains(id) {
            let program = CustomProgram { name: name.to_owned(), selected: true };
            self.custom.insert(id.to_owned(), program);
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.custom.remove(id);
        self.local.remove(id);
        self.github.remove(id);
        self.rst.remove(id);
    }

    /// Whether the user added it, so it can be removed from the list.
    pub fn is_custom(&self, id: &str) -> bool {
        self.custom.contains_key(id)
            || self.local.contains_key(id)
            || self.github.contains_key(id)
            || self.rst.contains_key(id)
    }

    /// Fails when another tool has the same folder on the USB.
    pub fn add_local(&mut self, tool: LocalTool) -> Result<()> {
        let id = tool.id();
        match self.local.get(&id) {
            Some(known) if known.source != tool.source => Err(Error::InvalidSource {
                path: tool.source.display().to_string(),
                detail: format!("there is already a tool called {}", known.name),
            }),
            Some(_) => Ok(()),
            None => {
                self.local.insert(id, tool);
                Ok(())
            }
        }
    }

    pub fn local(&self) -> impl Iterator<Item = (&str, &LocalTool)> {
        self.local.iter().map(|(id, tool)| (id.as_str(), tool))
    }

    pub fn find_local(&self, id: &str) -> Option<&LocalTool> {
        self.local.get(id)
    }

    /// Replaces the version of its branch and keeps its mark.
    pub fn set_branch(&mut self, branch: Branch) {
        let id = rst::id_of(branch.major);
        let selected = self.rst.get(&id).map_or(branch.selected, |known| known.selected);
        self.rst.insert(id, Branch { selected, ..branch });
    }

    pub fn branches(&self) -> impl Iterator<Item = (&str, &Branch)> {
        self.rst.iter().map(|(id, branch)| (id.as_str(), branch))
    }

    pub fn find_branch(&self, id: &str) -> Option<&Branch> {
        self.rst.get(id)
    }

    pub fn add_github(&mut self, tool: GithubTool) {
        self.github.entry(tool.repository.id()).or_insert(tool);
    }

    pub fn github(&self) -> impl Iterator<Item = (&str, &GithubTool)> {
        self.github.iter().map(|(id, tool)| (id.as_str(), tool))
    }

    pub fn find_github(&self, id: &str) -> Option<&GithubTool> {
        self.github.get(id)
    }

    pub fn find_github_mut(&mut self, id: &str) -> Option<&mut GithubTool> {
        self.github.get_mut(id)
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

    /// A damaged file is set aside, so saving again does not destroy it.
    pub fn load(&self) -> Result<Selection> {
        let content = match fs::read(&self.0) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Selection::default());
            }
            Err(error) => return Err(Error::UnreadableSelection(error)),
        };
        let Ok(mut selection) = serde_json::from_slice::<Selection>(&content) else {
            let copy = self.0.with_extension("damaged.json");
            fs::rename(&self.0, copy).map_err(Error::UnreadableSelection)?;
            return Err(Error::DamagedSelection);
        };
        selection.custom.retain(|id, _| is_valid_package_id(id));
        // The user added it before it was a starter program, which would list it twice.
        for program in &PROGRAMS {
            if let Some(added) = selection.custom.remove(program.id) {
                selection.changed.insert(program.id.to_owned(), added.selected);
            }
        }
        selection.local.retain(|id, tool| tool.is_valid(id));
        selection.rst.retain(|id, branch| branch.is_valid(id));
        selection.github.retain(|id, tool| tool.repository.id() == *id);
        Ok(selection)
    }

    pub fn save(&self, selection: &Selection) -> Result<()> {
        let save = || {
            let folder = self.0.parent().unwrap_or(Path::new("."));
            fs::create_dir_all(folder)?;
            let mut file = NamedTempFile::new_in(folder)?;
            file.write_all(&serde_json::to_vec_pretty(selection)?)?;
            files::persist(file.into_temp_path(), &self.0)
        };
        save().map_err(Error::LocalIo)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        thread,
    };

    use super::*;

    #[test]
    fn is_saved_while_another_program_reads_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("selection.json");
        let file = SelectionFile::new(path.clone());
        let is_done = AtomicBool::new(false);
        let failures = thread::scope(|scope| {
            scope.spawn(|| {
                while !is_done.load(Ordering::Relaxed) {
                    let _ = fs::read(&path);
                }
            });
            let failures = (0..60).filter_map(|_| file.save(&Selection::default()).err()).count();
            is_done.store(true, Ordering::Relaxed);
            failures
        });
        assert_eq!(failures, 0);
    }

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
        assert_eq!(file.load().unwrap(), Selection::default());
        let mut selection = Selection::default();
        selection.set_selected("7zip.7zip", false);
        selection.add("Some.App", "Some app");
        selection.add("7zip.7zip", "duplicate");
        file.save(&selection).unwrap();
        let loaded = file.load().unwrap();
        assert_eq!(loaded, selection);
        assert!(!loaded.is_selected("7zip.7zip"));
        assert!(loaded.is_selected("Some.App"));
        assert_eq!(loaded.custom().count(), 1);
    }

    #[test]
    fn reads_a_selection_of_the_first_stage() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("selection.json");
        let content = r#"{"changed":{"7zip.7zip":false},
            "custom":{"Some.App":{"name":"Some app","selected":true}}}"#;
        fs::write(&path, content).unwrap();
        let selection = SelectionFile::new(path).load().unwrap();
        assert!(!selection.is_selected("7zip.7zip") && selection.is_selected("Some.App"));
    }

    #[test]
    fn an_added_program_that_becomes_a_starter_keeps_its_mark() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("selection.json");
        let content = r#"{"custom":{"Rufus.Rufus":{"name":"Rufus","selected":true}}}"#;
        fs::write(&path, content).unwrap();
        let selection = SelectionFile::new(path).load().unwrap();
        assert!(selection.is_selected("Rufus.Rufus"));
        assert_eq!(selection.custom().count(), 0);
    }

    #[test]
    fn local_tools_need_different_names_and_a_matching_id() {
        let folder = tempfile::tempdir().unwrap();
        let (first, second) = (folder.path().join("a.exe"), folder.path().join("a.cmd"));
        fs::write(&first, "1").unwrap();
        fs::write(&second, "2").unwrap();
        let mut selection = Selection::default();
        let tool = LocalTool::new(first).unwrap();
        let id = tool.id();
        selection.add_local(tool.clone()).unwrap();
        selection.add_local(tool).unwrap();
        assert!(selection.add_local(LocalTool::new(second).unwrap()).is_err());
        assert!(selection.is_selected(&id));

        let file = SelectionFile::new(folder.path().join("selection.json"));
        file.save(&selection).unwrap();
        assert_eq!(file.load().unwrap(), selection);
        let forged = fs::read_to_string(&file.0).unwrap().replace("\"a\"", "\"../a\"");
        fs::write(&file.0, forged).unwrap();
        assert_eq!(file.load().unwrap(), Selection::default());
    }

    #[test]
    fn sets_a_damaged_file_aside() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("selection.json");
        fs::write(&path, "broken").unwrap();
        assert!(matches!(SelectionFile::new(path).load(), Err(Error::DamagedSelection)));
        assert_eq!(fs::read(folder.path().join("selection.damaged.json")).unwrap(), b"broken");
    }
}
