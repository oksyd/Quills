<p align="center">
  <img src="resources/icons/quills.svg" width="80" height="80" alt="">
</p>

<h1 align="center">Quills</h1>

<p align="center">Offline Chinese Pinyin input for Ubuntu and IBus.</p>

<p align="center">
  <img src="https://img.shields.io/badge/Ubuntu-26.04%20amd64-536278?style=flat-square" alt="Ubuntu 26.04 amd64">
  <img src="https://img.shields.io/badge/IBus-1.5.27%2B-536278?style=flat-square" alt="IBus 1.5.27+">
  <img src="https://img.shields.io/badge/Rust-1.101%2B-536278?style=flat-square" alt="Rust 1.101+">
  <a href="LICENSE"><img src="https://img.shields.io/badge/Code-Apache%202.0-536278?style=flat-square" alt="Code license: Apache 2.0"></a>
</p>

<p align="center">
  <a href="https://github.com/oksyd/Quills/releases/latest">Download</a> ·
  <a href="packaging/linux/manual.md">User guide</a> ·
  <a href="resources/NOTICE.md">Data and credits</a>
</p>

Choose full or double Pinyin. Mix initials and English terms in the same line. Quills learns your choices locally. Neural ranking, WebDAV sync and automatic updates are opt-in.

| Input | Keystrokes | Result |
| --- | --- | --- |
| Full Pinyin | `fadianyou` | 发电邮 |
| Pinyin and initials | `zhang'yijc` | 樟宜机场 |
| Chinese and English | `shengjiDockerbanben` | 升级Docker版本 |

## Quick start

1. Download the amd64 DEB and `SHA256SUMS` from the [same release](https://github.com/oksyd/Quills/releases/latest). In the download directory, replace the example version with yours.

   ```bash
   sha256sum --check SHA256SUMS && sudo apt install ./quills_0.1.9_amd64.deb
   ```

2. In **Settings → Keyboard → Input Sources**, add **Quills** under Chinese and select it from the desktop input menu.
3. Type `nihao` and press **Space** to enter 你好. Run `quills settings` to customise input or change the display language.
