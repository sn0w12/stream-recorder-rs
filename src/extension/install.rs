use crate::extension::manifest::{
    ExtensionManifest, MAX_SCRIPT_BYTES, Permission, validate_relative,
};
use anyhow::Result;
use reqwest::Client;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 25 * 1024 * 1024;

pub fn resolve_manifest_url(url: &str) -> Result<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(anyhow::anyhow!("Extension URL must not be empty"));
    }

    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return Err(anyhow::anyhow!(
            "Extension URL must be a JSON URL or a GitHub repository/tree URL, got '{}'",
            url
        ));
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(anyhow::anyhow!(
            "Extension URL must be a JSON URL or a GitHub repository/tree URL, got '{}'",
            url
        ));
    }

    let host = parsed.host_str().unwrap_or_default();
    if host == "github.com" || host == "www.github.com" {
        let segments: Vec<&str> = parsed
            .path_segments()
            .map(|segments| segments.filter(|segment| !segment.is_empty()).collect())
            .unwrap_or_default();
        if let Some(resolved) = github_manifest_url(&segments) {
            return Ok(resolved);
        }
    }

    let path = parsed.path().trim_end_matches('/');
    if path.ends_with(".json") {
        return Ok(trimmed.to_string());
    }

    let mut resolved = parsed;
    let directory = resolved.path().trim_end_matches('/').to_string();
    resolved.set_path(&format!("{}/extension.json", directory));
    Ok(resolved.to_string())
}

fn github_manifest_url(segments: &[&str]) -> Option<String> {
    let [owner, repo, rest @ ..] = segments else {
        return None;
    };
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    match rest {
        [] => Some(format!(
            "https://raw.githubusercontent.com/{}/{}/HEAD/extension.json",
            owner, repo
        )),
        [kind, branch, path @ ..] if *kind == "tree" && !branch.is_empty() => {
            let base = if path.is_empty() {
                format!(
                    "https://raw.githubusercontent.com/{}/{}/{}",
                    owner, repo, branch
                )
            } else {
                format!(
                    "https://raw.githubusercontent.com/{}/{}/{}/{}",
                    owner,
                    repo,
                    branch,
                    path.join("/")
                )
            };
            Some(format!("{}/extension.json", base.trim_end_matches('/')))
        }
        [kind, branch, file @ ..] if *kind == "blob" && !branch.is_empty() && !file.is_empty() => {
            Some(format!(
                "https://raw.githubusercontent.com/{}/{}/{}/{}",
                owner,
                repo,
                branch,
                file.join("/")
            ))
        }
        _ => None,
    }
}

fn base_url(manifest_url: &str) -> Result<String> {
    manifest_url
        .rsplit_once('/')
        .map(|(base, _)| format!("{}/", base))
        .ok_or_else(|| anyhow::anyhow!("Invalid manifest URL '{}'", manifest_url))
}

fn encode_path(path: &str) -> String {
    let mut encoded = String::new();
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{:02X}", byte)),
        }
    }
    encoded
}

fn join_url(base: &str, path: &str) -> String {
    format!("{}{}", base, encode_path(path))
}

fn client() -> Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| anyhow::anyhow!("Failed to build HTTP client: {}", e))
}

async fn fetch_bytes(client: &Client, url: &str, max: usize) -> Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to download '{}': {}", url, e))?;

    if !response.status().is_success() {
        return Err(anyhow::anyhow!(
            "Failed to download '{}': HTTP {}",
            url,
            response.status()
        ));
    }

    if let Some(length) = response.content_length()
        && length > max as u64
    {
        return Err(anyhow::anyhow!(
            "Download from '{}' is {} bytes, maximum is {}",
            url,
            length,
            max
        ));
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to read '{}': {}", url, e))?
    {
        if bytes.len().saturating_add(chunk.len()) > max {
            return Err(anyhow::anyhow!(
                "Download from '{}' exceeds the {} byte limit",
                url,
                max
            ));
        }
        bytes.extend_from_slice(&chunk);
    }

    Ok(bytes)
}

fn write_relative(root: &Path, relative: &str, bytes: &[u8]) -> Result<()> {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, bytes).map_err(|e| anyhow::anyhow!("Failed to write {:?}: {}", path, e))
}

