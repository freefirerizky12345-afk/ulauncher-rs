//! Repository install sources, mirroring `ulauncher/internals/install_source.py`.
//!
//! Python chains `run_command`/`download_file` callbacks because everything runs on
//! the GTK thread. The Rust port keeps the public contract (never block the UI) by
//! exposing [`download_in_background`], which runs the whole install on a worker
//! thread and invokes the callback on the caller's main context. Internally the
//! steps are synchronous, which keeps the failure mapping easier to follow than a
//! nest of closures.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use crate::install_errors::InstallError;
use crate::json;
use crate::library::which;
use crate::paths;
use crate::subprocess_utils::{download_file_blocking, run_command_blocking};
use crate::untar::untar;

/// A resolved set of remote refs, keyed by the ref's basename (`apiv3`, `HEAD`, ...).
pub type RefMap = Vec<(String, String)>;

/// The cache entry is named `<repo_id>.git` to mark it as a bare repo.
pub fn repo_cache_path(repo_id: &str) -> PathBuf {
    paths::paths().repo_cache.join(format!("{repo_id}.git"))
}

/// Reclaim the repo's disposable bare-clone cache entry.
pub fn clear_repo_cache(repo_id: &str) {
    crate::fs::rmtree_ignore_errors(repo_cache_path(repo_id));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParseResult {
    pub repo_id: String,
    pub remote_url: String,
    pub browser_url: Option<String>,
    pub download_url_template: Option<String>,
}

/// Parse the smart/dumb git ref advertisement into `(ref, commit)` pairs.
///
/// Returns `None` for a malformed body, matching the `ValueError` the Python
/// version catches.
pub fn parse_refs_response(response_text: &str) -> Option<RefMap> {
    let stripped = response_text.trim();
    let lines: Vec<&str> = stripped.split('\n').collect();
    let mut rows: Vec<&str> = Vec::new();
    if let Some(last) = lines.last() {
        if *last == "0000" {
            // Convert the "smart" response to the readable "dumb" shape.
            // See https://www.git-scm.com/docs/http-protocol#_discovering_references
            for line in &lines[1..lines.len() - 1] {
                if line.starts_with("0000") {
                    let head = line.split('\0').next().unwrap_or("");
                    rows.push(head.get(8..).unwrap_or(""));
                } else {
                    rows.push(line.get(4..).unwrap_or(""));
                }
            }
        } else {
            rows = lines;
        }
    }
    let mut refs = Vec::new();
    for row in rows {
        if row.is_empty() {
            continue;
        }
        // Python unpacks exactly two fields, so extra columns are a malformed response.
        let mut parts = row.split_whitespace();
        let commit = parts.next()?;
        let reference = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let name = reference.rsplit('/').next().unwrap_or(reference);
        refs.push((name.to_string(), commit.to_string()));
    }
    Some(refs)
}

#[derive(Debug)]
struct ParsedUrl {
    scheme: String,
    netloc: String,
    path: String,
}

/// The subset of `urllib.parse.urlparse` Ulauncher depends on.
fn urlparse(url: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = match url.find(':') {
        Some(index) if is_scheme(&url[..index]) => {
            (url[..index].to_lowercase(), url[index + 1..].to_string())
        }
        _ => (String::new(), url.to_string()),
    };
    let (netloc, after_netloc) = if let Some(remainder) = rest.strip_prefix("//") {
        let end = remainder.find(['/', '?', '#']).unwrap_or(remainder.len());
        (remainder[..end].to_string(), &remainder[end..])
    } else {
        (String::new(), rest.as_str())
    };
    // `urlparse` rejects an unbalanced IPv6 literal instead of guessing.
    if netloc.matches('[').count() != netloc.matches(']').count() {
        return None;
    }
    let end = after_netloc.find(['?', '#']).unwrap_or(after_netloc.len());
    Some(ParsedUrl {
        scheme,
        netloc,
        path: after_netloc[..end].to_string(),
    })
}

fn is_scheme(candidate: &str) -> bool {
    let mut chars = candidate.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
}

/// `Path(...).as_uri()` for the absolute paths Ulauncher accepts.
fn path_as_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                uri.push(byte as char)
            }
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri
}

fn err(message: impl Into<String>) -> InstallError {
    InstallError::Url(message.into())
}

