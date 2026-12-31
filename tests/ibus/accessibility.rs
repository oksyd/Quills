//! Inspect the settings window's accessibility tree on a private AT-SPI bus.
use super::*;
use std::collections::VecDeque;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
type Node = (String, OwnedObjectPath);
type Tree = Vec<(String, Node)>;

async fn tree(conn: &Connection) -> Result<Tree> {
    let mut nodes = vec![];
    let mut queue = VecDeque::from([(
        "org.a11y.atspi.Registry".to_owned(),
        OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root")?,
    )]);
    while let Some((owner, path)) = queue.pop_front() {
        ensure!(nodes.len() < 512, "unexpected AT-SPI tree size");
        let props = conn
            .call_method(
                Some(owner.as_str()),
                path.as_str(),
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(ACCESSIBLE, "Name"),
            )
            .await?;
        let body = props.body();
        let Variant::Str(name) = body.deserialize()? else {
            anyhow::bail!("unexpected AT-SPI name type");
        };
        let children: Vec<Node> = conn
            .call_method(
                Some(owner.as_str()),
                path.as_str(),
                Some(ACCESSIBLE),
                "GetChildren",
                &(),
            )
            .await?
            .body()
            .deserialize()?;
        queue.extend(children);
        nodes.push((name.to_string(), (owner, path)));
    }
    Ok(nodes)
}

async fn wait_page(conn: &Connection, expected: &[&str]) -> Result<Tree> {
    let start = Instant::now();
    loop {
        // The toolkit may invalidate object paths in the middle of a page change.
        sleep(Duration::from_millis(100)).await;
        let result = tree(conn).await;
        if let Ok(nodes) = &result
            && expected
                .iter()
                .all(|label| nodes.iter().any(|(name, _)| name == label))
        {
            return result;
        }
        if start.elapsed() > Duration::from_secs(6) {
            let labels: Vec<_> = result?.into_iter().map(|(name, _)| name).collect();
            anyhow::bail!("expected {expected:?}, got {labels:?}");
        }
    }
}

async fn activate_control(conn: &Connection, nodes: &Tree, label: &str) -> Result<()> {
    for (_, (owner, path)) in nodes.iter().filter(|(name, _)| name == label) {
        if let Ok(reply) = conn
            .call_method(
                Some(owner.as_str()),
                path.as_str(),
                Some("org.a11y.atspi.Action"),
                "DoAction",
                &(0i32,),
            )
            .await
            && reply.body().deserialize::<bool>()?
        {
            return Ok(());
        }
    }
    anyhow::bail!("no accessible default action on {label}")
}

// A control may switch pages before the service completes its atomic write.
// Check the value on disk rather than waiting for a transient status message.
async fn persisted(
    path: &Path,
    key: &str,
    expected: impl Into<toml::Value>,
) -> Result<toml::Table> {
    let expected = expected.into();
    wait_for(path).await?;
    let start = Instant::now();
    loop {
        let saved: toml::Table = toml::from_str(&fs::read_to_string(path)?)?;
        if saved.get(key) == Some(&expected) {
            return Ok(saved);
        }
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "setting {key} was not saved as {expected}"
        );
        sleep(Duration::from_millis(60)).await;
    }
}

