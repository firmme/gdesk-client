package fun.gblg.udphole;

import android.app.*;
import android.content.*;
import android.database.Cursor;
import android.graphics.*;
import android.net.Uri;
import android.os.Build;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.text.InputType;
import android.view.*;
import android.widget.*;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.text.SimpleDateFormat;
import java.util.*;
import java.util.concurrent.*;
import org.json.*;

/**
 * Outbound tool workbench for Android:
 * 1) Interactive multi-tab Terminal v2 (Canvas ANSI/CJK + IME + shortcut bar + Resize)
 * 2) Remote Files v2 (full-dir sort/paging, 12 vector icons, SAF multi-file/folder streaming queue, conflicts, verified resume)
 * 3) TCP Forward Port Mapping v2 (loopback-only presets, telemetry, categorized errors, Foreground Service keepalive)
 */
final class Workbench {
    private final Main app;
    private final LinearLayout page;
    private final SharedPreferences toolPrefs;
    private static final ExecutorService IO = Executors.newSingleThreadExecutor();
    private static final SimpleDateFormat TIME_FMT = new SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault());

    private static final int REQ_UPLOAD_FILES = 21;
    private static final int REQ_SAVE_FILE = 22;
    private static final int REQ_UPLOAD_TREE = 23;
    private static final int REQ_SAVE_TREE = 24;

    private TextView status;
    private String kind, peerId;
    boolean picking;
    boolean retainedNotice;
    private int generation;

    // ---------- Terminal v2 state ----------
    private static final class TermTabInfo {
        long id;
        String title;
        String status;
        String error;
        int exitCode;
        int rows, cols;
        byte[] lastScreen;
    }
    private TerminalView termView;
    private LinearLayout termTabStrip;
    private Button ctrlToggleBtn;
    private final List<TermTabInfo> termTabs = new ArrayList<>();
    private final List<JSONObject> termShells = new ArrayList<>();
    private long activeTermTab = 0;
    private String defaultTermShell = "";
    private boolean termDisconnected = false;

    // ---------- Files v2 state ----------
    private String filePlatform = "unix";
    private String fileHome = "/";
    private final List<String> fileRoots = new ArrayList<>();
    private String fileDir = "";
    private final Deque<String> fileBack = new ArrayDeque<>();
    private final Deque<String> fileForward = new ArrayDeque<>();
    private String fileSortCol = "Name";
    private boolean fileSortAsc = true;
    private boolean fileShowExt = false;
    private boolean fileShowCreated = false;
    private final List<JSONObject> fileEntries = new ArrayList<>();
    private int fileTotal = 0;
    private boolean fileHasMore = false;
    private boolean fileMultiSelect = false;
    private final Set<String> fileSelected = new LinkedHashSet<>();
    private TextView filePathView;
    private Button fileLoadMoreBtn;
    private LinearLayout fileMultiBar;
    private ListView fileListView;
    private FileAdapter fileAdapter;
    private LinearLayout fileQueueBox;
    private TextView fileQueueHeader;
    private final List<JSONObject> fileTransfers = new ArrayList<>();
    private long activeConflictJobId = -1;
    private boolean fileConflictApplyAll = false;
    private File stagingRoot;
    private final List<JSONObject> pendingDownloadsToSave = new ArrayList<>();
    private JSONObject singleDownloadToSave = null;
    private Uri savedDownloadTreeUri = null;

    // ---------- Port Mapping v2 state ----------
    private boolean portReady = false;
    private boolean portDisconnected = false;
    private TextView portPolicyView;
    private LinearLayout portListBox;
    private final List<JSONObject> portPresets = new ArrayList<>();
    private final Map<String, JSONObject> portStates = new HashMap<>();

    Workbench(Main a, FrameLayout root) {
        app = a;
        toolPrefs = a.getSharedPreferences("gdesk_tools", Context.MODE_PRIVATE);
        page = a.column();
        page.setPadding(a.dp(10), a.dp(6), a.dp(10), a.dp(6));
        page.setVisibility(View.GONE);
        root.addView(page);
    }

    boolean active() {
        return kind != null;
    }

    boolean keepAliveInBackground() {
        if (picking) return true;
        if (!"Tcp".equals(kind) || portDisconnected) return false;
        for (JSONObject st : portStates.values()) {
            String s = st.optString("status");
            if ("running".equals(s) || "authorizing".equals(s)) return true;
        }
        return false;
    }

    void close() {
        generation++;
        TunnelService.onStopRequested = null;
        TunnelService.stop(app);
        cleanupStaging();
        picking = false;
        retainedNotice = false;
        kind = peerId = null;

        // Clear terminal state
        termTabs.clear();
        termShells.clear();
        activeTermTab = 0;
        termDisconnected = false;
        termView = null;
        termTabStrip = null;
        ctrlToggleBtn = null;

        // Clear files state
        fileEntries.clear();
        fileSelected.clear();
        fileTransfers.clear();
        fileBack.clear();
        fileForward.clear();
        pendingDownloadsToSave.clear();
        singleDownloadToSave = null;
        savedDownloadTreeUri = null;
        activeConflictJobId = -1;
        fileMultiSelect = false;
        fileListView = null;
        fileAdapter = null;
        fileQueueBox = null;

        // Clear port mapping state
        portReady = false;
        portDisconnected = false;
        portPresets.clear();
        portStates.clear();
        portListBox = null;
        portPolicyView = null;

        page.setVisibility(View.GONE);
        page.setKeepScreenOn(false);
        page.removeAllViews();
        status = null;
    }

    private void cleanupStaging() {
        if (stagingRoot != null) {
            deleteRecursively(stagingRoot);
            stagingRoot = null;
        }
    }

    private static void deleteRecursively(File f) {
        if (f == null || !f.exists()) return;
        File[] children = f.listFiles();
        if (children != null) {
            for (File c : children) deleteRecursively(c);
        }
        f.delete();
    }

    private File ensureStagingDir() throws IOException {
        if (stagingRoot == null || !stagingRoot.isDirectory()) {
            stagingRoot = new File(app.getCacheDir(), "gdesk-xfer-" + generation + "-" + System.currentTimeMillis());
            if (!stagingRoot.mkdirs() && !stagingRoot.isDirectory()) {
                throw new IOException("无法创建缓存目录");
            }
        }
        return stagingRoot;
    }

    void open(String tool, String name, String targetPeerId) {
        close();
        kind = tool;
        peerId = targetPeerId == null ? "" : targetPeerId;
        page.setVisibility(View.VISIBLE);
        page.setKeepScreenOn(true);

        LinearLayout top = app.row(page);
        app.button(top, "断开", app::restart);
        String title = tool.equals("Files") ? "文件管理"
                : tool.equals("Terminal") ? "交互终端"
                : tool.equals("Tcp") ? "端口映射"
                : "上传测速";
        app.grow(app.label(top, "  " + title + " · " + name, 17, Color.WHITE));
        status = app.label(page, "正在建立连接…", 13, Main.MUTED);

        if (tool.equals("Terminal")) buildTerminalUi();
        else if (tool.equals("Files")) buildFilesUi();
        else if (tool.equals("Tcp")) buildPortForwardUi();
        else {
            page.addView(new ProgressBar(app));
            app.label(page, "上传测试  ·  4 MiB", 16, Main.MUTED);
        }
    }

    private LinearLayout hstrip(ViewGroup parent) {
        HorizontalScrollView scroll = new HorizontalScrollView(app);
        scroll.setHorizontalScrollBarEnabled(false);
        LinearLayout row = new LinearLayout(app);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        scroll.addView(row);
        parent.addView(scroll, new LinearLayout.LayoutParams(-1, -2));
        return row;
    }

    private static String toHex(byte[] bytes) {
        char[] hex = "0123456789abcdef".toCharArray();
        char[] out = new char[bytes.length * 2];
        for (int i = 0; i < bytes.length; i++) {
            int v = bytes[i] & 0xFF;
            out[i * 2] = hex[v >>> 4];
            out[i * 2 + 1] = hex[v & 0x0F];
        }
        return new String(out);
    }

    // =========================================================================
    // 1. INTERACTIVE MULTI-TAB TERMINAL v2
    // =========================================================================

    private void buildTerminalUi() {
        termTabStrip = hstrip(page);
        refreshTermTabStrip();

        termView = new TerminalView(app, new TerminalView.Listener() {
            @Override
            public void onInputBytes(byte[] bytes) {
                if (termDisconnected || activeTermTab == 0 || bytes == null || bytes.length == 0) return;
                sendTermInput(bytes);
                if (ctrlToggleBtn != null && !termView.isCtrlLatched()) {
                    ctrlToggleBtn.setBackground(app.shape(0xFF28313D, 8));
                }
            }

            @Override
            public void onResize(int rows, int cols) {
                if (termDisconnected || activeTermTab == 0) return;
                try {
                    app.sendTool(new JSONObject()
                            .put("op", "resize")
                            .put("tab_id", activeTermTab)
                            .put("rows", rows)
                            .put("cols", cols)
                            .toString());
                } catch (JSONException ignored) {}
            }

            @Override
            public void onScroll(int offset) {
                if (activeTermTab == 0) return;
                try {
                    app.sendTool(new JSONObject()
                            .put("op", "scroll")
                            .put("tab_id", activeTermTab)
                            .put("offset", offset)
                            .toString());
                } catch (JSONException ignored) {}
            }

            @Override
            public void onLongPressMenu(String visibleText, String tappedLine) {
                String[] opts = {"复制当前行", "复制当前屏", "粘贴", "发送 Ctrl+C", "清屏 (Ctrl+L)"};
                app.dialog = new AlertDialog.Builder(app)
                        .setTitle("终端操作")
                        .setItems(opts, (d, which) -> {
                            if (which == 0) copyTextToClipboard(tappedLine, "已复制当前行");
                            else if (which == 1) copyTextToClipboard(visibleText, "已复制当前屏内容");
                            else if (which == 2) pasteClipboardToTerminal();
                            else if (which == 3) sendTermInput(new byte[]{0x03});
                            else if (which == 4) sendTermInput(new byte[]{0x0C});
                        }).show();
            }
        });
        page.addView(termView, new LinearLayout.LayoutParams(-1, 0, 1));

        // Mobile shortcut key bar above soft keyboard
        LinearLayout keys = hstrip(page);
        ctrlToggleBtn = app.button(keys, "Ctrl", () -> {
            if (termView == null) return;
            boolean next = !termView.isCtrlLatched();
            termView.setCtrlLatched(next);
            ctrlToggleBtn.setBackground(app.shape(next ? 0xFF0E64C9 : 0xFF28313D, 8));
        });
        app.button(keys, "Ctrl+C", () -> sendTermInput(new byte[]{0x03}));
        app.button(keys, "Esc", () -> sendTermInput(new byte[]{0x1B}));
        app.button(keys, "Tab", () -> sendTermInput(new byte[]{'\t'}));
        app.button(keys, "↑", () -> sendArrow('A'));
        app.button(keys, "↓", () -> sendArrow('B'));
        app.button(keys, "←", () -> sendArrow('D'));
        app.button(keys, "→", () -> sendArrow('C'));
        app.button(keys, "Home", () -> sendTermInput("\033[H".getBytes(StandardCharsets.US_ASCII)));
        app.button(keys, "End", () -> sendTermInput("\033[F".getBytes(StandardCharsets.US_ASCII)));
        app.button(keys, "粘贴", this::pasteClipboardToTerminal);
        app.button(keys, "A-", () -> { if (termView != null) termView.adjustFontSp(-1f); });
        app.button(keys, "A+", () -> { if (termView != null) termView.adjustFontSp(1f); });
    }

    private void sendArrow(char code) {
        String prefix = (termView != null && termView.isAppCursor()) ? "\033O" : "\033[";
        sendTermInput((prefix + code).getBytes(StandardCharsets.US_ASCII));
    }

    private void sendTermInput(byte[] bytes) {
        if (termDisconnected || activeTermTab == 0 || bytes == null || bytes.length == 0) return;
        try {
            app.sendTool(new JSONObject()
                    .put("op", "input")
                    .put("tab_id", activeTermTab)
                    .put("hex", toHex(bytes))
                    .toString());
        } catch (JSONException ignored) {}
    }

    private void pasteClipboardToTerminal() {
        if (termDisconnected || activeTermTab == 0) return;
        ClipboardManager cm = (ClipboardManager) app.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm == null || !cm.hasPrimaryClip()) {
            app.toast("剪贴板为空");
            return;
        }
        ClipData clip = cm.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) return;
        CharSequence cs = clip.getItemAt(0).coerceToText(app);
        if (cs == null || cs.length() == 0) return;
        String text = cs.toString().replace("\r\n", "\r").replace("\n", "\r");
        if (termView != null && termView.isBracketedPaste()) {
            text = "\033[200~" + text + "\033[201~";
        }
        sendTermInput(text.getBytes(StandardCharsets.UTF_8));
    }

    private void copyTextToClipboard(String text, String toastMsg) {
        if (text == null || text.isEmpty()) {
            app.toast("没有可复制的内容");
            return;
        }
        ClipboardManager cm = (ClipboardManager) app.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm != null) {
            cm.setPrimaryClip(ClipData.newPlainText("GDesk", text));
            app.toast(toastMsg);
        }
    }

    private void refreshTermTabStrip() {
        if (termTabStrip == null) return;
        termTabStrip.removeAllViews();
        for (int i = 0; i < termTabs.size(); i++) {
            final TermTabInfo t = termTabs.get(i);
            boolean sel = t.id == activeTermTab;
            String dot = "running".equals(t.status) ? "● "
                    : "connecting".equals(t.status) ? "◌ "
                    : "○ ";
            LinearLayout chip = new LinearLayout(app);
            chip.setOrientation(LinearLayout.HORIZONTAL);
            chip.setGravity(Gravity.CENTER_VERTICAL);
            chip.setBackground(app.shape(sel ? 0xFF19529B : 0xFF252D38, 8));
            chip.setPadding(app.dp(8), app.dp(4), app.dp(4), app.dp(4));
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(-2, -2);
            lp.rightMargin = app.dp(6);
            termTabStrip.addView(chip, lp);

            TextView tv = new TextView(app);
            tv.setText(dot + (i + 1) + ": " + t.title);
            tv.setTextColor(Color.WHITE);
            tv.setTextSize(13);
            tv.setOnClickListener(v -> switchTermTab(t.id));
            chip.addView(tv);

            TextView closeBtn = new TextView(app);
            closeBtn.setText("  × ");
            closeBtn.setTextColor(0xFFCCCCCC);
            closeBtn.setTextSize(15);
            closeBtn.setOnClickListener(v -> closeTermTab(t.id));
            chip.addView(closeBtn);
        }
        if (!termDisconnected) {
            app.button(termTabStrip, "+ 新建", this::promptNewTermTab);
        }
    }

    private void switchTermTab(long id) {
        activeTermTab = id;
        refreshTermTabStrip();
        for (TermTabInfo t : termTabs) {
            if (t.id == id) {
                if (termView != null) {
                    termView.setInteractive(!termDisconnected && "running".equals(t.status));
                    if (t.lastScreen != null) termView.applyScreenPacket(t.lastScreen);
                    termView.resetSizeTracking();
                }
                break;
            }
        }
        try {
            app.sendTool(new JSONObject().put("op", "active").put("tab_id", id).toString());
        } catch (JSONException ignored) {}
    }

    private void closeTermTab(long id) {
        try {
            app.sendTool(new JSONObject().put("op", "close").put("tab_id", id).toString());
        } catch (JSONException ignored) {}
        for (int i = 0; i < termTabs.size(); i++) {
            if (termTabs.get(i).id == id) {
                termTabs.remove(i);
                break;
            }
        }
        if (activeTermTab == id) {
            activeTermTab = termTabs.isEmpty() ? 0 : termTabs.get(termTabs.size() - 1).id;
            if (activeTermTab != 0) switchTermTab(activeTermTab);
        }
        refreshTermTabStrip();
    }

    private void promptNewTermTab() {
        if (termShells.isEmpty()) {
            openTermTab(defaultTermShell);
            return;
        }
        String[] labels = new String[termShells.size()];
        for (int i = 0; i < termShells.size(); i++) {
            labels[i] = termShells.get(i).optString("label", termShells.get(i).optString("id"));
        }
        app.dialog = new AlertDialog.Builder(app)
                .setTitle("选择远端 Shell")
                .setItems(labels, (d, which) -> openTermTab(termShells.get(which).optString("id")))
                .show();
    }

    private void openTermTab(String shellId) {
        try {
            app.sendTool(new JSONObject()
                    .put("op", "open")
                    .put("shell_id", shellId)
                    .put("rows", 28)
                    .put("cols", 64)
                    .toString());
        } catch (JSONException ignored) {}
    }

    void onTermScreen(String tabStr, byte[] data) {
        if (!"Terminal".equals(kind) || termView == null) return;
        long tid;
        try { tid = Long.parseLong(tabStr.trim()); } catch (NumberFormatException e) { return; }
        for (TermTabInfo t : termTabs) {
            if (t.id == tid) {
                t.lastScreen = data;
                break;
            }
        }
        if (tid == activeTermTab) {
            termView.applyScreenPacket(data);
        }
    }

    // =========================================================================
    // 2. REMOTE FILES v2 (Full-dir sort/paging, 12 vector icons, SAF multi-file & folder, queue)
    // =========================================================================

    private void buildFilesUi() {
        fileSortCol = toolPrefs.getString("file_sort_col", "Name");
        fileSortAsc = toolPrefs.getBoolean("file_sort_asc", true);
        fileShowExt = toolPrefs.getBoolean("file_show_ext", false);
        fileShowCreated = toolPrefs.getBoolean("file_show_created", false);

        LinearLayout nav = hstrip(page);
        app.button(nav, "←", this::fileGoBack);
        app.button(nav, "→", this::fileGoForward);
        app.button(nav, "↑", this::up);
        app.button(nav, "⟳", () -> requestFilePage(fileDir, 0, false));
        app.button(nav, "位置", this::showFileRootsDialog);
        app.button(nav, "前往", this::promptGoToDir);
        app.button(nav, "排序", this::showSortDialog);
        app.button(nav, "字段", this::showFieldToggleDialog);

        LinearLayout ops = hstrip(page);
        app.primary(app.button(ops, "上传文件", () -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            i.addCategory(Intent.CATEGORY_OPENABLE);
            i.setType("*/*");
            i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            startPicker(i, REQ_UPLOAD_FILES);
        }));
        app.button(ops, "上传目录", () -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
            startPicker(i, REQ_UPLOAD_TREE);
        });
        app.button(ops, "新建文件夹", this::promptMkdir);
        app.button(ops, "多选", () -> {
            fileMultiSelect = !fileMultiSelect;
            if (!fileMultiSelect) fileSelected.clear();
            updateFileMultiBar();
            if (fileAdapter != null) fileAdapter.notifyDataSetChanged();
        });

        fileMultiBar = hstrip(page);
        fileMultiBar.setVisibility(View.GONE);

        filePathView = app.label(page, "等待远端目录…", 13, Color.WHITE);
        filePathView.setTextIsSelectable(true);

        fileListView = new ListView(app);
        fileListView.setDividerHeight(1);
        fileAdapter = new FileAdapter();
        fileListView.setAdapter(fileAdapter);
        fileListView.setOnItemClickListener((p, v, pos, id) -> onFileRowClick(pos));
        fileListView.setOnItemLongClickListener((p, v, pos, id) -> {
            onFileRowMenu(pos);
            return true;
        });
        page.addView(fileListView, new LinearLayout.LayoutParams(-1, 0, 1));

        fileLoadMoreBtn = app.button(page, "加载更多", () -> requestFilePage(fileDir, fileEntries.size(), true));
        fileLoadMoreBtn.setVisibility(View.GONE);

        // Compact transfer queue section at bottom
        LinearLayout qHdrRow = app.row(page);
        fileQueueHeader = app.label(qHdrRow, "传输队列 (0)", 13, Color.WHITE);
        app.grow(fileQueueHeader);
        app.button(qHdrRow, "清除已完成", () -> sendFileCmd(new JSONObject(), "clear_finished"));

        ScrollView qScroll = new ScrollView(app);
        fileQueueBox = app.column();
        qScroll.addView(fileQueueBox);
        qScroll.setBackground(app.shape(0xFF151B22, 8));
        page.addView(qScroll, new LinearLayout.LayoutParams(-1, app.dp(116)));
    }

    private void sendFileCmd(JSONObject obj, String op) {
        try {
            obj.put("op", op);
            app.sendTool(obj.toString());
        } catch (JSONException ignored) {}
    }

    private void requestFilePage(String targetDir, int offset, boolean append) {
        if (targetDir == null || targetDir.isEmpty()) return;
        try {
            JSONObject req = new JSONObject()
                    .put("op", "list")
                    .put("dir", targetDir)
                    .put("column", fileSortCol)
                    .put("ascending", fileSortAsc)
                    .put("offset", offset)
                    .put("limit", 200)
                    .put("append", append);
            app.sendTool(req.toString());
            status.setText("正在加载目录…");
        } catch (JSONException ignored) {}
    }

    private void navigateFileDir(String next, boolean recordHistory) {
        if (next == null || next.isEmpty()) return;
        if (recordHistory && !fileDir.isEmpty() && !fileDir.equals(next)) {
            fileBack.push(fileDir);
            fileForward.clear();
        }
        fileSelected.clear();
        updateFileMultiBar();
        requestFilePage(next, 0, false);
    }

    private void fileGoBack() {
        if (fileBack.isEmpty()) return;
        String prev = fileBack.pop();
        if (!fileDir.isEmpty()) fileForward.push(fileDir);
        navigateFileDir(prev, false);
    }

    private void fileGoForward() {
        if (fileForward.isEmpty()) return;
        String next = fileForward.pop();
        if (!fileDir.isEmpty()) fileBack.push(fileDir);
        navigateFileDir(next, false);
    }

    boolean up() {
        if (!"Files".equals(kind) || fileDir == null || fileDir.isEmpty()) return false;
        String parent = remoteParent(fileDir, filePlatform);
        if (parent == null) return false;
        navigateFileDir(parent, true);
        return true;
    }

    private static String remoteJoin(String dir, String name, String plat) {
        if ("windows".equals(plat)) {
            String d = dir.replaceAll("[\\\\/]+$", "");
            return d.endsWith(":") ? d + "\\" + name : (d.isEmpty() ? name : d + "\\" + name);
        }
        if ("/".equals(dir)) return "/" + name;
        return dir.replaceAll("/+$", "") + "/" + name;
    }

    private static String remoteParent(String dir, String plat) {
        if ("windows".equals(plat)) {
            String t = dir.replaceAll("[\\\\/]+$", "");
            if (t.length() <= 2 && t.endsWith(":")) return null;
            int idx = Math.max(t.lastIndexOf('\\'), t.lastIndexOf('/'));
            if (idx < 0) return null;
            String p = t.substring(0, idx);
            return p.endsWith(":") ? p + "\\" : (p.isEmpty() ? null : p);
        }
        String t = dir.replaceAll("/+$", "");
        if (t.isEmpty()) return null;
        int idx = t.lastIndexOf('/');
        if (idx < 0) return null;
        return idx == 0 ? "/" : t.substring(0, idx);
    }

    private void showFileRootsDialog() {
        List<String> items = new ArrayList<>();
        items.add("主目录 (" + fileHome + ")");
        for (String r : fileRoots) items.add(r);
        app.dialog = new AlertDialog.Builder(app)
                .setTitle("快捷位置")
                .setItems(items.toArray(new String[0]), (d, which) -> {
                    String target = which == 0 ? fileHome : fileRoots.get(which - 1);
                    navigateFileDir(target, true);
                }).show();
    }

    private void promptGoToDir() {
        EditText field = new EditText(app);
        field.setSingleLine();
        field.setText(fileDir);
        app.dialog = new AlertDialog.Builder(app)
                .setTitle("前往远端目录")
                .setView(field)
                .setPositiveButton("打开", (d, i) -> {
                    String v = field.getText().toString().trim();
                    if (!v.isEmpty()) navigateFileDir(v, true);
                })
                .setNegativeButton("取消", null)
                .show();
    }

    private void promptMkdir() {
        EditText field = new EditText(app);
        field.setSingleLine();
        field.setHint("输入文件夹名称");
        app.dialog = new AlertDialog.Builder(app)
                .setTitle("新建远端文件夹")
                .setView(field)
                .setPositiveButton("创建", (d, i) -> {
                    String name = field.getText().toString().trim();
                    if (!validLeaf(name)) {
                        app.toast("名称无效");
                        return;
                    }
                    try {
                        sendFileCmd(new JSONObject().put("path", remoteJoin(fileDir, name, filePlatform)), "mkdir");
                    } catch (JSONException ignored) {}
                })
                .setNegativeButton("取消", null)
                .show();
    }

    private void showSortDialog() {
        final String[] cols = {"Name", "Size", "Kind", "Modified", "Extension", "Created"};
        final String[] labels = {"名称（自然排序）", "大小（按字节）", "类型", "修改时间", "扩展名", "创建时间"};
        String[] display = new String[cols.length];
        for (int i = 0; i < cols.length; i++) {
            String arrow = cols[i].equals(fileSortCol) ? (fileSortAsc ? " ▲" : " ▼") : "";
            display[i] = labels[i] + arrow;
        }
        app.dialog = new AlertDialog.Builder(app)
                .setTitle("整目录排序（点击同列切换升降序）")
                .setItems(display, (d, which) -> {
                    if (cols[which].equals(fileSortCol)) fileSortAsc = !fileSortAsc;
                    else {
                        fileSortCol = cols[which];
                        fileSortAsc = !("Size".equals(fileSortCol) || "Modified".equals(fileSortCol) || "Created".equals(fileSortCol));
                    }
                    toolPrefs.edit()
                            .putString("file_sort_col", fileSortCol)
                            .putBoolean("file_sort_asc", fileSortAsc)
                            .apply();
                    requestFilePage(fileDir, 0, false);
                }).show();
    }

    private void showFieldToggleDialog() {
        String[] opts = {"显示扩展名", "显示创建时间"};
        boolean[] checked = {fileShowExt, fileShowCreated};
        app.dialog = new AlertDialog.Builder(app)
                .setTitle("可选显示字段")
                .setMultiChoiceItems(opts, checked, (d, which, isChecked) -> checked[which] = isChecked)
                .setPositiveButton("确定", (d, i) -> {
                    fileShowExt = checked[0];
                    fileShowCreated = checked[1];
                    toolPrefs.edit()
                            .putBoolean("file_show_ext", fileShowExt)
                            .putBoolean("file_show_created", fileShowCreated)
                            .apply();
                    if (fileAdapter != null) fileAdapter.notifyDataSetChanged();
                })
                .setNegativeButton("取消", null)
                .show();
    }

    private void updateFileMultiBar() {
        if (fileMultiBar == null) return;
        fileMultiBar.removeAllViews();
        if (!fileMultiSelect) {
            fileMultiBar.setVisibility(View.GONE);
            return;
        }
        fileMultiBar.setVisibility(View.VISIBLE);
        int n = fileSelected.size();
        app.label(fileMultiBar, "已选 " + n + " 项  ", 13, Color.WHITE);
        app.button(fileMultiBar, "全选", () -> {
            for (JSONObject e : fileEntries) fileSelected.add(e.optString("name"));
            updateFileMultiBar();
            if (fileAdapter != null) fileAdapter.notifyDataSetChanged();
        });
        app.button(fileMultiBar, "下载选中", () -> {
            if (fileSelected.isEmpty()) return;
            enqueueSelectedDownloads();
        });
        app.button(fileMultiBar, "删除选中", () -> {
            if (fileSelected.isEmpty()) return;
            confirmDeleteFiles(new ArrayList<>(fileSelected));
        });
        app.button(fileMultiBar, "复制路径", () -> {
            StringBuilder sb = new StringBuilder();
            for (String name : fileSelected) {
                if (sb.length() > 0) sb.append('\n');
                sb.append(remoteJoin(fileDir, name, filePlatform));
            }
            copyTextToClipboard(sb.toString(), "已复制 " + fileSelected.size() + " 条路径");
        });
    }

    private void onFileRowClick(int pos) {
        if (pos < 0 || pos >= fileEntries.size()) return;
        JSONObject e = fileEntries.get(pos);
        String name = e.optString("name");
        boolean isDir = e.optBoolean("is_dir");
        if (fileMultiSelect) {
            if (!fileSelected.remove(name)) fileSelected.add(name);
            updateFileMultiBar();
            if (fileAdapter != null) fileAdapter.notifyDataSetChanged();
            return;
        }
        if (isDir) {
            navigateFileDir(remoteJoin(fileDir, name, filePlatform), true);
        } else {
            onFileRowMenu(pos);
        }
    }

    private void onFileRowMenu(int pos) {
        if (pos < 0 || pos >= fileEntries.size()) return;
        JSONObject e = fileEntries.get(pos);
        String name = e.optString("name");
        boolean isDir = e.optBoolean("is_dir");
        String fullPath = remoteJoin(fileDir, name, filePlatform);

        List<String> opts = new ArrayList<>();
        if (isDir) opts.add("进入目录");
        opts.add(isDir ? "下载整个目录" : "下载文件");
        opts.add("重命名");
        opts.add("删除");
        opts.add("复制路径");

        app.dialog = new AlertDialog.Builder(app)
                .setTitle(name)
                .setItems(opts.toArray(new String[0]), (d, which) -> {
                    String chosen = opts.get(which);
                    if ("进入目录".equals(chosen)) {
                        navigateFileDir(fullPath, true);
                    } else if (chosen.startsWith("下载")) {
                        enqueueSingleDownload(e);
                    } else if ("重命名".equals(chosen)) {
                        promptRenameFile(name);
                    } else if ("删除".equals(chosen)) {
                        confirmDeleteFiles(Collections.singletonList(name));
                    } else if ("复制路径".equals(chosen)) {
                        copyTextToClipboard(fullPath, "已复制路径");
                    }
                }).show();
    }

    private void promptRenameFile(String oldName) {
        EditText field = new EditText(app);
        field.setSingleLine();
        field.setText(oldName);
        app.dialog = new AlertDialog.Builder(app)
                .setTitle("重命名")
                .setView(field)
                .setPositiveButton("确定", (d, i) -> {
                    String next = field.getText().toString().trim();
                    if (!validLeaf(next) || next.equals(oldName)) return;
                    try {
                        sendFileCmd(new JSONObject()
                                .put("src", remoteJoin(fileDir, oldName, filePlatform))
                                .put("dst", remoteJoin(fileDir, next, filePlatform)), "rename");
                    } catch (JSONException ignored) {}
                })
                .setNegativeButton("取消", null)
                .show();
    }

    private void confirmDeleteFiles(List<String> names) {
        StringBuilder msg = new StringBuilder("将永久删除远端 " + names.size() + " 项（目录将连同内容一并删除）：\n");
        for (int i = 0; i < Math.min(names.size(), 6); i++) {
            msg.append("• ").append(names.get(i)).append('\n');
        }
        if (names.size() > 6) msg.append("… 以及其余 ").append(names.size() - 6).append(" 项");
        app.dialog = new AlertDialog.Builder(app)
                .setTitle(names.size() > 1 ? "确认批量删除？" : "确认永久删除？")
                .setMessage(msg.toString())
                .setPositiveButton("确认删除", (d, i) -> {
                    JSONArray arr = new JSONArray();
                    for (String n : names) arr.put(remoteJoin(fileDir, n, filePlatform));
                    try {
                        sendFileCmd(new JSONObject().put("paths", arr), "delete");
                    } catch (JSONException ignored) {}
                    fileSelected.clear();
                    updateFileMultiBar();
                })
                .setNegativeButton("取消", null)
                .show();
    }

    private void enqueueSingleDownload(JSONObject entry) {
        try {
            File stage = new File(ensureStagingDir(), "dl-" + System.currentTimeMillis());
            stage.mkdirs();
            JSONArray items = new JSONArray().put(new JSONObject()
                    .put("remote", remoteJoin(fileDir, entry.optString("name"), filePlatform))
                    .put("is_dir", entry.optBoolean("is_dir"))
                    .put("name", entry.optString("name"))
                    .put("size", entry.optLong("size", 0)));
            sendFileCmd(new JSONObject()
                    .put("items", items)
                    .put("local_dir", stage.getAbsolutePath())
                    .put("is_batch", entry.optBoolean("is_dir"))
                    .put("conflict", "Ask"), "download");
        } catch (Exception e) {
            app.toast("准备下载失败：" + e.getMessage());
        }
    }

    private void enqueueSelectedDownloads() {
        try {
            File stage = new File(ensureStagingDir(), "dl-" + System.currentTimeMillis());
            stage.mkdirs();
            JSONArray items = new JSONArray();
            for (JSONObject e : fileEntries) {
                if (!fileSelected.contains(e.optString("name"))) continue;
                items.put(new JSONObject()
                        .put("remote", remoteJoin(fileDir, e.optString("name"), filePlatform))
                        .put("is_dir", e.optBoolean("is_dir"))
                        .put("name", e.optString("name"))
                        .put("size", e.optLong("size", 0)));
            }
            if (items.length() == 0) return;
            sendFileCmd(new JSONObject()
                    .put("items", items)
                    .put("local_dir", stage.getAbsolutePath())
                    .put("is_batch", true)
                    .put("conflict", "Ask"), "download");
            fileMultiSelect = false;
            fileSelected.clear();
            updateFileMultiBar();
            if (fileAdapter != null) fileAdapter.notifyDataSetChanged();
        } catch (Exception e) {
            app.toast("准备下载失败：" + e.getMessage());
        }
    }

    private void renderFileQueue() {
        if (fileQueueBox == null || fileQueueHeader == null) return;
        fileQueueBox.removeAllViews();
        int running = 0, failed = 0, done = 0;
        for (JSONObject j : fileTransfers) {
            String st = j.optString("status");
            if ("running".equals(st) || "conflict".equals(st)) running++;
            else if ("failed".equals(st) || "cancelled".equals(st)) failed++;
            else if ("completed".equals(st) || "skipped".equals(st)) done++;
        }
        fileQueueHeader.setText("传输队列 · 进行中 " + running + " · 完成 " + done + " · 失败 " + failed);

        JSONObject conflictJob = null;
        for (int i = fileTransfers.size() - 1; i >= 0; i--) {
            final JSONObject j = fileTransfers.get(i);
            final long jobId = j.optLong("id");
            String st = j.optString("status");
            if ("conflict".equals(st) && conflictJob == null) conflictJob = j;

            LinearLayout row = app.row(fileQueueBox);
            String arrow = "upload".equals(j.optString("direction")) ? "↑ " : "↓ ";
            long total = j.optLong("total_bytes", 0);
            long doneBytes = j.optLong("done_bytes", 0);
            int pct = total > 0 ? (int) Math.min(100, doneBytes * 100 / total) : ("completed".equals(st) ? 100 : 0);
            double spd = j.optDouble("speed_bps", 0.0);
            String note = j.isNull("note") ? "" : j.optString("note", "");
            String err = j.isNull("error") ? "" : j.optString("error", "");

            StringBuilder info = new StringBuilder(arrow + j.optString("display_name") + "  " + pct + "%");
            if ("running".equals(st)) {
                info.append(" · ").append(formatBytes((long) spd)).append("/s");
            } else if ("completed".equals(st)) {
                info.append(" · 完成");
            } else if ("skipped".equals(st)) {
                info.append(" · 已跳过");
            } else if ("cancelled".equals(st)) {
                info.append(" · 已取消");
            } else if ("failed".equals(st)) {
                info.append(" · 失败: ").append(err);
            } else if ("conflict".equals(st)) {
                info.append(" · 重名待处理");
            }
            if (!note.isEmpty()) info.append(" (").append(note).append(")");

            TextView tv = app.label(row, info.toString(), 12, "failed".equals(st) ? 0xFFFF7B72 : Color.WHITE);
            app.grow(tv);
            if ("queued".equals(st) || "running".equals(st) || "conflict".equals(st)) {
                app.button(row, "取消", () -> {
                    try { sendFileCmd(new JSONObject().put("job_id", jobId), "cancel"); } catch (JSONException ignored) {}
                });
            } else if ("failed".equals(st) || "cancelled".equals(st)) {
                app.button(row, "重试", () -> {
                    try { sendFileCmd(new JSONObject().put("job_id", jobId), "retry"); } catch (JSONException ignored) {}
                });
            }
        }
        if (conflictJob != null && conflictJob.optLong("id") != activeConflictJobId) {
            showConflictDialog(conflictJob);
        }
    }

    private void showConflictDialog(JSONObject job) {
        final long jobId = job.optLong("id");
        activeConflictJobId = jobId;
        fileConflictApplyAll = false;
        JSONObject conf = job.optJSONObject("conflict");
        String suggested = conf == null ? "" : conf.optString("suggested_name", "");

        LinearLayout box = app.column();
        box.setPadding(app.dp(18), app.dp(8), app.dp(18), 0);
        TextView msg = new TextView(app);
        msg.setText("目标已存在：" + job.optString("display_name"));
        box.addView(msg);

        EditText saveAsEdit = new EditText(app);
        saveAsEdit.setSingleLine();
        saveAsEdit.setText(suggested);
        saveAsEdit.setHint("另存为名称");
        box.addView(saveAsEdit);

        CheckBox applyAll = new CheckBox(app);
        applyAll.setText("对本次队列后续重名项执行相同操作");
        applyAll.setOnCheckedChangeListener((b, c) -> fileConflictApplyAll = c);
        box.addView(applyAll);

        app.dialog = new AlertDialog.Builder(app)
                .setTitle("文件重名处理")
                .setView(box)
                .setCancelable(false)
                .setPositiveButton("覆盖", (d, i) -> {
                    if (fileConflictApplyAll) {
                        app.dialog = new AlertDialog.Builder(app)
                                .setTitle("确认全部覆盖？")
                                .setMessage("即将覆盖当前及后续所有重名文件，原有内容将被替换。")
                                .setPositiveButton("确认覆盖", (d2, i2) -> sendConflictDecision(jobId, "Overwrite", "", true))
                                .setNegativeButton("返回", (d2, i2) -> {
                                    activeConflictJobId = -1;
                                    showConflictDialog(job);
                                }).show();
                    } else {
                        sendConflictDecision(jobId, "Overwrite", "", false);
                    }
                })
                .setNeutralButton("另存为", (d, i) -> sendConflictDecision(jobId, "SaveAs", saveAsEdit.getText().toString().trim(), fileConflictApplyAll))
                .setNegativeButton("跳过", (d, i) -> sendConflictDecision(jobId, "Skip", "", fileConflictApplyAll))
                .show();
    }

    private void sendConflictDecision(long jobId, String decision, String saveAs, boolean applyAll) {
        activeConflictJobId = -1;
        try {
            sendFileCmd(new JSONObject()
                    .put("job_id", jobId)
                    .put("decision", decision)
                    .put("save_as", saveAs)
                    .put("apply_all", applyAll), "conflict");
        } catch (JSONException ignored) {}
    }

    private final class FileAdapter extends BaseAdapter {
        @Override public int getCount() { return fileEntries.size(); }
        @Override public Object getItem(int i) { return fileEntries.get(i); }
        @Override public long getItemId(int i) { return i; }

        @Override
        public View getView(int pos, View convert, ViewGroup parent) {
            LinearLayout row = convert instanceof LinearLayout ? (LinearLayout) convert : new LinearLayout(app);
            row.removeAllViews();
            row.setOrientation(LinearLayout.HORIZONTAL);
            row.setGravity(Gravity.CENTER_VERTICAL);
            row.setPadding(app.dp(8), app.dp(8), app.dp(8), app.dp(8));

            JSONObject e = fileEntries.get(pos);
            String name = e.optString("name");
            boolean isDir = e.optBoolean("is_dir");
            boolean isLink = e.optBoolean("is_symlink");
            boolean sel = fileSelected.contains(name);
            row.setBackgroundColor(sel ? 0xFF1F3B5E : (pos % 2 == 1 ? 0xFF171D24 : 0xFF11161C));

            FileIcon.Category cat = FileIcon.classify(isDir, name);
            ImageView icon = new ImageView(app);
            icon.setImageDrawable(new FileIcon(cat, isLink, app.dp(24)));
            LinearLayout.LayoutParams ilp = new LinearLayout.LayoutParams(app.dp(26), app.dp(26));
            ilp.rightMargin = app.dp(10);
            row.addView(icon, ilp);

            LinearLayout col = app.column();
            TextView title = new TextView(app);
            title.setText(name);
            title.setTextColor(Color.WHITE);
            title.setTextSize(14.5f);
            title.setSingleLine();
            col.addView(title);

            String sizeStr = e.isNull("size") ? "—" : formatBytes(e.optLong("size"));
            String kindStr = isLink ? cat.label + " (链接)" : cat.label;
            String modStr = e.isNull("modified") ? "—" : TIME_FMT.format(new Date(e.optLong("modified") * 1000L));
            StringBuilder sub = new StringBuilder(sizeStr + " · " + kindStr + " · " + modStr);
            if (fileShowExt) {
                String ext = FileIcon.extensionOf(name, isDir);
                sub.append(" · 扩展名:").append(ext.isEmpty() ? "—" : ext);
            }
            if (fileShowCreated) {
                String crStr = e.isNull("created") ? "—" : TIME_FMT.format(new Date(e.optLong("created") * 1000L));
                sub.append(" · 创建:").append(crStr);
            }
            TextView meta = new TextView(app);
            meta.setText(sub.toString());
            meta.setTextColor(0xFF9AA8B8);
            meta.setTextSize(11.5f);
            meta.setSingleLine();
            col.addView(meta);
            row.addView(col, new LinearLayout.LayoutParams(0, -2, 1));
            return row;
        }
    }

    private void startPicker(Intent intent, int reqCode) {
        picking = true;
        try {
            app.startActivityForResult(intent, reqCode);
        } catch (ActivityNotFoundException e) {
            picking = false;
            app.toast("未找到系统文件选择器");
        }
    }

    void picked(int request, int result, Intent data) {
        if (!picking || (request != REQ_UPLOAD_FILES && request != REQ_SAVE_FILE
                && request != REQ_UPLOAD_TREE && request != REQ_SAVE_TREE)) {
            return;
        }
        picking = false;
        if (result != Activity.RESULT_OK || data == null) {
            singleDownloadToSave = null;
            return;
        }
        final int gen = generation;
        if (request == REQ_UPLOAD_FILES) {
            List<Uri> uris = new ArrayList<>();
            if (data.getClipData() != null) {
                ClipData cd = data.getClipData();
                for (int i = 0; i < cd.getItemCount(); i++) {
                    Uri u = cd.getItemAt(i).getUri();
                    if (u != null) uris.add(u);
                }
            } else if (data.getData() != null) {
                uris.add(data.getData());
            }
            if (uris.isEmpty()) return;
            status.setText("正在准备 " + uris.size() + " 个上传文件…");
            IO.execute(() -> stageAndEnqueueFiles(gen, uris));
        } else if (request == REQ_UPLOAD_TREE) {
            Uri treeUri = data.getData();
            if (treeUri == null) return;
            status.setText("正在扫描所选本地目录…");
            IO.execute(() -> stageAndEnqueueTree(gen, treeUri));
        } else if (request == REQ_SAVE_FILE) {
            Uri destUri = data.getData();
            JSONObject item = singleDownloadToSave;
            singleDownloadToSave = null;
            if (destUri == null || item == null) return;
            IO.execute(() -> writeSingleDownloadToUri(gen, item, destUri));
        } else if (request == REQ_SAVE_TREE) {
            Uri treeUri = data.getData();
            if (treeUri == null) return;
            savedDownloadTreeUri = treeUri;
            flushPendingDownloadsToTree(gen);
        }
    }

    private void stageAndEnqueueFiles(int gen, List<Uri> uris) {
        try {
            File stageDir = new File(ensureStagingDir(), "up-" + System.currentTimeMillis());
            stageDir.mkdirs();
            ContentResolver cr = app.getContentResolver();
            JSONArray items = new JSONArray();
            for (Uri uri : uris) {
                String name = queryDisplayName(cr, uri);
                if (!validLeaf(name)) continue;
                File local = new File(stageDir, UUID.randomUUID().toString() + "-" + name);
                try (InputStream in = cr.openInputStream(uri); OutputStream out = new FileOutputStream(local)) {
                    streamCopy(in, out);
                }
                items.put(new JSONObject()
                        .put("local", local.getAbsolutePath())
                        .put("remote", remoteJoin(fileDir, name, filePlatform))
                        .put("name", name));
            }
            if (items.length() == 0) return;
            app.runOnUiThread(() -> {
                if (gen != generation) return;
                try {
                    sendFileCmd(new JSONObject()
                            .put("mkdirs", new JSONArray())
                            .put("items", items)
                            .put("conflict", "Ask"), "upload");
                } catch (JSONException ignored) {}
            });
        } catch (Exception e) {
            app.runOnUiThread(() -> { if (gen == generation) app.toast("准备上传失败：" + e.getMessage()); });
        }
    }

    private void stageAndEnqueueTree(int gen, Uri treeUri) {
        try {
            File stageDir = new File(ensureStagingDir(), "uptree-" + System.currentTimeMillis());
            stageDir.mkdirs();
            ContentResolver cr = app.getContentResolver();
            String rootDocId = DocumentsContract.getTreeDocumentId(treeUri);
            Uri rootDocUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, rootDocId);
            String rootName = queryDisplayName(cr, rootDocUri);
            if (!validLeaf(rootName)) rootName = "folder";

            JSONArray mkdirs = new JSONArray();
            JSONArray items = new JSONArray();
            String remoteRoot = remoteJoin(fileDir, rootName, filePlatform);
            mkdirs.put(remoteRoot);

            Deque<String[]> stack = new ArrayDeque<>();
            stack.push(new String[]{rootDocId, remoteRoot, rootName});
            while (!stack.isEmpty()) {
                String[] cur = stack.pop();
                Uri childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, cur[0]);
                try (Cursor c = cr.query(childrenUri, new String[]{
                        DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                        DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                        DocumentsContract.Document.COLUMN_MIME_TYPE
                }, null, null, null)) {
                    if (c == null) continue;
                    while (c.moveToNext()) {
                        String childId = c.getString(0);
                        String name = c.getString(1);
                        String mime = c.getString(2);
                        if (!validLeaf(name)) continue;
                        String rPath = remoteJoin(cur[1], name, filePlatform);
                        String display = cur[2] + "/" + name;
                        if (DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
                            mkdirs.put(rPath);
                            stack.push(new String[]{childId, rPath, display});
                        } else {
                            Uri docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, childId);
                            File local = new File(stageDir, UUID.randomUUID().toString());
                            try (InputStream in = cr.openInputStream(docUri); OutputStream out = new FileOutputStream(local)) {
                                streamCopy(in, out);
                            }
                            items.put(new JSONObject()
                                    .put("local", local.getAbsolutePath())
                                    .put("remote", rPath)
                                    .put("name", display));
                        }
                    }
                }
            }
            app.runOnUiThread(() -> {
                if (gen != generation) return;
                try {
                    sendFileCmd(new JSONObject()
                            .put("mkdirs", mkdirs)
                            .put("items", items)
                            .put("conflict", "Ask"), "upload");
                } catch (JSONException ignored) {}
            });
        } catch (Exception e) {
            app.runOnUiThread(() -> { if (gen == generation) app.toast("上传目录失败：" + e.getMessage()); });
        }
    }

    private void handleDownloadReady(JSONObject info) {
        if (info.optBoolean("is_batch")) {
            pendingDownloadsToSave.add(info);
            if (savedDownloadTreeUri != null) {
                flushPendingDownloadsToTree(generation);
            } else if (!picking) {
                app.toast("请选择手机上的保存目录");
                startPicker(new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), REQ_SAVE_TREE);
            }
        } else {
            singleDownloadToSave = info;
            Intent save = new Intent(Intent.ACTION_CREATE_DOCUMENT);
            save.addCategory(Intent.CATEGORY_OPENABLE);
            save.setType("*/*");
            save.putExtra(Intent.EXTRA_TITLE, info.optString("display_name", "download"));
            startPicker(save, REQ_SAVE_FILE);
        }
    }

    private void writeSingleDownloadToUri(int gen, JSONObject item, Uri destUri) {
        File src = new File(item.optString("local_path"));
        try (InputStream in = new FileInputStream(src);
             OutputStream out = app.getContentResolver().openOutputStream(destUri, "wt")) {
            streamCopy(in, out);
            src.delete();
            app.runOnUiThread(() -> {
                if (gen == generation) app.toast("已保存：" + item.optString("display_name"));
            });
        } catch (Exception e) {
            app.runOnUiThread(() -> {
                if (gen == generation) app.toast("保存失败：" + e.getMessage());
            });
        }
    }

    private void flushPendingDownloadsToTree(int gen) {
        final Uri treeUri = savedDownloadTreeUri;
        if (treeUri == null || pendingDownloadsToSave.isEmpty()) return;
        final List<JSONObject> batch = new ArrayList<>(pendingDownloadsToSave);
        pendingDownloadsToSave.clear();
        IO.execute(() -> {
            ContentResolver cr = app.getContentResolver();
            int saved = 0;
            for (JSONObject item : batch) {
                File src = new File(item.optString("local_path"));
                if (!src.isFile()) continue;
                try {
                    String rel = item.optString("rel_path", item.optString("display_name"));
                    String[] segs = rel.split("[/\\\\]");
                    Uri parentUri = DocumentsContract.buildDocumentUriUsingTree(
                            treeUri, DocumentsContract.getTreeDocumentId(treeUri));
                    for (int i = 0; i < segs.length - 1; i++) {
                        if (segs[i].isEmpty()) continue;
                        parentUri = findOrCreateSubdir(cr, treeUri, parentUri, segs[i]);
                    }
                    String leaf = segs[segs.length - 1];
                    Uri fileUri = DocumentsContract.createDocument(cr, parentUri, "application/octet-stream", leaf);
                    if (fileUri != null) {
                        try (InputStream in = new FileInputStream(src);
                             OutputStream out = cr.openOutputStream(fileUri, "wt")) {
                            streamCopy(in, out);
                        }
                        saved++;
                    }
                    src.delete();
                } catch (Exception ignored) {}
            }
            final int count = saved;
            app.runOnUiThread(() -> {
                if (gen == generation) app.toast("已保存到所选目录（" + count + " 个文件）");
            });
        });
    }

    private static Uri findOrCreateSubdir(ContentResolver cr, Uri treeUri, Uri parentDocUri, String name) throws Exception {
        String parentId = DocumentsContract.getDocumentId(parentDocUri);
        Uri childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentId);
        try (Cursor c = cr.query(childrenUri, new String[]{
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                DocumentsContract.Document.COLUMN_MIME_TYPE
        }, null, null, null)) {
            if (c != null) {
                while (c.moveToNext()) {
                    if (name.equals(c.getString(1)) && DocumentsContract.Document.MIME_TYPE_DIR.equals(c.getString(2))) {
                        return DocumentsContract.buildDocumentUriUsingTree(treeUri, c.getString(0));
                    }
                }
            }
        }
        return DocumentsContract.createDocument(cr, parentDocUri, DocumentsContract.Document.MIME_TYPE_DIR, name);
    }

    private static String queryDisplayName(ContentResolver cr, Uri uri) {
        try (Cursor c = cr.query(uri, new String[]{OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst()) return c.getString(0);
        } catch (Exception ignored) {}
        return "file";
    }

    private static void streamCopy(InputStream in, OutputStream out) throws IOException {
        if (in == null || out == null) throw new IOException("无法打开文件流");
        byte[] buf = new byte[128 * 1024];
        int n;
        while ((n = in.read(buf)) != -1) out.write(buf, 0, n);
        out.flush();
    }

    private static boolean validLeaf(String name) {
        return name != null && !name.isEmpty() && !".".equals(name) && !"..".equals(name)
                && name.indexOf('/') < 0 && name.indexOf('\\') < 0 && name.indexOf(0) < 0;
    }

    // =========================================================================
    // 3. TCP FORWARD PORT MAPPING v2 + FOREGROUND SERVICE
    // =========================================================================

    private void buildPortForwardUi() {
        loadPortPresets();
        TunnelService.onStopRequested = () -> app.runOnUiThread(() -> {
            if ("Tcp".equals(kind)) app.restart();
        });

        app.label(page, "主控端本地监听 (127.0.0.1) → 被控端可访问目标", 14, Color.WHITE);
        portPolicyView = app.label(page, "仅监听本机回环地址，不支持公网监听、反向映射、UDP 或 SOCKS。断线立即关闭监听，不静默恢复。", 12, Main.MUTED);

        LinearLayout bar = app.row(page);
        app.primary(app.button(bar, "+ 新建预设", () -> showPortPresetDialog(null)));
        app.button(bar, "停止全部", this::stopAllPortRules);

        ScrollView scroll = new ScrollView(app);
        portListBox = app.column();
        scroll.addView(portListBox);
        page.addView(scroll, new LinearLayout.LayoutParams(-1, 0, 1));
        renderPortRules();
    }

    private String presetsKey() {
        return "port_presets_" + peerId;
    }

    private void loadPortPresets() {
        portPresets.clear();
        String raw = toolPrefs.getString(presetsKey(), "[]");
        try {
            JSONArray arr = new JSONArray(raw);
            for (int i = 0; i < arr.length(); i++) {
                JSONObject o = arr.optJSONObject(i);
                if (o != null) portPresets.add(o);
            }
        } catch (JSONException ignored) {}
    }

    private void savePortPresets() {
        JSONArray arr = new JSONArray();
        for (JSONObject o : portPresets) arr.put(o);
        toolPrefs.edit().putString(presetsKey(), arr.toString()).apply();
    }

    private void showPortPresetDialog(JSONObject existing) {
        LinearLayout form = app.column();
        form.setPadding(app.dp(18), app.dp(8), app.dp(18), 0);

        EditText nameEt = new EditText(app);
        nameEt.setSingleLine();
        nameEt.setHint("名称（如：测试 HTTP 服务）");
        if (existing != null) nameEt.setText(existing.optString("name"));
        form.addView(nameEt);

        EditText localEt = new EditText(app);
        localEt.setSingleLine();
        localEt.setInputType(InputType.TYPE_CLASS_NUMBER);
        localEt.setHint("主控端本地端口（留空或 0 自动分配）");
        if (existing != null && existing.optInt("local_port", 0) > 0) {
            localEt.setText(String.valueOf(existing.optInt("local_port")));
        }
        form.addView(localEt);

        EditText hostEt = new EditText(app);
        hostEt.setSingleLine();
        hostEt.setHint("被控端目标主机（默认 127.0.0.1）");
        hostEt.setText(existing != null ? existing.optString("remote_host", "127.0.0.1") : "127.0.0.1");
        form.addView(hostEt);

        EditText rportEt = new EditText(app);
        rportEt.setSingleLine();
        rportEt.setInputType(InputType.TYPE_CLASS_NUMBER);
        rportEt.setHint("被控端目标端口（1–65535）");
        if (existing != null && existing.optInt("remote_port", 0) > 0) {
            rportEt.setText(String.valueOf(existing.optInt("remote_port")));
        }
        form.addView(rportEt);

        app.dialog = new AlertDialog.Builder(app)
                .setTitle(existing == null ? "新建 TCP 映射预设" : "编辑预设")
                .setView(form)
                .setPositiveButton("保存", (d, i) -> savePresetFromForm(existing, nameEt, localEt, hostEt, rportEt, false))
                .setNeutralButton("保存并启动", (d, i) -> savePresetFromForm(existing, nameEt, localEt, hostEt, rportEt, true))
                .setNegativeButton("取消", null)
                .show();
    }

    private void savePresetFromForm(
            JSONObject existing, EditText nameEt, EditText localEt, EditText hostEt, EditText rportEt, boolean autoStart) {
        int localPort = 0;
        String ls = localEt.getText().toString().trim();
        if (!ls.isEmpty()) {
            try { localPort = Integer.parseInt(ls); } catch (NumberFormatException e) { app.toast("本地端口无效"); return; }
            if (localPort < 0 || localPort > 65535) { app.toast("本地端口须为 0–65535"); return; }
        }
        String rhost = hostEt.getText().toString().trim();
        if (rhost.isEmpty()) rhost = "127.0.0.1";
        int rport;
        try { rport = Integer.parseInt(rportEt.getText().toString().trim()); }
        catch (NumberFormatException e) { app.toast("目标端口须为 1–65535"); return; }
        if (rport < 1 || rport > 65535) { app.toast("目标端口须为 1–65535"); return; }

        String name = nameEt.getText().toString().trim();
        if (name.isEmpty()) name = "TCP " + rhost + ":" + rport;

        try {
            String id = existing != null ? existing.optString("id") : UUID.randomUUID().toString().substring(0, 12);
            JSONObject p = new JSONObject()
                    .put("id", id)
                    .put("name", name)
                    .put("local_port", localPort)
                    .put("remote_host", rhost)
                    .put("remote_port", rport);
            if (existing != null) {
                for (int i = 0; i < portPresets.size(); i++) {
                    if (id.equals(portPresets.get(i).optString("id"))) {
                        portPresets.set(i, p);
                        break;
                    }
                }
            } else {
                portPresets.add(p);
            }
            savePortPresets();
            renderPortRules();
            if (autoStart) startPortRule(p);
        } catch (JSONException ignored) {}
    }

    private void startPortRule(JSONObject preset) {
        if (!portReady || portDisconnected) {
            app.toast("端口映射会话未就绪或已断开");
            return;
        }
        try {
            app.sendTool(new JSONObject()
                    .put("op", "start")
                    .put("rule_id", preset.optString("id"))
                    .put("name", preset.optString("name"))
                    .put("local_port", preset.optInt("local_port", 0))
                    .put("remote_host", preset.optString("remote_host", "127.0.0.1"))
                    .put("remote_port", preset.optInt("remote_port", 0))
                    .toString());
        } catch (JSONException ignored) {}
    }

    private void stopPortRule(String id) {
        try {
            app.sendTool(new JSONObject().put("op", "stop").put("rule_id", id).toString());
        } catch (JSONException ignored) {}
    }

    private void stopAllPortRules() {
        for (JSONObject p : portPresets) {
            String id = p.optString("id");
            JSONObject st = portStates.get(id);
            if (st != null && ("running".equals(st.optString("status")) || "authorizing".equals(st.optString("status")))) {
                stopPortRule(id);
            }
        }
    }

    private void syncTunnelForegroundService() {
        int runningCount = 0;
        String firstDesc = "";
        for (JSONObject p : portPresets) {
            JSONObject st = portStates.get(p.optString("id"));
            if (st != null && "running".equals(st.optString("status"))) {
                runningCount++;
                if (firstDesc.isEmpty()) {
                    firstDesc = "127.0.0.1:" + st.optInt("effective_port")
                            + " → " + p.optString("remote_host") + ":" + p.optInt("remote_port");
                }
            }
        }
        if (runningCount > 0 && !portDisconnected) {
            String summary = runningCount == 1 ? firstDesc : firstDesc + " 等共 " + runningCount + " 条映射";
            TunnelService.update(app, summary);
        } else {
            TunnelService.stop(app);
        }
    }

    private static String portErrorLabel(String kind) {
        if ("local_port_in_use".equals(kind)) return "本地端口占用";
        if ("remote_refused".equals(kind)) return "远端拒绝连接";
        if ("remote_timeout".equals(kind)) return "连接超时";
        if ("policy_denied".equals(kind)) return "策略或授权拒绝";
        if ("disconnected".equals(kind)) return "连接已断开";
        return "转发错误";
    }

    private void renderPortRules() {
        if (portListBox == null) return;
        portListBox.removeAllViews();
        if (portPresets.isEmpty()) {
            app.label(portListBox, "暂无预设。点击「+ 新建预设」配置本地端口与被控端目标。", 13, Main.MUTED);
            return;
        }
        for (final JSONObject preset : portPresets) {
            final String id = preset.optString("id");
            final JSONObject st = portStates.get(id);
            String stateStr = st == null ? "stopped" : st.optString("status", "stopped");
            boolean running = "running".equals(stateStr);
            boolean auth = "authorizing".equals(stateStr);
            int effPort = st == null ? 0 : st.optInt("effective_port", 0);

            LinearLayout card = app.column();
            card.setBackground(app.shape(running ? 0xFF142B22 : 0xFF1B222C, 10));
            card.setPadding(app.dp(12), app.dp(10), app.dp(12), app.dp(10));
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(-1, -2);
            lp.bottomMargin = app.dp(8);
            portListBox.addView(card, lp);

            LinearLayout hdr = app.row(card);
            String badge = running ? "● 运行中"
                    : auth ? "◌ 等待确认…"
                    : "error".equals(stateStr) ? "● " + portErrorLabel(st.optString("error_kind"))
                    : "disconnected".equals(stateStr) ? "○ 已断线释放"
                    : "○ 已停止";
            int badgeColor = running ? 0xFF56D364 : ("error".equals(stateStr) ? 0xFFFF7B72 : 0xFF9AA8B8);
            app.grow(app.label(hdr, preset.optString("name"), 15, Color.WHITE));
            app.label(hdr, badge, 13, badgeColor);

            String localDisp = running && effPort > 0
                    ? "127.0.0.1:" + effPort
                    : (preset.optInt("local_port", 0) == 0 ? "127.0.0.1:自动" : "127.0.0.1:" + preset.optInt("local_port"));
            String targetDisp = preset.optString("remote_host") + ":" + preset.optInt("remote_port");
            app.label(card, localDisp + "  →  " + targetDisp, 14, 0xFF88C0FF);

            if (st != null) {
                long act = st.optLong("active_conns", 0);
                long tot = st.optLong("total_conns", 0);
                long tx = st.optLong("bytes_tx", 0);
                long rx = st.optLong("bytes_rx", 0);
                app.label(card, "生效端口:" + (effPort > 0 ? effPort : "—")
                        + " · 连接 " + act + "/" + tot
                        + " · ↑" + formatBytes(tx) + " ↓" + formatBytes(rx), 12, Main.MUTED);

                if ("error".equals(stateStr) && !st.isNull("error_msg")) {
                    app.label(card, "[" + portErrorLabel(st.optString("error_kind")) + "] " + st.optString("error_msg"), 12, 0xFFFF7B72);
                }
                if (!st.isNull("conn_error_msg")) {
                    app.label(card, "最近连接错误 [" + portErrorLabel(st.optString("conn_error_kind")) + "]：" + st.optString("conn_error_msg"), 12, 0xFFFF7B72);
                }
            }

            LinearLayout btns = hstrip(card);
            if (running || auth) {
                app.button(btns, "停止", () -> stopPortRule(id));
                if (running && effPort > 0) {
                    final String addr = "127.0.0.1:" + effPort;
                    app.button(btns, "复制地址", () -> copyTextToClipboard(addr, "已复制 " + addr));
                    app.button(btns, "浏览器打开", () -> {
                        try {
                            app.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("http://" + addr)));
                        } catch (Exception e) {
                            app.toast("无法打开浏览器");
                        }
                    });
                }
            } else {
                app.primary(app.button(btns, "启动", () -> startPortRule(preset)));
                app.button(btns, "编辑", () -> showPortPresetDialog(preset));
                app.button(btns, "删除", () -> {
                    portPresets.remove(preset);
                    portStates.remove(id);
                    savePortPresets();
                    renderPortRules();
                });
            }
        }
    }

    // =========================================================================
    // EVENT DISPATCH FROM RUST
    // =========================================================================

    boolean update(String s) throws JSONException {
        if (s.startsWith("path ")) {
            status.setText(s.substring(5) + ("Benchmark".equals(kind) ? " · 正在测速" : " · 已连接，等待电脑响应"));
            return true;
        }
        // --- Terminal v2 events ---
        if (s.startsWith("termReady ") && "Terminal".equals(kind)) {
            JSONObject w = new JSONObject(s.substring(10));
            defaultTermShell = w.optString("default_shell", "");
            termShells.clear();
            JSONArray arr = w.optJSONArray("shells");
            if (arr != null) {
                for (int i = 0; i < arr.length(); i++) termShells.add(arr.getJSONObject(i));
            }
            status.setText("已连接 · " + w.optString("platform", ""));
            refreshTermTabStrip();
            return true;
        }
        if (s.startsWith("termIncompatible ") && "Terminal".equals(kind)) {
            termDisconnected = true;
            retainedNotice = true;
            if (termView != null) termView.setInteractive(false);
            status.setTextColor(0xFFFF7B72);
            status.setText(s.substring(17));
            return true;
        }
        if (s.startsWith("termDisconnected ") && "Terminal".equals(kind)) {
            termDisconnected = true;
            retainedNotice = true;
            if (termView != null) termView.setInteractive(false);
            status.setTextColor(0xFFFFB86C);
            status.setText(s.substring(17));
            refreshTermTabStrip();
            return true;
        }
        if (s.startsWith("termTab ") && "Terminal".equals(kind)) {
            JSONObject t = new JSONObject(s.substring(8));
            long tid = t.getLong("id");
            String st = t.optString("status");
            if ("closed".equals(st)) {
                for (int i = 0; i < termTabs.size(); i++) {
                    if (termTabs.get(i).id == tid) { termTabs.remove(i); break; }
                }
                refreshTermTabStrip();
                return true;
            }
            TermTabInfo found = null;
            for (TermTabInfo info : termTabs) {
                if (info.id == tid) { found = info; break; }
            }
            if (found == null) {
                found = new TermTabInfo();
                found.id = tid;
                termTabs.add(found);
                activeTermTab = tid;
            }
            found.title = t.optString("title", "Shell");
            found.status = st;
            found.error = t.optString("error", "");
            found.exitCode = t.optInt("exit_code", 0);
            found.rows = t.optInt("rows", 28);
            found.cols = t.optInt("cols", 64);
            if (tid == activeTermTab && termView != null) {
                termView.setInteractive(!termDisconnected && "running".equals(st));
                if ("running".equals(st)) termView.resetSizeTracking();
                else if ("exited".equals(st)) status.setText("终端进程已退出（退出码 " + found.exitCode + "）");
                else if ("disconnected".equals(st) && !found.error.isEmpty()) status.setText("断线：" + found.error);
            }
            refreshTermTabStrip();
            return true;
        }

        // --- Files v2 events ---
        if (s.startsWith("fileReady ") && "Files".equals(kind)) {
            JSONObject info = new JSONObject(s.substring(10));
            filePlatform = info.optString("platform", "unix");
            fileHome = info.optString("home", "/");
            fileRoots.clear();
            JSONArray r = info.optJSONArray("roots");
            if (r != null) {
                for (int i = 0; i < r.length(); i++) fileRoots.add(r.getString(i));
            }
            status.setText("已连接 · " + filePlatform);
            return true;
        }
        if (s.startsWith("fileIncompatible ") && "Files".equals(kind)) {
            retainedNotice = true;
            status.setTextColor(0xFFFF7B72);
            status.setText(s.substring(17));
            return true;
        }
        if (s.startsWith("fileDisconnected ") && "Files".equals(kind)) {
            retainedNotice = true;
            status.setTextColor(0xFFFFB86C);
            status.setText(s.substring(17));
            return true;
        }
        if (s.startsWith("filePage ") && "Files".equals(kind)) {
            JSONObject pageObj = new JSONObject(s.substring(9));
            fileDir = pageObj.optString("dir", fileDir);
            fileTotal = pageObj.optInt("total", 0);
            fileHasMore = pageObj.optBoolean("has_more", false);
            boolean append = pageObj.optBoolean("append", false);
            if (!append) fileEntries.clear();
            JSONArray arr = pageObj.optJSONArray("entries");
            if (arr != null) {
                for (int i = 0; i < arr.length(); i++) fileEntries.add(arr.getJSONObject(i));
            }
            if (filePathView != null) filePathView.setText(fileDir);
            status.setText("共 " + fileTotal + " 项（已加载 " + fileEntries.size() + " 项） · 排序:" + fileSortCol + (fileSortAsc ? " ▲" : " ▼"));
            if (fileLoadMoreBtn != null) {
                fileLoadMoreBtn.setVisibility(fileHasMore ? View.VISIBLE : View.GONE);
                fileLoadMoreBtn.setText("加载更多 (" + fileEntries.size() + " / " + fileTotal + ")");
            }
            if (fileAdapter != null) fileAdapter.notifyDataSetChanged();
            return true;
        }
        if (s.startsWith("fileTransfers ") && "Files".equals(kind)) {
            JSONArray arr = new JSONArray(s.substring(14));
            fileTransfers.clear();
            for (int i = 0; i < arr.length(); i++) fileTransfers.add(arr.getJSONObject(i));
            renderFileQueue();
            return true;
        }
        if (s.startsWith("fileDownloadReady ") && "Files".equals(kind)) {
            handleDownloadReady(new JSONObject(s.substring(18)));
            return true;
        }
        if (s.startsWith("fileNotice ") && "Files".equals(kind)) {
            app.toast(s.substring(11));
            requestFilePage(fileDir, 0, false);
            return true;
        }
        if (s.startsWith("fileError ") && "Files".equals(kind)) {
            status.setText("操作失败 · " + s.substring(10));
            app.toast(s.substring(10));
            return true;
        }

        // --- Port Mapping v2 events ---
        if (s.startsWith("portReady ") && "Tcp".equals(kind)) {
            JSONObject w = new JSONObject(s.substring(10));
            portReady = true;
            status.setText("已连接 · " + w.optString("platform", ""));
            if (portPolicyView != null && w.has("policy_summary")) {
                portPolicyView.setText(w.optString("policy_summary") + " · 切后台由前台服务保活，断线立即释放本地端口。");
            }
            renderPortRules();
            return true;
        }
        if (s.startsWith("portIncompatible ") && "Tcp".equals(kind)) {
            portDisconnected = true;
            retainedNotice = true;
            status.setTextColor(0xFFFF7B72);
            status.setText(s.substring(17));
            return true;
        }
        if (s.startsWith("portDisconnected ") && "Tcp".equals(kind)) {
            portDisconnected = true;
            retainedNotice = true;
            TunnelService.stop(app);
            status.setTextColor(0xFFFFB86C);
            status.setText(s.substring(17));
            renderPortRules();
            return true;
        }
        if (s.startsWith("portState ") && "Tcp".equals(kind)) {
            JSONArray arr = new JSONArray(s.substring(10));
            for (int i = 0; i < arr.length(); i++) {
                JSONObject o = arr.getJSONObject(i);
                portStates.put(o.optString("id"), o);
            }
            syncTunnelForegroundService();
            renderPortRules();
            return true;
        }
        return false;
    }

    private static String formatBytes(long bytes) {
        if (bytes < 0) return "—";
        if (bytes < 1024) return bytes + " B";
        double v = bytes;
        String[] units = {"B", "KB", "MB", "GB", "TB"};
        int idx = 0;
        while (v >= 1024.0 && idx + 1 < units.length) {
            v /= 1024.0;
            idx++;
        }
        return String.format(Locale.US, v >= 100 ? "%.0f %s" : (v >= 10 ? "%.1f %s" : "%.2f %s"), v, units[idx]);
    }
}
