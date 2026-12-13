// SPDX-License-Identifier: AGPL-3.0-only
//! Custom askama filters, available in every template as `filters::…`.

pub mod filters {
    use askama::{Result, Values};

    /// `{{ "nav.home"|t }}` — translate an i18n key.
    #[askama::filter_fn]
    pub fn t<T: std::fmt::Display>(key: T, _: &dyn Values) -> Result<String> {
        Ok(crate::i18n::t(&key.to_string()).to_owned())
    }

    /// `{{ path|img("w342") }}` — local proxy URL for a TMDB image path (`/abc.jpg`).
    #[askama::filter_fn]
    pub fn img<T: std::fmt::Display>(path: T, _: &dyn Values, size: &str) -> Result<String> {
        let p = path.to_string();
        Ok(format!("/media/{size}/{}", p.trim_start_matches('/')))
    }
}
