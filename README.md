<p align="center">
  <img src="resources/icons/quills.svg" width="80" height="80" alt="">
</p>

<h1 align="center">Quills</h1>

<p align="center">Offline Chinese Pinyin input for Ubuntu and IBus.</p>

<p align="center">
  <img src="https://img.shields.io/badge/Ubuntu-26.04%20amd64-536278?style=flat-square" alt="Ubuntu 26.04 amd64">
  <img src="https://img.shields.io/badge/IBus-1.5.27%2B-536278?style=flat-square" alt="IBus 1.5.27+">
  <img src="https://img.shields.io/badge/Rust-1.101.0-536278?style=flat-square" alt="Rust 1.101.0">
  <a href="LICENSE"><img src="https://img.shields.io/badge/Code-Apache%202.0-536278?style=flat-square" alt="Code license: Apache 2.0"></a>
</p>

<p align="center">
  <a href="https://github.com/oksyd/Quills/releases/latest">Download</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="resources/NOTICE.md">Data and credits</a>
</p>

Choose full or double Pinyin. Mix initials and English terms in the same line. Quills learns your choices locally. Neural ranking, WebDAV sync and automatic updates are opt-in.

| Input | Keystrokes | Result |
| --- | --- | --- |
| Full Pinyin | `fadianyou` | 发电邮 |
| Pinyin and initials | `zhang'yijc` | 樟宜机场 |
| Chinese and English | `shengjiDockerbanben` | 升级Docker版本 |

## Quick start

1. Download the amd64 DEB and `SHA256SUMS` from the [same release](https://github.com/oksyd/Quills/releases/latest) into an empty directory. Run this command there.

   ```bash
   sha256sum --check SHA256SUMS && sudo apt install ./quills_*_amd64.deb
   ```

2. In **Settings → Keyboard → Add Input Source**, search for `Quills`. Open the matching group, add **Chinese (Quills)** and select it from the top bar.
3. Type `nihao` and press **Space** to enter 你好. Open `quills settings` and press **Ctrl+F** to find a setting in English or Chinese. Practice uses your dictionaries without learning.

## Typing

Tap **Shift** or use the top bar to switch between Chinese and English. The top bar shows **翎简** for Simplified Chinese, **翎繁** for Traditional Chinese and **翎英** for English. Switching to English keeps your selected words and inserts the remaining letters exactly as typed.

**Caps Lock** temporarily passes keys through to the application. Quills also passes keys through in fields marked for email addresses, URLs, numbers, phone numbers, dates or times.

In full Pinyin, use `v` for ü and an apostrophe to separate syllables. Spaces between recognized syllables are visual guides only.

| Key | Action |
| --- | --- |
| Space or a displayed number | Select the highlighted or numbered candidate |
| ↑ / ↓ | Move the highlight |
| Shift+↑ / Shift+↓ | Move to the previous or next syllable boundary |
| Shift+Backspace / Shift+Delete | Delete back or forward to a syllable boundary |
| Shift+← / Shift+→ | Edit a word in the highlighted sentence |
| Page Up or `-` | Previous candidate page |
| Page Down or `=` | Next candidate page |
| Shift+F10 or Menu | Open actions for the highlighted candidate |
| Shift+Esc | Undo a pending ranking change, otherwise undo the last partial selection |
| Shift+Enter | Toggle plain text for the current input |
| Enter / Esc | Insert all original keystrokes and stay in Chinese mode, or cancel |

**Edit a sentence.** Use **← / →** to move between words and **↑ / ↓** to preview alternatives. Press **Shift+←** again to edit one character, or **Shift+Backspace** to retype a word. After retyping, **Shift+← / →** keeps the replacement and moves to another word. **Space** inserts the sentence. **Esc** backs out.

**Choose candidates.** Under **Input → Candidates**, choose an extra paging pair `- =`, `[ ]` or `, .`. In **Input → Shortcuts**, change the primary keys or turn on **Quick selection**. Use `;` for the second candidate and two apostrophes for the third. One apostrophe separates syllables. Microsoft and custom double Pinyin keep `;` for typing.

**Mix code and Chinese.** Versions, paths and addresses stay editable. For ambiguous input like `abc123` or `a=2`, press **Shift+Enter** before the first digit or equals sign. **Enter** inserts the original text. **Space** also adds a trailing space in plain text mode.

## Personal dictionaries

- To save a word, select its first part, highlight the last part and choose **Add** from **Shift+F10**. Quills supplies the reading. The same menu offers ranking, preview and character actions. Restore hidden candidates in **Dictionaries → My words → Hidden only**.
- With learning on, confirming the same combination of two to four characters twice in one field adds it to local history. When IBus identifies the app, its menu lets you pause learning for that app until Quills restarts. The settings picker keeps up to four recent app IDs in memory.
- In **Dictionaries → Phrases**, use the arrows to reorder phrases with the same trigger. **Import & export** accepts Quills TSV, phrase JSON Lines and Rime dictionaries, exports, user snapshots and phrase tables. Preview before applying. **Undo import** reverts the last batch in this session and keeps later edits.

## GNOME Shell

Long candidate lists switch to a vertical layout across all pages. For a long or multiline candidate, open **Shift+F10 → Preview full text** and browse with **← / →**. The desktop controls popup placement.

On GNOME Shell 50, turn on **Input → Candidates → Quills candidate style** to replace **翎** with a monochrome quill. The extension also adds silver highlights, compact spacing, page numbers and brief mode hints. If GNOME hasn't detected the extension bundled with the DEB, sign out and back in. High contrast keeps the system style.

## Updates

Open **About → Check for updates** to check GitHub Releases. Automatic updates can download stable releases daily. Select **Install** and approve the system prompt if asked. Sign out and back in after installation.

In-app installation requires PackageKit. If it is unavailable, follow [Quick start](#quick-start) to upgrade manually. Preview builds can only check versions.

For updates through an HTTP proxy, enter `host:port` or `http://host:port` without credentials in **About → HTTP proxy**. Leave it blank to use the proxy environment variables.

## Troubleshooting

- **Quills is missing.** Sign out and back in, then search for it again under **Add Input Source**.
- **Only English appears.** Select Quills, switch to **简** or **繁** and check **General → Pinyin conversion**.
- **Still stuck?** Open **About → Diagnostics** or run `quills doctor`. Use `quills --help` for CLI commands.
