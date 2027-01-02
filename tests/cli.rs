//! Run the shipping CLI with no inherited desktop or personal directories.
#![cfg(target_os = "linux")]
use anyhow::Result;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn command(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_quills"));
    let bus = format!("unix:path={}/missing", home.display());
    c.env_clear()
        .current_dir(home)
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_DATA_DIRS", home.join("sys"))
        .env("DBUS_SESSION_BUS_ADDRESS", &bus)
        .env("IBUS_ADDRESS", bus);
    c
}

fn ok(c: &mut Command) -> String {
    let out = c.output().expect("CLI must run");
    assert!(
        out.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

// Cargo can put executables outside the checkout via CARGO_TARGET_DIR.
// Give tests requiring the packaged data an explicit read-only source,
// independent of the binary location and the user's installed version.
fn shipped_resources() -> Result<tempfile::TempDir> {
    let share = tempfile::tempdir()?;
    std::os::unix::fs::symlink(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
        share.path().join("quills"),
    )?;
    Ok(share)
}

#[test]
fn first_run_uses_the_system_language_without_changing_input_mode() -> Result<()> {
    let home = tempfile::tempdir()?;
    for (locale, expected) in [
        (vec![], "en"),
        (vec![("LANG", "zh_SG.UTF-8")], "zh"),
        (vec![("LANG", "zh-Hant")], "zh"),
        (vec![("LANG", "fr_FR.UTF-8")], "en"),
        (vec![("LANG", "zhx")], "en"),
        (
            vec![("LANGUAGE", "zh_SG:en"), ("LANG", "en_GB.UTF-8")],
            "zh",
        ),
        (vec![("LANGUAGE", "fr:zh")], "en"),
        (
            vec![("LC_MESSAGES", "en_SG.UTF-8"), ("LANG", "zh_SG.UTF-8")],
            "en",
        ),
        (vec![("LC_ALL", ""), ("LC_MESSAGES", "zh")], "zh"),
        (vec![("LC_ALL", "C"), ("LC_MESSAGES", "zh")], "en"),
    ] {
        let text = ok(command(home.path())
            .envs(locale.iter().copied())
            .arg("config"));
        let config: toml::Table = toml::from_str(&text)?;
        assert_eq!(config["language"].as_str(), Some(expected), "{locale:?}");
        assert_eq!(config["mode"].as_str(), Some("chinese"));
    }
    assert_eq!(fs::read_dir(home.path())?.count(), 0);
    Ok(())
}

#[test]
fn display_language_survives_a_restart_and_a_settings_restore() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let share = shipped_resources()?;
    // Each call starts a new process without a session bus.
    let run = |args: &[&str]| ok(command(home).env("XDG_DATA_DIRS", share.path()).args(args));
    let initial = run(&["status"]);
    assert!(initial.contains("Base entries:"));
    assert_eq!(initial.lines().count(), 1);
    run(&["backup", "original.toml", "--scope", "config"]);
    fs::write(
        home.join("chinese.toml"),
        "language = 'zh'\nmode = 'chinese'\n",
    )?;
    assert!(run(&["config", "chinese.toml"]).contains("设置已保存"));
    let status = run(&["status"]);
    assert!(status.contains("基础词库"));
    assert_eq!(status.lines().count(), 1);
    assert!(run(&["doctor"]).contains("基础词库正常"));
    assert!(run(&["config"]).contains("mode = \"chinese\""));
    assert!(run(&["restore", "original.toml"]).contains("仅预览"));
    assert!(run(&["restore", "original.toml", "--apply"]).contains("Settings saved"));
    let doctor = ok(command(home)
        .env("LANG", "zh_SG.UTF-8")
        .env("XDG_DATA_DIRS", share.path())
        .arg("doctor"));
    assert!(doctor.contains("Base dictionary OK"));
    assert!(run(&["config"]).contains("mode = \"chinese\""));
    Ok(())
}

#[test]
fn xdg_default_invalid_redirected_and_read_only_diagnostics() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().join("打字 用户");
    fs::create_dir(&home)?;
    let original = ok(command(&home).arg("paths"));
    assert!(original.contains(&format!("{}/.local/share/quills", home.display())));
    assert!(original.contains(&format!("{}/.config/quills", home.display())));
    assert!(original.contains(&format!("{}/.local/state/quills", home.display())));
    assert!(original.contains(&format!("{}/.cache/quills", home.display())));
    assert_eq!(ok(command(&home).current_dir("/").arg("paths")), original);
    let mut c = command(&home);
    c.arg("paths");
    for value in ["", "./moving"] {
        for var in [
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_RUNTIME_DIR",
        ] {
            c.env(var, value);
        }
        let actual = ok(&mut c);
        assert_eq!(
            actual.lines().take(7).collect::<Vec<_>>(),
            original.lines().take(7).collect::<Vec<_>>()
        );
    }
    let share = shipped_resources()?;
    let doctor = ok(command(&home)
        .env("XDG_DATA_DIRS", share.path())
        .arg("doctor"));
    assert!(doctor.contains("Base dictionary OK"));
    assert!(doctor.contains("LM v4"));
    assert!(ok(command(&home).arg("sync")).contains("Sync is disabled"));
    assert!(ok(command(&home).args(["clear", "all"])).contains("--apply"));
    let version = ok(command(&home).arg("--version"));
    assert!(version.contains("SQLite v1"));
    assert!(version.contains("model v4"));
    assert_eq!(fs::read_dir(&home)?.count(), 0);

    let runtime = home.join("会话");
    fs::create_dir(&runtime)?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755))?;
    c.env("XDG_RUNTIME_DIR", &runtime);
    assert!(ok(&mut c).contains("temporary directory"));
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    for (var, name) in [
        ("XDG_CONFIG_HOME", "配置"),
        ("XDG_CACHE_HOME", "缓存"),
        ("XDG_DATA_HOME", "数据"),
        ("XDG_STATE_HOME", "状态"),
    ] {
        c.env(var, home.join(name));
    }
    let actual = ok(&mut c);
    for name in ["配置", "缓存", "数据", "状态", "会话"] {
        assert!(actual.contains(&format!("/{name}/quills")));
        assert!(!home.join(name).join("quills").exists());
    }
    Ok(())
}

