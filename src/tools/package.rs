//! Assemble a native package in a disposable root. Never install files or
//! change the caller's input sources. Only dpkg-deb writes the DEB container.
use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::GzEncoder};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(clap::Parser)]
pub struct Options {
    #[arg(long, default_value = "target/release/quills")]
    binary: PathBuf,
    #[arg(long, default_value = "packaging/dist")]
    output: PathBuf,
}

impl Options {
    pub fn build(self) -> Result<()> {
        build(&self.binary, &self.output)
    }
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}
#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    license: Option<String>,
    manifest_path: PathBuf,
}

// Public revision and contributor links for the bundled language data.
// Keep packaging independent of the corpora used to build that data.
fn wikimedia_sources(resources: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(resources.join("wikimedia.tsv.gz"))?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes))
            == "8bae931a37b8de3d2b67e3301e3e020cce2f8fb682acff5d5c5cd3e7f5a0b829",
        "Wikimedia attribution checksum mismatch"
    );
    Ok(bytes)
}

fn notices(project: &Path) -> Result<Vec<u8>> {
    let meta = Command::new("cargo")
        .current_dir(project)
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--format-version",
            "1",
            "--filter-platform",
            "x86_64-unknown-linux-gnu",
        ])
        .output()?;
    ensure!(
        meta.status.success(),
        "Cannot read locked dependencies. Build the release first."
    );
    let mut meta: Metadata = serde_json::from_slice(&meta.stdout)?;
    meta.packages
        .sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    let mut texts = BTreeMap::new();
    let mut out = GzEncoder::new(Vec::new(), Compression::best());
    writeln!(
        out,
        "Quills · Cargo dependencies (including build dependencies)\nOriginal unmodified sources: https://crates.io/crates/<crate>/<version>\n"
    )?;
    for pkg in meta.packages {
        if pkg.name == "quills" {
            continue;
        }
        let root = pkg
            .manifest_path
            .parent()
            .context("Invalid manifest path")?;
        let mut files = Vec::new();
        for dir in [root.to_owned(), root.join("LICENSES")] {
            if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                continue;
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                let name = path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_ascii_uppercase();
                if entry.file_type()?.is_file()
                    && (name.starts_with("LICENSE")
                        || name.starts_with("LICENCE")
                        || name.starts_with("NOTICE")
                        || name.starts_with("COPYING")
                        || name.starts_with("COPYRIGHT"))
                {
                    files.push(path);
                }
            }
        }
        files.sort();
        writeln!(
            out,
            "{} {} · {}",
            pkg.name,
            pkg.version,
            pkg.license.as_deref().unwrap_or("see upstream")
        )?;
        for file in files {
            let text = fs::read(&file)?;
            let hash = format!("{:x}", Sha256::digest(&text));
            writeln!(out, "  {} [{hash}]", file.strip_prefix(root)?.display())?;
            texts.entry(hash).or_insert(text);
        }
    }
    for (hash, text) in texts {
        writeln!(out, "\n[{hash}]")?;
        out.write_all(&text)?;
        writeln!(out)?;
    }
    Ok(out.finish()?)
}

