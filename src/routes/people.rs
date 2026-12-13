// SPDX-License-Identifier: AGPL-3.0-only
//! Person pages (actors, directors, creators): photo, short bio and filmography.

use std::collections::{HashMap, HashSet};

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;

use crate::auth::session::{AuthUser, Session};
use crate::db::media as repo;
use crate::domain::{MediaType, Rating};
use crate::error::{AppError, AppResult};
use crate::i18n;
use crate::providers::{CreditRole, PersonCredit, PersonDetails, ProviderError};
use crate::state::AppState;
use crate::templates_filters::filters;
use crate::util::{human_date, parse_date, today};
use crate::web::{render, Ctx};

/// Shown before "Lire la suite".
const BIO_EXCERPT: usize = 280;
const KNOWN_FOR: usize = 10;

pub struct Card {
    pub media_type: &'static str,
    pub tmdb_id: i64,
    pub title: String,
    pub year: Option<i64>,
    pub poster_path: Option<String>,
    pub detail: String,
    pub stars: String,
    pub seen: bool,
}

pub struct Group {
    pub title_key: &'static str,
    pub cards: Vec<Card>,
}

#[derive(Template)]
#[template(path = "person.html")]
struct PersonPage {
    ctx: Ctx,
    p: PersonDetails,
    kind: &'static str,
    movie_count: usize,
    tv_count: usize,
    life: Vec<String>,
    bio_excerpt: String,
    bio_rest: Option<String>,
    known_for: Vec<Card>,
    groups: Vec<Group>,
    seen_label: String,
}

#[derive(Deserialize, Default)]
pub struct PersonQuery {
    kind: Option<String>,
}

pub async fn person(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    s: Session,
    Path(id): Path<i64>,
    Query(q): Query<PersonQuery>,
) -> AppResult<Response> {
    let p = state.metadata.person(id).await.map_err(|e| match e {
        ProviderError::NotFound => AppError::NotFound,
        other => AppError::Provider(other),
    })?;
    let count = |k: MediaType| {
        p.credits
            .iter()
            .filter(|c| c.media_type == k)
            .map(|c| c.tmdb_id)
            .collect::<HashSet<_>>()
            .len()
    };
    let (movie_count, tv_count) = (count(MediaType::Movie), count(MediaType::Tv));
    // Default to movies unless the person mostly works in TV.
    let kind = match q.kind.as_deref().and_then(|k| k.parse().ok()) {
        Some(k) => k,
        None if tv_count > movie_count => MediaType::Tv,
        None => MediaType::Movie,
    };

    let marks: HashMap<(String, i64), Option<i64>> = repo::seen_marks(&state.db, user.id)
        .await?
        .into_iter()
        .map(|m| ((m.media_type, m.tmdb_id), m.rating))
        .collect();
    let card = |c: &PersonCredit| {
        let mark = marks.get(&(c.media_type.as_str().to_owned(), c.tmdb_id));
        Card {
            media_type: c.media_type.as_str(),
            tmdb_id: c.tmdb_id,
            title: c.title.clone(),
            year: c.year,
            poster_path: c.poster_path.clone(),
            detail: credit_detail(c),
            stars: mark
                .copied()
                .flatten()
                .and_then(|r| Rating::new(r).ok())
                .map(|r| r.to_string())
                .unwrap_or_default(),
            seen: mark.is_some(),
        }
    };

    let mut credits: Vec<&PersonCredit> =
        p.credits.iter().filter(|c| c.media_type == kind).collect();
    // Newest first; undated titles (announced, in production) on top.
    credits.sort_by(|a, b| match (&a.date, &b.date) {
        (None, None) => b.popularity.total_cmp(&a.popularity),
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (Some(x), Some(y)) => y.cmp(x),
    });

    // The person's main craft first (an actor's roles, a director's films).
    let main = p.known_for_department.as_deref().unwrap_or("Acting");
    let mut roles = CreditRole::ALL.to_vec();
    roles.sort_by_key(|r| r.department() != main);
    let groups = roles
        .into_iter()
        .map(|role| Group {
            title_key: role_key(role),
            cards: credits
                .iter()
                .filter(|c| c.role == role)
                .map(|c| card(c))
                .collect(),
        })
        .filter(|g| !g.cards.is_empty())
        .collect();

    let mut by_votes = credits.clone();
    by_votes.sort_by_key(|c| std::cmp::Reverse(c.vote_count));
    let mut shown = HashSet::new();
    let known_for: Vec<Card> = by_votes
        .into_iter()
        .filter(|c| c.poster_path.is_some() && shown.insert(c.tmdb_id))
        .take(KNOWN_FOR)
        .map(card)
        .collect();

    let titles: HashSet<i64> = credits.iter().map(|c| c.tmdb_id).collect();
    let seen = titles
        .iter()
        .filter(|id| marks.contains_key(&(kind.as_str().to_owned(), **id)))
        .count();
    let seen_label = if seen == 0 {
        String::new()
    } else {
        i18n::tf(
            "person.seen_count",
            &[
                ("seen", &seen.to_string()),
                ("total", &titles.len().to_string()),
            ],
        )
    };

    let (bio_excerpt, bio_rest) = split_bio(p.biography.as_deref().unwrap_or_default());
    render(&PersonPage {
        ctx: Ctx::new(&s, &state.cfg.source_url, "search"),
        kind: kind.as_str(),
        movie_count,
        tv_count,
        life: life_lines(&p),
        bio_excerpt,
        bio_rest,
        // Small lists read better as one grid than as a row plus the same titles again.
        known_for: if titles.len() > KNOWN_FOR {
            known_for
        } else {
            vec![]
        },
        groups,
        seen_label,
        p,
    })
}