/// Parse a repo URL into its derived ids and URLs, or an error message if invalid.
pub fn parse_repo_url(input_url: &str) -> Result<UrlParseResult, InstallError> {
    let mut browser_url: Option<String> = None;
    let mut download_url_template: Option<String> = None;
    let mut input_url_is_ssl = false;
    let input_url = input_url.trim();
    let mut remote_url = input_url.to_string();
    // Convert an SSH endpoint to a URL. The result is not necessarily a supported
    // remote for the host, but the steps below need a parseable one.
    if remote_url.len() >= 4 && remote_url[..4].eq_ignore_ascii_case("git@") {
        input_url_is_ssl = true;
        remote_url = format!("https://{}", remote_url[4..].replace(':', "/"));
    }

    let Some(parsed) = urlparse(&remote_url) else {
        return Err(err(format!("Invalid URL: {input_url}")));
    };
    let mut path = parsed.path.trim_start_matches('/').to_string();
    let mut host = parsed.netloc.to_lowercase();
    remote_url = format!("https://{host}/{path}");

    if path.is_empty() {
        return Err(err(format!("Invalid URL: {input_url}")));
    }

    if parsed.scheme.is_empty() || parsed.scheme == "file" {
        if !Path::new(&parsed.path).is_dir() {
            return Err(err(format!("Invalid path: {input_url}")));
        }
        let local_path = json::resolve_path(&parsed.path);
        path = local_path
            .to_string_lossy()
            .trim_start_matches('/')
            .to_string();
        let uri = path_as_uri(&local_path);
        browser_url = Some(uri.clone());
        remote_url = uri;
        host = String::new();
    } else if matches!(host.as_str(), "github.com" | "gitlab.com" | "codeberg.org") {
        // GitLab projects can live in nested groups and separate the project path
        // from sub-pages with "/-"; the other hosts are always owner/repo.
        let trimmed = path.trim_end_matches('/').to_string();
        let project = if host == "gitlab.com" {
            trimmed.split("/-/").next().unwrap_or("").to_string()
        } else {
            trimmed.splitn(3, '/').take(2).collect::<Vec<_>>().join("/")
        };
        let project = project.strip_suffix(".git").unwrap_or(&project).to_string();
        let repo = project.rsplit('/').next().unwrap_or("");
        let user = project
            .rfind('/')
            .map(|index| &project[..index])
            .unwrap_or("");
        if user.is_empty() || repo.is_empty() || user == project {
            return Err(err(format!("Invalid URL: {input_url}")));
        }
        path = project.clone();
        let base_url = format!("https://{host}/{project}");
        browser_url = Some(base_url.clone());
        remote_url = format!("{base_url}.git");
        download_url_template = Some(if host == "gitlab.com" {
            format!("{base_url}/-/archive/[commit]/{repo}-[commit].tar.gz")
        } else {
            format!("{base_url}/archive/[commit].tar.gz")
        });
    } else if input_url_is_ssl {
        log::warn!(
            "Can not safely derive HTTPS URL from SSL URL input '{input_url}', Assuming: '{remote_url}'"
        );
    }

    if !remote_url.starts_with("file://") && host.is_empty() {
        return Err(err(format!("Invalid URL: {input_url}")));
    }

    let mut segments: Vec<String> = if host.is_empty() {
        Vec::new()
    } else {
        host.split('.').rev().map(str::to_string).collect()
    };
    segments.extend(path.to_lowercase().split('/').map(str::to_string));
    Ok(UrlParseResult {
        repo_id: segments.join("."),
        remote_url,
        browser_url,
        download_url_template,
    })
}

/// A cached bare clone plus the git operations the installers need.
struct BareRepo {
    git_dir: PathBuf,
    remote_url: String,
    url: String,
    synced: Cell<bool>,
}

impl BareRepo {
    fn new(git_dir: PathBuf, remote_url: String, url: String) -> Self {
        Self {
            git_dir,
            remote_url,
            url,
            synced: Cell::new(false),
        }
    }

    /// Ensure the cache holds an actual bare repo (an `objects` dir), not a leftover.
    fn is_repo(&self) -> bool {
        self.git_dir.join("objects").is_dir()
    }

    fn network_error(&self) -> InstallError {
        InstallError::Network(format!("Could not fetch remote {}.", self.url))
    }

    fn run_git(
        &self,
        args: &[&str],
        error_message: Option<&str>,
        skip_sync: bool,
    ) -> Result<String, InstallError> {
        if skip_sync || self.synced.get() {
            return self.run_git_once(args, error_message);
        }
        // The first command against a cold cache needs the clone/fetch first.
        self.fetch()?;
        self.synced.set(true);
        self.run_git_once(args, error_message)
    }