fn copy_dir(source: &Path, destination: &Path) -> Result<()> {
    if !source.exists() {
        return Ok(());
    }
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let target = destination.join(&name);
        if file_type.is_dir() {
            copy_dir(&path, &target)?;
        } else if file_type.is_file() {
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn permission_lines(manifest: &ExtensionManifest) -> Vec<String> {
    manifest
        .permissions
        .iter()
        .map(|permission| format!("  {:<14} {}", permission.as_str(), permission.description()))
        .collect()
}

fn print_summary(manifest: &ExtensionManifest, old: Option<&ExtensionManifest>) {
    println!(
        "Extension '{}' ({}) v{}",
        manifest.id, manifest.name, manifest.version
    );
    if let Some(description) = &manifest.description {
        println!("{}", description);
    }
    println!(
        "Hooks: {}",
        manifest
            .hooks
            .iter()
            .map(|hook| hook.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    if manifest.permissions.is_empty() {
        println!("Permissions: none");
    } else {
        println!("Permissions:");
        for line in permission_lines(manifest) {
            println!("{}", line);
        }
    }

    if let Some(old) = old {
        let added: Vec<&Permission> = manifest
            .permissions
            .iter()
            .filter(|permission| !old.permissions.contains(permission))
            .collect();
        if !added.is_empty() {
            println!(
                "This update adds permissions: {}",
                added
                    .iter()
                    .map(|permission| permission.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }

    if manifest.permissions.contains(&Permission::Process) {
        println!();
        println!("WARNING: process extensions run programs as your user.");
        println!("They can read files your user can read, including .env and the system keyring.");
        println!("Only install extensions you trust.");
    }
}

fn confirm() -> Result<()> {
    print!("Continue? [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let answer = answer.trim().to_lowercase();
    if answer == "y" || answer == "yes" {
        Ok(())
    } else {
        Err(anyhow::anyhow!("Installation cancelled"))
    }
}

pub async fn install_from_url(url: &str, yes: bool) -> Result<ExtensionManifest> {
    install_from_url_inner(url, yes, None).await
}

async fn install_from_url_inner(
    url: &str,
    yes: bool,
    expected_id: Option<&str>,
) -> Result<ExtensionManifest> {
    let manifest_url = resolve_manifest_url(url)?;
    let client = client()?;
    let bytes = fetch_bytes(&client, &manifest_url, MAX_MANIFEST_BYTES).await?;
    let content = String::from_utf8(bytes)
        .map_err(|e| anyhow::anyhow!("Manifest is not valid UTF-8: {}", e))?;

    let mut manifest: ExtensionManifest = serde_json::from_str(&content)
        .map_err(|e| anyhow::anyhow!("Downloaded file is not a valid extension manifest: {}", e))?;
    manifest.validate(&manifest_url)?;
    if let Some(expected_id) = expected_id
        && manifest.id != expected_id
    {
        return Err(anyhow::anyhow!(
            "Updated manifest declares id '{}' but expected '{}'",
            manifest.id,
            expected_id
        ));
    }
    manifest.source_url = Some(url.to_string());

    let target = crate::extension::extension_dir(&manifest.id);
    let previous = ExtensionManifest::load_from_dir(&target).ok();
    print_summary(&manifest, previous.as_ref());
    if !yes {
        confirm()?;
    }

    let base = base_url(&manifest_url)?;
    let parent = crate::extension::extensions_dir();
    fs::create_dir_all(&parent)?;
    let temp = parent.join(format!(".tmp-{}-{}", manifest.id, uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp)?;

    let result = async {
        let mut total = 0_usize;
        for file in manifest.files_to_install() {
            validate_relative(&file, &manifest_url, "`files`")?;
            let url = join_url(&base, &file);
            let bytes = fetch_bytes(&client, &url, MAX_FILE_BYTES).await?;
            if file == manifest.main && bytes.len() as u64 > MAX_SCRIPT_BYTES {
                return Err(anyhow::anyhow!(
                    "Main script '{}' is {} bytes, maximum is {}",
                    file,
                    bytes.len(),
                    MAX_SCRIPT_BYTES
                ));
            }
            total = total.saturating_add(bytes.len());
            if total > MAX_TOTAL_BYTES {
                return Err(anyhow::anyhow!(
                    "Extension download exceeds the {} byte limit",
                    MAX_TOTAL_BYTES
                ));
            }
            write_relative(&temp, &file, &bytes)?;
        }

        let serialized = serde_json::to_string_pretty(&manifest)?;
        fs::write(temp.join("extension.json"), serialized)?;

        if target.exists() {
            let config = target.join("config.toml");
            if config.exists() {
                fs::copy(&config, temp.join("config.toml"))?;
            }
            let workspace = target.join(".workspace");
            if workspace.exists() {
                copy_dir(&workspace, &temp.join(".workspace"))?;
            }
        }

        let backup = parent.join(format!(".old-{}-{}", manifest.id, uuid::Uuid::new_v4()));
        let had_previous = target.exists();
        if had_previous {
            fs::rename(&target, &backup)?;
        }

        if let Err(error) = fs::rename(&temp, &target) {
            if had_previous {
                let _ = fs::rename(&backup, &target);
            }
            return Err(anyhow::anyhow!(
                "Failed to install extension into {:?}: {}",
                target,
                error
            ));
        }

        if had_previous {
            let _ = fs::remove_dir_all(&backup);
        }

        Ok(())
    }
    .await;

    if let Err(error) = result {
        let _ = fs::remove_dir_all(&temp);
        return Err(error);
    }

    Ok(manifest)
}

pub async fn update_by_id(id: &str, yes: bool) -> Result<ExtensionManifest> {
    if !crate::extension::manifest::valid_id(id) {
        return Err(anyhow::anyhow!("Invalid extension id '{}'", id));
    }
    let dir = crate::extension::extension_dir(id);
    if !dir.is_dir() {
        return Err(anyhow::anyhow!(
            "Extension '{}' is not installed (expected {:?})",
            id,
            dir
        ));
    }
    let manifest =
        ExtensionManifest::load_from_dir(&dir).map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let source_url = manifest.source_url.clone().ok_or_else(|| {
        anyhow::anyhow!(
            "Extension '{}' has no source URL saved. Re-install it with: extension install <url>",
            id
        )
    })?;
    install_from_url_inner(&source_url, yes, Some(id)).await
}

fn installed_ids() -> Result<Vec<String>> {
    let dir = crate::extension::extensions_dir();
    let mut ids = Vec::new();
    if !dir.exists() {
        return Ok(ids);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !path.is_dir() {
            continue;
        }
        if path.join("extension.json").is_file() {
            ids.push(name.to_string());
        }
    }
    ids.sort();
    Ok(ids)
}

pub async fn update_all(yes: bool) -> Result<Vec<(String, Result<ExtensionManifest>)>> {
    let mut results = Vec::new();
    for id in installed_ids()? {
        let result = update_by_id(&id, yes).await;
        results.push((id, result));
    }
    Ok(results)
}

pub fn remove_by_id(id: &str) -> Result<()> {
    if !crate::extension::manifest::valid_id(id) {
        return Err(anyhow::anyhow!("Invalid extension id '{}'", id));
    }
    let dir = crate::extension::extension_dir(id);
    if !dir.exists() {
        return Err(anyhow::anyhow!(
            "Extension '{}' is not installed (expected {:?})",
            id,
            dir
        ));
    }
    fs::remove_dir_all(&dir)
        .map_err(|e| anyhow::anyhow!("Failed to remove extension {:?}: {}", dir, e))?;
    Ok(())
}

pub fn config_file(id: &str) -> PathBuf {
    crate::extension::config_path(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_github_repo_urls() {
        assert_eq!(
            resolve_manifest_url("https://github.com/owner/repo").unwrap(),
            "https://raw.githubusercontent.com/owner/repo/HEAD/extension.json"
        );
        assert_eq!(
            resolve_manifest_url("https://github.com/owner/repo/tree/main/ext").unwrap(),
            "https://raw.githubusercontent.com/owner/repo/main/ext/extension.json"
        );
    }

    #[test]
    fn resolves_signed_json_and_rejects_lookalike_hosts() {
        assert_eq!(
            resolve_manifest_url("https://example.com/ext.json?token=abc").unwrap(),
            "https://example.com/ext.json?token=abc"
        );
        assert_eq!(
            resolve_manifest_url("https://notgithub.com/owner/repo").unwrap(),
            "https://notgithub.com/owner/repo/extension.json"
        );
        assert_eq!(
            resolve_manifest_url("https://github.com/owner/repo.git").unwrap(),
            "https://raw.githubusercontent.com/owner/repo/HEAD/extension.json"
        );
    }

    #[test]
    fn resolves_direct_json_urls() {
        assert_eq!(
            resolve_manifest_url("https://example.com/ext/extension.json").unwrap(),
            "https://example.com/ext/extension.json"
        );
        assert_eq!(
            resolve_manifest_url("https://example.com/ext").unwrap(),
            "https://example.com/ext/extension.json"
        );
    }

    #[test]
    fn rejects_unknown_urls() {
        assert!(resolve_manifest_url("not-a-url").is_err());
    }

    #[test]
    fn encodes_paths_for_urls() {
        assert_eq!(encode_path("assets/my file.png"), "assets/my%20file.png");
    }
}
