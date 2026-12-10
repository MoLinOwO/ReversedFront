use crate::host::DesktopHost;
use anyhow::{bail, Context, Result};
use fs2::FileExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::fs::OpenOptions;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use zip::ZipArchive;

const REPOSITORY: &str = "MoLinOwO/ReversedFront";
const API_BASE: &str = "https://api.github.com/repos/MoLinOwO/ReversedFront";
const RAW_BASE: &str = "https://raw.githubusercontent.com/MoLinOwO/ReversedFront";
const STATIC_UPDATE_MANIFEST_URL: &str =
    "https://github.com/MoLinOwO/ReversedFront/releases/latest/download/update.json";
const GITHUB_RELEASE_DOWNLOAD_PREFIX: &str =
    "https://github.com/MoLinOwO/ReversedFront/releases/download/";

// 目前隨桌面版內附的公開倉庫版本。沒有本機 update.json 時，
// 以這個版本作為基準，避免第一次啟動就把目前的 Mod 覆蓋掉。
const BUNDLED_REF: &str = env!("RF_BUNDLED_REF");
const MAX_FILE_SIZE: u64 = 16 * 1024 * 1024;
const MAX_ARCHIVE_SIZE: u64 = 64 * 1024 * 1024;
static UPDATE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Deserialize)]
struct CommitResponse {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct StaticUpdateManifest {
    #[serde(rename = "mod")]
    mod_update: Option<StaticModUpdate>,
}

#[derive(Debug, Deserialize)]
struct StaticModUpdate {
    #[serde(rename = "remoteRef")]
    remote_ref: String,
    #[serde(rename = "downloadUrl")]
    download_url: String,
    filename: String,
}

#[derive(Debug, Deserialize)]
struct TreeResponse {
    tree: Vec<TreeEntry>,
    truncated: bool,
}

#[derive(Debug, Deserialize)]
struct TreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
    size: Option<u64>,
    sha: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ModTreeShas {
    js: String,
    data: String,
}

impl ModTreeShas {
    fn is_valid(&self) -> bool {
        is_sha(&self.js) && is_sha(&self.data)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct UpdateState {
    ref_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tree_shas: Option<ModTreeShas>,
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("RF-Desktop-Mod-Updater")
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(30))
        .build()?)
}

fn download_client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("RF-Desktop-Mod-Updater")
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(10 * 60))
        .build()?)
}

fn download_dir() -> Result<PathBuf> {
    let directory = directories::UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(Path::to_path_buf))
        .context("無法取得系統下載目錄")?;
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

fn save_download_file(filename: &str, content: &[u8]) -> Result<PathBuf> {
    let directory = download_dir()?;
    let destination = directory.join(filename);
    let partial = directory.join(format!(".{filename}.part-{}", std::process::id()));

    fs::write(&partial, content)?;
    if destination.exists() {
        fs::remove_file(&destination)?;
    }
    if let Err(error) = fs::rename(&partial, &destination) {
        let _ = fs::remove_file(&partial);
        return Err(error.into());
    }
    Ok(destination)
}

fn staging_dir(remote_ref: &str) -> Result<PathBuf> {
    let sequence = UPDATE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    Ok(download_dir()?.join(format!(
        ".reversedfront-mod-staging-{remote_ref}-{}-{sequence}",
        std::process::id()
    )))
}

pub(crate) fn update_root(host: &DesktopHost) -> Result<PathBuf> {
    // Mod 是隨應用程式散佈的前端資源，版本標記與更新後的 bundle
    // 必須和安裝包內的 mod 放在一起，避免 AppData 與安裝目錄各自有一份。
    Ok(host.resource_root.join("mod"))
}

