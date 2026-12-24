# iPhone / iPad 主控验收

对应 GDesk 任一现有 Windows/macOS 被控端。分清四类证据：**主机单元测试 / 模拟器 / 无签名 iOS 构建 / 实机端到端测试**。前一项不能代替后一项。本目录的测试不访问生产账户，不签名、不发版、不关闭系统权限。

## 如何复跑

在仓库根目录，安装与主机 macOS 相容的完整 Xcode 及一个 iOS 17 或更新版本的 Simulator runtime。保留原机器的 Xcode 设置，可只为当前 shell 选择工具链：

```sh
export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
apps/ios/Validation/validate.sh preflight
apps/ios/Validation/validate.sh host
apps/ios/Validation/validate.sh sim-build
apps/ios/Validation/validate.sh sim-test
apps/ios/Validation/validate.sh device-archive-unsigned
```

- Apple Silicon 模拟器 triple 是 `aarch64-apple-ios-sim`，Intel 模拟器为 `x86_64-apple-ios`，真实设备为 `aarch64-apple-ios`。缺失时用 `rustup target add <triple>` 安装官方目标库。默认 Rust 构建离线；仅在允许获取锁定依赖时使用 `cargo fetch --locked`。SDK 列表可由 `xcodebuild -showsdks` 核对。不需要提供 Apple ID、设备解锁码或生产账号来运行离线协议测试。
- `GDESK_RUST_LIB_DIR` 由脚本按目标自动提供。所有目标使用项目已有的真实桥接静态库。模拟器、iOS 真机、Mac 各自需要对应架构/平台的库，不能把 Mac arm64 库当手机 arm64 库。
- `sim-test` 单独创建一部未配对 iPhone 与一部未配对 iPad 模拟器，以空的应用容器运行首开、设置、账号展示和旋转导航。原生单测同时覆盖真 UIKit 中文组词、双击键盘菜单、实际交互层命中测试、键盘展开/收起时视口不变、隔离身份、文件路径、30 次未启动 Rust ABI 句柄生命周期以及实际合成 H.264/Metal/Opus 和已挂载 SessionScreen。30 次未启动句柄生命周期从未连接服务，不属于物理重连验收。脚本只清除本次创建的模拟器，不触碰已有设备及其中的数据。保留 xcresult、截图及构建信息，路径在输出开头。应用的“连接账号服务”按钮不会被点下。补齐的远程工具、设置及应用目录在原生 app-hosted XCTest 中使用独立合成账号/远端事件（测试对象，不进入正式 app 账号状态），核验真实 SwiftUI/UIKit 页面、文件沙盒暂存与导出、终端 ANSI/CJK 格栅与输入、端口规则生命周期和设置迁移。网络侧独立用真实本机 TLS/QUIC、测试对端、实际 UTF-8 文件字节及 HTTP socket 验证同一生产 Rust 内核；`sh apps/ios/Tests/Ports/verify-loopback.sh` 额外让生产 Swift 端口模型驱动真实 Rust PFV2 和本机 HTTP，关闭规则与断线均验证拒绝连接及端口可复用。生产包没有离线伪登录或改写协调服务入口。 账号补齐测试用隔离合成账号检查权限、飞书状态、跨账号迟到响应和未授权操作拒绝，并运行原生连接日志、设备管理、关于及更新说明导航；不发送真实账号请求、删除设备、机器人通知、账号注销或更新检查请求。上传测速由共享 QUIC 本机哈希校验测试覆盖，物理设备间实测仍单独验收。
- `device-archive-unsigned` 只生成未签名的 .xcarchive；这不能安装到个人手机，不能算真机验收。真机签名、系统设备信任、安装/分发均另外取得所有者授权。
- Mac 的 `host_ffi.sh` 还把真实 Swift 控制器适配器和 Rust C ABI 静态库链接为本机测试，使用临时随机身份，只验证创建、并发保护、未启动禁发、停止与释放；不连网，也不读取钥匙串。仍不代表 iOS 系统或真机通过。
- 可以独立验证基础协议和报告工具：
  `cargo test --locked --offline -p protocol --test ios_compat`；
  `python3 -m unittest discover -s apps/ios/Validation -p 'test_*.py'`。
