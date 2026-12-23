package fun.gblg.udphole;

import android.content.*;
import android.database.*;
import android.graphics.*;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.webkit.MimeTypeMap;
import java.io.*;
import java.nio.*;
import java.nio.charset.StandardCharsets;
import java.util.*;

// Only clipboard recipients with an explicit URI grant can read these cache entries.
public final class ClipFiles extends ContentProvider {
    private static final String AUTH="fun.gblg.udphole.clip";
    private static final int MAX=8*1024*1024;
    static boolean image(Context ctx,Uri uri) {
        String mime=ctx.getContentResolver().getType(uri);
        return mime!=null && mime.startsWith("image/");
    }
    static byte[] read(Context ctx,Uri uri,boolean isImage)throws IOException {
        if (!"content".equals(uri.getScheme())) throw new IOException();
        ContentResolver resolver=ctx.getContentResolver();
        ByteArrayOutputStream bytes=new ByteArrayOutputStream();
        try(InputStream in=resolver.openInputStream(uri)){
            byte[] buf=new byte[32768];
            for(int n;(n=in.read(buf))!=-1;){
                if(bytes.size()+n>MAX) throw new IOException();
                bytes.write(buf,0,n);
            }
        }
        byte[] raw=bytes.toByteArray();
        if(isImage){
            BitmapFactory.Options opts=new BitmapFactory.Options();
            opts.inJustDecodeBounds=true;
            BitmapFactory.decodeByteArray(raw,0,raw.length,opts);
            if(opts.outWidth<=0 || opts.outHeight<=0 || (long)opts.outWidth*opts.outHeight>8000000) throw new IOException();
            Bitmap bitmap=BitmapFactory.decodeByteArray(raw,0,raw.length);
            if(bitmap==null) throw new IOException();
            try {
                bytes.reset();
                bitmap.setHasAlpha(true);
                if(!bitmap.compress(Bitmap.CompressFormat.PNG,100,bytes) || bytes.size()>MAX) throw new IOException();
                return bytes.toByteArray();
            } finally {bitmap.recycle();}
        }
        String name="clipboard.bin";
        try(Cursor c=resolver.query(uri,new String[]{OpenableColumns.DISPLAY_NAME},null,null,null)){
            if(c!=null && c.moveToFirst() && !c.isNull(0)) name=c.getString(0);
        }
        byte[] leaf=name.getBytes(StandardCharsets.UTF_8);
        if(leaf.length==0 || leaf.length>255 || raw.length+leaf.length+5>MAX) throw new IOException();
        return ByteBuffer.allocate(5+leaf.length+raw.length).put((byte)leaf.length).putInt(raw.length).put(leaf).put(raw).array();
    }
    static ClipData receive(Context ctx,int kind,byte[] bytes)throws IOException{
        if(kind==9){
            if(bytes.length>300000)throw new IOException();
            return ClipData.newPlainText("GDesk",new String(bytes,StandardCharsets.UTF_8));
        }
        File root=new File(ctx.getCacheDir(),"clipboard");
        File[] old=root.listFiles();
        if(old!=null)for(File f:old)if(f.lastModified()<System.currentTimeMillis()-86400000L) f.delete();
        if(!root.isDirectory() && !root.mkdirs())throw new IOException();
        ByteBuffer in=ByteBuffer.wrap(bytes);
        ClipData clip=null;
        while(in.hasRemaining()){
            String name="GDesk.png";
            int len=in.remaining();
            if(kind==40){
                if(in.remaining()<5)throw new IOException();
                int n=in.get()&255;
                len=in.getInt();
                if(n==0 || n>in.remaining())throw new IOException();
                byte[] leaf=new byte[n];
                in.get(leaf);
                name=new String(leaf,StandardCharsets.UTF_8);
            }
            if(len<0 || len>in.remaining() || name.isEmpty() || name.contains("/") || name.indexOf(92)>=0 ||
               name.equals(".") || name.equals("..") || name.indexOf(0)>=0 || (clip!=null && clip.getItemCount()>=128)) throw new IOException();
            String id=UUID.randomUUID().toString();
            try(FileOutputStream out=new FileOutputStream(new File(root,id))){
                out.write(bytes,in.position(),len);
            }
            in.position(in.position()+len);
            Uri uri=new Uri.Builder().scheme("content").authority(AUTH).appendPath(id).appendPath(name).build();
            if(clip==null)clip=ClipData.newUri(ctx.getContentResolver(),"GDesk",uri);
            else clip.addItem(ctx.getContentResolver(),new ClipData.Item(uri));
        }
        if(clip==null)throw new IOException();
        return clip;
    }

