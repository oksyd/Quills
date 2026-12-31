#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(not(target_os = "linux"))]
pub async fn request(
    paths: &crate::paths::AppPaths,
    r: crate::storage::Request,
) -> anyhow::Result<crate::storage::Reply> {
    let (service, writer) = crate::service::Service::start(paths.clone())?;
    let result = service.request(r).await;
    service.stop(writer)?;
    result
}
