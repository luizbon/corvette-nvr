//! Secret placeholder interpolation (`${CORVETTE_*}`, `${FRIGATE_*}`) preserving templates on save.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use corvette_security::confine_relative_path;

use crate::{ConfigError, CorvetteConfig};

/// Maximum length of a secret key name.
pub const MAX_SECRET_KEY_LEN: usize = 64;

/// Port trait for resolving named secret placeholders.
pub trait SecretResolver {
    /// Looks up the raw secret value for `key`, returning `None` if absent.
    fn resolve(&self, key: &str) -> Option<String>;
}

/// Deterministic in-memory [`SecretResolver`] backed by a map.
#[derive(Debug, Clone, Default)]
pub struct MapSecretResolver {
    values: BTreeMap<String, String>,
}

impl MapSecretResolver {
    /// Creates a resolver from an existing key/value map.
    #[must_use]
    pub fn new(values: BTreeMap<String, String>) -> Self {
        Self { values }
    }
}

impl SecretResolver for MapSecretResolver {
    fn resolve(&self, key: &str) -> Option<String> {
        self.values.get(key).cloned()
    }
}

/// Environment variable [`SecretResolver`] reading `std::env::var`.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvSecretResolver;

impl SecretResolver for EnvSecretResolver {
    fn resolve(&self, key: &str) -> Option<String> {
        std::env::var(key).ok().filter(|v| !v.is_empty())
    }
}

/// File-backed [`SecretResolver`] reading confined secret files (e.g. `/run/secrets/<KEY>`).
#[derive(Debug, Clone)]
pub struct FileSecretResolver {
    secrets_dir: PathBuf,
}

impl FileSecretResolver {
    /// Creates a file resolver confined to `secrets_dir`.
    #[must_use]
    pub fn new(secrets_dir: impl Into<PathBuf>) -> Self {
        Self {
            secrets_dir: secrets_dir.into(),
        }
    }
}

impl SecretResolver for FileSecretResolver {
    fn resolve(&self, key: &str) -> Option<String> {
        let confined = confine_relative_path(&self.secrets_dir, Path::new(key)).ok()?;
        let raw = crate::read_config_text(confined).ok()?;
        let trimmed = raw.trim_end_matches(['\r', '\n']).to_owned();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }
}

/// Chained [`SecretResolver`] preferring an optional file store before a fallback resolver.
pub struct CompositeSecretResolver<R: SecretResolver> {
    file_resolver: Option<FileSecretResolver>,
    fallback: R,
}

impl<R: SecretResolver> CompositeSecretResolver<R> {
    /// Creates a composite resolver checking `file_resolver` first, then `fallback`.
    #[must_use]
    pub fn new(file_resolver: Option<FileSecretResolver>, fallback: R) -> Self {
        Self {
            file_resolver,
            fallback,
        }
    }
}

impl<R: SecretResolver> SecretResolver for CompositeSecretResolver<R> {
    fn resolve(&self, key: &str) -> Option<String> {
        if let Some(file_res) = &self.file_resolver
            && let Some(val) = file_res.resolve(key)
        {
            return Some(val);
        }
        self.fallback.resolve(key)
    }
}

