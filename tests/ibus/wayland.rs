//! A QA-only virtual seat owned by a new, headless GNOME Shell. This test
//! connects exclusively to its private Unix socket. It cannot use a user's
//! running session, settings, displays, clipboard or keyboard.
use super::*;

const REMOTE: Option<&str> = Some("org.gnome.Mutter.RemoteDesktop");
const SEAT: Option<&str> = Some("org.gnome.Mutter.RemoteDesktop.Session");
const DISPLAY: &str = "wayland-quills-test";
const CANDIDATES: &str = "quills@oksyd.github.io";
const PROBE: &str = "geometry@quills.test";

// Observe Shell's own actors only in the private session. The probe never
// reads editor or candidate text and is never installed.
fn install_probe(extensions: &Path) -> Result<()> {
    let dir = extensions.join(PROBE);
    fs::create_dir(&dir)?;
    fs::write(
        dir.join("metadata.json"),
        serde_json::json!({
            "uuid": PROBE, "name": "Test geometry", "description": "Test only",
            "shell-version": ["50"]
        })
        .to_string(),
    )?;
    fs::write(
        dir.join("extension.js"),
        r#"
        import GLib from 'gi://GLib';
        import {getIBusManager} from 'resource:///org/gnome/shell/misc/ibusManager.js';
        import {layoutManager, overview, panel} from 'resource:///org/gnome/shell/ui/main.js';
        export default class Geometry {
            enable() {
                const popup = getIBusManager()._candidatePopup;
                const caret = popup._dummyCursor;
                const search = overview.searchEntry.clutter_text;
                const path = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'geometry']);
                const rect = a => [...a.get_transformed_position(), ...a.get_transformed_size()];
                let opens = 0;
                let last;
                let firstSearch;
                this.signal = popup.connect('show', () => {
                    opens++;
                    firstSearch = null;
                });
                this.paint = global.stage.connect('after-paint', () => {
                    if (!firstSearch && popup.mapped && global.stage.key_focus === search &&
                        overview.dash.showAppsButton.checked) {
                        const [x, y] = search.get_transformed_position();
                        const cursor = search.get_cursor_rect();
                        firstSearch = [
                            x + cursor.get_x(), y + cursor.get_y() + cursor.get_height(),
                            ...popup.get_transformed_position(),
                        ];
                    }
                    const m = layoutManager.findMonitorForActor(caret);
                    if (m) {
                        const badge = layoutManager.uiGroup.get_children().find(
                            a => a.mapped && a.has_style_class_name?.('quills-mode'));
                        const page = popup._candidateArea._buttonBox.get_children().find(
                            a => a.mapped && a.has_style_class_name?.('quills-page'));
                        const bar = panel.statusArea.keyboard._container.get_children()
                            .filter(a => a.mapped);
                        const indicator = bar.map(a => a.text ?? a.get_last_child()?.text);
                        const icon = bar[0]?.get_first_child();
                        const snapshot = JSON.stringify({
                            indicator, quill: !!(icon?.mapped && icon.is_symbolic),
                            width: bar[0]?.width ?? 0,
                            mode: badge?.text ?? null,
                            page: page?.text ?? null,
                            opens, visible: popup.mapped, caret: rect(caret), popup: rect(popup),
                            monitor: [m.x, m.y, m.width, m.height], firstSearch,
                        });
                        if (snapshot !== last) {
                            GLib.file_set_contents(path, snapshot);
                            last = snapshot;
                        }
                    }
                });
            }
            disable() {
                global.stage.disconnect(this.paint);
                getIBusManager()._candidatePopup.disconnect(this.signal);
            }
        }
    "#,
    )?;
    Ok(())
}

#[derive(Debug, serde::Deserialize)]
struct Geometry {
    indicator: Vec<String>,
    quill: bool,
    width: f64,
    mode: Option<String>,
    page: Option<String>,
    opens: usize,
    visible: bool,
    caret: [f64; 4],
    popup: [f64; 4],
    monitor: [f64; 4],
    #[serde(rename = "firstSearch")]
    first_search: Option<[f64; 4]>,
}

