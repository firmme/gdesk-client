# GDesk Client

GDesk 是一款跨设备远程桌面客户端，支持远程操作、文件传输和设备授权。

本仓库公开 Windows、macOS、Android 客户端和共享协议，采用 Apache-2.0。官方协调、中继和管理服务不在本仓库内，客户端发行配置仍使用 GDesk 官方服务。这个仓库不提供服务端自建。

## 从源码构建

先安装支持 Rust 2024 edition 的 Rust 工具链。在仓库根目录执行：

- Windows：安装 Visual Studio C++ Build Tools、Windows SDK、CMake 和 Ninja，然后运行 powershell -File deploy/windows/build.ps1。
- macOS：安装 Xcode Command Line Tools 和 CMake，然后运行 bash deploy/macos/build.sh。当前脚本目标为 macOS 14 及更新版本。
- Android：参见 [Android 构建文档](apps/android/README.md)。

不需要 OAuth App Secret 即可构建客户端。不要把个人配置、签名密钥和账号凭证提交到仓库。

官网：https://gdesk.gblg.fun/

默认协调和中继服务使用 `gdeskapi.gblg.fun`。内置旧地址的设备密钥、配对身份和本地连接设置保留不变；更新不会重注册设备，也不会重写原有身份文件。
## 登录与设备

在系统浏览器使用 GitHub 或个人 Microsoft 账号授权，返回 GDesk 输入一次性确认码。首次登录创建账号。请先在已登录的设备上关联另一个提供商，然后再用它登录其他设备。已分别创建的账号不会自动合并。桌面端在「设置」、Android 在「我的」管理登录方式、移除设备、退出本机或注销账号。Windows 服务是独立身份，需在登录后通过客户端安装或更新，退出前台不会移除服务。

## 连接线路和目标分辨率

桌面端可在设备详情中选「自动选择」「仅直连」「仅中继」，下次连接生效。仅直连和仅中继不会回退到其他线路；已连接的同类会话会聚焦原窗口。连接记录和视频统计显示实际使用的线路。

桌面和 Android 的 768p、1080p、2K（1440p）、4K（2160p）按短边选择传输档位。新版被控端按原比例缩小，受编码器像素和对齐限制，不放大小画面。桌面窗口收到首帧或传输尺寸变化时自动适配，最大化和全屏除外。

「适应本机分辨率」使用控制端显示器的物理尺寸和系统缩放。被控端临时尝试切换所选屏幕，换档、换屏或正常断开时尝试恢复。Windows 需要显卡支持对应分辨率和系统缩放档位，macOS 需要同时匹配像素和逻辑尺寸的显示模式。不支持时按现有屏幕比例传输。

桌面会话的剪贴板菜单中可按需启用「粘贴时发送本机图片和文件」。在远程窗口按 Ctrl+V 或 ⌘V 后开始传输，写入成功后再发粘贴键。反向复制后点「获取剪贴板」，再到本机粘贴。手动发送与获取也支持文本和图片。双方需更新。单次最多 128 个普通文件，含文件名和封包共 32 MiB，图片最多 2400 万像素。接收的临时文件保留至下次接收文件或会话结束，请及时粘贴。目录和大文件使用文件传输。

macOS 15 及以上尝试局域网直连前，可在「连接前检查」打开系统设置，在「隐私与安全性 → 本地网络」允许 GDesk。测试提交一份本地数据报，仅用于触发可能的权限提示，不能证明对端可达；授权以系统设置为准。Windows 和目前目标 SDK 的 Android 版本没有对应的 GDesk 应用内授权开关。

## 检查更新与发布

启动默认在后台检查 GitHub 最新稳定版。关闭自动检查后仍可手动检查。Windows 和 macOS 点「更新并重启」后，应用下载并验证官方 ZIP，替换后自动重启；失败保留旧版。Windows 后台服务是独立安装，不静默替换。Android 在应用内下载并验证 APK，再交由系统确认安装；可能需要先允许 GDesk 安装未知应用。覆盖安装要求相同签名和递增的 versionCode。

1. 统一两个 Cargo.toml 与 AndroidManifest.xml 的版本，递增 versionCode，更新 Cargo.lock。提交并推送已测试的客户端源码。
2. 分别在原生 Apple Silicon 和 Intel Mac 运行 bash deploy/macos/build.sh。构建脚本要求当前钥匙串包含与已发布 GDesk 相同的固定签名身份，缺失会报错；本地签名不等于 Apple 公证。将两个 GDesk-macOS-*.zip 复制到 Windows 客户端仓库 dist 目录。
3. 在 Windows 使用 PowerShell 7 执行 ./deploy/release.ps1。默认仅在 dist 生成本机可构建的包及 SHA256SUMS，Android 始终要求正式签名，已配置的 Windows 账户会自动加载本机正式密钥。其他构建环境请设置 GDESK_KEYSTORE、GDESK_STORE_PASSWORD、GDESK_KEY_ALIAS、GDESK_KEY_PASSWORD，使用与已发布 APK 一致的私有密钥。勿将密钥或口令提交到仓库。
4. 后端上线并通过跨端登录测试后，使用已登录 GitHub CLI 的发布账号运行 ./deploy/release.ps1 -Draft。脚本要求四个包齐全，创建 vX.Y.Z 草稿。核对 tag、签名和校验值后在 GitHub 发布为最新正式版。草稿和预发布版不参与更新。

Android 通过会话剪贴板菜单手动发送或获取。手机发送图片和文件需来源应用提供可读的内容 URI，单次一个，封包不超过 8 MiB，图片最多 800 万像素。手机收到的文件存入应用缓存，可能被系统清理，请及时粘贴。
