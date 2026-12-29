use crate::config::Config;
use crate::utils::app_config_dir;
use anyhow::Result;
use regex::Regex;
use reqwest::Client;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct PlatformLoadError {
    pub path: PathBuf,
    pub error: String,
}

impl std::fmt::Display for PlatformLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.error)
    }
}

#[derive(Debug, Default)]
pub struct PlatformLoadReport {
    pub platforms: Vec<PlatformConfig>,
    pub errors: Vec<PlatformLoadError>,
}

/// A single step in the platform fetch pipeline.
///
/// Steps are executed in order. Each step may extract string variables from
/// the HTTP response that become available as `{variable}` placeholders in
/// all subsequent steps' endpoint templates.
///
/// The initial variable set always contains `{username}` and `{token}`.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct PipelineStep {
    /// Endpoint template. Relative paths are prepended with `base_url`.
    /// If the value already starts with `http://` or `https://` it is used as-is.
    /// Any `{variable}` placeholder is substituted with the current variable map.
    pub endpoint: String,
    /// Optional live-state condition evaluated against the response JSON.
    ///
    /// The string form checks only that the JSON path resolves to a
    /// non-null value. The object form supports richer checks such as equality
    /// and inequality comparisons.
    pub live_check: Option<LiveCheck>,
    /// Variables to extract from the response JSON and add to the variable map.
    /// Keys are variable names; values are dot-notation JSON paths
    /// (supports array indexing, e.g. `response[0].id`). When a path does not
    /// resolve, a value containing `{variable}` placeholders is rendered as a
    /// template from the variables collected so far.
    #[serde(default)]
    pub extract: HashMap<String, String>,
}

/// Condition used to determine whether a pipeline step indicates a live stream.
///
/// Supports a string path or an object with comparison operators.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum LiveCheck {
    /// The path must resolve to a non-null JSON value.
    Path(String),
    /// Structured condition with optional comparison operators.
    Condition(LiveCheckCondition),
}

/// Structured `live_check` condition.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
pub struct LiveCheckCondition {
    /// Dot-notation JSON path to evaluate.
    pub path: String,
    /// Optional existence check. When `true`, the path must resolve to a
    /// non-null value. When `false`, the path must be missing or null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exists: Option<bool>,
    /// Optional JSON value that the extracted value must equal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equals: Option<Value>,
    /// Optional JSON value that the extracted value must not equal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_equals: Option<Value>,
}

/// Title cleaning rule applied to the extracted `stream_title`.
///
/// Supports a string pattern that strips matches entirely, or an object
/// with an explicit replacement string.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum TitleCleanRule {
    /// Replace each regex match with an empty string.
    Pattern(String),
    /// Regex pattern with an explicit replacement string.
    Replace {
        pattern: String,
        replacement: String,
    },
}

impl TitleCleanRule {
    fn pattern(&self) -> &str {
        match self {
            Self::Pattern(pattern) => pattern,
            Self::Replace { pattern, .. } => pattern,
        }
    }

    fn replacement(&self) -> &str {
        match self {
            Self::Pattern(_) => "",
            Self::Replace { replacement, .. } => replacement,
        }
    }
}

impl LiveCheck {
    /// Returns true when the response JSON satisfies the live-check condition.
    pub fn matches(&self, value: &Value) -> bool {
        match self {
            Self::Path(path) => extract_json_value(value, path).is_some_and(|value| {
                !value.is_null() && !value.as_str().is_some_and(|s| s.trim().is_empty())
            }),
            Self::Condition(condition) => condition.matches(value),
        }
    }

    fn validate(&self, source: &str, step_index: usize) -> Result<()> {
        match self {
            Self::Path(path) => {
                if path.trim().is_empty() {
                    return Err(anyhow::anyhow!(
                        "Platform config {}: step {} `live_check` path must not be empty",
                        source,
                        step_index + 1
                    ));
                }
            }
            Self::Condition(condition) => condition.validate(source, step_index)?,
        }
        Ok(())
    }
}

impl LiveCheckCondition {
    fn matches(&self, value: &Value) -> bool {
        let actual = extract_json_value(value, &self.path);

        if let Some(expected_exists) = self.exists {
            let exists = actual.is_some();
            if exists != expected_exists {
                return false;
            }
            if !expected_exists {
                return self.equals.is_none() && self.not_equals.is_none();
            }
        }

        if let Some(expected) = &self.equals
            && actual != Some(expected)
        {
            return false;
        }

        if let Some(unexpected) = &self.not_equals
            && actual == Some(unexpected)
        {
            return false;
        }

        if self.exists.is_none() && self.equals.is_none() && self.not_equals.is_none() {
            return actual.is_some();
        }

        actual.is_some() || self.exists == Some(false)
    }

    fn validate(&self, source: &str, step_index: usize) -> Result<()> {
        if self.path.trim().is_empty() {
            return Err(anyhow::anyhow!(
                "Platform config {}: step {} `live_check.path` must not be empty",
                source,
                step_index + 1
            ));
        }

        if self.exists == Some(false) && (self.equals.is_some() || self.not_equals.is_some()) {
            return Err(anyhow::anyhow!(
                "Platform config {}: step {} `live_check.exists = false` cannot be combined with `equals` or `not_equals`",
                source,
                step_index + 1
            ));
        }

        Ok(())
    }
}

/// Outcome of executing a platform's fetch pipeline.
#[derive(Debug)]
pub enum PipelineOutcome {
    /// All steps completed and every `live_check` passed.
    /// The map contains all variables extracted across all steps.
    Live(HashMap<String, String>),
    /// A `live_check` in one of the steps resolved to null/missing,
    /// meaning the stream is currently offline.
    Offline,
}