fn install(root: &Path, name: &str, bytes: &[u8], mode: u32) -> Result<()> {
    let destination = root.join(name);
    fs::create_dir_all(destination.parent().context("Invalid package path")?)?;
    fs::write(&destination, bytes)?;
    fs::set_permissions(&destination, fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn public_dirs(path: &Path) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    for dir in fs::read_dir(path)? {
        let item = dir?;
        if item.file_type()?.is_dir() {
            public_dirs(&item.path())?;
        }
    }
    Ok(())
}

fn build(binary: &Path, output: &Path) -> Result<()> {
    let project = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut elf = [0u8; 20];
    fs::File::open(binary)
        .context("Run cargo build --release --locked first")?
        .read_exact(&mut elf)?;
    ensure!(
        &elf[..6] == b"\x7fELF\x02\x01" && elf[18..20] == [62, 0],
        "Expected an amd64 release executable"
    );
    let help = Command::new(binary).arg("--help").output()?;
    ensure!(
        help.status.success()
            && !String::from_utf8_lossy(&help.stdout)
                .lines()
                .any(|s| s.split_whitespace().next() == Some("tools")),
        "Rebuild the release executable without the tools feature"
    );
    let version = env!("CARGO_PKG_VERSION");
    let control = fs::read_to_string(project.join("packaging/linux/control"))?;
    ensure!(
        control.contains(&format!("Version: {version}\n")),
        "DEB version differs from Cargo.toml"
    );
    let reported = Command::new(binary).arg("--version").output()?;
    ensure!(
        reported.status.success()
            && String::from_utf8_lossy(&reported.stdout).starts_with(&format!("quills {version} ")),
        "Executable version mismatch"
    );
    fs::create_dir_all(output)?;
    let temp = tempfile::tempdir_in(output)?;
    let root = temp.path().join("root");
    install(&root, "DEBIAN/control", control.as_bytes(), 0o644)?;
    install(
        &root,
        "DEBIAN/preinst",
        &fs::read(project.join("packaging/linux/preinst"))?,
        0o755,
    )?;
    install(&root, "usr/bin/quills", &fs::read(binary)?, 0o755)?;
    for (src, dst) in [
        (
            "packaging/linux/quills.xml",
            "usr/share/ibus/component/quills.xml",
        ),
        (
            "packaging/linux/org.quills.Settings.desktop",
            "usr/share/applications/org.quills.Settings.desktop",
        ),
        (
            "resources/icons/quills.svg",
            "usr/share/icons/hicolor/scalable/apps/quills.svg",
        ),
        (
            "resources/tatoeba-authors.txt",
            "usr/share/doc/quills/tatoeba-authors.txt",
        ),
    ] {
        install(&root, dst, &fs::read(project.join(src))?, 0o644)?;
    }
    for file in [
        "metadata.json",
        "extension.js",
        "stylesheet.css",
        "quill-symbolic.svg",
    ] {
        let path = format!("quills@oksyd.github.io/{file}");
        install(
            &root,
            &format!("usr/share/gnome-shell/extensions/{path}"),
            &fs::read(project.join("packaging/linux").join(path))?,
            0o644,
        )?;
    }
    let resources = project.join("resources");
    let copyright = format!(
        "{}\n{}",
        fs::read_to_string(resources.join("NOTICE.md"))?,
        fs::read_to_string(project.join("LICENSE"))?
    );
    install(
        &root,
        "usr/share/doc/quills/copyright",
        copyright.as_bytes(),
        0o644,
    )?;
    let manifest = fs::read_to_string(resources.join("manifest.txt"))?;
    install(
        &root,
        "usr/share/quills/manifest.txt",
        manifest.as_bytes(),
        0o644,
    )?;
    install(
        &root,
        "usr/share/doc/quills/wikimedia.tsv.gz",
        &wikimedia_sources(&resources)?,
        0o644,
    )?;
    for name in [
        "dictionaries/base.qd",
        "dictionaries/developer.qd",
        "models/zh.qlm",
        "models/zh.qnn",
    ] {
        let bytes = fs::read(resources.join(name))?;
        let checksum = format!("{:x}  {name}", Sha256::digest(&bytes));
        ensure!(
            manifest.lines().any(|line| line == checksum),
            "Resource checksum mismatch for {name}"
        );
        install(&root, &format!("usr/share/quills/{name}"), &bytes, 0o644)?;
    }
    install(
        &root,
        "usr/share/doc/quills/dependencies.txt.gz",
        &notices(project)?,
        0o644,
    )?;
    public_dirs(&root)?;
    let name = format!("quills_{version}_amd64.deb");
    let deb = temp.path().join(&name);
    let status = Command::new("dpkg-deb")
        .args([
            "--root-owner-group",
            "--threads-max=4",
            "-Zzstd",
            "-z6",
            "--build",
        ])
        .arg(&root)
        .arg(&deb)
        .env(
            "SOURCE_DATE_EPOCH",
            std::env::var("SOURCE_DATE_EPOCH").unwrap_or_else(|_| "1798588800".into()),
        )
        .status()?;
    ensure!(status.success(), "dpkg-deb failed");
    let sum = format!("{:x}  {name}\n", Sha256::digest(fs::read(&deb)?));
    install(temp.path(), "SHA256SUMS", sum.as_bytes(), 0o644)?;
    fs::rename(deb, output.join(&name))?;
    fs::rename(temp.path().join("SHA256SUMS"), output.join("SHA256SUMS"))?;
    print!("{sum}");
    Ok(())
}
