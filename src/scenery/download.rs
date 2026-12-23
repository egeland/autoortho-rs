//! Download scenery packages with resume support and SHA256 verification.

use crate::scenery::discovery::SceneryPackage;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("Download failed: {0}")]
    Download(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Cancelled")]
    Cancelled,
}

/// Download a scenery package with resume support.
///
/// - Completed files (correct size) are skipped entirely
/// - Partial `.tmp` files are resumed via HTTP Range header
/// - On cancel, partial `.tmp` is kept for next resume
pub async fn download_package(
    package: &SceneryPackage,
    download_dir: &Path,
    cancel: &CancellationToken,
    progress_bytes: &std::sync::Arc<AtomicU64>,
) -> Result<PathBuf, DownloadError> {
    std::fs::create_dir_all(download_dir)?;

    let dest = download_dir.join(&package.filename);
    let tmp_dest = download_dir.join(format!("{}.tmp", package.filename));

    // Skip if already fully downloaded
    if dest.exists() {
        let meta = std::fs::metadata(&dest)?;
        if meta.len() == package.size_bytes {
            info!("Already downloaded: {}", package.filename);
            progress_bytes.fetch_add(package.size_bytes, Ordering::Relaxed);
            return Ok(dest);
        }
        // Wrong size — remove and re-download
        std::fs::remove_file(&dest).ok();
    }

    // Check for partial .tmp file to resume from
    let resume_offset = if tmp_dest.exists() {
        let meta = std::fs::metadata(&tmp_dest)?;
        let existing = meta.len();
        if existing >= package.size_bytes {
            // Tmp file is complete or larger — rename to final
            std::fs::rename(&tmp_dest, &dest).ok();
            progress_bytes.fetch_add(package.size_bytes, Ordering::Relaxed);
            info!("Resumed complete file: {}", package.filename);
            return Ok(dest);
        }
        info!(
            "Resuming {} from {:.1} MB ({:.0}%)",
            package.filename,
            existing as f64 / 1_048_576.0,
            existing as f64 / package.size_bytes as f64 * 100.0,
        );
        // Count already-downloaded bytes toward progress
        progress_bytes.fetch_add(existing, Ordering::Relaxed);
        existing
    } else {
        0
    };

    let client = reqwest::Client::builder()
        .user_agent("autoortho-rs/0.1")
        .build()
        .map_err(|e| DownloadError::Download(e.to_string()))?;

    // Build request with Range header if resuming
    let mut request = client.get(&package.url);
    if resume_offset > 0 {
        request = request.header("Range", format!("bytes={}-", resume_offset));
    }

    let response = request
        .send()
        .await
        .map_err(|e| DownloadError::Download(e.to_string()))?;

    let status = response.status();
    // 200 = full content, 206 = partial content (resume accepted)
    if !status.is_success() && status.as_u16() != 206 {
        return Err(DownloadError::Download(format!("HTTP {}", status)));
    }

    // If server returned 200 instead of 206, it doesn't support Range — start over
    let actual_offset = if status.as_u16() == 206 {
        resume_offset
    } else {
        if resume_offset > 0 {
            info!("Server doesn't support Range — restarting download");
            progress_bytes.fetch_sub(resume_offset, Ordering::Relaxed);
        }
        0
    };

    // Open file for append (resume) or create (fresh)
    let file = if actual_offset > 0 {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&tmp_dest)
            .await
            .map_err(DownloadError::Io)?
    } else {
        tokio::fs::File::create(&tmp_dest)
            .await
            .map_err(DownloadError::Io)?
    };

    let mut file = tokio::io::BufWriter::new(file);
    let mut stream = response.bytes_stream();
    let mut downloaded = actual_offset;

    use futures_lite::StreamExt;
    use tokio::io::AsyncWriteExt;

    while let Some(chunk) = stream.next().await {
        if cancel.is_cancelled() {
            file.flush().await.ok();
            info!(
                "Download cancelled: {} ({:.1} MB written)",
                package.filename,
                downloaded as f64 / 1_048_576.0
            );
            return Err(DownloadError::Cancelled);
        }

        let chunk = chunk.map_err(|e| DownloadError::Download(e.to_string()))?;
        file.write_all(&chunk).await.map_err(DownloadError::Io)?;
        downloaded += chunk.len() as u64;
        progress_bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }

    file.flush().await.map_err(DownloadError::Io)?;
    drop(file);

    // Rename .tmp to final (atomic completion marker)
    tokio::fs::rename(&tmp_dest, &dest)
        .await
        .map_err(DownloadError::Io)?;

    info!(
        "Downloaded: {} ({:.1} MB)",
        package.filename,
        downloaded as f64 / 1_048_576.0
    );
    Ok(dest)
}

