// SPDX-License-Identifier: AGPL-3.0-only
//! Database access: pool setup, migrations and repositories.

pub mod audit;
pub mod avatars;
pub mod diary;
pub mod invitations;
pub mod lists;
pub mod media;
pub mod settings;
pub mod social;
pub mod users;
pub mod watchlists;

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

pub async fn connect(url: &str) -> Result<SqlitePool, sqlx::Error> {
    let opts = SqliteConnectOptions::from_str(url)?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let file = opts.get_filename().to_owned();
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(opts)
        .await?;
    // The database holds password hashes and encrypted secrets: owner-only on disk.
    if file.as_os_str() != ":memory:" {
        let mut wal = file.clone().into_os_string();
        wal.push("-wal");
        let mut shm = file.clone().into_os_string();
        shm.push("-shm");
        for p in [file, wal.into(), shm.into()] {
            crate::util::restrict_permissions(&p);
        }
    }
    Ok(pool)
}

/// Number of migrations not yet applied (0 on a brand-new database is reported as 0 too,
/// since there is nothing to back up).
pub async fn pending_migrations(db: &SqlitePool) -> Result<usize, sqlx::Error> {
    let has_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(db)
    .await?;
    if has_table == 0 {
        return Ok(0);
    }
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success = 1")
            .fetch_all(db)
            .await?;
    Ok(MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration() && !applied.contains(&m.version))
        .count())
}

/// Apply migrations, taking a backup first if the database already holds data.
pub async fn migrate(db: &SqlitePool, backup_dir: &Path) -> Result<(), MigrateError> {
    if pending_migrations(db).await? > 0 {
        tracing::info!("pending migrations found, backing up the database first");
        let path = crate::jobs::backup::backup_now(db, backup_dir, Some("pre-migration")).await?;
        tracing::info!(path = %path.display(), "pre-migration backup written");
    }
    MIGRATOR.run(db).await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error(transparent)]
    Backup(#[from] crate::jobs::backup::BackupError),
}

#[cfg(test)]
pub async fn test_pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::from_str("sqlite::memory:")
                .unwrap()
                .foreign_keys(true),
        )
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();
    pool
}