#[cfg(feature = "tools")]
#[test]
fn measurements_require_models_while_replay_warns_and_continues() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let root = home.join("sys/quills");
    fs::create_dir_all(root.join("dictionaries"))?;
    fs::create_dir_all(root.join("models"))?;
    fs::write(home.join("words.tsv"), "你好\tni hao\t100\n")?;
    fs::write(home.join("sample.tsv"), "word\tnihao\t你好\n")?;
    ok(command(home).args([
        "tools",
        "compile",
        "words.tsv",
        "sys/quills/dictionaries/base.qd",
    ]));

    let reject = |args: &[&str], model: &str| -> Result<()> {
        let out = command(home).arg("tools").args(args).output()?;
        let error = String::from_utf8(out.stderr)?;
        assert!(!out.status.success() && out.stdout.is_empty(), "{args:?}");
        assert!(error.contains(model), "{args:?} {error}");
        Ok(())
    };
    let no_model = || -> Result<()> {
        reject(&["evaluate", "sample.tsv"], "zh.qlm")?;
        reject(&["diagnose", "sample.tsv"], "zh.qlm")?;
        reject(&["benchmark", "--starts", "0", "--events", "1"], "zh.qlm")?;
        assert!(ok(command(home).arg("doctor")).contains("zh.qlm"));
        let replay = command(home).args(["tools", "replay", "nihao"]).output()?;
        assert!(replay.status.success());
        assert!(String::from_utf8(replay.stdout)?.contains("你好"));
        assert!(String::from_utf8(replay.stderr)?.contains("zh.qlm"));
        Ok(())
    };
    no_model()?;
    let model = root.join("models/zh.qlm");
    fs::write(&model, b"damaged")?;
    no_model()?;
    // A valid legacy table with zero records loads without a parse error.
    let end = 28u32.to_le_bytes();
    let mut empty = b"QUILLSLM".to_vec();
    for field in [1, 0, 28, crc32fast::hash(&end), 28] {
        empty.extend_from_slice(&field.to_le_bytes());
    }
    fs::write(&model, empty)?;
    no_model()?;

    fs::write(home.join("train.txt"), "你好\n")?;
    ok(command(home).args(["tools", "train", "train.txt", "sys/quills/models/zh.qlm"]));
    assert!(!ok(command(home).arg("doctor")).contains("zh.qlm"));
    assert!(ok(command(home).args(["tools", "evaluate", "sample.tsv"])).contains("top1=100.00%"));
    reject(&["evaluate", "sample.tsv", "--rerank"], "zh.qnn")?;
    reject(&["benchmark", "--starts", "0", "--rerank"], "zh.qnn")?;
    Ok(())
}

#[test]
fn user_data_does_not_override_installed_resources_through_a_symlink() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let data = root.join("个人数据");
    let alias = root.join("alias");
    let share = root.join("只读资源");
    fs::create_dir_all(data.join("quills"))?;
    fs::create_dir_all(share.join("quills"))?;
    std::os::unix::fs::symlink(&data, &alias)?;
    let result = ok(command(root)
        .env("XDG_DATA_HOME", &data)
        .env(
            "XDG_DATA_DIRS",
            std::env::join_paths([&alias, &data, &share])?,
        )
        .arg("paths"));
    assert!(result.contains(&format!("resource_dir = {}/quills", share.display())));
    assert_eq!(fs::read_dir(data.join("quills"))?.count(), 0);
    Ok(())
}

