use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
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

impl fmt::Debug for RegistryUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryUrl")
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("parameters", &self.parameters)
            .finish()
    }
}

impl FromStr for RegistryUrl {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parsed = url::Url::parse(s)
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
        let username = if parsed.username().is_empty() {
            None
        } else {
            Some(parsed.username().to_string())
        };
        let password = parsed.password().map(|p| p.to_string());
        let mut parameters = BTreeMap::new();
        for (k, v) in parsed.query_pairs() {
            parameters.insert(k.into_owned(), v.into_owned());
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
                .extend_pairs(self.parameters.iter())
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
    fn test_registry_url_ipv6() {
        let u = RegistryUrl::parse("nacos://[::1]:8848").unwrap();
        assert_eq!(u.host, "::1");
        assert_eq!(u.port, 8848);
        assert_eq!(u.to_string(), "nacos://[::1]:8848");
    }
}
