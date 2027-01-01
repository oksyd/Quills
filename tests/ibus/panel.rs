//! Opt-in, real GTK IBus panel on a private Xvfb display. No default display,
//! user desktop, OS-level key injection or clipboard access.
use super::*;
use std::io::{BufRead, BufReader};
use x11rb::{
    connection::Connection as _,
    protocol::xproto::{
        ClientMessageEvent, ConfigureWindowAux, ConnectionExt, EventMask, ImageFormat, MapState,
    },
    rust_connection::RustConnection,
};

pub(super) fn xvfb(root: &Path) -> Result<(Process, String)> {
    display_server(root, "1120x900x24")
}

pub(super) fn display_server(root: &Path, resolution: &str) -> Result<(Process, String)> {
    let mut server = Process(
        isolated("Xvfb", root)
            .args([
                "-displayfd",
                "1",
                "-nolisten",
                "tcp",
                "-screen",
                "0",
                resolution,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::from(fs::File::create(root.join("xvfb.log"))?))
            .spawn()
            .context("install Xvfb to measure the GTK panel")?,
    );
    let mut number = String::new();
    BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut number)?;
    ensure!(
        server.0.try_wait()?.is_none(),
        "Xvfb could not allocate an isolated display"
    );
    let number: u16 = number.trim().parse()?;
    Ok((server, format!(":{number}")))
}

fn painted(x: &RustConnection, window: u32) -> Result<bool> {
    let frame = x
        .get_image(ImageFormat::Z_PIXMAP, window, 96, 100, 240, 150, u32::MAX)?
        .reply()?;
    ensure!(
        frame.depth == 24 && frame.data.len() == 240 * 150 * 4,
        "unexpected Xvfb pixel format"
    );
    // Background alone is insufficient. Wait for the selected candidate's
    // coloured highlight and the dark glyphs of the remaining numbered rows.
    let mut coloured = 0;
    let mut ink = 0;
    for &[r, g, b, _] in frame.data.as_chunks::<4>().0 {
        if r.max(g).max(b) - r.min(g).min(b) > 45 {
            coloured += 1;
        } else if (10..=140).contains(&r) {
            ink += 1;
        }
    }
    Ok(coloured > 40 && ink > 35)
}

