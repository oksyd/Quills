//! The WebDAV client runs only in the sync subcommand.
//! No database access: item exchange goes through the session bus.
use crate::{
    config::Config,
    paths::AppPaths,
    platform::management,
    storage::{
        Request,
        replicas::{Change, Plan},
    },
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use argon2::Argon2;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, OsRng, rand_core::RngCore},
};
use http::{HeaderValue, StatusCode, header};
use reqx::prelude::{Client, ErrorCode, RedirectPolicy, RetryPolicy, StatusPolicy, TlsRootStore};
use secret_service::{EncryptionType, SecretService};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{self, BufRead, IsTerminal},
    time::Duration,
};
use url::Url;
use zeroize::{Zeroize, Zeroizing};

const MAGIC: &[u8; 8] = b"QUILLS01";
const MAX: usize = 16 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(clap::Subcommand)]
pub enum SyncCommand {
    /// Read the username, WebDAV password and encryption passphrase from three stdin lines and save them to the keyring.
    Authorize,
    Conflicts,
    Resolve {
        id: String,
        #[arg(long)]
        remote: bool,
    },
    /// Delete only the authorized remote file with explicit confirmation.
    DeleteRemote {
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Serialize, Deserialize)]
pub struct Credentials {
    pub username: String,
    pub password: String,
    pub passphrase: String,
}
impl Drop for Credentials {
    fn drop(&mut self) {
        self.username.zeroize();
        self.password.zeroize();
        self.passphrase.zeroize();
    }
}

fn endpoint(value: &str) -> Result<Url> {
    let url = Url::parse(value).context(tr!("Invalid WebDAV URL"))?;
    ensure!(
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none()
            && !url.path().ends_with('/'),
        "{}",
        tr!("Enter an HTTPS WebDAV file URL without credentials")
    );
    Ok(url)
}

fn webdav_client(url: &Url, credentials: &Credentials) -> Result<Client> {
    let login = Zeroizing::new(format!("{}:{}", credentials.username, credentials.password));
    let mut basic = Zeroizing::new(String::from("Basic "));
    STANDARD.encode_string(login.as_bytes(), &mut basic);
    let mut authorization = HeaderValue::from_bytes(basic.as_bytes())?;
    authorization.set_sensitive(true);

    // A conditional PUT may already have succeeded when the response is lost.
    // Only a new sync with a fresh GET can safely decide what to write next.
    Client::builder(url.origin().ascii_serialization())
        .tls_root_store(TlsRootStore::System)
        .default_header(header::AUTHORIZATION, authorization)
        .redirect_policy(RedirectPolicy::none())
        .retry_policy(RetryPolicy::disabled())
        .default_status_policy(StatusPolicy::Response)
        .connect_timeout(REQUEST_TIMEOUT)
        .request_timeout(REQUEST_TIMEOUT)
        .total_timeout(Some(REQUEST_TIMEOUT))
        .build()
        .map_err(|_| anyhow!("{}", tr!("Cannot connect to WebDAV")))
}

/// Only one strong, quoted tag may guard an update. Forwarding a list in
/// If-Match could authorize overwriting a version we never downloaded.
fn strong_tag(headers: &header::HeaderMap) -> Result<&header::HeaderValue> {
    let mut tags = headers.get_all(header::ETAG).iter();
    let tag = tags
        .next()
        .context(tr!("The server returned no ETag. Overwrite blocked"))?;
    ensure!(
        tags.next().is_none()
            && matches!(tag.as_bytes(), [b'"', opaque @ .., b'"']
                if opaque.iter().all(|b| matches!(*b, 0x21 | 0x23..=0x7e | 0x80..=0xff))),
        "{}",
        tr!("The server did not provide a single strong ETag. Overwrite blocked")
    );
    Ok(tag)
}
fn attributes(url: &str) -> HashMap<&str, &str> {
    HashMap::from([("application", "org.quills.Quills"), ("endpoint", url)])
}

pub async fn authorize(url: &str, cred: Credentials) -> Result<()> {
    endpoint(url)?;
    ensure!(
        !cred.username.is_empty()
            && !cred.password.is_empty()
            && cred.passphrase.chars().count() >= 12,
        "{}",
        tr!("Enter a username, a password and an encryption passphrase of at least 12 characters")
    );
    let service = SecretService::connect(EncryptionType::Dh)
        .await
        .context(tr!("System keyring unavailable"))?;
    let collection = service
        .get_default_collection()
        .await
        .context(tr!("Cannot access the default keyring"))?;
    if collection.is_locked().await? {
        collection.unlock().await?;
    }
    let data = Zeroizing::new(serde_json::to_vec(&cred)?);
    collection
        .create_item(
            "Quills WebDAV",
            attributes(url),
            &data,
            true,
            "application/json",
        )
        .await
        .context(tr!("Cannot save credentials to the keyring"))?;
    Ok(())
}