#[test]
fn import_rime_and_round_trip_multiline_phrases_offline() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let run = |args: &[&str]| ok(command(home).args(args));
    fs::write(
        home.join("words.dict.yaml"),
        "# Rime dictionary\n---\nname: demo\n...\n羽毛\tyu mao\t36\n",
    )?;
    assert!(run(&["dict", "import", "words.dict.yaml"]).contains("New: 1"));
    assert!(!run(&["dict", "search"]).contains("羽毛"));
    run(&["dict", "import", "words.dict.yaml", "--apply"]);
    assert!(run(&["dict", "search", "羽毛"]).contains("yu mao"));
    run(&["dict", "phrase", "msg", "Line one\nLine two"]);
    run(&["dict", "export", "phrases.jsonl", "--phrases"]);
    let file = fs::read_to_string(home.join("phrases.jsonl"))?;
    assert_eq!(file.lines().count(), 1);
    assert!(!file.contains("羽毛") && !file.contains("\"id\""));
    let fresh = home.join("fresh");
    fs::create_dir(&fresh)?;
    fs::write(fresh.join("messages.jsonl"), &file)?;
    let import = |apply: bool| {
        let mut cmd = command(&fresh);
        cmd.args(["dict", "import", "messages.jsonl", "--phrases"]);
        if apply {
            cmd.arg("--apply");
        }
        ok(&mut cmd)
    };
    let summary = import(false);
    assert!(summary.contains("Preview only") && !summary.contains("Line one"));
    assert!(!ok(command(&fresh).args(["dict", "search"])).contains("Line one"));
    import(true);
    assert!(ok(command(&fresh).args(["dict", "search"])).contains("Line one\nLine two"));
    Ok(())
}

#[test]
fn offline_cli_backup_and_recovery_in_a_new_home() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let run = |args: &[&str]| ok(command(home).args(args));
    fs::write(
        home.join("输入.tsv"),
        "手工测试\tshou gong ce shi\t200\t备注\n",
    )?;
    assert!(run(&["dict", "import", "输入.tsv"]).contains("Preview only"));
    assert!(!run(&["dict", "search"]).contains("手工测试"));
    run(&["dict", "import", "输入.tsv", "--apply"]);
    run(&["dict", "export", "输出.tsv"]);
    assert_eq!(
        fs::read(home.join("输入.tsv"))?,
        fs::read(home.join("输出.tsv"))?
    );
    assert!(
        !command(home)
            .args(["dict", "export", "输出.tsv"])
            .output()?
            .status
            .success()
    );
    run(&["dict", "phrase", "dz", "Print “$(echo text)” verbatim"]);
    run(&["dict", "prefer", "ni", "泥", "ni", "pin"]);
    run(&["backup", "snapshot.db"]);
    run(&["clear", "all", "--apply"]);
    assert!(!run(&["dict", "search"]).contains("手工测试"));
    let recover = home.join("另一个用户");
    fs::create_dir(&recover)?;
    let restore = |args: &[&str]| ok(command(&recover).args(args));
    assert!(restore(&["restore", "../snapshot.db"]).contains("Preview only"));
    assert!(!restore(&["dict", "search"]).contains("手工测试"));
    restore(&["restore", "../snapshot.db", "--apply"]);
    fs::create_dir_all(recover.join(".cache/quills"))?;
    fs::remove_dir_all(recover.join(".cache/quills"))?;
    let result = restore(&["dict", "search"]);
    assert!(result.contains("手工测试"));
    assert!(result.contains("$(echo text)"));
    assert!(result.contains("Pin(0)"));
    fs::write(recover.join("settings.toml"), "page_size=7\n")?;
    restore(&["config", "settings.toml"]);
    assert!(restore(&["config"]).contains("page_size = 7"));
    for (name, mode) in [
        (".local/share/quills", 0o700),
        (".local/share/quills/user.db", 0o600),
        (".config/quills", 0o700),
        (".config/quills/config.toml", 0o600),
    ] {
        assert_eq!(
            recover.join(name).metadata()?.permissions().mode() & 0o777,
            mode
        );
    }
    Ok(())
}

#[test]
fn read_only_install_and_inaccessible_data_keep_diagnostics_available() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let root = home.join("sys/quills");
    fs::create_dir_all(root.join("dictionaries"))?;
    fs::write(root.join("dictionaries/base.qd"), b"invalid")?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o555))?;
    assert!(ok(command(home).arg("doctor")).contains("missing or damaged"));
    assert_eq!(fs::read_dir(&root)?.count(), 1);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    fs::remove_dir_all(root)?;
    let data = home.join("only-readable");
    fs::create_dir(&data)?;
    fs::set_permissions(&data, fs::Permissions::from_mode(0o555))?;
    let share = shipped_resources()?;
    let status = ok(command(home)
        .env("XDG_DATA_DIRS", share.path())
        .env("XDG_DATA_HOME", &data)
        .arg("status"));
    assert!(status.contains("Personal data unavailable"));
    assert!(!status.contains("Base entries: 0"));
    assert!(!home.join(".local/share/quills/user.db").exists());
    fs::set_permissions(data, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn release_metadata_matches_the_cli_version() {
    let version = env!("CARGO_PKG_VERSION");
    assert!(include_str!("../packaging/linux/control").contains(&format!("Version: {version}\n")));
    assert!(
        include_str!("../packaging/linux/quills.xml")
            .contains(&format!("<version>{version}</version>"))
    );
    assert!(include_str!("../resources/manifest.txt").starts_with(&format!("quills {version}\n")));
}
