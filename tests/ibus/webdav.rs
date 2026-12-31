//! Two separate login sessions share one loopback HTTPS resource.
//! Exercise the shipping CLI, keyrings, management service and database.
//! No host credentials, system CA changes or external servers are involved.
use super::*;
use parking_lot::Mutex;
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener},
    sync::Arc,
    thread,
};

const DAV_PATH: &str = "/remote.php/dav/files/reader/Quills%20Sync/%E9%93%B6%E7%BF%8E.bin";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Fault {
    #[default]
    None,
    RedirectGet,
    TruncatedGet,
    WeakTag,
    RejectPut,
    UnavailablePut,
}

#[derive(Default)]
struct FileState {
    bytes: Option<Vec<u8>>,
    version: usize,
    fault: Fault,
    requests: usize,
}

impl FileState {
    fn serve(&mut self, mut stream: impl Read + Write) -> Result<()> {
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let (method, target) = line.trim_end().split_once(' ').context("method")?;
        self.requests += 1;
        let (path, protocol) = target.split_once(' ').context("request target")?;
        ensure!(
            path == DAV_PATH && protocol == "HTTP/1.1",
            "unexpected request target {target}"
        );
        let mut headers = std::collections::HashMap::new();
        loop {
            let mut field = String::new();
            ensure!(reader.read_line(&mut field)? > 0);
            if field == "\r\n" {
                break;
            }
            let (key, value) = field.split_once(':').context("header")?;
            headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
        }
        // The password contains a colon, and the encoded credentials require padding.
        ensure!(headers["authorization"] == "Basic cmVhZGVyOnBhOnNzIQ==");
        let mut body: &[u8] = &[];
        let mut extra_headers = String::new();
        let status = match method {
            "GET" if self.fault == Fault::RedirectGet => {
                extra_headers = "Location: /redirected.bin\r\n".into();
                "307 Temporary Redirect"
            }
            "GET" => match &self.bytes {
                None => "404 Not Found",
                Some(data) => {
                    extra_headers = if self.fault == Fault::WeakTag {
                        "ETag: W/\"weak\"\r\n".into()
                    } else {
                        format!("ETag: \"{}\"\r\n", self.version)
                    };
                    body = data;
                    "200 OK"
                }
            },
            "PUT" => {
                if self.bytes.is_none() {
                    ensure!(headers["if-none-match"] == "*");
                } else {
                    ensure!(headers["if-match"] == format!("\"{}\"", self.version));
                }
                let size: usize = headers["content-length"].parse()?;
                ensure!(size <= 16 * 1024 * 1024);
                let mut received = vec![0; size];
                reader.read_exact(&mut received)?;
                ensure!(received.starts_with(b"QUILLS01"));
                for secret in ["银翎测试", "远端短语", "local-test-passphrase"] {
                    ensure!(
                        !received
                            .windows(secret.len())
                            .any(|w| w == secret.as_bytes())
                    );
                }
                match self.fault {
                    Fault::RejectPut => "412 Precondition Failed",
                    Fault::UnavailablePut => "503 Service Unavailable",
                    _ => {
                        self.version += 1;
                        self.bytes = Some(received);
                        "201 Created"
                    }
                }
            }
            "DELETE" => {
                self.bytes = None;
                "204 No Content"
            }
            _ => anyhow::bail!("unexpected method"),
        };
        let truncated = method == "GET" && self.fault == Fault::TruncatedGet;
        write!(
            stream,
            "HTTP/1.1 {status}\r\n{extra_headers}Connection: close\r\nContent-Length: {}\r\n\r\n",
            body.len() + usize::from(truncated)
        )?;
        stream.write_all(body)?;
        stream.flush()?;
        Ok(())
    }
}

