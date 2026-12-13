// SPDX-License-Identifier: AGPL-3.0-only
//! Consistent hot backups (`VACUUM INTO`), integrity check, zstd compression, rotation.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, SqlitePool};
use time::{Date, OffsetDateTime, PrimitiveDateTime};

const PREFIX: &str = "rankd-";
const SUFFIX: &str = ".db.zst";
/// Pre-migration backups kept, independently of the scheduled rotation.
const KEEP_PRE_MIGRATION: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("integrity check failed: {0}")]
    Integrity(String),
    #[error("invalid retention policy {0:?} (expected e.g. \"7d,4w\")")]
    Retention(String),
    #[error("invalid backup file name")]
    BadName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub daily: usize,
    pub weekly: usize,
}

impl Retention {
    pub fn parse(s: &str) -> Result<Self, BackupError> {
        let mut r = Retention {
            daily: 0,
            weekly: 0,
        };
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (n, unit) = part.split_at(part.len() - 1);
            let n: usize = n.parse().map_err(|_| BackupError::Retention(s.into()))?;
            match unit {
                "d" => r.daily = n,
                "w" => r.weekly = n,
                _ => return Err(BackupError::Retention(s.into())),
            }
        }
        if r.daily == 0 && r.weekly == 0 {
            return Err(BackupError::Retention(s.into()));
        }
        Ok(r)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFile {
    pub name: String,
    pub taken_at: PrimitiveDateTime,
    pub label: Option<String>,
    pub size: u64,
}

fn ts_format() -> &'static [time::format_description::BorrowedFormatItem<'static>] {
    time::macros::format_description!("[year][month][day]-[hour][minute][second]")
}

/// `rankd-20261212-030000[-label].db.zst`
pub fn parse_name(name: &str) -> Option<(PrimitiveDateTime, Option<String>)> {
    let core = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    let ts = core.get(..15)?;
    let taken = PrimitiveDateTime::parse(ts, ts_format()).ok()?;
    let label = core
        .get(15..)
        .and_then(|l| l.strip_prefix('-'))
        .map(str::to_owned);
    Some((taken, label))
}

/// Only plain file names produced by Rankd are accepted (no path traversal).
pub fn valid_name(name: &str) -> bool {
    !name.contains(['/', '\\']) && parse_name(name).is_some()
}

pub fn list(dir: &Path) -> Result<Vec<BackupFile>, BackupError> {
    let mut out = vec![];
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((taken_at, label)) = parse_name(&name) {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.push(BackupFile {
                name,
                taken_at,
                label,
                size,
            });
        }
    }
    out.sort_by_key(|b| std::cmp::Reverse(b.taken_at));
    Ok(out)
}

/// Take a backup now. Returns the path of the compressed file.
pub async fn backup_now(
    db: &SqlitePool,
    dir: &Path,
    label: Option<&str>,
) -> Result<PathBuf, BackupError> {
    tokio::fs::create_dir_all(dir).await?;
    let now = OffsetDateTime::now_utc();
    let stamp = PrimitiveDateTime::new(now.date(), now.time())
        .format(ts_format())
        .map_err(|_| BackupError::BadName)?;
    let base = match label {
        Some(l) => format!("{PREFIX}{stamp}-{l}"),
        None => format!("{PREFIX}{stamp}"),
    };
    let tmp = dir.join(format!(".{base}.db.tmp"));
    let final_path = dir.join(format!("{base}{SUFFIX}"));
    let _ = tokio::fs::remove_file(&tmp).await;

    // VACUUM INTO produces a consistent snapshot even while the app is writing.
    let tmp_str = tmp.to_string_lossy().into_owned();
    sqlx::query("VACUUM INTO ?")
        .bind(&tmp_str)
        .execute(db)
        .await?;

    let result = async {
        check_integrity(&tmp).await?;
        let (src, dst) = (tmp.clone(), final_path.clone());
        tokio::task::spawn_blocking(move || compress(&src, &dst))
            .await
            .map_err(|e| BackupError::Io(std::io::Error::other(e)))??;
        Ok::<_, BackupError>(())
    }
    .await;
    let _ = tokio::fs::remove_file(&tmp).await;
    result?;
    Ok(final_path)
}

async fn check_integrity(path: &Path) -> Result<(), BackupError> {
    let mut conn = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .connect()
        .await?;
    let res: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&mut conn)
        .await?;
    if res != "ok" {
        return Err(BackupError::Integrity(res));
    }
    Ok(())
}

fn compress(src: &Path, dst: &Path) -> Result<(), BackupError> {
    let input = std::fs::File::open(src)?;
    let tmp_dst = dst.with_extension("zst.part");
    // Backups hold password hashes and encrypted 2FA secrets: owner-only.
    let output = crate::util::create_private_file(&tmp_dst)?;
    zstd::stream::copy_encode(input, output, 9)?;
    std::fs::rename(&tmp_dst, dst)?;
    Ok(())
}

/// Decompress a backup over the database file. Run with the app stopped.
pub fn restore(backup: &Path, db_path: &Path) -> Result<(), BackupError> {
    let input = std::fs::File::open(backup)?;
    let tmp = db_path.with_extension("restore.tmp");
    let output = crate::util::create_private_file(&tmp)?;
    zstd::stream::copy_decode(input, output)?;
    for ext in ["db-wal", "db-shm"] {
        let _ = std::fs::remove_file(db_path.with_extension(ext));
    }
    std::fs::rename(&tmp, db_path)?;
    Ok(())
}

