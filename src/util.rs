// SPDX-License-Identifier: AGPL-3.0-only

use time::{Date, OffsetDateTime};

/// Current unix time in seconds.
pub fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

pub fn today() -> Date {
    OffsetDateTime::now_utc().date()
}

pub fn parse_date(s: &str) -> Option<Date> {
    let fmt = time::macros::format_description!("[year]-[month]-[day]");
    Date::parse(s.get(..10)?, &fmt).ok()
}

pub fn format_date(d: Date) -> String {
    let fmt = time::macros::format_description!("[year]-[month]-[day]");
    d.format(&fmt).unwrap_or_default()
}

/// French long date, e.g. "12 déc. 2026".
pub fn human_date(d: Date) -> String {
    const MONTHS: [&str; 12] = [
        "janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.",
        "déc.",
    ];
    format!(
        "{} {} {}",
        d.day(),
        MONTHS[usize::from(u8::from(d.month())) - 1],
        d.year()
    )
}

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// Relative time in French, e.g. "il y a 3 h".
pub fn ago(ts: i64) -> String {
    let d = (now() - ts).max(0);
    match d {
        0..60 => "à l’instant".to_owned(),
        60..3600 => format!("il y a {} min", d / 60),
        3600..86400 => format!("il y a {} h", d / 3600),
        86400..604800 => format!("il y a {} j", d / 86400),
        _ => OffsetDateTime::from_unix_timestamp(ts)
            .map(|t| human_date(t.date()))
            .unwrap_or_default(),
    }
}

/// `target` if it is a same-origin path (`/x`), otherwise `fallback`. Rejects scheme-relative
/// URLs (`//host`), backslashes (browsers read `/\host` as `//host`) and control characters.
pub fn local_redirect(target: &str, fallback: &str) -> String {
    let ok = target.starts_with('/')
        && !target.starts_with("//")
        && !target.contains('\\')
        && !target.chars().any(char::is_control);
    if ok { target } else { fallback }.to_owned()
}

/// Create (truncate) a file readable and writable by its owner only (0600 on Unix).
pub fn create_private_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(path)?;
    restrict_permissions(path);
    Ok(file)
}

/// Best effort: make an existing file owner-only (0600 on Unix).
pub fn restrict_permissions(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %path.display(), error = %e, "cannot restrict file permissions");
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_redirects_only() {
        assert_eq!(local_redirect("/lists/3", "/"), "/lists/3");
        assert_eq!(local_redirect("//evil.com", "/"), "/");
        assert_eq!(local_redirect("/\\evil.com", "/"), "/");
        assert_eq!(local_redirect("https://evil.com", "/"), "/");
        assert_eq!(local_redirect("/a\tb", "/"), "/");
        assert_eq!(local_redirect("", "/x"), "/x");
    }

    use time::macros::date;

    #[test]
    fn dates() {
        assert_eq!(parse_date("2026-12-12"), Some(date!(2026 - 12 - 12)));
        assert_eq!(
            parse_date("2026-12-12T10:00:00Z"),
            Some(date!(2026 - 12 - 12))
        );
        assert_eq!(parse_date("nope"), None);
        assert_eq!(human_date(date!(2026 - 12 - 01)), "1 déc. 2026");
        assert_eq!(format_date(date!(2026 - 01 - 05)), "2026-01-05");
    }

    #[test]
    fn escapes() {
        assert_eq!(
            escape_html("<a href='x'>&</a>"),
            "&lt;a href=&#x27;x&#x27;&gt;&amp;&lt;/a&gt;"
        );
    }
}
