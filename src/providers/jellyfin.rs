// SPDX-License-Identifier: AGPL-3.0-only
//! Jellyfin client, used for authentication only.
//!
//! Rankd never implements a 2FA plugin's challenge: when Jellyfin asks for a second factor,
//! the caller switches the user to Quick Connect, where Jellyfin handles it.

use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::ProviderError;

/// Largest profile picture accepted from Jellyfin (it is resized server-side first).
const MAX_AVATAR_BYTES: usize = 2 * 1024 * 1024;
/// Requested picture size, in pixels (shown at most at 88 CSS px, so 3x is plenty).
const AVATAR_SIZE: &str = "256";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinIdentity {
    pub id: String,
    pub name: String,
    pub is_admin: bool,
    /// The user's Jellyfin profile picture, read while the sign-in token was still valid.
    pub avatar: AvatarSync,
}

/// Profile picture outcome of a sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvatarSync {
    /// The Jellyfin user has no picture.
    None,
    /// The picture, sniffed and size-checked.
    Image { content_type: String, data: Vec<u8> },
    /// The user has one but it could not be fetched: keep whatever Rankd already has.
    Unavailable,
}

/// Content type of an image from its magic bytes (JPEG, PNG, WebP only; never SVG).
pub fn sniff_image(data: &[u8]) -> Option<&'static str> {
    match data {
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JellyfinError {
    #[error("Jellyfin server unreachable")]
    Unreachable,
    #[error("invalid credentials")]
    InvalidCredentials,
    #[error("a second factor is required")]
    TwoFactorRequired,
    #[error("Quick Connect is disabled on the Jellyfin server")]
    QuickConnectDisabled,
    #[error("Quick Connect request expired")]
    Expired,
    #[error("unexpected Jellyfin response: {0}")]
    Unexpected(String),
}

impl From<reqwest::Error> for JellyfinError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_connect() || e.is_timeout() {
            Self::Unreachable
        } else {
            // Without the URL: Quick Connect puts its secret in the query string.
            Self::Unexpected(e.without_url().to_string())
        }
    }
}

