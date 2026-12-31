#[macro_use]
mod i18n;
mod cli;
mod config;
mod engine;
mod paths;
mod platform;
mod service;
#[cfg(target_os = "linux")]
mod settings;
mod storage;
#[cfg(target_os = "linux")]
mod sync;
#[cfg(feature = "tools")]
mod tools;
#[cfg(target_os = "linux")]
mod updates;

use clap::Parser;

fn main() -> std::process::ExitCode {
    let args = cli::Args::parse();
    tracing_subscriber::fmt()
        .with_target(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::io::stderr)
        .init();
    let result = run(args);
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("quills · {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run(args: cli::Args) -> anyhow::Result<()> {
    let paths = paths::AppPaths::resolve()?;
    i18n::set_english(config::Config::load(&paths).0.language == "en");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    #[cfg(target_os = "linux")]
    if matches!(args.command, cli::Command::Settings) {
        return settings::run(paths, &runtime);
    }
    runtime.block_on(cli::run(args.command, paths))
}
