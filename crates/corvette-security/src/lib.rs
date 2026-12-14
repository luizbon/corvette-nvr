//! Zero-trust credential protection, path confinement, SSRF guards, and URL redaction.

pub mod path_guard;
pub mod ssrf;

use std::borrow::Cow;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub use path_guard::confine_relative_path;
pub use ssrf::{SsrfPolicy, validate_ip, validate_outbound_host};

/// Errors produced when validating or parsing security-sensitive inputs.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SecurityError {
    /// Secret value was empty when a non-empty secret was required.
    #[error("secret value must not be empty")]
    EmptySecret,
    /// URL failed structural or safety validation.
    #[error("invalid url: {0}")]
    InvalidUrl(String),
    /// Relative path escaped or attempted traversal outside the confined root.
    #[error("path traversal rejected: {0}")]
    PathTraversal(String),
    /// Outbound host or IP address was blocked by the SSRF policy.
    #[error("outbound target blocked by SSRF policy: {0}")]
    SsrfBlocked(String),
}

/// Secret string wrapper that zeroises memory on drop and redacts all formatting.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wraps a non-empty secret string.
    pub fn new(raw: impl Into<String>) -> Result<Self, SecurityError> {
        let value = raw.into();
        if value.is_empty() {
            return Err(SecurityError::EmptySecret);
        }
        Ok(Self(value))
    }

    /// Exposes the raw secret strictly at the point of consumption.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Serialize for SecretValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("[REDACTED]")
    }
}

impl<'de> Deserialize<'de> for SecretValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for SecretValue {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("SecretValue")
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "writeOnly": true,
            "description": "Secret credential value redacted in all logs and responses"
        })
    }
}

/// Stream or service URL that masks embedded credentials in `Debug`, `Display`, and serialization.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct RedactedUrl {
    raw: String,
    redacted: String,
}

impl RedactedUrl {
    /// Parses and validates a URL (`scheme://[user[:password]@]host[:port][/path]`).
    pub fn parse(input: &str) -> Result<Self, SecurityError> {
        validate_url_chars(input)?;
        let (scheme, rest) = split_scheme(input)?;
        let redacted = build_redacted_url(scheme, rest)?;
        Ok(Self {
            raw: input.to_owned(),
            redacted,
        })
    }

    /// Returns the credential-free URL safe for logs, UI responses, and diagnostics.
    #[must_use]
    pub fn redacted(&self) -> &str {
        &self.redacted
    }

    /// Exposes the full unredacted URL strictly for network connection establishment.
    #[must_use]
    pub fn expose_unredacted(&self) -> &str {
        &self.raw
    }
}

fn validate_url_chars(input: &str) -> Result<(), SecurityError> {
    if input.is_empty() {
        return Err(SecurityError::InvalidUrl(
            "url must not be empty".to_owned(),
        ));
    }
    if input.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        return Err(SecurityError::InvalidUrl(
            "url must not contain spaces or control characters".to_owned(),
        ));
    }
    Ok(())
}

fn split_scheme(input: &str) -> Result<(&str, &str), SecurityError> {
    let Some((scheme, rest)) = input.split_once("://") else {
        return Err(SecurityError::InvalidUrl(
            "url must include 'scheme://'".to_owned(),
        ));
    };
    if scheme.is_empty() || !scheme.bytes().all(is_scheme_byte) {
        return Err(SecurityError::InvalidUrl("invalid url scheme".to_owned()));
    }
    Ok((scheme, rest))
}

fn is_scheme_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')
}

fn build_redacted_url(scheme: &str, rest: &str) -> Result<String, SecurityError> {
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(authority_end);
    if authority.is_empty() {
        return Err(SecurityError::InvalidUrl(
            "url host must not be empty".to_owned(),
        ));
    }
    match authority.rsplit_once('@') {
        Some((_, "")) => Err(SecurityError::InvalidUrl(
            "url host after '@' must not be empty".to_owned(),
        )),
        Some((_, host_part)) => Ok(format!("{scheme}://***@{host_part}{suffix}")),
        None => Ok(format!("{scheme}://{authority}{suffix}")),
    }
}

impl fmt::Debug for RedactedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted)
    }
}

impl fmt::Display for RedactedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted)
    }
}

impl Serialize for RedactedUrl {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.redacted)
    }
}

impl<'de> Deserialize<'de> for RedactedUrl {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for RedactedUrl {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("RedactedUrl")
    }

    fn json_schema(_gen: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "format": "uri",
            "description": "Stream or service URL whose embedded credentials are automatically redacted"
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-SEC-005
    #[test]
    fn secret_value_redacts_display_debug_serde_and_zeroizes() {
        assert_eq!(SecretValue::new(""), Err(SecurityError::EmptySecret));

        let mut secret = SecretValue::new("super-secret-token").expect("non-empty secret");
        assert_eq!(secret.expose_secret(), "super-secret-token");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");

        secret.zeroize();
        assert_eq!(secret.expose_secret(), "");

        assert_eq!(SecretValue::schema_name(), "SecretValue");
        assert_eq!(RedactedUrl::schema_name(), "RedactedUrl");
        let sv_schema = schemars::schema_for!(SecretValue);
        assert_eq!(
            sv_schema
                .as_object()
                .and_then(|m| m.get("type"))
                .and_then(|v| v.as_str()),
            Some("string")
        );
        let ru_schema = schemars::schema_for!(RedactedUrl);
        assert_eq!(
            ru_schema
                .as_object()
                .and_then(|m| m.get("type"))
                .and_then(|v| v.as_str()),
            Some("string")
        );
    }

    // @REQ-SEC-005
    #[test]
    fn redacted_url_masks_credentials_and_preserves_host_and_path() {
        let with_user_pass =
            RedactedUrl::parse("rtsp://admin:s3cr3t@192.168.1.50:554/stream1").expect("valid");
        assert_eq!(
            with_user_pass.redacted(),
            "rtsp://***@192.168.1.50:554/stream1"
        );
        assert_eq!(
            format!("{with_user_pass}"),
            "rtsp://***@192.168.1.50:554/stream1"
        );
        assert_eq!(
            format!("{with_user_pass:?}"),
            "rtsp://***@192.168.1.50:554/stream1"
        );
        assert!(!format!("{with_user_pass:?}").contains("s3cr3t"));
        assert_eq!(
            with_user_pass.expose_unredacted(),
            "rtsp://admin:s3cr3t@192.168.1.50:554/stream1"
        );

        let token_only = RedactedUrl::parse("rtsps://tok@cam.local/live").expect("valid");
        assert_eq!(token_only.redacted(), "rtsps://***@cam.local/live");

        let no_creds = RedactedUrl::parse("http+unix://[::1]:8080/cam").expect("valid");
        assert_eq!(no_creds.redacted(), "http+unix://[::1]:8080/cam");
    }

    // @REQ-SEC-005
    #[test]
    fn redacted_url_rejects_malformed_inputs() {
        assert!(RedactedUrl::parse("").is_err());
        assert!(RedactedUrl::parse("rtsp://cam 1/stream").is_err());
        assert!(RedactedUrl::parse("rtsp://cam\n1/stream").is_err());
        assert!(RedactedUrl::parse("no-scheme.local/stream").is_err());
        assert!(RedactedUrl::parse("://cam.local").is_err());
        assert!(RedactedUrl::parse("bad_scheme://cam.local").is_err());
        assert!(RedactedUrl::parse("rtsp:///path").is_err());
        assert!(RedactedUrl::parse("rtsp://user:pass@/path").is_err());
    }
}
