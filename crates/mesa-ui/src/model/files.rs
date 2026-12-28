//! Files tab listing, open file, Quick Edit and preview ports.

use mesa_proto::{FileEntry, FileWork, SameName};

use super::*;

/// Where the selected files go: the project and folder that the user looks at in the sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilesGoing {
    pub moving: bool,
    pub project_id: String,
    pub rel: String,
    /// The folders in it, once they are known.
    pub folders: Option<Vec<FileEntry>>,
    /// Names that are already there. The user says what happens with them.
    pub same_names: Vec<String>,
}

impl AppModel {
    /// Store the latest Files listing and remember its directory.
    pub fn apply_files_listing(&mut self, listing: FilesListing) {
        if self.files_busy.take().is_some() {
            // The work on the selected files is done.
            self.files_going = None;
            self.files_picked.clear();
        }
        if let Some(going) = &mut self.files_going {
            // While the sheet is open, the folder that it shows belongs to the sheet.
            if going.project_id == listing.project_id && going.rel == listing.rel {
                let mut folders = listing.entries;
                folders.retain(|entry| entry.is_dir);
                going.folders = Some(folders);
                return;
            }
        }
        if self.files_rel != listing.rel {
            self.files_picked.clear();
        }
        self.files_rel = listing.rel.clone();
        self.files_listing = Some(Rc::new(listing));
    }

    /// What git says comes later than the folder. By then another one may be open.
    pub fn apply_git_marks(&mut self, marked: FilesListing) {
        if let Some(shown) = &mut self.files_listing {
            if shown.project_id == marked.project_id && shown.rel == marked.rel {
                *shown = Rc::new(marked);
            }
        }
    }

    /// Those of another project may still be on their way.
    pub fn apply_assets(&mut self, assets: Assets) {
        if self.active_project_id.as_ref() == Some(&assets.project_id) {
            self.assets_open &= !assets.files.is_empty();
            self.assets = Rc::new(assets);
        }
    }

    /// Store viewer content. While editing the same file, a re-emit whose
    /// text differs from the draft (the stale-write guard re-sends the fresh
    /// on-disk copy) updates the viewed file/mtime but keeps the draft; a
    /// re-emit matching the draft is our own save landing, which exits edit
    /// mode. Any other file replaces the draft and exits edit mode.
    pub fn apply_file_content(&mut self, content: FileContent) {
        let same_file = self
            .files_file
            .as_ref()
            .is_some_and(|file| file.rel == content.rel && file.project_id == content.project_id);
        if self.files_editing && same_file {
            if content.content == self.files_draft {
                self.files_editing = false;
                self.files_draft = content.content.clone();
            }
            self.files_file = Some(content);
            return;
        }
        self.files_editing = false;
        self.files_draft = content.content.clone();
        self.files_file = Some(content);
    }

    /// Ask the daemon to list `rel` in the active project.
    pub fn list_dir(&self, rel: &str) {
        bridge::send_body(ClientBody::ListDir {
            project_id: self.active_project_id.clone().unwrap_or_default(),
            rel: rel.to_owned(),
            show_hidden: self.files_show_hidden,
        });
    }

    /// Select a file of the open folder, or take it out of the selection.
    pub fn pick_file(&mut self, name: &str) {
        let before = self.files_picked.len();
        self.files_picked.retain(|picked| picked != name);
        if self.files_picked.len() == before {
            self.files_picked.push(name.to_owned());
        }
    }

    /// Ask where the selected files go. It begins at the top of the open project.
    pub fn ask_where(&mut self, moving: bool) {
        let project_id = self.active_project_id.clone().unwrap_or_default();
        self.files_going = Some(FilesGoing {
            moving,
            ..FilesGoing::default()
        });
        self.look_at_target(&project_id, "");
    }

    /// Show another project or folder in the sheet.
    pub fn look_at_target(&mut self, project_id: &str, rel: &str) {
        if let Some(going) = &mut self.files_going {
            going.project_id = project_id.to_owned();
            going.rel = rel.to_owned();
            going.folders = None;
            bridge::send_body(ClientBody::ListDir {
                project_id: project_id.to_owned(),
                rel: rel.to_owned(),
                show_hidden: self.files_show_hidden,
            });
        }
    }