/// 將舊版放在 AppData 的 Mod 搬到安裝資源目錄。
///
/// 只在新的安裝目錄還沒有 update.json 時執行，避免覆蓋已經存在的版本。
/// 舊目錄會保留作為備份，但之後不再被讀取或寫入。
pub(crate) fn migrate_legacy_update_root(host: &DesktopHost) -> Result<()> {
    let target_root = update_root(host)?;
    let target_state = target_root.join("update.json");
    if target_state.exists() {
        return Ok(());
    }

    let legacy_root = host.app_data_dir.join("mod");
    let legacy_state = legacy_root.join("update.json");
    let state_content = match fs::read_to_string(&legacy_state) {
        Ok(content) => content,
        Err(_) => return Ok(()),
    };
    let state = match serde_json::from_str::<UpdateState>(&state_content) {
        Ok(state) if is_sha(&state.ref_name) => state,
        _ => return Ok(()),
    };

    // 沒有完整的主 bundle 就不遷移，讓安裝包內建的 Mod 繼續生效。
    if !legacy_root.join("js/main.bundle.js").is_file() {
        return Ok(());
    }

    fs::create_dir_all(&target_root)?;
    copy_legacy_mod_tree(&legacy_root, &target_root, "")?;
    fs::write(target_state, serde_json::to_vec_pretty(&state)?)?;
    Ok(())
}

fn copy_legacy_mod_tree(source: &Path, target: &Path, relative: &str) -> Result<()> {
    if !source.is_dir() {
        return Ok(());
    }

    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let child_relative = if relative.is_empty() {
            name.to_string()
        } else {
            format!("{relative}/{name}")
        };
        let child_source = entry.path();
        let child_target = target.join(&child_relative);

        if file_type.is_dir() {
            copy_legacy_mod_tree(&child_source, target, &child_relative)?;
        } else if file_type.is_file() && allowed_mod_relative_path(&child_relative) {
            if let Some(parent) = child_target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(child_source, child_target)?;
        }
    }

    Ok(())
}

fn state_path(host: &DesktopHost) -> Result<PathBuf> {
    Ok(update_root(host)?.join("update.json"))
}

fn local_state(host: &DesktopHost) -> Result<UpdateState> {
    let path = state_path(host)?;
    if let Ok(content) = fs::read_to_string(path) {
        if let Ok(state) = serde_json::from_str::<UpdateState>(&content) {
            if is_sha(&state.ref_name)
                && (state.ref_name != BUNDLED_REF || state.tree_shas.is_some())
            {
                return Ok(state);
            }
        }
    }
    let tree_shas = ModTreeShas {
        js: env!("RF_BUNDLED_MOD_JS_TREE").to_owned(),
        data: env!("RF_BUNDLED_MOD_DATA_TREE").to_owned(),
    };
    Ok(UpdateState {
        ref_name: BUNDLED_REF.to_owned(),
        tree_shas: tree_shas.is_valid().then_some(tree_shas),
    })
}

fn is_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn mod_tree_shas(entries: &[TreeEntry]) -> Option<ModTreeShas> {
    let tree_sha = |path| {
        entries
            .iter()
            .find(|entry| entry.path == path && matches!(entry.entry_type.as_str(), "dir" | "tree"))
            .and_then(|entry| entry.sha.as_ref())
            .filter(|sha| is_sha(sha))
            .cloned()
    };
    Some(ModTreeShas {
        js: tree_sha("web/mod/js")?,
        data: tree_sha("web/mod/data")?,
    })
}

fn has_mod_update(
    current: &UpdateState,
    remote_ref: &str,
    remote_trees: Option<&ModTreeShas>,
) -> bool {
    match (
        current.tree_shas.as_ref().filter(|trees| trees.is_valid()),
        remote_trees.filter(|trees| trees.is_valid()),
    ) {
        (Some(current), Some(remote)) => current != remote,
        _ => current.ref_name != remote_ref,
    }
}

async fn fetch_mod_tree_shas(client: &Client, remote_ref: &str) -> Result<Option<ModTreeShas>> {
    let entries = client
        .get(format!("{API_BASE}/contents/web/mod"))
        .query(&[("ref", remote_ref)])
        .send()
        .await?
        .error_for_status()?
        .json::<Vec<TreeEntry>>()
        .await?;
    Ok(mod_tree_shas(&entries))
}

fn allowed_path(path: &str) -> bool {
    if path.ends_with(".pfx") || path.ends_with("config.json") || path.ends_with("RFcity.yaml") {
        return false;
    }

    (path.starts_with("web/mod/js/")
        && (path.ends_with(".bundle.js") || path.ends_with(".LICENSE.txt")))
        || (path.starts_with("web/mod/data/")
            && (path.ends_with(".yaml")
                || path.ends_with(".yml")
                || path.ends_with(".svg")
                || path.ends_with(".json")))
}

