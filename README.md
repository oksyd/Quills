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
3. Type `nihao` and press **Space** to enter 你好. Run `quills settings` to practise typing, change shortcuts or manage dictionaries.

## Typing

Tap **Shift** or use the top bar to switch between Chinese (**翎**) and English (**英**). Switching to English keeps your selected words and inserts the remaining letters exactly as typed.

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
| Shift+Esc | Undo the last ranking change before editing the spelling |
| Shift+Enter | Toggle plain text for the current input |
| Enter / Esc | Insert all original keystrokes and stay in Chinese mode, or cancel |

When editing a sentence, use **← / →** to move between words and **↑ / ↓** to preview alternatives. **Space** inserts the whole sentence. **Esc** returns to the original candidates.

The candidate menu lets you pin, demote, hide or forget a word, or insert its first or last character. You can undo ranking changes and restore forgotten compounds.

With learning on, Quills can learn a new word of two to four Chinese characters when you select its parts and confirm it twice in the same field. The word stays in local history. Contextual preferences expire when the field loses focus.

Digits in versions such as `Ubuntu26.04` stay in the text. To type `user1`, enter `user`, press **Shift+Enter**, then type `1`. **Enter** inserts the text and resumes Pinyin. **Space** also adds a trailing space.

With Chinese punctuation, `"` alternates between `“` and `”`, and `^` inserts `……`. Outside a composition, `'` alternates between `‘` and `’`, and `_` inserts `——`.

In **Input → Candidates**, choose `-` and `=`, `[` and `]`, or `,` and `.` as extra paging keys. **Off** keeps your primary shortcuts. Change those in **Input → Shortcuts**. On the first page, `-` still works in names like `git-branch`.

## GNOME Shell

In horizontal mode, long candidate lists switch to a vertical layout across all pages. An ellipsis in a long preview hides part of the text until you move the caret or insert the full text. The desktop controls popup placement.

On GNOME Shell 50, turn on **Input → Candidates → Quills candidate style** for a silver highlight and compact spacing. If GNOME hasn't detected the extension bundled with the DEB, sign out and back in. High contrast keeps the system style.

## Updates

Open **About → Check for updates** to check GitHub Releases. Automatic updates can download stable releases daily. Select **Install** and approve the system prompt if asked. Sign out and back in after installation.

In-app installation requires PackageKit. If it is unavailable, follow [Quick start](#quick-start) to upgrade manually. Preview builds can only check versions.

For updates through an HTTP proxy, enter `host:port` or `http://host:port` without credentials in **About → HTTP proxy**. Leave it blank to use the proxy environment variables.

## Troubleshooting

- **Quills is missing.** Sign out and back in, then search for it again under **Add Input Source**.
- **Only English appears.** Select Quills, switch to **翎** and check **General → Pinyin conversion**.
- **Still stuck?** Open **About → Diagnostics** or run `quills doctor`. Use `quills --help` for CLI commands.