    fn run_git_once(
        &self,
        args: &[&str],
        error_message: Option<&str>,
    ) -> Result<String, InstallError> {
        let mut cmd = vec!["git".to_string()];
        cmd.extend(args.iter().map(|arg| arg.to_string()));
        run_command_blocking(&cmd, Some(&self.git_dir))
            .map_err(|error| self.map_failure(error_message, error.to_string()))
    }

    fn map_failure(&self, error_message: Option<&str>, error: String) -> InstallError {
        match error_message {
            Some(message) => InstallError::Install(format!("{message}: {error}")),
            None => self.network_error(),
        }
    }

    fn fetch(&self) -> Result<(), InstallError> {
        if self.is_repo() {
            self.run_git(
                &[
                    "fetch",
                    "origin",
                    "+refs/heads/*:refs/heads/*",
                    "--prune",
                    "--prune-tags",
                ],
                None,
                true,
            )?;
            self.synced.set(true);
            return Ok(());
        }

        // Missing, empty, or half-cloned: start from a clean dir so the next attempt
        // always clones instead of fetching a leftover.
        crate::fs::rmtree_ignore_errors(&self.git_dir);
        std::fs::create_dir_all(&self.git_dir).map_err(|error| {
            InstallError::Install(format!(
                "Failed to create repository directory {}: {error}",
                self.git_dir.display()
            ))
        })?;
        let remote = self.remote_url.clone();
        let result = self.run_git(&["clone", "--bare", &remote, "."], None, true);
        if result.is_err() {
            return Err(self.network_error());
        }
        self.synced.set(true);
        Ok(())
    }

    fn ls_remote(&self) -> Result<String, InstallError> {
        self.run_git(&["ls-remote", "."], None, false)
    }

    fn checkout(&self, work_tree: &Path, commit_hash: &str) -> Result<(), InstallError> {
        let work_tree_arg = format!("--work-tree={}", work_tree.display());
        self.run_git(
            &[&work_tree_arg, "checkout", commit_hash, "."],
            Some(&format!("Failed to checkout commit {commit_hash}")),
            false,
        )
        .map(|_| ())
    }

    fn commit_timestamp(&self, commit_hash: &str) -> Result<String, InstallError> {
        self.run_git(
            &["show", "-s", "--format=%ct", commit_hash],
            Some(&format!("Failed to read commit {commit_hash}")),
            false,
        )
    }
}

/// Python's `datetime.fromtimestamp(t, timezone.utc)` bounds, as Unix seconds.
const MIN_TIMESTAMP: f64 = -62_135_596_800.0;
const MAX_TIMESTAMP: f64 = 253_402_300_799.0;

fn parse_commit_timestamp(stdout: &str, commit_hash: &str) -> Result<f64, InstallError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(InstallError::Install(format!(
            "Failed to read commit {commit_hash}"
        )));
    }
    let Ok(timestamp) = trimmed.parse::<f64>() else {
        return Err(InstallError::Install(format!(
            "Failed to parse commit timestamp for {commit_hash}"
        )));
    };
    // Rejected here, not when the record formats it as a date after the swap.
    if !timestamp.is_finite() || !(MIN_TIMESTAMP..=MAX_TIMESTAMP).contains(&timestamp) {
        return Err(InstallError::Install(format!(
            "Failed to parse commit timestamp for {commit_hash}"
        )));
    }
    Ok(timestamp)
}

/// A parsed repository URL plus the operations to install from it.
#[derive(Debug, Clone)]
pub struct InstallSource {
    pub url: String,
    pub repo_id: String,
    pub remote_url: String,
    pub browser_url: Option<String>,
    pub download_url_template: Option<String>,
}

impl InstallSource {
    pub fn new(url: &str) -> Result<Self, InstallError> {
        let stripped = url.trim();
        let parsed = parse_repo_url(stripped).map_err(|error| {
            log::warn!("{}", error.message());
            error
        })?;
        Ok(Self {
            url: stripped.to_string(),
            repo_id: parsed.repo_id,
            remote_url: parsed.remote_url,
            browser_url: parsed.browser_url,
            download_url_template: parsed.download_url_template,
        })
    }

    fn repo(&self) -> BareRepo {
        BareRepo::new(
            repo_cache_path(&self.repo_id),
            self.remote_url.clone(),
            self.url.clone(),
        )
    }