async fn snapshot(dir: &Path) -> Result<Geometry> {
    sleep(Duration::from_millis(180)).await;
    Ok(serde_json::from_slice(&fs::read(dir.join("geometry"))?)?)
}

async fn indicator(dir: &Path, text: &str, quill: bool) -> Result<Geometry> {
    let g = snapshot(dir).await?;
    ensure!(
        g.indicator == [text] && g.quill == quill && g.width > 0.,
        "{g:?}"
    );
    Ok(g)
}

async fn check_modes(seat: &Seat, dir: &Path) -> Result<()> {
    let initial = indicator(dir, "简", true).await?;
    assert_eq!(initial.mode, None);
    for (script, hint) in [("繁", "繁體中文"), ("简", "简体中文")] {
        // Sample before the brief hint times out, including script-only changes.
        seat.edge(0xffe3, true).await?;
        seat.key(b';'.into()).await?;
        seat.edge(0xffe3, false).await?;
        let chinese = indicator(dir, script, true).await?;
        assert_eq!(chinese.mode.as_deref(), Some(hint));
        assert_eq!(chinese.width, initial.width);
        seat.key(0xffe1).await?;
        let english = indicator(dir, "英", true).await?;
        assert_eq!(english.mode.as_deref(), Some("English"));
        assert_eq!(english.width, initial.width);
        seat.key(0xffe2).await?;
        let restored = indicator(dir, script, true).await?;
        assert_eq!(restored.mode.as_deref(), Some(hint));
    }
    sleep(Duration::from_millis(500)).await;
    assert_eq!(snapshot(dir).await?.mode, None);

    // The extension must leave the US layout and high contrast alone.
    seat.shortcut(&[0xffeb], b' '.into()).await?;
    indicator(dir, "en", false).await?;
    seat.shortcut(&[0xffeb], b' '.into()).await?;
    indicator(dir, "简", true).await?;
    for (contrast, text) in [(true, "翎简"), (false, "简")] {
        ensure!(
            desktop("gsettings", dir)
                .args([
                    "set",
                    "org.gnome.desktop.a11y.interface",
                    "high-contrast",
                    &contrast.to_string(),
                ])
                .status()?
                .success()
        );
        indicator(dir, text, !contrast).await?;
    }
    seat.key(0xffe1).await?;
    seat.key(0xffe1).await?;
    seat.key(b'n'.into()).await?;
    let typing = snapshot(dir).await?;
    ensure!(
        typing.visible && typing.mode.is_none(),
        "mode hint over candidates"
    );
    seat.key(0xff1b).await
}

async fn geometry(dir: &Path, monitor_width: f64) -> Result<Geometry> {
    let g = snapshot(dir).await?;
    eprintln!("{g:?}");
    let [mx, my, mw, mh] = g.monitor;
    let [x, y, w, h] = g.popup;
    let [cx, cy, _, ch] = g.caret;
    ensure!(
        g.visible && mw == monitor_width && w > 0. && h > 0. && ch > 0.,
        "{g:?}"
    );
    ensure!(
        x >= mx && y >= my && x + w <= mx + mw && y + h <= my + mh,
        "clipped popup {g:?}"
    );
    ensure!(x <= cx + 32. && x + w >= cx - 32., "detached popup {g:?}");
    let gap = (y - cy - ch).max(cy - y - h);
    ensure!(
        (-1.0..=32.0).contains(&gap),
        "overlapping or distant popup {g:?}"
    );
    Ok(g)
}

