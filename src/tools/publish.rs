//! Publish a *complete* data generation with a single same-filesystem
//! directory exchange. Never truncate the files backing current mmaps.
use super::{Context, Path, Result, ensure, fs, paths};

const BUILT: &[&str] = &[
    "dictionaries/base.qd",
    "dictionaries/developer.qd",
    "models/zh.qlm",
    "models/zh.qnn",
    "manifest.txt",
    "tatoeba-authors.txt",
];

/// An output that contains other project/user files must never be replaced.
/// Preserve the independently maintained package assets across rebuilds.
fn preserve(root: &Path, relative: &Path, new: &Path) -> Result<()> {
    for item in fs::read_dir(root.join(relative))? {
        let item = item?;
        let path = relative.join(item.file_name());
        let name = path
            .to_str()
            .context("output directory contains an unmanaged file")?;
        if item.file_type()?.is_dir() {
            ensure!(
                matches!(name, "dictionaries" | "models" | "icons"),
                "cannot replace output directory containing an unexpected subdirectory"
            );
            paths::create_dir(&new.join(&path))?;
            preserve(root, &path, new)?;
        } else {
            ensure!(
                item.file_type()?.is_file(),
                "cannot replace output directory containing a non-regular file"
            );
            if matches!(name, "NOTICE.md" | "icons/quills.svg" | "wikimedia.tsv.gz") {
                fs::copy(item.path(), new.join(&path))?;
            } else {
                ensure!(
                    BUILT.contains(&name),
                    "cannot replace output directory containing an unexpected file"
                );
            }
        }
    }
    Ok(())
}

pub fn publish(output: &Path, build: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    ensure!(
        output.file_name().is_some() && !output.is_symlink(),
        "specify a dedicated resource directory"
    );
    let parent = paths::parent(output);
    paths::create_dir(parent)?;
    let next = tempfile::Builder::new()
        .prefix(".quills-data-")
        .tempdir_in(parent)?;
    build(next.path())?;
    let existing = output.try_exists()?;
    if existing {
        preserve(output, Path::new(""), next.path())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in BUILT {
            fs::set_permissions(next.path().join(name), fs::Permissions::from_mode(0o644))?;
        }
        for name in ["", "dictionaries", "models", "icons"] {
            let dir = next.path().join(name);
            if dir.is_dir() {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
                fs::File::open(&dir)?.sync_all()?;
            }
        }
    }
    if existing {
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            renameat_with(CWD, next.path(), CWD, output, RenameFlags::EXCHANGE)
                .context("atomic exchange failed, keeping existing resources")?;
        }
        #[cfg(not(target_os = "linux"))]
        anyhow::bail!("specify a new output directory");
    } else {
        fs::rename(next.path(), output)?;
    }
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    println!("published {}", output.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuild_preserves_wikimedia_attribution() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("resources");
        fs::create_dir(&root)?;
        let credits = root.join("wikimedia.tsv.gz");
        fs::write(&credits, b"credits")?;
        publish(&root, |dir| {
            for name in BUILT {
                let path = dir.join(name);
                fs::create_dir_all(paths::parent(&path))?;
                fs::write(path, b"data")?;
            }
            Ok(())
        })?;
        assert_eq!(fs::read(credits)?, b"credits");
        Ok(())
    }

    #[test]
    fn failed_build_and_foreign_files_never_remove_old_data() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("resources");
        fs::create_dir(&root)?;
        let manifest = root.join("manifest.txt");
        fs::write(&manifest, "old")?;
        assert!(
            publish(&root, |dir| {
                fs::write(dir.join("manifest.txt"), "partial")?;
                anyhow::bail!("interrupted")
            })
            .is_err()
        );
        assert_eq!(fs::read_to_string(&manifest)?, "old");
        fs::write(root.join("private"), "keep")?;
        assert!(publish(&root, |_| Ok(())).is_err());
        assert_eq!(fs::read_to_string(root.join("private"))?, "keep");
        assert_eq!(fs::read_to_string(manifest)?, "old");
        Ok(())
    }
}
