// SPDX-License-Identifier: AGPL-3.0-only
//! Pure business types. No HTTP, no database.

pub mod media;
pub mod rating;

pub use media::MediaType;
pub use rating::Rating;
