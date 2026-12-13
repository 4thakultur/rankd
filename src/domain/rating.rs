// SPDX-License-Identifier: AGPL-3.0-only
//! Letterboxd-style rating: 0.5 to 5 stars in half-star steps, stored as 1..=10.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rating(u8);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("rating must be between 1 and 10 half-stars, got {0}")]
pub struct InvalidRating(pub i64);

impl Rating {
    pub const MIN: u8 = 1;
    pub const MAX: u8 = 10;

    pub fn new(half_stars: i64) -> Result<Self, InvalidRating> {
        u8::try_from(half_stars)
            .ok()
            .filter(|v| (Self::MIN..=Self::MAX).contains(v))
            .map(Self)
            .ok_or(InvalidRating(half_stars))
    }

    pub fn half_stars(self) -> u8 {
        self.0
    }

    pub fn full_stars(self) -> u8 {
        self.0 / 2
    }

    pub fn has_half(self) -> bool {
        self.0 % 2 == 1
    }

    /// Display as text, e.g. "3,5" in French locale style.
    pub fn label(self) -> String {
        if self.has_half() {
            format!("{},5", self.full_stars())
        } else {
            format!("{}", self.full_stars())
        }
    }
}

impl fmt::Display for Rating {
    /// Star glyphs, e.g. "★★★½".
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for _ in 0..self.full_stars() {
            f.write_str("★")?;
        }
        if self.has_half() {
            f.write_str("½")?;
        }
        Ok(())
    }
}

/// Average of ratings, returned in half-star units x10 (e.g. 73 = 3.65 stars) to stay integer.
pub fn average_tenths(ratings: &[Rating]) -> Option<u32> {
    if ratings.is_empty() {
        return None;
    }
    let sum: u32 = ratings.iter().map(|r| u32::from(r.0)).sum();
    let n = ratings.len() as u32;
    // half-stars * 10 / 2 = stars * 10, rounded
    Some((sum * 10 + n) / (2 * n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_one_to_ten() {
        assert!(Rating::new(0).is_err());
        assert!(Rating::new(11).is_err());
        assert!(Rating::new(-1).is_err());
        assert!(Rating::new(300).is_err());
        for v in 1..=10 {
            assert_eq!(Rating::new(v).unwrap().half_stars() as i64, v);
        }
    }

    #[test]
    fn displays_stars() {
        assert_eq!(Rating::new(1).unwrap().to_string(), "½");
        assert_eq!(Rating::new(7).unwrap().to_string(), "★★★½");
        assert_eq!(Rating::new(10).unwrap().to_string(), "★★★★★");
        assert_eq!(Rating::new(7).unwrap().label(), "3,5");
        assert_eq!(Rating::new(8).unwrap().label(), "4");
    }

    #[test]
    fn averages() {
        assert_eq!(average_tenths(&[]), None);
        let r = |v| Rating::new(v).unwrap();
        assert_eq!(average_tenths(&[r(10)]), Some(50));
        assert_eq!(average_tenths(&[r(7), r(8)]), Some(38)); // 3.75 -> 3.8
        assert_eq!(average_tenths(&[r(1), r(2)]), Some(8)); // 0.75 -> 0.8
    }
}
