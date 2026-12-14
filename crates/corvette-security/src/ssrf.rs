//! Outbound Server-Side Request Forgery (SSRF) host and IP policy enforcement.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::SecurityError;

/// Policy governing permitted outbound IP address classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SsrfPolicy {
    /// Whether RFC1918 / ULA private LAN addresses are permitted (e.g. local cameras/Ollama).
    pub allow_private_lan: bool,
    /// Whether loopback (`127.0.0.0/8`, `::1`) is permitted.
    pub allow_loopback: bool,
}

impl SsrfPolicy {
    /// Strict policy allowing only globally routable public IP addresses.
    #[must_use]
    pub const fn strict_public() -> Self {
        Self {
            allow_private_lan: false,
            allow_loopback: false,
        }
    }

    /// Camera/LAN policy allowing private RFC1918/ULA addresses while still blocking metadata/loopback.
    #[must_use]
    pub const fn lan_camera() -> Self {
        Self {
            allow_private_lan: true,
            allow_loopback: false,
        }
    }
}

/// Validates an [`IpAddr`] against [`SsrfPolicy`], always blocking cloud metadata and link-local ranges.
pub fn validate_ip(ip: IpAddr, policy: SsrfPolicy) -> Result<(), SecurityError> {
    match ip {
        IpAddr::V4(v4) => validate_ipv4(v4, policy),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return validate_ipv4(mapped, policy);
            }
            validate_ipv6(v6, policy)
        }
    }
}

fn validate_ipv4(v4: Ipv4Addr, policy: SsrfPolicy) -> Result<(), SecurityError> {
    if v4.is_unspecified() || v4.is_link_local() || v4.is_multicast() || v4.is_broadcast() {
        return Err(SecurityError::SsrfBlocked(format!(
            "ip {v4} is in a permanently blocked range"
        )));
    }
    if v4.is_loopback() && !policy.allow_loopback {
        return Err(SecurityError::SsrfBlocked(format!(
            "loopback ip {v4} is blocked"
        )));
    }
    if v4.is_private() && !policy.allow_private_lan {
        return Err(SecurityError::SsrfBlocked(format!(
            "private LAN ip {v4} is blocked"
        )));
    }
    Ok(())
}

fn validate_ipv6(v6: Ipv6Addr, policy: SsrfPolicy) -> Result<(), SecurityError> {
    if v6.is_unspecified() || v6.is_multicast() || v6.is_unicast_link_local() {
        return Err(SecurityError::SsrfBlocked(format!(
            "ipv6 {v6} is in a permanently blocked range"
        )));
    }
    if v6.is_loopback() && !policy.allow_loopback {
        return Err(SecurityError::SsrfBlocked(format!(
            "loopback ipv6 {v6} is blocked"
        )));
    }
    if v6.is_unique_local() && !policy.allow_private_lan {
        return Err(SecurityError::SsrfBlocked(format!(
            "private ULA ipv6 {v6} is blocked"
        )));
    }
    Ok(())
}

/// Validates an outbound hostname or IP literal against [`SsrfPolicy`].
pub fn validate_outbound_host(host: &str, policy: SsrfPolicy) -> Result<(), SecurityError> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err(SecurityError::SsrfBlocked(
            "host must not be empty".to_owned(),
        ));
    }
    let lowered = trimmed.to_ascii_lowercase();
    if is_blocked_metadata_hostname(&lowered) {
        return Err(SecurityError::SsrfBlocked(format!(
            "metadata hostname '{trimmed}' is blocked"
        )));
    }

    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        validate_ip(ip, policy)?;
    }
    Ok(())
}

fn is_blocked_metadata_hostname(lowered: &str) -> bool {
    lowered == "metadata.google.internal"
        || lowered.ends_with(".metadata.google.internal")
        || lowered == "metadata.goog"
        || lowered == "instance-data"
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    // @REQ-SEC-007
    #[test]
    fn blocks_metadata_link_local_and_enforces_lan_policy() {
        let strict = SsrfPolicy::strict_public();
        let lan = SsrfPolicy::lan_camera();

        assert!(validate_outbound_host("8.8.8.8", strict).is_ok());
        assert!(validate_outbound_host("api.openai.com", strict).is_ok());

        assert!(validate_outbound_host("169.254.169.254", lan).is_err());
        assert!(validate_outbound_host("[::ffff:169.254.169.254]", lan).is_err());
        assert!(validate_outbound_host("[fe80::1]", lan).is_err());
        assert!(validate_outbound_host("[::]", lan).is_err());
        assert!(validate_outbound_host("[ff02::1]", lan).is_err());
        assert!(validate_outbound_host("0.0.0.0", lan).is_err());
        assert!(validate_outbound_host("224.0.0.1", lan).is_err());
        assert!(validate_outbound_host("255.255.255.255", lan).is_err());
        assert!(validate_outbound_host("metadata.google.internal", lan).is_err());
        assert!(validate_outbound_host("sub.metadata.google.internal", lan).is_err());
        assert!(validate_outbound_host("metadata.goog", lan).is_err());
        assert!(validate_outbound_host("instance-data", lan).is_err());
        assert!(validate_outbound_host("", lan).is_err());

        assert!(validate_outbound_host("127.0.0.1", strict).is_err());
        assert!(validate_outbound_host("[::1]", lan).is_err());
        assert!(validate_outbound_host("192.168.1.50", strict).is_err());
        assert!(validate_outbound_host("192.168.1.50", lan).is_ok());
        assert!(validate_outbound_host("[fd00::1]", strict).is_err());
        assert!(validate_outbound_host("[fd00::1]", lan).is_ok());

        let allow_loopback = SsrfPolicy {
            allow_private_lan: true,
            allow_loopback: true,
        };
        assert!(validate_outbound_host("127.0.0.1", allow_loopback).is_ok());
        assert!(validate_outbound_host("[::1]", allow_loopback).is_ok());
    }
}