    fn network_error(&self) -> InstallError {
        InstallError::Network(format!("Could not fetch remote {}.", self.url))
    }

    fn get_refs(&self) -> Result<RefMap, InstallError> {
        if which("git").is_none() {
            return self.get_refs_http();
        }
        let stdout = self.repo().ls_remote()?;
        parse_refs_response(&stdout).ok_or_else(|| self.network_error())
    }

    /// `git` is not installed: fetch the dumb HTTP `info/refs` endpoint instead.
    fn get_refs_http(&self) -> Result<RefMap, InstallError> {
        let refs_url = format!("{}/info/refs?service=git-upload-pack", self.remote_url);
        let refs_path = temp_path("ulauncher_refs_", ".refs");
        let access_error = || {
            InstallError::Network(format!(
                "Could not access repository resource \"{}\"",
                self.url
            ))
        };
        let downloaded = download_file_blocking(&refs_url, &refs_path);
        let result = match downloaded {
            Ok(()) => match std::fs::read_to_string(&refs_path) {
                Ok(text) => parse_refs_response(&text).ok_or_else(access_error),
                Err(_) => Err(access_error()),
            },
            Err(_) => Err(access_error()),
        };
        let _ = std::fs::remove_file(&refs_path);
        result
    }

    /// Resolve the commit hash for the highest compatible `apiv*` ref, falling back
    /// to `HEAD`.
    pub fn get_compatible_hash(&self) -> Result<String, InstallError> {
        let refs = self.get_refs()?;
        let api_version = paths::api_version();
        // Python's `max(compatible, key=get_version)` keeps the first of equal keys,
        // so a strict comparison is what preserves that tie-break.
        let mut best: Option<((u64, u64), &str)> = None;
        for (reference, sha) in &refs {
            let Some(version) = reference.strip_prefix("apiv") else {
                continue;
            };
            if !crate::version::satisfies(api_version, version) {
                continue;
            }
            let parsed = crate::version::get_version(version);
            if best.is_none_or(|(current, _)| parsed > current) {
                best = Some((parsed, sha));
            }
        }
        if let Some((_, sha)) = best {
            return Ok(sha.to_string());
        }
        Ok(refs
            .iter()
            .find(|(reference, _)| reference == "HEAD")
            .map(|(_, sha)| sha.clone())
            .unwrap_or_else(|| "HEAD".to_string()))
    }

    /// Populate `target_dir` with the repo. The directory is replaced wholesale, so
    /// callers pass a staging dir.
    pub fn download(
        &self,
        target_dir: &Path,
        commit_hash: Option<&str>,
    ) -> Result<(String, f64), InstallError> {
        let hash = match commit_hash {
            Some(hash) => hash.to_string(),
            None => self.get_compatible_hash()?,
        };
        self.download_with_hash(target_dir, &hash)
    }

    fn download_with_hash(
        &self,
        target_dir: &Path,
        commit_hash: &str,
    ) -> Result<(String, f64), InstallError> {
        if let Some(template) = &self.download_url_template {
            let download_url = template.replace("[commit]", commit_hash);
            let tar_path = temp_path("ulauncher_dl_", ".tar.gz");
            let downloaded = download_file_blocking(&download_url, &tar_path);
            let result = match downloaded {
                Ok(()) => self.extract_and_install(target_dir, &tar_path, commit_hash),
                Err(error) => Err(InstallError::Install(format!(
                    "Failed to download from {download_url}: {error}"
                ))),
            };
            let _ = std::fs::remove_file(&tar_path);
            return result;
        }

        if which("git").is_none() {
            return Err(InstallError::Install(format!(
                "Could not fetch from {} without git. Install git and try again.",
                self.url
            )));
        }
        std::fs::create_dir_all(target_dir).map_err(|error| {
            InstallError::Install(format!("Failed to stage install of {}: {error}", self.url))
        })?;
        let repo = self.repo();
        repo.checkout(target_dir, commit_hash)?;
        let stdout = repo.commit_timestamp(commit_hash)?;
        let timestamp = parse_commit_timestamp(&stdout, commit_hash)?;
        Ok((commit_hash.to_string(), timestamp))
    }

