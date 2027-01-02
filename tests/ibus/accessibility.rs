//! Inspect the settings window's accessibility tree on a private AT-SPI bus.
use super::*;
use parking_lot::Mutex;
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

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

// Slint omits controls below the viewport from AT-SPI, so there is no object
// on which to request ScrollTo. Scroll the private display and look up the
// newly visible controls by name. All activations still go through AT-SPI.
async fn scroll_down_to(
    conn: &Connection,
    keys: &impl Fn(&[&str]) -> Result<()>,
    expected: &[&str],
) -> Result<Tree> {
    for _ in 0..16 {
        let nodes = wait_page(conn, &[]).await?;
        if expected
            .iter()
            .all(|s| nodes.iter().any(|(name, _)| name == s))
        {
            return Ok(nodes);
        }
        keys(&["click", "--repeat", "3", "--delay", "30", "5"])?;
    }
    anyhow::bail!("cannot scroll to {expected:?}")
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

// GetState returns a pair of 32-bit words. Both flags we use are in the first.
async fn has_state(conn: &Connection, nodes: &Tree, label: &str, flag: u32) -> Result<bool> {
    for (_, (owner, path)) in nodes.iter().filter(|(name, _)| name == label) {
        let state: Vec<u32> = conn
            .call_method(
                Some(owner.as_str()),
                path.as_str(),
                Some(ACCESSIBLE),
                "GetState",
                &(),
            )
            .await
            .with_context(|| format!("reading state on {label}"))?
            .body()
            .deserialize()?;
        if state.first().is_some_and(|word| word & flag != 0) {
            return Ok(true);
        }
    }
    Ok(false)
}

// Follow real Tab focus instead of hard-coding a tab count, as the practice
// field adds and removes controls when the composition changes.
async fn tab_to(
    conn: &Connection,
    keys: &impl Fn(&[&str]) -> Result<()>,
    label: &str,
) -> Result<()> {
    // Only visible elements appear in the tree. Refresh it when Tab scrolls
    // a new group into view instead of reusing paths from the old viewport.
    for _ in 0..32 {
        let nodes = wait_page(conn, &[]).await?;
        if has_state(conn, &nodes, label, 1 << 12).await? {
            // ATSPI_STATE_FOCUSED
            return Ok(());
        }
        keys(&["key", "Tab"])?;
    }
    anyhow::bail!("cannot reach {label} using Tab")
}

// AccessKit exposes switches as AT-SPI toggle buttons with ATSPI_STATE_PRESSED.
async fn wait_style(conn: &Connection, label: &str, on: bool) -> Result<Tree> {
    for _ in 0..20 {
        let nodes = wait_page(conn, &[label]).await?;
        if has_state(conn, &nodes, label, 1 << 20).await? == on {
            return Ok(nodes);
        }
    }
    anyhow::bail!("expected {label} to be {on}")
}

async fn check_update_proxy(
    conn: &Connection,
    keys: &impl Fn(&[&str]) -> Result<()>,
    proxy: &str,
    check: &str,
    failure: &str,
) -> Result<Tree> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    tab_to(conn, keys, proxy).await?;
    keys(&["key", "ctrl+a"])?;
    keys(&["type", &address])?;
    // Check directly while focus is still in the editor. No separate save.
    let controls = wait_page(conn, &[proxy, check]).await?;
    activate_control(conn, &controls, check).await?;
    let (mut stream, _) = timeout(Duration::from_secs(5), listener.accept())
        .await
        .context("manual update did not use the proxy entered in Settings")??;
    let mut headers = BufReader::new(&mut stream).lines();
    assert_eq!(
        headers.next_line().await?.as_deref(),
        Some("CONNECT api.github.com:443 HTTP/1.1")
    );
    while headers.next_line().await?.is_some_and(|s| !s.is_empty()) {}
    stream
        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await?;
    drop(stream);
    wait_page(conn, &[failure, check]).await?;
    tab_to(conn, keys, check).await?;
    wait_page(conn, &[failure, check]).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private AT-SPI bus, Xvfb, xdotool and software rendering"]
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

// AccessKit checks this desktop preference before connecting to AT-SPI.
struct Accessibility;

#[zbus::interface(name = "org.a11y.Status")]
impl Accessibility {
    #[zbus(property)]
    fn is_enabled(&self) -> bool {
        true
    }
}

const EXTENSION: &str = "quills@oksyd.github.io";

#[derive(Clone, Default)]
struct ShellExtensions(Arc<Mutex<Vec<bool>>>);

#[zbus::interface(name = "org.gnome.Shell.Extensions")]
impl ShellExtensions {
    #[zbus(property)]
    fn user_extensions_enabled(&self) -> bool {
        true
    }

    fn get_extension_info(&self, uuid: &str) -> HashMap<&'static str, Variant<'static>> {
        if uuid != EXTENSION {
            return HashMap::new();
        }
        let state = match self.0.lock().last() {
            None => 6.0, // Initialized, never enabled.
            Some(true) => 1.0,
            Some(false) => 2.0,
        };
        HashMap::from([
            ("state", Variant::F64(state)),
            ("enabled", Variant::Bool(state == 1.0)),
            ("canChange", Variant::Bool(true)),
        ])
    }

    fn enable_extension(&self, uuid: &str) -> bool {
        if uuid != EXTENSION {
            return false;
        }
        self.0.lock().push(true);
        true
    }

    fn disable_extension(&self, uuid: &str) -> bool {
        if uuid != EXTENSION {
            return false;
        }
        self.0.lock().push(false);
        true
    }
}

async fn check_controls(check: Check) -> Result<()> {
    // Enable global learning in the practice test so an accidental learning
    // event cannot be hidden by the global switch.
    let keyboard = matches!(check, Check::Keyboard);
    let mut rig = launch(keyboard).await?;
    let dir = rig.tmp.path();
    let chinese = matches!(check, Check::Chinese);
    if keyboard {
        ensure!(
            isolated(BINARY, dir)
                .args(["dict", "phrase", "msg", "Hello,\r\nthere!👩‍💻"])
                .output()?
                .status
                .success()
        );
    }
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
    let (_server, display) = if keyboard {
        panel::display_server(dir, "1024x600x24")?
    } else {
        panel::xvfb(dir)?
    };
    let app = |name: &str| {
        let mut cmd = isolated(name, dir);
        cmd.env("DISPLAY", &display)
            .env(
                "XDG_CURRENT_DESKTOP",
                if keyboard { "ubuntu:GNOME" } else { "" },
            )
            .env("GSETTINGS_BACKEND", "keyfile")
            .env("GSETTINGS_SCHEMA_DIR", "/usr/share/glib-2.0/schemas")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env_remove("NO_AT_BRIDGE");
        cmd
    };
    // Use a second private bus and the real registry, without relying on the
    // host's bus launcher, activation configuration or accessibility settings.
    let spi = dir.join("accessibility");
    fs::create_dir(&spi)?;
    let _spi_bus = session_bus(&spi).await?;
    let address = format!("unix:path={}/session", spi.display());
    let shell = ShellExtensions::default();
    let _session = Builder::address(format!("unix:path={}/session", dir.display()).as_str())
        .serve_at("/org/a11y/bus", Accessibility)
        .name("org.a11y.Bus")
        .serve_at("/org/gnome/Shell", shell.clone())
        .name("org.gnome.Shell")
        .build()
        .await?;
    let _registry = Process(
        app("/usr/libexec/at-spi2-registryd")
            .env("AT_SPI_BUS_ADDRESS", &address)
            .spawn()?,
    );
    let bus = Builder::address(address.as_str()).build().await?;
    // Give the app picker one deterministic launcher. No desktop from the
    // ambient session should be needed to create or edit a rule.
    let launchers = dir.join("share/applications");
    fs::create_dir_all(&launchers)?;
    fs::write(
        launchers.join("org.quills.Example.desktop"),
        "[Desktop Entry]\nType=Application\nName=Sample Editor\n",
    )?;
    if !keyboard {
        // Restore the child page without overriding the default window size.
        let state = dir.join("state/quills");
        fs::create_dir_all(&state)?;
        fs::write(state.join("page"), if chinese { "4" } else { "5" })?;
    }
    // If the explicit update proxy is ignored, fail locally instead of using
    // a proxy inherited from the desktop.
    let mut settings = app(BINARY);
    for key in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"] {
        settings.env(key, "http://127.0.0.1:1");
    }
    let window = Process(
        settings
            .env_remove("all_proxy")
            .env_remove("ALL_PROXY")
            .env_remove("no_proxy")
            .env_remove("NO_PROXY")
            .env("AT_SPI_BUS_ADDRESS", &address)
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
    let general_tab = label(["常规", "General"]);
    let input_tab = label(["输入", "Input"]);
    let dictionaries_tab = label(["词库", "Dictionaries"]);
    let about_tab = label(["关于", "About"]);
    let updates = label(["自动更新", "Automatic updates"]);
    let proxy = label(["HTTP 代理", "HTTP proxy"]);
    let check_updates = label(["检查更新", "Check for updates"]);
    let diagnostics = label(["查看诊断", "Diagnostics"]);
    let licenses = label(["数据来源与许可", "Data sources and licenses"]);
    let about = [
        updates,
        proxy,
        check_updates,
        diagnostics,
        licenses,
        about_tab,
    ];
    let back_prefix = label(["返回", "Back to "]);
    let back_input = label(["返回输入", "Back to Input"]);
    let back_dictionaries = label(["返回词库", "Back to Dictionaries"]);
    let add_app = label(["添加应用", "Add application"]);
    let private = label(["隐私模式", "Private mode"]);
    let words = label(["我的词语", "My words"]);
    let general = [
        practice,
        label(["浏览候选", "Browse candidates"]),
        dark,
        system,
        about_tab,
    ];
    let input = [
        label(["拼音方案", "Pinyin scheme"]),
        label(["每页候选数", "Candidates per page"]),
        about_tab,
    ];
    let dictionaries = [words, privacy, about_tab];
    let mut current = if keyboard {
        wait_page(&bus, &["Try here", general_tab, about_tab]).await?
    } else {
        let (child, back, parent) = if chinese {
            (add_app, back_input, input)
        } else {
            (private, back_dictionaries, dictionaries)
        };
        let restored = wait_page(&bus, &[child, back, about_tab]).await?;
        activate_control(&bus, &restored, back).await?;
        let parent = wait_page(&bus, &parent).await?;
        activate_control(&bus, &parent, general_tab).await?;
        wait_page(&bus, &general).await?
    };
    ensure!(
        !current
            .iter()
            .any(|(name, _)| name == apps || name == privacy),
        "General must not duplicate Input and Dictionaries links"
    );
    let obsolete = [
        label(["关于与更新", "About & updates"]),
        label(["候选", "Candidates"]),
        label(["更多", "More"]),
        label(["保存设置", "Save settings"]),
        label(["撤销更改", "Revert"]),
        label(["IBus 已连接", "IBus connected"]),
        label(["IBus 未连接", "IBus offline"]),
        label(["更改自动保存", "Changes save automatically"]),
        label(["其他设置", "Additional settings"]),
    ];
    ensure!(
        !current.iter().any(|(n, _)| obsolete.contains(&n.as_str())),
        "redundant navigation or service details on the initial page"
    );
    let config = dir.join("cfg/quills/config.toml");
    // Target only the window on the fresh private display. Never use the
    // ambient display, clipboard or a real application window.
    let keys = |args: &[&str]| -> Result<()> {
        ensure!(
            app("xdotool").args(args).status()?.success(),
            "Xvfb input {args:?}"
        );
        Ok(())
    };
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt;
    let (x, screen) = x11rb::connect(Some(&display))?;
    let windows = panel::settings_windows(&x, x.setup().roots[screen].root)?;
    let [id] = windows.as_slice() else {
        anyhow::bail!("expected an isolated settings window");
    };
    keys(&["windowfocus", &id.to_string()])?;
    let size = x.get_geometry(*id)?.reply()?;
    if keyboard {
        assert_eq!(size.width, 840);
        ensure!(size.height <= 600, "settings exceed the display");
        // Before setup, practice is optional and receives focus when opened.
        wait_page(&bus, &["Open Keyboard Settings", "Try here"]).await?;
        tab_to(&bus, &keys, "Try here").await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &[practice, "Hide practice"]).await?;
        keys(&["key", "m", "s", "g"])?;
        wait_page(&bus, &["Full text · Shift+F10"]).await?;
        // xdotool adds Alt when resolving the F10 name on this Xvfb keymap.
        keys(&["key", "shift+76"])?;
        wait_page(&bus, &["1 Preview full text"]).await?;
        keys(&["key", "space"])?;
        wait_page(&bus, &["1 Hello, ↵ there!👩‍💻"]).await?;
        keys(&["key", "space", "BackSpace"])?;
        wait_page(&bus, &["Hello, ↵ there!"]).await?;
        keys(&["key", "--repeat", "13", "BackSpace"])?;
        keys(&["key", "n", "i", "equal"])?;
        let second = wait_page(&bus, &["Change page", "-  ="]).await?;
        ensure!(second.iter().any(|(name, _)| name.starts_with("2 / ")));
        keys(&["key", "minus"])?;
        let first = wait_page(&bus, &["Change page"]).await?;
        ensure!(first.iter().any(|(name, _)| name.starts_with("1 / ")));
        keys(&["key", "Escape"])?;
        keys(&["key", "n", "i", "h", "a", "o"])?;
        wait_page(&bus, &["ni hao", "Edit word · Shift+←"]).await?;
        keys(&["key", "equal", "2"])?;
        wait_page(&bus, &["尼hao", "Undo selection · Shift+Esc"]).await?;
        keys(&["key", "shift+Escape"])?;
        let restored = wait_page(&bus, &["ni hao", "2 尼"]).await?;
        ensure!(restored.iter().any(|(name, _)| name.starts_with("2 / ")));
        keys(&["key", "minus"])?;
        keys(&["key", "shift+Up", "shift+Delete"])?;
        wait_page(&bus, &["ni"]).await?;
        keys(&["key", "shift+76"])?;
        wait_page(&bus, &["1 Plain text · Shift+Enter"]).await?;
        keys(&[
            "key",
            "Escape",
            "Escape",
            "u",
            "s",
            "e",
            "r",
            "shift+Return",
        ])?;
        wait_page(
            &bus,
            &["Plain text · Enter to insert · Shift+Enter to go back"],
        )
        .await?;
        keys(&["key", "1", "Return"])?;
        wait_page(&bus, &["user1"]).await?;
        keys(&[
            "key",
            "BackSpace",
            "BackSpace",
            "BackSpace",
            "BackSpace",
            "BackSpace",
        ])?;
        keys(&["key", "n", "i", "h", "a", "o", "space"])?;
        wait_page(&bus, &["你好", "Clear"]).await?;
        // Use Xvfb's right Shift keycode. xdotool sends both Shifts for "Shift_R".
        keys(&["key", "n", "i", "Shift_L", "space", "g", "o", "62"])?;
        keys(&["key", "n", "i", "space"])?;
        wait_page(&bus, &["你好ni go你"]).await?;
        tab_to(&bus, &keys, "Clear").await?;
        keys(&["key", "Return"])?;
        tab_to(&bus, &keys, "Hide practice").await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &["Try here"]).await?;

        // Simulate returning from Settings with a new source in the private keyfile.
        keys(&["windowfocus", &x.setup().roots[screen].root.to_string()])?;
        rig.bus
            .call_method(BUS, ROOT, BUS, "SetGlobalEngine", &("xkb:us::eng",))
            .await?;
        ensure!(
            app("gsettings")
                .args([
                    "set",
                    "org.gnome.desktop.input-sources",
                    "sources",
                    "[('xkb', 'us'), ('ibus', 'quills')]"
                ])
                .status()?
                .success()
        );
        keys(&["windowfocus", &id.to_string()])?;
        current = wait_page(&bus, &[practice]).await?;
        ensure!(
            !current
                .iter()
                .any(|(name, _)| name == "Open Keyboard Settings")
        );
        let (_, (owner, path)) = current.iter().find(|(name, _)| name == practice).unwrap();
        for inactive in [true, false] {
            if !inactive {
                rig.bus
                    .call_method(BUS, ROOT, BUS, "SetGlobalEngine", &("quills",))
                    .await?;
            }
            let start = Instant::now();
            loop {
                let entry =
                    zbus::Proxy::new(&bus, owner.as_str(), path.as_str(), ACCESSIBLE).await?;
                let description = entry.get_property::<String>("Description").await?;
                if description.contains("Select Quills") == inactive {
                    break;
                }
                ensure!(
                    start.elapsed() < Duration::from_secs(3),
                    "inactive={inactive}: {description}"
                );
                sleep(Duration::from_millis(50)).await;
            }
        }
        tab_to(&bus, &keys, dictionaries_tab).await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &[words]).await?;
        tab_to(&bus, &keys, privacy).await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &[private, back_dictionaries, about_tab]).await?;
        tab_to(&bus, &keys, private).await?;
        keys(&["key", "space"])?;
        wait_page(&bus, &["Paused"]).await?;
        let paused = persisted(&config, "privacy", true).await?;
        assert_eq!(paused["learning"].as_bool(), Some(true));
        tab_to(&bus, &keys, private).await?;
        keys(&["key", "space"])?;
        persisted(&config, "privacy", false).await?;
        tab_to(&bus, &keys, back_dictionaries).await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &[words]).await?;
        tab_to(&bus, &keys, about_tab).await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &[updates, diagnostics]).await?;
        tab_to(&bus, &keys, general_tab).await?;
        keys(&["key", "Return"])?;
        wait_page(&bus, &[practice]).await?;
        tab_to(&bus, &keys, practice).await?;
        keys(&["key", "n", "i", "h", "a", "o", "space"])?;
        wait_page(&bus, &["你好", "Clear"]).await?;
        tab_to(&bus, &keys, dark).await?;
        keys(&["key", "space"])?;
        let saved = persisted(&config, "dark", true).await?;
        assert_eq!(saved["follow_system"].as_bool(), Some(false));
        assert_eq!(saved["learning"].as_bool(), Some(true));
        assert_eq!(saved["privacy"].as_bool(), Some(false));
        // The last row stays visible at minimum size without the shortcut hints.
        keys(&["windowsize", &id.to_string(), "680", "480"])?;
        let small = wait_page(&bus, &[practice, "Display language", "简体中文"]).await?;
        ensure!(!small.iter().any(|(name, _)| name == "Browse candidates"));
        // The inactive word draft must survive destruction of the dictionary page.
        for (control, destination) in [("Dictionaries", "New word"), ("New word", "Save word")] {
            current = wait_page(&bus, &[control]).await?;
            activate_control(&bus, &current, control).await?;
            wait_page(&bus, &[destination]).await?;
        }
        tab_to(&bus, &keys, "Word").await?;
        keys(&["type", "quills"])?;
        tab_to(&bus, &keys, "Pinyin").await?;
        keys(&["type", "yu mao"])?;
        current = wait_page(&bus, &["Close"]).await?;
        activate_control(&bus, &current, "Close").await?;
        current = wait_page(&bus, &["Discard and close", "Keep editing"]).await?;
        activate_control(&bus, &current, "Keep editing").await?;
        // A search must not edit the underlying draft. Opening a result
        // should reveal the actual control, even far below the fold.
        keys(&["key", "ctrl+f"])?;
        wait_page(&bus, &["Find a setting"]).await?;
        keys(&["type", "absent-setting"])?;
        wait_page(&bus, &["No matching settings"]).await?;
        keys(&["key", "Escape"])?;
        wait_page(&bus, &["Save word"]).await?;
        for (query, expected) in [
            ("shortcuts", "Reset shortcuts"),
            ("semicolon", "Quick selection"),
            ("http proxy", "HTTP proxy"),
            ("my words", "Save word"),
        ] {
            keys(&["key", "ctrl+f"])?;
            wait_page(&bus, &["Find a setting"]).await?;
            keys(&["type", query])?;
            keys(&["key", "Return"])?;
            let view = wait_page(&bus, &[expected]).await?;
            ensure!(!view.iter().any(|(name, _)| name == "Find a setting"));
            if expected == "Quick selection" {
                activate_control(&bus, &view, expected).await?;
                persisted(&config, "quick_select", true).await?;
            }
        }
        for (control, destination) in [
            ("Phrases", "New phrase"),
            ("General", "Pinyin practice"),
            ("Dictionaries", "New phrase"),
            ("My words", "Save word"),
            ("Save word", "Find a word or reading"),
            ("General", "Pinyin practice"),
        ] {
            current = wait_page(&bus, &[control]).await?;
            activate_control(&bus, &current, control).await?;
            wait_page(&bus, &[destination]).await?;
        }
        // Practice must see a newly saved custom word without restarting.
        tab_to(&bus, &keys, practice).await?;
        keys(&["key", "y", "u", "m", "a", "o"])?;
        wait_page(&bus, &["1 quills"]).await?;
        keys(&["key", "space"])?;
        wait_page(&bus, &["你好quills"]).await?;
        for (control, destination) in [
            ("Dictionaries", "Find a word or reading"),
            ("quills    ·    yu mao", "Edit word"),
            ("Ranking", "Apply ranking"),
            ("Cancel", "Find a word or reading"),
            ("New word", "Save word"),
        ] {
            current = wait_page(&bus, &[control]).await?;
            activate_control(&bus, &current, control).await?;
            wait_page(&bus, &[destination]).await?;
        }
        // A duplicate must keep the editor open and present the service's
        // localized guidance without any D-Bus error prefix.
        tab_to(&bus, &keys, "Word").await?;
        keys(&["type", "quills"])?;
        tab_to(&bus, &keys, "Pinyin").await?;
        keys(&["type", "yu mao"])?;
        current = wait_page(&bus, &["Save word"]).await?;
        activate_control(&bus, &current, "Save word").await?;
        wait_page(
            &bus,
            &[
                "This entry already exists. Edit it from the list.",
                "Save word",
            ],
        )
        .await?;
        drop(window);
        terminate(&mut rig.service)?;
        let db = rusqlite::Connection::open(dir.join("data/quills/user.db"))?;
        let count: i64 = db.query_row("SELECT count(*) FROM word_stats", [], |r| r.get(0))?;
        assert_eq!(count, 0);
        let entry: (String, String) = db.query_row("SELECT text, py FROM user_words", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        assert_eq!(entry, ("quills".into(), "yu mao".into()));
        return Ok(());
    }

    assert_eq!((size.width, size.height), (840, 600));
    let (_, (owner, path)) = current
        .iter()
        .find(|(name, _)| name == practice)
        .context("missing practice input")?;
    let entry = zbus::Proxy::new(&bus, owner.as_str(), path.as_str(), ACCESSIBLE).await?;
    assert_eq!(
        entry.get_property::<String>("Description").await?,
        label(["练习内容不参与学习", "Learning is off here"])
    );

    if chinese {
        // The first activation must not reset the page or write the file.
        // After confirmation, only General changes. Restore the UI language
        // through the same segmented control available to the user.
        let original = fs::read(&config)?;
        activate_control(&bus, &current, "本页恢复默认").await?;
        current = wait_page(&bus, &["确认恢复默认", "取消", general_tab]).await?;
        activate_control(&bus, &current, "取消").await?;
        current = wait_page(&bus, &["本页恢复默认", general_tab]).await?;
        assert_eq!(fs::read(&config)?, original);
        activate_control(&bus, &current, "本页恢复默认").await?;
        current = wait_page(&bus, &["确认恢复默认"]).await?;
        activate_control(&bus, &current, "确认恢复默认").await?;
        current = wait_page(&bus, &["About", "System", "简体中文"]).await?;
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

    // Visit each link on its own tab and verify the actual return destination.
    let save_rule = label(["保存规则", "Save rule"]);
    activate_control(&bus, &current, input_tab).await?;
    wait_page(&bus, &input).await?;
    // The gutter stays inside the scroller and away from spin boxes.
    keys(&["mousemove", "--window", &id.to_string(), "16", "250"])?;
    let style = label(["银翎候选样式", "Quills candidate style"]);
    scroll_down_to(&bus, &keys, &[style]).await?;
    current = wait_style(&bus, style, false).await?;
    assert!(
        shell.0.lock().is_empty(),
        "opening Input changed the extension"
    );
    activate_control(&bus, &current, style).await?;
    wait_style(&bus, style, true).await?;
    assert_eq!(*shell.0.lock(), [true]);
    current = scroll_down_to(&bus, &keys, &[apps]).await?;
    activate_control(&bus, &current, apps).await?;
    current = wait_page(&bus, &[add_app, back_input, about_tab]).await?;
    activate_control(&bus, &current, add_app).await?;
    current = wait_page(&bus, &["Sample Editor"]).await?;
    activate_control(&bus, &current, "Sample Editor").await?;
    current = wait_page(&bus, &[save_rule]).await?;
    activate_control(&bus, &current, save_rule).await?;
    let rule = "Sample Editor · org.quills.Example";
    current = wait_page(&bus, &[rule]).await?;
    activate_control(&bus, &current, rule).await?;
    current = wait_page(&bus, &[label(["移除规则", "Remove rule"]), back_input]).await?;
    activate_control(&bus, &current, back_input).await?;
    current = wait_page(&bus, &[apps, dictionaries_tab]).await?;

    // About is a peer tab even when opened from a child page.
    activate_control(&bus, &current, apps).await?;
    current = wait_page(&bus, &[back_input, about_tab]).await?;
    activate_control(&bus, &current, about_tab).await?;
    current = wait_page(&bus, &about).await?;
    ensure!(
        !current
            .iter()
            .any(|(name, _)| name.starts_with(back_prefix))
    );
    activate_control(&bus, &current, dictionaries_tab).await?;
    current = wait_page(&bus, &dictionaries).await?;
    activate_control(&bus, &current, privacy).await?;
    let learning = label(["自动学习常用词", "Learn frequently used words"]);
    current = wait_page(&bus, &[private, learning, back_dictionaries, about_tab]).await?;
    activate_control(&bus, &current, learning).await?;
    persisted(&config, "learning", true).await?;
    // The actual IBus client name can differ from every installed launcher.
    // It must still be selectable, with the recent status exposed to AT-SPI.
    let client = activate_context(&rig.bus, "gtk4:org.quills.Client").await?;
    for key in [u32::from(b'a'), 0xff0d] {
        ensure!(process(&rig.bus, &client, key).await?);
    }
    current = wait_page(&bus, &[input_tab]).await?;
    activate_control(&bus, &current, input_tab).await?;
    current = scroll_down_to(&bus, &keys, &[apps]).await?;
    activate_control(&bus, &current, apps).await?;
    current = wait_page(&bus, &[add_app]).await?;
    activate_control(&bus, &current, add_app).await?;
    current = wait_page(&bus, &["org.quills.Client", dictionaries_tab]).await?;
    let (_, (owner, path)) = current
        .iter()
        .find(|(name, _)| name == "org.quills.Client")
        .unwrap();
    let recent = zbus::Proxy::new(&bus, owner.as_str(), path.as_str(), ACCESSIBLE).await?;
    assert_eq!(
        recent.get_property::<String>("Description").await?,
        label(["最近使用", "Recent"])
    );
    activate_control(&bus, &current, dictionaries_tab).await?;
    current = wait_page(&bus, &[privacy]).await?;
    activate_control(&bus, &current, privacy).await?;
    current = wait_page(&bus, &[private]).await?;
    activate_control(&bus, &current, private).await?;
    current = wait_page(&bus, &[private, label(["已暂停", "Paused"])]).await?;
    let paused = persisted(&config, "privacy", true).await?;
    assert_eq!(paused["learning"].as_bool(), Some(true));
    activate_control(&bus, &current, private).await?;
    let resumed = persisted(&config, "privacy", false).await?;
    assert_eq!(resumed["learning"].as_bool(), Some(true));
    current = wait_page(&bus, &[learning, back_dictionaries]).await?;
    activate_control(&bus, &current, learning).await?;
    persisted(&config, "learning", false).await?;
    activate_control(&bus, &current, back_dictionaries).await?;
    current = wait_page(&bus, &dictionaries).await?;

    // A second visit from Privacy must not introduce a back button either.
    activate_control(&bus, &current, privacy).await?;
    current = wait_page(&bus, &[back_dictionaries, about_tab]).await?;
    activate_control(&bus, &current, about_tab).await?;
    current = wait_page(&bus, &about).await?;
    let report = label(["诊断报告", "Diagnostic report"]);
    let hide_report = label(["收起诊断", "Hide diagnostics"]);
    let hide_credits = label(["收起许可信息", "Hide credits"]);
    ensure!(
        !current.iter().any(|(name, _)| name.starts_with(back_prefix)
            || name == report
            || name.contains("CC-CEDICT"))
    );
    activate_control(&bus, &current, diagnostics).await?;
    current = scroll_down_to(&bus, &keys, &[hide_report, report]).await?;
    activate_control(&bus, &current, hide_report).await?;
    current = wait_page(&bus, &about).await?;
    ensure!(!current.iter().any(|(name, _)| name == report));
    activate_control(&bus, &current, licenses).await?;
    current = wait_page(&bus, &[hide_credits]).await?;
    ensure!(current.iter().any(|(name, _)| name.contains("CC-CEDICT")));
    activate_control(&bus, &current, hide_credits).await?;

    wait_page(&bus, &about).await?;
    let failure = label([
        "无法连接 GitHub，请检查网络或 HTTP 代理。",
        "Cannot reach GitHub. Check your network or HTTP proxy.",
    ]);
    current = check_update_proxy(&bus, &keys, proxy, check_updates, failure).await?;
    activate_control(&bus, &current, general_tab).await?;
    current = wait_page(&bus, &general).await?;
    let new = label(["添加词语", "New word"]);
    let save = label(["保存词条", "Save word"]);
    let tools = label(["导入与导出", "Import & export"]);
    let reset_page = label(["本页恢复默认", "Reset page"]);
    let hidden = label(["只看已隐藏", "Hidden only"]);
    let empty = label(["没有已隐藏的候选词", "No hidden candidates"]);
    ensure!(
        isolated(BINARY, dir)
            .args(["dict", "prefer", "ni", "泥", "ni", "hide"])
            .output()?
            .status
            .success()
    );
    activate_control(&bus, &current, dictionaries_tab).await?;
    current = wait_page(&bus, &[words, new, tools, hidden]).await?;
    activate_control(&bus, &current, hidden).await?;
    let restore = label([
        "恢复 泥    ·    ni    ·    全拼",
        "Restore 泥    ·    ni    ·    Full Pinyin",
    ]);
    current = wait_page(&bus, &[restore]).await?;
    activate_control(&bus, &current, restore).await?;
    current = wait_page(&bus, &[empty, new]).await?;
    ensure!(
        !current
            .iter()
            .any(|(name, _)| name == save || name == reset_page)
    );
    activate_control(&bus, &current, new).await?;
    current = wait_page(&bus, &[save, tools]).await?;
    activate_control(&bus, &current, general_tab).await?;
    current = wait_page(&bus, &general).await?;

    // Input includes the candidate preview. Resetting one group must preserve
    // a customized setting from its neighbour, even after a cancelled reset.
    let width = label(["全角", "Full width"]);
    let layout = label(["候选排列", "Layout"]);
    let vertical = label(["竖排", "Vertical"]);
    let no_extra_keys = label(["关闭辅助翻页键", "No extra paging keys"]);
    let brackets = label(["方括号", "Brackets"]);
    let hint = label([
        "数字选词 · Shift+F10 管理候选",
        "Numbers select · Shift+F10 for actions",
    ]);
    let basic = label(["重置基础输入", "Reset basic input"]);
    let candidates = label(["重置候选", "Reset candidates"]);
    let confirm = label(["确认恢复默认", "Confirm reset"]);
    let cancel = label(["取消", "Cancel"]);
    activate_control(&bus, &current, input_tab).await?;
    // Both a child page and a change of tab must retain the Input viewport.
    wait_page(&bus, &[apps]).await?;
    keys(&["click", "--repeat", "18", "--delay", "20", "4"])?;
    current = wait_page(&bus, &[width, basic, layout, vertical, hint, candidates]).await?;
    ensure!(!current.iter().any(|(name, _)| name == reset_page));
    activate_control(&bus, &current, width).await?;
    let before_paging = persisted(&config, "full_width", true).await?;
    tab_to(&bus, &keys, input[1]).await?;
    keys(&["key", "9", "Down"])?;
    persisted(&config, "page_size", 8).await?;
    current = wait_page(&bus, &[no_extra_keys, brackets]).await?;
    activate_control(&bus, &current, no_extra_keys).await?;
    persisted(&config, "page_keys", "off").await?;
    current = wait_page(&bus, &[brackets]).await?;
    activate_control(&bus, &current, brackets).await?;
    let with_brackets = persisted(&config, "page_keys", "brackets").await?;
    assert_eq!(with_brackets["shortcuts"], before_paging["shortcuts"]);
    current = wait_page(&bus, &[vertical]).await?;
    activate_control(&bus, &current, vertical).await?;
    persisted(&config, "vertical", true).await?;
    current = wait_page(&bus, &[basic, hint]).await?;
    activate_control(&bus, &current, basic).await?;
    current = wait_page(&bus, &[confirm, cancel]).await?;
    activate_control(&bus, &current, cancel).await?;
    current = wait_page(&bus, &[candidates, hint]).await?;
    activate_control(&bus, &current, candidates).await?;
    current = wait_page(&bus, &[confirm, cancel]).await?;
    activate_control(&bus, &current, confirm).await?;
    let after_reset = persisted(&config, "vertical", false).await?;
    assert_eq!(after_reset["full_width"].as_bool(), Some(true));
    assert_eq!(after_reset["follow_panel"].as_bool(), Some(false));
    assert_eq!(after_reset["page_size"].as_integer(), Some(5));
    assert!(!after_reset.contains_key("page_keys"));
    // A candidate layout reset must leave the desktop extension untouched.
    scroll_down_to(&bus, &keys, &[style]).await?;
    current = wait_style(&bus, style, true).await?;
    assert_eq!(*shell.0.lock(), [true]);
    activate_control(&bus, &current, style).await?;
    wait_style(&bus, style, false).await?;
    assert_eq!(*shell.0.lock(), [true, false]);

    // These switches are directly accessible without opening a disclosure.
    let correction = label(["拼音纠错", "Correct typing mistakes"]);
    let completion = label(["输入补全", "Suggest completions"]);
    let annotations = label(["显示候选注释", "Show annotations"]);
    current = scroll_down_to(&bus, &keys, &[correction, completion, annotations]).await?;
    activate_control(&bus, &current, correction).await?;
    persisted(&config, "correction", false).await?;

    let fuzzy = label(["模糊音", "Fuzzy Pinyin"]);
    let shortcuts = label(["快捷键", "Shortcuts"]);
    let clear = label(["清除 · 中英文切换", "Clear · Chinese / English"]);
    let reset = label(["恢复默认 · 中英文切换", "Reset · Chinese / English"]);
    current = scroll_down_to(&bus, &keys, &[fuzzy, shortcuts]).await?;
    ensure!(
        !current
            .iter()
            .any(|(name, _)| name == "z / zh" || name == clear)
    );
    activate_control(&bus, &current, fuzzy).await?;
    let reset_fuzzy = label(["重置模糊音", "Reset fuzzy Pinyin"]);
    current = scroll_down_to(&bus, &keys, &[fuzzy, "z / zh", reset_fuzzy]).await?;
    activate_control(&bus, &current, "z / zh").await?;
    let mut pairs = after_reset["fuzzy"].clone();
    pairs["z_zh"] = true.into();
    persisted(&config, "fuzzy", pairs).await?;
    current = wait_page(&bus, &[reset_fuzzy]).await?;
    activate_control(&bus, &current, reset_fuzzy).await?;
    current = wait_page(&bus, &[confirm]).await?;
    activate_control(&bus, &current, confirm).await?;
    persisted(&config, "fuzzy", after_reset["fuzzy"].clone()).await?;
    current = wait_page(&bus, &[fuzzy]).await?;
    activate_control(&bus, &current, fuzzy).await?;
    current = scroll_down_to(&bus, &keys, &[shortcuts]).await?;
    activate_control(&bus, &current, shortcuts).await?;
    current = scroll_down_to(&bus, &keys, &[clear]).await?;
    // The expanded section and scroll position must be restored together.
    activate_control(&bus, &current, dictionaries_tab).await?;
    current = wait_page(&bus, &[save]).await?;
    activate_control(&bus, &current, input_tab).await?;
    current = wait_page(&bus, &[clear]).await?;
    // The mode shortcut offers only actions that apply to the current binding.
    ensure!(!current.iter().any(|(name, _)| name == reset));
    activate_control(&bus, &current, clear).await?;
    current = wait_page(&bus, &[reset]).await?;
    ensure!(!current.iter().any(|(name, _)| name == clear));
    persisted(&config, "shortcuts", toml::Table::new()).await?;
    // Recording takes precedence over the settings window's Find command.
    activate_control(&bus, &current, label(["中英文切换", "Chinese / English"])).await?;
    keys(&["key", "ctrl+f"])?;
    let recorded = toml::Table::from_iter([("mode".to_owned(), "Ctrl+F".into())]);
    persisted(&config, "shortcuts", recorded).await?;
    keys(&["key", "ctrl+f"])?;
    wait_page(&bus, &[label(["搜索设置", "Find a setting"])]).await?;
    keys(&["key", "Escape"])?;
    current = wait_page(&bus, &[reset]).await?;
    activate_control(&bus, &current, reset).await?;
    wait_page(&bus, &[clear]).await?;
    let defaults = toml::Table::from_iter([("mode".to_owned(), "Shift".into())]);
    let saved = persisted(&config, "shortcuts", defaults).await?;
    assert_eq!(saved["correction"].as_bool(), Some(false));
    assert_eq!(saved["full_width"].as_bool(), Some(true));
    assert_eq!(saved["dark"].as_bool(), Some(true));
    assert_eq!(saved["follow_system"].as_bool(), Some(false));
    assert_eq!(saved["privacy"].as_bool(), Some(false));
    assert_eq!(saved["learning"].as_bool(), Some(false));
    assert_eq!(saved["language"].as_str(), Some(label(["zh", "en"])));
    assert!(saved["apps"]["org.quills.Example"].is_table());
    drop(window);
    terminate(&mut rig.service)
}