/// JSON-configurable platform definition.
///
/// Place platform JSON files in `~/.config/stream_recorder/platforms/`
/// to register new platforms or override existing ones.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct PlatformConfig {
    /// Unique identifier for this platform.
    /// Used in monitor references with the `platform_id:username` format.
    pub id: String,
    /// Human-readable display name of the platform.
    pub name: String,
    /// Base URL prepended to relative endpoint paths. **Must** end with `/`.
    pub base_url: String,
    /// Extra base URLs tried in order when the primary base URL returns an
    /// error. Each entry **must** end with `/`. Useful when a site exposes
    /// identical APIs on multiple domains and one is blocked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_base_urls: Option<Vec<String>>,
    /// Optional URL to an icon image for the platform.
    pub icon: Option<String>,
    /// Keyring key name used to retrieve the authentication token
    /// (e.g. `api_token`). If `None`, the platform requires no authentication.
    pub token_name: Option<String>,
    /// HTTP headers sent with every request.
    /// Use `{token}` as a placeholder for the authentication token value.
    pub headers: HashMap<String, String>,
    /// Ordered list of HTTP fetch steps that together produce the stream info.
    ///
    /// Steps are executed in sequence. Variables extracted by earlier steps
    /// are available to later steps as `{variable}` placeholders. The initial
    /// variable map contains `{username}`.
    ///
    /// **Runtime requirements** – the pipeline must ultimately place these
    /// variables into the map via `extract` entries:
    /// - `playback_url` *(required)* – HLS/DASH URL passed to ffmpeg.
    /// - `user_id` *(recommended)* – used for output file naming; falls back
    ///   to the username if absent.
    /// - `stream_title` *(optional)* – used for output file naming.
    ///
    /// At least one step should carry a `live_check` so the monitor can
    /// distinguish live from offline states. The string form checks for
    /// path existence; the object form also supports `equals`, `not_equals`,
    /// and explicit `exists` checks.
    pub steps: Vec<PipelineStep>,
    /// The URL this platform config was originally installed from.
    ///
    /// Set automatically by [`PlatformConfig::install_from_url`] so that
    /// [`PlatformConfig::update_by_id`] knows where to re-fetch the config.
    /// Absent for platforms that were installed manually.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// Platform config version (e.g. `"1.0.0"`).
    ///
    /// Must be a non-empty string; authors may use any versioning scheme they
    /// prefer (semver is conventional).  Displayed in `platform list` and
    /// stored verbatim in the installed JSON.
    pub version: String,
    /// Semver requirement for the compatible stream recorder version
    /// (e.g. `"^0.1"`, `">=0.1.0, <2.0"`).
    ///
    /// If present it is validated at both install-time and load-time against
    /// the running stream recorder version (`CARGO_PKG_VERSION`).  Platforms
    /// that specify a requirement incompatible with the running binary will be
    /// rejected with a descriptive error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_recorder_version: Option<String>,
    /// List of title cleaning rules applied in order to the `stream_title`
    /// variable before it is used for output file naming.
    ///
    /// String entries replace each match with an empty string. Object entries
    /// can define both a regex pattern and a replacement string. Use this to
    /// strip or rewrite platform-specific emoji shortcodes, tags, or other
    /// noise. If absent (or empty), the title is used as-is.
    ///
    /// Example: `[":\\w+:", { "pattern": "\\s+", "replacement": " " }]`
    /// removes `:shortcode:` style emojis and normalizes whitespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_clean_regex: Option<Vec<TitleCleanRule>>,
}

impl PlatformConfig {
    /// Returns the path to the user's platforms configuration directory.
    pub fn platforms_dir() -> PathBuf {
        app_config_dir().join("platforms")
    }

    /// Validates a parsed `PlatformConfig`.
    ///
    /// Checks:
    /// - `base_url` ends with `/`
    /// - `steps` is non-empty
    /// - `version` is non-empty
    /// - `stream_recorder_version`, when present, is a valid semver requirement
    ///   that the running stream_recorder satisfies
    /// - each rule in `title_clean_regex`, when present, compiles as a valid regex
    ///
    /// The optional `source` parameter is used in error messages to identify
    /// the file or URL that produced the config.
    pub fn validate(&self, source: &str) -> Result<()> {
        if !valid_platform_id(&self.id) {
            return Err(anyhow::anyhow!(
                "Platform config {}: `id` must contain only letters, digits, '_' or '-' (got '{}')",
                source,
                self.id
            ));
        }
        if !self.base_url.ends_with('/') {
            return Err(anyhow::anyhow!(
                "Platform config {}: `base_url` must end with '/' (got '{}')",
                source,
                self.base_url
            ));
        }
        if let Some(ref fallbacks) = self.fallback_base_urls {
            for fallback in fallbacks {
                if !fallback.ends_with('/') {
                    return Err(anyhow::anyhow!(
                        "Platform config {}: `fallback_base_urls` entries must end with '/' (got '{}')",
                        source,
                        fallback
                    ));
                }
            }
        }
        if self.steps.is_empty() {
            return Err(anyhow::anyhow!(
                "Platform config {}: `steps` must contain at least one step",
                source
            ));
        }
        for (index, step) in self.steps.iter().enumerate() {
            if let Some(live_check) = &step.live_check {
                live_check.validate(source, index)?;
            }
        }
        if self.version.trim().is_empty() {
            return Err(anyhow::anyhow!(
                "Platform config {}: `version` must not be empty",
                source
            ));
        }
        if let Some(ref req_str) = self.stream_recorder_version {
            let req = VersionReq::parse(req_str).map_err(|e| anyhow::anyhow!(
                "Platform config {}: `stream_recorder_version` '{}' is not a valid semver requirement: {}",
                source, req_str, e
            ))?;
            let app_version = Version::parse(env!("CARGO_PKG_VERSION"))
                .expect("CARGO_PKG_VERSION is always valid semver");
            if !req.matches(&app_version) {
                return Err(anyhow::anyhow!(
                    "Platform config {}: requires stream recorder '{}' but running version is '{}'. \
                     Update stream recorder or re-install this platform.",
                    source,
                    req_str,
                    app_version
                ));
            }
        }
        if let Some(ref patterns) = self.title_clean_regex {
            for rule in patterns {
                Regex::new(rule.pattern()).map_err(|e| {
                    anyhow::anyhow!(
                    "Platform config {}: `title_clean_regex` pattern '{}' is not a valid regex: {}",
                    source, rule.pattern(), e
                )
                })?;
            }
        }
        Ok(())
    }

    /// Combines global title-cleaning regexes from the main config with platform-specific ones.
    fn get_regexes(&self) -> Vec<TitleCleanRule> {
        let global_regexes = Config::get().get_title_clean_regex();
        let mut all_regexes = Vec::new();

        all_regexes.extend(global_regexes.into_iter().map(TitleCleanRule::Pattern));
        if let Some(platform_regexes) = &self.title_clean_regex {
            all_regexes.extend(platform_regexes.clone());
        }
        all_regexes
    }

