// SPDX-License-Identifier: AGPL-3.0-only
//! UI strings behind i18n keys. French only for now; add a locale file to translate.

use std::collections::HashMap;
use std::sync::LazyLock;

static FR: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/fr.json")).unwrap_or_else(|e| {
        tracing::error!(error = %e, "invalid locales/fr.json");
        HashMap::new()
    })
});

/// Look up a key. Missing keys render as the key itself, so they are easy to spot.
pub fn t(key: &str) -> &str {
    match FR.get(key) {
        Some(v) => v.as_str(),
        None => {
            tracing::warn!(key, "missing i18n key");
            key
        }
    }
}

/// Look up a key and substitute `{name}` placeholders.
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    let mut s = t(key).to_owned();
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_file_is_valid() {
        assert!(!FR.is_empty(), "locales/fr.json failed to parse");
        assert_eq!(t("nav.home"), "Accueil");
        assert_eq!(
            tf("discover.because", &[("title", "Heat")]),
            "Parce que vous avez aimé Heat"
        );
    }

    /// Every `"key"|t` in templates and every `t("key")` / `"x.y"` key-like literal in Rust
    /// sources must exist in the French locale.
    #[test]
    fn all_used_keys_exist() {
        let mut missing = vec![];
        let tpl = regex_lite_find(&["templates"], &["\"", "\"|t"]);
        let rs = regex_lite_find(&["src"], &["t(\"", "\")"]);
        // Keys passed around as constants (e.g. `Some("auth.error.invalid")`).
        const NAMESPACES: &[&str] = &[
            "about",
            "admin",
            "auth",
            "common",
            "diary",
            "discover",
            "error",
            "feed",
            "home",
            "jellyfin",
            "lists",
            "members",
            "nav",
            "profile",
            "search",
            "settings",
            "setup",
            "title",
            "watchlists",
        ];
        let consts = regex_lite_find(&["src"], &["\"", "\""])
            .into_iter()
            .filter(|k| NAMESPACES.iter().any(|ns| k.starts_with(&format!("{ns}."))))
            .filter(|k| !k.ends_with(".html"));
        let tpl = tpl.into_iter().filter(|k| !k.ends_with(".html"));
        for k in tpl.chain(rs).chain(consts) {
            if !FR.contains_key(&k) {
                missing.push(k);
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "missing i18n keys: {missing:?}");
    }

    /// Find substrings between `open` and `close` in every file under `dirs`.
    fn regex_lite_find(dirs: &[&str], delims: &[&str; 2]) -> Vec<String> {
        fn walk(p: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            if let Ok(rd) = std::fs::read_dir(p) {
                for e in rd.flatten() {
                    let path = e.path();
                    if path.is_dir() {
                        walk(&path, out);
                    } else {
                        out.push(path);
                    }
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = vec![];
        for d in dirs {
            walk(&root.join(d), &mut files);
        }
        let mut keys = vec![];
        for f in files {
            let Ok(text) = std::fs::read_to_string(&f) else {
                continue;
            };
            for (i, _) in text.match_indices(delims[1]) {
                let before = &text[..i];
                if let Some(start) = before.rfind(delims[0]) {
                    // `t("` must be the function `t`, not e.g. `get("`.
                    let word_delim = delims[0].starts_with(|c: char| c.is_ascii_alphanumeric());
                    if word_delim
                        && before[..start]
                            .ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                    {
                        continue;
                    }
                    let k = &before[start + delims[0].len()..];
                    if !k.is_empty()
                        && k.contains('.')
                        && k.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_'
                        })
                    {
                        keys.push(k.to_owned());
                    }
                }
            }
        }
        keys
    }
}
