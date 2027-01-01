//! Public stable releases only. Never use a URL supplied by release metadata.
use super::{AppPaths, Progress, proxy};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use http::{HeaderValue, StatusCode, header};
use reqx::prelude::{
    Client, RedirectPolicy, ResponseStream, RetryPolicy, StatusPolicy, TlsRootStore,
};
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path, process::Command, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

const RELEASES: &str = "/repos/oksyd/Quills/releases";
const MAX_PACKAGE: usize = 256 * 1024 * 1024;
const SIGNING_KEY: Option<&str> = option_env!("QUILLS_UPDATE_PUBLIC_KEY");

#[derive(Deserialize)]
pub(super) struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    state: String,
    size: usize,
    digest: Option<String>,
}

impl Release {
    fn asset(&self, name: &str) -> Result<&Asset> {
        let mut matching = self.assets.iter().filter(|a| a.name == name);
        let asset = matching.next().context("Missing release asset")?;
        ensure!(matching.next().is_none() && asset.state == "uploaded" && asset.id != 0);
        Ok(asset)
    }

    fn package(&self, version: &Version) -> Result<&Asset> {
        let deb = self.asset(&filename(version))?;
        ensure!((1..=MAX_PACKAGE).contains(&deb.size));
        deb.sha256()?;
        Ok(deb)
    }

    fn version(&self) -> Result<Version> {
        ensure!(!self.draft && !self.prerelease);
        stable(&self.tag_name)
    }

    pub(super) async fn prepare(
        &self,
        client: &Client,
        dir: &Path,
        version: &Version,
        download: bool,
        progress: &impl Fn(Progress),
    ) -> Result<()> {
        let deb = self.package(version)?;
        if let Some(key) = SIGNING_KEY {
            let signature = self.asset("SHA256SUMS.sig")?;
            ensure!(signature.size == 64);
            let bytes = signature
                .stream(client)
                .await?
                .into_bytes_limited(64)
                .await?;
            deb.verify_signature(key, &bytes)?;
        }
        if download {
            deb.download(client, dir, version, progress).await?;
        }
        Ok(())
    }
}

pub(super) fn stable(text: &str) -> Result<Version> {
    let version = Version::parse(text)?;
    ensure!(version.pre.is_empty() && version.build.is_empty());
    Ok(version)
}

pub(super) fn filename(version: &Version) -> String {
    format!("quills_{version}_amd64.deb")
}

fn download_url(location: &str) -> Result<Url> {
    let url = Url::parse(location)?;
    ensure!(
        url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
            )
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    );
    Ok(url)
}

impl Asset {
    fn sha256(&self) -> Result<&str> {
        let hex = self
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .context("Missing SHA-256")?;
        ensure!(hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
        Ok(hex)
    }

    async fn stream(&self, client: &Client) -> Result<ResponseStream> {
        let mut response = client
            .get(format!("{RELEASES}/assets/{}", self.id))
            .header(
                header::ACCEPT,
                HeaderValue::from_static("application/octet-stream"),
            )
            .send_stream()
            .await?;
        if response.status() == StatusCode::FOUND {
            let target = response
                .headers()
                .get(header::LOCATION)
                .context("Missing asset location")?;
            response = client
                .get(download_url(target.to_str()?)?.as_str())
                .send_stream()
                .await?;
        }
        ensure!(response.status() == StatusCode::OK);
        Ok(response)
    }

    fn verify_signature(&self, key: &str, signature: &[u8]) -> Result<()> {
        // The packager emits this exact one-line SHA256SUMS file.
        let line = format!("{}  {}\n", self.sha256()?, self.name);
        ensure!(
            UnparsedPublicKey::new(&ED25519, STANDARD.decode(key)?)
                .verify(line.as_bytes(), signature)
                .is_ok(),
            "Invalid package signature"
        );
        Ok(())
    }

    fn verify_file(&self, path: &Path, version: &Version) -> Result<()> {
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file() && meta.len() == self.size as u64);
        let mut digest = Sha256::new();
        io::copy(&mut fs::File::open(path)?, &mut digest)?;
        ensure!(format!("{:x}", digest.finalize()) == self.sha256()?);
        let info = Command::new("/usr/bin/dpkg-deb")
            .args([
                "--show",
                "--showformat=${Package} ${Version} ${Architecture}",
            ])
            .arg(path)
            .output()?;
        ensure!(
            info.status.success() && info.stdout == format!("quills {version} amd64").as_bytes()
        );
        Ok(())
    }

