# GDesk 原生媒体回放检查

从公共客户端根目录执行 `apps/ios/Tests/Media/run.sh`。依赖 Apple Silicon 或配备 Metal 的 Mac、Swift 和 FFmpeg/FFprobe。FFmpeg **仅生成本地视频测试源**，iOS App 不依赖 FFmpeg。脚本只读写临时目录，不打开窗口、不采集屏幕、不播放声音。

测试入口与应用使用同一个 GDeskMediaPipeline.receive：
- 输入 NUT 解复用后的 Annex-B SPS/PPS 及完整 H.264 AU，支持 3/4 字节起始码与多切片。先配置再送 IDR；保留单调本地时间，不伪造协议中不存在的远端 PTS。
- 120 个 1920×1080 的 IDR/P 帧按 60/s 输入；使用真实 VideoToolbox 输出、逐帧 ACK 和 1080p 离屏 Metal 纹理绘制。对横竖屏测试图读回像素，核对画面和留黑区域。
- 50 次合成显示代切换，再快速提交 256 次新格式/IDR 检查队列；过时代/会话/呈现回调一律丢弃。缺 IDR 明确失败；新一代可恢复。断开会清空保留的视频帧。
- 六个 Opus 10ms 静音包经系统解码得到 48kHz/stereo PCM；计入首包解码器预热。不会碰系统音量。
- GPU 离屏渲染成功不计入真实屏显。实体设备实际 CAMetalDrawable 提交呈现的成功 GPU completion 或真实 presentedTime 回调均可标记同一代可显示状态；输入还须收到控制 Ready 并核对当前代/视口。实际屏显统计仅计真实正 presentedTime 回调，模拟器的 GPU 代理另有明确标记。这样即使某次实体设备呈现时间回调缺失，已显示画面也不会永久卡在 loading。每一个实际解码的 AU 都单独 ACK。markSwitchRequested 可记录从用户点击到新一代首屏显，没有标记时 switchPresentedMS 从新流格式事件计时。
- fixture 的 50 次切换不是实机窗口切换。iPhone/iPad 的首屏、声音输出/切换路线、触控、温控、30 分钟稳定性及 Windows/macOS 端到端连接需要单独测试。


Xcode GDeskTests 还包含 NativeMediaTests：在 iPhone/iPad Simulator 使用小型内嵌合成 H.264 / 静音 Opus 验证实际 VideoToolbox 解码、Metal 像素与留黑、跨代丢弃、解码器复用和音频 PCM。测试不播放声音，不关联设备，也不替代真机端到端验收。

原生模拟器测试 testHostedSessionScreenWithRealDecodedFixture 还把真实 SessionScreen 和 MTKView 挂载到一个仅属于测试的窗口，将离线合成帧送入 VideoToolbox，等待真正 GPU completion 并验证三帧解码和至少一帧完成。可在日志或应用测试容器 tmp/GDesk-session-fixture-ready.txt 出现后 8 秒内，使用 simctl io <专用 QA UDID> screenshot <文件> 取得模拟器真实 compositor 画面；XCUIScreen 只能用于 UI 测试宿主，因此此原生测试不直接截图。测试画面带离线说明，不发起远程连接且不伪造正式账号。测试结束恢复原窗口。

The app-hosted Retina detail test uses a synthetic, one-frame yuv420p IDR at 1204×2334; neutral Y=128, U/V=128 and a central 256×128 stripe rectangle where each even luma column=16 and odd=235. It was encoded locally with FFmpeg/libx264 (30fps, frames:v=1, high profile, fast preset, zerolatency, CRF 10, keyint=1:min-keyint=1:repeat-headers=1:aud=1:scenecut=0:slices=1). SPS/PPS and AUD+IDR are embedded separately in NativeMediaTests.swift. The test decodes with actual VideoToolbox and reads back a small Metal texture region only in XCTest to verify physical-pixel contrast; no user screenshots or media, and not a network/physical performance benchmark.
