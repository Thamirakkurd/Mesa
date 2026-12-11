//! GitHub skill import URLs and in-prompt skill invocation expansion.
//!
//! PAT handling is deliberately narrow: [`import_request`] attaches a Bearer
//! token only to a strictly validated `https://api.github.com/...` request.
//! The token is never placed in a URL and never sent to a raw file host or an
//! arbitrary third party.

use base64::Engine;

/// A normalized import source: an optional API listing plus a download URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportTarget {
    pub api_url: String,
    pub download_url: String,
    pub subdir: String,
}

/// Normalize `owner/repo`, a GitHub repo/tree URL, or a direct raw SKILL.md URL.
pub fn normalize_url(input: &str) -> Result<ImportTarget, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("skill import URL is empty".to_string());
    }
    if let Some(rest) = input.strip_prefix("https://") {
        return normalize_https(rest, input);
    }
    if input.contains("://") {
        return Err("only https:// URLs are supported".to_string());
    }
    normalize_repo(input)
}

/// One prepared import request: a URL and, at most, an API-only auth header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRequest {
    pub url: String,
    pub authorization: Option<String>,
    /// Whether `url` returns a GitHub contents API body needing [`api_skill_bytes`].
    pub uses_api: bool,
}

/// Select the API listing when present, otherwise the raw download URL.
///
/// A non-empty PAT is sent as `Authorization: Bearer <pat>` only to a strict
/// `https://api.github.com/...` host. Every other host (including
/// `raw.githubusercontent.com`) gets no header, and the token never appears in
/// the URL. GitHub no longer accepts `?access_token=`, which also leaked PATs
/// into request logs and redirects.
pub fn import_request(target: &ImportTarget, pat: Option<&str>) -> ImportRequest {
    let url = if target.api_url.is_empty() {
        &target.download_url
    } else {
        &target.api_url
    };
    let uses_api = is_api_github(url);
    let authorization = pat
        .filter(|token| !token.is_empty() && uses_api)
        .map(|token| format!("Bearer {token}"));
    ImportRequest {
        url: url.clone(),
        authorization,
        uses_api,
    }
}

/// One entry of a GitHub contents API directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingEntry {
    pub name: String,
    pub kind: String,
    pub url: String,
}

/// Body of a GitHub contents API response: either the decoded `SKILL.md`
/// file bytes, or a directory listing to follow one level deeper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiSkillBody {
    File(Vec<u8>),
    Listing(Vec<ListingEntry>),
}

/// Decode a GitHub contents API JSON response.
///
/// GitHub serves a file as base64 `content`, so a private-repo import can use
/// the authenticated API response directly without a second raw-host request.
/// A repo root or directory instead returns a JSON array; that becomes
/// [`ApiSkillBody::Listing`] so the caller can pick the `SKILL.md` entry (or a
/// single subdirectory to descend into) instead of failing on `.get("content")`.
pub fn api_skill_bytes(body: &[u8]) -> Result<ApiSkillBody, String> {
    const MAX_API_CONTENT_BYTES: usize = 1024 * 1024;
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|err| format!("invalid GitHub API response: {err}"))?;
    if let Some(items) = value.as_array() {
        let mut entries = Vec::new();
        for item in items {
            let name = item.get("name").and_then(serde_json::Value::as_str);
            let url = item.get("url").and_then(serde_json::Value::as_str);
            let (Some(name), Some(url)) = (name, url) else {
                continue;
            };
            entries.push(ListingEntry {
                name: name.to_owned(),
                kind: item
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                url: url.to_owned(),
            });
        }
        return Ok(ApiSkillBody::Listing(entries));
    }
    let content = value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "GitHub API response has no skill content".to_owned())?;
    let encoded: String = content.chars().filter(|ch| !ch.is_whitespace()).collect();
    if encoded.len() > MAX_API_CONTENT_BYTES * 4 / 3 + 4 {
        return Err("GitHub API skill content is too large".to_owned());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|err| format!("invalid GitHub API skill content: {err}"))?;
    Ok(ApiSkillBody::File(decoded))
}

/// Pick the entry to follow from one directory listing.
///
/// A `SKILL.md` entry (any case) wins; otherwise a single `dir` entry is the
/// descent target (the caller bounds how many descents it follows). The
/// chosen URL must be a strict `https://api.github.com/...` URL, so a PAT is
/// never sent to, and bytes are never fetched from, any other host.
pub fn pick_listing_entry(entries: &[ListingEntry]) -> Result<ListingEntry, String> {
    let picked = entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("SKILL.md"))
        .or_else(|| {
            let dirs: Vec<&ListingEntry> = entries
                .iter()
                .filter(|entry| entry.kind == "dir")
                .collect();
            if dirs.len() == 1 {
                Some(dirs[0])
            } else {
                None
            }
        })
        .ok_or_else(|| "GitHub directory has no SKILL.md to import".to_owned())?;
    if !is_api_github_url(&picked.url) {
        return Err("GitHub listing URL is not an api.github.com URL".to_owned());
    }
    Ok(picked.clone())
}

