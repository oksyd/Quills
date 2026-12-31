//! Directory discovery has no side effects, including on first launch.
use anyhow::{Context, Result, ensure};
use directories::ProjectDirs;
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

// Paths are resolved before config.toml selects the display language.
#[derive(Debug, Clone)]
struct PathNote {
    key: Option<&'static str>,
    label: fn() -> &'static str,
}

impl PathNote {
    fn message(label: fn() -> &'static str) -> Self {
        Self { key: None, label }
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub runtime_dir: Option<PathBuf>,
    pub log_dir: PathBuf,
    pub resource_dir: PathBuf,
    notes: Vec<PathNote>,
}

impl AppPaths {
    pub fn resolve() -> Result<Self> {
        let exe = env::current_exe().context(tr!("Cannot locate the executable"))?;
        let install = exe
            .parent()
            .context(tr!("Cannot locate the installation directory"))?;
        #[cfg(windows)]
        {
            let project = ProjectDirs::from("", "", "Quills")
                .context(tr!("Cannot access Windows Known Folders"))?;
            return Self::windows(project.config_dir(), project.data_local_dir(), install);
        }
        #[cfg(target_os = "macos")]
        {
            let project = ProjectDirs::from_path("org.quills.Quills".into())
                .context(tr!("Cannot access the user domain"))?;
            return Self::mac(project.data_dir(), project.cache_dir(), install);
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let p = ProjectDirs::from("", "", "quills")
                .context(tr!("Cannot locate user directories"))?;
            let state_dir = p
                .state_dir()
                .context(tr!("Cannot locate the state directory"))?
                .to_owned();
            let mut notes = vec![];
            for key in [
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_STATE_HOME",
                "XDG_CACHE_HOME",
                "XDG_RUNTIME_DIR",
            ] {
                notes.push(PathNote {
                    key: Some(key),
                    label: match env::var_os(key) {
                        Some(v) if Path::new(&v).is_absolute() => || tr!("Environment variable"),
                        Some(_) => || tr!("Ignored empty or relative path"),
                        None => || tr!("System default"),
                    },
                });
            }
            let runtime_dir = p
                .runtime_dir()
                .filter(|d| {
                    d.parent().is_some_and(private_owned)
                        && (!d.try_exists().unwrap_or(true) || private_owned(d))
                })
                .map(Path::to_owned);
            if runtime_dir.is_none() {
                notes.push(PathNote::message(|| tr!("Runtime directory missing or insecure. A private temporary directory will be created as needed")));
            }
            let mut roots: Vec<_> =
                env::split_paths(&env::var_os("XDG_DATA_DIRS").unwrap_or_default())
                    .filter(|p| p.is_absolute())
                    .collect();
            if roots.is_empty() {
                roots = vec!["/usr/local/share".into(), "/usr/share".into()];
            }
            let home_data = p.data_dir().canonicalize().ok();
            let separate = |dir: &Path| {
                dir != p.data_dir()
                    && !home_data
                        .as_ref()
                        .is_some_and(|home| dir.canonicalize().is_ok_and(|d| d == *home))
            };
            let mut resources = roots
                .iter()
                .map(|d| d.join("quills"))
                .filter(|d| separate(d));
            let fallback = resources.clone().next();
            let mut resource_dir = resources.find(|d| d.is_dir());
            // Only Cargo build trees get a source-resource fallback. Never search cwd.
            if resource_dir.is_none() {
                for dir in install.ancestors().take(4) {
                    if dir.file_name().is_some_and(|n| n == "target")
                        && let Some(root) = dir.parent()
                        && root.join("Cargo.toml").is_file()
                        && root.join("resources").is_dir()
                        && separate(&root.join("resources"))
                    {
                        resource_dir = Some(root.join("resources"));
                        notes.push(PathNote::message(|| {
                            tr!("Development build using read-only resources from the source tree")
                        }));
                        break;
                    }
                }
            }
            let result = Self {
                config_dir: p.config_dir().to_owned(),
                data_dir: p.data_dir().to_owned(),
                cache_dir: p.cache_dir().to_owned(),
                log_dir: state_dir.join("logs"),
                state_dir,
                runtime_dir,
                resource_dir: resource_dir
                    .or(fallback)
                    .or_else(|| {
                        ["/usr/local/share/quills", "/usr/share/quills"]
                            .into_iter()
                            .map(PathBuf::from)
                            .find(|p| separate(p))
                    })
                    .context(tr!(
                        "The system resource directory overlaps the user data directory"
                    ))?,
                notes,
            };
            ensure!(
                result.config_dir.is_absolute()
                    && result.data_dir.is_absolute()
                    && result.state_dir.is_absolute()
                    && result.cache_dir.is_absolute(),
                "{}",
                tr!("User directories must have absolute paths")
            );
            Ok(result)
        }
    }

