use crate::{
    paths::AppPaths,
    service::Service,
    storage::{Reply, Request},
};
use anyhow::{Context, Result, bail};
use std::{process::Stdio, time::Duration};
use zbus::{Connection, fdo::DBusProxy};

pub const NAME: &str = "org.quills.Management";
const PATH: &str = "/org/quills/Management";
pub struct Management(pub Service);

#[zbus::interface(name = "org.quills.Management")]
impl Management {
    #[zbus(property)]
    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn health(&self) -> (String, u64) {
        self.0.health()
    }

    async fn execute(&self, request: &str) -> zbus::fdo::Result<String> {
        let command = serde_json::from_str::<Request>(request)
            .map_err(|_| zbus::fdo::Error::InvalidArgs(tr!("Invalid management request").into()))?;
        let result = self
            .0
            .request(command)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        serde_json::to_string(&result).map_err(|_| {
            zbus::fdo::Error::Failed(tr!("Could not serialize the management response").into())
        })
    }
}

pub async fn register(bus: &Connection, service: Service) -> Result<()> {
    bus.object_server().at(PATH, Management(service)).await?;
    Ok(())
}

async fn running(bus: &Connection) -> Result<bool> {
    Ok(DBusProxy::new(bus)
        .await?
        .name_has_owner(NAME.try_into()?)
        .await?)
}

// Observing About must never start an engine just to check its version.
pub async fn running_version() -> Option<String> {
    let bus = Connection::session().await.ok()?;
    if !running(&bus).await.ok()? {
        return None;
    }
    let proxy = zbus::Proxy::new(&bus, NAME, PATH, NAME).await.ok()?;
    let version: String = proxy.get_property("Version").await.ok()?;
    semver::Version::parse(&version).ok().map(|v| v.to_string())
}

pub async fn health() -> Option<(String, u64)> {
    let bus = Connection::session().await.ok()?;
    if !running(&bus).await.ok()? {
        return None;
    }
    let reply = bus
        .call_method(Some(NAME), PATH, Some(NAME), "Health", &())
        .await
        .ok()?;
    reply.body().deserialize().ok()
}

pub async fn remote(bus: &Connection, r: &Request) -> Result<Reply> {
    let arg = serde_json::to_string(r)?;
    let response = bus
        .call_method(Some(NAME), PATH, Some(NAME), "Execute", &(arg,))
        .await?;
    let json: String = response.body().deserialize()?;
    Ok(serde_json::from_str(&json)?)
}

pub async fn ensure_service(bus: &Connection) -> Result<()> {
    if !running(bus).await? {
        let mut child = tokio::process::Command::new(std::env::current_exe()?)
            .arg("service")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
    wait_ready(bus, NAME, PATH).await
}

/// Ownership is claimed before loading the dictionary / creating the window.
/// A call sent in that interval may never receive a reply. Only retry the
/// side-effect-free probe, never a management operation.
pub async fn wait_ready(bus: &Connection, name: &str, path: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let probe = bus.call_method(
            Some(name),
            path,
            Some("org.freedesktop.DBus.Introspectable"),
            "Introspect",
            &(),
        );
        if let Ok(Ok(reply)) = tokio::time::timeout(Duration::from_millis(200), probe).await
            && reply
                .body()
                .deserialize::<String>()
                .is_ok_and(|xml| xml.contains(name))
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!(tr!("Timed out waiting for Quills. Run quills doctor"))
}

pub async fn request(paths: &AppPaths, r: Request) -> Result<Reply> {
    if let Ok(bus) = Connection::session().await {
        ensure_service(&bus).await?;
        remote(&bus, &r).await
    } else {
        // Headless recovery follows the same writer, transaction and lock path.
        if matches!(r, Request::SyncPlan(_) | Request::SyncMerge(_)) {
            bail!(tr!("Sync requires a session bus"));
        }
        let (s, writer) = Service::start(paths.clone())
            .context(tr!("Cannot start local management without a session bus"))?;
        let imported = matches!(
            r,
            Request::Import { apply: true, .. } | Request::ImportPhrases { apply: true, .. }
        );
        let mut result = s.request(r).await;
        s.stop(writer)?;
        // A one-shot writer cannot accept a later undo request.
        if imported && let Ok(reply) = &mut result {
            reply.body.clear();
        }
        result
    }
}
