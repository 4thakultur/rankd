// SPDX-License-Identifier: AGPL-3.0-only
//! Size cap for the local poster cache: evict the oldest files once it grows past the limit.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Shrink to this fraction of the cap when evicting, so eviction doesn't run on every pass.
const TARGET_PERCENT: u64 = 80;

struct Cached {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

fn collect(dir: &Path, out: &mut Vec<Cached>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)?.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect(&entry.path(), out)?;
        } else if meta.is_file() {
            out.push(Cached {
                path: entry.path(),
                size: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
    }
    Ok(())
}

/// Delete the oldest cached images until the cache fits in `max_bytes` (with headroom).
/// Returns the number of files removed.
pub fn enforce_cap(dir: &Path, max_bytes: u64) -> std::io::Result<usize> {
    let mut files = vec![];
    match collect(dir, &mut files) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    }
    let mut total: u64 = files.iter().map(|f| f.size).sum();
    if total <= max_bytes {
        return Ok(0);
    }
    let target = max_bytes / 100 * TARGET_PERCENT;
    files.sort_by_key(|f| f.modified);
    let mut removed = 0;
    for f in files {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&f.path).is_ok() {
            total = total.saturating_sub(f.size);
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_oldest_down_to_target() {
        let dir =
            std::env::temp_dir().join(format!("rankd-imgcache-{}", crate::crypto::random_token(6)));
        let sub = dir.join("w342");
        std::fs::create_dir_all(&sub).unwrap();
        for i in 0..10 {
            let p = sub.join(format!("{i}.jpg"));
            std::fs::write(&p, vec![0u8; 100]).unwrap();
            let t = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000 + i);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        assert_eq!(enforce_cap(&dir, 2_000).unwrap(), 0);
        // 1000 bytes, cap 500 → shrink to 400: the 6 oldest go.
        assert_eq!(enforce_cap(&dir, 500).unwrap(), 6);
        assert!(!sub.join("0.jpg").exists());
        assert!(sub.join("9.jpg").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
