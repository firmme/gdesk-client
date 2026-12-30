# Windows 主窗口拖动性能

GUI7，1920×1080，实际 GDesk 0.6.25 主界面。以独立配置、禁自动服务维护的同一程序开关作 ABBA 对照，读取窗口几何和 DWM 边界（不是光学延迟）；不使用连续采屏。

| 原版标题栏 | 新原生标题栏 |
|---|---|
| P95 位置偏差 16px，起拖 78/94ms | P95 7px，起拖 30/32ms |
| 约 171/172 次位置更新（5.8 秒） | 173 次（5.8 秒） |

普通本机空白标题栏直接由 Windows 命中为原生 caption，避开 egui 拖动阈值和 UI 帧等待。菜单、窗口按钮、边缘调整保持原路径。已授权远端输入标签、正在被控、远控按下或拖动均不允许走这个新入口，保留已有非模态远程拖动逻辑。隔离测试的启动参数和维护开关不进入提交。候选未改变远程视频链路，不等同于提高远程画面 FPS；当前根窗口位置更新仍约 30 次/秒，后续可在单独测试中进一步定位呈现调度，不盲目全局调整。


## 2026-12-31: remote Task Manager live resize (GUI7 → Notebook)

Production 0.6.32, existing LAN session; Notebook physical desktop
3840×2160, transmitted 2560×1440; real Task Manager Details page. GUI7
sent a three-second triangular resize trajectory at 60 input samples/s
through the actual viewer. Notebook sampled only cursor position and
Task Manager's native window rectangle at approximately 32 Hz for a
bounded QA run, not continuous desktop capture. After the cursor arrived
at its final x=2903, the real right edge still moved from 2789 to 2909,
then back through 2473 and finally to 2895 over about 1.8 seconds.
This proves the lag already exists at the host window geometry, before
streaming; it is not solely a decoder/display delay. The first 30 Hz
attempt did not acquire the resize edge and is excluded from comparison.
A direct unelevated local SendInput attempt could not operate elevated
Task Manager and is also excluded.

The absolute pointer injection used MOVE_NOCOALESCE, defeating Windows'
normal WM_MOUSEMOVE coalescing. Allow coalescing for absolute desktop
and app-scoped movement while retaining native hover events, exact
button coordinates, release ordering, and the relative/game path.
Regression records actual generated INPUT flags. Real host candidate
A/B is required before claiming the resize behavior fixed in production.
