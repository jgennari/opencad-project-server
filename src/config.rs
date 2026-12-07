use axum::http::{HeaderValue, uri::Authority};
use std::{env, net::SocketAddr, path::PathBuf};
use url::Url;

pub struct Config {
    pub bind: SocketAddr,
    pub data: PathBuf,
    pub token: Option<String>,
    pub origins: Vec<HeaderValue>,
    pub allowed_hosts: Vec<Authority>,
    pub base_path: String,
}

impl Config {
    pub fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        fn setting(name: &str) -> Result<Option<String>, env::VarError> {
            match env::var(name) {
                Ok(value) => Ok(Some(value)),
                Err(env::VarError::NotPresent) => Ok(None),
                Err(error) => Err(error),
            }
        }

        let bind: SocketAddr = setting("PROJECT_SERVER_BIND")?
            .unwrap_or_else(|| "127.0.0.1:8080".into())
            .parse()?;
        let data = match setting("PROJECT_SERVER_DATA_DIR")? {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            Some(_) => return Err("PROJECT_SERVER_DATA_DIR cannot be empty".into()),
            None => env::current_dir()?.join("data"),
        };
        let token = setting("PROJECT_SERVER_TOKEN")?;
        if token.as_deref().is_some_and(|token| {
            !token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._~+/=".contains(&c))
                || token.is_empty()
                || token.len() > 1024
        }) {
            return Err(
                "PROJECT_SERVER_TOKEN must be a nonempty bearer token (1–1024 ASCII characters)"
                    .into(),
            );
        }

        let allow_public = match setting("PROJECT_SERVER_ALLOW_PUBLIC")?.as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => return Err("PROJECT_SERVER_ALLOW_PUBLIC must be true or false".into()),
        };
        if !bind.ip().is_loopback() && token.is_none() && !allow_public {
            return Err("non-loopback binding requires PROJECT_SERVER_TOKEN or explicit PROJECT_SERVER_ALLOW_PUBLIC=true".into());
        }

        let origins = setting("PROJECT_SERVER_ALLOWED_ORIGINS")?
            .unwrap_or_default()
            .split(',')
            .filter(|value| !value.is_empty())
            .map(|origin| parse_origin(origin.trim()))
            .collect::<Result<_, _>>()?;
        let allowed_hosts = setting("PROJECT_SERVER_ALLOWED_HOSTS")?
            .unwrap_or_default()
            .split(',')
            .filter(|value| !value.is_empty())
            .map(|host| parse_authority(host.trim()))
            .collect::<Result<_, _>>()?;
        let base_path = setting("PROJECT_SERVER_BASE_PATH")?.unwrap_or_default();
        let base_path = base_path.trim_end_matches('/');
        if !base_path.is_empty()
            && (!base_path.starts_with('/')
                || base_path[1..].split('/').any(|part| {
                    matches!(part, "" | "." | "..")
                        || !part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
                }))
        {
            return Err(
                "PROJECT_SERVER_BASE_PATH must be an absolute URL path of unreserved segments"
                    .into(),
            );
        }
        Ok(Self {
            bind,
            data,
            token,
            origins,
            allowed_hosts,
            base_path: base_path.into(),
        })
    }
}

pub fn parse_origin(value: &str) -> Result<HeaderValue, &'static str> {
    let invalid = "PROJECT_SERVER_ALLOWED_ORIGINS must contain exact HTTP(S) origins, without paths, wildcards, or credentials";
    if value.contains(['*', '\\']) {
        return Err(invalid);
    }
    let (scheme, authority) = value.split_once("://").ok_or(invalid)?;
    if !matches!(scheme, "http" | "https")
        || authority.is_empty()
        || authority
            .trim_end_matches('/')
            .contains(['/', '@', '?', '#'])
        || authority.ends_with("//")
    {
        return Err(invalid);
    }
    let url = Url::parse(value).map_err(|_| invalid)?;
    if url.host().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid);
    }
    HeaderValue::from_str(&url.origin().ascii_serialization()).map_err(|_| invalid)
}

pub(crate) fn parse_authority(value: &str) -> Result<Authority, &'static str> {
    let invalid = "expected a hostname or IP authority with an optional numeric port";
    if value.is_empty()
        || value
            .bytes()
            .any(|b| !(b.is_ascii_alphanumeric() || b"-.:[]".contains(&b)))
    {
        return Err(invalid);
    }
    let authority = value.parse::<Authority>().map_err(|_| invalid)?;
    let raw_host = authority.host();
    if raw_host.is_empty()
        || (raw_host.starts_with('[')
            && raw_host
                .trim_matches(['[', ']'])
                .parse::<std::net::Ipv6Addr>()
                .is_err())
        || (value.len() > raw_host.len() && authority.port_u16().is_none())
    {
        return Err(invalid);
    }
    Ok(authority)
}
