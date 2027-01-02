//! Run explicitly on a machine with ibus-daemon and dbus-daemon installed.
//! Every socket, component XML and persistent path belongs to this test.
#![cfg(target_os = "linux")]

mod accessibility;
mod panel;
mod wayland;
mod webdav;

use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};
use zbus::{Connection, OwnedObjectPath, Variant, connection::Builder};

const BUS: Option<&str> = Some("org.freedesktop.IBus");
const ROOT: &str = "/org/freedesktop/IBus";
const CTX: Option<&str> = Some("org.freedesktop.IBus.InputContext");
const BINARY: &str = env!("CARGO_BIN_EXE_quills");
const COMPONENT_XML: &str = include_str!("../../packaging/linux/quills.xml");

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn isolated(exe: &str, dir: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env("HOME", dir)
        .env("LC_ALL", "C.UTF-8")
        .env("DISPLAY", ":191")
        .env_remove("AT_SPI_BUS_ADDRESS")
        .env_remove("XAUTHORITY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("IBUS_ADDRESS_FILE")
        .env_remove("DBUS_STARTER_ADDRESS")
        .env_remove("DBUS_STARTER_BUS_TYPE")
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CONFIG_HOME", dir.join("cfg"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("XDG_RUNTIME_DIR", dir)
        .env(
            "XDG_DATA_DIRS",
            format!("{}/share:/usr/local/share:/usr/share", dir.display()),
        )
        .env("IBUS_COMPONENT_PATH", dir.join("components"))
        .env("IBUS_ADDRESS", format!("unix:path={}/ibus", dir.display()))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/session", dir.display()),
        );
    cmd
}

async fn wait_for(path: &Path) -> Result<()> {
    for _ in 0..150 {
        if path.try_exists()? {
            return Ok(());
        }
        sleep(Duration::from_millis(30)).await;
    }
    anyhow::bail!("socket startup timed out")
}

async fn process(conn: &Connection, id: &OwnedObjectPath, key: u32) -> Result<bool> {
    let result = conn
        .call_method(BUS, id.as_str(), CTX, "ProcessKeyEvent", &(key, 0u32, 0u32))
        .await?;
    Ok(result.body().deserialize()?)
}