fn safe_relative_path(path: &str) -> Option<&str> {
    let relative = path.strip_prefix("web/mod/")?;
    if relative.is_empty()
        || relative.starts_with('/')
        || relative.contains("..")
        || relative.contains('\\')
    {
        return None;
    }
    Some(relative)
}

pub async fn check_for_update(host: &DesktopHost) -> Result<Value, String> {
    let client = client().map_err(|e| e.to_string())?;
    match check_for_update_from_api(host, &client).await {
        Ok(info) => Ok(info),
        Err(api_error) => {
            check_for_update_from_manifest(host, &client)
                .await
                .map_err(|manifest_error| {
                    format!(
                        "GitHub API 更新檢查失敗：{}；靜態描述檔 fallback 也失敗：{}",
                        api_error, manifest_error
                    )
                })
        }
    }
}

async fn check_for_update_from_api(host: &DesktopHost, client: &Client) -> Result<Value> {
    let remote = client
        .get(format!("{API_BASE}/commits/main"))
        .send()
        .await?
        .error_for_status()?
        .json::<CommitResponse>()
        .await?;

    if !is_sha(&remote.sha) {
        bail!("GitHub 回傳的版本識別碼格式錯誤");
    }

    let current = local_state(host)?;
    // Resolve main first so its commit, directory trees and eventual download agree.
    let remote_trees = if current
        .tree_shas
        .as_ref()
        .is_some_and(ModTreeShas::is_valid)
    {
        fetch_mod_tree_shas(client, &remote.sha).await?
    } else {
        None
    };
    Ok(json!({
        "hasUpdate": has_mod_update(&current, &remote.sha, remote_trees.as_ref()),
        "currentRef": current.ref_name,
        "remoteRef": remote.sha,
        "downloadUrl": null,
        "filename": null,
        "repository": REPOSITORY,
        "source": "GitHub main"
    }))
}

async fn check_for_update_from_manifest(host: &DesktopHost, client: &Client) -> Result<Value> {
    let response = client
        .get(STATIC_UPDATE_MANIFEST_URL)
        .header("Cache-Control", "no-cache")
        .send()
        .await?
        .error_for_status()?;
    let manifest = response.json::<StaticUpdateManifest>().await?;
    let mod_update = manifest.mod_update.context("靜態更新描述檔缺少 Mod 資訊")?;

    if !is_sha(&mod_update.remote_ref) {
        bail!("靜態更新描述檔的 Mod 版本識別碼格式錯誤");
    }

    let current = local_state(host)?;
    Ok(json!({
        // Release manifests currently omit tree IDs, preserving commit comparison.
        "hasUpdate": has_mod_update(&current, &mod_update.remote_ref, None),
        "currentRef": current.ref_name,
        "remoteRef": mod_update.remote_ref,
        "downloadUrl": mod_update.download_url,
        "filename": mod_update.filename,
        "repository": REPOSITORY,
        "source": "GitHub Release update.json"
    }))
}

pub async fn download_and_install(
    host: &DesktopHost,
    remote_ref: &str,
    download_url: Option<&str>,
    filename: Option<&str>,
) -> Result<Value, String> {
    if download_url.is_some() || filename.is_some() {
        let download_url = download_url.ok_or_else(|| "缺少 Mod 更新下載網址".to_string())?;
        let filename = filename.ok_or_else(|| "缺少 Mod 更新檔名".to_string())?;
        return download_archive_and_install(host, remote_ref, download_url, filename).await;
    }

    if !is_sha(remote_ref) {
        return Err("更新版本識別碼格式錯誤".to_string());
    }

    let result = download_and_install_inner(host, remote_ref).await;
    result.map_err(|e| e.to_string())
}

fn validate_archive_request(remote_ref: &str, url: &str, filename: &str) -> Result<()> {
    if !is_sha(remote_ref) {
        bail!("更新版本識別碼格式錯誤");
    }
    if !url.starts_with(GITHUB_RELEASE_DOWNLOAD_PREFIX) {
        bail!("拒絕非 GitHub Releases 的 Mod 更新下載網址");
    }

    let path = Path::new(filename);
    if path.file_name().and_then(|name| name.to_str()) != Some(filename) {
        bail!("Mod 更新檔名無效");
    }
    if !filename.to_ascii_lowercase().ends_with(".zip") {
        bail!("Mod 更新檔案必須是 ZIP");
    }
    Ok(())
}

