use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use percent_encoding::percent_decode_str;
use serde::{Serialize, Deserialize};
use crate::error::Error;

/// RegistryUrl - URL for Registry connection
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct RegistryUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub parameters: BTreeMap<String, String>,
}

fn is_sensitive_param(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "password" | "passwd" | "secret" | "secretkey" | "secret_key" | "token" | "accesstoken"
    )
}

impl fmt::Debug for RegistryUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_params: BTreeMap<&str, &str> = self
            .parameters
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str(),
                    if is_sensitive_param(k) {
                        "***"
                    } else {
                        v.as_str()
                    },
                )
            })
            .collect();
        f.debug_struct("RegistryUrl")
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("parameters", &redacted_params)
            .finish()
    }
}

/// Split comma-separated multi-node registry URLs such as
/// `nacos://user:pass@10.0.0.1:8848,10.0.0.2:8848?namespace=prod`
/// into a primary single-host URL string plus optional backup host list.
fn split_cluster_hosts(s: &str) -> (String, Vec<String>) {
    let Some(scheme_end) = s.find("://") else {
        return (s.to_string(), Vec::new());
    };
    let after_scheme = &s[scheme_end + 3..];
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let suffix = &after_scheme[authority_end..];

    let (userinfo_prefix, hosts_part) = match authority.rfind('@') {
        Some(at_idx) => (&authority[..=at_idx], &authority[at_idx + 1..]),
        None => ("", authority),
    };

    if !hosts_part.contains(',') {
        return (s.to_string(), Vec::new());
    }

    let mut hosts = hosts_part
        .split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty());
    let Some(primary_host) = hosts.next() else {
        return (s.to_string(), Vec::new());
    };
    let backups: Vec<String> = hosts.map(ToString::to_string).collect();
    let primary_url = format!(
        "{}{}{}{}",
        &s[..scheme_end + 3],
        userinfo_prefix,
        primary_host,
        suffix
    );
    (primary_url, backups)
}

impl FromStr for RegistryUrl {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (primary_str, backup_hosts) = split_cluster_hosts(s);
        let parsed = url::Url::parse(&primary_str)
            .map_err(|e| Error::InvalidArgument(format!("Invalid registry URL '{}': {}", s, e)))?;
        let scheme = parsed.scheme().to_string();
        let host = parsed
            .host_str()
            .ok_or_else(|| Error::InvalidArgument(format!("Registry URL missing host: {}", s)))?
            .trim_matches(|c| c == '[' || c == ']')
            .to_string();
        let default_port = match scheme.as_str() {
            "nacos" => 8848,
            "zookeeper" | "zk" => 2181,
            _ => 0,
        };
        let port = parsed.port().unwrap_or(default_port);

        let mut username = if parsed.username().is_empty() {
            None
        } else {
            Some(
                percent_decode_str(parsed.username())
                    .decode_utf8_lossy()
                    .into_owned(),
            )
        };
        let mut password = parsed.password().map(|p| {
            percent_decode_str(p)
                .decode_utf8_lossy()
                .into_owned()
        });

        let mut parameters = BTreeMap::new();
        for (k, v) in parsed.query_pairs() {
            parameters.insert(k.into_owned(), v.into_owned());
        }

        // Also support query-parameter credentials (e.g. ?username=nacos&password=nacos),
        // keeping userinfo precedence and removing credentials from `parameters` so they
        // are never accidentally printed in plaintext.
        if let Some(q_user) = parameters.remove("username")
            && username.is_none()
            && !q_user.is_empty()
        {
            username = Some(q_user);
        }
        if let Some(q_pass) = parameters.remove("password")
            && password.is_none()
        {
            password = Some(q_pass);
        }

        if !backup_hosts.is_empty() {
            let mut all_backups = backup_hosts;
            if let Some(existing) = parameters.get("backup") {
                all_backups.extend(
                    existing
                        .split(',')
                        .map(str::trim)
                        .filter(|h| !h.is_empty())
                        .map(ToString::to_string),
                );
            }
            parameters.insert("backup".to_string(), all_backups.join(","));
        }

        Ok(Self {
            scheme,
            host,
            port,
            username,
            password,
            parameters,
        })
    }
}

impl RegistryUrl {
    pub fn new(scheme: &str, host: &str, port: u16) -> Self {
        Self {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port,
            username: None,
            password: None,
            parameters: BTreeMap::new(),
        }
    }

    pub fn parse(s: &str) -> Result<Self, Error> {
        Self::from_str(s)
    }

