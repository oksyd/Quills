use crate::{paths::AppPaths, service::Service};
use anyhow::Result;
use std::time::Duration;
use zbus::Connection;
pub mod management;
pub use management::request;
mod ibus;

pub async fn serve(paths: AppPaths) -> Result<()> {
    let bus = Connection::session().await.ok();
    if let Some(conn) = &bus {
        match conn
            .request_name_with_flags(management::NAME, zbus::fdo::RequestNameFlags::DO_NOT_QUEUE)
            .await
        {
            Ok(_) => {}
            Err(zbus::Error::NameTaken) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    let (service, writer) = Service::start(paths.clone())?;
    if let Some(conn) = &bus {
        management::register(conn, service.clone()).await?;
    } else {
        tracing::warn!("Cannot connect to the session bus. Management is unavailable");
    }
    let runtime = paths.runtime();
    if runtime.is_err() || paths.runtime_dir.is_none() {
        tracing::warn!("Runtime directory unavailable. Trying a private temporary directory");
    }
    let input = tokio::spawn(ibus::run(service.clone()));
    let sync = bus
        .as_ref()
        .map(|_| tokio::spawn(crate::sync::schedule(service.clone())));
    let updates = tokio::spawn(crate::updates::schedule(paths));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _=tokio::signal::ctrl_c()=>{},
        _=terminate.recv()=>{},
        _=session_ended(bus.as_ref())=>{},
    }
    updates.abort();
    let _ = updates.await;
    if let Some(task) = sync {
        task.abort();
        let _ = task.await;
    }
    input.abort();
    let _ = input.await;
    drop(bus);
    service.stop(writer)
}

/// Query the daemon registry without selecting an engine or starting a service.
pub async fn check_ibus() -> Option<bool> {
    const IBUS: Option<&str> = Some("org.freedesktop.IBus");
    tokio::time::timeout(Duration::from_secs(2), async {
        let bus = zbus::connection::Builder::ibus().build().await.ok()?;
        let reply = bus
            .call_method(
                IBUS,
                "/org/freedesktop/IBus",
                IBUS,
                "GetEnginesByNames",
                &(vec!["quills"],),
            )
            .await
            .ok()?;
        let body = reply.body();
        let engines: Vec<zbus::Variant<'_>> = body.deserialize().ok()?;
        Some(!engines.is_empty())
    })
    .await
    .ok()
    .flatten()
}

async fn session_ended(bus: Option<&Connection>) {
    use futures_util::StreamExt;
    if let Some(bus) = bus {
        let mut messages = zbus::MessageStream::from(bus);
        while let Some(Ok(_)) = messages.next().await {}
    } else {
        std::future::pending::<()>().await;
    }
}