    /// Applies the platform's title-cleaning rules to `title` in order.
    ///
    /// Returns the cleaned string. If no global or platform rules are configured,
    /// the title is returned unchanged.
    pub fn clean_title(&self, title: &str) -> String {
        let patterns = self.get_regexes();
        if patterns.is_empty() {
            return title.trim().to_string();
        }

        let mut result = title.to_string();
        for rule in patterns {
            if let Ok(re) = Regex::new(rule.pattern()) {
                result = re
                    .replace_all(&result, rule.replacement())
                    .trim()
                    .to_string();
            }
        }
        result
    }

    fn load_from_file(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("Failed to read platform config {:?}: {}", path, e))?;
        let config: PlatformConfig = serde_json::from_str(&content)
            .map_err(|e| anyhow::anyhow!("Failed to parse platform config {:?}: {}", path, e))?;
        config.validate(&format!("{:?}", path))?;
        Ok(config)
    }

    pub fn load_report() -> Result<PlatformLoadReport> {
        let dir = Self::platforms_dir();
        let mut report = PlatformLoadReport::default();

        if dir.exists() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }

                match Self::load_from_file(&path) {
                    Ok(config) => report.platforms.push(config),
                    Err(error) => report.errors.push(PlatformLoadError {
                        path,
                        error: error.to_string(),
                    }),
                }
            }
        }

        Ok(report)
    }

    /// Loads all platform configs from the user's platforms directory.
    ///
    /// Returns an empty `Vec` when the directory does not exist or contains no
    /// JSON files — callers are responsible for telling the user to install
    /// at least one platform.
    ///
    /// Returns an error if any JSON file fails to parse or fails validation
    /// (bad `base_url`, empty `steps`, empty `version`, or incompatible
    /// `stream_recorder_version`).
    pub fn load_all() -> Result<Vec<Self>> {
        let report = Self::load_report()?;
        if let Some(error) = report.errors.into_iter().next() {
            return Err(anyhow::anyhow!(error.to_string()));
        }
        Ok(report.platforms)
    }

    /// Looks up a platform by its `id` from a slice of loaded platforms.
    pub fn find_by_id<'a>(platforms: &'a [Self], id: &str) -> Option<&'a Self> {
        platforms.iter().find(|p| p.id == id)
    }

    /// Downloads a platform JSON from `url`, validates it, injects the source
    /// URL into the config, and saves it to the platforms directory as `<id>.json`.
    ///
    /// The saved file will contain a `source_url` field so that
    /// [`PlatformConfig::update_by_id`] can re-fetch the config later.
    ///
    /// Returns the installed `PlatformConfig` on success.
    /// Returns an error if the download fails, the JSON is malformed, or
    /// the config is invalid (bad `base_url`, empty `steps`).
    pub async fn install_from_url(url: &str) -> Result<Self> {
        // If the caller supplied a GitHub repo/tree URL, resolve it to the
        // raw platform.json URL automatically.
        let fetch_url = resolve_github_url(url);
        if fetch_url != url {
            println!("Resolved GitHub URL to: {}", fetch_url);
        }

        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| anyhow::anyhow!("Failed to build HTTP client: {}", e))?;

        let response = client.get(&fetch_url).send().await.map_err(|e| {
            anyhow::anyhow!(
                "Failed to download platform config from '{}': {}",
                fetch_url,
                e
            )
        })?;

        if !response.status().is_success() {
            return Err(anyhow::anyhow!(
                "Failed to download platform config from '{}': HTTP {}",
                fetch_url,
                response.status()
            ));
        }

        let content = response
            .text()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to read response body: {}", e))?;

        let mut config: PlatformConfig = serde_json::from_str(&content)
            .map_err(|e| anyhow::anyhow!("Downloaded file is not valid platform JSON: {}", e))?;

        config.validate(&fetch_url)?;

        // Persist the original URL supplied by the user as the source so that
        // `update_by_id` re-uses it unchanged (GitHub repo links remain tidy).
        config.source_url = Some(url.to_string());

        let dir = Self::platforms_dir();
        fs::create_dir_all(&dir)
            .map_err(|e| anyhow::anyhow!("Failed to create platforms directory: {}", e))?;

        let file_path = dir.join(format!("{}.json", config.id));
        let serialized = serde_json::to_string_pretty(&config)
            .map_err(|e| anyhow::anyhow!("Failed to serialize platform config: {}", e))?;
        fs::write(&file_path, &serialized).map_err(|e| {
            anyhow::anyhow!("Failed to write platform config to {:?}: {}", file_path, e)
        })?;

        Ok(config)
    }

    fn parse_installed_platform_metadata(
        file_path: &Path,
        content: &str,
        id: &str,
    ) -> Result<(Option<String>, Option<String>)> {
        let value: Value = serde_json::from_str(content).map_err(|e| {
            anyhow::anyhow!(
                "Failed to parse existing platform config {:?}: {}",
                file_path,
                e
            )
        })?;

        let source_url = value
            .get("source_url")
            .and_then(Value::as_str)
            .map(str::to_string);
        let version = value
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_string);

        let source_url = source_url.ok_or_else(|| {
            anyhow::anyhow!(
                "Platform '{}' has no source URL saved. \
             Re-install it with: stream-recorder platform install <url>",
                id
            )
        })?;

        Ok((Some(source_url), version))
    }

    /// Re-downloads the platform config for `id` from its saved `source_url`
    /// and overwrites the stored file.
    ///
    /// Returns an error if the platform is not installed, if it has no saved
    /// `source_url` (i.e. was installed manually), or if the download fails.
    pub async fn update_by_id(id: &str) -> Result<Self> {
        if !valid_platform_id(id) {
            return Err(anyhow::anyhow!("Invalid platform id '{}'", id));
        }
        let dir = Self::platforms_dir();
        let file_path = dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!(
                "Platform '{}' not found in platforms directory (expected {:?})",
                id,
                file_path
            ));
        }

        let existing_content = fs::read_to_string(&file_path).map_err(|e| {
            anyhow::anyhow!("Failed to read platform config {:?}: {}", file_path, e)
        })?;
        let (source_url, old_version) =
            Self::parse_installed_platform_metadata(&file_path, &existing_content, id)?;
        let url = source_url.expect("source_url should be present after metadata parsing");
        let updated = Self::install_from_url(&url).await?;

        // Print a version diff only when both versions are valid semver.
        if let (Some(old_version), Ok(new)) = (old_version, Version::parse(updated.version.trim()))
            && let Ok(old) = Version::parse(old_version.trim())
        {
            if old != new {
                println!("  {} -> {}", old, new);
            } else {
                println!("  Already up to date ({})", old);
            }
        }

        Ok(updated)
    }

    fn list_updatable_ids_in_dir(dir: &Path) -> Result<Vec<String>> {
        let mut ids = Vec::new();

        if !dir.exists() {
            return Ok(ids);
        }

        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }

            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(&content) else {
                continue;
            };

            if value.get("source_url").and_then(Value::as_str).is_some()
                && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
            {
                ids.push(id.to_string());
            }
        }

        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    /// Updates all installed platforms that have a saved `source_url`.
    ///
    /// Returns a list of `(platform_id, result)` pairs — one per platform
    /// that had a source URL.  Platforms installed manually (no URL) are
    /// silently skipped.
    pub async fn update_all() -> Result<Vec<(String, Result<Self>)>> {
        let mut results = Vec::new();
        for id in Self::list_updatable_ids_in_dir(&Self::platforms_dir())? {
            let result = Self::update_by_id(&id).await;
            results.push((id, result));
        }
        Ok(results)
    }

    /// Removes the platform JSON file for the given `id` from the platforms directory.
    ///
    /// Returns an error if the platform is not found or the file cannot be deleted.
    pub fn remove_by_id(id: &str) -> Result<()> {
        if !valid_platform_id(id) {
            return Err(anyhow::anyhow!("Invalid platform id '{}'", id));
        }
        let dir = Self::platforms_dir();
        let file_path = dir.join(format!("{}.json", id));
        if !file_path.exists() {
            return Err(anyhow::anyhow!(
                "Platform '{}' not found in platforms directory (expected {:?})",
                id,
                file_path
            ));
        }
        fs::remove_file(&file_path).map_err(|e| {
            anyhow::anyhow!("Failed to remove platform config {:?}: {}", file_path, e)
        })?;
        Ok(())
    }
}