- `fixtures/mobile_wire.json` 有意选取大于 JavaScript 安全整数的 UInt64 窗口 ID、晚到/无效的预览图、控制端而非被控端的设备角色、协助二次确认和横竖屏 backing pixels。测试用真实协议类型解码。没有真实账号、票据、窗口标题、图片或地址。默认正式包不应有“伪造已登录”入口。
- `fixtures/target.html` 是无网络、无依赖的本地测试页。复制到**已授权的测试被控机**打开后，A/B 都有可见帧计数、不同颜色的帧标记、3×3 点击网格、中文输入框和系统文件选择器。点击“打开另一测试窗口”请求一个 B 窗口；若浏览器作为标签页打开，用系统界面将标签拖出为独立窗口再测。只输入测试词；不需要选真实文件。正式远控只通过正常用户登录和协助确认进入。

## iOS 工具差异与附加验收

- Files v2：验证 Windows/Unix/UNC 路径、目录分页与全局排序、UTF-8 文件/文件夹、同名冲突决策、已选本地文件的独立暂存和显式系统共享导出。模拟停滞的下载/上传（最终提交前）必须可取消；下载显式取消删除本任务 part/meta，网络失联保留可校验断点。真实设备还要验 Files App 提供者选择/权限与跨设备字节一致。
- PTY v2：原生终端显示 ANSI/CJK、多个 Tab、VT100 键位、历史、IME 与外接键盘；脚本通过本机真实 QUIC fixture 验证协商/尺寸/Ctrl+C/退出，用户实际终端输出和权限另验。终端图像等桌面专用扩展未实现。
- TCP v2：本机回环端口、SSH/RDP/VNC/HTTP 等预设、规则启动/停止/错误/端口冲突，GDesk 内隐藏工具面板可保持已运行监听；关闭连接或进入系统后台明确断开。iOS 普通应用不承诺跨应用后台持续运行的 localhost 网络隧道。真机需要用户授权并验证实际直连/中继。
- Android 现有设备设置、运行中窗口及已安装应用热切换等端到端行为仍由下述物理矩阵评估。

## 实机矩阵与标准

分别记录 **iPhone → Windows、iPhone → macOS、iPad → Windows、iPad → macOS**；同一个型号的两个模拟器不能代替两台真机。记录两端版本、构建 SHA、OS、显示缩放、网络/链路实际状态（例如已协商的直连或中继）、分辨率/帧率、热状态。局域网直连和中继分开：主线验收用直连；中继至少补充正常连接、恢复和输入测试。每个组合保存独立证据；未接入/未授权即标“未测”。

| 场景 | 操作与核验 |
| --- | --- |
| 登录/名册/撤销 | 首开、取消/错误验证码、正常授权、退出；在线与离线/本机正确分组。协助须由被控端明确接受，拒绝/到期不进入，协助不出现隐私屏、自动锁屏、单应用接口。 |
| 30 次重连 | 正常断开、临时失网、前后台切换都覆盖；确认没有上一会话的残帧或遗留按键，新会话首帧可见且可点。区分请求、首帧**呈现**，不要用握手或收包代替呈现。 |
| 50 次热切换 | 同一已连会话在桌面、两个窗口和同进程多窗口之间切换；覆盖最小化、窗口消失和延后预览。记录 session 不变、正确目标首帧、实际点击有回显。局域网已运行窗口的切换耗时 **P95 ≤ 500ms**；关闭目标回桌面，清理后窗口位置和虚拟屏正确恢复。 |
| 20 次旋转/布局 | iPhone 横竖屏、iPad 全屏与分屏；3×3 网格逐点验证四角与中心，测误差（点而非视频像素）。测试黑边上的触控板滑动、中文候选框、键盘收起、外接键盘组合键，不把软件键盘暂时占用变成虚拟屏重建黑屏。 |
| IME/输入/剪贴板 | 手机选择“深圳”，远端只提交一次“深圳”且没有残留拼音；英文、新行、连续删除、失去焦点后的修饰键释放；与外接键盘直通分别测试。剪贴板文本、图片、允许的文件双向核验，中断只清理临时内容。保留系统粘贴授权，不读取个人剪贴板记录。 |
| 锁屏/恢复 | 使用正常锁屏/解锁流程，不记录密码，不跳过系统授权；回原会话/应用，失权或屏幕录制权限未授权时明确提示。 |
| 连续 30 分钟 | 请求 1080p60，用前台持续变化的测试图；记录实际新画面数和每帧呈现间隔 P95/P99/最大间隙、输入到可见回显延迟、CPU、RSS、热状态以及意外断开/冻结。对普通桌面按同一网络/主机/分辨率测一份基线。可见卡死、错点、持续黑屏均属失败；不要用“设置 60 FPS”当实测结果。 |