/// Verify a downloaded file against its SHA256 hash sidecar.
///
/// Looks for a `{filename}.sha256` file in the same directory.
/// Returns Ok(true) if verified, Ok(false) if no hash available, Err on mismatch.
pub fn verify_file_hash(file_path: &Path) -> Result<bool, DownloadError> {
    let hash_path = PathBuf::from(format!("{}.sha256", file_path.display()));
    if !hash_path.exists() {
        return Ok(false); // No hash file — can't verify but not an error
    }

    let hash_content = std::fs::read_to_string(&hash_path)?;
    let expected_hash = hash_content
        .split_whitespace()
        .next()
        .ok_or_else(|| DownloadError::Download("Empty hash file".to_string()))?
        .to_lowercase();

    info!("Verifying SHA256 for {}...", file_path.display());

    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(file_path)?;
    let mut buf = [0u8; 8192];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let hash_bytes = hasher.finalize();
    let actual_hash = hash_bytes
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>();

    if actual_hash == expected_hash {
        info!("SHA256 verified: {}", file_path.display());
        Ok(true)
    } else {
        Err(DownloadError::Download(format!(
            "SHA256 mismatch for {}: expected {}, got {}",
            file_path.display(),
            expected_hash,
            actual_hash
        )))
    }
}

/// Download the SHA256 hash sidecar file for a package, if available.
pub async fn download_hash_file(
    package: &SceneryPackage,
    download_dir: &Path,
) -> Result<bool, DownloadError> {
    let hash_url = format!("{}.sha256", package.url);
    let dest = download_dir.join(format!("{}.sha256", package.filename));

    // Skip if already have it
    if dest.exists() {
        return Ok(true);
    }

    let client = reqwest::Client::builder()
        .user_agent("autoortho-rs/0.1")
        .build()
        .map_err(|e| DownloadError::Download(e.to_string()))?;

    let response = client
        .get(&hash_url)
        .send()
        .await
        .map_err(|e| DownloadError::Download(e.to_string()))?;

    if !response.status().is_success() {
        // No hash file available for this package — that's OK
        debug!("No SHA256 hash available for {}", package.filename);
        return Ok(false);
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|e| DownloadError::Download(e.to_string()))?;

    std::fs::write(&dest, &bytes)?;
    Ok(true)
}

