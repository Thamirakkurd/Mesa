//! Skills Hub commands: install, sync, toggle, inspect and import `SKILL.md`.
//!
//! Canonical skill folders live under `<data_dir>/skills/<slug>/`; enabled
//! folders are mirrored into both harnesses. No credential is ever written to
//! a skill folder or included in a snapshot.

use std::io::Read;
use std::path::{Path, PathBuf};

use mesa_core::{new_id, SkillRow};
use mesa_proto::{AppPatch, CatalogSkill, ClientBody, DaemonBody, SkillSummary};
use tokio::sync::oneshot;
use tokio::task::JoinError;

use super::Session;
use crate::conv_writer::ConvCmd;
use crate::skills::{catalog, frontmatter, import, sync, SkillStore};

/// Maximum accepted size of an imported `SKILL.md`, in bytes.
const MAX_IMPORT_BYTES: usize = 512 * 1024;

impl Session {
    /// Dispatch one Skills Hub control body.
    pub(super) async fn on_skill_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::InstallCatalogSkill { slug } => self.install_catalog(&slug).await,
            ClientBody::CreateCustomSkill {
                slug,
                name,
                description,
                category,
                body,
            } => {
                self.create_custom(slug, name, description, category, body)
                    .await
            }
            ClientBody::ImportSkillFromUrl { url } => self.import_url(&url).await,
            ClientBody::ImportSkillFromFile => self.request_skill_file_import().await,
            ClientBody::ToggleSkill { slug, enabled } => self.toggle_skill(&slug, enabled).await,
            ClientBody::UpdateSkill { slug } => self.update_skill(&slug).await,
            ClientBody::UninstallSkill { slug } => self.uninstall_skill(&slug).await,
            ClientBody::InspectSkill { slug } => self.inspect_skill(&slug).await,
            _ => {}
        }
    }

    /// One installed skill row by slug, or `None` when unknown.
    async fn get_skill_row(&self, slug: &str) -> Option<SkillRow> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetSkill {
            slug: slug.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(row)) => row,
            _ => None,
        }
    }

    /// True when a skill row already occupies `slug`.
    async fn skill_exists(&self, slug: &str) -> bool {
        self.get_skill_row(slug).await.is_some()
    }

    /// Publish one skill's fresh summary as a targeted patch (install,
    /// update, toggle); falls back to a snapshot when the row vanished.
    async fn emit_skill_updated(&self, slug: &str) {
        let Some(row) = self.get_skill_row(slug).await else {
            self.send_app_snapshot().await;
            return;
        };
        let (summaries, _) = self.skill_snapshot(std::slice::from_ref(&row));
        match summaries.into_iter().next() {
            Some(summary) => self.emit_patch(AppPatch::SkillUpdated(summary)).await,
            None => self.send_app_snapshot().await,
        }
    }

    /// Path of the canonical on-disk skills folder.
    fn skill_root(&self) -> std::path::PathBuf {
        self.shared.data_dir().join("skills")
    }

    /// Install one curated Discover skill and register its metadata.
    async fn install_catalog(&mut self, slug: &str) {
        let Some(entry) = catalog::catalog_detail(slug) else {
            self.emit_notice("skills", false, "Unknown catalog skill")
                .await;
            return;
        };
        let Ok(parsed) = frontmatter::parse_skill_md(&entry.body) else {
            self.emit_notice("skills", false, "Catalog skill is malformed")
                .await;
            return;
        };
        if self.skill_exists(slug).await {
            self.emit_notice("skills", false, "Skill already installed")
                .await;
            return;
        }
        let row = SkillRow {
            slug: slug.to_owned(),
            name: parsed.name.clone(),
            description: parsed.description.clone(),
            category: parsed.category.clone(),
            source_url: String::new(),
            enabled: true,
        };
        let root = self.skill_root();
        let owned_slug = slug.to_owned();
        let written = tokio::task::spawn_blocking(move || {
            SkillStore::new(root).install(&owned_slug, &parsed, "")
        })
        .await;
        self.finish_install(row, written).await;
    }

    /// Create a custom skill from the inline editor.
    async fn create_custom(
        &mut self,
        slug: String,
        name: String,
        description: String,
        category: String,
        body: String,
    ) {
        let slug = slug.trim().to_ascii_lowercase();
        if !frontmatter::valid_slug(&slug) || name.trim().is_empty() || body.trim().is_empty() {
            self.emit_notice("skills", false, "Invalid slug, name or body")
                .await;
            return;
        }
        if self.skill_exists(&slug).await {
            self.emit_notice("skills", false, "A skill with this slug already exists")
                .await;
            return;
        }
        let parsed = frontmatter::ParsedSkill {
            name: name.trim().to_owned(),
            description: description.trim().to_owned(),
            category: if category.trim().is_empty() {
                "General".to_owned()
            } else {
                category.trim().to_owned()
            },
            version: String::new(),
            author: String::new(),
            tags: Vec::new(),
            body,
        };
        let row = SkillRow {
            slug: slug.clone(),
            name: parsed.name.clone(),
            description: parsed.description.clone(),
            category: parsed.category.clone(),
            source_url: String::new(),
            enabled: true,
        };
        let root = self.skill_root();
        let written =
            tokio::task::spawn_blocking(move || SkillStore::new(root).install(&slug, &parsed, ""))
                .await;
        self.finish_install(row, written).await;
    }

    /// Apply the result of one on-disk install, then persist and re-sync.
    async fn finish_install(
        &mut self,
        row: SkillRow,
        written: Result<Result<(), String>, JoinError>,
    ) {
        match written {
            Ok(Ok(())) => {
                let slug = row.slug.clone();
                self.conv(ConvCmd::SaveSkill(row));
                self.sync_skill_configs().await;
                self.emit_notice("skills", true, "Skill installed and synced")
                    .await;
                self.emit_skill_updated(&slug).await;
            }
            Ok(Err(err)) => self.emit_notice("skills", false, err).await,
            Err(_) => {
                self.emit_notice("skills", false, "Skill install task failed")
                    .await
            }
        }
    }

    /// Toggle one skill and re-sync both harnesses so it appears/disappears.
    async fn toggle_skill(&mut self, slug: &str, enabled: bool) {
        if catalog::is_builtin(slug) {
            self.emit_notice("skills", false, "Built-in skill is always active")
                .await;
            return;
        }
        self.conv(ConvCmd::ToggleSkill {
            slug: slug.to_owned(),
            enabled,
        });
        self.sync_skill_configs().await;
        self.emit_notice("skills", true, "Skill updated").await;
        self.emit_skill_updated(slug).await;
    }

    /// Fetch a URL-backed skill again from its recorded source URL.
    async fn update_skill(&mut self, slug: &str) {
        let data = self.load_app_data().await;
        let source = data
            .and_then(|data| data.skills.into_iter().find(|row| row.slug == slug))
            .map(|row| row.source_url)
            .filter(|url| !url.is_empty());
        let Some(url) = source else {
            self.emit_notice("skills", false, "Skill has no source URL")
                .await;
            return;
        };
        self.import_url(&url).await;
    }

    /// Delete a skill's on-disk folder and its metadata row.
    async fn uninstall_skill(&mut self, slug: &str) {
        if catalog::is_builtin(slug) {
            self.emit_notice("skills", false, "Built-in skill cannot be removed")
                .await;
            return;
        }
        let root = self.skill_root();
        let owned_slug = slug.to_owned();
        let removed =
            tokio::task::spawn_blocking(move || SkillStore::new(root).remove(&owned_slug)).await;
        match removed {
            Ok(Ok(())) => {
                self.conv(ConvCmd::DeleteSkill {
                    slug: slug.to_owned(),
                });
                self.sync_skill_configs().await;
                self.emit_notice("skills", true, "Skill uninstalled").await;
                self.emit_patch(AppPatch::SkillRemoved {
                    slug: slug.to_owned(),
                })
                .await;
            }
            Ok(Err(err)) => self.emit_notice("skills", false, err).await,
            Err(_) => {
                self.emit_notice("skills", false, "Skill removal task failed")
                    .await
            }
        }
    }

    /// Inspect a skill and send its full `SKILL.md` to the UI.
    async fn inspect_skill(&mut self, slug: &str) {
        let root = self.skill_root();
        let owned_slug = slug.to_owned();
        let detail =
            tokio::task::spawn_blocking(move || SkillStore::new(root).detail(&owned_slug)).await;
        match detail {
            Ok(Ok(detail)) => self.emit(DaemonBody::SkillDetail(detail)).await,
            Ok(Err(err)) => self.emit_notice("skills", false, err).await,
            Err(_) => {
                self.emit_notice("skills", false, "Skill inspect task failed")
                    .await
            }
        }
    }

    /// Import a skill from a GitHub repo/tree URL or a raw `SKILL.md` URL.
    ///
    /// A GitHub repo root/tree URL returns a contents API directory listing
    /// (a JSON array), so follow the picked entry's API URL — the `SKILL.md`
    /// file, or a single subdirectory at most twice — instead of expecting
    /// file content from the listing itself. Only strict
    /// `https://api.github.com/...` URLs are followed (see
    /// [`import::pick_listing_entry`]); the recorded source URL stays the
    /// user's original URL so update/re-import repeats the same descent.
    async fn import_url(&mut self, url: &str) {
        let target = match import::normalize_url(url) {
            Ok(target) => target,
            Err(err) => {
                self.emit_notice("skills", false, err).await;
                return;
            }
        };
        let pat = self.shared.provider_key("git_pat");
        let fetch = import::import_request(&target, pat.as_deref());
        let mut current_url = fetch.url;
        let mut uses_api = fetch.uses_api;
        let mut descents = 0_usize;
        for _ in 0..4 {
            let bytes = match self.fetch_import_bytes(&current_url, pat.as_deref()).await {
                Ok(bytes) => bytes,
                Err(err) => {
                    self.emit_notice("skills", false, err).await;
                    return;
                }
            };
            if !uses_api {
                self.install_imported(&bytes, url).await;
                return;
            }
            match import::api_skill_bytes(&bytes) {
                Ok(import::ApiSkillBody::File(bytes)) => {
                    self.install_imported(&bytes, url).await;
                    return;
                }
                Ok(import::ApiSkillBody::Listing(entries)) => {
                    let picked = match import::pick_listing_entry(&entries) {
                        Ok(picked) => picked,
                        Err(err) => {
                            self.emit_notice("skills", false, err).await;
                            return;
                        }
                    };
                    if picked.kind == "dir" {
                        descents += 1;
                        if descents > 2 {
                            self.emit_notice(
                                "skills",
                                false,
                                "SKILL.md not found within two directories of the import URL",
                            )
                            .await;
                            return;
                        }
                    }
                    current_url = picked.url;
                    uses_api = import::is_api_github_url(&current_url);
                }
                Err(err) => {
                    self.emit_notice("skills", false, err).await;
                    return;
                }
            }
        }
        self.emit_notice("skills", false, "Skill import followed too many listings")
            .await;
    }

    /// Fetch one import URL, attaching the PAT only to a strict API host.
    async fn fetch_import_bytes(
        &mut self,
        url: &str,
        pat: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        let target = import::ImportTarget {
            api_url: url.to_owned(),
            download_url: url.to_owned(),
            subdir: String::new(),
        };
        let fetch = import::import_request(&target, pat);
        // GitHub's API rejects requests without a User-Agent (HTTP 403);
        // reqwest sends none by default.
        let mut request = self
            .http_client()
            .get(&fetch.url)
            .header("user-agent", "Mesa-Android");
        if let Some(value) = &fetch.authorization {
            // Only a strictly validated api.github.com URL carries a token.
            request = request.header("authorization", value.as_str());
        }
        let response = request
            .send()
            .await
            .map_err(|_| "Skill download failed".to_owned())?;
        if !response.status().is_success() {
            return Err("Skill download was rejected".to_owned());
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_IMPORT_BYTES as u64)
        {
            return Err("Skill download is too large".to_owned());
        }
        bounded_bytes(response)
            .await
            .ok_or_else(|| "Skill download is too large".to_owned())
    }

    /// Open the Android file picker to import a local `SKILL.md` file.
    async fn request_skill_file_import(&mut self) {
        let id = format!("skill-{}", new_id("pick"));
        self.pending_pick = Some((id.clone(), "skill".to_owned()));
        let _ = self.shared.transport.host_request("pick_file", &id);
        self.emit_notice("skills", true, "Choose a SKILL.md file to import")
            .await;
    }

    /// Read, parse and install a locally picked `SKILL.md` file.
    pub(super) async fn on_skill_file_picked(&mut self, path: &str, name: &str) {
        let source = PathBuf::from(path);
        let read = tokio::task::spawn_blocking(move || read_staged_skill_file(&source)).await;
        let raw = match read {
            Ok(Ok(raw)) => raw,
            Ok(Err(err)) => {
                self.emit_notice("skills", false, err).await;
                return;
            }
            Err(_) => {
                self.emit_notice("skills", false, "Skill file read failed")
                    .await;
                return;
            }
        };
        let parsed = match frontmatter::parse_skill_md(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.emit_notice("skills", false, format!("Invalid SKILL.md: {err}"))
                    .await;
                return;
            }
        };
        let slug = import_file_slug(name, &parsed.name);
        if !frontmatter::valid_slug(&slug) {
            self.emit_notice(
                "skills",
                false,
                "Imported skill name must contain ASCII letters or digits",
            )
            .await;
            return;
        }
        if catalog::is_builtin(&slug) {
            self.emit_notice("skills", false, "Cannot overwrite a built-in skill")
                .await;
            return;
        }
        if self.skill_exists(&slug).await {
            self.emit_notice("skills", false, "A skill with this slug already exists")
                .await;
            return;
        }
        self.open_cli = None;
        let row = SkillRow {
            slug: slug.clone(),
            name: parsed.name.clone(),
            description: parsed.description.clone(),
            category: parsed.category.clone(),
            source_url: String::new(),
            enabled: true,
        };
        let root = self.skill_root();
        let written =
            tokio::task::spawn_blocking(move || SkillStore::new(root).install(&slug, &parsed, ""))
                .await;
        self.finish_install(row, written).await;
    }

    /// Parse and install a downloaded `SKILL.md` document.
    async fn install_imported(&mut self, bytes: &[u8], source_url: &str) {
        let raw = String::from_utf8_lossy(bytes);
        let parsed = match frontmatter::parse_skill_md(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.emit_notice(
                    "skills",
                    false,
                    format!("Imported SKILL.md is invalid: {err}"),
                )
                .await;
                return;
            }
        };
        let slug = import_slug(source_url, &parsed.name);
        if !frontmatter::valid_slug(&slug) {
            self.emit_notice("skills", false, "Imported skill slug is invalid")
                .await;
            return;
        }
        if catalog::is_builtin(&slug) {
            self.emit_notice("skills", false, "Cannot overwrite a built-in skill")
                .await;
            return;
        }
        // A URL import must not silently replace a curated or hand-written
        // skill that happens to share its slug.
        let occupied = self
            .load_app_data()
            .await
            .and_then(|data| data.skills.into_iter().find(|row| row.slug == slug))
            .is_some_and(|row| row.source_url.is_empty());
        if occupied {
            self.emit_notice("skills", false, "A skill with this name already exists")
                .await;
            return;
        }
        let row = SkillRow {
            slug: slug.clone(),
            name: parsed.name.clone(),
            description: parsed.description.clone(),
            category: parsed.category.clone(),
            source_url: source_url.to_owned(),
            enabled: true,
        };
        let root = self.skill_root();
        let url = source_url.to_owned();
        let written = tokio::task::spawn_blocking(move || {
            SkillStore::new(root).install(&slug, &parsed, &url)
        })
        .await;
        self.finish_install(row, written).await;
    }

    /// Mirror every enabled skill (plus the built-in pilot workflow) into
    /// all harness skill directories.
    pub(super) async fn sync_skill_configs(&self) {
        let data_dir = self.shared.data_dir().to_path_buf();
        if !crate::ubuntu::ubuntu_ready(&data_dir) {
            return;
        }
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let rootfs = crate::ubuntu::ubuntu_rootfs_dir(&data_dir);
        let root = self.skill_root();
        let enabled: Vec<SkillRow> = data.skills.into_iter().filter(|row| row.enabled).collect();
        let synced = enabled.len();
        let joined = tokio::task::spawn_blocking(move || {
            sync::sync_all(&root, &sync::harness_skill_dirs(&rootfs), &enabled)
        })
        .await;
        match joined {
            Ok(Ok(())) => log::info!("synced {synced} skills into all harnesses"),
            Ok(Err(err)) => log::error!("skill sync failed: {err}"),
            Err(_) => log::error!("skill sync task failed"),
        }
    }

    /// Build the skill summaries and catalog advertised in one `AppSnapshot`.
    pub(super) fn skill_snapshot(
        &self,
        rows: &[SkillRow],
    ) -> (Vec<SkillSummary>, Vec<CatalogSkill>) {
        let store = SkillStore::new(self.skill_root());
        let skills = rows.iter().map(|row| store.summary(row)).collect();
        let catalog = catalog::catalog_entries()
            .into_iter()
            .map(|entry| entry.meta)
            .collect();
        (skills, catalog)
    }

    /// Expand any explicitly invoked `/<slug>` skills in a native API turn.
    pub(super) fn skill_prompt(&self, prompt: &str, rows: &[SkillRow]) -> String {
        let store = SkillStore::new(self.skill_root());
        let invoked: Vec<import::InvokableSkill> = rows
            .iter()
            .filter(|row| row.enabled)
            .filter_map(|row| {
                store
                    .detail(&row.slug)
                    .ok()
                    .map(|detail| import::InvokableSkill {
                        slug: row.slug.clone(),
                        name: row.name.clone(),
                        body: detail.raw_markdown,
                    })
            })
            .collect();
        import::expand_invoked_skills(prompt, &invoked)
    }
}