// GetState returns a pair of 32-bit words. ATSPI_STATE_FOCUSED is bit 12.
// Follow real Tab focus instead of hard-coding a tab count, as the practice
// field adds and removes controls when the composition changes.
async fn tab_to(
    conn: &Connection,
    keys: &impl Fn(&[&str]) -> Result<()>,
    label: &str,
) -> Result<()> {
    let nodes = wait_page(conn, &[label]).await?;
    for _ in 0..32 {
        for (_, (owner, path)) in nodes.iter().filter(|(name, _)| name == label) {
            let state: Vec<u32> = conn
                .call_method(
                    Some(owner.as_str()),
                    path.as_str(),
                    Some(ACCESSIBLE),
                    "GetState",
                    &(),
                )
                .await?
                .body()
                .deserialize()?;
            if state.first().is_some_and(|word| word & (1 << 12) != 0) {
                return Ok(());
            }
        }
        keys(&["key", "Tab"])?;
        sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("cannot reach {label} using Tab")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private AT-SPI bus, Xvfb and software rendering"]
async fn screen_reader() -> Result<()> {
    for check in [Check::Chinese, Check::English] {
        timeout(Duration::from_secs(30), check_controls(check)).await??;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "keyboard navigation on a private Xvfb display, AT-SPI and xdotool"]
async fn keyboard_practice() -> Result<()> {
    timeout(Duration::from_secs(30), check_controls(Check::Keyboard)).await?
}

enum Check {
    Keyboard,
    Chinese,
    English,
}

async fn check_controls(check: Check) -> Result<()> {
    // Enable global learning in the practice test so an accidental learning
    // event cannot be hidden by the global switch.
    let keyboard = matches!(check, Check::Keyboard);
    let mut rig = launch(keyboard).await?;
    let dir = rig.tmp.path();
    let chinese = matches!(check, Check::Chinese);
    if chinese {
        let file = dir.join("chinese.toml");
        fs::write(&file, "language = \"zh\"\nlearning = false\n")?;
        ensure!(
            isolated(BINARY, dir)
                .arg("config")
                .arg(&file)
                .output()?
                .status
                .success()
        );
    }
    let (_server, display) = panel::xvfb(dir)?;
    let app = |name: &str| {
        let mut cmd = isolated(name, dir);
        cmd.env("DISPLAY", &display)
            .env("GSETTINGS_BACKEND", "memory")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env_remove("NO_AT_BRIDGE");
        cmd
    };
    let mut launcher = Process(
        app("/usr/libexec/at-spi-bus-launcher")
            .args(["--launch-immediately", "--a11y=1", "--screen-reader=1"])
            .spawn()?,
    );
    let session = Builder::address(format!("unix:path={}/session", dir.display()).as_str())
        .build()
        .await?;
    let address = loop {
        if let Ok(reply) = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await
        {
            break reply.body().deserialize::<String>()?;
        }
        ensure!(launcher.0.try_wait()?.is_none(), "AT-SPI bus did not start");
        sleep(Duration::from_millis(40)).await;
    };
    ensure!(address.starts_with(&format!("unix:path={}/", dir.display())));
    let bus = Builder::address(address.as_str()).build().await?;
    // Give the app picker one deterministic launcher. No desktop from the
    // ambient session should be needed to create or edit a rule.
    let launchers = dir.join("share/applications");
    fs::create_dir_all(&launchers)?;
    fs::write(
        launchers.join("org.quills.Example.desktop"),
        "[Desktop Entry]\nType=Application\nName=Sample Editor\n",
    )?;
    let window = Process(
        app(BINARY)
            .env("XDG_DATA_DIRS", dir.join("share"))
            .arg("settings")
            .spawn()?,
    );
    let label = |[zh, en]: [&'static str; 2]| if chinese { zh } else { en };
    let practice = label(["拼音练习", "Pinyin practice"]);
    let dark = label(["深色", "Dark"]);
    let system = label(["跟随系统", "System"]);
    let apps = label(["应用偏好", "App preferences"]);
    let privacy = label(["隐私与同步", "Privacy & sync"]);
    let about = label(["关于与更新", "About & updates"]);
    let back = label(["返回常规", "Back to General"]);
    let private = label(["隐私模式", "Private mode"]);
    let general = [practice, dark, system, apps, privacy, about];
    let mut current = wait_page(&bus, &general).await?;
    let obsolete = [
        label(["更多", "More"]),
        label(["保存设置", "Save settings"]),
        label(["撤销更改", "Revert"]),
    ];
    ensure!(
        !current.iter().any(|(n, _)| obsolete.contains(&n.as_str())),
        "obsolete navigation or manual save controls"
    );
    let config = dir.join("cfg/quills/config.toml");
    if keyboard {
        // Target only the window on the fresh private display. Never use the
        // ambient display, clipboard or a real application window.
        let keys = |args: &[&str]| -> Result<()> {
            ensure!(
                app("xdotool").args(args).status()?.success(),
                "Xvfb keyboard input"
            );
            Ok(())
        };
        use x11rb::connection::Connection as _;
        let (x, screen) = x11rb::connect(Some(&display))?;
        let windows = panel::settings_windows(&x, x.setup().roots[screen].root)?;
        let [id] = windows.as_slice() else {
            anyhow::bail!("expected an isolated settings window");
        };
        keys(&["windowfocus", &id.to_string()])?;
        tab_to(&bus, &keys, privacy).await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &[private, back]).await?;
        tab_to(&bus, &keys, private).await?;
        keys(&["key", "space"])?;
        wait_page(&bus, &["Paused"]).await?;
        let paused = persisted(&config, "privacy", true).await?;
        assert_eq!(paused["learning"].as_bool(), Some(true));
        tab_to(&bus, &keys, private).await?;
        keys(&["key", "space"])?;
        persisted(&config, "privacy", false).await?;
        tab_to(&bus, &keys, back).await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &general).await?;
        tab_to(&bus, &keys, practice).await?;
        keys(&["key", "n", "i", "h", "a", "o", "space"])?;
        wait_page(&bus, &["你好", "Clear"]).await?;
        tab_to(&bus, &keys, dark).await?;
        keys(&["key", "space"])?;
        let saved = persisted(&config, "dark", true).await?;
        assert_eq!(saved["follow_system"].as_bool(), Some(false));
        assert_eq!(saved["learning"].as_bool(), Some(true));
        assert_eq!(saved["privacy"].as_bool(), Some(false));
        drop(window);
        terminate(&mut rig.service)?;
        let db = rusqlite::Connection::open(dir.join("data/quills/user.db"))?;
        let count: i64 = db.query_row("SELECT count(*) FROM word_stats", [], |r| r.get(0))?;
        assert_eq!(count, 0);
        return Ok(());
    }

    if chinese {
        // The first activation must not reset the page or write the file.
        // After confirmation, only General changes. Restore the UI language
        // through the same segmented control available to the user.
        let original = fs::read(&config)?;
        activate_control(&bus, &current, "本页恢复默认").await?;
        current = wait_page(&bus, &["本页恢复默认", practice]).await?;
        assert_eq!(fs::read(&config)?, original);
        activate_control(&bus, &current, "本页恢复默认").await?;
        current = wait_page(&bus, &["Pinyin practice", "System", "简体中文"]).await?;
        let reset = persisted(&config, "language", "en").await?;
        assert_eq!(reset["learning"].as_bool(), Some(false));
        activate_control(&bus, &current, "简体中文").await?;
        current = wait_page(&bus, &general).await?;
        persisted(&config, "language", "zh").await?;
    }

    activate_control(&bus, &current, dark).await?;
    let explicit = persisted(&config, "dark", true).await?;
    assert_eq!(explicit["follow_system"].as_bool(), Some(false));
    current = wait_page(&bus, &general).await?;
    activate_control(&bus, &current, system).await?;
    persisted(&config, "follow_system", true).await?;
    current = wait_page(&bus, &general).await?;
    activate_control(&bus, &current, dark).await?;

    // Use the links on General and the back control on each child page.
    let add_app = label(["添加应用", "Add application"]);
    let save_rule = label(["保存规则", "Save rule"]);
    activate_control(&bus, &current, apps).await?;
    current = wait_page(&bus, &[add_app, back]).await?;
    activate_control(&bus, &current, add_app).await?;
    current = wait_page(&bus, &["Sample Editor"]).await?;
    activate_control(&bus, &current, "Sample Editor").await?;
    current = wait_page(&bus, &[save_rule]).await?;
    activate_control(&bus, &current, save_rule).await?;
    let rule = "Sample Editor · org.quills.Example";
    current = wait_page(&bus, &[rule]).await?;
    activate_control(&bus, &current, rule).await?;
    current = wait_page(&bus, &[label(["移除规则", "Remove rule"]), back]).await?;
    activate_control(&bus, &current, back).await?;

    current = wait_page(&bus, &general).await?;
    activate_control(&bus, &current, privacy).await?;
    let learning = label(["自动学习常用词", "Learn frequently used words"]);
    current = wait_page(&bus, &[private, learning, back]).await?;
    activate_control(&bus, &current, learning).await?;
    persisted(&config, "learning", true).await?;
    current = wait_page(&bus, &[private]).await?;
    activate_control(&bus, &current, private).await?;
    current = wait_page(&bus, &[private, label(["已暂停", "Paused"])]).await?;
    let paused = persisted(&config, "privacy", true).await?;
    assert_eq!(paused["learning"].as_bool(), Some(true));
    activate_control(&bus, &current, private).await?;
    let resumed = persisted(&config, "privacy", false).await?;
    assert_eq!(resumed["learning"].as_bool(), Some(true));
    current = wait_page(&bus, &[learning, back]).await?;
    activate_control(&bus, &current, learning).await?;
    persisted(&config, "learning", false).await?;
    activate_control(&bus, &current, back).await?;

    current = wait_page(&bus, &general).await?;
    activate_control(&bus, &current, about).await?;
    let diagnostics = label(["查看诊断", "Diagnostics"]);
    let report = label(["诊断报告", "Diagnostic report"]);
    current = wait_page(
        &bus,
        &[label(["自动更新", "Automatic updates"]), diagnostics],
    )
    .await?;
    ensure!(!current.iter().any(|(n, _)| n == report));
    activate_control(&bus, &current, diagnostics).await?;
    current = wait_page(&bus, &[report, back]).await?;
    activate_control(&bus, &current, back).await?;

    // A page-specific control confirms the destination, even though all four
    // primary tabs are always visible.
    current = wait_page(&bus, &general).await?;
    for (tab, control) in [
        (
            ["候选", "Candidates"],
            ["每页候选数", "Candidates per page"],
        ),
        (["词库", "Dictionaries"], ["保存词条", "Save word"]),
        (["常规", "General"], ["拼音练习", "Pinyin practice"]),
        (["输入", "Input"], ["拼音方案", "Pinyin scheme"]),
    ] {
        activate_control(&bus, &current, label(tab)).await?;
        current = wait_page(&bus, &[label(control)]).await?;
    }
    activate_control(
        &bus,
        &current,
        label(["拼音纠错", "Correct typing mistakes"]),
    )
    .await?;
    let saved = persisted(&config, "correction", false).await?;
    assert_eq!(saved["dark"].as_bool(), Some(true));
    assert_eq!(saved["follow_system"].as_bool(), Some(false));
    assert_eq!(saved["privacy"].as_bool(), Some(false));
    assert_eq!(saved["learning"].as_bool(), Some(false));
    assert_eq!(saved["language"].as_str(), Some(label(["zh", "en"])));
    assert!(saved["apps"]["org.quills.Example"].is_table());
    drop(window);
    terminate(&mut rig.service)
}