/// Strict check for a followable listing URL (`https://api.github.com/...`).
pub fn is_api_github_url(url: &str) -> bool {
    url.starts_with("https://api.github.com/") && is_api_github(url)
}

/// A skill that can be invoked with `/slug` inside a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvokableSkill {
    pub slug: String,
    pub name: String,
    pub body: String,
}

/// Prepend one block per invoked skill, then restore the original prompt.
///
/// A `/slug` token matches only at the start of the prompt or after whitespace,
/// and only when the whole token equals a known slug. Bodies are capped at
/// 16 KiB. Prompts with no recognized invocation are returned unchanged.
pub fn expand_invoked_skills(prompt: &str, skills: &[InvokableSkill]) -> String {
    let matched = find_invocations(prompt, skills);
    if matched.is_empty() {
        return prompt.to_string();
    }
    let mut out = String::new();
    for skill in matched {
        out.push_str("<skill name=\"");
        out.push_str(&skill.name.replace('"', "&quot;").replace('\n', " "));
        out.push_str("\">\n");
        out.push_str(bounded_body(&skill.body));
        out.push_str("\n</skill>\n");
    }
    out.push_str(prompt);
    out
}

fn normalize_https(rest: &str, input: &str) -> Result<ImportTarget, String> {
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, path),
        None => return Ok(direct_target(input)),
    };
    if !host.eq_ignore_ascii_case("github.com") {
        return Ok(direct_target(input));
    }
    let mut parts = path.split('/').filter(|part| !part.is_empty());
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if parts.next() == Some("tree") {
        let branch = parts.next().unwrap_or("");
        if !valid_component(branch) {
            return Err(format!("invalid branch name: {branch}"));
        }
        let subdir = parts.collect::<Vec<_>>().join("/");
        if !subdir.is_empty() && !is_safe_subdir(&subdir) {
            return Err(format!("unsafe GitHub subdirectory: {subdir}"));
        }
        return build_github(owner, repo, Some(branch), &subdir);
    }
    build_github(owner, repo, None, "")
}

fn normalize_repo(input: &str) -> Result<ImportTarget, String> {
    let mut parts = input.split('/').filter(|part| !part.is_empty());
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return Err(format!("expected owner/repo, got: {input}"));
    }
    build_github(owner, repo, None, "")
}

fn build_github(
    owner: &str,
    repo: &str,
    branch: Option<&str>,
    subdir: &str,
) -> Result<ImportTarget, String> {
    if !valid_component(owner) || !valid_component(repo) {
        return Err(format!("invalid GitHub owner or repo: {owner}/{repo}"));
    }
    let base = format!("https://api.github.com/repos/{owner}/{repo}/contents");
    let (api_url, download_url) = match branch {
        Some(branch) => {
            let api = if subdir.is_empty() {
                format!("{base}?ref={branch}")
            } else {
                format!("{base}/{subdir}?ref={branch}")
            };
            let path = if subdir.is_empty() {
                format!("{owner}/{repo}/{branch}/SKILL.md")
            } else {
                format!("{owner}/{repo}/{branch}/{subdir}/SKILL.md")
            };
            (api, format!("https://raw.githubusercontent.com/{path}"))
        }
        None => (
            base,
            format!("https://raw.githubusercontent.com/{owner}/{repo}/HEAD/SKILL.md"),
        ),
    };
    Ok(ImportTarget {
        api_url,
        download_url,
        subdir: subdir.to_string(),
    })
}

fn direct_target(url: &str) -> ImportTarget {
    ImportTarget {
        api_url: String::new(),
        download_url: url.to_string(),
        subdir: String::new(),
    }
}

/// GitHub owner/repo components allow `[A-Za-z0-9_.-]`, never `.` or `..`.
fn valid_component(value: &str) -> bool {
    if value.is_empty() || value == "." || value == ".." {
        return false;
    }
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn is_safe_subdir(subdir: &str) -> bool {
    subdir.split('/').all(valid_component)
}

/// Strict check for an `https://api.github.com/...` request.
///
/// The authority must match exactly: userinfo (`@`), fragments (`#`), ports,
/// backslashes and look-alike suffixes such as `api.github.com.evil.example`
/// are all rejected, so the Bearer token can only reach GitHub's API host.
fn is_api_github(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if rest.contains('@') || rest.contains('#') || rest.contains('\\') {
        return false;
    }
    let end = rest.find(['/', '?', ':']).unwrap_or(rest.len());
    let authority = &rest[..end];
    authority.eq_ignore_ascii_case("api.github.com")
        && matches!(rest.as_bytes().get(end), None | Some(&b'/') | Some(&b'?'))
}

const MAX_BODY_BYTES: usize = 16 * 1024;

/// Collect recognized invocations in appearance order, without duplicates.
fn find_invocations<'a>(prompt: &str, skills: &'a [InvokableSkill]) -> Vec<&'a InvokableSkill> {
    let bytes = prompt.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && is_slug_byte(bytes[end]) {
                end += 1;
            }
            if end > start {
                let token = &prompt[start..end];
                if let Some(skill) = longest_match(token, skills) {
                    push_unique(&mut found, skill);
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    found
}

fn push_unique<'a>(found: &mut Vec<&'a InvokableSkill>, skill: &'a InvokableSkill) {
    if !found.iter().any(|item| item.slug == skill.slug) {
        found.push(skill);
    }
}

