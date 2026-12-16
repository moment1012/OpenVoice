# OpenVoice

**为开黑小队打造的超轻量语音软件。自己搭服，边聊边看队友打游戏。**

Windows 客户端只有一个 **12.7 MiB** 的 EXE，解压即用。屏幕共享最高 **1080p 60 FPS**，支持游戏原声。在使用 systemd 的 Linux 主机上，解压后**一条命令就能搭服**，无需域名，局域网也能用。

[下载 Windows 客户端](https://github.com/moment1012/OpenVoice/releases/download/v0.4.1/open-voice-0.4.1-windows-x64.zip) · [下载 Linux 服务端](https://github.com/moment1012/OpenVoice/releases/download/v0.4.1/open-voice-0.4.1-linux-x64.tar.gz) · [部署与管理指南](docs/GUIDE.md) · [全部版本](https://github.com/moment1012/OpenVoice/releases)

已有邀请码？解压 Windows 客户端，运行 `voice-client.exe`，点「粘贴邀请码」注册，再点「进入频道」。

## 轻到什么程度？

- **屏幕共享按需启动。** 客户端使用 Rust 和 Windows 原生控件。只聊语音时，主程序就够了。选画面或开始观看时才启动独立进程，结束后自动退出，语音继续。
- **五个人看，你也只上传一路画面。** 显卡负责 H.264 硬件编码，服务器把同一路视频转发给每位观众，无需转码。
- **32 人同时开麦，服务端峰值内存约 24.6 MiB。** 另一组测试中，20 人开麦、其中 10 人观看一路模拟共享，峰值约 26.6 MiB。

内存数据来自 v0.4.0 的 Linux 本机回环测试，每组 10 秒，服务端限用两个逻辑 CPU。测量的是服务端峰值常驻内存（RSS），不代表客户端占用或公网长期容量。[查看测试方法与结果](docs/TESTING.md#本机验收记录)

## 共享游戏画面，也能分享游戏声音

在支持采集的系统上，进入频道后点「共享屏幕」，选好画质和声音，再选择游戏窗口或整个显示器。朋友点「观看」即可加入，能全屏看，也能单独调整共享音量。

- **画面**　每个频道可有一人开播。默认 720p 30 FPS，最高 1080p 60 FPS。带宽紧张时自动降低画质，优先保障语音。不同频道可以同时开播。
- **声音**　可选「仅共享画面」或「共享系统声音（排除通话）」。后者会排除 OpenVoice 的语音，朋友不会从直播里再听一遍自己的声音。开启系统声音后，即使只分享一个窗口，其他应用的声音也会传出去。
- **通话**　支持 B4 Focused 降噪、可选回声消除和独立成员音量。队友声音太小，单独调高他的音量就行。

## 三步搭好自己的语音房

### 1. 安装 Linux 服务端

下载并解压 Linux x64 发行包，进入解压目录。在全新的 systemd 主机上运行一条命令，脚本会创建服务账号、生成密钥和证书、启动服务并输出一次性服主邀请码。

```sh
sudo sh deploy/install.sh
```

云服务器或多网卡主机请在**首次安装时**指定朋友能访问的地址，例如 `sudo sh deploy/install.sh 192.168.1.20`。示例为局域网地址，公网部署请换成实际公网 IPv4 或域名。按需在防火墙和云安全组放行 **TCP 47443**（登录与控制）、**UDP 47000**（语音）和 **UDP 47004**（屏幕与系统声音）。

### 2. 在客户端认领服务器

在 Windows 客户端点「粘贴邀请码」，用服主码注册，填好服务器名称、出口带宽、月流量和最大在线人数。之后可点盾牌管理频道、成员和邀请。

**服主码仅限自己使用，30 分钟内有效，只能使用一次。**

### 3. 邀请朋友

点盾牌 →「生成并复制邀请码」，把普通邀请码发给朋友。也可以[生成专属客户端](docs/GUIDE.md#专属客户端与普通邀请码)，朋友保留原文件名，打开就能注册，无需填写 IP 或粘贴邀请码。

## 下载与使用说明

- 当前版本为 [v0.4.1](https://github.com/moment1012/OpenVoice/releases/tag/v0.4.1)。Windows x64 客户端和 Linux x64 服务端解压后的可执行文件分别约 12.7 MiB 和 3.5 MiB。发起带系统声音的共享建议使用 Windows 11 和支持 H.264 硬件编码的显卡。旧版 Windows 可尝试兼容解码观看。[查看兼容性说明](docs/GUIDE.md#windows-x64-兼容性)
- Windows 程序尚未签名，系统可能提示未知发布者。下载后可用 PowerShell 的 `Get-FileHash 文件名` 或 Linux 的 `sha256sum 文件名` 核对 [SHA256SUMS](https://github.com/moment1012/OpenVoice/releases/download/v0.4.1/SHA256SUMS)。本版默认关闭自动更新。
- 账号由各自的服务器管理。语音和画面经服务器转发，服务器可读取媒体内容。请只加入可信服务器。

[部署与备份](docs/GUIDE.md) · [构建与测试](docs/TESTING.md) · [源码包](https://github.com/moment1012/OpenVoice/releases/download/v0.4.1/open-voice-0.4.1-source.tar.gz) · [Apache-2.0](LICENSE) · [模型与第三方许可](NOTICE.md)