/// Names of scheduled backups to delete: keep the newest per day for the last `daily` days
/// that have backups, and the newest per ISO week for the last `weekly` weeks.
/// Labeled backups (pre-migration, manual) are rotated separately.
pub fn to_delete(files: &[BackupFile], policy: Retention) -> Vec<String> {
    let mut sorted: Vec<&BackupFile> = files.iter().collect();
    sorted.sort_by_key(|b| std::cmp::Reverse(b.taken_at));

    let mut keep: HashSet<&str> = HashSet::new();
    let scheduled: Vec<&&BackupFile> = sorted.iter().filter(|f| f.label.is_none()).collect();

    let mut days: Vec<Date> = vec![];
    for f in &scheduled {
        let d = f.taken_at.date();
        if !days.contains(&d) && days.len() < policy.daily {
            days.push(d);
            keep.insert(&f.name);
        }
    }
    let mut weeks: Vec<(i32, u8)> = vec![];
    for f in &scheduled {
        let (y, w, _) = f.taken_at.date().to_iso_week_date();
        if !weeks.contains(&(y, w)) && weeks.len() < policy.weekly {
            weeks.push((y, w));
            keep.insert(&f.name);
        }
    }
    let mut out: Vec<String> = scheduled
        .iter()
        .filter(|f| !keep.contains(f.name.as_str()))
        .map(|f| f.name.clone())
        .collect();
    out.extend(
        sorted
            .iter()
            .filter(|f| f.label.as_deref() == Some("pre-migration"))
            .skip(KEEP_PRE_MIGRATION)
            .map(|f| f.name.clone()),
    );
    out
}

pub fn rotate(dir: &Path, policy: Retention) -> Result<usize, BackupError> {
    let files = list(dir)?;
    let doomed = to_delete(&files, policy);
    for name in &doomed {
        std::fs::remove_file(dir.join(name))?;
        tracing::info!(name, "deleted old backup");
    }
    Ok(doomed.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn f(name_ts: PrimitiveDateTime, label: Option<&str>) -> BackupFile {
        let stamp = name_ts.format(ts_format()).unwrap();
        let name = match label {
            Some(l) => format!("{PREFIX}{stamp}-{l}{SUFFIX}"),
            None => format!("{PREFIX}{stamp}{SUFFIX}"),
        };
        BackupFile {
            name,
            taken_at: name_ts,
            label: label.map(Into::into),
            size: 0,
        }
    }

    #[test]
    fn names_round_trip() {
        let b = f(datetime!(2026-12-12 03:00:00), Some("pre-migration"));
        assert_eq!(
            parse_name(&b.name),
            Some((b.taken_at, Some("pre-migration".into())))
        );
        assert!(valid_name("rankd-20261212-030000.db.zst"));
        assert!(!valid_name("../rankd-20261212-030000.db.zst"));
        assert!(!valid_name("other.db"));
    }

    #[test]
    fn retention_parse() {
        assert_eq!(
            Retention::parse("7d,4w").unwrap(),
            Retention {
                daily: 7,
                weekly: 4
            }
        );
        assert_eq!(
            Retention::parse("3d").unwrap(),
            Retention {
                daily: 3,
                weekly: 0
            }
        );
        assert!(Retention::parse("").is_err());
        assert!(Retention::parse("7x").is_err());
    }

    #[test]
    fn keeps_daily_and_weekly() {
        // 60 daily backups, Dec 31 2026 back to Nov 2.
        let mut files: Vec<BackupFile> = (0..60)
            .map(|i| {
                f(
                    datetime!(2026-12-31 03:00:00) - time::Duration::days(i),
                    None,
                )
            })
            .collect();
        // A second backup on the newest day: only the newest of that day is kept.
        files.push(f(datetime!(2026-12-31 01:00:00), None));
        let doomed = to_delete(
            &files,
            Retention {
                daily: 7,
                weekly: 4,
            },
        );
        let kept: Vec<&BackupFile> = files.iter().filter(|b| !doomed.contains(&b.name)).collect();
        // 7 days + up to 4 weeks, overlapping in the most recent week(s).
        assert!(kept.len() >= 7 && kept.len() <= 11, "kept {}", kept.len());
        assert!(kept
            .iter()
            .any(|b| b.taken_at == datetime!(2026-12-31 03:00:00)));
        assert!(!kept
            .iter()
            .any(|b| b.taken_at == datetime!(2026-12-31 01:00:00)));
        assert!(kept
            .iter()
            .all(|b| b.taken_at > datetime!(2026-11-25 00:00:00)));
    }

    #[test]
    fn rotates_pre_migration_separately() {
        let files: Vec<BackupFile> = (0..8)
            .map(|i| {
                f(
                    datetime!(2026-12-31 03:00:00) - time::Duration::days(i),
                    Some("pre-migration"),
                )
            })
            .collect();
        assert_eq!(
            to_delete(
                &files,
                Retention {
                    daily: 1,
                    weekly: 0
                }
            )
            .len(),
            3
        );
    }

    #[tokio::test]
    async fn backup_and_restore_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("rankd-test-{}", crate::crypto::random_token(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("rankd.db");
        let db = crate::db::connect(&format!("sqlite://{}", db_path.display()))
            .await
            .unwrap();
        crate::db::MIGRATOR.run(&db).await.unwrap();
        sqlx::query("INSERT INTO settings (key, value) VALUES ('k', 'v')")
            .execute(&db)
            .await
            .unwrap();
        let backups = dir.join("backups");
        let path = backup_now(&db, &backups, None).await.unwrap();
        assert!(path.exists());
        assert_eq!(list(&backups).unwrap().len(), 1);
        db.close().await;

        let restored = dir.join("restored.db");
        restore(&path, &restored).unwrap();
        let db2 = crate::db::connect(&format!("sqlite://{}", restored.display()))
            .await
            .unwrap();
        let v: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'k'")
            .fetch_one(&db2)
            .await
            .unwrap();
        assert_eq!(v, "v");
        db2.close().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
