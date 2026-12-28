use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::docker;

pub const PATH: &str = "/etc/remotegpu-container-toolkit/config.toml";
pub const DEFAULT_TAG: &str = "cuda-13.3.1-ubuntu24.04";
const LOCAL_SERVER: &str = "lupine-server:14833";

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Server {
    pub address: String,
    pub enabled: bool,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Config {
    pub tag: String,
    pub servers: Vec<Server>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tag: DEFAULT_TAG.into(),
            servers: Vec::new(),
        }
    }
}

impl Config {
    // Return whether a config file already existed, so a removed default stays removed.
    pub fn load() -> Result<(Self, bool)> {
        match fs::read_to_string(PATH) {
            Ok(contents) => {
                let config: Self =
                    toml::from_str(&contents).with_context(|| format!("parse {PATH}"))?;
                config.validate()?;
                Ok((config, true))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((Self::default(), false)),
            Err(error) => Err(error).with_context(|| format!("read {PATH}")),
        }
    }

    pub fn add_local_default(&mut self, docker: &docker::Docker) -> Result<()> {
        if !docker.server_image_tags()?.is_empty() {
            self.servers.push(Server {
                address: LOCAL_SERVER.into(),
                enabled: true,
            });
        }
        Ok(())
    }

    pub fn endpoints(&self) -> Result<String> {
        let addresses: Vec<_> = self
            .servers
            .iter()
            .filter(|server| server.enabled)
            .map(|server| server.address.as_str())
            .collect();
        ensure!(
            !addresses.is_empty(),
            "enable at least one Lupine server using remotegpu-ctk configure"
        );
        Ok(addresses.join(","))
    }

    pub fn validate(&self) -> Result<()> {
        let tag = self.tag.as_bytes();
        ensure!(
            (1..=128).contains(&tag.len())
                && (tag[0].is_ascii_alphanumeric() || tag[0] == b'_')
                && tag
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(b)),
            "invalid Docker image tag: {}",
            self.tag
        );
        for server in &self.servers {
            validate_address(&server.address)?;
        }
        Ok(())
    }

    pub fn save(&self) -> Result<()> {
        self.validate()?;
        let path = Path::new(PATH);
        fs::create_dir_all(path.parent().expect("absolute configuration path"))?;
        write_atomic(path, toml::to_string_pretty(self)?.as_bytes(), 0o644)
    }
}

pub fn validate_address(address: &str) -> Result<()> {
    let valid = address.rsplit_once(':').is_some_and(|(host, port)| {
        let valid_host = if let Some(ip) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'))
        {
            ip.parse::<std::net::Ipv6Addr>().is_ok()
        } else {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        };
        valid_host
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|port| port != 0)
    });
    ensure!(
        valid,
        "invalid server address {address:?}; expected HOST:PORT"
    );
    Ok(())
}

pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("file has no parent directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("create temporary file in {}", parent.display()))?;
    file.write_all(data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    file.as_file().sync_all()?;
    file.persist(path)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}
