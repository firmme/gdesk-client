package fun.gblg.udphole;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.File;
import java.io.FileNotFoundException;

public final class UpdateFile extends ContentProvider {
    @Override public boolean onCreate() { return true; }

    private File apk(Uri uri) throws FileNotFoundException {
        if(getContext()==null || !("content").equals(uri.getScheme())
            || !(getContext().getPackageName()+".update").equals(uri.getAuthority())
            || !("/"+Updates.APK).equals(uri.getEncodedPath())) throw new FileNotFoundException();
        File apk=new File(getContext().getCacheDir(),Updates.APK);
        if(!apk.isFile()) throw new FileNotFoundException();
        return apk;
    }

    @Override public ParcelFileDescriptor openFile(Uri uri,String mode) throws FileNotFoundException {
        if(!"r".equals(mode)) throw new FileNotFoundException();
        return ParcelFileDescriptor.open(apk(uri),ParcelFileDescriptor.MODE_READ_ONLY);
    }
    @Override public String getType(Uri uri) { return "application/vnd.android.package-archive"; }
    @Override public Cursor query(Uri uri,String[] projection,String selection,String[] args,String order) {
        String[] columns=projection==null?new String[]{OpenableColumns.DISPLAY_NAME,OpenableColumns.SIZE}:projection;
        MatrixCursor rows=new MatrixCursor(columns,1);
        try {
            File file=apk(uri);
            Object[] row=new Object[columns.length];
            for(int i=0;i<columns.length;i++) {
                if(OpenableColumns.DISPLAY_NAME.equals(columns[i])) row[i]=Updates.APK;
                if(OpenableColumns.SIZE.equals(columns[i])) row[i]=file.length();
            }
            rows.addRow(row);
        } catch(FileNotFoundException ignored) {}
        return rows;
    }
    @Override public Uri insert(Uri uri,ContentValues values) { throw new UnsupportedOperationException(); }
    @Override public int update(Uri uri,ContentValues values,String selection,String[] args) { throw new UnsupportedOperationException(); }
    @Override public int delete(Uri uri,String selection,String[] args) { throw new UnsupportedOperationException(); }
}