/// bead-jj4: delete superseded region zips after a newer one extracted.
///
/// User rule (conservative): the newest zip is NEVER deleted (reinstall /
/// fallback value); a zip is deleted only when it is older (mtime) than the
/// newest zip extracted in this run, belongs to `region_id` (`z_<id>_` /
/// `y_<id>_` prefix, matching `clean_downloads`), and was not itself
/// extracted this run. The `.sha256` sidecar goes with its zip.
///
/// Returns bytes freed.
pub fn clean_superseded_zips(download_dir: &Path, region_id: &str, extracted: &[PathBuf]) -> u64 {
    let mut freed = 0u64;
    if !download_dir.exists() || extracted.is_empty() {
        return 0;
    }

    // Newest mtime among the zips extracted this run.
    let newest = extracted.iter().filter_map(|p| mtime(p)).max();
    let Some(newest_mtime) = newest else {
        return 0;
    };
    let extracted_names: Vec<String> = extracted
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();

    let prefixes = [format!("z_{region_id}_"), format!("y_{region_id}_")];

    let entries = match std::fs::read_dir(download_dir) {
        Ok(e) => e,
        Err(_) => return 0,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_zip = name.ends_with(".zip") && prefixes.iter().any(|p| name.starts_with(p));
        let is_sidecar =
            name.ends_with(".zip.sha256") && prefixes.iter().any(|p| name.starts_with(p));
        if !is_zip && !is_sidecar {
            continue;
        }
        if extracted_names.contains(&name) {
            continue;
        }
        // Sidecars are judged by their zip's age; the zip was already
        // handled (or not) in this pass — delete the sidecar only when its
        // zip is gone or also superseded. Simplest correct rule: a sidecar
        // whose zip no longer exists is garbage.
        if is_sidecar {
            let zip_name = name.trim_end_matches(".sha256");
            if std::fs::metadata(download_dir.join(zip_name)).is_err() {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(entry.path()).is_ok() {
                    freed += size;
                    debug!("Removed orphaned sidecar: {name}");
                }
            }
            continue;
        }

        let Some(mtime) = mtime(&entry.path()) else {
            continue;
        };
        if mtime >= newest_mtime {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if std::fs::remove_file(entry.path()).is_ok() {
            freed += size;
            debug!("Removed superseded zip: {name}");
            // Sidecar of the deleted zip is garbage too.
            let sidecar = download_dir.join(format!("{name}.sha256"));
            if let Ok(meta) = std::fs::metadata(&sidecar)
                && std::fs::remove_file(&sidecar).is_ok()
            {
                freed += meta.len();
            }
        }
    }

    if freed > 0 {
        info!(
            "Freed {:.1} MB of superseded {} zips",
            freed as f64 / 1_048_576.0,
            region_id
        );
    }
    freed
}

fn mtime(path: &Path) -> Option<i64> {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
}

/// Check if partial .tmp download files exist for a region.
pub fn has_partial_downloads(download_dir: &Path, region_id: &str) -> bool {
    if !download_dir.exists() {
        return false;
    }
    if let Ok(entries) = std::fs::read_dir(download_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".tmp")
                && (name.starts_with(&format!("z_{}_", region_id))
                    || name.starts_with(&format!("y_{}_", region_id)))
            {
                return true;
            }
        }
    }
    false
}