fn allowed_mod_relative_path(path: &str) -> bool {
    allowed_path(&format!("web/mod/{path}"))
}

fn safe_archive_relative_path(path: &str) -> Option<&str> {
    let mut relative = path.strip_prefix("./").unwrap_or(path);
    if let Some(stripped) = relative.strip_prefix("mod/") {
        relative = stripped;
    } else if let Some(stripped) = relative.strip_prefix("web/mod/") {
        relative = stripped;
    }

    if relative.is_empty()
        || relative.starts_with('/')
        || relative.contains('\\')
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "..")
    {
        return None;
    }

    allowed_mod_relative_path(relative).then_some(relative)
}

async fn download_archive_and_install(
    host: &DesktopHost,
    remote_ref: &str,
    url: &str,
    filename: &str,
) -> Result<Value, String> {
    validate_archive_request(remote_ref, url, filename).map_err(|e| e.to_string())?;

    // Static fallback must still install when GitHub's metadata API is unavailable.
    let tree_shas = if let Ok(tree_client) = client() {
        fetch_mod_tree_shas(&tree_client, remote_ref)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let client = download_client().map_err(|e| e.to_string())?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Mod 更新下載失敗：{}", e))?
        .error_for_status()
        .map_err(|e| format!("Mod 更新下載失敗：{}", e))?;

    if response.content_length().unwrap_or(0) > MAX_ARCHIVE_SIZE {
        return Err("Mod 更新壓縮檔過大".to_string());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("讀取 Mod 更新失敗：{}", e))?;
    if bytes.len() as u64 > MAX_ARCHIVE_SIZE {
        return Err("Mod 更新壓縮檔過大".to_string());
    }

    // Mod 更新包保留在系統下載目錄，方便使用者查閱或重新套用。
    let download_path =
        save_download_file(filename, &bytes).map_err(|e| format!("儲存 Mod 更新包失敗：{}", e))?;
    let root = update_root(host).map_err(|e| e.to_string())?;
    let stage = staging_dir(remote_ref).map_err(|e| e.to_string())?;
    fs::create_dir_all(&stage).map_err(|e| e.to_string())?;

    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("Mod 更新壓縮檔格式錯誤：{}", e))?;
    let mut expected = HashSet::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("讀取 Mod 更新項目失敗：{}", e))?;
        if entry.is_dir() {
            continue;
        }

        let entry_name = entry.name().to_string();
        let relative = safe_archive_relative_path(&entry_name)
            .map(ToOwned::to_owned)
            .ok_or_else(|| format!("Mod 更新包含不允許的路徑：{}", entry_name))?;
        if entry.size() > MAX_FILE_SIZE {
            return Err(format!("Mod 更新檔案過大：{}", relative));
        }

        let destination = stage.join(&relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut output = fs::File::create(&destination).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut output).map_err(|e| e.to_string())?;
        expected.insert(relative.to_string());
    }

    if !expected.contains("js/main.bundle.js") {
        return Err("Mod 更新內容缺少 main.bundle.js".to_string());
    }

    // 只有套用階段使用跨程序排他鎖，避免多個桌面程序同時套用時互相刪檔。
    let lock_path = root.join(".update.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|e| e.to_string())?;
    lock_file.lock_exclusive().map_err(|e| e.to_string())?;

    let js_root = root.join("js");
    if js_root.exists() {
        for entry in fs::read_dir(&js_root).map_err(|e| e.to_string())?.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_file()
                && (name.ends_with(".bundle.js") || name.ends_with(".LICENSE.txt"))
                && !expected.contains(&format!("js/{name}"))
            {
                fs::remove_file(path).map_err(|e| e.to_string())?;
            }
        }
    }

    copy_staged_files(&stage, &root).map_err(|e| e.to_string())?;
    fs::remove_dir_all(&stage).map_err(|e| e.to_string())?;

    if let Some(parent) = state_path(host).map_err(|e| e.to_string())?.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let state_path = state_path(host).map_err(|e| e.to_string())?;
    fs::write(
        state_path,
        serde_json::to_vec_pretty(&UpdateState {
            ref_name: remote_ref.to_string(),
            tree_shas,
        })
        .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    FileExt::unlock(&lock_file).map_err(|e| e.to_string())?;

    Ok(json!({
        "updated": true,
        "remoteRef": remote_ref,
        "filename": filename,
        "downloadPath": download_path,
        "source": "GitHub Release update.json",
        "restartRequired": true
    }))
}