async fn credentials(url: &str) -> Result<Credentials> {
    let service = SecretService::connect(EncryptionType::Dh)
        .await
        .context(tr!("System keyring unavailable"))?;
    let found = service.search_items(attributes(url)).await?;
    let item = found.unlocked.first().context(tr!(
        "No credentials available. Unlock the keyring or authorize again"
    ))?;
    let bytes = Zeroizing::new(
        item.get_secret()
            .await
            .context(tr!("Cannot retrieve credentials"))?,
    );
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("{}", tr!("Invalid credential format")))
}

fn cipher(password: &str, salt: &[u8]) -> Result<XChaCha20Poly1305> {
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::default()
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|_| anyhow!("{}", tr!("Key derivation failed")))?;
    Ok(XChaCha20Poly1305::new((&*key).into()))
}
fn seal(changes: &[Change], pass: &str) -> Result<Vec<u8>> {
    let plain = Zeroizing::new(serde_json::to_vec(changes)?);
    ensure!(
        plain.len() + 64 <= MAX,
        "{}",
        tr!("Sync data exceeds the size limit")
    );
    let mut header = vec![0u8; 48];
    header[..8].copy_from_slice(MAGIC);
    OsRng
        .try_fill_bytes(&mut header[8..])
        .map_err(|_| anyhow!("{}", tr!("System random number generator unavailable")))?;
    let enc = cipher(pass, &header[8..24])?
        .encrypt(XNonce::from_slice(&header[24..]), plain.as_slice())
        .map_err(|_| anyhow!("{}", tr!("Cannot encrypt sync data")))?;
    header.extend(enc);
    Ok(header)
}
fn open(bytes: &[u8], pass: &str) -> Result<Vec<Change>> {
    ensure!(
        (64..=MAX).contains(&bytes.len()) && &bytes[..8] == MAGIC,
        "{}",
        tr!("Invalid remote file format")
    );
    let plain = Zeroizing::new(
        cipher(pass, &bytes[8..24])?
            .decrypt(XNonce::from_slice(&bytes[24..48]), &bytes[48..])
            .map_err(|_| {
                anyhow!(
                    "{}",
                    tr!("Incorrect passphrase or remote integrity check failed. Sync stopped")
                )
            })?,
    );
    serde_json::from_slice(&plain).map_err(|_| anyhow!("{}", tr!("Invalid sync data")))
}

