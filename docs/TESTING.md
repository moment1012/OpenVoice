# 构建和验收

OpenVoice 自有代码采用 Apache-2.0。服务端、语音客户端、媒体协议和测试工具位于同一 Cargo 工作区。没有导入旧私有仓库历史、管理账号、更新密钥、试听音频或服务器目录。

## 复现

使用 Rust stable、Cargo.lock 和 Linux x86-64。Windows 原生构建需 Windows SDK 的 rc.exe，Linux 交叉构建需安装 MinGW-w64、windres 和 Rust 的 x86_64-pc-windows-gnu 目标。首次构建会下载依赖，完整缓存后可使用 --offline。

```sh
cargo build --release --locked --bin voice-server --example verify --example load
cargo build --release --locked --target x86_64-pc-windows-gnu -p voice-client
OPEN_VOICE_TEST_EXE="$PWD/target/x86_64-pc-windows-gnu/release/voice-client.exe" cargo test --release --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --target x86_64-pc-windows-gnu -p voice-client --all-targets -- -D warnings
sh scripts/check.sh
CPUS=0,1 bash scripts/load.sh
```

两个脚本会初始化临时账号目录，使用本机 TCP 47443、UDP 47000 和 47004。请在端口空闲的测试机运行。压测依赖 util-linux，按本机可用逻辑核编号调整 CPUS。测试账号密码为固定样例，仅供回环测试。身份核验使用 rustls TLS 1.3 和 rustls-rustcrypto 预发布版。默认构建的有效依赖树不启用 ring、OpenSSL、AWS-LC 或 C 版 libopus。构建工具、系统 API 与 GPU 驱动不计入应用层 Rust 代码。

## 成员窗口与托盘回归

从 v0.4.13 起，常规测试会明确跳过需要可见桌面的成员窗口用例。在 Windows 桌面上从工作区根目录打开 PowerShell，保持测试窗口可见，执行以下命令。

```powershell
$env:VOICE_TEST_MEMBERS = "1"
cargo test --release --locked -p voice-client --bin voice-client -- --ignored --exact ui::member_volume_controls --nocapture
```

确认输出包含 `ui::member_volume_controls ... ok` 且通过 1 项。用例会检查成员名变化和 Alt 键重绘、音量与静音、列表滚动、延迟读数、音频页宽度、频道状态清理和托盘恢复。若改动了文字处理，还要在 Windows 讲述人下检查成员名称和延迟是否可读。

## 本机验收记录

- v0.4.8 沿用下方隔离 Wine 桌面测试配置。检查连续切换 Alt 键盘提示时标题及成员图标的两种重绘路径、组词窗显示标志、候选窗标志、两种底色上的透明绘字、输入框重新聚焦后主线程键盘布局、组词回车和收起聊天后进程退出。Windows 实机仍需从搜狗和微软拼音分别检查焦点切换、中英文模式、拼音及候选框、选词提交和内存释放。键盘布局相同不能单独证明输入法配置相同。

- v0.4.7 在隔离的 Wine 桌面沿用 v0.4.5 测试配置。检查输入窗口无跨进程父窗口或所有者、前台窗口与编辑焦点一致、键盘消息和 WM_IME_CHAR 可输入、Esc 隐藏、移动主窗口后重开位置与草稿、组词回车保护和输入进程释放。该环境没有微软拼音。Windows 真机需对比已在使用微软拼音、搜狗和英文键盘，实际输入拼音并点选候选词，连续发送、切至其他程序再返回、关闭及重开聊天。

- v0.4.6 沿用下方 Wine 测试配置。新增微软拼音配置标识匹配和组合输入回车保护测试。通过消息队列模拟开始组词、按回车、结束组词及输入汉字，检查首次回车不产生发送请求。Windows 实机仍需分别从英文键盘、搜狗和未启用微软拼音的环境进入聊天，确认候选词、手动切换、发送后焦点及收起后的内存。

- v0.4.5 在独立 Wine 桌面设置 `VOICE_TEST_MEMBERS=1` 和指向正式客户端的 `VOICE_TEST_EXE`，以单测试线程运行 `ui::member_volume_controls` 与 `ui::chat`。单独运行标为 ignored 的 `fast_slider_repaints_skipped_pixels`。已验证右键开合、单成员静音和恢复、翻页与离线清理、滑轨和边框像素、查看历史时无输入进程、中文文本传递、回车、收起后输入进程退出。真实 Windows 下搜狗选词和内存变化仍需实测。

- v0.4.4 用临时服务器验证正常和低带宽、旧版共享范围、跨频道直播切换与结束、未入频道拒绝、聊天推送和频道隔离。单元测试覆盖记录重启后分页、30 天边界和频道编号复用。
- Windows 目标在 Wine 下运行聊天面板、媒体进程、更新及自检测试。设置 `VOICE_TEST_EXE` 为 Windows 路径格式的发行版 EXE 后运行 `update::swap::tests::running_image`，测试只改名和替换临时副本。连续改名、中文空格、旧名占用、相同副本、专属导出均纳入回归。仍需在真实 Windows 上用输入法选词、点击链接、运行中改名后选择共享窗口并双机验证画面和声音。

- v0.4.3 增加原文件名更新、回滚、备份清理和环境自检测试。在 Wine 中用包含中文和重复下载后缀的运行中 EXE 副本测试替换，用禁用 mfplat 或 D3D11 的环境验证缺失组件提示或软件观看。未在真实 Windows 上修改服务或安装媒体功能包，通话更新重连仍需实机验收。

