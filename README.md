# GDesk

跨平台远程桌面与设备管理工具。连接自己的电脑、手机和平板，在一个应用中完成远程操作、协助和文件传输。

[官网](https://gdesk.gblg.fun/) · [下载安装](https://github.com/firmme/gdesk-client/releases/latest) · [问题反馈](https://github.com/firmme/gdesk-client/issues)

## 主要功能

- **远程桌面**：Windows、macOS、Android、iPhone 和 iPad 主控；支持多显示器、画质调节、屏幕适配、键鼠与触控。
- **远程应用**：在同一会话内切换完整桌面和 Windows/macOS 应用；使用临时虚拟屏，断开时恢复窗口。
- **远程协助**：使用设备协助码，经对方同意后观看或控制；Android 也支持经用户授权共享屏幕和辅助功能控制。
- **剪贴板与文件**：在支持的设备间复制文字、图片和文件，另有文件管理、大文件传输、远程终端与端口映射。
- **设备管理**：同账号设备列表、连接记录、直连或中继、自动重连、会话偏好与更新渠道。

## 安装

| 平台 | 安装方式 |
| --- | --- |
| Windows 10/11 x64 | 下载 Windows ZIP，解压运行 GDesk；需要作为被控端时在诊断页安装服务。 |
| macOS 14+ | 下载发行页提供的 macOS ZIP（当前 Apple Silicon），解压后将 GDesk 放入“应用程序”。 |
| Android 9+ | 下载 APK，按 Android 提示确认安装。 |
| iPhone / iPad | 发行页提供未签名 IPA；使用前需通过有效的 iOS 签名方式安装。 |

也可以使用包管理器：

```bash
brew install --cask firmme/tap/gdesk
```

首次安装 Scoop：从开始菜单打开普通 **PowerShell**（无需管理员），依次执行：

```powershell
Set-ExecutionPolicy -ExecutionPolicy RemoteSigned -Scope CurrentUser
irm https://get.scoop.sh | iex
scoop install git
```

已安装 Scoop 和 Git 可跳过；找不到 `scoop` 命令时，安装后关闭并重新打开终端。若电脑的组织策略限制脚本执行，请联系管理员。

安装 GDesk：

```powershell
scoop bucket add firmme https://github.com/firmme/scoop-bucket
scoop install firmme/gdesk
```

## 快速使用

1. 在主控和被控设备登录同一个 GDesk 账号（GitHub 或 Microsoft）。
2. Windows 被控端在 **诊断** 中安装或更新后台服务；如需远程应用，再安装虚拟屏驱动。macOS 被控端按诊断提示开启屏幕录制、辅助功能和本地网络权限。
3. 在设备列表选择电脑，进入 **远程桌面** 或 **应用**。会话工具栏可切换显示器、输入方式、画质及剪贴板等设置。
4. Android 被控需要接受对方请求并授予系统屏幕共享权限；控制还需开启辅助功能。跨账号使用 **远程协助**。

应用可在设置中检查更新。支持的设备与功能以客户端实际显示为准。

## 开发

本仓库包含客户端和共享协议，使用 Apache-2.0 许可证。官方服务端不在此仓库。

[构建及发布说明](docs/maintainer-guide.md) · [Android](apps/android/README.md) · [iOS/iPadOS](apps/ios/BUILD.md)