async fn field(bus: &Connection, ctx: &OwnedObjectPath, purpose: u32, hints: u32) -> Result<()> {
    bus.call_method(
        BUS,
        ctx.as_str(),
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &(
            "org.freedesktop.IBus.InputContext",
            "ContentType",
            Variant::from((purpose, hints)),
        ),
    )
    .await?;
    sleep(Duration::from_millis(60)).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires ibus-daemon and dbus-daemon"]
async fn registered_input_context() -> Result<()> {
    timeout(Duration::from_secs(25), exercise()).await?
}

async fn next_choices(stream: &mut zbus::proxy::SignalStream<'_>) -> Result<Vec<String>> {
    let message = timeout(Duration::from_secs(3), stream.next())
        .await?
        .context("missing candidate update")?;
    let body = message.body();
    let (Variant::Structure(table), true) = body.deserialize::<(Variant<'_>, bool)>()? else {
        anyhow::bail!("expected a visible lookup table");
    };
    let Variant::Array(items) = &table.fields()[7] else {
        anyhow::bail!("missing candidate array");
    };
    items
        .inner()
        .iter()
        .map(|item| {
            let Variant::Variant(value) = item else {
                anyhow::bail!("missing candidate")
            };
            let Variant::Structure(text) = value.as_ref() else {
                anyhow::bail!("missing candidate text")
            };
            let Variant::Str(label) = &text.fields()[2] else {
                anyhow::bail!("missing candidate label")
            };
            Ok(label.to_string())
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn revise_a_middle_word_in_the_native_lookup_table() -> Result<()> {
    let rig = launch(false).await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let key = |symbol| process(&rig.bus, &rig.ctx, symbol);
    for &ch in b"wojiaotaguolai" {
        assert!(key(ch.into()).await?);
    }
    let mut stream = zbus::MessageStream::from(&rig.bus);
    let mut updates = ctx.receive_signal("UpdateLookupTable").await?;
    let handled: bool = ctx
        .call("ProcessKeyEvent", &(0xff51u32, 0u32, 1u32))
        .await?;
    assert!(handled);
    assert_eq!(next_choices(&mut updates).await?[0], "过来");
    let mut preedits = ctx.receive_signal("UpdatePreeditText").await?;
    assert!(key(0xff51).await?);
    let choices = next_choices(&mut updates).await?;
    let other = choices
        .iter()
        .take(5)
        .position(|s| s == "她")
        .context("missing homophone")?;
    let update = timeout(Duration::from_secs(3), preedits.next())
        .await?
        .context("missing preedit")?;
    let body = update.body();
    let (Variant::Structure(text), 3, true) = body.deserialize::<(Variant<'_>, u32, bool)>()?
    else {
        anyhow::bail!("expected the cursor after the third character")
    };
    assert_eq!(text.fields()[2], Variant::from("我叫他过来"));
    let Variant::Variant(attrs) = &text.fields()[3] else {
        anyhow::bail!("missing text attributes")
    };
    let Variant::Structure(list) = attrs.as_ref() else {
        anyhow::bail!("missing attribute list")
    };
    let Variant::Array(items) = &list.fields()[2] else {
        anyhow::bail!("missing attribute array")
    };
    let [Variant::Variant(attr)] = items.inner() else {
        anyhow::bail!("expected a single underline")
    };
    let Variant::Structure(underline) = attr.as_ref() else {
        anyhow::bail!("missing underline")
    };
    assert_eq!(
        &underline.fields()[2..],
        &[
            Variant::U32(1),
            Variant::U32(1),
            Variant::U32(2),
            Variant::U32(3)
        ]
    );
    assert!(key(b'1' as u32 + other as u32).await?);
    expect_commit(&rig.ctx, &mut stream, "我叫她过来").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn learn_a_compound_only_after_two_commits_in_the_same_field() -> Result<()> {
    timeout(Duration::from_secs(20), exercise_compound()).await?
}

async fn exercise_compound() -> Result<()> {
    let rig = launch(true).await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let key = |symbol| process(&rig.bus, &rig.ctx, symbol);
    for _ in 0..2 {
        for &ch in b"xing'y" {
            assert!(key(ch.into()).await?);
        }
        let mut updates = ctx.receive_signal("UpdateLookupTable").await?;
        assert!(key(b'a'.into()).await?);
        let mut stream = zbus::MessageStream::from(&rig.bus);
        for part in ["星", "芽"] {
            let choices = next_choices(&mut updates).await?;
            assert_ne!(choices[0], "星芽");
            let index = choices
                .iter()
                .position(|s| s == part)
                .context("missing part")?;
            // Use the default five-item pages, as on a compact keyboard.
            for _ in 0..index / 5 {
                assert!(key(b'='.into()).await?);
                next_choices(&mut updates).await?;
            }
            assert!(key(b'1' as u32 + (index % 5) as u32).await?);
        }
        expect_commit(&rig.ctx, &mut stream, "星芽").await?;
    }
    for private in [false, true, false] {
        field(&rig.bus, &rig.ctx, 0, if private { 1 << 11 } else { 0 }).await?;
        for &ch in b"xingy" {
            assert!(key(ch.into()).await?);
        }
        let mut updates = ctx.receive_signal("UpdateLookupTable").await?;
        assert!(key(b'a'.into()).await?);
        assert_eq!(next_choices(&mut updates).await?[0] == "星芽", !private);
        assert!(key(0xff1b).await?);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn symbols_preserve_code_and_select_only_when_requested() -> Result<()> {
    let rig = launch(false).await?;
    let dir = rig.tmp.path();
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let key = |symbol| process(&rig.bus, &rig.ctx, symbol);
    let mut commits = ctx.receive_signal("CommitText").await?;
    for (keys, expected) in [
        ("id123\r", "id123"),
        ("flag=true\r", "flag=true"),
        ("gengxinUbuntu26.04,", "更新Ubuntu26.04，"),
        ("ranhouzhongqi ", "然后重启"),
        ("pingguo\\xiangjiao ", "苹果、香蕉"),
        ("ni;", "你；"),
    ] {
        for byte in keys.bytes() {
            let symbol = if byte == b'\r' { 0xff0d } else { byte.into() };
            assert!(key(symbol).await?, "{keys:?}");
        }
        let event = timeout(Duration::from_secs(2), commits.next())
            .await?
            .context("missing committed text")?;
        let body = event.body();
        let Variant::Structure(text) = body.deserialize::<Variant<'_>>()? else {
            anyhow::bail!("missing IBus text")
        };
        assert_eq!(text.fields()[2], Variant::from(expected), "{keys:?}");
    }
    let settings = dir.join("quick.toml");
    fs::write(&settings, "quick_select = true\nlearning = false\n")?;
    ensure!(
        isolated(BINARY, dir)
            .arg("config")
            .arg(settings)
            .output()?
            .status
            .success()
    );
    for (keys, index) in [(";", 1), ("''", 2)] {
        assert!(key(b'n'.into()).await?);
        let mut updates = ctx.receive_signal("UpdateLookupTable").await?;
        assert!(key(b'i'.into()).await?);
        let choices = next_choices(&mut updates).await?;
        let mut stream = zbus::MessageStream::from(&rig.bus);
        for byte in keys.bytes() {
            assert!(key(byte.into()).await?);
        }
        expect_commit(&rig.ctx, &mut stream, &choices[index]).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn save_a_word_directly_from_the_candidate_menu() -> Result<()> {
    let rig = launch(true).await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let key = |symbol| process(&rig.bus, &rig.ctx, symbol);
    for &ch in b"xing'y" {
        assert!(key(ch.into()).await?);
    }
    let mut updates = ctx.receive_signal("UpdateLookupTable").await?;
    assert!(key(b'a'.into()).await?);
    for part in ["星", "芽"] {
        let choices = next_choices(&mut updates).await?;
        let index = choices
            .iter()
            .position(|s| s == part)
            .context("missing part")?;
        for _ in 0..index / 5 {
            assert!(key(b'='.into()).await?);
            next_choices(&mut updates).await?;
        }
        if part == "星" {
            assert!(key(b'1' as u32 + (index % 5) as u32).await?);
            continue;
        }
        for _ in 0..index % 5 {
            assert!(key(0xff54).await?);
            next_choices(&mut updates).await?;
        }
        assert!(key(0xff67).await?);
        let menu = next_choices(&mut updates).await?;
        let add = menu
            .iter()
            .position(|s| s.contains("星芽") && s.contains("xing ya"))
            .context("missing combined word")?;
        assert!(key(b'1' as u32 + add as u32).await?);
        assert_eq!(next_choices(&mut updates).await?, choices);
        assert_eq!(next_choices(&mut updates).await?, choices);
    }
    let mut stream = zbus::MessageStream::from(&rig.bus);
    assert!(key(32).await?);
    expect_commit(&rig.ctx, &mut stream, "星芽").await?;
    let db = rusqlite::Connection::open(rig.tmp.path().join("data/quills/user.db"))?;
    let py: String = db.query_row("SELECT py FROM user_words WHERE text = '星芽'", [], |r| {
        r.get(0)
    })?;
    assert_eq!(py, "xing ya");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn learning_pause_follows_the_app_across_contexts_and_never_edits_config() -> Result<()> {
    let mut rig = launch(true).await?;
    let mut current = rig.ctx.clone();
    for (app, pause) in [
        ("gtk4:org.quills.Editor", Some(1u32)),
        ("gtk4:org.quills.Reader", None),
        ("gtk4:org.quills.Editor", None),
        ("gtk4:org.quills.Editor", Some(0)),
    ] {
        rig.bus
            .call_method(BUS, current.as_str(), CTX, "FocusOut", &())
            .await?;
        current = activate_context(&rig.bus, app).await?;
        let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), current.as_str(), CTX.unwrap()).await?;
        if let Some(state) = pause {
            ctx.call::<_, _, ()>("PropertyActivate", &("pause_learning", state))
                .await?;
        }
        let mut stream = zbus::MessageStream::from(&rig.bus);
        for &ch in b"nihao " {
            assert!(process(&rig.bus, &current, ch.into()).await?);
        }
        expect_commit(&current, &mut stream, "你好").await?;
    }
    terminate(&mut rig.service)?;
    let root = rig.tmp.path();
    assert!(!root.join("cfg/quills/config.toml").exists());
    let db = rusqlite::Connection::open(root.join("data/quills/user.db"))?;
    let count: i64 = db.query_row("SELECT sum(count) FROM word_stats", [], |r| r.get(0))?;
    assert_eq!(count, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn candidate_actions_in_the_native_lookup_table() -> Result<()> {
    timeout(Duration::from_secs(20), exercise_candidate_actions()).await?
}

async fn exercise_candidate_actions() -> Result<()> {
    let rig = launch(false).await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let key = |symbol| process(&rig.bus, &rig.ctx, symbol);
    let mut updates = ctx.receive_signal("UpdateLookupTable").await?;
    for ch in b"ni" {
        assert!(key((*ch).into()).await?);
        next_choices(&mut updates).await?;
    }
    assert!(key(0xff54).await?);
    let original = next_choices(&mut updates).await?;
    assert_eq!(original[0], "你");
    let handled: bool = ctx
        .call("ProcessKeyEvent", &(0xffc7u32, 0u32, 1u32))
        .await?;
    assert!(handled);
    let menu = next_choices(&mut updates).await?;
    assert_eq!(
        menu,
        ["Pin", "Move down", "Hide", "Plain text · Shift+Enter"]
    );
    assert!(key(0xff1b).await?);
    assert_eq!(next_choices(&mut updates).await?, original);
    assert!(key(0xff67).await?);
    assert_eq!(next_choices(&mut updates).await?, menu);
    assert!(key(b'1'.into()).await?);
    // First the old numbering while SQLite is busy, then the saved preference.
    assert_eq!(next_choices(&mut updates).await?, original);
    let updated = next_choices(&mut updates).await?;
    assert_eq!(updated[0], original[1]);
    assert!(key(0xff67).await?);
    let menu = next_choices(&mut updates).await?;
    assert_eq!(menu[0], "Unpin");
    assert_eq!(menu.last().unwrap(), "Undo last change");
    assert!(key(b'5'.into()).await?);
    assert_eq!(next_choices(&mut updates).await?, updated);
    assert_eq!(next_choices(&mut updates).await?, original);
    assert!(key(0xff67).await?);
    assert_eq!(next_choices(&mut updates).await?[2], "Hide");
    assert!(key(b'3'.into()).await?);
    assert_eq!(next_choices(&mut updates).await?, original);
    let hidden = next_choices(&mut updates).await?;
    assert!(!hidden.contains(&original[0]));
    let handled: bool = ctx
        .call("ProcessKeyEvent", &(0xff1bu32, 0u32, 1u32))
        .await?;
    assert!(handled);
    assert_eq!(next_choices(&mut updates).await?, hidden);
    assert_eq!(next_choices(&mut updates).await?, original);
    // Press undo before the first transaction can finish. Even briefly
    // displaying the hidden list here would change the numbered choices.
    let db = rusqlite::Connection::open(rig.tmp.path().join("data/quills/user.db"))?;
    let version = || db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0));
    let prefs = || {
        db.query_row("SELECT count(*) FROM candidate_prefs", [], |row| {
            row.get::<_, i64>(0)
        })
    };
    for keep_typing in [false, true] {
        db.execute_batch("BEGIN IMMEDIATE")?;
        let before = version()?;
        assert!(key(0xff67).await?);
        assert_eq!(next_choices(&mut updates).await?[2], "Hide");
        assert!(key(b'3'.into()).await?);
        assert_eq!(next_choices(&mut updates).await?, original);
        let handled: bool = ctx
            .call("ProcessKeyEvent", &(0xff1bu32, 0u32, 1u32))
            .await?;
        assert!(handled);
        assert_eq!(next_choices(&mut updates).await?, original);
        if keep_typing {
            for &c in b"hao" {
                assert!(key(c.into()).await?);
                next_choices(&mut updates).await?;
            }
        }
        db.execute_batch("ROLLBACK")?;
        if keep_typing {
            // Observe a real transaction, not the unchanged database before
            // the first write. Neither reply may replace the new choices.
            timeout(Duration::from_secs(2), async {
                while version()? == before || prefs()? != 0 {
                    sleep(Duration::from_millis(10)).await;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await??;
            assert!(
                timeout(Duration::from_millis(100), updates.next())
                    .await
                    .is_err()
            );
        } else {
            assert_eq!(next_choices(&mut updates).await?, original);
        }
        assert_eq!(prefs()?, 0);
    }
    drop(updates);
    let mut stream = zbus::MessageStream::from(&rig.bus);
    assert!(key(32).await?);
    expect_commit(&rig.ctx, &mut stream, "你好").await?;
    drop(stream);
    for ch in b"yongRust1.101.0bianyi" {
        assert!(key((*ch).into()).await?);
    }
    let mut stream = zbus::MessageStream::from(&rig.bus);
    assert!(key(32).await?);
    expect_commit(&rig.ctx, &mut stream, "用Rust1.101.0编译").await?;
    drop(stream);
    for ch in b"user" {
        assert!(key((*ch).into()).await?);
    }
    assert!(key(0xff67).await?);
    assert!(key(0xff57).await?);
    assert!(key(0xff0d).await?);
    for ch in b"1@example.org" {
        assert!(key((*ch).into()).await?);
    }
    let mut stream = zbus::MessageStream::from(&rig.bus);
    // This receiver retains every preedit, hint and reply until each long
    // sequence is complete. Leave enough space for all of them, including
    // the final CommitText, so it never blocks the key dispatch itself.
    stream.set_max_queued(256_usize.try_into()?);
    assert!(key(0xff0d).await?);
    expect_commit(&rig.ctx, &mut stream, "user1@example.org").await?;
    for ch in b"nihao1" {
        assert!(key((*ch).into()).await?);
    }
    expect_commit(&rig.ctx, &mut stream, "你好").await?;
    for ch in b"wojiaotaguolai" {
        assert!(key((*ch).into()).await?);
    }
    let handled: bool = ctx
        .call("ProcessKeyEvent", &(0xff51u32, 0u32, 1u32))
        .await?;
    assert!(handled);
    for code in [0xff51, 0xff54, b'b'.into(), b'a'.into(), 32] {
        assert!(key(code).await?);
    }
    expect_commit(&rig.ctx, &mut stream, "我叫她过来吧").await?;
    for ch in b"user1@example.org " {
        assert!(key((*ch).into()).await?);
    }
    expect_commit(&rig.ctx, &mut stream, "user1@example.org ").await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn multiline_phrase_preview_and_insertion_in_the_native_table() -> Result<()> {
    let rig = launch(true).await?;
    let dir = rig.tmp.path();
    let phrase = format!("Hello,\n{}👩‍💻\nThanks!", "羽毛".repeat(20));
    let file = dir.join("phrases.jsonl");
    fs::write(
        &file,
        serde_json::json!({"code":"msg","text":phrase,"rank":5}).to_string(),
    )?;
    ensure!(
        isolated(BINARY, dir)
            .args(["dict", "import", "--phrases", "--apply"])
            .arg(file)
            .output()?
            .status
            .success()
    );
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let key = |symbol| process(&rig.bus, &rig.ctx, symbol);
    for ch in b"ms" {
        assert!(key((*ch).into()).await?);
    }
    let mut updates = ctx.receive_signal("UpdateLookupTable").await?;
    assert!(key(b'g'.into()).await?);
    let table = next_choices(&mut updates).await?;
    assert!(
        table[0].starts_with("Hello, ↵ ")
            && table[0].ends_with("Thanks!")
            && table[0].contains('…')
    );
    assert!(key(0xff67).await?);
    assert_eq!(next_choices(&mut updates).await?[0], "Preview full text");
    assert!(key(0xff0d).await?);
    let mut complete = String::new();
    for i in 0..3 {
        if i > 0 {
            assert!(key(0xff53).await?);
        }
        let chunk = next_choices(&mut updates).await?;
        assert_eq!(chunk.len(), 1);
        complete.push_str(&chunk[0]);
    }
    assert_eq!(complete, phrase.replace('\n', " ↵ "));
    let mut stream = zbus::MessageStream::from(&rig.bus);
    assert!(key(32).await?);
    expect_commit(&rig.ctx, &mut stream, &phrase).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn shell_focus_with_a_stationary_caret() -> Result<()> {
    let rig = launch(false).await?;
    let id = activate_context(&rig.bus, "gnome-shell").await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), id.as_str(), CTX.unwrap()).await?;
    let mut tables = ctx.receive_signal("UpdateLookupTable").await?;
    for cancel in [false, true] {
        ctx.call::<_, _, ()>("FocusOut", &()).await?;
        ctx.call::<_, _, ()>("FocusIn", &()).await?;
        assert!(process(&rig.bus, &id, b'n'.into()).await?);
        if cancel {
            assert!(process(&rig.bus, &id, 0xff1b).await?);
        }
        // A client that never sends SetCursorLocation must still see the
        // current composition, but a cancelled one must never reappear.
        let mut visible = 0;
        while let Ok(Some(message)) = timeout(Duration::from_millis(180), tables.next()).await {
            let (_, show) = message.body().deserialize::<(Variant<'_>, bool)>()?;
            visible += usize::from(show);
        }
        assert_eq!(visible, usize::from(!cancel));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn composition_presentation_and_property_switches() -> Result<()> {
    let rig = launch(false).await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let key = |symbol| process(&rig.bus, &rig.ctx, symbol);
    let (): () = ctx
        .call("SetCapabilities", &(1u32 | 2 | 4 | 8 | 16,))
        .await?;
    for &c in b"niha" {
        assert!(key(c.into()).await?);
    }
    let mut preedits = ctx.receive_signal("UpdatePreeditText").await?;
    assert!(key(b'o'.into()).await?);
    let update = timeout(Duration::from_secs(2), preedits.next())
        .await?
        .context("missing preedit")?;
    let body = update.body();
    let (Variant::Structure(text), 6, true) = body.deserialize::<(Variant<'_>, u32, bool)>()?
    else {
        anyhow::bail!("expected a cursor after the spaced spelling")
    };
    assert_eq!(text.fields()[2], Variant::from("ni hao"));
    for keyval in [0xff54, 0xff56, 0xff55] {
        assert!(key(keyval).await?);
    }
    ensure!(
        timeout(Duration::from_millis(100), preedits.next())
            .await
            .is_err(),
        "navigation rewrote the preedit"
    );
    drop(preedits);
    let mut stream = zbus::MessageStream::from(&rig.bus);
    for (property, state) in [("punctuation", 0u32), ("traditional", 1), ("InputMode", 0)] {
        let (): () = ctx.call("PropertyActivate", &(property, state)).await?;
    }
    expect_commit(&rig.ctx, &mut stream, "nihao").await?;
    assert!(!key(b'a'.into()).await?);
    let (): () = ctx.call("PropertyActivate", &("InputMode", 1u32)).await?;
    for &c in b"user" {
        assert!(key(c.into()).await?);
    }
    let handled: bool = ctx
        .call("ProcessKeyEvent", &(0xff0du32, 0u32, 1u32))
        .await?;
    assert!(handled);
    for &c in b"123" {
        assert!(key(c.into()).await?);
    }
    assert!(key(0xff0d).await?);
    expect_commit(&rig.ctx, &mut stream, "user123").await?;
    for &c in b"nihao " {
        assert!(key(c.into()).await?);
    }
    expect_commit(&rig.ctx, &mut stream, "你好").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn recent_apps_require_input_in_a_non_private_field() -> Result<()> {
    let rig = launch(true).await?;
    let bus = Builder::address(format!("unix:path={}/session", rig.tmp.path().display()).as_str())
        .build()
        .await?;
    let management = zbus::Proxy::new(
        &bus,
        "org.quills.Management",
        "/org/quills/Management",
        "org.quills.Management",
    )
    .await?;
    let version: String = management.get_property("Version").await?;
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    let recent = async || -> Result<Vec<String>> {
        let json: String = management.call("Execute", &(r#""RecentApps""#,)).await?;
        let reply: serde_json::Value = serde_json::from_str(&json)?;
        Ok(serde_json::from_str(
            reply["body"].as_str().context("missing recent apps")?,
        )?)
    };
    assert!(recent().await?.is_empty());
    // The initial engine activation can receive only an anonymous FocusIn.
    // A subsequent client gets FocusInId once IBus knows the engine properties.
    rig.bus
        .call_method(BUS, rig.ctx.as_str(), CTX, "FocusOut", &())
        .await?;
    let ctx = activate_context(&rig.bus, "gtk4:org.quills.Editor").await?;
    for private in [true, false] {
        field(&rig.bus, &ctx, 0, if private { 1 << 11 } else { 0 }).await?;
        for &key in b"nihao " {
            assert!(process(&rig.bus, &ctx, key.into()).await?);
        }
        if private {
            assert_eq!(recent().await?, Vec::<String>::new());
        } else {
            assert_eq!(recent().await?, ["org.quills.Editor"]);
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn app_menu_changes_only_the_current_unprotected_app() -> Result<()> {
    let rig = launch(true).await?;
    rig.bus
        .call_method(BUS, rig.ctx.as_str(), CTX, "FocusOut", &())
        .await?;
    let ctx = activate_context(&rig.bus, "gtk4:org.quills.Editor").await?;
    let proxy = zbus::Proxy::new(&rig.bus, BUS.unwrap(), ctx.as_str(), CTX.unwrap()).await?;
    let activate = async |name: &str, state: u32| {
        proxy
            .call::<_, _, ()>("PropertyActivate", &(name, state))
            .await
    };
    let file = rig.tmp.path().join("cfg/quills/config.toml");
    field(&rig.bus, &ctx, 0, 1 << 11).await?;
    activate("app.english", 1).await?;
    field(&rig.bus, &ctx, 0, 0).await?;
    activate("app.english", 0).await?;
    assert!(process(&rig.bus, &ctx, b'n'.into()).await?);
    assert!(!file.exists());
    activate("app.english", 1).await?;
    timeout(Duration::from_secs(2), async {
        while !file.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let saved = fs::read_to_string(&file)?.parse::<toml::Table>()?;
    assert_eq!(
        saved["apps"]["org.quills.Editor"]["mode"].as_str(),
        Some("english")
    );
    // The current preedit survives the default change.
    let mut stream = zbus::MessageStream::from(&rig.bus);
    for c in b"ihao " {
        assert!(process(&rig.bus, &ctx, (*c).into()).await?);
    }
    expect_commit(&ctx, &mut stream, "你好").await?;
    assert!(!process(&rig.bus, &ctx, b'a'.into()).await?);
    activate("app.auto", 1).await?;
    timeout(Duration::from_secs(2), async {
        loop {
            if !fs::read_to_string(&file)
                .unwrap_or_default()
                .contains("org.quills.Editor")
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert!(process(&rig.bus, &ctx, b'a'.into()).await?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn structured_fields_and_caps_lock_bypass_conversion_temporarily() -> Result<()> {
    let rig = launch(false).await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let press = async |key: u32, state: u32| {
        ctx.call::<_, _, bool>("ProcessKeyEvent", &(key, 0u32, state))
            .await
    };
    for (purpose, text) in [
        (6, "user1@example.com"),
        (5, "test1.example.com"),
        (3, "1.5"),
        (4, "+123"),
    ] {
        field(&rig.bus, &rig.ctx, purpose, 0).await?;
        for byte in text.bytes() {
            assert!(!process(&rig.bus, &rig.ctx, byte.into()).await?);
        }
    }
    field(&rig.bus, &rig.ctx, 0, 0).await?;
    assert!(!press(0xffe5u32, 0u32).await?);
    for byte in b"ABC DEF, " {
        assert!(!press(u32::from(*byte), 2u32).await?);
    }
    assert!(!press(0xffe5u32, 2u32).await?);
    let mut stream = zbus::MessageStream::from(&rig.bus);
    for &byte in b"nihao1" {
        assert!(process(&rig.bus, &rig.ctx, byte.into()).await?);
    }
    expect_commit(&rig.ctx, &mut stream, "你好").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn input_mode_indicator_follows_shift_and_menu_activation() -> Result<()> {
    let rig = launch(false).await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    // Receive the same property updates as the desktop panel.
    let (): () = ctx
        .call("SetCapabilities", &(1u32 | 2 | 4 | 8 | 16,))
        .await?;
    let mut updates = ctx.receive_signal("UpdateProperty").await?;
    for &c in b"nihao" {
        assert!(process(&rig.bus, &rig.ctx, c.into()).await?);
    }
    let mut stream = zbus::MessageStream::from(&rig.bus);
    for state in [0u32, (1 << 30) | 1] {
        let handled: bool = ctx
            .call("ProcessKeyEvent", &(0xffe1u32, 0u32, state))
            .await?;
        assert_eq!(handled, state != 0);
    }
    expect_commit(&rig.ctx, &mut stream, "nihao").await?;
    assert!(!process(&rig.bus, &rig.ctx, b'a'.into()).await?);
    expect_input_mode(&mut updates, "翎英", 0, 0).await?;
    for (key, state, symbol, chinese, traditional) in [
        ("InputMode", 1u32, "翎简", 1, 0),
        ("traditional", 1, "翎繁", 1, 1),
        ("InputMode", 0, "翎英", 0, 1),
        ("InputMode", 1, "翎繁", 1, 1),
        ("traditional", 0, "翎简", 1, 0),
    ] {
        let (): () = ctx.call("PropertyActivate", &(key, state)).await?;
        expect_input_mode(&mut updates, symbol, chinese, traditional).await?;
    }
    Ok(())
}

async fn expect_input_mode(
    updates: &mut zbus::proxy::SignalStream<'_>,
    symbol: &str,
    chinese: u32,
    traditional: u32,
) -> Result<()> {
    let mut seen_mode = false;
    loop {
        let update = timeout(Duration::from_secs(2), updates.next())
            .await?
            .context("missing input mode update")?;
        let body = update.body();
        let Variant::Structure(prop) = body.deserialize()? else {
            anyhow::bail!("expected an IBus property");
        };
        if prop.fields()[2] == Variant::from("traditional") {
            assert!(seen_mode);
            assert_eq!(prop.fields()[9], Variant::U32(traditional));
            return Ok(());
        }
        // App menu properties can follow a focus or settings update.
        if prop.fields()[2] != Variant::from("InputMode") {
            continue;
        }
        assert_eq!(prop.fields()[9], Variant::U32(chinese));
        let Variant::Variant(value) = &prop.fields()[11] else {
            anyhow::bail!("missing IBus symbol");
        };
        let Variant::Structure(text) = value.as_ref() else {
            anyhow::bail!("expected IBusText");
        };
        assert_eq!(text.fields()[2], Variant::from(symbol));
        seen_mode = true;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn input_mode_indicator_follows_deferred_settings_shortcuts_and_focus() -> Result<()> {
    let rig = launch(false).await?;
    let ctx = zbus::Proxy::new(&rig.bus, BUS.unwrap(), rig.ctx.as_str(), CTX.unwrap()).await?;
    let (): () = ctx
        .call("SetCapabilities", &(1u32 | 2 | 4 | 8 | 16,))
        .await?;
    let mut updates = ctx.receive_signal("UpdateProperty").await?;
    assert!(process(&rig.bus, &rig.ctx, b'n'.into()).await?);
    let dir = rig.tmp.path();
    let file = dir.join("script.toml");
    fs::write(
        &file,
        "learning = false\ntraditional = true\n[shortcuts]\ntraditional = 'Ctrl+t'\n",
    )?;
    assert!(
        isolated(BINARY, dir)
            .arg("config")
            .arg(file)
            .output()?
            .status
            .success()
    );
    // Keep the script of the active preedit until it is cancelled.
    expect_input_mode(&mut updates, "翎简", 1, 0).await?;
    assert!(process(&rig.bus, &rig.ctx, 0xff1b).await?);
    expect_input_mode(&mut updates, "翎繁", 1, 1).await?;
    let handled: bool = ctx
        .call("ProcessKeyEvent", &(u32::from(b't'), 0u32, 4u32))
        .await?;
    assert!(handled);
    expect_input_mode(&mut updates, "翎简", 1, 0).await?;
    let (): () = ctx.call("FocusOut", &()).await?;
    let (): () = ctx.call("FocusIn", &()).await?;
    expect_input_mode(&mut updates, "翎繁", 1, 1).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private IBus and D-Bus daemons"]
async fn display_language_updates_the_live_ibus_menu() -> Result<()> {
    let rig = launch(false).await?;
    let dir = rig.tmp.path();
    // Request property signals on the client instead of delegating to a panel.
    rig.bus
        .call_method(
            BUS,
            rig.ctx.as_str(),
            CTX,
            "SetCapabilities",
            &(1u32 | 2 | 4 | 8 | 16,),
        )
        .await?;
    let mut stream = zbus::MessageStream::from(&rig.bus);
    for (lang, label) in [("zh", "银翎设置"), ("en", "Quills Settings")] {
        let file = dir.join("language.toml");
        fs::write(&file, format!("language = '{lang}'\nlearning = false\n"))?;
        ensure!(
            isolated(BINARY, dir)
                .arg("config")
                .arg(file)
                .output()?
                .status
                .success()
        );
        timeout(Duration::from_secs(3), async {
            while let Some(message) = stream.next().await {
                let message = message?;
                let header = message.header();
                if header
                    .path()
                    .is_some_and(|p| p.as_str() == rig.ctx.as_str())
                    && header
                        .member()
                        .is_some_and(|m| m.as_str() == "RegisterProperties")
                    && message
                        .body()
                        .data()
                        .bytes()
                        .windows(label.len())
                        .any(|v| v == label.as_bytes())
                {
                    return Ok::<_, anyhow::Error>(());
                }
            }
            anyhow::bail!("IBus disconnected while waiting for {label}")
        })
        .await
        .context("the menu language did not update")??;
        for byte in b"nihao " {
            ensure!(process(&rig.bus, &rig.ctx, (*byte).into()).await?);
        }
        expect_commit(&rig.ctx, &mut stream, "你好").await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an isolated IBus daemon with surrounding text support"]
async fn surrounding_text_opt_in() -> Result<()> {
    async fn capabilities(rig: &Rig, surrounding: bool) -> Result<()> {
        let caps = 1u32 | 2 | 4 | 8 | if surrounding { 32 } else { 0 };
        rig.bus
            .call_method(BUS, rig.ctx.as_str(), CTX, "SetCapabilities", &(caps,))
            .await?;
        Ok(())
    }
    async fn requests(stream: &mut zbus::MessageStream, rig: &Rig) -> Result<usize> {
        let mut count = 0;
        while let Ok(Some(message)) = timeout(Duration::from_millis(250), stream.next()).await {
            let m = message?;
            let header = m.header();
            if header
                .path()
                .is_some_and(|p| p.as_str() == rig.ctx.as_str())
                && header
                    .member()
                    .is_some_and(|n| n.as_str() == "RequireSurroundingText")
            {
                count += 1;
            }
        }
        Ok(count)
    }
    let mut rig = launch(false).await?;
    let mut stream = zbus::MessageStream::from(&rig.bus);
    capabilities(&rig, true).await?;
    assert_eq!(requests(&mut stream, &rig).await?, 0);
    let root = rig.tmp.path();
    let config = root.join("opt-in.toml");
    let save = |settings: &str| -> Result<()> {
        fs::write(&config, settings)?;
        ensure!(
            isolated(BINARY, root)
                .arg("config")
                .arg(&config)
                .output()?
                .status
                .success()
        );
        Ok(())
    };
    save("learning = false\nsurrounding = true\n")?;
    assert_eq!(requests(&mut stream, &rig).await?, 1);
    for (purpose, hints) in [(8, 0), (9, 0), (6, 0), (5, 0), (0, 1 << 11)] {
        field(&rig.bus, &rig.ctx, purpose, hints).await?;
        capabilities(&rig, false).await?;
        capabilities(&rig, true).await?;
        assert_eq!(requests(&mut stream, &rig).await?, 0);
    }
    capabilities(&rig, false).await?;
    field(&rig.bus, &rig.ctx, 0, 0).await?;
    assert_eq!(requests(&mut stream, &rig).await?, 0);
    capabilities(&rig, true).await?;
    assert_eq!(requests(&mut stream, &rig).await?, 1);
    field(&rig.bus, &rig.ctx, 0, 0).await?;
    assert_eq!(requests(&mut stream, &rig).await?, 0);
    save("enabled = false\nsurrounding = true\n")?;
    capabilities(&rig, false).await?;
    capabilities(&rig, true).await?;
    assert_eq!(requests(&mut stream, &rig).await?, 0);
    terminate(&mut rig.service)
}

struct Rig {
    service: Process,
    bus: Connection,
    ctx: OwnedObjectPath,
    _ibus: Process,
    _dbus: Process,
    tmp: tempfile::TempDir,
    startup: Duration,
}

fn terminate(service: &mut Process) -> Result<()> {
    ensure!(
        Command::new("kill")
            .args(["-TERM", &service.0.id().to_string()])
            .status()?
            .success()
    );
    ensure!(service.0.wait()?.success());
    Ok(())
}

async fn session_bus(root: &Path) -> Result<Process> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    // A private, EXTERNAL-only, Unix-socket test bus with no activation dirs.
    fs::write(
        root.join("bus.conf"),
        format!(
            r#"<busconfig><type>session</type>
        <listen>unix:path={}/session</listen><auth>EXTERNAL</auth><apparmor mode="disabled"/>
        <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy></busconfig>"#,
            root.display()
        ),
    )?;
    let dbus = Process(
        isolated("dbus-daemon", root)
            .arg("--nofork")
            .arg(format!("--config-file={}/bus.conf", root.display()))
            .spawn()?,
    );
    wait_for(&root.join("session")).await?;
    Ok(dbus)
}

#[tokio::test]
#[ignore = "requires dbus-daemon, no desktop or IBus"]
async fn cold_management_without_ibus() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let session = session_bus(root).await?;
    let mut c = tokio::process::Command::from(isolated(BINARY, root));
    let first = timeout(
        Duration::from_secs(8),
        c.args(["dict", "add", "冷启动", "leng qi dong"])
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let result = isolated(BINARY, root).args(["dict", "search"]).output()?;
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8(result.stdout)?.matches("冷启动").count(),
        1
    );
    drop(session);
    // Shutdown after session loss must release the writer lock.
    let lock = fs::File::open(root.join("data/quills/writer.lock"))?;
    timeout(Duration::from_secs(3), async {
        while lock.try_lock().is_err() {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await?;
    Ok(())
}

fn prepare(learning: bool) -> Result<tempfile::TempDir> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    // A machine can already have an older version installed. The service
    // under test must see the data shipped with this source tree.
    fs::create_dir(root.join("share"))?;
    std::os::unix::fs::symlink(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
        root.join("share/quills"),
    )?;
    if !learning {
        fs::create_dir_all(root.join("cfg/quills"))?;
        fs::write(root.join("cfg/quills/config.toml"), "learning = false\n")?;
    }
    fs::create_dir(root.join("components"))?;
    // GTK's standalone panel expects the host XKB layout to exist even
    // though the isolated test client always requests Quills.
    let simple = Path::new("/usr/share/ibus/component/simple.xml");
    if simple.is_file() {
        fs::copy(simple, root.join("components/simple.xml"))?;
    }
    let xml = COMPONENT_XML.replace("/usr/bin/quills", BINARY);
    fs::write(root.join("components/quills.xml"), xml)?;
    Ok(tmp)
}

#[test]
#[ignore = "requires the IBus registry cache tools"]
fn registry_cache() -> Result<()> {
    let temp = prepare(false)?;
    let dir = temp.path();
    let file = format!("--file={}/registry.cache", dir.display());
    for task in ["write-cache", "read-cache"] {
        let output = isolated("ibus", dir).args([task, &file]).output()?;
        let errors = String::from_utf8_lossy(&output.stderr);
        ensure!(
            output.status.success() && !errors.contains("CRITICAL"),
            "{task} failed: {errors}"
        );
        if task == "read-cache" {
            let xml = String::from_utf8(output.stdout)?;
            assert!(xml.contains("<name>quills</name>"));
            assert!(xml.contains("<longname>Quills</longname>"));
            assert!(xml.contains("<symbol>翎</symbol>"));
            assert!(xml.contains(&format!("<exec>{BINARY} service</exec>")));
        }
    }
    Ok(())
}

async fn launch(learning: bool) -> Result<Rig> {
    let tmp = prepare(learning)?;
    let root = tmp.path();
    let _dbus = session_bus(root).await?;
    let (_ibus, bus) = start_ibus(root).await?;
    let start = Instant::now();
    let mut service = Process(
        isolated(BINARY, root)
            .arg("service")
            .stderr(Stdio::from(fs::File::create(root.join("service.stderr"))?))
            .spawn()?,
    );
    let ctx = activate(&bus, &mut service).await?;
    ensure!(
        process(&bus, &ctx, b'n' as u32).await?,
        "first key not handled"
    );
    let startup = start.elapsed();
    ensure!(
        process(&bus, &ctx, 0xff1b).await?,
        "cannot cancel startup preedit"
    );
    Ok(Rig {
        service,
        bus,
        ctx,
        _ibus,
        _dbus,
        tmp,
        startup,
    })
}

async fn start_ibus(root: &Path) -> Result<(Process, Connection)> {
    let _ibus = Process(
        isolated("ibus-daemon", root)
            .args([
                "--single",
                "--cache=none",
                "--emoji-extension=disable",
                "--timeout=3500",
            ])
            .arg(format!("--address=unix:path={}/ibus", root.display()))
            .stderr(Stdio::from(fs::File::create(root.join("ibus.log"))?))
            .spawn()?,
    );
    wait_for(&root.join("ibus")).await?;
    let bus = Builder::address(format!("unix:path={}/ibus", root.display()).as_str())
        .build()
        .await?;
    Ok((_ibus, bus))
}

async fn activate(bus: &Connection, quills: &mut Process) -> Result<OwnedObjectPath> {
    let start = Instant::now();
    loop {
        if bus
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetNameOwner",
                &("org.freedesktop.IBus.Quills",),
            )
            .await
            .is_ok()
        {
            break;
        }
        ensure!(quills.0.try_wait()?.is_none(), "service terminated");
        ensure!(
            start.elapsed() < Duration::from_secs(9),
            "engine registration timed out"
        );
        sleep(Duration::from_millis(4)).await;
    }
    activate_context(bus, "gtk4:quills-test").await
}

async fn activate_context(bus: &Connection, client: &str) -> Result<OwnedObjectPath> {
    let reply = bus
        .call_method(BUS, ROOT, BUS, "CreateInputContext", &(client,))
        .await?;
    let ctx: OwnedObjectPath = reply.body().deserialize()?;
    bus.call_method(
        BUS,
        ctx.as_str(),
        CTX,
        "SetCapabilities",
        &(1u32 | 2 | 4 | 8,),
    )
    .await?;
    bus.call_method(BUS, ctx.as_str(), CTX, "FocusIn", &())
        .await?;
    bus.call_method(BUS, ROOT, BUS, "SetGlobalEngine", &("quills",))
        .await
        .context("registered engine activation")?;
    Ok(ctx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the matching Quills DEB installed in the disposable test environment"]
async fn installed_component_first_input() -> Result<()> {
    timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let installed = fs::read("/usr/share/ibus/component/quills.xml")?;
        ensure!(
            installed == COMPONENT_XML.as_bytes(),
            "install the matching DEB"
        );
        fs::create_dir(dir.join("components"))?;
        // Use the installed registration unchanged. In particular, do not
        // rewrite the executable or pre-start the service as launch() does.
        fs::write(dir.join("components/quills.xml"), installed)?;
        let session = session_bus(dir).await?;
        let (ibus, bus) = start_ibus(dir).await?;
        let cli = |arg: &str| isolated("/usr/bin/quills", dir).arg(arg).output();
        let paths = cli("paths")?;
        ensure!(
            paths.status.success()
                && String::from_utf8(paths.stdout)?.contains("resource_dir = /usr/share/quills")
        );
        let check = cli("doctor")?;
        ensure!(
            check.status.success()
                && String::from_utf8(check.stdout)?.contains("Quills engine registered")
        );
        ensure!(!dir.join("data/quills").exists() && !dir.join("cfg/quills").exists());
        let ctx = activate_context(&bus, "gtk4:quills-test").await?;
        let mut stream = zbus::MessageStream::from(&bus);
        for byte in b"nihao " {
            ensure!(process(&bus, &ctx, (*byte).into()).await?);
        }
        expect_commit(&ctx, &mut stream, "你好").await?;
        let lock = fs::File::open(dir.join("data/quills/writer.lock"))?;
        ensure!(
            lock.try_lock().is_err(),
            "IBus did not launch the installed service"
        );
        drop(session);
        while lock.try_lock().is_err() {
            sleep(Duration::from_millis(40)).await;
        }
        drop(ibus);
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "restarts a private ibus-daemon while composing"]
async fn reconnect_drops_uncommitted_text() -> Result<()> {
    timeout(Duration::from_secs(22), async {
        let mut rig = launch(true).await?;
        for byte in b"xinjiapo" {
            ensure!(process(&rig.bus, &rig.ctx, (*byte).into()).await?);
        }
        rig._ibus.0.kill()?;
        rig._ibus.0.wait()?;
        let root = rig.tmp.path();
        if root.join("ibus").try_exists()? {
            fs::remove_file(root.join("ibus"))?;
        }
        let (_replacement, bus) = start_ibus(root).await?;
        let ctx = activate(&bus, &mut rig.service).await?;
        let mut stream = zbus::MessageStream::from(&bus);
        ensure!(
            !process(&bus, &ctx, 32).await?,
            "old composition survived disconnect"
        );
        for byte in b"nihao " {
            ensure!(process(&bus, &ctx, (*byte).into()).await?);
        }
        expect_commit(&ctx, &mut stream, "你好").await?;
        terminate(&mut rig.service)?;
        let db = rusqlite::Connection::open(root.join("data/quills/user.db"))?;
        let count: i64 = db.query_row("SELECT sum(count) FROM word_stats", [], |r| r.get(0))?;
        assert_eq!(count, 1);
        Ok(())
    })
    .await?
}

async fn exercise() -> Result<()> {
    let Rig {
        service: mut quills,
        bus,
        ctx,
        tmp,
        _ibus,
        _dbus,
        ..
    } = launch(true).await?;
    let root = tmp.path();
    let log = root.join("state/quills/logs/service.log");
    assert!(!log.exists());
    fs::write(root.join("logging.toml"), "diagnostic_log = true\n")?;
    ensure!(
        isolated(BINARY, root)
            .arg("config")
            .arg(root.join("logging.toml"))
            .output()?
            .status
            .success()
    );
    assert!(fs::read_to_string(&log)?.contains("logging-enabled"));
    let diagnostic = isolated(BINARY, root).arg("doctor").output()?;
    assert!(String::from_utf8(diagnostic.stdout)?.contains("Quills engine registered"));
    let mut stream = zbus::MessageStream::from(&bus);
    for byte in b"nihao " {
        ensure!(process(&bus, &ctx, *byte as u32).await?, "key not handled");
    }
    ensure!(!process(&bus, &ctx, 32).await?);
    expect_commit(&ctx, &mut stream, "你好").await?;
    drop(stream);
    for byte in b"ni" {
        assert!(process(&bus, &ctx, *byte as u32).await?);
    }
    // Check the panel's cursor against its page size, independent of word ranking.
    let input = zbus::Proxy::new(&bus, BUS.unwrap(), ctx.as_str(), CTX.unwrap()).await?;
    let mut updates = input.receive_signal("UpdateLookupTable").await?;
    for (key, page) in [(b'=', 1u32), (b'-', 0)] {
        assert!(process(&bus, &ctx, key.into()).await?);
        let update = timeout(Duration::from_secs(2), updates.next())
            .await?
            .context("missing candidate page update")?;
        let body = update.body();
        let (Variant::Structure(table), true) = body.deserialize::<(Variant<'_>, bool)>()? else {
            anyhow::bail!("expected a visible lookup table");
        };
        let Variant::U32(size) = table.fields()[2] else {
            anyhow::bail!("missing page size");
        };
        assert_eq!(table.fields()[3], Variant::U32(page * size));
    }
    drop(updates);
    for (purpose, marker) in [(8, "privatepassword "), (9, "154692730 ")] {
        field(&bus, &ctx, purpose, 0).await?;
        for byte in marker.bytes() {
            assert!(!process(&bus, &ctx, byte.into()).await?);
        }
    }
    field(&bus, &ctx, 0, 1 << 11).await?;
    for byte in b"xinjiapo " {
        assert!(process(&bus, &ctx, (*byte).into()).await?);
    }
    field(&bus, &ctx, 0, 0).await?;
    let backup = isolated(BINARY, root)
        .arg("backup")
        .arg(root.join("privacy.db"))
        .output()?;
    assert!(backup.status.success());
    for file in [
        "data/quills/user.db",
        "data/quills/user.db-wal",
        "state/quills/logs/service.log",
        "service.stderr",
        "ibus.log",
        "privacy.db",
    ] {
        let bytes = fs::read(root.join(file))?;
        for marker in ["privatepassword", "154692730", "xinjiapo", "新加坡"] {
            assert!(
                !bytes.windows(marker.len()).any(|s| s == marker.as_bytes()),
                "private marker persisted in {file}"
            );
        }
    }
    assert!(!fs::read_to_string(root.join("ibus.log"))?.contains("CRITICAL"));
    let second = isolated(BINARY, root).arg("service").status()?;
    assert!(second.success());
    let output = isolated(BINARY, root)
        .args(["dict", "add", "银羽", "yin yu"])
        .output()?;
    ensure!(output.status.success(), "management call failed");
    assert!(quills.0.try_wait()?.is_none());
    terminate(&mut quills)?;
    let db = rusqlite::Connection::open(root.join("data/quills/user.db"))?;
    let count: i64 = db.query_row("SELECT sum(count) FROM word_stats", [], |r| r.get(0))?;
    assert_eq!(count, 1);
    let synced: i64 = db.query_row("SELECT count(*) FROM sync_state", [], |r| r.get(0))?;
    assert_eq!(synced, 1); // Only the manual dict add, never learning.
    drop(db);
    let diagnostics = fs::read_to_string(log)?;
    assert!(diagnostics.contains("service-stopped"));
    assert!(!diagnostics.contains("你好") && !diagnostics.contains("银羽"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "restarts the service on a private IBus after clearing its cache"]
async fn restart_after_cache_removal() -> Result<()> {
    let mut rig = launch(true).await?;
    let root = rig.tmp.path();
    for args in [
        ["dict", "add", "银羽", "yin yu"].as_slice(),
        &["dict", "prefer", "ni", "泥", "ni", "pin"],
    ] {
        ensure!(isolated(BINARY, root).args(args).output()?.status.success());
    }
    let mut stream = zbus::MessageStream::from(&rig.bus);
    for byte in b"nihao " {
        ensure!(process(&rig.bus, &rig.ctx, (*byte).into()).await?);
    }
    expect_commit(&rig.ctx, &mut stream, "你好").await?;
    drop(stream);
    terminate(&mut rig.service)?;
    let cache = root.join("cache/quills");
    fs::create_dir_all(&cache)?;
    fs::write(cache.join("obsolete"), "discardable")?;
    fs::remove_dir_all(cache)?;
    rig.service = Process(isolated(BINARY, root).arg("service").spawn()?);
    let ctx = activate(&rig.bus, &mut rig.service).await?;
    let output = isolated(BINARY, root).args(["dict", "search"]).output()?;
    ensure!(output.status.success());
    let entries = String::from_utf8(output.stdout)?;
    assert!(entries.contains("银羽") && entries.contains("Pin(0)"));
    let mut stream = zbus::MessageStream::from(&rig.bus);
    for byte in b"ni " {
        ensure!(process(&rig.bus, &ctx, (*byte).into()).await?);
    }
    expect_commit(&ctx, &mut stream, "泥").await?;
    terminate(&mut rig.service)?;
    let db = rusqlite::Connection::open(root.join("data/quills/user.db"))?;
    let stats: (i64, i64) =
        db.query_row("SELECT count(*), sum(count) FROM word_stats", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    assert_eq!(stats, (2, 2));
    assert!(!root.join("state/quills/logs").exists());
    Ok(())
}

async fn expect_commit(
    ctx: &OwnedObjectPath,
    stream: &mut zbus::MessageStream,
    expected: &str,
) -> Result<()> {
    let mut commits = vec![];
    let mut preedit = false;
    let mut lookup = false;
    while let Ok(Some(message)) = timeout(Duration::from_millis(350), stream.next()).await {
        let m = message?;
        if m.header().path().is_none_or(|p| p.as_str() != ctx.as_str()) {
            continue;
        }
        let header = m.header();
        match header.member().map(|n| n.as_str()) {
            Some("CommitText") => {
                let body = m.body();
                let value: Variant<'_> = body.deserialize()?;
                if let Variant::Structure(text) = value
                    && let Some(Variant::Str(s)) = text.fields().get(2)
                {
                    commits.push(s.to_string());
                }
            }
            Some("UpdatePreeditText" | "UpdatePreeditTextWithMode") => preedit = true,
            Some("UpdateLookupTable") => lookup = true,
            _ => {}
        }
    }
    assert_eq!(commits, [expected]);
    assert!(preedit && lookup);
    Ok(())
}

fn timings(label: &str, times: &mut [Duration]) {
    times.sort_unstable();
    let pct = |p: usize| times[(times.len() * p).div_ceil(100) - 1].as_secs_f64() * 1e3;
    eprintln!(
        "{label} n={} P50={:.3}ms P95={:.3}ms P99={:.3}ms max={:.3}ms",
        times.len(),
        pct(50),
        pct(95),
        pct(99),
        pct(100)
    );
}
fn memory_kib(pid: u32) -> Result<usize> {
    let stat = fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))?;
    Ok(stat
        .lines()
        .find_map(|l| l.strip_prefix("Pss:"))
        .context("PSS missing")?
        .split_whitespace()
        .next()
        .context("PSS empty")?
        .parse()?)
}
fn ticks(pid: u32) -> Result<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .context("invalid process stats")?
        .1
        .split_whitespace()
        .collect();
    Ok(fields[11].parse::<u64>()? + fields[12].parse::<u64>()?)
}

async fn measure_signal(rig: &Rig, n: usize, label: &str) -> Result<()> {
    let mut stream = zbus::MessageStream::from(&rig.bus);
    let mut times = Vec::with_capacity(n);
    for _ in 0..n {
        let start = Instant::now();
        ensure!(process(&rig.bus, &rig.ctx, b'a' as u32).await?);
        loop {
            let m = timeout(Duration::from_secs(2), stream.next())
                .await?
                .context("IBus disconnected")??;
            let header = m.header();
            if header
                .path()
                .is_some_and(|p| p.as_str() == rig.ctx.as_str())
                && header
                    .member()
                    .is_some_and(|m| m.as_str() == "UpdateLookupTable")
                && m.body().deserialize::<(Variant<'_>, bool)>()?.1
            {
                times.push(start.elapsed());
                break;
            }
        }
        ensure!(process(&rig.bus, &rig.ctx, 0xff1b).await?);
    }
    timings(label, &mut times);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "release process benchmark using real daemons and /proc"]
async fn measure_service() -> Result<()> {
    let mut starts = Vec::new();
    for _ in 0..29 {
        let mut rig = timeout(Duration::from_secs(12), launch(false)).await??;
        starts.push(rig.startup);
        terminate(&mut rig.service)?;
    }
    let mut rig = launch(false).await?;
    starts.push(rig.startup);
    timings("process start to first IBus key reply", &mut starts);
    measure_signal(&rig, 500, "key to IBus lookup signal (no screen)").await?;
    let pid = rig.service.0.id();
    eprintln!("service PSS = {} KiB", memory_kib(pid)?);
    let root = rig.tmp.path();
    let file = root.join("import.tsv");
    let mut tsv = String::new();
    for i in 0..20_000 {
        tsv.push_str(&format!("测试词{i}\tce shi ci\t123\t\n"));
    }
    fs::write(&file, tsv)?;
    let mut importing = Process(
        isolated(BINARY, root)
            .args(["dict", "import"])
            .arg(file)
            .arg("--apply")
            .stdout(Stdio::null())
            .spawn()?,
    );
    measure_signal(&rig, 500, "IBus lookup during bulk import").await?;
    ensure!(importing.0.wait()?.success());
    eprintln!("service PSS after 20000 imports = {} KiB", memory_kib(pid)?);
    let db = rusqlite::Connection::open(root.join("data/quills/user.db"))?;
    db.execute_batch("BEGIN IMMEDIATE")?;
    let mut saving = Process(
        isolated(BINARY, root)
            .args(["dict", "add", "未提交词", "wei ti jiao ci"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    sleep(Duration::from_millis(100)).await;
    measure_signal(&rig, 500, "IBus lookup during SQLite write lock").await?;
    eprintln!("service PSS during write lock = {} KiB", memory_kib(pid)?);
    ensure!(!saving.0.wait()?.success());
    db.execute_batch("ROLLBACK")?;
    terminate(&mut rig.service)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "compare full IBus key replies with the optional model off and on"]
async fn measure_rerank() -> Result<()> {
    let mut rig = launch(false).await?;
    let root = rig.tmp.path();
    let file = root.join("test-settings.toml");
    let sentence = b"jintianxiawuwohepengyouqubinhaiwansanbuzaiqushushizhongxinchifan";
    assert_eq!(sentence.len(), 64);
    for rerank in [false, true] {
        fs::write(&file, format!("learning = false\nrerank = {rerank}\n"))?;
        let save = isolated(BINARY, root).arg("config").arg(&file).output()?;
        ensure!(save.status.success());
        let doctor = isolated(BINARY, root).arg("doctor").output()?;
        ensure!(
            doctor.status.success()
                && !String::from_utf8(doctor.stdout)?.contains("Reranker unavailable")
        );
        let mut elapsed = Vec::with_capacity(10_064);
        for _ in 0..10_000usize.div_ceil(sentence.len()) {
            for &key in sentence {
                let start = Instant::now();
                ensure!(process(&rig.bus, &rig.ctx, key.into()).await?);
                elapsed.push(start.elapsed());
            }
            ensure!(process(&rig.bus, &rig.ctx, 0xff1b).await?);
        }
        timings(
            &format!("IBus ProcessKeyEvent rerank={rerank}"),
            &mut elapsed,
        );
        eprintln!(
            "rerank={rerank} service PSS = {} KiB",
            memory_kib(rig.service.0.id())?
        );
    }
    terminate(&mut rig.service)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "five-minute idle CPU and PSS measurement"]
async fn measure_idle() -> Result<()> {
    let mut rig = launch(false).await?;
    let pid = rig.service.0.id();
    let out = Command::new("getconf").arg("CLK_TCK").output()?;
    let hz: f64 = std::str::from_utf8(&out.stdout)?.trim().parse()?;
    let before = ticks(pid)?;
    let start = Instant::now();
    eprintln!(
        "idle measurement started, initial PSS = {} KiB",
        memory_kib(pid)?
    );
    sleep(Duration::from_secs(300)).await;
    let delta = ticks(pid)? - before;
    let elapsed = start.elapsed().as_secs_f64();
    eprintln!(
        "idle delta {delta} ticks @ {hz} Hz over {elapsed:.2}s = {:.5}% of one CPU, PSS = {} KiB",
        delta as f64 / hz / elapsed * 100.,
        memory_kib(pid)?
    );
    ensure!(process(&rig.bus, &rig.ctx, b'n' as u32).await?);
    terminate(&mut rig.service)
}
