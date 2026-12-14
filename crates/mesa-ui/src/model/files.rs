//! Files tab listing, open file, Quick Edit and preview ports.

use super::*;

impl AppModel {
    /// Replace the visible composer queue.
    /// Store the latest Files listing and remember its directory.
    pub fn apply_files_listing(&mut self, listing: FilesListing) {
        self.files_rel = listing.rel.clone();
        self.files_listing = Some(listing);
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

    /// Listening loopback ports for the preview sheet.
    pub fn apply_local_ports(&mut self, ports: Vec<u16>) {
        self.local_ports = ports;
    }

    /// Append preview console lines, keeping only the most recent 500.
    pub fn apply_preview_console(&mut self, lines: Vec<String>) {
        self.preview_console.extend(lines);
        if self.preview_console.len() > MAX_PREVIEW_CONSOLE_LINES {
            let excess = self.preview_console.len() - MAX_PREVIEW_CONSOLE_LINES;
            self.preview_console.drain(..excess);
        }
    }

    /// Ask the daemon to list `rel` in the active project.
    pub fn list_dir(&self, rel: &str) {
        bridge::send_body(ClientBody::ListDir {
            project_id: self.active_project_id.clone().unwrap_or_default(),
            rel: rel.to_owned(),
            show_hidden: self.files_show_hidden,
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
