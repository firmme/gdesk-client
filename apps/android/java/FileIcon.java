package fun.gblg.udphole;

import android.graphics.*;
import android.graphics.drawable.Drawable;
import java.util.Locale;

/**
 * Built-in 12-category vector file icons + symlink corner badge (zero remote file reads).
 */
final class FileIcon extends Drawable {
    enum Category {
        FOLDER("文件夹"),
        IMAGE("图片"),
        VIDEO("视频"),
        AUDIO("音频"),
        PDF("PDF"),
        DOCUMENT("文档"),
        SPREADSHEET("表格"),
        PRESENTATION("演示"),
        ARCHIVE("压缩包"),
        CODE("代码"),
        EXECUTABLE("可执行文件"),
        GENERIC("文件");

        final String label;
        Category(String label) { this.label = label; }
    }

    static String extensionOf(String name, boolean isDir) {
        if (isDir || name == null) return "";
        int dot = name.lastIndexOf('.');
        if (dot <= 0 || dot >= name.length() - 1) return "";
        return name.substring(dot + 1);
    }

    static Category classify(boolean isDir, String name) {
        if (isDir) return Category.FOLDER;
        if (name == null) return Category.GENERIC;
        String ext = extensionOf(name, false).toLowerCase(Locale.ROOT);
        if (ext.isEmpty()) {
            String low = name.toLowerCase(Locale.ROOT);
            if ("makefile".equals(low) || "dockerfile".equals(low)) return Category.CODE;
            return Category.GENERIC;
        }
        switch (ext) {
            case "png": case "jpg": case "jpeg": case "gif": case "bmp": case "webp":
            case "svg": case "ico": case "heic": case "heif": case "tif": case "tiff":
            case "raw": case "psd": case "avif":
                return Category.IMAGE;
            case "mp4": case "mkv": case "avi": case "mov": case "wmv": case "flv":
            case "webm": case "m4v": case "mpeg": case "mpg": case "ts": case "3gp":
                return Category.VIDEO;
            case "mp3": case "wav": case "flac": case "aac": case "ogg": case "m4a":
            case "wma": case "opus": case "aiff": case "mid": case "midi":
                return Category.AUDIO;
            case "pdf":
                return Category.PDF;
            case "doc": case "docx": case "txt": case "md": case "markdown": case "rtf":
            case "odt": case "pages": case "log": case "tex": case "epub": case "wps":
                return Category.DOCUMENT;
            case "xls": case "xlsx": case "csv": case "ods": case "numbers": case "tsv":
            case "xlsm": case "xlsb":
                return Category.SPREADSHEET;
            case "ppt": case "pptx": case "odp": case "key": case "pps": case "ppsx":
                return Category.PRESENTATION;
            case "zip": case "rar": case "7z": case "tar": case "gz": case "tgz":
            case "bz2": case "xz": case "zst": case "lz4": case "cab": case "dmg":
            case "iso": case "pkg": case "deb": case "rpm":
                return Category.ARCHIVE;
            case "rs": case "py": case "js": case "mjs": case "cjs": case "jsx": case "tsx":
            case "c": case "h": case "cpp": case "cc": case "cxx": case "hpp": case "cs":
            case "java": case "go": case "rb": case "php": case "sh": case "bash": case "zsh":
            case "ps1": case "bat": case "cmd": case "html": case "htm": case "css": case "scss":
            case "less": case "json": case "toml": case "yaml": case "yml": case "xml": case "sql":
            case "swift": case "kt": case "kts": case "m": case "mm": case "lua": case "r":
            case "dart": case "vue": case "svelte": case "gradle": case "cmake": case "ini":
            case "cfg": case "conf": case "env":
                return Category.CODE;
            case "exe": case "msi": case "dll": case "com": case "scr": case "app": case "bin":
            case "elf": case "dylib": case "so": case "appimage": case "run": case "apk": case "ipa":
                return Category.EXECUTABLE;
            default:
                return Category.GENERIC;
        }
    }

    private static final Path PLAY_PATH = new Path();
    static {
        PLAY_PATH.moveTo(9.5f, 8);
        PLAY_PATH.lineTo(9.5f, 16);
        PLAY_PATH.lineTo(16.5f, 12);
        PLAY_PATH.close();
    }
    private final Category category;
    private final boolean symlink;
    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint text = new Paint(Paint.ANTI_ALIAS_FLAG);

    FileIcon(Category category, boolean symlink, int sizePx) {
        this.category = category;
        this.symlink = symlink;
        fill.setStyle(Paint.Style.FILL);
        stroke.setStyle(Paint.Style.STROKE);
        stroke.setStrokeWidth(1.5f);
        stroke.setStrokeCap(Paint.Cap.ROUND);
        stroke.setStrokeJoin(Paint.Join.ROUND);
        text.setTextAlign(Paint.Align.CENTER);
        text.setFakeBoldText(true);
        text.setTextSize(6.5f);
        setBounds(0, 0, sizePx, sizePx);
    }