fn role_key(role: CreditRole) -> &'static str {
    match role {
        CreditRole::Acting => "person.acting",
        CreditRole::Directing => "person.directing",
        CreditRole::Creator => "person.creator",
        CreditRole::Writing => "person.writing",
    }
}

/// "Vincent Hanna", "Hero · 24 épisodes", "Scénario".
fn credit_detail(c: &PersonCredit) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(d) = &c.detail {
        let d = match d.as_str() {
            "Screenplay" => i18n::t("person.job.screenplay").to_owned(),
            "Writer" => i18n::t("person.job.writer").to_owned(),
            "Story" => i18n::t("person.job.story").to_owned(),
            "Teleplay" => i18n::t("person.job.teleplay").to_owned(),
            other => other.to_owned(),
        };
        parts.push(d);
    }
    if c.media_type == MediaType::Tv {
        if let Some(n) = c.episode_count {
            let key = if n == 1 {
                "person.episode"
            } else {
                "person.episodes"
            };
            parts.push(i18n::tf(key, &[("n", &n.to_string())]));
        }
    }
    parts.join(" · ")
}

/// Birth and death lines, with the age.
fn life_lines(p: &PersonDetails) -> Vec<String> {
    let born = p.birthday.as_deref().and_then(parse_date);
    let died = p.deathday.as_deref().and_then(parse_date);
    let mut lines = Vec::new();
    if let Some(b) = born {
        let mut line = i18n::tf("person.born", &[("date", &human_date(b))]);
        if died.is_none() {
            line.push_str(&format!(" ({})", age_label(b, today())));
        }
        if let Some(place) = &p.place_of_birth {
            line.push_str(" · ");
            line.push_str(place);
        }
        lines.push(line);
    }
    if let Some(d) = died {
        let mut line = i18n::tf("person.died", &[("date", &human_date(d))]);
        if let Some(b) = born {
            line.push_str(&format!(" ({})", age_label(b, d)));
        }
        lines.push(line);
    }
    lines
}

fn age_label(born: time::Date, at: time::Date) -> String {
    i18n::tf("person.age", &[("n", &age(born, at).to_string())])
}

fn age(born: time::Date, at: time::Date) -> i32 {
    let mut years = at.year() - born.year();
    if (at.month() as u8, at.day()) < (born.month() as u8, born.day()) {
        years -= 1;
    }
    years
}

/// Split a biography into a short excerpt (ending on a sentence) and the rest.
fn split_bio(bio: &str) -> (String, Option<String>) {
    let bio = bio.trim();
    if bio.chars().count() <= BIO_EXCERPT + 80 {
        return (bio.to_owned(), None);
    }
    let start = bio
        .char_indices()
        .nth(BIO_EXCERPT / 2)
        .map_or(bio.len(), |(i, _)| i);
    let limit = bio
        .char_indices()
        .nth(BIO_EXCERPT)
        .map_or(bio.len(), |(i, _)| i);
    // The last sentence end (or paragraph break) inside the excerpt window.
    let cut = bio[start..limit]
        .rmatch_indices(['.', '!', '?', '\n'])
        .map(|(i, m)| start + i + m.len())
        .next()
        .or_else(|| bio[..limit].rfind(' '))
        .unwrap_or(limit);
    let (head, tail) = bio.split_at(cut);
    let tail = tail.trim();
    if tail.is_empty() {
        (head.trim().to_owned(), None)
    } else {
        (head.trim().to_owned(), Some(tail.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn ages() {
        assert_eq!(age(date!(1940 - 04 - 25), date!(2026 - 04 - 24)), 85);
        assert_eq!(age(date!(1940 - 04 - 25), date!(2026 - 04 - 25)), 86);
    }

    #[test]
    fn bio_split_on_sentence() {
        let short = "Short bio.";
        assert_eq!(split_bio(short), (short.to_owned(), None));
        let sentence = "Une phrase assez longue pour remplir l’extrait de la biographie. ";
        let long = sentence.repeat(12);
        let (head, rest) = split_bio(&long);
        assert!(head.ends_with('.'));
        assert!(head.chars().count() <= BIO_EXCERPT);
        assert!(rest.is_some());
        assert_eq!(
            format!("{head} {}", rest.unwrap_or_default()),
            long.trim(),
            "nothing is lost"
        );
    }
}
