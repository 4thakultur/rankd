// SPDX-License-Identifier: AGPL-3.0-only
//! Internal scheduled jobs (no external cron).

pub mod backup;
pub mod image_cache;

use std::time::Duration;

use crate::state::AppState;

/// Interval between scheduled backups, from `BACKUP_SCHEDULE`.
pub fn backup_interval(schedule: &str) -> Option<Duration> {
    match schedule.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "disabled" => None,
        "hourly" => Some(Duration::from_secs(3600)),
        "weekly" => Some(Duration::from_secs(7 * 24 * 3600)),
        "daily" | "" => Some(Duration::from_secs(24 * 3600)),
        other => match other.strip_suffix('h').and_then(|n| n.parse::<u64>().ok()) {
            Some(h) if h > 0 => Some(Duration::from_secs(h * 3600)),
            _ => {
                tracing::warn!(schedule = other, "unknown BACKUP_SCHEDULE, using daily");
                Some(Duration::from_secs(24 * 3600))
            }
        },
    }
}

pub fn spawn_all(state: AppState) {
    // Housekeeping: expired sessions, pre-auth tokens, stale cache.
    let s = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            match crate::auth::session::purge_expired(&s.db).await {
                Ok(n) if n > 0 => tracing::debug!(n, "purged expired sessions"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "session purge failed"),
            }
            if let Err(e) = crate::cache::ApiCache::new(s.db.clone())
                .purge(30 * 24 * 3600)
                .await
            {
                tracing::warn!(error = %e, "cache purge failed");
            }
            let (dir, max) = (s.cfg.image_cache_dir(), s.cfg.image_cache_max_bytes);
            match tokio::task::spawn_blocking(move || image_cache::enforce_cap(&dir, max)).await {
                Ok(Ok(n)) if n > 0 => tracing::info!(n, "evicted cached images"),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!(error = %e, "image cache eviction failed"),
                Err(e) => tracing::warn!(error = %e, "image cache eviction panicked"),
            }
        }
    });

    // Scheduled backups. Checks every 10 minutes whether the newest scheduled backup is too old,
    // which survives restarts without drifting.
    let Some(interval) = backup_interval(&state.cfg.backup_schedule) else {
        tracing::info!("scheduled backups disabled");
        return;
    };
    let policy = match backup::Retention::parse(&state.cfg.backup_retention) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(error = %e, "invalid BACKUP_RETENTION, scheduled backups disabled");
            return;
        }
    };
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(600));
        loop {
            tick.tick().await;
            let dir = state.cfg.backup_dir.clone();
            let newest = backup::list(&dir)
                .ok()
                .and_then(|l| l.into_iter().find(|b| b.label.is_none()))
                .map(|b| b.taken_at.assume_utc());
            let due = newest.is_none_or(|t| {
                (time::OffsetDateTime::now_utc() - t).whole_seconds() >= interval.as_secs() as i64
            });
            if !due {
                continue;
            }
            match backup::backup_now(&state.db, &dir, None).await {
                Ok(p) => tracing::info!(path = %p.display(), "scheduled backup written"),
                Err(e) => tracing::error!(error = %e, "scheduled backup failed"),
            }
            if let Err(e) = backup::rotate(&dir, policy) {
                tracing::warn!(error = %e, "backup rotation failed");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules() {
        assert_eq!(backup_interval("daily"), Some(Duration::from_secs(86400)));
        assert_eq!(backup_interval("6h"), Some(Duration::from_secs(21600)));
        assert_eq!(backup_interval("off"), None);
    }
}