/// Returns `true` iff `key` is a valid `CORVETTE_*` or `FRIGATE_*` secret identifier.
#[must_use]
pub fn is_allowed_secret_key(key: &str) -> bool {
    let has_prefix = key.starts_with("CORVETTE_") || key.starts_with("FRIGATE_");
    has_prefix
        && key.len() <= MAX_SECRET_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Parsed configuration alongside its original template preserving `${...}` placeholders.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedConfigTemplate {
    /// Original YAML template with `${...}` placeholders intact for safe disk persistence.
    pub template_yaml: String,
    /// Validated runtime configuration with secrets resolved into redacted wrappers.
    pub config: CorvetteConfig,
}

impl CorvetteConfig {
    /// Interpolates `${CORVETTE_*}` / `${FRIGATE_*}` placeholders and validates the resulting config,
    /// retaining the original unexpanded `template_yaml` for safe saving.
    pub fn from_yaml_template(
        template_yaml: &str,
        resolver: &dyn SecretResolver,
    ) -> Result<ResolvedConfigTemplate, ConfigError> {
        let expanded = interpolate_placeholders(template_yaml, resolver)?;
        let config = Self::from_yaml_str(&expanded)?;
        Ok(ResolvedConfigTemplate {
            template_yaml: template_yaml.to_owned(),
            config,
        })
    }
}

fn append(out: &mut String, part: &str) -> Result<(), ConfigError> {
    crate::yaml::check_size(out.len().saturating_add(part.len()))?;
    out.push_str(part);
    Ok(())
}

fn interpolate_placeholders(
    template: &str,
    resolver: &dyn SecretResolver,
) -> Result<String, ConfigError> {
    crate::yaml::check_size(template.len())?;
    let mut out = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find("${") {
        append(&mut out, &rest[..start])?;
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find('}') else {
            return Err(ConfigError::UnresolvedSecret(
                "unclosed '${' placeholder".to_owned(),
            ));
        };
        let key = &after_open[..end];
        if !is_allowed_secret_key(key) {
            return Err(ConfigError::DisallowedSecretKey(key.to_owned()));
        }
        let value = resolver
            .resolve(key)
            .ok_or_else(|| ConfigError::UnresolvedSecret(key.to_owned()))?;
        append(&mut out, &value)?;
        rest = &after_open[end + 1..];
    }

    append(&mut out, rest)?;
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use corvette_domain::CameraId;
    use std::fs;

    // @REQ-CFG-003
    #[test]
    fn interpolates_file_and_map_secrets_while_preserving_template_and_redacting_runtime() {
        let dir = std::env::temp_dir().join(format!("corvette_secrets_{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create secrets dir");
        fs::write(dir.join("FRIGATE_RTSP_PASS"), "file_s3cr3t\n").expect("write secret file");

        let map = BTreeMap::from([
            ("FRIGATE_RTSP_PASS".to_owned(), "env_fallback".to_owned()),
            ("CORVETTE_CAM_HOST".to_owned(), "192.168.1.40".to_owned()),
        ]);
        let resolver = CompositeSecretResolver::new(
            Some(FileSecretResolver::new(&dir)),
            MapSecretResolver::new(map),
        );

        let template = r#"
cameras:
  front_door:
    streams:
      - url: rtsp://admin:${FRIGATE_RTSP_PASS}@${CORVETTE_CAM_HOST}:554/stream1
        roles: [detect, record]
"#;
        let resolved =
            CorvetteConfig::from_yaml_template(template, &resolver).expect("resolves cleanly");
        assert!(resolved.template_yaml.contains("${FRIGATE_RTSP_PASS}"));
        assert!(!resolved.template_yaml.contains("file_s3cr3t"));

        let id = CameraId::new("front_door").expect("valid");
        let cam = resolved
            .config
            .effective_camera_state(&id)
            .expect("camera exists");
        assert_eq!(
            cam.streams[0].url.redacted(),
            "rtsp://***@192.168.1.40:554/stream1"
        );
        assert_eq!(
            cam.streams[0].url.expose_unredacted(),
            "rtsp://admin:file_s3cr3t@192.168.1.40:554/stream1"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    // @REQ-CFG-003
    #[test]
    fn rejects_disallowed_keys_missing_secrets_and_unclosed_placeholders() {
        let resolver = MapSecretResolver::default();
        assert!(matches!(
            CorvetteConfig::from_yaml_template("url: rtsp://${PATH}/s", &resolver),
            Err(ConfigError::DisallowedSecretKey(_))
        ));
        assert!(matches!(
            CorvetteConfig::from_yaml_template("url: rtsp://${FRIGATE_MISSING}/s", &resolver),
            Err(ConfigError::UnresolvedSecret(_))
        ));
        assert!(matches!(
            CorvetteConfig::from_yaml_template("url: rtsp://${FRIGATE_UNCLOSED", &resolver),
            Err(ConfigError::UnresolvedSecret(_))
        ));

        let long_key = format!("CORVETTE_{}", "A".repeat(MAX_SECRET_KEY_LEN));
        assert!(!is_allowed_secret_key(&long_key));
        assert!(is_allowed_secret_key("CORVETTE_A_1"));
        assert!(is_allowed_secret_key("FRIGATE_B_2"));
        assert!(!is_allowed_secret_key("FRIGATE_bad"));

        let env_res = EnvSecretResolver;
        assert!(
            env_res
                .resolve("CORVETTE_DEFINITELY_NOT_SET_XYZ_123")
                .is_none()
        );
        assert!(env_res.resolve("PATH").is_some_and(|v| !v.is_empty()));
    }
}