async fn app_search(seat: &Seat, dir: &Path, monitor_width: f64) -> Result<()> {
    // Type to focus the app grid's search entry. Its popup can jump from the
    // origin to the caret in a single frame, well before a settled snapshot.
    for _ in 0..2 {
        seat.key(0xffeb).await?; // Super
    }
    sleep(Duration::from_millis(300)).await;
    for toggle in [false, true] {
        if toggle {
            seat.key(0xffe1).await?; // Commit the spelling and switch to Latin.
            ensure!(!snapshot(dir).await?.visible, "Shift left a stale popup");
            seat.key(0xffe1).await?; // Resume Pinyin in the search entry.
        }
        seat.type_ascii(b"n").await?;
        let g = geometry(dir, monitor_width).await?;
        let [cx, bottom, x, y] = g
            .first_search
            .context("app search did not show candidates")?;
        ensure!(
            (x - cx).abs() <= 32. && (-1.0..=32.0).contains(&(y - bottom)),
            "first frame detached from app search {g:?}"
        );
    }
    for _ in 0..3 {
        seat.key(0xff1b).await?; // Clear search, leave the app grid and close the overview.
    }
    ensure!(!snapshot(dir).await?.visible, "popup survived search");
    Ok(())
}

fn desktop(name: &str, root: &Path) -> Command {
    let mut c = isolated(name, root);
    c.current_dir(root)
        .env_remove("DISPLAY")
        .env_remove("XAUTHORITY")
        // GNOME may restart its daemon when it starts XWayland. Follow the
        // address in this test's XDG_CONFIG_HOME instead of pinning a socket.
        .env_remove("IBUS_ADDRESS")
        .env_remove("IBUS_ADDRESS_FILE")
        .env_remove("GTK_IM_MODULE")
        .env_remove("QT_IM_MODULE")
        .env_remove("XMODIFIERS")
        .env_remove("WAYLAND_SOCKET")
        .env("WAYLAND_DISPLAY", DISPLAY)
        .env("GDK_BACKEND", "wayland")
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "GNOME")
        .env("GSK_RENDERER", "cairo")
        .env("GSETTINGS_BACKEND", "keyfile")
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .env("GTK_A11Y", "none")
        .env("NO_AT_BRIDGE", "1")
        // No route to the system bus or to systemd activation.
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!("unix:path={}/session", root.display()),
        );
    c
}

struct Seat {
    bus: Connection,
    path: OwnedObjectPath,
}
impl Seat {
    async fn set_extension(&self, id: &str, enable: bool) -> Result<()> {
        let shell = zbus::Proxy::new(
            &self.bus,
            "org.gnome.Shell",
            "/org/gnome/Shell",
            "org.gnome.Shell.Extensions",
        )
        .await?;
        let (method, state) = if enable {
            ("EnableExtension", 1.0) // ACTIVE
        } else {
            ("DisableExtension", 2.0) // INACTIVE
        };
        let accepted: bool = shell.call(method, &(id,)).await?;
        ensure!(accepted, "Shell rejected {method}");
        // Enabling an extension loads the module asynchronously.
        for _ in 0..40 {
            let reply = shell.call_method("GetExtensionInfo", &(id,)).await?;
            let body = reply.body();
            let info: std::collections::HashMap<String, Variant<'_>> = body.deserialize()?;
            if info.get("state") == Some(&Variant::F64(state)) {
                return Ok(());
            }
            sleep(Duration::from_millis(50)).await;
        }
        let errors: Vec<String> = shell.call("GetExtensionErrors", &(id,)).await?;
        anyhow::bail!("{method} did not complete: {errors:?}")
    }

    async fn open(root: &Path) -> Result<Self> {
        let bus = Builder::address(format!("unix:path={}/session", root.display()).as_str())
            .build()
            .await?;
        let reply = bus
            .call_method(
                REMOTE,
                "/org/gnome/Mutter/RemoteDesktop",
                REMOTE,
                "CreateSession",
                &(),
            )
            .await?;
        let path: OwnedObjectPath = reply.body().deserialize()?;
        bus.call_method(REMOTE, path.as_str(), SEAT, "Start", &())
            .await?;
        Ok(Self { bus, path })
    }