    fn extract_and_install(
        &self,
        target_dir: &Path,
        tar_path: &Path,
        commit_hash: &str,
    ) -> Result<(String, f64), InstallError> {
        let tmp_root = temp_path("ulauncher_install_", "");
        std::fs::create_dir_all(&tmp_root).map_err(|error| {
            InstallError::Install(format!("Failed to install {}: {error}", self.url))
        })?;
        let result = (|| -> Result<(String, f64), InstallError> {
            untar(tar_path, &tmp_root, true, 0).map_err(|error| {
                InstallError::Install(format!("Failed to install {}: {error}", self.url))
            })?;
            let entries: Vec<PathBuf> = std::fs::read_dir(&tmp_root)
                .map_err(|error| {
                    InstallError::Install(format!("Failed to install {}: {error}", self.url))
                })?
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .collect();
            if entries.len() != 1 {
                return Err(InstallError::Install(format!(
                    "Invalid archive for {}.",
                    self.url
                )));
            }
            let extracted = &entries[0];
            // A rename into an existing dir would nest it instead of replacing it.
            if target_dir.is_dir() {
                crate::fs::rmtree_ignore_errors(target_dir);
            }
            if let Some(parent) = target_dir.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            // Extraction happens under the temp dir, which may be on a different
            // filesystem than the install target; move_dir copies across devices.
            crate::fs::move_dir(extracted, target_dir).map_err(|error| {
                InstallError::Install(format!("Failed to install {}: {error}", self.url))
            })?;
            let mtime = std::fs::metadata(target_dir)
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs_f64())
                .unwrap_or(0.0);
            Ok((commit_hash.to_string(), mtime))
        })();
        crate::fs::rmtree_ignore_errors(&tmp_root);
        result
    }
}

fn temp_path(prefix: &str, suffix: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("{prefix}{}_{id}{suffix}", std::process::id()))
}

/// Parse a URL into a source, reporting a URL error the way `resolve_source` does.
pub fn resolve_source(url: &str) -> Result<InstallSource, InstallError> {
    InstallSource::new(url)
}

/// Run `install` on a worker thread and deliver its result on the caller's context.
///
/// Ulauncher's installers are callback-based so git and downloads never block the
/// UI; this keeps that contract while letting the install steps stay sequential.
/// The callback may capture non-`Send` state (the registry's `Rc`s); it is only
/// ever touched on the thread that created it.
pub fn download_in_background<F>(
    source: InstallSource,
    target_dir: PathBuf,
    commit_hash: Option<String>,
    on_done: F,
) where
    F: FnOnce(Result<(String, f64), InstallError>) + 'static,
{
    crate::scheduling::run_on_worker(
        move || source.download(&target_dir, commit_hash.as_deref()),
        on_done,
    );
}

/// Whether `data` is a theme manifest the legacy theme loader accepts.
fn is_theme_manifest(data: &json::Json, base_dir: &Path) -> bool {
    let Some(object) = data.as_object() else {
        return false;
    };
    match object.get("name").and_then(json::Json::as_str) {
        Some(name) if !name.is_empty() => {}
        _ => return false,
    }
    if !crate::data::py_truthy(object.get("css_file").unwrap_or(&json::Json::Null)) {
        return false;
    }
    // `get_css_path()` prefers the gtk 3.20 field when present, so match that.
    let css_file = if object.contains_key("css_file_gtk_3.20+") {
        object.get("css_file_gtk_3.20+")
    } else {
        object.get("css_file")
    };
    match css_file.and_then(json::Json::as_str) {
        Some(css_file) => base_dir.join(css_file).is_file(),
        None => false,
    }
}

fn read_manifest(path: &Path) -> Option<json::Json> {
    let text = std::fs::read_to_string(path).ok()?;
    json::parse_py(&text).ok()
}

/// Collect `manifest.json` paths top-down, matching the loader's `**/manifest.json` scan.
fn walk_manifests(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(directory) = queue.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        // `os.walk` visits in directory order; sorting keeps this deterministic.
        children.sort();
        let mut subdirectories = Vec::new();
        for path in children {
            if path.is_dir() {
                subdirectories.push(path);
            } else if path.file_name().is_some_and(|name| name == "manifest.json") {
                found.push(path);
            }
        }
        // Depth first, top-down: the queue is LIFO, so push in reverse.
        for directory in subdirectories.into_iter().rev() {
            queue.push(directory);
        }
    }
    found
}