/// Read at most `MAX_IMPORT_BYTES` without buffering an unbounded response.
async fn bounded_bytes(mut response: reqwest::Response) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_IMPORT_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

/// Read at most `MAX_IMPORT_BYTES` from a staged local skill file and clean it up.
fn read_staged_skill_file(source: &Path) -> Result<String, String> {
    let result = (|| {
        let file = std::fs::File::open(source)
            .map_err(|_| "Could not read selected SKILL.md file".to_owned())?;
        let mut bytes = Vec::new();
        file.take((MAX_IMPORT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "Could not read selected SKILL.md file".to_owned())?;
        if bytes.len() > MAX_IMPORT_BYTES {
            return Err("Skill file is too large (max 512 KB)".to_owned());
        }
        if bytes.contains(&0) {
            return Err("Selected file is not a UTF-8 SKILL.md file".to_owned());
        }
        String::from_utf8(bytes)
            .map_err(|_| "Selected file is not a UTF-8 SKILL.md file".to_owned())
    })();
    let _ = std::fs::remove_file(source);
    result
}

/// Normalize free-form text into a valid skill slug with collapsed dashes.
fn slug_from_text(text: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    let capped = if trimmed.len() > 64 {
        &trimmed[..64]
    } else {
        trimmed
    };
    capped.trim_end_matches('-').to_owned()
}

/// Derive a stable slug from a locally picked file name and parsed skill title.
fn import_file_slug(file_name: &str, name: &str) -> String {
    let from_name = slug_from_text(name);
    if frontmatter::valid_slug(&from_name) {
        return from_name;
    }
    let stem = file_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    let stem = strip_markdown_ext(stem);
    if !stem.eq_ignore_ascii_case("skill") {
        let from_file = slug_from_text(stem);
        if frontmatter::valid_slug(&from_file) {
            return from_file;
        }
    }
    String::new()
}

fn strip_markdown_ext(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".markdown") {
        &name[..name.len() - ".markdown".len()]
    } else if lower.ends_with(".md") {
        &name[..name.len() - ".md".len()]
    } else {
        name
    }
}

/// Derive a stable slug from an imported URL or parsed skill title.
fn import_slug(source_url: &str, name: &str) -> String {
    let tail = strip_markdown_ext(
        source_url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default(),
    );
    if !tail.eq_ignore_ascii_case("skill") && frontmatter::valid_slug(tail) {
        let mut slug = tail.trim_matches('-').to_owned();
        slug.truncate(64);
        return slug.trim_end_matches('-').to_owned();
    }
    slug_from_text(name)
}