- v0.4.1 的 84 项自动化测试通过。覆盖账号生命周期、邀请轮换、Opus、丢包、B4 重置、回声处理、画面比例、时序、签名校验及其他回归。客户端和服务端通过 Clippy，Windows 端经过交叉编译和 Wine 模拟测试。
- 检查专属邀请名额、撤销、过期、重启持久化、登录独立性、普通账号越权拒绝、重复下载后缀及损坏文件名回退。用已构建的 Windows EXE 逐字节比较导出结果，在 Linux 临时目录验证同名替换与回滚。检查 VOICE- 编解码、服主码过期和重发、命令行恢复、重复注册拒绝、普通用户越权拒绝、服主转让和原权限失效、普通码轮换与撤销、动态频道增删、踢出与封禁。在 200 Mbps 和 4 Mbps 配置下分别启动临时实例，验证未进频道计入在线、第五人满员拒绝、注销释放、双路共享动态上限及低带宽降至 720p30。写入模拟已耗尽月流量后重启，核对登录可用、新语音被拒、离线账号不占名额。检查错误指纹拒绝、首次人工拒绝、注册、语音成员与音频隔离、频道满员、无效频道、超上限共享协商被拒、720p30 和 1080p60 同时发起共享、切换后旧票据停止接收、直播状态及 WSS 语音握手。
- 使用与 v0.4.0 Linux 发行包逐字节一致的服务端运行 `CPUS=0,1 bash scripts/load.sh`，从 `/proc/<pid>/status` 读取 VmHWM（峰值 RSS）。Linux 本机回环，服务端绑两个逻辑 CPU，进程虚拟地址空间限制为 2 GiB。两组各发送 10 秒。32 人全开麦收到 496000 / 496000 组双帧，服务端峰值 RSS 25208 KiB（24.6 MiB）。20 人全开麦加一人共享给其中十人观看，收到 190000 / 190000 组双帧及 36000 / 36000 个模拟视频包，峰值 RSS 27252 KiB。每秒 30 批，每批 12 个 1100 字节模拟媒体负载。未运行 GPU 编解码。计数为回环收发量，不反映公网播放效果或长期容量。
- 尚待验证 Linux systemd 新机安装、Windows 11 文件夹选择、聊天软件实际转发、剪贴板与原生向导实机交互、运行中更改分辨率时的硬件编解码器重建、仅画面模式、多种显卡和声卡、系统声音排除、跨公网长时间抖动、真实 2 核 2 GB 云机及签名更新安装。服务端未做独立安全审计。当前每个 WSS 和 SSE 连接占一个线程，最多约 192 个并发控制连接，账号容量不代表可同时在线的人数。不要将控制端口当成无限制公共服务。

## 可选签名更新

默认的 voice-client/src/release.pub 是 32 字节全零占位，客户端不会订阅。维护者自行离线生成专用 Ed25519 密钥，把原始 32 字节公钥替换到该文件后重新构建，私钥保留在项目外。使用 OPEN_VOICE_RELEASE_KEY 指向私钥，运行 bash scripts/sign.sh。脚本使用 OpenSSL 命令行签名，不是客户端运行依赖。先复制 dist/updates 中的版本文件，再原子替换服务端数据目录下 updates/latest.json。可用同样方式镜像保留签名的 GitHub Releases 文件。不要把账号密钥用于更新签名。

启用更新的构建还需要在客户端环境变量 OPEN_VOICE_UPDATES 中指定固定的 openvoice://服务器:端口#公钥指纹，不附邀请码。清除此变量即关闭更新。下载与通知复用固定指纹 TLS，不携带账号凭据。更新包还需通过独立发布密钥、版本、大小及 SHA-256 检查。客户端默认不连接 GitHub，不预置官方发布站。

## Windows 共享进程验收

以下项目需要真实 Windows 和显卡，回环测试只覆盖协议与进程间消息。

- 保持语音连接，记录主程序的 PID、私有工作集、提交量和句柄数。在选择器中取消，再取消共享设置，确认媒体进程退出，频道没有开播。
- 选 1080p60 并开启系统声音。确认后用另一台设备观看。播放游戏和频道语音，确认只收到游戏声音和正常的麦克风语音。切换画面时取消一次、确认一次，核对切换前后的画面。再选仅画面，核对没有系统声音。
- 分别检查观看音量、全屏、关闭观看、频道切换、语音重连和退出。关闭或异常终止主程序后，检查没有遗留媒体进程。单独终止媒体进程，检查通话继续且能再次共享。
- 在同一场景交替关闭和开启共享，重复三轮。停止后等待 30 秒并比较主程序资源，记录游戏帧时间、1% Low、客户端 3D 和编码引擎负载。记录实际输出帧率和观看人数，避免把无人观看时的空闲状态当作编码负载。
- 使用专属客户端和通用客户端各测一次。确认子进程沿用已验证的服务器地址与公钥指纹，命令行中没有登录令牌。更换服务器密钥后旧会话不能连接新实例。

## Windows 兼容性回归

在 Linux 构建 Windows 客户端后执行 `sh scripts/check-startup.sh`，检查媒体 DLL 及较新 DPI 函数是否被静态导入。Windows 端执行 `cargo test --release --locked -p voice-client --bin voice-client -- --ignored without_capture --test-threads=1`，验证软件显示和播放设备。另可将环境变量 `VOICE_TEST_FRAMES` 指向含 12 个 720p30 H.264 Annex B 访问单元的目录，文件名依次为 `frame00.h264` 至 `frame11.h264`，首帧含 SPS、PPS、IDR。执行 `cargo test --release --locked -p voice-client --bin voice-client -- --ignored compatible_video_and_audio --nocapture` 同时测试视频与合成音频。

Wine 虚拟桌面下禁用 D3D11，成员音量和设置滑轨的局部重绘测试通过，合成码流测试显示 12 帧，音频送入虚拟播放设备。缺少 D3D11 和 Media Foundation 时登录窗口仍可显示。此测试未覆盖真实驱动、声卡听感或跨机通话。