/// Classify a staged repository tree as an extension or a theme.
///
/// First match wins: root manifest > nested theme manifests > extension manifests
/// > root `*.css`.
pub fn categorize(staged_dir: &Path) -> Result<&'static str, String> {
    let root_manifest = staged_dir.join("manifest.json");
    if root_manifest.is_file() {
        if let Some(data) = read_manifest(&root_manifest) {
            if data.as_object().is_some() {
                // Match the loader: the css file must exist, not just the fields.
                return Ok(if is_theme_manifest(&data, staged_dir) {
                    "theme"
                } else {
                    "extension"
                });
            }
        }
    }

    // Manifest themes may nest a variant per subdir.
    let mut parsed_manifest = false;
    for manifest_path in walk_manifests(staged_dir) {
        let Some(data) = read_manifest(&manifest_path) else {
            continue;
        };
        if data.as_object().is_none() {
            continue;
        }
        parsed_manifest = true;
        let parent = manifest_path.parent().unwrap_or(staged_dir);
        if is_theme_manifest(&data, parent) {
            return Ok("theme");
        }
    }
    if parsed_manifest {
        return Ok("extension");
    }
    // A root css is a flat theme. Nested css is ignored since the loader never finds it.
    let has_root_css = std::fs::read_dir(staged_dir)
        .map(|entries| {
            entries.filter_map(|entry| entry.ok()).any(|entry| {
                let path = entry.path();
                path.is_file() && path.extension().is_some_and(|extension| extension == "css")
            })
        })
        .map_err(|error| format!("Could not read {}: {error}", staged_dir.display()))?;
    if has_root_css {
        return Ok("theme");
    }
    Err(format!(
        "{} is not a recognized extension or theme",
        staged_dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-install-{}-{id}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn parse_ok(url: &str) -> UrlParseResult {
        parse_repo_url(url).unwrap()
    }

    #[test]
    fn https_urls_are_sanitized() {
        assert_eq!(
            parse_ok("https://example.com/user/repo").remote_url,
            "https://example.com/user/repo"
        );
        assert!(parse_ok("http://example.com/user/repo")
            .remote_url
            .starts_with("https://"));
        assert_eq!(
            parse_ok("  https://example.com/path  ").remote_url,
            "https://example.com/path"
        );
        assert_eq!(
            parse_ok("https://github.com/user/repo").remote_url,
            "https://github.com/user/repo.git"
        );
        assert_eq!(
            parse_ok("git@gitlab.com:user/repo.git").remote_url,
            "https://gitlab.com/user/repo.git"
        );
        assert_eq!(
            parse_ok("https://github.com/user/repo/blob/master").remote_url,
            "https://github.com/user/repo.git"
        );
        assert_eq!(
            parse_ok("https://gitlab.com/u/repo/-/issues").remote_url,
            "https://gitlab.com/u/repo.git"
        );
        assert_eq!(
            parse_ok("https://codeberg.org/u/repo/wiki").remote_url,
            "https://codeberg.org/u/repo.git"
        );
    }

    #[test]
    fn browser_url_is_derived() {
        assert_eq!(
            parse_ok("git@gitlab.com:user/repo.git")
                .browser_url
                .as_deref(),
            Some("https://gitlab.com/user/repo")
        );
        assert_eq!(parse_ok("https://example.com/user/repo").browser_url, None);
    }

    #[test]
    fn gitlab_subgroups_are_preserved() {
        let result = parse_ok("https://gitlab.com/group/subgroup/repo");
        assert_eq!(result.repo_id, "com.gitlab.group.subgroup.repo");
        assert_eq!(
            result.browser_url.as_deref(),
            Some("https://gitlab.com/group/subgroup/repo")
        );
        assert_eq!(
            result.remote_url,
            "https://gitlab.com/group/subgroup/repo.git"
        );
        assert_eq!(
            result.download_url_template.as_deref(),
            Some("https://gitlab.com/group/subgroup/repo/-/archive/[commit]/repo-[commit].tar.gz")
        );
        assert_eq!(
            parse_ok("git@gitlab.com:group/subgroup/repo.git")
                .browser_url
                .as_deref(),
            Some("https://gitlab.com/group/subgroup/repo")
        );
        assert_eq!(
            parse_ok("https://gitlab.com/group/subgroup/repo/-/issues").remote_url,
            "https://gitlab.com/group/subgroup/repo.git"
        );
    }

    #[test]
    fn repo_ids_are_reversed_hosts_plus_paths() {
        assert_eq!(
            parse_ok("https://github.com/user/repo").repo_id,
            "com.github.user.repo"
        );
        assert_eq!(
            parse_ok("https://example.co.uk/user/repo").repo_id,
            "uk.co.example.user.repo"
        );
        assert_eq!(
            parse_ok("https://gitlab.com/user/repo/-/issues").repo_id,
            "com.gitlab.user.repo"
        );
        assert_eq!(
            parse_ok("https://local/path/to/extension").repo_id,
            "local.path.to.extension"
        );
        assert_eq!(
            parse_ok("https://localhost/extension").repo_id,
            "localhost.extension"
        );
        assert_eq!(
            parse_ok("https://host.tld/user/repo").repo_id,
            "tld.host.user.repo"
        );
        assert_eq!(
            parse_ok("https://host.org/user/repo.git").repo_id,
            "org.host.user.repo.git"
        );
        assert_eq!(
            parse_ok("git@host.com:user/repo").repo_id,
            "com.host.user.repo"
        );
        assert_eq!(
            parse_ok("https://github.com/user/repo/tree/HEAD").repo_id,
            "com.github.user.repo"
        );
        assert_eq!(
            parse_ok("https://gitlab.com/user/repo.git").repo_id,
            "com.gitlab.user.repo"
        );
        assert_eq!(
            parse_ok("https://other.host/a/b/c/d").repo_id,
            "host.other.a.b.c.d"
        );
    }

    #[test]
    fn download_url_templates_match_the_hosts() {
        assert_eq!(
            parse_ok("https://github.com/user/repo")
                .download_url_template
                .as_deref(),
            Some("https://github.com/user/repo/archive/[commit].tar.gz")
        );
        assert_eq!(
            parse_ok("https://codeberg.org/user/repo")
                .download_url_template
                .as_deref(),
            Some("https://codeberg.org/user/repo/archive/[commit].tar.gz")
        );
        assert_eq!(
            parse_ok("https://gitlab.com/user/repo")
                .download_url_template
                .as_deref(),
            Some("https://gitlab.com/user/repo/-/archive/[commit]/repo-[commit].tar.gz")
        );
    }

    #[test]
    fn invalid_urls_are_rejected() {
        for url in [
            "https://example.com/",
            "https://[foo",
            "https:///user/repo",
            "https://github.com/owner",
            "https://gitlab.com/owner/",
            "git@codeberg.org:owner",
            "/nonexistent/path",
        ] {
            let error = parse_repo_url(url).unwrap_err();
            assert!(error.is_url_error(), "{url} should be a URL error");
        }
        assert!(InstallSource::new("INVALID URL").is_err());
    }

    #[test]
    fn local_paths_become_file_urls() {
        let dir = temp_dir("local");
        let input = dir.to_string_lossy().to_string();
        let result = parse_ok(&input);
        let expected_uri = path_as_uri(&dir);
        assert_eq!(result.remote_url, expected_uri);
        assert_eq!(result.browser_url.as_deref(), Some(expected_uri.as_str()));
        assert_eq!(parse_ok(&format!("file://{input}")).repo_id, result.repo_id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refs_response_parses_dumb_and_smart_shapes() {
        let dumb = "def456\trefs/heads/apiv3\nabc123\tHEAD\n";
        let refs = parse_refs_response(dumb).unwrap();
        assert_eq!(
            refs,
            vec![
                ("apiv3".to_string(), "def456".to_string()),
                ("HEAD".to_string(), "abc123".to_string()),
            ]
        );

        // Smart protocol: service banner line, NUL-separated attributes, then 0000.
        let smart = concat!("001e# service=git-upload-pack\n", "0000",);
        assert_eq!(parse_refs_response(smart).unwrap(), vec![]);
        let smart = format!(
            "001e# service=git-upload-pack\n0000{}abc123\tHEAD\0multi_ack\n0000",
            "003f"
        );
        let refs = parse_refs_response(&smart).unwrap();
        assert_eq!(refs, vec![("HEAD".to_string(), "abc123".to_string())]);
    }

    #[test]
    fn malformed_refs_response_is_rejected() {
        assert!(parse_refs_response("only-one-field\n").is_none());
        assert!(parse_refs_response("a b c\n").is_none());
    }

    #[test]
    fn compatible_hash_prefers_the_highest_matching_apiv() {
        let refs = vec![
            ("apiv3".to_string(), "v3".to_string()),
            ("apiv3.2".to_string(), "v32".to_string()),
            ("apiv4".to_string(), "v4".to_string()),
            ("HEAD".to_string(), "head".to_string()),
        ];
        // The API version is 3.0, so "apiv3.2" (which requires 3.2) must not match.
        let best = |api_version: &str| -> String {
            refs.iter()
                .filter_map(|(reference, sha)| {
                    let version = reference.strip_prefix("apiv")?;
                    crate::version::satisfies(api_version, version)
                        .then(|| (crate::version::get_version(version), sha.clone()))
                })
                .max_by(|(left, _), (right, _)| left.cmp(right))
                .map(|(_, sha)| sha)
                .unwrap_or_else(|| "HEAD".to_string())
        };
        assert_eq!(best("3.0"), "v3");
        assert_eq!(best("3.2"), "v32");
        assert_eq!(best("4.0"), "v4");
        assert_eq!(best("5.0"), "HEAD");
    }

    #[test]
    fn commit_timestamps_are_validated() {
        assert_eq!(
            parse_commit_timestamp("1700000000\n", "abc").unwrap(),
            1.7e9
        );
        assert!(parse_commit_timestamp("", "abc").is_err());
        assert!(parse_commit_timestamp("not-a-timestamp", "abc").is_err());
        assert!(parse_commit_timestamp("99999999999999", "abc").is_err());
        assert!(parse_commit_timestamp("-62135596801", "abc").is_err());
    }

    fn write(path: &Path, content: &str) {
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn categorize_prefers_the_root_manifest() {
        let root = temp_dir("categorize-root");
        write(
            &root.join("manifest.json"),
            r#"{"name": "x", "css_file": "theme.css"}"#,
        );
        write(&root.join("theme.css"), ".app {}");
        assert_eq!(categorize(&root).unwrap(), "theme");

        // Missing css file means the loader would never see it as a theme.
        std::fs::remove_file(root.join("theme.css")).unwrap();
        assert_eq!(categorize(&root).unwrap(), "extension");

        write(
            &root.join("manifest.json"),
            r#"{"name": "x", "css_file_gtk_3.20+": "theme.css"}"#,
        );
        write(&root.join("theme.css"), ".app {}");
        assert_eq!(categorize(&root).unwrap(), "extension");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn categorize_rejects_manifests_without_name_or_css_file() {
        for manifest in [
            r#"{"css_file": "theme.css"}"#,
            r#"{"name": "x", "api_version": "3"}"#,
        ] {
            let root = temp_dir("categorize-fields");
            write(&root.join("manifest.json"), manifest);
            assert_eq!(categorize(&root).unwrap(), "extension");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn categorize_handles_nested_theme_manifests() {
        let root = temp_dir("categorize-nested");
        write(
            &root.join("manifest.json"),
            r#"{"name": "x", "api_version": "3"}"#,
        );
        let variant = root.join("variant");
        std::fs::create_dir_all(&variant).unwrap();
        write(
            &variant.join("manifest.json"),
            r#"{"name": "y", "css_file": "theme.css"}"#,
        );
        // Root manifest wins over the nested theme manifest.
        assert_eq!(categorize(&root).unwrap(), "extension");

        std::fs::remove_file(root.join("manifest.json")).unwrap();
        assert_eq!(categorize(&root).unwrap(), "extension");

        write(&variant.join("theme.css"), ".app {}");
        assert_eq!(categorize(&root).unwrap(), "theme");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn categorize_falls_back_to_root_css() {
        let root = temp_dir("categorize-css");
        write(&root.join("my-theme.css"), ".app {}");
        assert_eq!(categorize(&root).unwrap(), "theme");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn categorize_rejects_unrecognized_content() {
        let empty = temp_dir("categorize-empty");
        assert!(categorize(&empty).is_err());
        write(&empty.join("readme.txt"), "hello");
        assert!(categorize(&empty).is_err());
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn invalid_root_manifest_falls_through_to_css() {
        let root = temp_dir("categorize-invalid");
        write(&root.join("manifest.json"), "{not json");
        write(&root.join("theme.css"), ".app {}");
        assert_eq!(categorize(&root).unwrap(), "theme");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_unparsable_nested_manifests_are_not_an_extension() {
        let root = temp_dir("categorize-unparsable");
        let variant = root.join("variant");
        std::fs::create_dir_all(&variant).unwrap();
        write(&variant.join("manifest.json"), "{not json");
        assert!(categorize(&root).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn repo_cache_path_uses_the_repo_id() {
        let path = repo_cache_path("com.github.user.repo");
        assert!(path.ends_with("com.github.user.repo.git"));
        assert!(path.starts_with(paths::paths().repo_cache.clone()));
    }
}