/// Clean up download artifacts for a region.
pub fn clean_downloads(download_dir: &Path, region_id: &str) -> Result<u64, DownloadError> {
    let mut removed = 0u64;

    if !download_dir.exists() {
        return Ok(0);
    }

    if let Ok(entries) = std::fs::read_dir(download_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let belongs = name.starts_with(&format!("z_{}_", region_id))
                || name.starts_with(&format!("y_{}_", region_id))
                || name == format!("{}_info.json", region_id);

            if belongs {
                if let Ok(meta) = entry.metadata() {
                    removed += meta.len();
                }
                std::fs::remove_file(entry.path()).ok();
                debug!("Removed: {}", name);
            }
        }
    }

    info!(
        "Cleaned {:.1} MB of downloads for region '{}'",
        removed as f64 / 1_048_576.0,
        region_id
    );
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_has_partial_downloads_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(!has_partial_downloads(tmp.path(), "sa"));
    }

    #[test]
    fn test_has_partial_downloads_found() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("z_sa_00.zip.tmp"), b"partial").unwrap();
        assert!(has_partial_downloads(tmp.path(), "sa"));
    }

    #[test]
    fn test_clean_downloads_removes_region_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("z_sa_00.zip"), b"data1").unwrap();
        std::fs::write(tmp.path().join("z_na_00.zip"), b"other").unwrap();

        let removed = clean_downloads(tmp.path(), "sa").unwrap();
        assert!(removed > 0);
        assert!(!tmp.path().join("z_sa_00.zip").exists());
        assert!(tmp.path().join("z_na_00.zip").exists());
    }

    fn set_mtime(path: &std::path::Path, secs: i64) {
        let ft = filetime::FileTime::from_unix_time(secs, 0);
        filetime::set_file_mtime(path, ft).unwrap();
    }

    /// bead-jj4 user rule: keep the newest zip (reinstall/fallback value);
    /// older zips of the same region go once a newer one extracted fine.
    #[test]
    fn test_superseded_zip_deleted_after_newer_extract() {
        let tmp = tempfile::TempDir::new().unwrap();
        let old = tmp.path().join("z_na_08.zip");
        let new = tmp.path().join("z_na_08_v2.zip");
        std::fs::write(&old, b"old version").unwrap();
        std::fs::write(&new, b"new version bytes").unwrap();
        set_mtime(&old, 1000);
        set_mtime(&new, 2000);

        let freed = clean_superseded_zips(tmp.path(), "na", &[new.clone()]);

        assert_eq!(freed, b"old version".len() as u64);
        assert!(!old.exists(), "superseded zip must be deleted");
        assert!(new.exists(), "newest zip must never be deleted");
    }

    /// The zip just extracted is never deleted, even if a newer file lingers.
    #[test]
    fn test_extracted_zips_never_deleted() {
        let tmp = tempfile::TempDir::new().unwrap();
        let a = tmp.path().join("z_na_08.zip");
        let b = tmp.path().join("z_na_09.zip");
        std::fs::write(&a, b"aaaa").unwrap();
        std::fs::write(&b, b"bbbb").unwrap();
        set_mtime(&a, 1000);
        set_mtime(&b, 2000);

        let freed = clean_superseded_zips(tmp.path(), "na", &[a.clone(), b.clone()]);

        assert_eq!(freed, 0);
        assert!(a.exists());
        assert!(b.exists());
    }

    /// Older-than-newest rule uses the newest EXTRACTED zip; a newer file
    /// not extracted this run is untouched.
    #[test]
    fn test_unextracted_newer_zip_kept() {
        let tmp = tempfile::TempDir::new().unwrap();
        let old = tmp.path().join("z_na_08.zip");
        let extracted = tmp.path().join("z_na_09.zip");
        let newer_not_extracted = tmp.path().join("z_na_10.zip");
        std::fs::write(&old, b"oo").unwrap();
        std::fs::write(&extracted, b"ee").unwrap();
        std::fs::write(&newer_not_extracted, b"nn").unwrap();
        set_mtime(&old, 1000);
        set_mtime(&extracted, 2000);
        set_mtime(&newer_not_extracted, 3000);

        let freed = clean_superseded_zips(tmp.path(), "na", &[extracted.clone()]);

        assert_eq!(freed, 2);
        assert!(!old.exists());
        assert!(extracted.exists());
        assert!(newer_not_extracted.exists(), "not ours to judge");
    }

    /// Deleting a zip removes its .sha256 sidecar too.
    #[test]
    fn test_sidecar_removed_with_zip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let old = tmp.path().join("z_na_08.zip");
        let sidecar = tmp.path().join("z_na_08.zip.sha256");
        let new = tmp.path().join("z_na_08_v2.zip");
        std::fs::write(&old, b"oo").unwrap();
        std::fs::write(&sidecar, b"hash").unwrap();
        std::fs::write(&new, b"nn").unwrap();
        set_mtime(&old, 1000);
        set_mtime(&sidecar, 1000);
        set_mtime(&new, 2000);

        let freed = clean_superseded_zips(tmp.path(), "na", &[new.clone()]);

        assert_eq!(freed, b"oo".len() as u64 + b"hash".len() as u64);
        assert!(!old.exists());
        assert!(!sidecar.exists());
    }

    /// Other regions are never touched.
    #[test]
    fn test_other_region_kept() {
        let tmp = tempfile::TempDir::new().unwrap();
        let old_na = tmp.path().join("z_na_08.zip");
        let old_sa = tmp.path().join("z_sa_08.zip");
        let new_na = tmp.path().join("z_na_08_v2.zip");
        std::fs::write(&old_na, b"nn").unwrap();
        std::fs::write(&old_sa, b"ss").unwrap();
        std::fs::write(&new_na, b"nn2").unwrap();
        set_mtime(&old_na, 1000);
        set_mtime(&old_sa, 1000);
        set_mtime(&new_na, 2000);

        let freed = clean_superseded_zips(tmp.path(), "na", &[new_na.clone()]);

        assert_eq!(freed, 2);
        assert!(!old_na.exists());
        assert!(old_sa.exists(), "other region untouched");
    }

    /// Empty/missing inputs are a safe no-op.
    #[test]
    fn test_no_extracted_files_noop() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("z_na_08.zip"), b"x").unwrap();
        assert_eq!(clean_superseded_zips(tmp.path(), "na", &[]), 0);
        assert!(tmp.path().join("z_na_08.zip").exists());
    }
}
