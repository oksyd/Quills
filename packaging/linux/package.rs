//! Build-only entry point for the same packager as `quills tools package`.
#[cfg(target_os = "linux")]
#[path = "../../src/tools/package.rs"]
mod package;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use clap::Parser;
    package::Options::parse().build()
}

#[cfg(not(target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("DEB packaging requires Linux")
}