    static File bulkRoot(Context ctx) { return new File(ctx.getCacheDir(),"clipboard"); }
    static byte[] stageBulk(Context ctx,ClipData clip,List<File> cleanup,java.util.function.BooleanSupplier cancelled)throws Exception {
        if(clip==null || clip.getItemCount()<1 || clip.getItemCount()>128)throw new IOException("无可发送文件");
        org.json.JSONArray files=new org.json.JSONArray();
        File root=bulkRoot(ctx);
        if(!root.isDirectory() && !root.mkdirs())throw new IOException();
        long left=2L*1024*1024*1024;
        byte[] buf=new byte[65536];
        for(int i=0;i<clip.getItemCount();i++){
            Uri uri=clip.getItemAt(i).getUri();
            if(uri==null || !"content".equals(uri.getScheme()))throw new IOException("只支持应用提供的文件");
            String name="clipboard.bin";
            ContentResolver resolver=ctx.getContentResolver();
            try(Cursor c=resolver.query(uri,new String[]{OpenableColumns.DISPLAY_NAME},null,null,null)){
                if(c!=null&&c.moveToFirst()&&!c.isNull(0))name=c.getString(0);
            }
            File staged=File.createTempFile("outgoing-",null,root);
            cleanup.add(staged);
            try(InputStream in=resolver.openInputStream(uri);FileOutputStream out=new FileOutputStream(staged)){
                if(in==null)throw new IOException();
                for(int n;(n=in.read(buf))!=-1;){
                    if(cancelled.getAsBoolean() || Thread.currentThread().isInterrupted() || (left-=n)<0)throw new IOException("剪贴板文件已取消或超过 2 GiB");
                    out.write(buf,0,n);
                }
            }
            org.json.JSONArray entry=new org.json.JSONArray();
            entry.put(name); entry.put(staged.getAbsolutePath()); files.put(entry);
        }
        return files.toString().getBytes(StandardCharsets.UTF_8);
    }
    static void discardBulk(Context ctx,byte[] bytes) {
        try {
            org.json.JSONArray files=new org.json.JSONArray(new String(bytes,StandardCharsets.UTF_8));
            for(int i=0;i<files.length();i++) {
                String id=files.getJSONArray(i).getString(0);
                if(id.matches("[0-9a-f]{32}")) new File(bulkRoot(ctx),id).delete();
            }
        } catch(Exception ignored) {}
    }

    static ClipData receiveBulk(Context ctx,byte[] bytes)throws Exception {
        org.json.JSONArray files=new org.json.JSONArray(new String(bytes,StandardCharsets.UTF_8));
        if(files.length()<1||files.length()>128)throw new IOException();
        ClipData clip=null;
        for(int i=0;i<files.length();i++){
            org.json.JSONArray entry=files.getJSONArray(i);
            String id=entry.getString(0),name=entry.getString(1);
            if(!id.matches("[0-9a-f]{32}")||!new File(bulkRoot(ctx),id).isFile())throw new IOException();
            Uri uri=new Uri.Builder().scheme("content").authority(AUTH).appendPath(id).appendPath(name).build();
            if(clip==null)clip=ClipData.newUri(ctx.getContentResolver(),"GDesk",uri);
            else clip.addItem(ctx.getContentResolver(),new ClipData.Item(uri));
        }
        return clip;
    }

    private File file(Uri uri)throws FileNotFoundException{
        List<String> path=uri.getPathSegments();
        if(!AUTH.equals(uri.getAuthority()) || path.size()!=2 || !path.get(0).matches("(?:[0-9a-f-]{36}|[0-9a-f]{32})"))throw new FileNotFoundException();
        File f=new File(new File(getContext().getCacheDir(),"clipboard"),path.get(0));
        if(!f.isFile())throw new FileNotFoundException();
        return f;
    }
    @Override public boolean onCreate(){return true;}
    @Override public ParcelFileDescriptor openFile(Uri uri,String mode)throws FileNotFoundException{
        if(!"r".equals(mode))throw new FileNotFoundException();
        return ParcelFileDescriptor.open(file(uri),ParcelFileDescriptor.MODE_READ_ONLY);
    }
    @Override public String getType(Uri uri){
        String name=uri.getLastPathSegment();
        int dot=name==null?-1:name.lastIndexOf('.');
        String mime=(dot<0 || dot+1>=name.length())?null:MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substring(dot+1).toLowerCase(Locale.ROOT));
        return mime==null?"application/octet-stream":mime;
    }
    @Override public Cursor query(Uri uri,String[] projection,String selection,String[] args,String order){
        String[] cols=projection==null?new String[]{OpenableColumns.DISPLAY_NAME,OpenableColumns.SIZE}:projection;
        MatrixCursor result=new MatrixCursor(cols,1);
        try{
            File f=file(uri);
            Object[] row=new Object[cols.length];
            for(int i=0;i<cols.length;i++){
                if(OpenableColumns.DISPLAY_NAME.equals(cols[i]))row[i]=uri.getLastPathSegment();
                if(OpenableColumns.SIZE.equals(cols[i]))row[i]=f.length();
            }
            result.addRow(row);
        }catch(FileNotFoundException ignored){}
        return result;
    }
    @Override public Uri insert(Uri uri,ContentValues values){throw new UnsupportedOperationException();}
    @Override public int update(Uri uri,ContentValues values,String selection,String[] args){throw new UnsupportedOperationException();}
    @Override public int delete(Uri uri,String selection,String[] args){throw new UnsupportedOperationException();}
}