fn serve(
    root: &Path,
    state: Arc<Mutex<FileState>>,
) -> Result<(SocketAddr, thread::JoinHandle<Result<()>>)> {
    ensure!(
        Command::new("openssl")
            .current_dir(root)
            .args([
                "req",
                "-new",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-noenc",
                "-days",
                "1",
                "-subj",
                "/CN=Quills local test",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-out",
                "cert.pem",
                "-keyout",
                "key.pem"
            ])
            .output()?
            .status
            .success()
    );
    // Use the same TLS provider as the client for this loopback listener.
    #[expect(deprecated, reason = "rustls 0.23 ring is the test client's provider")]
    let tls = Arc::new(
        ServerConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_file(root.join("cert.pem"))?],
                PrivateKeyDer::from_pem_file(root.join("key.pem"))?,
            )?,
    );
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let wait = thread::spawn(move || {
        listener.set_nonblocking(true)?;
        // The test drops its Arc on failure, so an assertion cannot strand a listener.
        while Arc::strong_count(&state) > 1 {
            match listener.accept() {
                Ok((tcp, _)) => {
                    tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
                    tcp.set_write_timeout(Some(Duration::from_secs(5)))?;
                    let mut stream = StreamOwned::new(ServerConnection::new(tls.clone())?, tcp);
                    state.lock().serve(&mut stream)?;
                    stream.conn.send_close_notify();
                    stream.flush()?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(3));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    });
    Ok((addr, wait))
}

struct Device {
    root: std::path::PathBuf,
    _keyring: Process,
    _session: Process,
}

impl Device {
    async fn start(parent: &Path, name: &str, addr: SocketAddr) -> Result<Self> {
        let root = parent.join(name);
        fs::create_dir(&root)?;
        let session = session_bus(&root).await?;
        let mut keyring = Process(
            isolated("gnome-keyring-daemon", &root)
                .env_remove("GNOME_KEYRING_CONTROL")
                .env_remove("GNOME_KEYRING_PID")
                .args([
                    "--foreground",
                    "--unlock",
                    "--components=secrets",
                    "--control-directory",
                ])
                .arg(root.join("keyring"))
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()?,
        );
        keyring
            .0
            .stdin
            .take()
            .unwrap()
            .write_all(b"only-test-keyring")?;
        let bus = Builder::address(format!("unix:path={}/session", root.display()).as_str())
            .build()
            .await?;
        let proxy = zbus::fdo::DBusProxy::new(&bus).await?;
        timeout(Duration::from_secs(5), async {
            while !proxy
                .name_has_owner("org.freedesktop.secrets".try_into()?)
                .await?
            {
                sleep(Duration::from_millis(25)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        fs::create_dir_all(root.join("cfg/quills"))?;
        fs::write(
            root.join("cfg/quills/config.toml"),
            format!("[sync]\nenabled=true\nurl='https://{addr}{DAV_PATH}'\n"),
        )?;
        let device = Self {
            root,
            _keyring: keyring,
            _session: session,
        };
        device.authorize("local-test-passphrase")?;
        Ok(device)
    }

    fn command(&self) -> Command {
        let mut c = isolated(BINARY, &self.root);
        c.env(
            "SSL_CERT_FILE",
            self.root.parent().unwrap().join("cert.pem"),
        )
        .env_remove("SSL_CERT_DIR")
        .env("NO_PROXY", "*")
        .env("no_proxy", "*");
        c
    }

    fn authorize(&self, pass: &str) -> Result<()> {
        let mut child = self
            .command()
            .args(["sync", "authorize"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        write!(child.stdin.take().unwrap(), "reader\npa:ss!\n{pass}\n")?;
        ensure!(child.wait()?.success(), "test keyring authorization");
        Ok(())
    }
    fn run(&self, args: &[&str]) -> Result<String> {
        let output = self.command().args(args).output()?;
        ensure!(
            output.status.success(),
            "CLI error: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }
    fn refuse(&self, args: &[&str], reason: &str) -> Result<()> {
        let output = self.command().args(args).output()?;
        let stderr = String::from_utf8(output.stderr)?;
        ensure!(
            !output.status.success() && stderr.contains(reason),
            "unexpected CLI response {stderr}"
        );
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires dbus-daemon, gnome-keyring-daemon, openssl and loopback"]
async fn two_devices_over_tls() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let state = Arc::new(Mutex::new(FileState::default()));
    let (addr, worker) = serve(tmp.path(), state.clone())?;
    let a = Device::start(tmp.path(), "first", addr).await?;
    let b = Device::start(tmp.path(), "second", addr).await?;
    let sync = &["sync"];
    let search = &["dict", "search"];
    a.run(&["dict", "add", "银翎测试", "yin ling ce shi"])?;
    a.run(&["dict", "prefer", "ni", "泥", "ni", "pin"])?;
    b.run(&["dict", "phrase", "yd", "远端短语"])?;
    assert_eq!(state.lock().requests, 0);
    a.run(sync)?;
    assert_eq!(state.lock().requests, 2);
    // A redirected GET must stop immediately. A failed conditional write must
    // stop after exactly one GET and one PUT, even for a retryable status.
    for (fault, reason, expected) in [
        (Fault::RedirectGet, "Cannot read from WebDAV", 1),
        (Fault::TruncatedGet, "Download interrupted", 1),
        (Fault::RejectPut, "write failed", 2),
        (Fault::UnavailablePut, "write failed", 2),
    ] {
        state.lock().fault = fault;
        let requests = state.lock().requests;
        b.refuse(sync, reason)?;
        assert_eq!(state.lock().requests - requests, expected, "{fault:?}");
        assert_eq!(state.lock().version, 1);
        let failed = b.run(search)?;
        assert!(failed.contains("远端短语") && !failed.contains("银翎测试"));
    }
    state.lock().fault = Fault::None;
    // Exercise the wire limit before attempting to decrypt an oversized file.
    let original = state.lock().bytes.replace(vec![0; 16 * 1024 * 1024 + 1]);
    let requests = state.lock().requests;
    b.refuse(sync, "Remote file is too large")?;
    assert_eq!(state.lock().requests - requests, 1);
    state.lock().bytes = original;
    b.run(sync)?;
    let result = b.run(search)?;
    assert!(result.contains("银翎测试") && !result.contains("Pin("));
    let before = a.run(search)?;
    state.lock().fault = Fault::WeakTag;
    a.refuse(sync, "ETag")?;
    state.lock().fault = Fault::None;
    a.authorize("other-test-passphrase")?;
    a.refuse(sync, "Incorrect passphrase")?;
    a.authorize("local-test-passphrase")?;
    state.lock().bytes.as_mut().unwrap()[60] ^= 1;
    a.refuse(sync, "integrity check failed")?;
    state.lock().bytes.as_mut().unwrap()[60] ^= 1;
    assert_eq!(state.lock().version, 2);
    assert_eq!(a.run(search)?, before);
    a.run(sync)?;
    assert!(a.run(search)?.contains("远端短语"));
    let id = result
        .lines()
        .find(|line| line.starts_with("w:"))
        .unwrap()
        .split('\t')
        .next()
        .unwrap();
    for (device, note) in [(&a, "first-device"), (&b, "second-device")] {
        device.run(&[
            "dict",
            "add",
            "银翎测试",
            "yin ling ce shi",
            "--id",
            id,
            "--note",
            note,
        ])?;
    }
    a.run(sync)?;
    b.refuse(sync, "Concurrent changes detected")?;
    let conflicts = b.run(&["sync", "conflicts"])?;
    assert!(conflicts.contains("first-device") && conflicts.contains("second-device"));
    b.run(&["sync", "resolve", id, "--remote"])?;
    b.run(sync)?;
    assert!(b.run(search)?.contains("first-device"));
    b.run(&["dict", "delete", id, "--apply"])?;
    b.run(sync)?;
    a.run(sync)?;
    assert!(!a.run(search)?.contains("银翎测试"));
    a.refuse(&["sync", "delete-remote"], "--confirm")?;
    assert!(state.lock().bytes.is_some());
    a.run(&["sync", "delete-remote", "--confirm"])?;
    assert!(state.lock().bytes.is_none());
    assert!(a.run(search)?.contains("远端短语"));
    drop(state);
    worker.join().unwrap()?;
    Ok(())
}
