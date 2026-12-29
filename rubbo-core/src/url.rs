use std::collections::BTreeMap;
use serde::{Serialize, Deserialize};
use std::str::FromStr;
use crate::protocol::kind::ProtocolKind;
use crate::error::Error;

/// Alias for RPC URL
pub type RpcUrl = Url;

/// URL - The configuration bus
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Url {
    pub protocol: ProtocolKind,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub parameters: BTreeMap<String, String>,
}

impl FromStr for Url {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parsed_url = url::Url::parse(s).map_err(|e| Error::Other(format!("Url parse error: {}", e)))?;
        
        let protocol = ProtocolKind::from_str(parsed_url.scheme())?;
        let host = parsed_url.host_str().unwrap_or("").to_string();
        let port = parsed_url.port().unwrap_or(0);
        let path = parsed_url.path().trim_start_matches('/').to_string();
        
        let mut parameters = BTreeMap::new();
        for (k, v) in parsed_url.query_pairs() {
            parameters.insert(k.into_owned(), v.into_owned());
        }

        Ok(Url {
            protocol,
            host,
            port,
            path,
            parameters,
        })
    }
}

impl Url {
    pub fn new(protocol: &str, host: &str, port: u16) -> Self {
        Self {
            protocol: ProtocolKind::from_str(protocol).unwrap_or_else(|_| ProtocolKind::Unknown(protocol.to_string())),
            host: host.to_string(),
            port,
            path: "".to_string(),
            parameters: BTreeMap::new(),
        }
    }

    pub fn parse(s: &str) -> Result<Self, Error> {
        Self::from_str(s)
    }

    pub fn get_param(&self, key: &str) -> Option<&String> {
        self.parameters.get(key)
    }

    pub fn add_param(&mut self, key: &str, value: &str) {
        self.parameters.insert(key.to_string(), value.to_string());
    }
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.host.contains(':') && !self.host.starts_with('[') {
            write!(f, "{}://[{}]:{}", self.protocol, self.host, self.port)?;
        } else {
            write!(f, "{}://{}:{}", self.protocol, self.host, self.port)?;
        }
        if !self.path.is_empty() {
            if !self.path.starts_with('/') {
                write!(f, "/")?;
            }
            write!(f, "{}", self.path)?;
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