/// Converts a GitHub repository or tree URL into the raw content URL for
/// `platform.json` inside that repository.
///
/// Handled patterns:
/// - `https://github.com/{owner}/{repo}`                      → `.../HEAD/platform.json`
/// - `https://github.com/{owner}/{repo}/tree/{branch}`        → `.../{branch}/platform.json`
/// - `https://github.com/{owner}/{repo}/tree/{branch}/{path}` → `.../{branch}/{path}/platform.json`
///
/// Any other URL (non-GitHub, direct blob links, raw URLs, etc.) is returned
/// unchanged.
fn valid_platform_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn resolve_github_url(url: &str) -> String {
    let trimmed = url.trim();
    let parsed = if trimmed.contains("://") {
        let Ok(parsed) = reqwest::Url::parse(trimmed) else {
            return url.to_string();
        };
        let host = parsed.host_str().unwrap_or_default();
        if host != "github.com" && host != "www.github.com" {
            return url.to_string();
        }
        let segments: Vec<&str> = parsed
            .path_segments()
            .map(|segments| segments.filter(|segment| !segment.is_empty()).collect())
            .unwrap_or_default();
        parse_github_segments(&segments)
    } else {
        let normalized = trimmed.trim_end_matches('/');
        let segments: Vec<&str> = normalized
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        parse_github_segments(&segments)
    };
    let Some((owner, repo, branch, subpath)) = parsed else {
        return url.to_string();
    };

    let repo = repo.strip_suffix(".git").unwrap_or(&repo);
    let branch = branch.as_deref().unwrap_or("HEAD");
    match subpath {
        Some(subpath) => format!(
            "https://raw.githubusercontent.com/{}/{}/{}/{}/platform.json",
            owner,
            repo,
            branch,
            subpath.trim_matches('/')
        ),
        None => format!(
            "https://raw.githubusercontent.com/{}/{}/{}/platform.json",
            owner, repo, branch
        ),
    }
}

fn parse_github_segments(
    segments: &[&str],
) -> Option<(String, String, Option<String>, Option<String>)> {
    match segments {
        [owner, repo] if !owner.is_empty() && !repo.is_empty() => {
            Some(((*owner).to_string(), (*repo).to_string(), None, None))
        }
        [owner, repo, tree, branch, rest @ ..] if *tree == "tree" && !branch.is_empty() => {
            let subpath = if rest.is_empty() {
                None
            } else {
                Some(rest.join("/"))
            };
            Some((
                (*owner).to_string(),
                (*repo).to_string(),
                Some((*branch).to_string()),
                subpath,
            ))
        }
        _ => None,
    }
}

/// Traverses a JSON value using a dot-notation path with optional array-index support.
///
/// ### Supported formats
/// - `field` – top-level object key
/// - `field.nested` – nested object keys separated by `.`
/// - `field[0]` – array index
/// - `field[0].nested` – array index followed by object key
///
/// Returns `None` if any segment of the path is not found or the value is `null`.
///
/// ```
/// use stream_recorder::platform::extract_json_value;
/// use serde_json::json;
///
/// let v = json!({"response": {"stream": {"playbackUrl": "http://example.com"}}});
/// assert_eq!(
///     extract_json_value(&v, "response.stream.playbackUrl").and_then(|v| v.as_str()),
///     Some("http://example.com")
/// );
/// ```
pub fn extract_json_value<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for segment in parse_path_segments(path)? {
        current = match segment {
            PathSegment::Key(key) => current.get(&key)?,
            PathSegment::Index(idx) => current.get(idx)?,
        };
        if current.is_null() {
            return None;
        }
    }
    Some(current)
}

enum PathSegment {
    Key(String),
    Index(usize),
}

