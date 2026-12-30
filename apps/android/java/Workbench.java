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

    private String filePlatform = "unix";
    private String fileHome = "/";
    private final List<String> fileRoots = new ArrayList<>();
    private JSONArray fileLocations = new JSONArray();
    private String fileDir = "";
    private long fileRequest;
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
    private ListView fileQueueBox;
    private int runningJobs, failedJobs, doneJobs;
    private final Map<Long,Integer> transferIndex = new HashMap<>();
    private TextView fileQueueHeader;
    private final List<JSONObject> fileTransfers = new ArrayList<>();
    private long activeConflictJobId = -1;
    private boolean fileConflictApplyAll = false;
    private File stagingRoot;
    private final List<JSONObject> pendingDownloadsToSave = new ArrayList<>();
    private final Deque<JSONObject> singleDownloadQueue = new ArrayDeque<>();
    private JSONObject singleDownloadToSave = null;
    private Uri savedDownloadTreeUri = null;

    private boolean portReady = false;
    private boolean portDisconnected = false;
    private TextView portPolicyView;
    private LinearLayout portListBox;
    private final List<JSONObject> portPresets = new ArrayList<>();
    private final Map<String, JSONObject> portStates = new HashMap<>();
    private String lastPortRenderKey = "";

    Workbench(Main a, FrameLayout root) {
        app = a;
        toolPrefs = a.getSharedPreferences("gdesk_tools", Context.MODE_PRIVATE);
        page = a.column();
        page.setPadding(a.dp(16), a.dp(8), a.dp(16), a.dp(12));
        page.setBackgroundColor(Main.PAPER);
        page.setVisibility(View.GONE);
        root.addView(page);
        final File cacheDir = a.getCacheDir();
        IO.execute(() -> cleanStaleStaging(cacheDir));
    }

    private static void cleanStaleStaging(File cacheDir) {
        if (cacheDir == null || !cacheDir.isDirectory()) return;
        File[] items = cacheDir.listFiles();
        if (items == null) return;
        long cutoff = System.currentTimeMillis() - 2L * 3600_000L;
        for (File f : items) {
            if (f.getName().startsWith("gdesk-xfer-") && f.lastModified() < cutoff) {
                deleteRecursively(f);
            }
        }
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

        termTabs.clear();
        termShells.clear();
        activeTermTab = 0;
        termDisconnected = false;
        termView = null;
        termTabStrip = null;
        ctrlToggleBtn = null;

        fileEntries.clear();
        fileSelected.clear();
        fileTransfers.clear();
        fileBack.clear();
        fileForward.clear();
        pendingDownloadsToSave.clear();
        singleDownloadQueue.clear();
        singleDownloadToSave = null;
        savedDownloadTreeUri = null;
        fileRequest++;
        fileDir = "";
        transferIndex.clear();
        activeConflictJobId = -1;
        fileMultiSelect = false;
        fileListView = null;
        fileAdapter = null;
        fileQueueBox = null;

        portReady = false;
        portDisconnected = false;
        portPresets.clear();
        portStates.clear();
        lastPortRenderKey = "";
        portListBox = null;
        portPolicyView = null;

        page.setVisibility(View.GONE);
        page.setKeepScreenOn(false);
        page.removeAllViews();
        status = null;
    }

    private void cleanupStaging() {
        final File old = stagingRoot;
        stagingRoot = null;
        if (old != null) {
            IO.execute(() -> deleteRecursively(old));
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
        String title = tool.equals("Files") ? "文件管理"
                : tool.equals("Terminal") ? "远程终端"
                : tool.equals("Tcp") ? "端口映射"
                : "上传测速";
        TextView heading = app.label(top, title, 22, Main.TEXT);
        heading.setTypeface(Typeface.DEFAULT_BOLD);
        app.grow(heading);
        toolButton(top, "断开", app::restart).setContentDescription("断开与 " + name + " 的连接");
        TextView peerName = app.label(page, name, 14, Main.TEXT);
        peerName.setSingleLine();
        peerName.setEllipsize(android.text.TextUtils.TruncateAt.END);
        status = app.label(page, "正在建立连接…", 13, Main.SUB);

        if (tool.equals("Terminal")) buildTerminalUi();
        else if (tool.equals("Files")) buildFilesUi();
        else if (tool.equals("Tcp")) buildPortForwardUi();
        else {
            page.addView(new ProgressBar(app));
            app.label(page, "上传测试 · 4 MiB", 16, Main.SUB);
        }
    }

    private final int ACTION_BG = Main.ACCENT_BG;
    private final int ACTION_TEXT = Main.ACCENT_TEXT;
    private final int DANGER = Main.DANGER;

    private Button toolButton(LinearLayout parent, String text, Runnable action) {
        Button b = app.button(parent, text, action);
        app.style(b, ACTION_BG, 13);
        b.setTextColor(ACTION_TEXT);
        b.setTextSize(14);
        b.setPadding(app.dp(10), 0, app.dp(10), 0);
        return b;
    }

    private Button primaryButton(LinearLayout parent, String text, Runnable action) {
        Button b = toolButton(parent, text, action);
        app.style(b, Main.PRIMARY, 13);
        b.setTextColor(Color.WHITE);
        return b;
    }

    private void styleCtrl(boolean selected) {
        app.style(ctrlToggleBtn, selected ? Main.PRIMARY : ACTION_BG, 13);
        ctrlToggleBtn.setTextColor(selected ? Color.WHITE : ACTION_TEXT);
        ctrlToggleBtn.setSelected(selected);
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

    private void buildTerminalUi() {
        termTabStrip = hstrip(page);
        refreshTermTabStrip();

        termView = new TerminalView(app, new TerminalView.Listener() {
            @Override
            public void onInputBytes(byte[] bytes) {
                if (termDisconnected || activeTermTab == 0 || bytes == null || bytes.length == 0) return;
                sendTermInput(bytes);
                if (ctrlToggleBtn != null && !termView.isCtrlLatched()) {
                    styleCtrl(false);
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
                app.dialog=AppLibrary.choices(app,"终端操作","",opts,-1,false,which->{
                            if (which == 0) copyTextToClipboard(tappedLine, "已复制当前行");
                            else if (which == 1) copyTextToClipboard(visibleText, "已复制当前屏内容");
                            else if (which == 2) pasteClipboardToTerminal();
                            else if (which == 3) sendTermInput(new byte[]{0x03});
                            else if (which == 4) sendTermInput(new byte[]{0x0C});
                        },null);
            }
        });
        page.addView(termView, new LinearLayout.LayoutParams(-1, 0, 1));

        LinearLayout keys = hstrip(page);
        ctrlToggleBtn = toolButton(keys, "Ctrl", () -> {
            if (termView == null) return;
            boolean next = !termView.isCtrlLatched();
            termView.setCtrlLatched(next);
            styleCtrl(next);
        });
        toolButton(keys, "Ctrl+C", () -> sendTermInput(new byte[]{0x03}));
        toolButton(keys, "Esc", () -> sendTermInput(new byte[]{0x1B}));
        toolButton(keys, "Tab", () -> sendTermInput(new byte[]{'\t'}));
        toolButton(keys, "↑", () -> sendArrow('A')).setContentDescription("向上键");
        toolButton(keys, "↓", () -> sendArrow('B')).setContentDescription("向下键");
        toolButton(keys, "←", () -> sendArrow('D')).setContentDescription("向左键");
        toolButton(keys, "→", () -> sendArrow('C')).setContentDescription("向右键");
        toolButton(keys, "Home", () -> sendTermInput("\033[H".getBytes(StandardCharsets.US_ASCII)));
        toolButton(keys, "End", () -> sendTermInput("\033[F".getBytes(StandardCharsets.US_ASCII)));
        toolButton(keys, "粘贴", this::pasteClipboardToTerminal);
        toolButton(keys, "A-", () -> { if (termView != null) termView.adjustFontSp(-1f); }).setContentDescription("缩小终端字体");
        toolButton(keys, "A+", () -> { if (termView != null) termView.adjustFontSp(1f); }).setContentDescription("放大终端字体");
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
            chip.setBackground(app.shape(sel ? ACTION_BG : Main.SURFACE, 13));
            chip.setPadding(app.dp(10), 0, app.dp(4), 0);
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(-2, -2);
            lp.rightMargin = app.dp(6);
            termTabStrip.addView(chip, lp);

            TextView tv = new TextView(app);
            tv.setText(dot + (i + 1) + ": " + t.title);
            tv.setTextColor(sel ? ACTION_TEXT : Main.TEXT);
            tv.setTextSize(14);
            tv.setSelected(sel);
            tv.setContentDescription("终端标签 " + (i + 1) + "：" + t.title + "，" +
                    ("running".equals(t.status) ? "运行中" : "connecting".equals(t.status) ? "连接中" : "未运行") +
                    (sel ? "，当前" : ""));
            tv.setGravity(Gravity.CENTER_VERTICAL);
            tv.setMinHeight(app.dp(48));
            tv.setSingleLine();
            tv.setMaxWidth(app.dp(176));
            tv.setEllipsize(android.text.TextUtils.TruncateAt.END);
            tv.setOnClickListener(v -> switchTermTab(t.id));
            chip.addView(tv);

            TextView closeBtn = new TextView(app);
            closeBtn.setText("×");
            closeBtn.setContentDescription("关闭终端标签：" + t.title);
            closeBtn.setGravity(Gravity.CENTER);
            closeBtn.setMinWidth(app.dp(48));
            closeBtn.setMinHeight(app.dp(48));
            closeBtn.setTextColor(Main.SUB);
            closeBtn.setTextSize(15);
            closeBtn.setOnClickListener(v -> closeTermTab(t.id));
            chip.addView(closeBtn);
        }
        if (!termDisconnected) {
            toolButton(termTabStrip, "+ 新建", this::promptNewTermTab).setContentDescription("新建终端，选择远端 Shell");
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
        app.dialog=AppLibrary.choices(app,"新建终端","选择远端 Shell",labels,-1,false,
                which->openTermTab(termShells.get(which).optString("id")),null);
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

    private void buildFilesUi() {
        fileSortCol = toolPrefs.getString("file_sort_col", "Name");
        fileSortAsc = toolPrefs.getBoolean("file_sort_asc", true);
        fileShowExt = toolPrefs.getBoolean("file_show_ext", false);
        fileShowCreated = toolPrefs.getBoolean("file_show_created", false);

        LinearLayout nav = hstrip(page);
        Button home = toolButton(nav, "", () -> {
            if (!fileHome.isEmpty() && !fileHome.equals(fileDir)) navigateFileDir(fileHome, true);
        });
        android.graphics.drawable.Drawable homeIcon = new android.graphics.drawable.Drawable() {
            private final android.graphics.Paint paint = new android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG);
            private final android.graphics.Path path = new android.graphics.Path();
            {
                path.moveTo(1, 8); path.lineTo(8, 2); path.lineTo(15, 8);
                path.moveTo(3.5f, 6.5f); path.lineTo(3.5f, 14);
                path.lineTo(12.5f, 14); path.lineTo(12.5f, 6.5f);
            }
            @Override public void draw(android.graphics.Canvas canvas) {
                int save = canvas.save();
                canvas.translate(getBounds().left, getBounds().top);
                canvas.scale(getBounds().width() / 16f, getBounds().height() / 16f);
                paint.setColor(ACTION_TEXT);
                paint.setStrokeWidth(1.4f);
                paint.setStyle(android.graphics.Paint.Style.STROKE);
                paint.setStrokeJoin(android.graphics.Paint.Join.ROUND);
                canvas.drawPath(path, paint);
                canvas.restoreToCount(save);
            }
            @Override public void setAlpha(int alpha) {}
            @Override public void setColorFilter(android.graphics.ColorFilter filter) {}
            @Override public int getOpacity() { return android.graphics.PixelFormat.TRANSLUCENT; }
        };
        homeIcon.setBounds(0, 0, app.dp(16), app.dp(16));
        home.setMinWidth(app.dp(38));
        home.setMinimumWidth(app.dp(38));
        home.setCompoundDrawables(homeIcon, null, null, null);
        home.setContentDescription("返回远端用户目录");
        toolButton(nav, "←", this::fileGoBack).setContentDescription("返回上一个目录");
        toolButton(nav, "→", this::fileGoForward).setContentDescription("前往下一个目录");
        toolButton(nav, "↑", this::up).setContentDescription("返回上级目录");
        toolButton(nav, "⟳", () -> requestFilePage(fileDir, 0, false)).setContentDescription("刷新目录");
        toolButton(nav, "更多", () -> showFileMenu(
                new String[]{"常用位置", "前往目录", "排序方式", "显示字段", "上传文件夹"},
                new Runnable[]{this::showFileRootsDialog, this::promptGoToDir,
                        this::showSortDialog, this::showFieldToggleDialog,
                        () -> startPicker(new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), REQ_UPLOAD_TREE)}));

        LinearLayout ops = hstrip(page);
        primaryButton(ops, "上传文件", () -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            i.addCategory(Intent.CATEGORY_OPENABLE);
            i.setType("*/*");
            i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            startPicker(i, REQ_UPLOAD_FILES);
        });
        toolButton(ops, "新建文件夹", this::promptMkdir);
        toolButton(ops, "多选", () -> {
            fileMultiSelect = !fileMultiSelect;
            if (!fileMultiSelect) fileSelected.clear();
            updateFileMultiBar();
            if (fileAdapter != null) fileAdapter.notifyDataSetChanged();
        });

        fileMultiBar = hstrip(page);
        fileMultiBar.setVisibility(View.GONE);

        LinearLayout pathCard = app.lightCard(page);
        pathCard.setPadding(app.dp(12), app.dp(2), app.dp(12), app.dp(2));
        filePathView = app.label(pathCard, "正在读取远端目录…", 13, Main.TEXT);
        filePathView.setTextIsSelectable(true);
        filePathView.setMaxLines(2);
        filePathView.setEllipsize(android.text.TextUtils.TruncateAt.END);

        fileListView = new ListView(app);
        fileListView.setBackground(app.shape(Main.SURFACE, 16));
        fileListView.setClipToOutline(true);
        fileListView.setDivider(new android.graphics.drawable.ColorDrawable(Main.PAPER));
        fileListView.setDividerHeight(app.dp(1));
        fileAdapter = new FileAdapter();
        fileListView.setAdapter(fileAdapter);
        fileListView.setOnItemClickListener((p, v, pos, id) -> onFileRowClick(pos));
        fileListView.setOnItemLongClickListener((p, v, pos, id) -> {
            onFileRowMenu(pos);
            return true;
        });
        page.addView(fileListView, new LinearLayout.LayoutParams(-1, 0, 1));

        fileLoadMoreBtn = toolButton(page, "加载更多", () -> requestFilePage(fileDir, fileEntries.size(), true));
        fileLoadMoreBtn.setVisibility(View.GONE);

        LinearLayout qHdrRow = app.row(page);
        fileQueueHeader = app.label(qHdrRow, "传输队列 · 暂无任务", 14, Main.TEXT);
        fileQueueHeader.setTypeface(Typeface.DEFAULT_BOLD);
        app.grow(fileQueueHeader);
        toolButton(qHdrRow, "清除已完成", () -> sendFileCmd(new JSONObject(), "clear_finished"));

        fileQueueBox = new ListView(app);
        fileQueueBox.setAdapter(new TransferAdapter());
        fileQueueBox.setBackground(app.shape(Main.SURFACE, 16));
        fileQueueBox.setClipToOutline(true);
        page.addView(fileQueueBox, new LinearLayout.LayoutParams(-1, app.dp(116)));
        fileQueueBox.setVisibility(View.GONE);
    }

    private void showFileMenu(String[] labels, Runnable[] actions) {
        app.dialog=AppLibrary.choices(app,"文件操作","",labels,-1,false,i->actions[i].run(),null);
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
                    .put("request", ++fileRequest)
                    .put("dir", targetDir)
                    .put("column", fileSortCol)
                    .put("ascending", fileSortAsc)
                    .put("offset", offset)
                    .put("limit", 200)
                    .put("append", append);
            app.sendTool(req.toString());
            fileLoadMoreBtn.setEnabled(false);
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
        AppLibrary.Sheet sheet=new AppLibrary.Sheet(app,"快捷位置","",false);
        java.util.LinkedHashMap<String,String> common=new java.util.LinkedHashMap<>(),volumes=new java.util.LinkedHashMap<>();
        java.util.HashSet<String> seen=new java.util.HashSet<>();
        for(int i=0;i<fileLocations.length();i++){
            JSONObject location=fileLocations.optJSONObject(i);
            if(location==null)continue;
            String path=location.optString("path"),label=location.optString("label");
            if(path.isEmpty() || label.isEmpty() || !seen.add(path))continue;
            (location.optBoolean("volume")?volumes:common).put(path,label);
        }
        // Legacy hosts provide only home/roots; never invent redirected paths.
        if(!fileHome.isEmpty() && seen.add(fileHome))common.put(fileHome,"主目录");
        for(String root:fileRoots)if(!root.isEmpty() && seen.add(root))volumes.put(root,root);
        if(!common.isEmpty())app.label(sheet.body,"常用位置",13,sheet.sub);
        common.forEach((path,label)->fileLocationRow(sheet,path,label,false));
        if(!volumes.isEmpty())app.label(sheet.body,"磁盘",13,sheet.sub);
        volumes.forEach((path,label)->fileLocationRow(sheet,path,label,true));
        app.lightButton(sheet.shell,"完成",sheet.dialog::dismiss);
        app.dialog=sheet.dialog;sheet.show(null);
    }

    private void fileLocationRow(AppLibrary.Sheet sheet,String path,String label,boolean volume) {
        LinearLayout row=sheet.entry(label,fileDir.equals(path)?"":path,()->{
            sheet.dialog.dismiss();navigateFileDir(path,true);
        });
        TextView icon=new TextView(app);icon.setGravity(Gravity.CENTER);
        Symbol glyph=new Symbol(volume?Symbol.Kind.DISPLAY:Symbol.Kind.FOLDER,app.dp(20));
        glyph.setColorFilter(new PorterDuffColorFilter(sheet.ink,PorterDuff.Mode.SRC_IN));
        icon.setCompoundDrawables(glyph,null,null,null);
        row.addView(icon,0,new LinearLayout.LayoutParams(app.dp(28),app.dp(44)));
        if(fileDir.equals(path)){TextView checked=new TextView(app);checked.setText("✓");checked.setTextColor(sheet.ink);row.addView(checked);}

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
        app.dialog=AppLibrary.choices(app,"整目录排序","再次选择当前字段可切换升降序",display,
                Arrays.asList(cols).indexOf(fileSortCol),false,which->{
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
                },null);
    }

    private void showFieldToggleDialog() {
        String[] opts = {"显示扩展名", "显示创建时间"};
        boolean[] checked = {fileShowExt, fileShowCreated};
        app.dialog=AppLibrary.checklist(app,"可选显示字段",opts,checked,values->{
            fileShowExt=values[0];
            fileShowCreated=values[1];
            toolPrefs.edit()
                    .putBoolean("file_show_ext",fileShowExt)
                    .putBoolean("file_show_created",fileShowCreated)
                    .apply();
            if(fileAdapter!=null)fileAdapter.notifyDataSetChanged();
        });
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
        app.label(fileMultiBar, "已选 " + n + " 项", 13, Main.TEXT);
        toolButton(fileMultiBar, "全选", () -> {
            for (JSONObject e : fileEntries) fileSelected.add(e.optString("name"));
            updateFileMultiBar();
            if (fileAdapter != null) fileAdapter.notifyDataSetChanged();
        });
        toolButton(fileMultiBar, "下载选中", () -> {
            if (fileSelected.isEmpty()) return;
            enqueueSelectedDownloads();
        });
        toolButton(fileMultiBar, "删除选中", () -> {
            if (fileSelected.isEmpty()) return;
            confirmDeleteFiles(fileDir, new ArrayList<>(fileSelected));
        });
        toolButton(fileMultiBar, "复制路径", () -> {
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
        final String fileDirAtOpen = fileDir;
        String fullPath = remoteJoin(fileDirAtOpen, name, filePlatform);

        List<String> opts = new ArrayList<>();
        if (isDir) opts.add("进入目录");
        opts.add(isDir ? "下载整个目录" : "下载文件");
        opts.add("重命名");
        opts.add("删除");
        opts.add("复制路径");

        app.dialog=AppLibrary.choices(app,name,isDir?"远端文件夹":"远端文件",
                opts.toArray(new String[0]),-1,false,which->{
                    String chosen = opts.get(which);
                    if ("进入目录".equals(chosen)) {
                        navigateFileDir(fullPath, true);
                    } else if (chosen.startsWith("下载")) {
                        enqueueSingleDownload(e, fullPath);
                    } else if ("重命名".equals(chosen)) {
                        promptRenameFile(fileDirAtOpen, name);
                    } else if ("删除".equals(chosen)) {
                        confirmDeleteFiles(fileDirAtOpen, Collections.singletonList(name));
                    } else if ("复制路径".equals(chosen)) {
                        copyTextToClipboard(fullPath, "已复制路径");
                    }
                },null);
    }

    private void promptRenameFile(String dir, String oldName) {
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
                                .put("src", remoteJoin(dir, oldName, filePlatform))
                                .put("dst", remoteJoin(dir, next, filePlatform)), "rename");
                    } catch (JSONException ignored) {}
                })
                .setNegativeButton("取消", null)
                .show();
    }

    private void confirmDeleteFiles(String dir, List<String> names) {
        final JSONArray paths = new JSONArray();
        for (String name : names) paths.put(remoteJoin(dir, name, filePlatform));
        StringBuilder msg = new StringBuilder("将永久删除远端 " + names.size() + " 项（目录将连同内容一并删除）：\n");
        for (int i = 0; i < Math.min(names.size(), 6); i++) {
            msg.append("• ").append(paths.optString(i)).append('\n');
        }
        if (names.size() > 6) msg.append("… 以及其余 ").append(names.size() - 6).append(" 项");
        app.dialog = new AlertDialog.Builder(app)
                .setTitle(names.size() > 1 ? "确认批量删除？" : "确认永久删除？")
                .setMessage(msg.toString())
                .setPositiveButton("确认删除", (d, i) -> {
                    try {
                        sendFileCmd(new JSONObject().put("paths", paths), "delete");
                    } catch (JSONException ignored) {}
                    fileSelected.clear();
                    updateFileMultiBar();
                })
                .setNegativeButton("取消", null)
                .show();
    }

    private void enqueueSingleDownload(JSONObject entry, String fullPath) {
        try {
            File stage = new File(ensureStagingDir(), "dl-" + System.currentTimeMillis());
            stage.mkdirs();
            JSONArray items = new JSONArray().put(new JSONObject()
                    .put("remote", fullPath)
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
        fileQueueBox.setVisibility(fileTransfers.isEmpty() ? View.GONE : View.VISIBLE);
        ((TransferAdapter) fileQueueBox.getAdapter()).notifyDataSetChanged();
        updateQueueHeader();
    }

    private void countStatus(String status, int delta) {
        switch (status) {
            case "queued": case "running": case "conflict": runningJobs += delta; break;
            case "failed": failedJobs += delta; break;
            case "completed": case "skipped": doneJobs += delta; break;
        }
    }

    private void updateQueueHeader() {
        fileQueueHeader.setText(fileTransfers.isEmpty() ? "传输队列 · 暂无任务"
                : "传输队列 · 进行中 " + runningJobs + " · 完成 " + doneJobs + " · 失败 " + failedJobs);
    }

    private final class TransferAdapter extends BaseAdapter {
        public int getCount() { return fileTransfers.size(); }
        public JSONObject getItem(int pos) { return fileTransfers.get(getCount() - 1 - pos); }
        public long getItemId(int pos) { return getItem(pos).optLong("id"); }
        public boolean hasStableIds() { return true; }

        public View getView(int pos, View recycled, ViewGroup parent) {
            LinearLayout row = (LinearLayout) recycled;
            if (row == null) {
                row = new LinearLayout(app);
                row.setGravity(Gravity.CENTER_VERTICAL);
                app.grow(app.label(row, "", 12, Main.TEXT));
                toolButton(row, "取消", () -> {});
            }
            bind(row, getItem(pos));
            return row;
        }

        void bind(LinearLayout row, JSONObject j) {
            final long jobId = j.optLong("id");
            String st = j.optString("status");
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

            TextView tv = (TextView) row.getChildAt(0);
            tv.setText(info);
            tv.setTextColor("failed".equals(st) ? DANGER : Main.TEXT);
            Button action = (Button) row.getChildAt(1);
            boolean cancel = "queued".equals(st) || "running".equals(st) || "conflict".equals(st);
            boolean retry = "failed".equals(st) || "cancelled".equals(st);
            action.setVisibility(cancel || retry ? View.VISIBLE : View.GONE);
            action.setText(cancel ? "取消" : "重试");
            action.setOnClickListener(v -> {
                try { sendFileCmd(new JSONObject().put("job_id", jobId), cancel ? "cancel" : "retry"); }
                catch (JSONException ignored) {}
            });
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
        saveAsEdit.setVisibility(View.GONE);
        CheckBox customName = new CheckBox(app);
        customName.setText("自定义副本名称");
        customName.setOnCheckedChangeListener((button, checked) -> {
            saveAsEdit.setVisibility(checked ? View.VISIBLE : View.GONE);
            if (!checked) saveAsEdit.setText(suggested);
        });
        box.addView(customName);
        box.addView(saveAsEdit);

        CheckBox applyAll = new CheckBox(app);
        applyAll.setText("应用到本批次其余重名文件");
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
                                .setMessage("即将覆盖本批次剩余重名文件，原有内容将被替换。")
                                .setPositiveButton("确认覆盖", (d2, i2) -> sendConflictDecision(jobId, "Overwrite", "", true))
                                .setNegativeButton("返回", (d2, i2) -> {
                                    activeConflictJobId = -1;
                                    showConflictDialog(job);
                                }).show();
                    } else {
                        sendConflictDecision(jobId, "Overwrite", "", false);
                    }
                })
                .setNeutralButton("保留两份", (d, i) -> sendConflictDecision(jobId, "SaveAs", saveAsEdit.getText().toString().trim(), fileConflictApplyAll))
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

    private static final class FileRowHolder {
        final ImageView icon;
        final TextView title;
        final TextView meta;
        FileRowHolder(ImageView icon, TextView title, TextView meta) {
            this.icon = icon;
            this.title = title;
            this.meta = meta;
        }
    }

    private final class FileAdapter extends BaseAdapter {
        @Override public int getCount() { return fileEntries.size(); }
        @Override public Object getItem(int i) { return fileEntries.get(i); }
        @Override public long getItemId(int i) { return i; }

        @Override
        public View getView(int pos, View convert, ViewGroup parent) {
            LinearLayout row;
            FileRowHolder holder;
            if (convert instanceof LinearLayout && convert.getTag() instanceof FileRowHolder) {
                row = (LinearLayout) convert;
                holder = (FileRowHolder) convert.getTag();
            } else {
                row = new LinearLayout(app);
                row.setOrientation(LinearLayout.HORIZONTAL);
                row.setGravity(Gravity.CENTER_VERTICAL);
                row.setPadding(app.dp(8), app.dp(8), app.dp(8), app.dp(8));

                ImageView icon = new ImageView(app);
                LinearLayout.LayoutParams ilp = new LinearLayout.LayoutParams(app.dp(26), app.dp(26));
                ilp.setMarginEnd(app.dp(10));
                row.addView(icon, ilp);

                LinearLayout col = app.column();
                TextView title = new TextView(app);
                title.setTextColor(Main.TEXT);
                title.setTextSize(14.5f);
                title.setSingleLine();
                title.setEllipsize(android.text.TextUtils.TruncateAt.END);
                col.addView(title);

                TextView meta = new TextView(app);
                meta.setTextColor(Main.SUB);
                meta.setTextSize(11.5f);
                meta.setMaxLines(2);
                meta.setEllipsize(android.text.TextUtils.TruncateAt.END);
                col.addView(meta);
                row.addView(col, new LinearLayout.LayoutParams(0, -2, 1));

                holder = new FileRowHolder(icon, title, meta);
                row.setTag(holder);
            }

            JSONObject e = fileEntries.get(pos);
            String name = e.optString("name");
            boolean isDir = e.optBoolean("is_dir");
            boolean isLink = e.optBoolean("is_symlink");
            boolean sel = fileSelected.contains(name);
            row.setBackgroundColor(sel ? ACTION_BG : Main.SURFACE);

            FileIcon.Category cat = FileIcon.classify(isDir, name);
            holder.icon.setImageDrawable(new FileIcon(cat, isLink, app.dp(24)));
            holder.title.setText(name);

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
            holder.meta.setText(sub.toString());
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
            if (request == REQ_SAVE_FILE) {
                singleDownloadToSave = null;
                launchNextSingleDownload();
            }
            return;
        }
        final int gen = generation;
        final String targetDir = fileDir;
        final String targetPlatform = filePlatform;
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
            IO.execute(() -> stageAndEnqueueFiles(gen, uris, targetDir, targetPlatform));
        } else if (request == REQ_UPLOAD_TREE) {
            Uri treeUri = data.getData();
            if (treeUri == null) return;
            status.setText("正在扫描所选本地目录…");
            IO.execute(() -> stageAndEnqueueTree(gen, treeUri, targetDir, targetPlatform));
        } else if (request == REQ_SAVE_FILE) {
            Uri destUri = data.getData();
            JSONObject item = singleDownloadToSave;
            singleDownloadToSave = null;
            if (destUri != null && item != null) {
                IO.execute(() -> writeSingleDownloadToUri(gen, item, destUri));
            }
            launchNextSingleDownload();
        } else if (request == REQ_SAVE_TREE) {
            Uri treeUri = data.getData();
            if (treeUri == null) return;
            savedDownloadTreeUri = treeUri;
            flushPendingDownloadsToTree(gen);
        }
    }

    private void stageAndEnqueueFiles(int gen, List<Uri> uris, String targetDir, String targetPlatform) {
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
                        .put("remote", remoteJoin(targetDir, name, targetPlatform))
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

    private void stageAndEnqueueTree(int gen, Uri treeUri, String targetDir, String targetPlatform) {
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
            String remoteRoot = remoteJoin(targetDir, rootName, targetPlatform);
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
                        String rPath = remoteJoin(cur[1], name, targetPlatform);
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
            singleDownloadQueue.addLast(info);
            launchNextSingleDownload();
        }
    }

    private void launchNextSingleDownload() {
        if (picking || singleDownloadToSave != null || singleDownloadQueue.isEmpty()) return;
        JSONObject info = singleDownloadQueue.pollFirst();
        if (info == null) return;
        singleDownloadToSave = info;
        Intent save = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        save.addCategory(Intent.CATEGORY_OPENABLE);
        save.setType("*/*");
        save.putExtra(Intent.EXTRA_TITLE, info.optString("display_name", "download"));
        startPicker(save, REQ_SAVE_FILE);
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
                    List<String> clean = new ArrayList<>();
                    boolean safe = true;
                    for (String seg : segs) {
                        if (seg.isEmpty()) continue;
                        if (!validLeaf(seg)) { safe = false; break; }
                        clean.add(seg);
                    }
                    if (!safe || clean.isEmpty()) {
                        src.delete();
                        continue;
                    }
                    Uri parentUri = DocumentsContract.buildDocumentUriUsingTree(
                            treeUri, DocumentsContract.getTreeDocumentId(treeUri));
                    for (int i = 0; i < clean.size() - 1; i++) {
                        parentUri = findOrCreateSubdir(cr, treeUri, parentUri, clean.get(i));
                    }
                    String leaf = clean.get(clean.size() - 1);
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

    private void buildPortForwardUi() {
        loadPortPresets();
        TunnelService.onStopRequested = () -> app.runOnUiThread(() -> {
            if ("Tcp".equals(kind)) app.restart();
        });

        LinearLayout description = app.lightCard(page);
        app.label(description, "本机端口 → 远端可访问的服务", 15, Main.TEXT).setTypeface(Typeface.DEFAULT_BOLD);
        portPolicyView = app.label(description, "仅限本机访问，断开连接后自动停止。", 13, Main.SUB);

        LinearLayout bar = hstrip(page);
        primaryButton(bar, "新建预设", () -> showPortPresetDialog(null));
        toolButton(bar, "停止全部", this::stopAllPortRules);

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

        TextView routePreview = app.label(form, "", 14, Main.SUB);
        Runnable refreshRoute = () -> {
            String local = localEt.getText().toString().trim();
            String host = hostEt.getText().toString().trim();
            String remote = rportEt.getText().toString().trim();
            routePreview.setText("监听 127.0.0.1:" + (local.isEmpty() || "0".equals(local) ? "自动" : local)
                    + " → 目标 " + portAddress(host.isEmpty() ? "127.0.0.1" : host, remote.isEmpty() ? "待填写" : remote));
        };
        android.text.TextWatcher routeWatcher = new android.text.TextWatcher() {
            public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
            public void onTextChanged(CharSequence s, int start, int before, int count) { refreshRoute.run(); }
            public void afterTextChanged(android.text.Editable s) {}
        };
        localEt.addTextChangedListener(routeWatcher);
        hostEt.addTextChangedListener(routeWatcher);
        rportEt.addTextChangedListener(routeWatcher);
        refreshRoute.run();

        if (existing == null) {
            LinearLayout presets = hstrip(form);
            toolButton(presets, "macOS 屏幕共享", () -> {
                nameEt.setText("macOS 屏幕共享 (VNC)");
                localEt.setText("15900");
                hostEt.setText("127.0.0.1");
                rportEt.setText("5900");
            });
        }

        app.dialog = new AlertDialog.Builder(app)
                .setTitle(existing == null ? "新建 TCP 映射预设" : "编辑预设")
                .setView(form)
                .setPositiveButton("保存", (d, i) -> savePresetFromForm(existing, nameEt, localEt, hostEt, rportEt, false))
                .setNeutralButton("保存并启动", (d, i) -> savePresetFromForm(existing, nameEt, localEt, hostEt, rportEt, true))
                .setNegativeButton("取消", null)
                .show();
    }

    private static String portAddress(String host,String port) {
        return (host.contains(":") && !host.startsWith("[") ? "[" + host + "]" : host) + ":" + port;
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
        StringBuilder keyBuilder = new StringBuilder();
        keyBuilder.append(portReady).append('|').append(portDisconnected).append('|');
        for (JSONObject p : portPresets) {
            String pid = p.optString("id");
            keyBuilder.append(p.toString()).append('=');
            JSONObject st = portStates.get(pid);
            if (st != null) keyBuilder.append(st.toString());
            keyBuilder.append(';');
        }
        String renderKey = keyBuilder.toString();
        if (renderKey.equals(lastPortRenderKey)) return;
        lastPortRenderKey = renderKey;
        portListBox.removeAllViews();
        if (portPresets.isEmpty()) {
            app.label(portListBox, "暂无预设。点击「+ 新建预设」配置本地端口与被控端目标。", 13, Main.SUB);
            return;
        }
        for (final JSONObject preset : portPresets) {
            final String id = preset.optString("id");
            final JSONObject st = portStates.get(id);
            String stateStr = st == null ? "stopped" : st.optString("status", "stopped");
            boolean running = "running".equals(stateStr);
            boolean auth = "authorizing".equals(stateStr);
            int effPort = st == null ? 0 : st.optInt("effective_port", 0);

            LinearLayout card = app.lightCard(portListBox);

            LinearLayout hdr = app.row(card);
            String badge = running ? (effPort > 0 ? "● 运行中" : "◌ 等待监听地址")
                    : auth ? "◌ 等待确认…"
                    : "error".equals(stateStr) ? "● " + portErrorLabel(st.optString("error_kind"))
                    : "disconnected".equals(stateStr) ? "○ 已断线释放"
                    : "○ 已停止";
            int badgeColor = running && effPort > 0 ? Main.HOME_GREEN : ("error".equals(stateStr) ? DANGER : Main.SUB);
            TextView name = app.label(hdr, preset.optString("name"), 15, Main.TEXT);
            name.setTypeface(Typeface.DEFAULT_BOLD);
            app.grow(name);
            TextView badgeView = app.label(hdr, badge, 13, badgeColor);
            badgeView.setMaxWidth(app.dp(136));

            String localDisp = running && effPort > 0
                    ? "127.0.0.1:" + effPort
                    : (preset.optInt("local_port", 0) == 0 ? "127.0.0.1:自动" : "127.0.0.1:" + preset.optInt("local_port"));
            String targetDisp = portAddress(preset.optString("remote_host"),String.valueOf(preset.optInt("remote_port")));
            app.label(card, localDisp + "  →  " + targetDisp, 14, ACTION_TEXT);

            if (st != null) {
                long act = st.optLong("active_conns", 0);
                long tot = st.optLong("total_conns", 0);
                long tx = st.optLong("bytes_tx", 0);
                long rx = st.optLong("bytes_rx", 0);
                app.label(card, "连接 " + act + "/" + tot
                        + " · ↑" + formatBytes(tx) + " ↓" + formatBytes(rx), 12, Main.SUB);

                if ("error".equals(stateStr) && !st.isNull("error_msg")) {
                    app.label(card, "[" + portErrorLabel(st.optString("error_kind")) + "] " + st.optString("error_msg"), 12, DANGER);
                }
                if (!st.isNull("conn_error_msg")) {
                    app.label(card, "最近连接错误 [" + portErrorLabel(st.optString("conn_error_kind")) + "]：" + st.optString("conn_error_msg"), 12, DANGER);
                }
            }

            LinearLayout btns = hstrip(card);
            if (running || auth) {
                toolButton(btns, "停止", () -> stopPortRule(id)).setContentDescription("停止 " + preset.optString("name"));
                if (running && effPort > 0) {
                    final String addr = "127.0.0.1:" + effPort;
                    toolButton(btns, "复制地址", () -> copyTextToClipboard(addr, "已复制 " + addr));
                    if (isWebPort(preset.optString("name"), preset.optInt("remote_port", 0))) {
                        toolButton(btns, "浏览器打开", () -> {
                            try {
                                String scheme = preset.optInt("remote_port", 0) == 443 ? "https://" : "http://";
                                app.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(scheme + addr)));
                            } catch (Exception e) {
                                app.toast("无法打开浏览器");
                            }
                        });
                    }
                }
            } else {
                Button start=primaryButton(btns, "启动", () -> startPortRule(preset));
                start.setEnabled(portReady && !portDisconnected);
                start.setContentDescription("启动 " + preset.optString("name"));
                toolButton(btns, "编辑", () -> showPortPresetDialog(preset));
                toolButton(btns, "删除", () -> {
                    app.dialog = new AlertDialog.Builder(app)
                            .setTitle("删除映射预设？")
                            .setMessage("确认删除「" + preset.optString("name") + "」？")
                            .setPositiveButton("删除", (d, i) -> {
                                portPresets.remove(preset);
                                portStates.remove(id);
                                savePortPresets();
                                renderPortRules();
                            })
                            .setNegativeButton("取消", null)
                            .show();
                });
            }
        }
    }

    boolean update(String s) throws JSONException {
        if (s.startsWith("path ")) {
            status.setText(s.substring(5) + ("Benchmark".equals(kind) ? " · 正在测速" : " · 已连接，等待电脑响应"));
            return true;
        }
        if (s.startsWith("termReady ") && "Terminal".equals(kind)) {
            JSONObject w = new JSONObject(s.substring(10));
            defaultTermShell = w.optString("default_shell", "");
            termShells.clear();
            JSONArray arr = w.optJSONArray("shells");
            if (arr != null) {
                for (int i = 0; i < arr.length(); i++) termShells.add(arr.getJSONObject(i));
            }
            status.setText("已连接 · " + platformLabel(w.optString("platform", "")));
            refreshTermTabStrip();
            return true;
        }
        if (s.startsWith("termNotice ") && "Terminal".equals(kind)) {
            app.toast(s.substring("termNotice ".length()));
            return true;
        }
        if (s.startsWith("termIncompatible ") && "Terminal".equals(kind)) {
            termDisconnected = true;
            retainedNotice = true;
            if (termView != null) termView.setInteractive(false);
            status.setTextColor(DANGER);
            status.setText(s.substring(17));
            return true;
        }
        if (s.startsWith("termDisconnected ") && "Terminal".equals(kind)) {
            termDisconnected = true;
            retainedNotice = true;
            if (termView != null) termView.setInteractive(false);
            status.setTextColor(DANGER);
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

        if (s.startsWith("fileReady ") && "Files".equals(kind)) {
            JSONObject info = new JSONObject(s.substring(10));
            filePlatform = info.optString("platform", "unix");
            fileHome = info.optString("home", "/");
            fileRoots.clear();
            fileLocations=info.optJSONArray("locations");
            if(fileLocations==null)fileLocations=new JSONArray();
            JSONArray r = info.optJSONArray("roots");
            if (r != null) {
                for (int i = 0; i < r.length(); i++) fileRoots.add(r.getString(i));
            }
            status.setText("已连接 · " + platformLabel(filePlatform));
            requestFilePage(fileHome, 0, false);
            return true;
        }
        if (s.startsWith("fileIncompatible ") && "Files".equals(kind)) {
            retainedNotice = true;
            status.setTextColor(DANGER);
            status.setText(s.substring(17));
            return true;
        }
        if (s.startsWith("fileDisconnected ") && "Files".equals(kind)) {
            retainedNotice = true;
            status.setTextColor(DANGER);
            status.setText(s.substring(17));
            return true;
        }
        if (s.startsWith("fileListError ") && "Files".equals(kind)) {
            String[] parts = s.split(" ", 3);
            if (parts.length == 3 && Long.toString(fileRequest).equals(parts[1])) {
                fileLoadMoreBtn.setEnabled(true);
                status.setText("加载失败 · " + parts[2]);
            }
            return true;
        }
        if (s.startsWith("filePage ") && "Files".equals(kind)) {
            JSONObject pageObj = new JSONObject(s.substring(9));
            if (pageObj.optLong("request", -1) != fileRequest) return true;
            fileLoadMoreBtn.setEnabled(true);
            String dir = pageObj.optString("dir", fileDir);
            if (pageObj.optBoolean("append") && (!dir.equals(fileDir)
                    || pageObj.optInt("offset", -1) != fileEntries.size())) {
                requestFilePage(fileDir, 0, false);
                return true;
            }
            if (!dir.equals(fileDir)) {
                fileSelected.clear();
                updateFileMultiBar();
            }
            fileDir = dir;
            fileTotal = pageObj.optInt("total", 0);
            fileHasMore = pageObj.optBoolean("has_more", false);
            boolean append = pageObj.optBoolean("append", false);
            if (!append) fileEntries.clear();
            JSONArray arr = pageObj.optJSONArray("entries");
            if (arr != null) {
                for (int i = 0; i < arr.length(); i++) fileEntries.add(arr.getJSONObject(i));
            }
            if (filePathView != null) filePathView.setText(fileDir);
            status.setText("共 " + fileTotal + " 项（已加载 " + fileEntries.size() + "）· 按" + sortLabel(fileSortCol) + (fileSortAsc ? " ▲" : " ▼"));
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
            transferIndex.clear();
            runningJobs = failedJobs = doneJobs = 0;
            for (int i = 0; i < arr.length(); i++) {
                JSONObject job = arr.getJSONObject(i);
                fileTransfers.add(job);
                transferIndex.put(job.getLong("id"), i);
                countStatus(job.optString("status"), 1);
            }
            renderFileQueue();
            return true;
        }
        if (s.startsWith("fileJob ") && "Files".equals(kind)) {
            JSONObject job = new JSONObject(s.substring(8));
            long id = job.getLong("id");
            Integer index = transferIndex.get(id);
            if (index == null || fileQueueBox == null) return true;
            JSONObject old = fileTransfers.set(index, job);
            if (!old.optString("status").equals(job.optString("status"))) {
                countStatus(old.optString("status"), -1);
                countStatus(job.optString("status"), 1);
                updateQueueHeader();
            }
            int pos = fileTransfers.size() - 1 - index - fileQueueBox.getFirstVisiblePosition();
            if (pos >= 0 && pos < fileQueueBox.getChildCount()) {
                ((TransferAdapter) fileQueueBox.getAdapter()).bind((LinearLayout) fileQueueBox.getChildAt(pos), job);
            }
            if ("conflict".equals(job.optString("status")) && id != activeConflictJobId) showConflictDialog(job);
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

        if (s.startsWith("portReady ") && "Tcp".equals(kind)) {
            JSONObject w = new JSONObject(s.substring(10));
            portReady = true;
            status.setText("已连接 · " + platformLabel(w.optString("platform", "")));
            if (portPolicyView != null && w.has("policy_summary")) {
                portPolicyView.setText(w.optString("policy_summary"));
            }
            renderPortRules();
            return true;
        }
        if (s.startsWith("portIncompatible ") && "Tcp".equals(kind)) {
            portDisconnected = true;
            retainedNotice = true;
            status.setTextColor(DANGER);
            status.setText(s.substring(17));
            return true;
        }
        if (s.startsWith("portDisconnected ") && "Tcp".equals(kind)) {
            portDisconnected = true;
            retainedNotice = true;
            TunnelService.stop(app);
            status.setTextColor(DANGER);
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

    private static String platformLabel(String p) {
        if ("windows".equalsIgnoreCase(p)) return "Windows";
        if ("macos".equalsIgnoreCase(p)) return "macOS";
        if ("unix".equalsIgnoreCase(p) || "linux".equalsIgnoreCase(p)) return "Unix";
        return p == null || p.isEmpty() ? "远端" : p;
    }

    private static String sortLabel(String col) {
        if ("Size".equals(col)) return "大小";
        if ("Kind".equals(col)) return "类型";
        if ("Modified".equals(col)) return "修改时间";
        if ("Extension".equals(col)) return "扩展名";
        if ("Created".equals(col)) return "创建时间";
        return "名称";
    }

    private static boolean isWebPort(String name, int port) {
        if (port == 80 || port == 443 || port == 3000 || port == 5173
                || port == 8000 || port == 8080 || port == 8443 || port == 8888 || port == 9000) {
            return true;
        }
        String lower = name == null ? "" : name.toLowerCase(Locale.ROOT);
        return lower.contains("http") || lower.contains("web");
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