impl From<JellyfinError> for ProviderError {
    fn from(e: JellyfinError) -> Self {
        ProviderError::Decode(e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickConnectStart {
    pub secret: String,
    pub code: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickConnectState {
    Pending,
    Approved,
}

pub struct Jellyfin {
    http: reqwest::Client,
    base: Url,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthResult {
    user: AuthUser,
    access_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthUser {
    id: String,
    name: String,
    policy: Option<Policy>,
    #[serde(default)]
    primary_image_tag: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Policy {
    #[serde(default)]
    is_administrator: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct QcInitiate {
    secret: String,
    code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct QcStatus {
    #[serde(default)]
    authenticated: bool,
}

/// True if the body signals that a second factor is needed (`twoFactorRequired: true` or similar).
fn requires_second_factor(body: &str) -> bool {
    fn walk(v: &Value) -> bool {
        match v {
            Value::Object(map) => map.iter().any(|(k, v)| {
                let k = k.to_ascii_lowercase().replace(['_', '-'], "");
                (k.contains("twofactor") || k.contains("totprequired") || k == "mfarequired")
                    && v.as_bool() == Some(true)
                    || walk(v)
            }),
            _ => false,
        }
    }
    serde_json::from_str::<Value>(body).is_ok_and(|v| walk(&v))
        || body
            .to_ascii_lowercase()
            .contains("twofactorrequired\":true")
}

impl Jellyfin {
    pub fn new(http: reqwest::Client, base: Url) -> Self {
        Self { http, base }
    }

    /// Modern `Authorization: MediaBrowser …` header (no legacy auth).
    fn auth_header(device_id: &str, token: Option<&str>) -> String {
        let clean = |s: &str| s.replace(['"', ','], "");
        let mut h = format!(
            "MediaBrowser Client=\"Rankd\", Device=\"Rankd Web\", DeviceId=\"{}\", Version=\"{}\"",
            clean(device_id),
            env!("CARGO_PKG_VERSION")
        );
        if let Some(t) = token {
            h.push_str(&format!(", Token=\"{}\"", clean(t)));
        }
        h
    }

    fn url(&self, path: &str) -> Result<Url, JellyfinError> {
        self.base
            .join(path)
            .map_err(|e| JellyfinError::Unexpected(e.to_string()))
    }

    fn post(
        &self,
        path: &str,
        device_id: &str,
        token: Option<&str>,
    ) -> Result<reqwest::RequestBuilder, JellyfinError> {
        Ok(self.http.post(self.url(path)?).header(
            reqwest::header::AUTHORIZATION,
            Self::auth_header(device_id, token),
        ))
    }

    /// Exchange an access token for the identity, then revoke the token immediately.
    async fn finish(
        &self,
        res: reqwest::Response,
        device_id: &str,
    ) -> Result<JellyfinIdentity, JellyfinError> {
        let auth: AuthResult = res.json().await.map_err(JellyfinError::from)?;
        let avatar = match &auth.user.primary_image_tag {
            None => AvatarSync::None,
            Some(tag) => {
                match self
                    .fetch_avatar(device_id, &auth.access_token, &auth.user.id, tag)
                    .await
                {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::warn!(error = %e, "cannot fetch Jellyfin profile picture");
                        AvatarSync::Unavailable
                    }
                }
            }
        };
        let identity = JellyfinIdentity {
            id: auth.user.id,
            name: auth.user.name,
            is_admin: auth.user.policy.is_some_and(|p| p.is_administrator),
            avatar,
        };
        if let Err(e) = self.logout(device_id, &auth.access_token).await {
            tracing::warn!(error = %e, "failed to revoke Jellyfin token");
        }
        Ok(identity)
    }

    /// Download the user's primary image, resized by Jellyfin. Uses `/UserImage` (10.9+) and
    /// falls back to the older `/Users/{id}/Images/Primary` route.
    async fn fetch_avatar(
        &self,
        device_id: &str,
        token: &str,
        user_id: &str,
        tag: &str,
    ) -> Result<AvatarSync, JellyfinError> {
        let size = [
            ("maxWidth", AVATAR_SIZE),
            ("maxHeight", AVATAR_SIZE),
            ("quality", "90"),
            ("tag", tag),
        ];
        let mut new_route = self.url("UserImage")?;
        new_route
            .query_pairs_mut()
            .append_pair("userId", user_id)
            .extend_pairs(size);
        let mut old_route = self.url("Users/")?;
        old_route
            .path_segments_mut()
            .map_err(|_| JellyfinError::Unexpected("bad base URL".into()))?
            .pop_if_empty()
            .extend([user_id, "Images", "Primary"]);
        old_route.query_pairs_mut().extend_pairs(size);

        for url in [new_route, old_route] {
            let mut res = self
                .http
                .get(url)
                .header(
                    reqwest::header::AUTHORIZATION,
                    Self::auth_header(device_id, Some(token)),
                )
                .send()
                .await?;
            match res.status().as_u16() {
                200 => {}
                404 => continue,
                s => return Err(JellyfinError::Unexpected(format!("image status {s}"))),
            }
            if res
                .content_length()
                .is_some_and(|n| n > MAX_AVATAR_BYTES as u64)
            {
                return Err(JellyfinError::Unexpected("image too large".into()));
            }
            let mut data = Vec::new();
            while let Some(chunk) = res.chunk().await? {
                if data.len() + chunk.len() > MAX_AVATAR_BYTES {
                    return Err(JellyfinError::Unexpected("image too large".into()));
                }
                data.extend_from_slice(&chunk);
            }
            let Some(content_type) = sniff_image(&data) else {
                return Err(JellyfinError::Unexpected(
                    "not a JPEG/PNG/WebP image".into(),
                ));
            };
            return Ok(AvatarSync::Image {
                content_type: content_type.to_owned(),
                data,
            });
        }
        Ok(AvatarSync::None)
    }

    pub async fn logout(&self, device_id: &str, token: &str) -> Result<(), JellyfinError> {
        self.post("Sessions/Logout", device_id, Some(token))?
            .send()
            .await?;
        Ok(())
    }

    pub async fn authenticate_by_name(
        &self,
        device_id: &str,
        username: &str,
        password: &str,
    ) -> Result<JellyfinIdentity, JellyfinError> {
        let res = self
            .post("Users/AuthenticateByName", device_id, None)?
            .json(&serde_json::json!({ "Username": username, "Pw": password }))
            .send()
            .await?;
        let status = res.status().as_u16();
        match status {
            200 => self.finish(res, device_id).await,
            401 | 403 => {
                let body = res.text().await.unwrap_or_default();
                if requires_second_factor(&body) {
                    Err(JellyfinError::TwoFactorRequired)
                } else {
                    Err(JellyfinError::InvalidCredentials)
                }
            }
            s => {
                let body = res.text().await.unwrap_or_default();
                if requires_second_factor(&body) {
                    Err(JellyfinError::TwoFactorRequired)
                } else {
                    Err(JellyfinError::Unexpected(format!("status {s}")))
                }
            }
        }
    }

    pub async fn quick_connect_initiate(
        &self,
        device_id: &str,
    ) -> Result<QuickConnectStart, JellyfinError> {
        let res = self
            .post("QuickConnect/Initiate", device_id, None)?
            .send()
            .await?;
        match res.status().as_u16() {
            200 => {
                let qc: QcInitiate = res.json().await.map_err(JellyfinError::from)?;
                Ok(QuickConnectStart {
                    secret: qc.secret,
                    code: qc.code,
                })
            }
            401 | 403 | 404 => Err(JellyfinError::QuickConnectDisabled),
            s => Err(JellyfinError::Unexpected(format!("status {s}"))),
        }
    }

    pub async fn quick_connect_status(
        &self,
        device_id: &str,
        secret: &str,
    ) -> Result<QuickConnectState, JellyfinError> {
        let res = self
            .http
            .get(self.url("QuickConnect/Connect")?)
            .query(&[("secret", secret)])
            .header(
                reqwest::header::AUTHORIZATION,
                Self::auth_header(device_id, None),
            )
            .send()
            .await?;
        match res.status().as_u16() {
            200 => {
                let st: QcStatus = res.json().await.map_err(JellyfinError::from)?;
                Ok(if st.authenticated {
                    QuickConnectState::Approved
                } else {
                    QuickConnectState::Pending
                })
            }
            404 => Err(JellyfinError::Expired),
            401 | 403 => Err(JellyfinError::QuickConnectDisabled),
            s => Err(JellyfinError::Unexpected(format!("status {s}"))),
        }
    }

    pub async fn quick_connect_authenticate(
        &self,
        device_id: &str,
        secret: &str,
    ) -> Result<JellyfinIdentity, JellyfinError> {
        let res = self
            .post("Users/AuthenticateWithQuickConnect", device_id, None)?
            .json(&serde_json::json!({ "Secret": secret }))
            .send()
            .await?;
        match res.status().as_u16() {
            200 => self.finish(res, device_id).await,
            400 | 404 => Err(JellyfinError::Expired),
            401 | 403 => Err(JellyfinError::InvalidCredentials),
            s => Err(JellyfinError::Unexpected(format!("status {s}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_second_factor() {
        assert!(requires_second_factor(r#"{"twoFactorRequired":true}"#));
        assert!(requires_second_factor(
            r#"{"Error":{"TwoFactorRequired":true}}"#
        ));
        assert!(!requires_second_factor(r#"{"twoFactorRequired":false}"#));
        assert!(!requires_second_factor("Invalid username or password"));
    }

    #[test]
    fn sniffs_raster_images_only() {
        assert_eq!(sniff_image(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff_image(b"\x89PNG\r\n"), Some("image/png"));
        assert_eq!(sniff_image(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_image(b"<svg xmlns="), None);
        assert_eq!(sniff_image(b""), None);
    }

    #[test]
    fn header_format() {
        let h = Jellyfin::auth_header("abc", Some("tok"));
        assert!(h.starts_with(
            "MediaBrowser Client=\"Rankd\", Device=\"Rankd Web\", DeviceId=\"abc\", Version=\""
        ));
        assert!(h.ends_with(", Token=\"tok\""));
        assert!(!Jellyfin::auth_header("a\"b", None).contains("a\"b"));
    }
}