    async fn edge(&self, symbol: u32, pressed: bool) -> Result<()> {
        self.bus
            .call_method(
                REMOTE,
                self.path.as_str(),
                SEAT,
                "NotifyKeyboardKeysym",
                &(symbol, pressed),
            )
            .await?;
        sleep(Duration::from_millis(45)).await;
        Ok(())
    }

    async fn key(&self, symbol: u32) -> Result<()> {
        self.edge(symbol, true).await?;
        self.edge(symbol, false).await
    }

    async fn type_ascii(&self, text: &[u8]) -> Result<()> {
        for c in text {
            self.key((*c).into()).await?;
        }
        Ok(())
    }

    async fn shortcut(&self, modifiers: &[u32], key: u32) -> Result<()> {
        for &modifier in modifiers {
            self.edge(modifier, true).await?;
        }
        self.key(key).await?;
        for &modifier in modifiers.iter().rev() {
            self.edge(modifier, false).await?;
        }
        sleep(Duration::from_millis(300)).await;
        Ok(())
    }

    async fn check_saved(&self, file: &Path, expected: &str) -> Result<()> {
        self.shortcut(&[0xffe3], b's'.into()).await?;
        let read_line = || -> Result<String> {
            let text = fs::read_to_string(file)?;
            Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
        };
        for _ in 0..20 {
            if read_line()? == expected {
                // Some editors insert a terminating newline on save and leave
                // the cursor on the next line. Resume at the end of line one.
                self.shortcut(&[0xffe3], 0xff50).await?;
                self.key(0xff57).await?;
                return Ok(());
            }
            sleep(Duration::from_millis(75)).await;
        }
        assert_eq!(read_line()?, expected);
        Ok(())
    }
}