async fn download_and_install_inner(host: &DesktopHost, remote_ref: &str) -> Result<Value> {
    let client = client()?;
    let tree = client
        .get(format!("{API_BASE}/git/trees/{remote_ref}?recursive=1"))
        .send()
        .await?
        .error_for_status()?
        .json::<TreeResponse>()
        .await?;

    if tree.truncated {
        bail!("GitHub 檔案清單過大，取消更新以避免不完整安裝");
    }
    let tree_shas = mod_tree_shas(&tree.tree);

    let files: Vec<&TreeEntry> = tree
        .tree
        .iter()
        .filter(|entry| entry.entry_type == "blob" && allowed_path(&entry.path))
        .collect();

    if !files
        .iter()
        .any(|entry| entry.path == "web/mod/js/main.bundle.js")
    {
        bail!("更新內容缺少 main.bundle.js");
    }
    for entry in &files {
        if let Some(size) = entry.size {
            if size > MAX_FILE_SIZE {
                bail!("更新檔案過大：{}", entry.path);
            }
        }
    }

    let root = update_root(host)?;
    let stage = staging_dir(remote_ref)?;
    fs::create_dir_all(&stage)?;

    // 所有檔案先下載到 staging，完整成功後才套用，避免網路中斷留下半套 Mod。
    for entry in &files {
        let relative = safe_relative_path(&entry.path)
            .with_context(|| format!("不安全的更新路徑：{}", entry.path))?;
        let destination = stage.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }

        let response = client
            .get(format!("{RAW_BASE}/{remote_ref}/{}", entry.path))
            .send()
            .await?
            .error_for_status()?;
        if response.content_length().unwrap_or(0) > MAX_FILE_SIZE {
            bail!("更新檔案過大：{}", entry.path);
        }
        let bytes = response.bytes().await?;
        if bytes.len() as u64 > MAX_FILE_SIZE {
            bail!("更新檔案過大：{}", entry.path);
        }
        fs::write(destination, bytes)?;
    }

    let expected: HashSet<String> = files
        .iter()
        .filter_map(|entry| safe_relative_path(&entry.path).map(ToOwned::to_owned))
        .collect();

    // 下載不持鎖；只有套用階段使用跨程序排他鎖。這樣多個桌面程序
    // 同時偵測到更新時，不會一邊刪除另一邊正在套用的 bundle。
    let lock_path = root.join(".update.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;
    lock_file.lock_exclusive()?;

    let js_root = root.join("js");
    if js_root.exists() {
        for entry in fs::read_dir(&js_root)?.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_file()
                && (name.ends_with(".bundle.js") || name.ends_with(".LICENSE.txt"))
                && !expected.contains(&format!("js/{name}"))
            {
                fs::remove_file(path)?;
            }
        }
    }

    copy_staged_files(&stage, &root)?;
    fs::remove_dir_all(&stage)?;

    if let Some(parent) = state_path(host)?.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        state_path(host)?,
        serde_json::to_vec_pretty(&UpdateState {
            ref_name: remote_ref.to_string(),
            tree_shas,
        })?,
    )?;
    FileExt::unlock(&lock_file)?;

    Ok(json!({
        "updated": true,
        "remoteRef": remote_ref,
        "fileCount": files.len(),
        "restartRequired": true
    }))
}

