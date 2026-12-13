// SPDX-License-Identifier: AGPL-3.0-only

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Movies and TV shows share mechanics but stay distinct everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    Movie,
    Tv,
}

impl MediaType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Tv => "tv",
        }
    }
}

impl fmt::Display for MediaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("unknown media type {0:?}")]
pub struct UnknownMediaType(pub String);

impl FromStr for MediaType {
    type Err = UnknownMediaType;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "movie" => Ok(Self::Movie),
            "tv" => Ok(Self::Tv),
            other => Err(UnknownMediaType(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Genre {
    pub id: i64,
    pub name: String,
}

/// TMDB statuses of titles that haven't come out yet (movies and shows).
const PRE_RELEASE_STATUSES: [&str; 5] = [
    "Rumored",
    "Planned",
    "In Production",
    "Post Production",
    "Pilot",
];

/// Whether a title is out, from its known dates (`YYYY-MM-DD`: first release / first air
/// date, regional theatrical and digital releases) and its TMDB status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Released,
    /// Not out yet; carries the earliest announced date, if any.
    Upcoming(Option<time::Date>),
}

impl Availability {
    pub fn of(dates: &[Option<&str>], status: Option<&str>, today: time::Date) -> Self {
        let known: Vec<time::Date> = dates
            .iter()
            .flatten()
            .filter_map(|d| crate::util::parse_date(d))
            .collect();
        if known.iter().any(|d| *d <= today) {
            return Self::Released;
        }
        let next = known.into_iter().min();
        // Only block what we know is upcoming: an unknown status with no date stays ratable.
        if next.is_some() || status.is_some_and(|s| PRE_RELEASE_STATUSES.contains(&s)) {
            Self::Upcoming(next)
        } else {
            Self::Released
        }
    }

    pub fn is_released(self) -> bool {
        self == Self::Released
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn availability() {
        let today = date!(2026 - 12 - 13);
        let of = |d: &[Option<&str>], s: Option<&str>| Availability::of(d, s, today);
        assert!(of(&[Some("1995-12-15")], Some("Released")).is_released());
        assert!(of(&[Some("2026-12-13")], None).is_released(), "out today");
        // A festival premiere counts, even if the regional release is later.
        assert!(of(&[Some("2026-09-01"), Some("2027-02-01")], None).is_released());
        assert_eq!(
            of(
                &[Some("2027-05-01"), Some("2027-03-10"), None],
                Some("Released")
            ),
            Availability::Upcoming(Some(date!(2027 - 03 - 10)))
        );
        assert_eq!(
            of(&[None], Some("In Production")),
            Availability::Upcoming(None)
        );
        assert!(of(&[None], None).is_released(), "unknown is not blocked");
        assert!(of(&[Some("not a date")], Some("Ended")).is_released());
    }

    #[test]
    fn round_trips() {
        for t in [MediaType::Movie, MediaType::Tv] {
            assert_eq!(t.as_str().parse::<MediaType>().unwrap(), t);
        }
        assert!("show".parse::<MediaType>().is_err());
    }
}
