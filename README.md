<div align="center">

<img src="assets/timegem-logo.png" width="112" height="112" alt="时间宝石" />

# 时间宝石 · TimeGem

**点一下宝石，回到刚才。**

Windows 桌面回录工具，最长可回看最近 10 分钟的画面和声音，按需保存为 MP4。

[![最新版本](https://img.shields.io/github/v/release/Renly1994/TimeGem?label=最新版本&color=1F955C)](https://github.com/Renly1994/TimeGem/releases/latest) [![Windows 10 / 11 x64](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-0875C1)](#下载安装) [![Apache 2.0 许可](https://img.shields.io/badge/License-Apache%202.0-257A62)](LICENSE) [![Rust 与 Direct3D 11](https://img.shields.io/badge/Rust-Direct3D%2011-B66C30)](#从源码构建)

**[立即下载](https://github.com/Renly1994/TimeGem/releases/latest/download/TimeGem.exe)** · [使用指南](docs/USAGE.md) · [更新记录](https://github.com/Renly1994/TimeGem/releases) · [反馈](https://github.com/Renly1994/TimeGem/issues)

</div>

报错弹窗一闪而过，没看清写了什么？只要时间宝石正在后台录制，按 **Ctrl + Alt + F8** 就能回看刚才的 10 秒。

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/images/readme/replay-still.webp" />
  <img src="docs/images/readme/replay.webp" width="100%" alt="按 Ctrl + Alt + F8 回看最近 10 秒。悬浮宝石可以贴边隐藏，鼠标靠近时重新出现。" />
</picture>

## 点开时间盘，选多久以前

录制时，单击宝石或按 **Ctrl + Alt + F9** 展开时间盘。选 **10 秒、30 秒、1 分钟、5 分钟或 10 分钟**，画面和声音会一起倒放到片段开头，再正常播放。

片段的终点定在你打开时间盘的那一刻。比如，报错刚消失就点开宝石，哪怕花几秒钟才选好时长，那几秒也不会挤掉你想看的画面。

## 滚一下鼠标，找到那一秒

![回看控制条和保存提示。空格暂停，滚轮每格调整一秒，Ctrl + S 保存。](docs/images/readme/playback.webp)

单击画面跳过倒放，按空格暂停。滚轮向上退一秒，向下进一秒，也可以直接拖动进度条。按 **Ctrl + S** 就能把回看保存为 MP4。保存的视频按正常顺序播放，保留录下的电脑声音。

进度条上还能做这些事：

- 鼠标停在进度条上，先看那一刻的缩略图。橙色短线标出画面突然变化的位置，点一下就到。
- 按 `,` 和 `.` 逐帧查看，速度可调到 0.25 至 2 倍。
- 拖动进度条下方的两枚三角，只保存中间那一段。
- 按 `Ctrl + C` 复制当前画面，直接粘贴到聊天或文档里。

## 让宝石藏在屏幕边上

把宝石拖到屏幕边缘，鼠标移开后只留下一点橙色余光。想让桌面完全空出来，就在「悬浮宝石」里选「不显示」，用快捷键或托盘图标唤出它。

![右键宝石或托盘图标进入设置，可调整保留时长、画质、声音、快捷键和悬浮方式。](docs/images/readme/settings.webp)

- **保留时长**默认 1 分钟，可改为 5 或 10 分钟。录制时间不足时，较长的选项会显示为灰色。
- **快捷键直存**默认关闭。开启后，按 **Ctrl + Alt + F8** 直接保存最近一段录像，时长按「保留时长」设置。屏幕右上角会短暂提示结果，游戏窗口保持焦点。
- **画质**有四档：省电 720p（20 帧/秒）、1080p（30 帧/秒）、1080p60 和 1440p60。电脑跟不上时会自动降低帧率，空闲后再恢复。
- **倒流动画**可选完整、快速或直接播放。
- **录制电脑声音**默认开启。只想留画面，随时可以关闭。程序不直接采集麦克风。

## 下载安装

1. 下载 **[TimeGem.exe](https://github.com/Renly1994/TimeGem/releases/latest/download/TimeGem.exe)**，放到有写入权限的文件夹，双击运行即可。单文件免安装。
2. 第一次打开时选好录像保存位置，点击「开始录制」。**只能回看开始录制之后的内容。**
3. 等几秒钟，按 **Ctrl + Alt + F8** 试一次。右键宝石或托盘图标，可以停止录制或退出程序。

适用于 Windows 10 / 11 x64，需要系统支持屏幕捕获、Direct3D 11 和 H.264 硬件编码。程序尚未做代码签名，可在[发布页](https://github.com/Renly1994/TimeGem/releases/latest)核对 SHA-256。

[第一次使用](docs/USAGE.md#第一次录制) · [全部快捷键](docs/USAGE.md#快捷键) · [多屏与常见问题](docs/USAGE.md#常见问题)

## 录像保存在哪里

回录内容在本机内存中循环保留，只有点「保存」或按保存快捷键时才写入所选文件夹。时间宝石不会上传录像。锁屏、休眠、停止录制或退出时会清空缓存。

保存时会重做片段开头，文件里不再带有起点之前的画面。片段里本来就录到的密码或聊天记录不会被遮住，分享前请先检查。[了解缓存、隐私和更新](docs/USAGE.md#缓存与隐私)

## 从源码构建

安装 Visual Studio C++ 构建工具、Windows SDK 和 Rust。确认 SDK 包含 `rc.exe` 和 `fxc.exe`，然后在项目根目录运行以下命令。

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc
cargo +stable-x86_64-pc-windows-msvc test --locked
.\build.cmd
```

生成的程序位于 `target\release\timegem.exe`。运行时无需安装 Rust 或 FFmpeg。

## 开源与署名

时间宝石由 **[小唐的Token（Renly1994）](https://github.com/Renly1994)** 制作，原创代码采用 [Apache License 2.0](LICENSE)。允许商用和修改。再分发时须附上许可证，保留适用的版权及[署名声明](NOTICE)，并在改动过的文件中醒目标明修改。[第三方依赖许可](THIRD_PARTY_NOTICES.txt)

如果它帮你找回了想留住的瞬间，欢迎点个 **Star**，或者在「设置 → 关于」请作者喝杯咖啡。点击「查看感谢墙」就能在软件里浏览完整名单。

<details>
<summary>查看小唐的共用感谢墙</summary>

![感谢支持小唐的朋友们](https://renly1994.github.io/xiaotang-daozai/supporters/v1/wall.webp)

</details>

[查看星标趋势](https://www.star-history.com/?repos=Renly1994%2FTimeGem&type=date) · [提交反馈](https://github.com/Renly1994/TimeGem/issues) · [看看小唐的另一款桌面工具「岛仔」](https://github.com/Renly1994/xiaotang-daozai)