pub async fn run(command: Option<SyncCommand>, paths: &AppPaths) -> Result<()> {
    let (cfg, warn) = Config::load(paths);
    ensure!(
        warn.is_none(),
        "{}",
        tr!("Invalid configuration. Sync stopped")
    );
    if matches!(command, Some(SyncCommand::Authorize)) {
        ensure!(
            !io::stdin().is_terminal(),
            "{}",
            tr!(
                "Authorize in Settings or pass three lines of credentials securely via standard input"
            )
        );
        let mut lines = io::stdin().lock().lines();
        let mut next =
            || -> Result<String> { Ok(lines.next().context(tr!("Incomplete credentials"))??) };
        let c = Credentials {
            username: next()?,
            password: next()?,
            passphrase: next()?,
        };
        authorize(&cfg.sync.url, c).await?;
        println!("{}", tr!("Saved to the system keyring"));
        return Ok(());
    }
    if let Some(SyncCommand::DeleteRemote { confirm: false }) = command {
        bail!(
            "{}",
            tr!("Use --confirm to delete the remote copy. Local data will be preserved")
        );
    }
    let delete = matches!(command, Some(SyncCommand::DeleteRemote { confirm: true }));
    if !cfg.sync.enabled && !delete && command.is_none() {
        println!("{}", tr!("Sync is disabled. No network request was sent"));
        return Ok(());
    }
    let bus = zbus::Connection::session()
        .await
        .context(tr!("Sync requires a session bus"))?;
    management::ensure_service(&bus).await?;
    if matches!(command, Some(SyncCommand::Conflicts)) {
        let list = management::remote(&bus, &Request::Conflicts).await?;
        println!("{}", list.body);
        return Ok(());
    }
    if let Some(SyncCommand::Resolve { id, remote }) = command {
        println!(
            "{}",
            management::remote(&bus, &Request::Resolve { id, remote })
                .await?
                .message
        );
        return Ok(());
    }
    let url = endpoint(&cfg.sync.url)?;
    let auth = credentials(&cfg.sync.url).await?;
    let client = webdav_client(&url, &auth)?;
    let path = url.path();
    if delete {
        let status = client
            .delete(path)
            .send_stream()
            .await
            .map_err(|_| anyhow!("{}", tr!("Cannot connect to WebDAV")))?
            .status();
        ensure!(
            status.is_success() || status == StatusCode::NOT_FOUND,
            "{}",
            tr!("Cannot delete the remote copy")
        );
        println!("{}", tr!("Remote copy deleted"));
        return Ok(());
    }
    let res = client
        .get(path)
        .send_stream()
        .await
        .map_err(|_| anyhow!("{}", tr!("Connection failed. Local changes retained")))?;
    let mut upload = client.put(path);
    let remote = match res.status() {
        StatusCode::NOT_FOUND => {
            upload = upload.header(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
            vec![]
        }
        StatusCode::OK => {
            upload = upload.header(header::IF_MATCH, strong_tag(res.headers())?.clone());
            let bytes = res
                .into_bytes_limited(MAX)
                .await
                .map_err(|error| match error.code() {
                    ErrorCode::ResponseBodyTooLarge => {
                        anyhow!("{}", tr!("Remote file is too large"))
                    }
                    _ => anyhow!("{}", tr!("Download interrupted")),
                })?;
            open(&bytes, &auth.passphrase)?
        }
        _ => bail!("{}", tr!("Cannot read from WebDAV. Local data unchanged")),
    };
    let current = || Config::load(paths);
    ensure!(
        current() == (cfg.clone(), None),
        "{}",
        tr!("Configuration changed. Sync stopped")
    );
    // Keep out-of-scope preferences in the authenticated remote envelope,
    // including tombstones. Never send them to the local database.
    let (selected, retained): (Vec<_>, Vec<_>) = remote
        .into_iter()
        .partition(|c| cfg.sync.preferences || !c.id.starts_with("c:"));
    let Plan {
        mut changes,
        conflicts,
    } = management::remote(&bus, &Request::SyncPlan(selected))
        .await?
        .data()?;
    ensure!(
        conflicts == 0,
        "{}",
        tr!("Concurrent changes detected. Resolve the saved conflicts before syncing")
    );
    let count = changes.len();
    changes.extend(retained);
    let payload = seal(&changes, &auth.passphrase)?;
    changes.truncate(count);
    ensure!(
        current() == (cfg.clone(), None),
        "{}",
        tr!("Configuration changed. Sync stopped")
    );
    let status = upload
        .body(payload)
        .send_stream()
        .await
        .map_err(|_| anyhow!("{}", tr!("Upload failed. Local changes retained")))?
        .status();
    ensure!(
        status.is_success(),
        "{}",
        tr!("Remote file changed or write failed. Try again")
    );
    ensure!(
        current() == (cfg, None),
        "{}",
        tr!("Configuration changed. Local update skipped")
    );
    let conflicts: usize = management::remote(&bus, &Request::SyncMerge(changes))
        .await?
        .data()?;
    ensure!(
        conflicts == 0,
        "{}",
        tr!("Local data changed during upload. Conflicting versions retained")
    );
    println!("{}", tf!("Records synced: {}", count));
    Ok(())
}

/// Only the child process holds credentials or an HTTP client.
pub async fn schedule(service: crate::service::Service) {
    let mut changes = service.changes();
    loop {
        let cfg = service.view().config.sync.clone();
        if !cfg.enabled || !service.writable() {
            if changes.changed().await.is_err() {
                return;
            }
            continue;
        }
        // The initial delay also keeps an explicit `quills sync` from racing
        // another sync when it starts a cold management service.
        let interval = tokio::time::sleep(Duration::from_secs(900));
        tokio::pin!(interval);
        loop {
            tokio::select! {
                _ = &mut interval => break,
                event = changes.changed() => {
                    if event.is_err() { return; }
                    if service.view().config.sync != cfg { break; }
                }
            }
        }
        if service.view().config.sync != cfg || !service.writable() {
            continue;
        }
        if let Ok(exe) = std::env::current_exe()
            && let Ok(mut child) = tokio::process::Command::new(exe)
                .arg("sync")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
        {
            loop {
                tokio::select! {
                    _=child.wait()=>break,
                    _=changes.changed()=>if service.view().config.sync!=cfg{
                        let _=child.kill().await;break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticated_round_trip() {
        let key = "test-encryption-passphrase";
        let mut data = seal(&[], key).unwrap();
        assert!(open(&data, key).unwrap().is_empty());
        assert!(open(&data, "wrong").is_err());
        data[50] ^= 1;
        assert!(open(&data, key).is_err());
        assert!(open(&data[..15], key).is_err());
    }
    #[test]
    fn endpoints() {
        assert!(endpoint("http://example.org/test").is_err());
        assert!(endpoint("https://x:y@example.org/test").is_err());
        assert!(endpoint("https://example.org/test").is_ok());
    }
    #[test]
    fn only_one_strong_tag_guards_a_put() {
        let mut headers = header::HeaderMap::new();
        assert!(strong_tag(&headers).is_err());
        for invalid in ["*", "W/\"a\"", "\"a", "\"a\", \"b\"", "\"a b\""] {
            headers.insert(header::ETAG, invalid.parse().unwrap());
            assert!(strong_tag(&headers).is_err());
        }
        headers.insert(header::ETAG, "\"a,b\"".parse().unwrap());
        assert_eq!(strong_tag(&headers).unwrap(), "\"a,b\"");
        headers.append(header::ETAG, "\"c\"".parse().unwrap());
        assert!(strong_tag(&headers).is_err());
    }
}