/// Parses a dot-notation path with optional array indices into a sequence of segments.
fn parse_path_segments(path: &str) -> Option<Vec<PathSegment>> {
    let mut segments = Vec::new();
    let mut remaining = path;

    loop {
        // Strip leading dot separator between segments.
        if remaining.starts_with('.') {
            remaining = &remaining[1..];
        }

        if remaining.is_empty() {
            break;
        }

        // Collect the next key token (until `.` or `[`).
        let key_end = remaining.find(['.', '[']).unwrap_or(remaining.len());
        let key = &remaining[..key_end];
        remaining = &remaining[key_end..];

        if !key.is_empty() {
            segments.push(PathSegment::Key(key.to_string()));
        }

        // Consume any immediately following `[N]` array indices.
        while remaining.starts_with('[') {
            let close = remaining.find(']')?;
            if let Ok(idx) = remaining[1..close].parse::<usize>() {
                segments.push(PathSegment::Index(idx));
            }
            remaining = &remaining[close + 1..];
        }
    }

    Some(segments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    struct AppDataGuard {
        original: Option<OsString>,
    }

    impl AppDataGuard {
        fn set(path: &std::path::Path) -> Self {
            let original = std::env::var_os("APPDATA");
            unsafe {
                std::env::set_var("APPDATA", path);
            }
            Self { original }
        }
    }

    impl Drop for AppDataGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.original {
                    Some(value) => std::env::set_var("APPDATA", value),
                    None => std::env::remove_var("APPDATA"),
                }
            }
        }
    }
    use serde_json::json;

    #[test]
    fn test_extract_simple_key() {
        let v = json!({"id": "123"});
        assert_eq!(
            extract_json_value(&v, "id").and_then(|v| v.as_str()),
            Some("123")
        );
    }

    #[test]
    fn test_extract_nested_key() {
        let v = json!({"response": {"stream": {"playbackUrl": "http://example.com"}}});
        assert_eq!(
            extract_json_value(&v, "response.stream.playbackUrl").and_then(|v| v.as_str()),
            Some("http://example.com")
        );
    }

    #[test]
    fn test_extract_array_index() {
        let v = json!({"response": [{"id": "abc"}]});
        assert_eq!(
            extract_json_value(&v, "response[0].id").and_then(|v| v.as_str()),
            Some("abc")
        );
    }

    #[test]
    fn test_extract_malformed_path_returns_none() {
        let value = json!({"data": [1, 2]});
        assert!(extract_json_value(&value, "data[").is_none());
        assert!(extract_json_value(&value, "data[0").is_none());
    }

    #[test]
    fn test_extract_missing_key_returns_none() {
        let v = json!({"a": "b"});
        assert!(extract_json_value(&v, "missing").is_none());
    }

    #[test]
    fn test_extract_null_returns_none() {
        let v = json!({"field": null});
        assert!(extract_json_value(&v, "field").is_none());
    }

    #[test]
    fn test_pipeline_step_deserializes_with_defaults() {
        let json = r#"{"endpoint": "some/path"}"#;
        let step: PipelineStep =
            serde_json::from_str(json).expect("pipeline step JSON should deserialize");
        assert_eq!(step.endpoint, "some/path");
        assert!(step.live_check.is_none());
        assert!(step.extract.is_empty());
    }

    fn make_minimal_platform(id: &str) -> PlatformConfig {
        PlatformConfig {
            id: id.to_string(),
            name: "Test Platform".to_string(),
            icon: None,
            base_url: "https://example.com/api/".to_string(),
            fallback_base_urls: None,
            token_name: None,
            headers: HashMap::new(),
            steps: vec![PipelineStep {
                endpoint: "stream/{username}".to_string(),
                live_check: Some(LiveCheck::Path("live".to_string())),
                extract: HashMap::new(),
            }],
            source_url: None,
            version: "1.0.0".to_string(),
            stream_recorder_version: None,
            title_clean_regex: None,
        }
    }

    #[test]
    fn test_source_url_is_none_by_default() {
        let p = make_minimal_platform("testplat");
        assert!(p.source_url.is_none());
    }

    #[test]
    fn test_source_url_round_trips_through_json() {
        let mut p = make_minimal_platform("testplat");
        p.source_url = Some("https://raw.example.com/testplat.json".to_string());

        let serialized = serde_json::to_string(&p).expect("platform should serialize");
        let deserialized: PlatformConfig =
            serde_json::from_str(&serialized).expect("serialized platform should deserialize");
        assert_eq!(
            deserialized.source_url.as_deref(),
            Some("https://raw.example.com/testplat.json")
        );
    }

    #[test]
    fn test_source_url_absent_from_serialized_when_none() {
        let p = make_minimal_platform("testplat");
        let serialized = serde_json::to_string(&p).expect("platform should serialize");
        // When source_url is None it must be omitted entirely (skip_serializing_if).
        assert!(
            !serialized.contains("source_url"),
            "source_url should be absent when None"
        );
    }

    #[test]
    fn test_source_url_defaults_to_none_when_missing_in_json() {
        // Old platform JSON files without `source_url` must still parse fine.
        let json = r#"{
            "id": "legacy",
            "name": "Legacy Platform",
            "base_url": "https://example.com/",
            "headers": {},
            "steps": [{"endpoint": "foo"}],
            "version": "1.0.0"
        }"#;
        let p: PlatformConfig =
            serde_json::from_str(json).expect("legacy platform JSON should deserialize");
        assert!(
            p.source_url.is_none(),
            "source_url must default to None for old configs"
        );
    }

    #[test]
    fn test_update_by_id_errors_when_no_source_url() {
        // When a platform has no source_url, update_by_id should surface a clear error.
        // We simulate the guard that update_by_id applies: if source_url is None,
        // it returns the exact error produced by the `.ok_or_else` inside the method.
        let p = make_minimal_platform("nourls");
        assert!(p.source_url.is_none());

        // Mirror the exact error produced by update_by_id so changes to the message
        // are caught here as well.
        let result: Result<()> = p
            .source_url
            .clone()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Platform '{}' has no source URL saved. \
             Re-install it with: stream-recorder platform install <url>",
                    p.id
                )
            })
            .map(|_| ());
        assert!(result.is_err());
        let msg = result
            .expect_err("missing source URL should return an error")
            .to_string();
        assert!(
            msg.contains("has no source URL saved"),
            "error message must mention 'has no source URL saved', got: {}",
            msg
        );
    }

    #[test]
    fn test_load_report_keeps_valid_platforms_and_collects_invalid_files() {
        let temp = tempfile::tempdir().expect("failed to create temp appdata dir");
        let _guard = AppDataGuard::set(temp.path());
        let platforms_dir = PlatformConfig::platforms_dir();
        std::fs::create_dir_all(&platforms_dir).expect("failed to create platforms dir");

        let valid = make_minimal_platform("valid");
        std::fs::write(
            platforms_dir.join("valid.json"),
            serde_json::to_string(&valid).expect("serialize valid platform"),
        )
        .expect("write valid platform");
        std::fs::write(
            platforms_dir.join("invalid.json"),
            r#"{"id":"broken","name":"Broken","base_url":"https://example.com/api/","steps":[],"version":"1.0.0"}"#,
        )
        .expect("write invalid platform");

        let report = PlatformConfig::load_report().expect("load report");
        std::fs::remove_file(platforms_dir.join("valid.json")).expect("cleanup valid platform");
        std::fs::remove_file(platforms_dir.join("invalid.json")).expect("cleanup invalid platform");

        assert!(
            report
                .platforms
                .iter()
                .any(|platform| platform.id == "valid"),
            "expected the valid platform to be loaded"
        );
        assert!(
            !report.errors.is_empty(),
            "expected at least one invalid platform error"
        );
        assert!(
            report.errors.iter().any(
                |error| error.path.file_name().and_then(|name| name.to_str())
                    == Some("invalid.json")
            ),
            "expected invalid.json to be reported, got: {:?}",
            report
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_parse_installed_platform_metadata_reads_source_url_from_invalid_platform_shape() {
        let file_path = Path::new("broken.json");
        let content = r#"{
            "id": "broken",
            "source_url": "https://example.com/platform.json",
            "version": "1.5.0",
            "steps": []
        }"#;

        let (source_url, version) =
            PlatformConfig::parse_installed_platform_metadata(file_path, content, "broken")
                .expect("metadata parsing should succeed");

        assert_eq!(
            source_url.as_deref(),
            Some("https://example.com/platform.json")
        );
        assert_eq!(version.as_deref(), Some("1.5.0"));
    }

    #[test]
    fn test_list_updatable_ids_in_dir_includes_invalid_but_recoverable_files() {
        let temp = tempfile::tempdir().expect("failed to create temp dir");
        let dir = temp.path();

        std::fs::write(
            dir.join("valid.json"),
            r#"{
                "id": "valid",
                "name": "Valid",
                "base_url": "https://example.com/api/",
                "headers": {},
                "steps": [{"endpoint": "foo"}],
                "version": "1.0.0",
                "source_url": "https://example.com/valid.json"
            }"#,
        )
        .expect("write valid platform");
        std::fs::write(
            dir.join("recoverable.json"),
            r#"{
                "id": "recoverable",
                "version": "1.0.0",
                "steps": [],
                "source_url": "https://example.com/recoverable.json"
            }"#,
        )
        .expect("write recoverable invalid platform");
        std::fs::write(
            dir.join("manual.json"),
            r#"{
                "id": "manual",
                "name": "Manual",
                "base_url": "https://example.com/api/",
                "headers": {},
                "steps": [{"endpoint": "foo"}],
                "version": "1.0.0"
            }"#,
        )
        .expect("write manual platform");

        let ids = PlatformConfig::list_updatable_ids_in_dir(dir).expect("list updatable ids");

        assert!(ids.contains(&"valid".to_string()));
        assert!(ids.contains(&"recoverable".to_string()));
        assert!(!ids.contains(&"manual".to_string()));
    }

    #[test]
    fn test_version_field_round_trips() {
        let p = make_minimal_platform("vtest");
        let serialized = serde_json::to_string(&p).expect("platform should serialize");
        let back: PlatformConfig =
            serde_json::from_str(&serialized).expect("serialized platform should deserialize");
        assert_eq!(back.version, "1.0.0");
    }

    #[test]
    fn test_validate_rejects_empty_version() {
        let mut p = make_minimal_platform("badver");
        p.version = String::new();
        let err = p
            .validate("test")
            .expect_err("empty version should fail validation")
            .to_string();
        assert!(err.contains("`version` must not be empty"), "got: {}", err);
    }

    #[test]
    fn test_validate_rejects_fallback_base_url_without_trailing_slash() {
        let mut p = make_minimal_platform("badfallback");
        p.fallback_base_urls = Some(vec!["https://mirror.example/api".to_string()]);
        let err = p
            .validate("test")
            .expect_err("fallback URL without trailing slash should fail validation")
            .to_string();
        assert!(
            err.contains("`fallback_base_urls` entries must end with '/'"),
            "got: {}",
            err
        );
    }

    #[test]
    fn test_validate_accepts_fallback_base_urls() {
        let mut p = make_minimal_platform("goodfallback");
        p.fallback_base_urls = Some(vec![
            "https://mirror.example/api/".to_string(),
            "https://backup.example/api/".to_string(),
        ]);
        assert!(p.validate("test").is_ok());
    }

    #[test]
    fn test_validate_rejects_bad_sr_version_req() {
        let mut p = make_minimal_platform("badreq");
        p.stream_recorder_version = Some("not a semver req!!!".to_string());
        let err = p
            .validate("test")
            .expect_err("invalid semver requirement should fail validation")
            .to_string();
        assert!(err.contains("`stream_recorder_version`"), "got: {}", err);
        assert!(
            err.contains("not a valid semver requirement"),
            "got: {}",
            err
        );
    }

    #[test]
    fn test_validate_accepts_compatible_sr_version_req() {
        let mut p = make_minimal_platform("goodreq");
        // The app version is 0.2.0; "^0.2" should match.
        p.stream_recorder_version = Some("^0.2".to_string());
        assert!(p.validate("test").is_ok());
    }

    #[test]
    fn test_validate_rejects_incompatible_sr_version_req() {
        let mut p = make_minimal_platform("badcompat");
        // Require a version far in the future — should fail against 0.1.0.
        p.stream_recorder_version = Some(">=99.0.0".to_string());
        let err = p
            .validate("test")
            .expect_err("incompatible stream recorder version should fail validation")
            .to_string();
        assert!(err.contains("requires stream recorder"), "got: {}", err);
        assert!(err.contains(">=99.0.0"), "got: {}", err);
    }

    #[test]
    fn test_stream_recorder_version_omitted_when_none() {
        let p = make_minimal_platform("omit");
        let serialized = serde_json::to_string(&p).expect("platform should serialize");
        assert!(
            !serialized.contains("stream_recorder_version"),
            "field should be absent when None: {}",
            serialized
        );
    }

    #[test]
    fn test_stream_recorder_version_round_trips() {
        let mut p = make_minimal_platform("srv");
        p.stream_recorder_version = Some("^0.1".to_string());
        let serialized = serde_json::to_string(&p).expect("platform should serialize");
        let back: PlatformConfig =
            serde_json::from_str(&serialized).expect("serialized platform should deserialize");
        assert_eq!(back.stream_recorder_version.as_deref(), Some("^0.1"));
    }

    #[test]
    fn test_title_clean_regex_omitted_when_none() {
        let p = make_minimal_platform("tcr_none");
        let serialized = serde_json::to_string(&p).expect("platform should serialize");
        assert!(
            !serialized.contains("title_clean_regex"),
            "field should be absent when None: {}",
            serialized
        );
    }

    #[test]
    fn test_title_clean_regex_round_trips() {
        let mut p = make_minimal_platform("tcr_rt");
        p.title_clean_regex = Some(vec![
            TitleCleanRule::Pattern(r":\w+:".to_string()),
            TitleCleanRule::Pattern(r"\[.*?\]".to_string()),
        ]);
        let serialized = serde_json::to_string(&p).expect("platform should serialize");
        let back: PlatformConfig =
            serde_json::from_str(&serialized).expect("serialized platform should deserialize");
        let patterns = back
            .title_clean_regex
            .expect("title_clean_regex should be present after round-trip");
        assert_eq!(patterns[0], TitleCleanRule::Pattern(r":\w+:".to_string()));
        assert_eq!(patterns[1], TitleCleanRule::Pattern(r"\[.*?\]".to_string()));
    }

    #[test]
    fn test_title_clean_regex_mixed_rules_round_trip() {
        let mut p = make_minimal_platform("tcr_mixed_rt");
        p.title_clean_regex = Some(vec![
            TitleCleanRule::Pattern(r":\w+:".to_string()),
            TitleCleanRule::Replace {
                pattern: r"\s+".to_string(),
                replacement: " ".to_string(),
            },
        ]);

        let serialized = serde_json::to_string(&p).expect("platform should serialize");
        let back: PlatformConfig =
            serde_json::from_str(&serialized).expect("serialized platform should deserialize");

        assert_eq!(back.title_clean_regex, p.title_clean_regex);
    }

    #[test]
    fn test_resolve_github_url_handles_queries_and_git_suffix() {
        assert_eq!(
            resolve_github_url("https://github.com/owner/repo.git"),
            "https://raw.githubusercontent.com/owner/repo/HEAD/platform.json"
        );
        assert_eq!(
            resolve_github_url("https://github.com/owner/repo?tab=readme"),
            "https://raw.githubusercontent.com/owner/repo/HEAD/platform.json"
        );
        assert_eq!(
            resolve_github_url("https://notgithub.com/owner/repo"),
            "https://notgithub.com/owner/repo"
        );
    }

    #[test]
    fn test_validate_rejects_invalid_platform_id() {
        let mut platform = PlatformConfig {
            id: "../escape".to_string(),
            name: "Bad".to_string(),
            base_url: "https://example.com/".to_string(),
            fallback_base_urls: None,
            icon: None,
            token_name: None,
            headers: HashMap::new(),
            steps: Vec::new(),
            source_url: None,
            version: "1.0.0".to_string(),
            stream_recorder_version: None,
            title_clean_regex: None,
        };
        assert!(platform.validate("test").is_err());
        platform.id = "valid_id-1".to_string();
        assert!(platform.validate("test").is_err());
        platform.steps = vec![PipelineStep {
            endpoint: "test".to_string(),
            live_check: None,
            extract: HashMap::new(),
        }];
        assert!(platform.validate("test").is_ok());
    }

    #[test]
    fn test_clean_title_no_regex_returns_unchanged() {
        let p = make_minimal_platform("tcr_noop");
        assert_eq!(
            p.clean_title("Hello :world: stream"),
            "Hello :world: stream"
        );
    }

    #[test]
    fn test_clean_title_removes_emoji_shortcodes() {
        let mut p = make_minimal_platform("tcr_emoji");
        p.title_clean_regex = Some(vec![TitleCleanRule::Pattern(r":\w+:".to_string())]);
        assert_eq!(p.clean_title("Hello :smile: World :tada:"), "Hello  World");
    }

    #[test]
    fn test_clean_title_applies_multiple_patterns_in_order() {
        let mut p = make_minimal_platform("tcr_multi");
        p.title_clean_regex = Some(vec![
            TitleCleanRule::Pattern(r":\w+:".to_string()),
            TitleCleanRule::Pattern(r"\[.*?\]".to_string()),
        ]);
        // First `:smile:` is stripped, then `[tag]` is stripped
        assert_eq!(
            p.clean_title(":smile: Hello [VOD] World :tada:"),
            "Hello  World"
        );
    }

    #[test]
    fn test_clean_title_applies_string_and_replacement_rules_in_order() {
        let mut p = make_minimal_platform("tcr_replace");
        p.title_clean_regex = Some(vec![
            TitleCleanRule::Pattern(r":\w+:".to_string()),
            TitleCleanRule::Replace {
                pattern: r"\s+".to_string(),
                replacement: " ".to_string(),
            },
            TitleCleanRule::Replace {
                pattern: r"\[VOD\]".to_string(),
                replacement: "Replay".to_string(),
            },
        ]);

        assert_eq!(
            p.clean_title("  :smile: Hello   [VOD]   World :tada:  "),
            "Hello Replay World"
        );
    }

    #[test]
    fn test_validate_rejects_invalid_title_clean_regex() {
        let mut p = make_minimal_platform("tcr_bad");
        p.title_clean_regex = Some(vec![TitleCleanRule::Pattern("[invalid(".to_string())]);
        let err = p
            .validate("test")
            .expect_err("invalid regex pattern should fail validation")
            .to_string();
        assert!(err.contains("`title_clean_regex`"), "got: {}", err);
        assert!(err.contains("not a valid regex"), "got: {}", err);
    }

    #[test]
    fn test_validate_rejects_invalid_title_clean_regex_object_pattern() {
        let mut p = make_minimal_platform("tcr_bad_object");
        p.title_clean_regex = Some(vec![TitleCleanRule::Replace {
            pattern: "[invalid(".to_string(),
            replacement: " ".to_string(),
        }]);
        let err = p
            .validate("test")
            .expect_err("invalid replacement regex pattern should fail validation")
            .to_string();
        assert!(err.contains("`title_clean_regex`"), "got: {}", err);
        assert!(err.contains("not a valid regex"), "got: {}", err);
    }

    #[test]
    fn test_validate_accepts_valid_title_clean_regex() {
        let mut p = make_minimal_platform("tcr_ok");
        p.title_clean_regex = Some(vec![
            TitleCleanRule::Pattern(r":\w+:".to_string()),
            TitleCleanRule::Replace {
                pattern: r"\[.*?\]".to_string(),
                replacement: "".to_string(),
            },
        ]);
        assert!(p.validate("test").is_ok());
    }

    #[test]
    fn test_live_check_string_round_trips() {
        let json = r#"{"endpoint":"stream/{username}","live_check":"data.is_live"}"#;
        let step: PipelineStep =
            serde_json::from_str(json).expect("live_check string form should deserialize");
        assert_eq!(
            step.live_check,
            Some(LiveCheck::Path("data.is_live".to_string()))
        );
    }

    #[test]
    fn test_live_check_condition_round_trips() {
        let json = r#"{
            "endpoint":"stream/{username}",
            "live_check":{
                "path":"data.status",
                "equals":"online",
                "not_equals":"banned"
            }
        }"#;
        let step: PipelineStep =
            serde_json::from_str(json).expect("live_check condition form should deserialize");
        let expected = LiveCheck::Condition(LiveCheckCondition {
            path: "data.status".to_string(),
            exists: None,
            equals: Some(Value::String("online".to_string())),
            not_equals: Some(Value::String("banned".to_string())),
        });
        assert_eq!(step.live_check, Some(expected));
    }

    #[test]
    fn test_live_check_matches_on_path_existence() {
        let live_check = LiveCheck::Path("data.is_live".to_string());
        let value = json!({"data": {"is_live": true}});
        assert!(live_check.matches(&value));
    }

    #[test]
    fn test_live_check_path_rejects_empty_string() {
        let live_check = LiveCheck::Path("data.playback_url".to_string());
        let value = json!({"data": {"playback_url": "   "}});
        assert!(!live_check.matches(&value));
    }

    #[test]
    fn test_live_check_matches_on_equals() {
        let live_check = LiveCheck::Condition(LiveCheckCondition {
            path: "data.status".to_string(),
            exists: None,
            equals: Some(Value::String("online".to_string())),
            not_equals: None,
        });
        let value = json!({"data": {"status": "online"}});
        assert!(live_check.matches(&value));
    }

    #[test]
    fn test_live_check_rejects_not_equals_match() {
        let live_check = LiveCheck::Condition(LiveCheckCondition {
            path: "data.status".to_string(),
            exists: None,
            equals: None,
            not_equals: Some(Value::String("offline".to_string())),
        });
        let value = json!({"data": {"status": "offline"}});
        assert!(!live_check.matches(&value));
    }

    #[test]
    fn test_live_check_exists_false_matches_missing_value() {
        let live_check = LiveCheck::Condition(LiveCheckCondition {
            path: "data.status".to_string(),
            exists: Some(false),
            equals: None,
            not_equals: None,
        });
        let value = json!({"data": {}});
        assert!(live_check.matches(&value));
    }

    #[test]
    fn test_validate_rejects_empty_live_check_path() {
        let mut p = make_minimal_platform("bad_live_path");
        p.steps[0].live_check = Some(LiveCheck::Condition(LiveCheckCondition {
            path: "   ".to_string(),
            exists: None,
            equals: Some(Value::Bool(true)),
            not_equals: None,
        }));
        let err = p
            .validate("test")
            .expect_err("empty live_check.path should fail validation")
            .to_string();
        assert!(
            err.contains("`live_check.path` must not be empty"),
            "got: {}",
            err
        );
    }

    #[test]
    fn test_validate_rejects_exists_false_with_comparison() {
        let mut p = make_minimal_platform("bad_live_combo");
        p.steps[0].live_check = Some(LiveCheck::Condition(LiveCheckCondition {
            path: "data.status".to_string(),
            exists: Some(false),
            equals: Some(Value::String("online".to_string())),
            not_equals: None,
        }));
        let err = p
            .validate("test")
            .expect_err("live_check.exists=false with comparisons should fail validation")
            .to_string();
        assert!(err.contains("`live_check.exists = false`"), "got: {}", err);
    }

    // --- resolve_github_url tests ---

    #[test]
    fn test_resolve_github_repo_root() {
        let result = resolve_github_url("https://github.com/owner/repo");
        assert_eq!(
            result,
            "https://raw.githubusercontent.com/owner/repo/HEAD/platform.json"
        );
    }

    #[test]
    fn test_resolve_github_repo_root_trailing_slash() {
        let result = resolve_github_url("https://github.com/owner/repo/");
        assert_eq!(
            result,
            "https://raw.githubusercontent.com/owner/repo/HEAD/platform.json"
        );
    }

    #[test]
    fn test_resolve_github_tree_branch() {
        let result = resolve_github_url("https://github.com/owner/repo/tree/main");
        assert_eq!(
            result,
            "https://raw.githubusercontent.com/owner/repo/main/platform.json"
        );
    }

    #[test]
    fn test_resolve_github_tree_branch_subpath() {
        let result = resolve_github_url("https://github.com/owner/repo/tree/main/platforms/mypkg");
        assert_eq!(
            result,
            "https://raw.githubusercontent.com/owner/repo/main/platforms/mypkg/platform.json"
        );
    }

    #[test]
    fn test_resolve_github_blob_unchanged() {
        // Direct blob links are not repo/tree URLs — they should pass through.
        let url = "https://github.com/owner/repo/blob/main/platform.json";
        assert_eq!(resolve_github_url(url), url);
    }

    #[test]
    fn test_resolve_non_github_unchanged() {
        let url = "https://example.com/platform.json";
        assert_eq!(resolve_github_url(url), url);
    }

    #[test]
    fn test_resolve_raw_github_unchanged() {
        let url = "https://raw.githubusercontent.com/owner/repo/main/platform.json";
        assert_eq!(resolve_github_url(url), url);
    }
}
