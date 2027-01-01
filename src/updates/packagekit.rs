//! PackageKit owns the transaction and requests authorization through Polkit.
use futures_util::StreamExt;
use std::{path::Path, time::Duration};
use tokio::time::timeout;
use zbus::{Connection, DBusError, OwnedObjectPath, Proxy, proxy::MethodFlags};

#[cfg(test)]
mod tests;

const SERVICE: &str = "org.freedesktop.PackageKit";
const ROOT: &str = "/org/freedesktop/PackageKit";
const TRANSACTION: &str = "org.freedesktop.PackageKit.Transaction";

#[derive(Debug, PartialEq)]
pub enum InstallError {
    Unavailable,
    NotAuthorized,
    Cancelled,
    Busy,
    Dependencies,
    NoSpace,
    InvalidFile,
    Interrupted,
    Request(String),
    Backend(u32),
    Exit(u32),
}

impl From<zbus::Error> for InstallError {
    fn from(error: zbus::Error) -> Self {
        // Keep the D-Bus error name. Free-form details may contain local paths.
        let name = match error {
            zbus::Error::FDO(error) => error.name().to_string(),
            zbus::Error::MethodError(name, ..) => name.to_string(),
            _ => return Self::Interrupted,
        };
        match name.rsplit('.').next().unwrap_or_default() {
            "ServiceUnknown" | "NameHasNoOwner" | "NotSupported" | "ServiceNotFound" => {
                Self::Unavailable
            }
            "AccessDenied" | "Denied" | "RefusedByPolicy" | "NotAuthorized" => Self::NotAuthorized,
            "NoSuchFile" | "PathInvalid" | "MimeTypeNotSupported" => Self::InvalidFile,
            "TransactionExistsWithRole" => Self::Busy,
            "NoReply" | "Disconnected" => Self::Interrupted,
            reason => Self::Request(reason.to_owned()),
        }
    }
}

impl InstallError {
    // PkErrorEnum. Keep unknown codes for diagnostics on newer backends.
    fn backend(code: u32) -> Self {
        match code {
            3 => Self::Unavailable,
            13 => Self::Dependencies,
            17 => Self::Cancelled,
            26 | 65 | 67 => Self::Busy,
            38 | 40 | 42 => Self::InvalidFile,
            46 => Self::NoSpace,
            48 => Self::NotAuthorized,
            _ => Self::Backend(code),
        }
    }
}

pub(super) async fn install(path: &Path) -> Result<(), InstallError> {
    let file = path
        .to_str()
        .filter(|_| path.is_absolute())
        .ok_or(InstallError::InvalidFile)?;
    timeout(Duration::from_secs(600), async {
        let bus = Connection::system()
            .await
            .map_err(|_| InstallError::Unavailable)?;
        transaction(&bus, file).await
    })
    .await
    .unwrap_or(Err(InstallError::Interrupted))
}

async fn transaction(bus: &Connection, file: &str) -> Result<(), InstallError> {
    let manager = Proxy::new(bus, SERVICE, ROOT, SERVICE).await?;
    let path: OwnedObjectPath = manager.call("CreateTransaction", &()).await?;
    let tx = Proxy::new(bus, SERVICE, path, TRANSACTION).await?;
    tx.call::<_, _, ()>("SetHints", &(vec!["interactive=true"],))
        .await?;

    // Subscribe before dispatch. A denial can arrive before the method reply.
    let mut signals = tx.receive_all_signals().await?;
    let mut owner = tx.receive_owner_changed().await?;
    // A GitHub DEB is a local file, not a repository-signed package. Request
    // the normal local-file policy, without reinstall or downgrade flags.
    tx.call_with_flags::<_, _, ()>(
        "InstallFiles",
        MethodFlags::ALLOW_INTERACTIVE_AUTH,
        &(0u64, vec![file]),
    )
    .await?;
    loop {
        let signal = tokio::select! {
            biased;
            signal = signals.next() => signal.ok_or(InstallError::Interrupted)?,
            _ = owner.next() => return Err(InstallError::Interrupted),
        };
        match signal.header().member().map(|m| m.as_str()) {
            Some("ErrorCode") => {
                let (code, _): (u32, &str) = signal.body().deserialize()?;
                return Err(InstallError::backend(code));
            }
            Some("Finished") => {
                let (exit, _runtime): (u32, u32) = signal.body().deserialize()?;
                return match exit {
                    1 => Ok(()), // PK_EXIT_ENUM_SUCCESS
                    3 => Err(InstallError::Cancelled),
                    9 => Err(InstallError::Busy),
                    _ => Err(InstallError::Exit(exit)),
                };
            }
            Some("Destroy") => return Err(InstallError::Interrupted),
            _ => {}
        }
    }
}