    @Override
    public void draw(Canvas c) {
        c.save();
        c.translate(getBounds().left, getBounds().top);
        c.scale(getBounds().width() / 24f, getBounds().height() / 24f);

        switch (category) {
            case FOLDER:
                fill.setColor(0xFFBF860F);
                c.drawRoundRect(2, 4, 11, 9, 2, 2, fill);
                fill.setColor(0xFFEBB32C);
                c.drawRoundRect(2, 7, 22, 21, 2.5f, 2.5f, fill);
                stroke.setColor(0xFFBF860F);
                c.drawRoundRect(2, 7, 22, 21, 2.5f, 2.5f, stroke);
                break;
            case IMAGE:
                drawCard(c, 0xFFE1F6F4, 0xFF109184);
                fill.setColor(0xFFF0A81E);
                c.drawCircle(8, 8.5f, 2f, fill);
                stroke.setColor(0xFF109184);
                c.drawLine(5, 18, 10, 12, stroke);
                c.drawLine(10, 12, 14, 16, stroke);
                c.drawLine(13.5f, 15, 17, 11, stroke);
                c.drawLine(17, 11, 20, 18, stroke);
                break;
            case VIDEO:
                drawCard(c, 0xFFF1E8FF, 0xFF7A44C6);
                fill.setColor(0xFF7A44C6);
                c.drawPath(PLAY_PATH, fill);
                break;
            case AUDIO:
                drawCard(c, 0xFFFEEAF5, 0xFFCE3480);
                stroke.setColor(0xFFCE3480);
                c.drawLine(10.5f, 16, 10.5f, 7, stroke);
                c.drawLine(10.5f, 7, 17, 6, stroke);
                c.drawLine(17, 6, 17, 14, stroke);
                fill.setColor(0xFFCE3480);
                c.drawCircle(9, 16.5f, 2.1f, fill);
                c.drawCircle(15.5f, 14.5f, 2.1f, fill);
                break;
            case PDF:
                drawPage(c, 0xFFFFFFFF, 0xFFCC2A2A);
                fill.setColor(0xFFCC2A2A);
                c.drawRect(3.5f, 11, 20.5f, 18.5f, fill);
                text.setColor(Color.WHITE);
                c.drawText("PDF", 12, 17, text);
                break;
            case DOCUMENT:
                drawPage(c, 0xFFEBF4FF, 0xFF236CCE);
                stroke.setColor(0xFF236CCE);
                c.drawLine(7, 8, 17, 8, stroke);
                c.drawLine(7, 12, 17, 12, stroke);
                c.drawLine(7, 16, 14, 16, stroke);
                break;
            case SPREADSHEET:
                drawPage(c, 0xFFE9F9EF, 0xFF1A8A4C);
                stroke.setColor(0xFF1A8A4C);
                c.drawLine(5.5f, 9, 18.5f, 9, stroke);
                c.drawLine(5.5f, 14.5f, 18.5f, 14.5f, stroke);
                c.drawLine(12, 5.5f, 12, 19, stroke);
                break;
            case PRESENTATION:
                drawCard(c, 0xFFFFF0E4, 0xFFD6601A);
                fill.setColor(0xFFD6601A);
                c.drawRect(6.5f, 11, 9.5f, 17, fill);
                c.drawRect(10.5f, 8, 13.5f, 17, fill);
                c.drawRect(14.5f, 10, 17.5f, 17, fill);
                break;
            case ARCHIVE:
                drawCard(c, 0xFFFCF1DB, 0xFFA86C1C);
                stroke.setColor(0xFFA86C1C);
                c.drawLine(12, 4, 12, 20, stroke);
                c.drawLine(9, 7, 15, 7, stroke);
                c.drawLine(9, 11.5f, 15, 11.5f, stroke);
                c.drawLine(9, 16, 15, 16, stroke);
                break;
            case CODE:
                drawPage(c, 0xFFECEFFF, 0xFF4652C6);
                stroke.setColor(0xFF4652C6);
                c.drawLine(10, 8.5f, 6.5f, 12, stroke);
                c.drawLine(6.5f, 12, 10, 15.5f, stroke);
                c.drawLine(14, 8.5f, 17.5f, 12, stroke);
                c.drawLine(17.5f, 12, 14, 15.5f, stroke);
                break;
            case EXECUTABLE:
                drawCard(c, 0xFFE6ECF3, 0xFF38485C);
                fill.setColor(0xFF38485C);
                c.drawRect(2.5f, 4, 21.5f, 8, fill);
                stroke.setColor(0xFF38485C);
                c.drawLine(6.5f, 11.5f, 10.5f, 14, stroke);
                c.drawLine(10.5f, 14, 6.5f, 16.5f, stroke);
                c.drawLine(12, 16.5f, 17, 16.5f, stroke);
                break;
            case GENERIC:
                drawPage(c, 0xFFFFFFFF, 0xFF707E90);
                stroke.setColor(0xFF707E90);
                c.drawLine(14, 2.5f, 20, 8.5f, stroke);
                break;
        }

        if (symlink) {
            fill.setColor(Color.WHITE);
            c.drawRoundRect(12.5f, 12.5f, 23, 23, 2, 2, fill);
            stroke.setColor(0xFF2A3E56);
            c.drawRoundRect(12.5f, 12.5f, 23, 23, 2, 2, stroke);
            stroke.setColor(0xFF0E64C9);
            c.drawLine(15, 20.5f, 20.5f, 15, stroke);
            c.drawLine(16.5f, 15, 20.5f, 15, stroke);
            c.drawLine(20.5f, 15, 20.5f, 19, stroke);
        }
        c.restore();
    }

    private void drawCard(Canvas c, int bg, int fg) {
        fill.setColor(bg);
        c.drawRoundRect(2.5f, 4, 21.5f, 20, 2.5f, 2.5f, fill);
        stroke.setColor(fg);
        c.drawRoundRect(2.5f, 4, 21.5f, 20, 2.5f, 2.5f, stroke);
    }

    private void drawPage(Canvas c, int bg, int fg) {
        fill.setColor(bg);
        c.drawRoundRect(3.5f, 2.5f, 20.5f, 21.5f, 2.5f, 2.5f, fill);
        stroke.setColor(fg);
        c.drawRoundRect(3.5f, 2.5f, 20.5f, 21.5f, 2.5f, 2.5f, stroke);
    }

    @Override public void setAlpha(int alpha) {}
    @Override public void setColorFilter(ColorFilter colorFilter) {}
    @Override public int getOpacity() { return PixelFormat.TRANSLUCENT; }
}