fn copy_staged_files(stage: &Path, root: &Path) -> Result<()> {
    for entry in fs::read_dir(stage)? {
        let entry = entry?;
        let source = entry.path();
        let relative = source.strip_prefix(stage)?;
        let destination = root.join(relative);
        if source.is_dir() {
            fs::create_dir_all(&destination)?;
            // 遞迴時目的地也必須進入同名子目錄。若仍傳入 root，
            // stage/js/main.bundle.js 會被錯誤攤平成 root/main.bundle.js。
            copy_staged_files(&source, &destination)?;
        } else {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(source, destination)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_directory(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "reversedfront-{name}-{}-{}",
            std::process::id(),
            UPDATE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn mod_content_comparison_ignores_unrelated_commits_and_detects_each_tree() {
        let current = UpdateState {
            ref_name: "a".repeat(40),
            tree_shas: Some(ModTreeShas {
                js: "b".repeat(40),
                data: "c".repeat(40),
            }),
        };
        let mut remote = ModTreeShas {
            js: "b".repeat(40),
            data: "c".repeat(40),
        };
        assert!(!has_mod_update(&current, &"d".repeat(40), Some(&remote)));
        remote.js = "e".repeat(40);
        assert!(has_mod_update(&current, &current.ref_name, Some(&remote)));
        remote.js = "b".repeat(40);
        remote.data = "f".repeat(40);
        assert!(has_mod_update(&current, &current.ref_name, Some(&remote)));
        assert!(has_mod_update(&current, &"d".repeat(40), None));
        assert!(!has_mod_update(&current, &current.ref_name, None));
    }

    #[test]
    fn update_state_remains_compatible_without_tree_shas() {
        let legacy = json!({ "ref_name": "a".repeat(40) });
        let mut current: UpdateState = serde_json::from_value(legacy.clone()).unwrap();
        assert!(current.tree_shas.is_none());
        assert_eq!(serde_json::to_value(&current).unwrap(), legacy);
        let remote = ModTreeShas {
            js: "b".repeat(40),
            data: "c".repeat(40),
        };
        assert!(has_mod_update(&current, &"d".repeat(40), Some(&remote)));
        current.tree_shas = Some(remote);
        let saved = serde_json::to_value(&current).unwrap();
        assert_eq!(saved["ref_name"], current.ref_name);
        assert_eq!(saved["tree_shas"]["js"], "b".repeat(40));
        let restored: UpdateState = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.tree_shas, current.tree_shas);
    }

    #[test]
    fn extracts_valid_tree_shas_from_contents_and_recursive_tree_responses() {
        for entry_type in ["dir", "tree"] {
            let mut entries: Vec<TreeEntry> = serde_json::from_value(json!([
                { "path": "web/mod/js", "type": entry_type, "sha": "b".repeat(40) },
                { "path": "web/mod/data", "type": entry_type, "sha": "c".repeat(40) }
            ]))
            .unwrap();
            assert_eq!(
                mod_tree_shas(&entries),
                Some(ModTreeShas {
                    js: "b".repeat(40),
                    data: "c".repeat(40)
                })
            );
            entries[0].sha = Some("invalid".to_owned());
            assert!(mod_tree_shas(&entries).is_none());
            entries.remove(0);
            assert!(mod_tree_shas(&entries).is_none());
        }
    }

    #[test]
    fn validates_update_paths() {
        assert!(allowed_path("web/mod/js/main.bundle.js"));
        assert!(allowed_path("web/mod/data/transportRoutes.json"));
        assert!(!allowed_path("web/mod/js/core/api.js"));
        assert!(!allowed_path("web/mod/data/RFcity.yaml"));
        assert_eq!(
            safe_relative_path("web/mod/js/main.bundle.js"),
            Some("js/main.bundle.js")
        );
        assert_eq!(safe_relative_path("web/mod/../secret.json"), None);
    }

    #[test]
    fn staged_copy_preserves_subdirectories() {
        let base = test_directory("staged-copy");
        let stage = base.join("stage");
        let destination = base.join("destination");
        fs::create_dir_all(stage.join("js")).unwrap();
        fs::create_dir_all(stage.join("data")).unwrap();
        fs::write(stage.join("js/main.bundle.js"), b"bundle").unwrap();
        fs::write(stage.join("data/routes.json"), b"{}").unwrap();

        copy_staged_files(&stage, &destination).unwrap();

        assert_eq!(
            fs::read(destination.join("js/main.bundle.js")).unwrap(),
            b"bundle"
        );
        assert_eq!(
            fs::read(destination.join("data/routes.json")).unwrap(),
            b"{}"
        );
        assert!(!destination.join("main.bundle.js").exists());
        fs::remove_dir_all(base).unwrap();
    }
}