async fn wait_frame(x: &RustConnection, window: u32, visible: bool) -> Result<()> {
    let start = Instant::now();
    while painted(x, window)? != visible {
        ensure!(
            start.elapsed() < Duration::from_secs(3),
            "waiting for panel visibility {visible}"
        );
        sleep(Duration::from_millis(1)).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated Xvfb, ibus-ui-gtk3, Chinese fonts and dbus-daemon"]
async fn measure_panel() -> Result<()> {
    let mut rig = launch(false).await?;
    let dir = rig.tmp.path();
    let (_server, display) = xvfb(dir)?;
    let (x, screen) = x11rb::connect(Some(&display))?;
    let window = x.setup().roots[screen].root;
    let mut panel = Process(
        isolated("/usr/libexec/ibus-ui-gtk3", dir)
            .env("DISPLAY", display)
            .env("GDK_BACKEND", "x11")
            .env("GSETTINGS_BACKEND", "memory")
            .env("GTK_THEME", "Adwaita")
            .env("NO_AT_BRIDGE", "1")
            .env("XDG_CURRENT_DESKTOP", "XFCE")
            .spawn()?,
    );
    let start = Instant::now();
    loop {
        if rig
            .bus
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetNameOwner",
                &("org.freedesktop.IBus.Panel",),
            )
            .await
            .is_ok()
        {
            break;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(4) && panel.0.try_wait()?.is_none(),
            "GTK panel failed to register"
        );
        sleep(Duration::from_millis(20)).await;
    }
    sleep(Duration::from_millis(250)).await;
    let (bus, ctx) = (&rig.bus, &rig.ctx);
    bus.call_method(BUS, ctx.as_str(), CTX, "FocusOut", &())
        .await?;
    // Preedit and focus are supported by the test client. Delegate the
    // lookup table to the actual IBus panel rather than the test client.
    bus.call_method(BUS, ctx.as_str(), CTX, "SetCapabilities", &(1u32 | 8,))
        .await?;
    bus.call_method(BUS, ctx.as_str(), CTX, "FocusIn", &())
        .await?;
    bus.call_method(BUS, ROOT, BUS, "SetGlobalEngine", &("quills",))
        .await?;
    bus.call_method(
        BUS,
        ctx.as_str(),
        CTX,
        "SetCursorLocation",
        &(100i32, 100i32, 1i32, 16i32),
    )
    .await?;
    sleep(Duration::from_millis(80)).await;
    ensure!(!painted(&x, window)?, "panel visible before the first key");
    let mut elapsed = Vec::new();
    for _ in 0..500 {
        let start = Instant::now();
        ensure!(process(bus, ctx, b'a' as u32).await?, "first key rejected");
        wait_frame(&x, window, true).await?;
        elapsed.push(start.elapsed());
        ensure!(process(bus, ctx, 0xff1b).await?);
        wait_frame(&x, window, false).await?;
    }
    timings(
        "key to painted candidate pixels (IBus GTK panel on Xvfb)",
        &mut elapsed,
    );
    terminate(&mut rig.service)
}

/// Identify a mapped top-level settings window on our otherwise empty
/// display. The minimum window size is 680 x 480 logical pixels.
pub(super) fn settings_windows(x: &RustConnection, root: u32) -> Result<Vec<u32>> {
    let mut windows = vec![];
    for win in x.query_tree(root)?.reply()?.children {
        if let Ok(geom) = x.get_geometry(win)?.reply()
            && geom.width >= 680
            && geom.height >= 480
            && x.get_window_attributes(win)?.reply()?.map_state == MapState::VIEWABLE
        {
            windows.push(win);
        }
    }
    Ok(windows)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "IBus while opening, activating and closing Settings on an isolated Xvfb"]
async fn measure_settings() -> Result<()> {
    let mut rig = launch(false).await?;
    let dir = rig.tmp.path();
    let (_server, display) = xvfb(dir)?;
    let (x, screen) = x11rb::connect(Some(&display))?;
    let root = x.setup().roots[screen].root;
    let open = || {
        let mut c = isolated(BINARY, dir);
        c.arg("settings")
            .env("DISPLAY", &display)
            .env("LIBGL_ALWAYS_SOFTWARE", "1");
        c
    };
    let pid = rig.service.0.id();
    let state = dir.join("state/quills/window.toml");
    fs::create_dir_all(state.parent().unwrap())?;
    fs::write(&state, "page=2\nwidth=1032\nheight=760\n")?;
    eprintln!("before settings, service PSS = {} KiB", memory_kib(pid)?);
    let mut ui = Process(open().spawn()?);
    measure_signal(&rig, 500, "IBus lookup during settings startup").await?;
    let start = Instant::now();
    let win = loop {
        if let [window] = settings_windows(&x, root)?.as_slice() {
            break *window;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(10) && ui.0.try_wait()?.is_none(),
            "settings window did not open"
        );
        sleep(Duration::from_millis(40)).await;
    };
    let second = timeout(
        Duration::from_secs(5),
        tokio::process::Command::from(open())
            .kill_on_drop(true)
            .status(),
    )
    .await??;
    ensure!(second.success());
    assert_eq!(settings_windows(&x, root)?, [win]);
    let geometry = x.get_geometry(win)?.reply()?;
    assert_eq!((geometry.width, geometry.height), (1032, 760));
    x.configure_window(win, &ConfigureWindowAux::new().width(1024).height(750))?
        .check()?;
    measure_signal(&rig, 500, "IBus lookup with settings open").await?;
    eprintln!(
        "settings open, service PSS = {} KiB, window process PSS = {} KiB",
        memory_kib(pid)?,
        memory_kib(ui.0.id())?
    );
    let protocols = x.intern_atom(false, b"WM_PROTOCOLS")?.reply()?.atom;
    let close = x.intern_atom(false, b"WM_DELETE_WINDOW")?.reply()?.atom;
    let event = ClientMessageEvent::new(32, win, protocols, [close, 0, 0, 0, 0]);
    x.send_event(false, win, EventMask::NO_EVENT, event)?
        .check()?;
    timeout(Duration::from_secs(6), async {
        loop {
            if let Some(status) = ui.0.try_wait()? {
                ensure!(status.success(), "settings did not exit cleanly");
                return Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await??;
    assert!(settings_windows(&x, root)?.is_empty());
    let saved: toml::Table = toml::from_str(&fs::read_to_string(&state)?)?;
    // The legacy Candidates page (2) now opens and saves as Input (1).
    assert_eq!(saved["page"].as_integer(), Some(1));
    assert_eq!(saved["width"].as_integer(), Some(1024));
    assert_eq!(saved["height"].as_integer(), Some(750));
    measure_signal(&rig, 500, "IBus lookup after closing settings").await?;
    terminate(&mut rig.service)
}
