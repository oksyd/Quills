//! The updater's HTTP proxy is local to this account and independent of sync.
use crate::paths::{self, AppPaths};
use anyhow::{Result, anyhow, ensure};
use http::{Uri, uri::Authority};
use reqx::ClientBuilder;
use std::{env, ffi::OsString, fs, io::ErrorKind};

const FILE: &str = "update-proxy";

fn address(text: &str) -> Result<Uri> {
    let host = text.strip_prefix("http://").unwrap_or(text);
    let authority: Authority = host.strip_suffix('/').unwrap_or(host).parse()?;
    ensure!(
        !host.contains(['@', '%'])
            && authority.port_u16().is_some_and(|port| port != 0)
            && url::Host::parse(authority.host()).is_ok(),
        "Invalid HTTP proxy address"
    );
    Ok(Uri::builder()
        .scheme("http")
        .authority(authority)
        .path_and_query("/")
        .build()?)
}

pub(crate) fn valid(text: &str) -> bool {
    let text = text.trim();
    text.is_empty() || address(text).is_ok()
}

pub(crate) fn read(paths: &AppPaths) -> Result<String> {
    match fs::read_to_string(paths.config_dir.join(FILE)) {
        Ok(text) => {
            let text = text.trim();
            address(text)?;
            Ok(text.to_owned())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn save(paths: &AppPaths, text: &str) -> Result<()> {
    let text = text.trim();
    let file = paths.config_dir.join(FILE);
    if text.is_empty() {
        return match fs::remove_file(file) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    address(text)?;
    if read(paths).is_ok_and(|saved| saved == text) {
        return Ok(());
    }
    paths::create_dir(&paths.config_dir)?;
    paths::atomic_write(&file, text.as_bytes(), true)
}

fn inherited(get: impl Fn(&str) -> Option<OsString>) -> Result<Option<(Uri, String)>> {
    let first = |names: &[&str]| {
        names
            .iter()
            .filter_map(|key| get(key))
            .find(|v| !v.is_empty())
            .unwrap_or_default()
            .into_string()
            .map_err(|_| anyhow!("Invalid proxy environment"))
    };
    let proxy = first(&["https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY"])?;
    if proxy.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        address(proxy.trim())?,
        first(&["no_proxy", "NO_PROXY"])?,
    )))
}

pub(super) fn configure<T>(
    builder: ClientBuilder<T>,
    paths: &AppPaths,
) -> Result<ClientBuilder<T>> {
    let local = read(paths)?;
    if !local.is_empty() {
        return Ok(builder.http_proxy(address(&local)?));
    }
    let Some((proxy, bypass)) = inherited(|key| env::var_os(key))? else {
        return Ok(builder);
    };
    let rules = bypass.split(',').map(str::trim).filter(|s| !s.is_empty());
    builder
        .http_proxy(proxy)
        .no_proxy(rules)
        .map_err(|_| anyhow!("Invalid proxy bypass rule"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqx::prelude::{Client, RetryPolicy};
    use std::{os::unix::fs::MetadataExt, time::Duration};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn private_override_rejects_credentials_and_malformed_addresses() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = paths::fixture(root.path());
        assert!(valid(""));
        assert!(valid("http://[::1]:80/"));
        assert!(read(&paths)?.is_empty());
        let file = paths.config_dir.join(FILE);
        save(&paths, " proxy.example:8888 ")?;
        let meta = file.metadata()?;
        assert_eq!(meta.mode() & 0o777, 0o600);
        save(&paths, "proxy.example:8888")?;
        assert_eq!(file.metadata()?.ino(), meta.ino());
        for text in [
            "https://host:80",
            "socks5://host:80",
            "host",
            ":80",
            "host:0",
            "host:65536",
            "host:80/path",
            "host:80?q",
            "host:80#tag",
            "http://user:secret@host:80",
        ] {
            assert!(!valid(text), "{text}");
            assert!(save(&paths, text).is_err());
        }
        assert_eq!(read(&paths)?, "proxy.example:8888");
        fs::write(&file, "http://user:secret@host:80")?;
        assert!(!read(&paths).unwrap_err().to_string().contains("secret"));
        assert!(configure(Client::builder("https://example.invalid"), &paths).is_err());
        save(&paths, "")?;
        assert!(!file.exists());
        Ok(())
    }

    #[test]
    fn environment_prefers_https_and_honours_bypass_rules() -> Result<()> {
        let (proxy, bypass) = inherited(|key| match key {
            "https_proxy" => Some("".into()),
            "HTTPS_PROXY" => Some("http://proxy.example:8080".into()),
            "http_proxy" => Some("other.example:80".into()),
            "NO_PROXY" => Some("localhost,.example".into()),
            _ => None,
        })?
        .unwrap();
        assert_eq!(proxy.host(), Some("proxy.example"));
        assert_eq!(bypass, "localhost,.example");
        assert!(inherited(|_| None)?.is_none());
        assert!(inherited(|_| Some("bad".into())).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn https_uses_connect_and_never_retries_directly() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = paths::fixture(root.path());
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let target = origin.local_addr()?;
        save(&paths, &proxy.local_addr()?.to_string())?;
        let client = configure(Client::builder(format!("https://{target}")), &paths)?
            .retry_policy(RetryPolicy::disabled())
            .build()?;
        let reject = async {
            let mut conn = BufReader::new(proxy.accept().await?.0);
            let mut line = String::new();
            conn.read_line(&mut line).await?;
            assert!(line.starts_with(&format!("CONNECT {target} ")));
            conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await
        };
        tokio::select! {
            _ = origin.accept() => panic!("unexpected direct connection"),
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("proxy test timed out"),
            (response, served) = async { tokio::join!(client.get("/").send(), reject) } => {
                served?;
                assert!(response.is_err());
            }
        }
        Ok(())
    }
}