    #[cfg(any(windows, test))]
    fn windows(config: &Path, data: &Path, install: &Path) -> Result<Self> {
        let local = data.parent().context(tr!("Invalid local directory"))?;
        Ok(Self {
            config_dir: config.into(),
            data_dir: data.into(),
            state_dir: local.join("state"),
            cache_dir: local.join("cache"),
            log_dir: local.join("logs"),
            runtime_dir: None,
            resource_dir: install.join("resources"),
            notes: vec![PathNote::message(|| {
                tr!("Known Folders · Private temporary directory created as needed")
            })],
        })
    }

    #[cfg(any(target_os = "macos", test))]
    fn mac(support: &Path, cache: &Path, install: &Path) -> Result<Self> {
        let library = support
            .parent()
            .and_then(Path::parent)
            .context(tr!("Invalid user domain"))?;
        Ok(Self {
            config_dir: support.into(),
            data_dir: support.into(),
            state_dir: support.join("state"),
            cache_dir: cache.into(),
            log_dir: library.join("Logs/org.quills.Quills"),
            runtime_dir: None,
            resource_dir: install
                .parent()
                .context(tr!("Invalid application bundle"))?
                .join("Resources"),
            notes: vec![PathNote::message(|| {
                tr!("Application Support · Private temporary directory created as needed")
            })],
        })
    }

    pub fn database(&self) -> PathBuf {
        self.data_dir.join("user.db")
    }
    pub fn config(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }
    pub fn runtime(&self) -> Result<tempfile::TempDir> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("quills-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        if let Some(path) = &self.runtime_dir {
            create_dir(path)?;
            #[cfg(unix)]
            ensure!(private_owned(path), "{}", tr!("Insecure runtime directory"));
            return Ok(builder.tempdir_in(path)?);
        }
        let tmp = env::temp_dir();
        ensure!(tmp.is_absolute(), "{}", tr!("Invalid temporary directory"));
        Ok(builder.tempdir_in(tmp)?)
    }

    pub fn describe(&self) -> String {
        let mut lines = vec![];
        for (name, path) in [
            ("config_dir", &self.config_dir),
            ("data_dir", &self.data_dir),
            ("state_dir", &self.state_dir),
            ("cache_dir", &self.cache_dir),
            ("log_dir", &self.log_dir),
            ("resource_dir", &self.resource_dir),
        ] {
            lines.push(format!("{name} = {}", path.display()));
        }
        lines.push(format!(
            "runtime_dir = {}",
            self.runtime_dir.as_deref().map_or_else(
                || tr!("temporary directory (on demand)").to_owned(),
                |p| p.display().to_string()
            )
        ));
        for note in &self.notes {
            let label = (note.label)();
            lines.push(match note.key {
                Some(key) => format!("{key} = {label}"),
                None => label.to_owned(),
            });
        }
        lines.join("\n")
    }
}

#[cfg(unix)]
fn private_owned(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.symlink_metadata().is_ok_and(|m| {
        m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o777 == 0o700
    })
}

pub fn create_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .with_context(|| tf!("Cannot create directory {}", path.display()))?;
    Ok(())
}

pub fn open_private(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options
        .open(path)
        .with_context(|| tf!("Cannot open {}", path.display()))
}

pub fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub fn atomic_write(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    let dir = parent(path);
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .context(tr!("Cannot create a temporary file in the same directory"))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)
            .context(tr!("Write failed. The destination may already exist"))?;
    }
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
pub fn fixture(root: &Path) -> AppPaths {
    AppPaths {
        config_dir: root.join("配置"),
        data_dir: root.join("个人 数据"),
        cache_dir: root.join("cache"),
        state_dir: root.join("state"),
        log_dir: root.join("logs"),
        runtime_dir: None,
        resource_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
        notes: vec![],
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redirected_folders() {
        let p = AppPaths::windows(
            Path::new("漫游 配置/Quills/config"),
            Path::new("本机/Quills/data"),
            Path::new("安装"),
        )
        .unwrap();
        assert_eq!(p.database(), Path::new("本机/Quills/data/user.db"));
        assert_eq!(p.config(), Path::new("漫游 配置/Quills/config/config.toml"));
        assert_eq!(p.log_dir, Path::new("本机/Quills/logs"));
        let p = AppPaths::mac(
            Path::new("容器/Library/Application Support/org.quills.Quills"),
            Path::new("容器/Library/Caches/org.quills.Quills"),
            Path::new("Quills.app/Contents/MacOS"),
        )
        .unwrap();
        assert_eq!(p.resource_dir, Path::new("Quills.app/Contents/Resources"));
        assert_eq!(p.log_dir, Path::new("容器/Library/Logs/org.quills.Quills"));
    }
}