    /// Copy or move the selected files to the folder in the sheet.
    pub fn bring_files(&mut self, same_name: SameName) {
        if let Some(going) = &self.files_going {
            let doing = if going.moving { "Moving" } else { "Copying" };
            let work = FileWork::Bring {
                project_id: going.project_id.clone(),
                rel: going.rel.clone(),
                moving: going.moving,
                same_name,
            };
            self.work_on_picked(doing, work);
        }
    }

    /// Some names are already there: ask the user. The files stay selected for that.
    pub fn apply_same_names(&mut self, names: Vec<String>) {
        self.files_busy = None;
        if let Some(going) = &mut self.files_going {
            going.same_names = names;
        }
    }

    /// Let the daemon work on the selected files. It takes them out of the selection when it
    /// is done.
    pub fn work_on_picked(&mut self, doing: &'static str, work: FileWork) {
        self.files_busy = Some(doing);
        self.work_on_files(self.files_picked.clone(), work);
    }

    /// The place in the project of a file in the open folder.
    pub fn path_in_folder(&self, name: &str) -> String {
        match self.files_rel.as_str() {
            "" => name.to_owned(),
            folder => format!("{folder}/{name}"),
        }
    }

    /// Let the daemon do something in the open folder.
    pub fn work_on_files(&self, names: Vec<String>, work: FileWork) {
        bridge::send_body(ClientBody::WorkOnFiles {
            project_id: self.active_project_id.clone().unwrap_or_default(),
            rel: self.files_rel.clone(),
            names,
            show_hidden: self.files_show_hidden,
            work,
        });
    }

    /// Open a file in the viewer (leaves Quick Edit first).
    pub fn open_file(&mut self, rel: &str) {
        self.files_editing = false;
        bridge::send_body(ClientBody::ReadFile {
            project_id: self.active_project_id.clone().unwrap_or_default(),
            rel: rel.to_owned(),
        });
    }

    /// Re-read the open file from disk, discarding the Quick Edit draft.
    pub fn reload_file(&mut self) {
        let rel = self.files_file.as_ref().map(|file| file.rel.clone());
        if let Some(rel) = rel {
            self.open_file(&rel);
        }
    }

    /// True when the Quick Edit draft differs from the loaded file content.
    pub fn has_unsaved_edits(&self) -> bool {
        self.files_file
            .as_ref()
            .is_some_and(|file| file.content != self.files_draft)
    }

    /// Close the viewer file and return to the listing.
    pub fn close_file(&mut self) {
        self.files_file = None;
        self.files_draft.clear();
        self.files_editing = false;
    }

    /// Send the Quick Edit draft with the fingerprint it was read at
    /// (`content_sha256` + size, plus `mtime_ns` fallback); the daemon
    /// rejects the write when the file changed underneath us — even when
    /// the external edit landed in the same coarse timestamp tick. The
    /// daemon's returned [`FileContent`] carries the fresh fingerprint,
    /// which [`Self::apply_file_content`] stores for the next save.
    pub fn save_file(&self) {
        if let Some(file) = &self.files_file {
            bridge::send_body(ClientBody::WriteFile {
                project_id: file.project_id.clone(),
                rel: file.rel.clone(),
                content: self.files_draft.clone(),
                expected_mtime_ns: file.mtime_ns,
                expected_content_sha256: file.content_sha256.clone(),
                expected_size_bytes: file.size_bytes,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_of_git_belong_to_the_folder_that_is_open() {
        let folder = |rel: &str, truncated| FilesListing {
            project_id: "one".to_owned(),
            rel: rel.to_owned(),
            truncated,
            ..FilesListing::default()
        };
        let mut app = AppModel::default();
        app.apply_files_listing(folder("models", false));
        app.apply_git_marks(folder("", true));
        assert_eq!(app.files_listing, Some(Rc::new(folder("models", false))));
        app.apply_git_marks(folder("models", true));
        assert_eq!(app.files_listing, Some(Rc::new(folder("models", true))));
    }
}
