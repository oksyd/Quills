# Quills user guide

Quills is an offline Chinese Pinyin input method for **Ubuntu 26.04 on amd64 with IBus**. You can mix Pinyin, initials and English terms without switching input modes. For example, `shengjiDockerbanben` gives 升级Docker版本.

One Rust executable provides the IBus engine, the settings window and a command-line interface. The bundled dictionaries and character language model work without a network connection. Local learning is on by default. Neural ranking, WebDAV sync and automatic updates are opt-in.

## Install and start typing

Download the amd64 DEB and `SHA256SUMS` from the same [Quills release on GitHub](https://github.com/oksyd/Quills/releases/latest), or use the files you built in `packaging/dist/`. In the directory containing both files, replace `0.1.9` with the package version. Install only if the checksum passes.

```bash
sha256sum --check SHA256SUMS && sudo apt install ./quills_0.1.9_amd64.deb
```

1. Open **System Settings → Keyboard → Input Sources**. Add **Quills** under Chinese, then select it from the desktop input menu. If it is missing, sign out and back in.
2. Open a text editor, type `nihao` and press **Space** to insert 你好.
3. Open **Quills Settings** from the application launcher or run `quills settings`. On first use, Quills displays the interface and command-line messages in Simplified Chinese on Chinese-language systems and in English elsewhere. Choose **General → Display language** to override the system language.

You can also try Quills in **General → Practice**. Switch the desktop input source to an English keyboard so that the box receives the letters directly. Practice uses the current settings and never contributes to learning.

### Typing controls

| Default key | Action |
| --- | --- |
| Tap Shift with no pending input | Switch between Chinese and English input |
| Space | Confirm the highlighted candidate |
| Number shown beside a candidate | Select that candidate on the current page |
| Up / Down | Move the highlight |
| Page Up / Page Down | Change candidate pages |
| Left / Right, Home / End | Move within the Pinyin being edited |
| Enter | Insert the original keystrokes |
| Esc | Cancel the current composition |

With full Pinyin, use `v` for ü and an apostrophe to mark a syllable boundary. Compare `tian` (天) with `ti'an` (提案). Try these examples in the practice box. Candidate order can change as Quills learns your selections.

| Type | Expected text |
| --- | --- |
| `fadianyou` | 发电邮 |
| `womendaditie` | 我们搭地铁 |
| `woxiangqubsz` | 我想去巴士站 |
| `zhang'yijc` | 樟宜机场 |
| `woxiangchichaoguotiao` | 我想吃炒粿条 |
| `womenmingtainjian` | 我们明天见 |

### Customize Quills

- **General** controls conversion, initial input mode, Simplified or Traditional output, display language and appearance. The interface language is independent of the input mode.
- **Input** offers full Pinyin, Xiaohe, Ziranma, Microsoft and custom double Pinyin. You can edit shortcuts, configure fuzzy sounds and choose punctuation and character width.
- **Candidates** controls page size, layout, annotations and completions. The desktop panel may override layout. **Advanced → Smart ranking** enables an experimental local neural model. Quills uses standard ranking if the model is unavailable or takes too long.
- **Dictionaries** manages personal words, phrase shortcuts, candidate preferences and additional `.qd` dictionaries. The developer dictionary recognizes names such as GitHub and Docker.
- **General → App preferences** lets you set the initial mode or disable learning for a particular application. A rule applies when the application ID reported by the host matches.

Switches save automatically. To edit settings as TOML, run `quills config > settings.toml`, edit that copy, then run `quills config settings.toml`. This replaces the configuration and resets omitted options to their defaults. Set `language = "en"` at the top level for English or `language = "zh"` for Simplified Chinese.

## Personal data

The default configuration is `~/.config/quills/config.toml`. The personal database is `~/.local/share/quills/user.db`. Run `quills paths` for the actual locations on your system.

### Dictionary and backups

Use **Dictionaries → Import & export** for personal words in UTF-8 TSV format. Each row needs four columns in order, even when the note is empty. Use the word, its Pinyin reading, an integer weight and a note. You can also manage entries in a terminal.

```bash
quills dict add 小贩中心 "xiao fan zhong xin"
quills dict search 小贩中心
quills dict phrase fg "放工后在小贩中心见。"
quills dict export my-words.tsv
```

Use **General → Privacy & sync → Local data** for backups and restores. The following commands create a consistent database backup, save settings separately and preview a restore. Choose new filenames and keep the files private. Backups are unencrypted and exclude keyring credentials.

```bash
quills backup quills.db
quills backup quills.toml --scope config
quills restore quills.db
```

After reviewing the preview, `quills restore quills.db --apply` replaces the data in the saved scope. Use the TOML backup as the argument to restore settings. Avoid copying a running database directly.

### Privacy and optional sync

**General → Privacy & sync → Private mode** pauses personal and extension dictionaries, learning and use of preceding text. Quills passes keystrokes through in password fields identified by the host. Some applications leave sensitive fields unmarked.

To sync words and phrases, open **Sync across devices** on the same page. Enter an HTTPS WebDAV file URL, your WebDAV credentials and a separate encryption passphrase of at least 12 characters. Use the same passphrase on each device. Save the credentials to the system keyring, enable sync and select **Sync now**. This requires a session bus and an unlocked keyring.

The service syncs every 15 minutes while running. You can include candidate preferences. Learning history and app rules stay local. Use **Check conflicts** to review competing versions.

## Diagnostics, updates and removal

- Run `quills doctor` to check IBus registration, dictionaries, models and data paths. It also appears under **General → About & updates → Diagnostics**. Run `quills status` to check the service.
- If typing produces only Latin letters, check the selected desktop input source, **Pinyin conversion**, input mode and app rules. Opening Settings alone does not register an IBus component.
- Open **General → About & updates** and choose **Check for updates**. Quills checks the latest public stable release of `oksyd/Quills` on GitHub. Opening this page only reads local information. The preview and development builds have updates disabled.
- **Automatic updates** is off by default. Turning it on checks immediately and downloads any newer amd64 DEB. While the Quills service runs, a separate process checks daily and sends a desktop notification when a new download is ready. The preference is local to your account. Checks send no input, dictionary or sync data.
- Choose **Install** to recheck the release, download or reuse the verified package and open the system installer. Confirm the upgrade there, then sign out and back in. If your desktop lacks a DEB installer, repeat the manual installation steps above. Upgrading from 0.1.8 or earlier retires the old system timer. Enable automatic updates in Settings if you want them.
- To uninstall, switch to another input source, remove Quills from the desktop input list and run `sudo apt remove quills`. Your personal files remain in your home directory.

For feedback or bug reports, visit [Quills on GitHub](https://github.com/oksyd/Quills).

## Credits and licenses

Quills' original code, interface and icons are licensed under the Apache License, Version 2.0. See `LICENSE` in the source tree or `/usr/share/doc/quills/copyright` after installation.

The dictionaries, models and third-party materials retain their respective licenses. See `resources/NOTICE.md` for data sources and terms. The DEB includes `dependencies.txt.gz`, `tatoeba-authors.txt` and `wikimedia.tsv.gz` in `/usr/share/doc/quills/`.