    pub fn with_credentials(mut self, username: Option<String>, password: Option<String>) -> Self {
        self.username = username;
        self.password = password;
        self
    }

    pub fn add_param(&mut self, key: &str, value: &str) {
        self.parameters.insert(key.to_string(), value.to_string());
    }

    pub fn get_param(&self, key: &str) -> Option<&String> {
        self.parameters.get(key)
    }
}

impl fmt::Display for RegistryUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://", self.scheme)?;
        if let Some(u) = &self.username {
            if self.password.is_some() {
                write!(f, "{}:****@", u)?;
            } else {
                write!(f, "{}@", u)?;
            }
        }
        if self.host.contains(':') && !self.host.starts_with('[') {
            write!(f, "[{}]:{}", self.host, self.port)?;
        } else {
            write!(f, "{}:{}", self.host, self.port)?;
        }

        if !self.parameters.is_empty() {
            let encoded: String = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(self.parameters.iter().map(|(k, v)| {
                    (
                        k.as_str(),
                        if is_sensitive_param(k) {
                            "****"
                        } else {
                            v.as_str()
                        },
                    )
                }))
                .finish();
            write!(f, "?{}", encoded)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_registry_url_redacts_password_in_debug_and_display() {
        let u = RegistryUrl::parse("nacos://admin:super_secret_pw@127.0.0.1:8848?namespace=prod")
            .unwrap();
        assert_eq!(u.username.as_deref(), Some("admin"));
        assert_eq!(u.password.as_deref(), Some("super_secret_pw"));
        assert_eq!(u.get_param("namespace").map(|s| s.as_str()), Some("prod"));

        let displayed = u.to_string();
        let debugged = format!("{:?}", u);
        assert!(!displayed.contains("super_secret_pw"), "Display leaked password: {}", displayed);
        assert!(!debugged.contains("super_secret_pw"), "Debug leaked password: {}", debugged);
        assert!(displayed.contains("admin:****@127.0.0.1:8848"));
    }

    #[test]
    fn test_registry_url_percent_decoded_credentials() {
        let u = RegistryUrl::parse(
            "nacos://admin%40corp:p%40ss%3A%23123@127.0.0.1:8848?namespace=dev-ns",
        )
        .unwrap();
        assert_eq!(u.username.as_deref(), Some("admin@corp"));
        assert_eq!(u.password.as_deref(), Some("p@ss:#123"));
        assert_eq!(u.get_param("namespace").map(|s| s.as_str()), Some("dev-ns"));
    }

    #[test]
    fn test_registry_url_query_credentials_and_redaction() {
        let u = RegistryUrl::parse(
            "nacos://127.0.0.1:8848?namespace=test&username=nacos&password=my_secret_123&group=MY_GROUP",
        )
        .unwrap();
        assert_eq!(u.username.as_deref(), Some("nacos"));
        assert_eq!(u.password.as_deref(), Some("my_secret_123"));
        assert_eq!(u.get_param("namespace").map(|s| s.as_str()), Some("test"));
        assert_eq!(u.get_param("group").map(|s| s.as_str()), Some("MY_GROUP"));
        assert!(u.get_param("password").is_none());

        let displayed = u.to_string();
        let debugged = format!("{:?}", u);
        assert!(!displayed.contains("my_secret_123"));
        assert!(!debugged.contains("my_secret_123"));
    }

    #[test]
    fn test_registry_url_cluster_hosts() {
        let u = RegistryUrl::parse(
            "nacos://nacos:nacos@10.0.0.1:8848,10.0.0.2:8848,10.0.0.3:8848?namespace=prod",
        )
        .unwrap();
        assert_eq!(u.host, "10.0.0.1");
        assert_eq!(u.port, 8848);
        assert_eq!(u.username.as_deref(), Some("nacos"));
        assert_eq!(u.password.as_deref(), Some("nacos"));
        assert_eq!(
            u.get_param("backup").map(|s| s.as_str()),
            Some("10.0.0.2:8848,10.0.0.3:8848")
        );
        assert_eq!(u.get_param("namespace").map(|s| s.as_str()), Some("prod"));
    }

    #[test]
    fn test_registry_url_ipv6() {
        let u = RegistryUrl::parse("nacos://[::1]:8848").unwrap();
        assert_eq!(u.host, "::1");
        assert_eq!(u.port, 8848);
        assert_eq!(u.to_string(), "nacos://[::1]:8848");
    }
}