fn is_slug_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
}

/// Exact token matches win; the longest slug is the tie-breaker.
fn longest_match<'a>(token: &str, skills: &'a [InvokableSkill]) -> Option<&'a InvokableSkill> {
    skills
        .iter()
        .filter(|skill| skill.slug == token)
        .max_by_key(|skill| skill.slug.len())
}

fn bounded_body(body: &str) -> &str {
    if body.len() <= MAX_BODY_BYTES {
        return body;
    }
    let mut end = MAX_BODY_BYTES;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    &body[..end]
}

#[cfg(test)]
mod tests {
    use base64::Engine;

    use super::{
        api_skill_bytes, expand_invoked_skills, import_request, is_api_github_url,
        normalize_url, pick_listing_entry, ApiSkillBody, ImportRequest, ImportTarget,
        InvokableSkill, ListingEntry,
    };

    #[test]
    fn normalizes_github_forms_and_raw_urls() {
        let repo = normalize_url("owner/repo").expect("owner/repo");
        assert_eq!(
            repo.api_url,
            "https://api.github.com/repos/owner/repo/contents"
        );
        assert_eq!(
            repo.download_url,
            "https://raw.githubusercontent.com/owner/repo/HEAD/SKILL.md",
        );
        assert!(repo.subdir.is_empty());
        assert_eq!(
            normalize_url("https://github.com/owner/repo").unwrap(),
            repo
        );
        let tree =
            normalize_url("https://github.com/owner/repo/tree/main/skills/demo").expect("tree URL");
        assert_eq!(
            tree.api_url,
            "https://api.github.com/repos/owner/repo/contents/skills/demo?ref=main",
        );
        assert_eq!(
            tree.download_url,
            "https://raw.githubusercontent.com/owner/repo/main/skills/demo/SKILL.md",
        );
        assert_eq!(tree.subdir, "skills/demo");
        let raw = "https://raw.githubusercontent.com/owner/repo/main/SKILL.md";
        let direct = normalize_url(raw).expect("raw URL");
        assert_eq!(
            direct,
            ImportTarget {
                api_url: String::new(),
                download_url: raw.to_string(),
                subdir: String::new(),
            },
        );
    }

    #[test]
    fn rejects_non_https_and_empty_components() {
        assert!(normalize_url("http://github.com/owner/repo").is_err());
        assert!(normalize_url("/repo").is_err());
        assert!(normalize_url("owner/").is_err());
        assert!(normalize_url("bad owner/repo").is_err());
        assert!(normalize_url("").is_err());
    }

    #[test]
    fn bearer_token_is_only_attached_to_the_api_host() {
        let api = "https://api.github.com/repos/o/r/contents";
        let raw = "https://raw.githubusercontent.com/o/r/main/SKILL.md";
        let target = ImportTarget {
            api_url: api.to_owned(),
            download_url: raw.to_owned(),
            subdir: String::new(),
        };
        assert_eq!(
            import_request(&target, Some("tok")),
            ImportRequest {
                url: api.to_owned(),
                authorization: Some("Bearer tok".to_owned()),
                uses_api: true,
            },
        );
        let direct = ImportTarget {
            api_url: String::new(),
            download_url: raw.to_owned(),
            subdir: String::new(),
        };
        let request = import_request(&direct, Some("tok"));
        assert_eq!(request.url, raw);
        assert_eq!(request.authorization, None);
        assert!(!request.uses_api);
        for spoof in [
            "https://api.github.com.evil.example/x",
            "https://user@api.github.com/x",
            "https://api.github.com:443/x",
            "https://api.github.com#@evil.example/x",
            "http://api.github.com/x",
        ] {
            let spoofed = ImportTarget {
                api_url: spoof.to_owned(),
                download_url: raw.to_owned(),
                subdir: String::new(),
            };
            let request = import_request(&spoofed, Some("tok"));
            assert_eq!(request.url, spoof);
            assert_eq!(request.authorization, None, "{spoof}");
        }
        assert_eq!(import_request(&target, Some("")).authorization, None);
        assert_eq!(import_request(&target, None).authorization, None);
    }