fn set_scale(dir: &Path, scale: &str) -> Result<()> {
    ensure!(
        desktop("gdctl", dir)
            .args([
                "set",
                "-L",
                "-M",
                "Meta-0",
                "--primary",
                "--scale",
                scale,
                "-L",
                "-M",
                "Meta-1",
                "--scale",
                "2",
                "--right-of",
                "Meta-0",
            ])
            .status()?
            .success(),
        "virtual monitor configuration failed"
    );
    let state = desktop("gdctl", dir)
        .env("LC_ALL", "C")
        .arg("show")
        .output()?;
    let report = String::from_utf8(state.stdout)?;
    ensure!(
        state.status.success()
            && report.contains(&format!("Scale: {scale}"))
            && report.contains("Scale: 2.0")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated GNOME Shell, gdctl, headless Mutter and GNOME Text Editor"]
async fn native_editor() -> Result<()> {
    exercise_editor(Editor::Gnome, false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated GNOME Shell with XWayland, gdctl and GNOME Text Editor"]
async fn xwayland_editor() -> Result<()> {
    exercise_editor(Editor::Gnome, true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated GNOME Shell with XWayland and the Qt6 FeatherPad editor"]
async fn qt_xwayland() -> Result<()> {
    exercise_editor(Editor::FeatherPad, true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated GNOME Shell with native Wayland Zed and software Vulkan"]
async fn zed_native() -> Result<()> {
    exercise_editor(Editor::Zed, false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated GNOME Shell with native Wayland Ptyxis and a private pseudo-terminal"]
async fn terminal_native() -> Result<()> {
    exercise_editor(Editor::Ptyxis, false).await
}

#[derive(Clone, Copy, PartialEq)]
enum Editor {
    Gnome,
    FeatherPad,
    Zed,
    Ptyxis,
}

impl Editor {
    async fn check(self, seat: &Seat, file: &Path, lines: &[&str]) -> Result<()> {
        if self != Self::Ptyxis {
            return seat.check_saved(file, &lines.concat()).await;
        }
        // The foreground process receives text only after the PTY's line
        // discipline sees Enter. No shell, clipboard or editor is involved.
        seat.key(0xff0d).await?;
        let expected = lines.join("\n") + "\n";
        for _ in 0..20 {
            if fs::read_to_string(file)? == expected {
                return Ok(());
            }
            sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(fs::read_to_string(file)?, expected);
        Ok(())
    }

    fn command(self, dir: &Path) -> Result<Command> {
        match self {
            Self::Gnome => Ok(desktop("gnome-text-editor", dir)),
            Self::Ptyxis => {
                let mut terminal = desktop("/usr/bin/ptyxis", dir);
                // The private bus has no user service manager. Keep the
                // agent from wrapping tee in a systemd-run user scope.
                terminal.env("PATH", "/usr/libexec");
                // Ptyxis may keep its window after a foreground process
                // exits. The lock belongs to tee itself across exec.
                terminal
                    .args(["--standalone", "--", "/usr/bin/flock", "--no-fork"])
                    .arg(dir.join("tty.lock"))
                    .arg("/usr/bin/tee");
                Ok(terminal)
            }
            Self::FeatherPad => {
                let mut qt = desktop("featherpad", dir);
                qt.env("QT_QPA_PLATFORM", "xcb").env("QT_IM_MODULE", "ibus");
                Ok(qt)
            }
            Self::Zed => {
                fs::create_dir_all(dir.join("cfg/zed"))?;
                fs::write(
                    dir.join("cfg/zed/settings.json"),
                    r#"{
                    "auto_update":false,"disable_ai":true,"show_welcome":false,
                    "telemetry":{"metrics":false,"diagnostics":false}
                }"#,
                )?;
                let mut zed = desktop("zed", dir);
                zed.args(["--foreground", "--user-data-dir"])
                    .arg(dir.join("zed-data"))
                    .env("ZED_ALLOW_EMULATED_GPU", "1")
                    .env_remove("ZED_FORCE_X11")
                    .env("VK_DRIVER_FILES", "/usr/share/vulkan/icd.d/lvp_icd.json")
                    .stdout(Stdio::null())
                    .stderr(Stdio::from(fs::File::create(dir.join("zed.log"))?));
                for key in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"] {
                    zed.env(key, "http://127.0.0.1:1");
                }
                Ok(zed)
            }
        }
    }
}

fn xwayland_app(dir: &Path, app: &mut Command) -> Result<()> {
    // Only the display freshly allocated by this test's own Mutter is valid.
    let output = fs::read_to_string(dir.join("shell.log"))?;
    let number: u16 = output
        .split_once("Using public X11 display :")
        .and_then(|(_, tail)| tail.split_once(','))
        .context("headless XWayland not available")?
        .0
        .parse()?;
    let auth = fs::read_dir(dir)?
        .flatten()
        .find(|f| {
            f.file_name()
                .to_string_lossy()
                .starts_with(".mutter-Xwaylandauth.")
        })
        .context("private Xauthority not created")?;
    app.env("DISPLAY", format!(":{number}"))
        .env("XAUTHORITY", auth.path())
        .env("GDK_BACKEND", "x11")
        .env("GTK_IM_MODULE", "ibus");
    Ok(())
}

async fn exercise_editor(app: Editor, xwayland: bool) -> Result<()> {
    timeout(Duration::from_secs(65), async {
        let tmp = prepare(false)?;
        let dir = tmp.path();
        let test_extension = app == Editor::Gnome && !xwayland;
        if test_extension {
            fs::write(
                dir.join("cfg/quills/config.toml"),
                "learning = false\npage_size = 9\n[shortcuts]\nmode = 'Shift'\ntraditional = 'Ctrl+;'\n",
            )?;
            let extensions = dir.join("share/gnome-shell/extensions");
            fs::create_dir_all(&extensions)?;
            install_probe(&extensions)?;
            std::os::unix::fs::symlink(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("packaging/linux")
                    .join(CANDIDATES),
                extensions.join(CANDIDATES),
            )?;
        }
        // Use only the test's Quills registration, even when a system DEB
        // with the same service name has already been installed.
        for name in [
            "dconf.xml",
            "memconf.xml",
            "gtkextension.xml",
            "gtkpanel.xml",
        ] {
            let src = Path::new("/usr/share/ibus/component").join(name);
            if src.is_file() {
                fs::copy(src, dir.join("components").join(name))?;
            }
        }
        let session = session_bus(dir).await?;
        for (schema, key, value) in [
            (
                "input-sources",
                "sources",
                "[('ibus','quills'), ('xkb','us')]",
            ),
            (
                "input-sources",
                "mru-sources",
                "[('ibus','quills'), ('xkb','us')]",
            ),
            ("interface", "enable-animations", "false"),
        ] {
            ensure!(
                desktop("gsettings", dir)
                    .args(["set", &format!("org.gnome.desktop.{schema}"), key, value])
                    .status()?
                    .success()
            );
        }
        // The registry entry must launch the input service. Don't start
        // Quills or set a global engine on the application's behalf.
        let mut shell = desktop("gnome-shell", dir);
        if !xwayland {
            shell.arg("--no-x11");
        }
        let mut shell = Process(
            shell
                .env("LC_ALL", "C")
                .args([
                    "--headless",
                    "--wayland",
                    "--virtual-monitor=1920x1440@60",
                    "--virtual-monitor=1920x1440@60",
                ])
                .arg(format!("--wayland-display={DISPLAY}"))
                .stderr(Stdio::from(fs::File::create(dir.join("shell.log"))?))
                .spawn()?,
        );
        wait_for(&dir.join(DISPLAY)).await?;
        sleep(Duration::from_millis(1900)).await;
        ensure!(shell.0.try_wait()?.is_none(), "GNOME Shell exited");
        set_scale(dir, "1.0")?;
        let seat = Seat::open(dir).await?;
        seat.key(0xff1b).await?; // Leave the startup overview.
        let file = dir.join("check.txt");
        if test_extension {
            ensure!(
                desktop("gsettings", dir)
                    .args(["set", "org.gnome.TextEditor", "wrap-text", "false"])
                    .status()?
                    .success()
            );
            fs::write(&file, "\n".repeat(110) + &"x".repeat(300))?;
        } else {
            fs::write(&file, "")?;
        }
        let mut editor = app.command(dir)?;
        if xwayland {
            xwayland_app(dir, &mut editor)?;
        }
        let mut editor = Process(editor.arg(&file).spawn()?);
        sleep(Duration::from_millis(1650)).await;
        if app == Editor::Zed {
            sleep(Duration::from_secs(3)).await;
            // Select "Stay in Restricted Mode" for the empty test directory.
            seat.shortcut(&[0xffe3, 0xffe9, 0xffe1], b's'.into())
                .await?;
        }
        ensure!(editor.0.try_wait()?.is_none(), "editor failed to start");
        let mut active = false;
        for _ in 0..50 {
            let result = desktop("ibus", dir).arg("engine").output()?;
            if result.status.success() && result.stdout.trim_ascii() == b"quills" {
                active = true;
                break;
            }
            sleep(Duration::from_millis(120)).await;
        }
        ensure!(active, "GNOME did not activate Quills");
        if test_extension {
            seat.set_extension(PROBE, true).await?;
            seat.shortcut(&[0xffe9], 0xffc7).await?; // Maximize.
            seat.shortcut(&[0xffe3], 0xff57).await?; // End of the last long line.
            seat.type_ascii(b"ni").await?;
            let before = geometry(dir, 1920.).await?;
            assert_eq!(before.indicator, ["翎简"]);
            ensure!(
                before.caret[0] >= 1860. && before.caret[1] >= 1380.,
                "missed the bottom right corner {before:?}"
            );
            ensure!(
                before.popup[1] < before.caret[1],
                "popup should flip above the caret"
            );
            seat.key(b'='.into()).await?;
            let after = geometry(dir, 1920.).await?;
            assert_eq!(before.opens, after.opens);
            assert_eq!(before.caret, after.caret);
            assert_eq!(before.popup, after.popup);
            seat.key(0xff1b).await?;
            ensure!(!snapshot(dir).await?.visible, "Esc left a stale popup");
            seat.set_extension(CANDIDATES, true).await?;
            indicator(dir, "简", true).await?;
            seat.type_ascii(b"ni").await?;
            let first = geometry(dir, 1920.).await?;
            // The lexicon can change the number of available candidates.
            let pages = first
                .page
                .as_deref()
                .and_then(|label| label.strip_prefix("1/"))
                .context("missing first page indicator")?
                .parse::<usize>()?;
            ensure!(pages > 1);
            seat.key(b'='.into()).await?;
            let second = geometry(dir, 1920.).await?;
            assert_eq!(second.page, Some(format!("2/{pages}")));
            assert_eq!(first.opens, second.opens);
            assert_eq!(first.caret, second.caret);
            assert_eq!(first.popup, second.popup);
            seat.key(0xff1b).await?;
            seat.set_extension(CANDIDATES, false).await?;
            assert!(indicator(dir, "翎简", false).await?.page.is_none());
            app_search(&seat, dir, 1920.).await?;
            seat.shortcut(&[0xffe3], b'a'.into()).await?;
            seat.key(0xff08).await?;
        }
        seat.type_ascii(b"nihao").await?;
        if test_extension {
            // Apply the style to an open popup without losing the composition.
            seat.set_extension(CANDIDATES, true).await?;
            let start = geometry(dir, 1920.).await?;
            seat.shortcut(&[0xffe1], 0xff0d).await?;
            assert_eq!(geometry(dir, 1920.).await?.opens, start.opens);
            seat.shortcut(&[0xffe1], 0xff0d).await?;
            assert_eq!(geometry(dir, 1920.).await?.opens, start.opens);
            seat.shortcut(&[0xffe1], 0xffc7).await?; // Shift+F10
            seat.key(0xff1b).await?; // Back to the same candidate.
        }
        seat.key(b' '.into()).await?;
        app.check(&seat, &file, &["你好"]).await?;
        if test_extension {
            check_modes(&seat, dir).await?;
        }
        set_scale(dir, "1.5")?;
        sleep(Duration::from_millis(300)).await;
        seat.type_ascii(b"woqubasha3").await?;
        if test_extension {
            geometry(dir, 1280.).await?;
            seat.shortcut(&[0xffe1], 0xff1b).await?; // Undo the partial selection.
            seat.key(b'3'.into()).await?; // Select the same prefix again.
        }
        // Home, Right, Right, apostrophe, space. Only the final composition
        // may be submitted. A duplicated or partial commit fails the check.
        for symbol in [0xff50, 0xff53, 0xff53, 0x27, 0x20] {
            seat.key(symbol).await?;
        }
        app.check(&seat, &file, &["你好", "我去巴刹"]).await?;
        if test_extension {
            app_search(&seat, dir, 1280.).await?;
        }
        // GNOME's default move-to-monitor-right shortcut.
        seat.shortcut(&[0xffeb, 0xffe1], 0xff53).await?;
        if test_extension {
            seat.type_ascii(b"nibuxuyaoshuodezhemedasheng").await?;
            let long = geometry(dir, 960.).await?;
            ensure!(long.popup[3] > long.popup[2], "expected a vertical list");
            seat.key(0xff1b).await?;
            let path = format!("qingchakan/{}/demo.txt", "0".repeat(96));
            seat.type_ascii(path.as_bytes()).await?;
            geometry(dir, 960.).await?;
            seat.shortcut(&[0xffe1], 0xffc7).await?;
            geometry(dir, 960.).await?;
            seat.key(0xff1b).await?;
            seat.key(0xff1b).await?;
        }
        seat.type_ascii(b"maicai").await?;
        if test_extension {
            let short = geometry(dir, 960.).await?;
            ensure!(short.popup[2] > short.popup[3], "expected a horizontal row");
            seat.set_extension(CANDIDATES, false).await?;
            seat.set_extension(PROBE, false).await?;
        }
        seat.key(b' '.into()).await?;
        app.check(&seat, &file, &["你好", "我去巴刹", "买菜"])
            .await?;
        if app != Editor::Ptyxis {
            // The first tap inserts the pending spelling. The second resumes Pinyin.
            seat.type_ascii(b"nihao").await?;
            seat.key(0xffe2).await?;
            seat.type_ascii(b" git ").await?;
            seat.key(0xffe1).await?;
            seat.type_ascii(b"nihao ").await?;
            app.check(
                &seat,
                &file,
                &["你好", "我去巴刹", "买菜", "nihao git 你好"],
            )
            .await?;
        }
        if test_extension {
            // Exercise the unstyled popup too. Take the last character
            // via the keyboard menu, then type a version without a pause.
            seat.shortcut(&[0xffe3], b'a'.into()).await?;
            seat.key(0xff08).await?;
            seat.type_ascii(b"shenqing").await?;
            seat.shortcut(&[0xffe1], 0xffc7).await?;
            seat.key(b'5'.into()).await?;
            seat.type_ascii(b"shengji").await?;
            seat.shortcut(&[0xffe1], b'u'.into()).await?;
            seat.type_ascii(b"buntu26.04 ").await?;
            app.check(&seat, &file, &["请升级Ubuntu26.04"]).await?;
            seat.type_ascii(b"wojiaotaguolai").await?;
            seat.shortcut(&[0xffe1], 0xff51).await?; // Start at the last word.
            seat.key(0xff51).await?;
            seat.key(b'2'.into()).await?;
            app.check(&seat, &file, &["请升级Ubuntu26.04我叫她过来"])
                .await?;
            // Caps Lock flushes the spelling once. Unlocking resumes Pinyin.
            seat.type_ascii(b"ni").await?;
            seat.key(0xffe5).await?;
            seat.type_ascii(b"abc").await?;
            seat.key(0xffe5).await?;
            seat.type_ascii(b"nihao ").await?;
            app.check(&seat, &file, &["请升级Ubuntu26.04我叫她过来niABC你好"])
                .await?;
        }
        if app == Editor::Ptyxis {
            seat.type_ascii(b"203.0.113.100").await?;
            seat.shortcut(&[0xffe1], b';'.into()).await?;
            seat.type_ascii(b"8080").await?;
            app.check(
                &seat,
                &file,
                &["你好", "我去巴刹", "买菜", "203.0.113.100:8080"],
            )
            .await?;
            seat.type_ascii(b"git").await?;
            seat.key(0xffe1).await?;
            seat.type_ascii(b" status").await?;
            app.check(
                &seat,
                &file,
                &[
                    "你好",
                    "我去巴刹",
                    "买菜",
                    "203.0.113.100:8080",
                    "git status",
                ],
            )
            .await?;
            let tty = fs::File::open(dir.join("tty.lock"))?;
            ensure!(tty.try_lock().is_err(), "tee did not acquire its test lock");
            seat.shortcut(&[0xffe3], b'c'.into()).await?;
            timeout(Duration::from_secs(3), async {
                while tty.try_lock().is_err() {
                    sleep(Duration::from_millis(40)).await;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("Ctrl+C did not reach tee")??;
        }
        let lock = fs::File::open(dir.join("data/quills/writer.lock"))?;
        ensure!(lock.try_lock().is_err(), "IBus service is not running");
        drop(editor);
        drop(shell);
        drop(session);
        timeout(Duration::from_secs(3), async {
            while lock.try_lock().is_err() {
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await?;
        Ok(())
    })
    .await?
}