    async fn download(
        &self,
        client: &Client,
        dir: &Path,
        version: &Version,
        progress: &impl Fn(Progress),
    ) -> Result<()> {
        let path = dir.join(&self.name);
        if path.is_file() {
            progress(Progress::Verifying);
            if self.verify_file(&path, version).is_ok() {
                return Ok(());
            }
        }
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        let mut out = tokio::fs::File::from_std(tmp.reopen()?);
        progress(Progress::Downloading(0));
        let mut body = self.stream(client).await?.take(self.size as u64 + 1);
        let mut buffer = vec![0; 64 * 1024];
        let mut count = 0;
        loop {
            let n = body.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            ensure!(count + n <= self.size);
            out.write_all(&buffer[..n]).await?;
            let previous = count * 100 / self.size;
            count += n;
            let percent = count * 100 / self.size;
            if previous != percent {
                progress(Progress::Downloading(percent as u8));
            }
        }
        ensure!(count == self.size);
        progress(Progress::Verifying);
        out.flush().await?;
        out.sync_all().await?;
        self.verify_file(tmp.path(), version)?;
        tmp.persist(path)?;
        Ok(())
    }
}

pub(super) fn client(paths: &AppPaths) -> Result<Client> {
    let builder = Client::builder("https://api.github.com")
        .tls_root_store(TlsRootStore::System)
        .default_header(
            header::USER_AGENT,
            HeaderValue::from_static(concat!("Quills/", env!("CARGO_PKG_VERSION"))),
        )
        .redirect_policy(RedirectPolicy::none())
        .retry_policy(RetryPolicy::disabled())
        .default_status_policy(StatusPolicy::Response)
        .connect_timeout(Duration::from_secs(10))
        .request_timeout(Duration::from_secs(30))
        .total_timeout(Some(Duration::from_secs(300)));
    Ok(proxy::configure(builder, paths)?.build()?)
}

pub(super) async fn lookup(client: &Client) -> Result<Option<(Version, Release)>> {
    let response = client
        .get(format!("{RELEASES}/latest"))
        .header(
            header::ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        )
        .send_stream()
        .await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    ensure!(response.status() == StatusCode::OK);
    let release: Release =
        serde_json::from_slice(&response.into_bytes_limited(1024 * 1024).await?)?;
    Ok(Some((release.version()?, release)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        serde_json::from_value(serde_json::json!({
            "tag_name": "1.10.0", "draft": false, "prerelease": false,
            "assets": [{
                "id": 123, "name": "quills_1.10.0_amd64.deb",
                "state": "uploaded", "size": 1024,
                "digest": format!("sha256:{}", "a".repeat(64))
            }]
        }))
        .unwrap()
    }

    #[test]
    fn accepts_only_stable_version_tags_and_compares_numerically() {
        let mut r = release();
        assert!(r.version().unwrap() > stable("1.9.99").unwrap());
        r.draft = true;
        assert!(r.version().is_err());
        r.draft = false;
        r.prerelease = true;
        assert!(r.version().is_err());
        r.prerelease = false;
        for tag in [
            "v1.2.3",
            "1.2",
            "01.2.3",
            "1.2.3-beta",
            "1.2.3+test",
            "1.2.3/other",
        ] {
            r.tag_name = tag.into();
            assert!(r.version().is_err());
        }
    }

    #[test]
    fn requires_one_complete_matching_amd64_asset_with_a_digest() {
        let mut r = release();
        let version = r.version().unwrap();
        assert!(r.package(&version).is_ok());
        assert!(r.package(&stable("1.10.1").unwrap()).is_err());
        r.assets.push(release().assets.remove(0));
        assert!(r.package(&version).is_err());
        r.assets.pop();
        for size in [0, MAX_PACKAGE + 1] {
            r.assets[0].size = size;
            assert!(r.package(&version).is_err());
        }
        r.assets[0].size = 64;
        r.assets[0].state = "starter".into();
        assert!(r.package(&version).is_err());
        r.assets[0].state = "uploaded".into();
        for digest in [
            None,
            Some("sha256:abcdef".into()),
            Some(format!("sha256:{}", "z".repeat(64))),
        ] {
            r.assets[0].digest = digest;
            assert!(r.package(&version).is_err());
        }
    }

    #[test]
    fn permits_only_github_asset_hosts_over_https() {
        assert!(
            download_url("https://release-assets.githubusercontent.com/file?sig=a%2Fb").is_ok()
        );
        for bad in [
            "http://release-assets.githubusercontent.com/package",
            "https://release-assets.githubusercontent.com.example.org/package",
            "https://objects.githubusercontent.com@localhost/package",
            "https://user@objects.githubusercontent.com/package",
            "https://objects.githubusercontent.com:444/package",
            "https://127.0.0.1/package",
            "/package",
        ] {
            assert!(download_url(bad).is_err());
        }
    }

    #[test]
    fn signature_covers_the_checksum_and_the_exact_package_name() {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let public = STANDARD.encode(pair.public_key());
        let mut asset = release().assets.remove(0);
        let line = format!("{}  quills_1.10.0_amd64.deb\n", "a".repeat(64));
        let signed = pair.sign(line.as_bytes());
        assert!(asset.verify_signature(&public, signed.as_ref()).is_ok());
        assert!(asset.verify_signature(&public, &[0; 64]).is_err());
        asset.name = "quills_2.0.0_amd64.deb".into();
        assert!(asset.verify_signature(&public, signed.as_ref()).is_err());
    }
}