## 数据与报告

一个文件只记一对控制/被控和一条路由的观测值。JSONL 第一行 `{"kind":"meta","controller":"iphone","host":"macos","evidence":"physical","path":"direct","network":"lan","target_fps":60,"build":"实际提交","controller_model":"型号","controller_os":"版本","host_os":"版本"}`。模拟器或合成数据须用 `simulator` / `synthetic`；工具始终将其标为非真机。只记录匿名会话别名和虚构目标 A/B，不写口令、token、剪贴板内容或真实窗口标题。

事件格式（方括号代表自行采集的值；不是可当成测试结果的示例数据）：

| kind | 其他字段 |
| --- | --- |
| reconnect | trial（从 1 连续编号）, ok, tap_ms, first_new_frame_ms, stale_frame, input_verified |
| switch | trial, ok, tap_ms, first_new_frame_ms, previous_target, target, observed, session_before, session_after, input_verified |
| rotate | trial, ok, fits, hits_correct, max_hit_error_pt |
| input | trial, ok, action_ms, visible_feedback_ms |
| frame | present_ms, serial（仅新呈现帧，严格递增，不包含显示链重复刷新）, width_px, height_px；只记录同一次连续动态画面压测 |
| resource | time_ms, cpu_pct（标明采样按核口径）, rss_mib；至少每 60 秒一次且覆盖压测始末 |
| drop | 连续压测途中发生的意外断线，一次一行 |
| check | case, ok；case 使用 hit_grid/chinese_ime/assist_consent_and_limits/lock_unlock/clipboard_text_image_file/keyboard_no_resize/physical_keyboard/window_restore |

切换/重连的起止值使用**同一主控单调时钟**。新源须以目标内容与解码 generation 确认；不能使用旧层的最后一张截图，也不能把解码回调当成显示完成。输入→可见回显可用同一台高帧率相机同时拍摄触控动作和目标响应，或使用主控同一时钟的输入标记及显示回调；记录所用方法及误差。不要直接相减手机与 PC 的墙钟。CPU/RSS 用 Instruments 或被测进程的正式采样，媒体日志不输出拍摄内容。

运行 `python3 apps/ios/Validation/report.py <observed.jsonl>`。退出码 0 表示数据项齐全、未违反硬门槛，仍须人工评估卡顿/图像与 CPU 对照；2 为失败，3 为缺少数据/非真机。报告只处理已有的观测值，**不会自行执行物理操作或制造跑分**。

### Retina、铺满裁切与键盘/旋转复核

默认清晰自适应需测试旧空白偏好迁移与显式旧 720p 档、固定分辨率保留，按 wire 中 30 FPS、有界带宽和实际可视像素核验，而非要求所有源强制 4K；单应用现有 Mode 协议不支持实时画质更改，下一次连接时生效。真实 app-hosted 测试将 1204×2334 合成 H.264 解码并由 Metal 原尺寸保留单像素交替条纹；实际 SessionScreen 检查 drawable 与 UIWindow/Retina scale；按比例铺满、裁切和指针跟随使用同一个画面坐标矩形。独立的鼠标、触控、手势、底部遮挡测试禁止键盘事件触发远端视口变动。

RotationTests 实际安装并激活 native UIButton target-action，记录操作前后 UIKit scene orientation 与真实像素 viewport，再恢复试验模拟器。NativeMediaTests.testShippingSessionKeyboardViewportRemainsStableAcrossRotation 使用生产 SessionScreen 加独立无网络 fixture，真实渲染 docked keyboard 和 native IME 第一响应者，确认误差范围内的 camera/scene 一致，并验证每个系统允许方向键盘开关不重议分辨率、不替换 session。iPad 系统拒绝程序化方向时记录明确拒绝与可重试提示，不能宣称实际方向改变；真实设备方向锁定/多窗口/外接键鼠/长会话性能仍须单独验收。