    #[test]
    fn api_skill_bytes_decodes_github_contents() {
        let raw = "---\nname: Demo\ndescription: hi\n---\n\nbody\n";
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
        let json = format!("{{\"content\":\"{encoded}\"}}");
        assert_eq!(
            api_skill_bytes(json.as_bytes()).expect("decode"),
            ApiSkillBody::File(raw.as_bytes().to_vec()),
        );
        assert!(api_skill_bytes(br#"{"download_url":null}"#).is_err());
        assert!(api_skill_bytes(b"not json").is_err());
    }

    #[test]
    fn api_skill_bytes_parses_a_directory_listing_array() {
        let json = r#"[
            {"name":"README.md","type":"file","url":"https://api.github.com/repos/o/r/contents/README.md"},
            {"name":"skill.md","type":"file","url":"https://api.github.com/repos/o/r/contents/skill.md"},
            {"name":"demo","type":"dir","url":"https://api.github.com/repos/o/r/contents/demo"}
        ]"#;
        let body = api_skill_bytes(json.as_bytes()).expect("listing");
        assert_eq!(
            body,
            ApiSkillBody::Listing(vec![
                ListingEntry {
                    name: "README.md".to_owned(),
                    kind: "file".to_owned(),
                    url: "https://api.github.com/repos/o/r/contents/README.md".to_owned(),
                },
                ListingEntry {
                    name: "skill.md".to_owned(),
                    kind: "file".to_owned(),
                    url: "https://api.github.com/repos/o/r/contents/skill.md".to_owned(),
                },
                ListingEntry {
                    name: "demo".to_owned(),
                    kind: "dir".to_owned(),
                    url: "https://api.github.com/repos/o/r/contents/demo".to_owned(),
                },
            ]),
        );
    }

    #[test]
    fn listing_pick_prefers_skill_md_then_a_single_dir() {
        let api = "https://api.github.com/repos/o/r/contents";
        let entries = vec![
            ListingEntry {
                name: "demo".to_owned(),
                kind: "dir".to_owned(),
                url: format!("{api}/demo"),
            },
            ListingEntry {
                name: "SKILL.md".to_owned(),
                kind: "file".to_owned(),
                url: format!("{api}/SKILL.md"),
            },
        ];
        assert_eq!(pick_listing_entry(&entries).unwrap().name, "SKILL.md");
        // No SKILL.md: the single subdirectory is the descent target.
        let only_dir = entries[..1].to_vec();
        assert_eq!(pick_listing_entry(&only_dir).unwrap().name, "demo");
        // Two subdirectories and no SKILL.md cannot be guessed.
        let mut two_dirs = only_dir.clone();
        two_dirs.push(ListingEntry {
            name: "other".to_owned(),
            kind: "dir".to_owned(),
            url: format!("{api}/other"),
        });
        assert!(pick_listing_entry(&two_dirs).is_err());
    }

    #[test]
    fn listing_pick_rejects_non_api_urls() {
        for url in [
            "https://raw.githubusercontent.com/o/r/main/SKILL.md",
            "https://api.github.com.evil.example/repos/o/r/contents/SKILL.md",
            "https://evil.example/SKILL.md",
            "http://api.github.com/repos/o/r/contents/SKILL.md",
        ] {
            let entries = vec![ListingEntry {
                name: "SKILL.md".to_owned(),
                kind: "file".to_owned(),
                url: url.to_owned(),
            }];
            assert!(pick_listing_entry(&entries).is_err(), "{url}");
            assert!(!is_api_github_url(url), "{url}");
        }
        assert!(is_api_github_url("https://api.github.com/repos/o/r/contents/SKILL.md"));
    }

    #[test]
    fn expands_invocations_and_leaves_other_text_alone() {
        let skill = InvokableSkill {
            slug: "demo".to_string(),
            name: "Demo".to_string(),
            body: "Use demo rules.".to_string(),
        };
        let expanded = expand_invoked_skills("please /demo now", std::slice::from_ref(&skill));
        assert_eq!(
            expanded,
            "<skill name=\"Demo\">\nUse demo rules.\n</skill>\nplease /demo now",
        );
        let unrelated = "no skill mentioned here";
        assert_eq!(
            expand_invoked_skills(unrelated, std::slice::from_ref(&skill)),
            unrelated
        );
        let longer = InvokableSkill {
            slug: "demo-pro".to_string(),
            name: "Demo Pro".to_string(),
            body: "Pro rules.".to_string(),
        };
        let both = [skill, longer];
        assert!(expand_invoked_skills("x /demo-pro", &both).contains("Demo Pro"));
        assert!(!expand_invoked_skills("x /demo-pro", &both).contains("name=\"Demo\""));
        assert!(expand_invoked_skills("/demo", &[]).starts_with("/demo"));
    }
}
