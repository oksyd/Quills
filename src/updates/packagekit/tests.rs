use super::*;
use anyhow::Result;
use std::{fs, process::Stdio};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};
use zbus::{
    connection::Builder,
    message::{Flags, Header},
    object_server::SignalEmitter,
};

const TX: &str = "/org/freedesktop/PackageKit/transactions/1";

struct Manager;

#[zbus::interface(name = "org.freedesktop.PackageKit")]
impl Manager {
    fn create_transaction(&self) -> OwnedObjectPath {
        TX.try_into().unwrap()
    }
}

#[derive(Default)]
struct Transaction {
    interactive: bool,
}

#[zbus::interface(name = "org.freedesktop.PackageKit.Transaction")]
impl Transaction {
    fn set_hints(&mut self, hints: Vec<String>) {
        self.interactive = hints.iter().any(|h| h == "interactive=true");
    }

    async fn install_files(
        &mut self,
        flags: u64,
        files: Vec<String>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        if !std::mem::take(&mut self.interactive)
            || !header
                .primary()
                .flags()
                .contains(Flags::ALLOW_INTERACTIVE_AUTH)
            || flags != 0
            || files.len() != 1
        {
            return Err(zbus::fdo::Error::InvalidArgs(
                "unexpected install request".into(),
            ));
        }
        // Emit before returning to expose a subscription race in the client.
        let exit = match files[0].as_str() {
            "/cache with spaces/update.deb" => 1u32,
            "/cancel.deb" => 3,
            "/fail.deb" => 2,
            "/denied.deb" => {
                emitter
                    .emit(TRANSACTION, "ErrorCode", &(48u32, "private details"))
                    .await?;
                2
            }
            "/lost.deb" => return Ok(emitter.emit(TRANSACTION, "Destroy", &()).await?),
            "/restart.deb" => {
                emitter.connection().release_name(SERVICE).await?;
                return Ok(());
            }
            _ => return Err(zbus::fdo::Error::AccessDenied("private details".into())),
        };
        emitter
            .emit(TRANSACTION, "Finished", &(exit, 100u32))
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn only_a_successful_transaction_confirms_installation() -> Result<()> {
    // Private bus with no activation directories or access to the system service.
    let root = tempfile::tempdir()?;
    let config = root.path().join("bus.conf");
    fs::write(
        &config,
        format!(
            r#"<busconfig><apparmor mode="disabled"/><listen>unix:path={}/bus</listen><auth>EXTERNAL</auth>
        <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/>
        <allow own="*"/></policy></busconfig>"#,
            root.path().display()
        ),
    )?;
    let mut daemon = Command::new("dbus-daemon")
        .arg(format!("--config-file={}", config.display()))
        .args(["--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut address = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut address)
        .await?;
    let client = Builder::address(address.trim()).build().await?;
    assert_eq!(
        transaction(&client, "/missing.deb").await,
        Err(InstallError::Unavailable)
    );
    let _service = Builder::address(address.trim())
        .serve_at(ROOT, Manager)
        .serve_at(TX, Transaction::default())
        .name(SERVICE)
        .build()
        .await?;
    for (file, expected) in [
        ("/denied.deb", Err(InstallError::NotAuthorized)),
        ("/refused.deb", Err(InstallError::NotAuthorized)),
        ("/cancel.deb", Err(InstallError::Cancelled)),
        ("/fail.deb", Err(InstallError::Exit(2))),
        ("/lost.deb", Err(InstallError::Interrupted)),
        ("/cache with spaces/update.deb", Ok(())),
        ("/restart.deb", Err(InstallError::Interrupted)),
    ] {
        let result = timeout(Duration::from_secs(3), transaction(&client, file)).await?;
        assert_eq!(result, expected, "{file}");
    }
    daemon.kill().await?;
    Ok(())
}

#[test]
fn distinguishes_actionable_package_errors_and_preserves_unknown_codes() {
    for (code, expected) in [
        (13, InstallError::Dependencies),
        (17, InstallError::Cancelled),
        (26, InstallError::Busy),
        (42, InstallError::InvalidFile),
        (46, InstallError::NoSpace),
        (48, InstallError::NotAuthorized),
        (999, InstallError::Backend(999)),
    ] {
        assert_eq!(InstallError::backend(code), expected);
    }
}
