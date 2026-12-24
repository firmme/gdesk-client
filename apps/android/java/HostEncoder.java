package fun.gblg.udphole;

import android.media.*;
import android.os.*;
import android.view.Surface;
import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.util.*;

/** Surface-input AVC encoder on a single codec looper; no raw framebuffer copies. */
final class HostEncoder {
    interface Listener {void frameSent(HostEncoder which); void error(HostEncoder which);}
    final HostSession host; final Handler worker; final Listener listener;
    final int epoch,sourceW,sourceH,fps,rate,size;int width,height;
    MediaCodec codec; Surface surface;
    private static final byte[] EMPTY=new byte[0];
    private boolean needKey=true,announced; private long lastKeyRequest;
    private final HostAvc.Headers headers=new HostAvc.Headers();
    private ByteArrayOutputStream partial;
    private boolean partialKey,partialConfig;
    HostEncoder(HostSession h,Handler worker,Listener listener,int epoch,int sw,int sh,int size,int fps,int rate) {
        host=h;this.worker=worker;this.listener=listener;this.epoch=epoch;sourceW=sw;sourceH=sh;
        this.size=size;this.fps=fps;this.rate=rate;
    }
    void open() throws Exception {
        ArrayList<MediaCodecInfo> options=new ArrayList<>();
        for(MediaCodecInfo i:new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()){
            if(!i.isEncoder() || (Build.VERSION.SDK_INT>=29 && i.isAlias()))continue;
            for(String t:i.getSupportedTypes())if(t.equalsIgnoreCase("video/avc")){options.add(i);break;}
        }
        options.sort((a,b)->Boolean.compare(hardware(b),hardware(a)));
        // Try the requested quality on each hardware encoder, then smaller valid alignments
        // and a 30 Hz fallback. Last resort is a framework-provided software AVC encoder.
        Exception last=null;
        for(MediaCodecInfo info:options){
            for(int candidate:new int[]{size,Math.min(size,5),Math.min(size,2),Math.min(size,1)}){
                try{
                    MediaCodecInfo.CodecCapabilities caps=info.getCapabilitiesForType("video/avc");
                    boolean surf=false; for(int c:caps.colorFormats)surf|=c==MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface;
                    if(!surf)break;
                    MediaCodecInfo.VideoCapabilities v=caps.getVideoCapabilities();
                    int[] dst=HostPolicy.output(sourceW,sourceH,candidate,v.getWidthAlignment(),v.getHeightAlignment());
                    int w=dst[0],h=dst[1]; if(!v.isSizeSupported(w,h))continue;
                    double maxRate=v.getSupportedFrameRatesFor(w,h).getUpper();
                    int hz=Math.max(1,Math.min(fps,(int)Math.floor(maxRate)));
                    MediaFormat f=MediaFormat.createVideoFormat("video/avc",w,h);
                    f.setInteger(MediaFormat.KEY_COLOR_FORMAT,MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
                    f.setInteger(MediaFormat.KEY_BIT_RATE,v.getBitrateRange().clamp(rate*1_000_000));
                    f.setInteger(MediaFormat.KEY_FRAME_RATE,hz);f.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL,1);
                    f.setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER,500000L);
                    if(Build.VERSION.SDK_INT>=29)f.setFloat(MediaFormat.KEY_MAX_FPS_TO_ENCODER,hz);
                    if(Build.VERSION.SDK_INT>=29)f.setInteger(MediaFormat.KEY_MAX_B_FRAMES,0);
                    codec=MediaCodec.createByCodecName(info.getName());
                    codec.setCallback(callback,worker);codec.configure(f,null,null,MediaCodec.CONFIGURE_FLAG_ENCODE);
                    surface=codec.createInputSurface();codec.start();width=w;height=h;return;
                }catch(Exception e){last=e;release();}
            }
        }
        throw new IllegalStateException("设备没有可用的 AVC 编码器",last);
    }
    private static boolean hardware(MediaCodecInfo i){
        if(Build.VERSION.SDK_INT>=29)return i.isHardwareAccelerated();
        String n=i.getName().toLowerCase(Locale.ROOT);return !(n.startsWith("omx.google.")||n.startsWith("c2.android."));
    }
    void resumeOutput(){announced=false;sync();}
    void sync(){
        needKey=true;long now=SystemClock.uptimeMillis();
        if(codec==null|| (lastKeyRequest!=0&&now-lastKeyRequest<150))return;lastKeyRequest=now;
        try{Bundle b=new Bundle();b.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME,0);codec.setParameters(b);}catch(IllegalStateException ignored){}
    }
    private byte[] bytes(ByteBuffer source,int max){
        if(source==null)return null;ByteBuffer b=source.duplicate();
        if(b.remaining()<1||b.remaining()>max)return null;
        byte[] result=new byte[b.remaining()];b.get(result);return result;
    }
    private final MediaCodec.Callback callback=new MediaCodec.Callback(){
        @Override public void onInputBufferAvailable(MediaCodec c,int i){}
        @Override public void onOutputFormatChanged(MediaCodec c,MediaFormat f){
            if(c!=codec)return;
            for(int i=0;i<3;i++){
                String k="csd-"+i; if(f.containsKey(k))headers.key(HostAvc.annex(bytes(f.getByteBuffer(k),HostAvc.MAX_CSD),true));
            }
        }
        @Override public void onError(MediaCodec c,MediaCodec.CodecException ex){if(c==codec)listener.error(HostEncoder.this);}
        @Override public void onOutputBufferAvailable(MediaCodec c,int i,MediaCodec.BufferInfo info){
            if(c!=codec)return;
            try{
                if(info.size<1 || info.size>HostAvc.MAX_AU){if(info.size>0)sync();return;}
                ByteBuffer b=c.getOutputBuffer(i);if(b==null)return;
                b=b.duplicate();b.position(info.offset);b.limit(info.offset+info.size);
                byte[] data=bytes(b,HostAvc.MAX_AU); if(data==null)return;
                boolean key=(info.flags&MediaCodec.BUFFER_FLAG_KEY_FRAME)!=0;
                boolean cfg=(info.flags&MediaCodec.BUFFER_FLAG_CODEC_CONFIG)!=0;
                boolean more=(info.flags&MediaCodec.BUFFER_FLAG_PARTIAL_FRAME)!=0;
                if(partial!=null||more){
                    if(partial==null)partial=new ByteArrayOutputStream();
                    if(partial.size()+data.length>HostAvc.MAX_AU){partial=null;partialKey=partialConfig=false;sync();return;}
                    partial.write(data,0,data.length);partialKey|=key;partialConfig|=cfg;
                    if(more)return;data=partial.toByteArray();partial=null;
                    key=partialKey;cfg=partialConfig;partialKey=partialConfig=false;
                }
                if(cfg){byte[] conf=HostAvc.annex(data,true);if(conf!=null){key=headers.key(conf)||key;if(!key)return;}}
                byte[] frame=HostAvc.annex(data,false);if(frame==null){sync();return;}
                if(key)key=headers.key(frame);
                if(!host.sendVideo || !HostCaptureService.outputAllowed(HostEncoder.this) || (needKey&&!key)){
                    if(host.sendVideo)sync();return;}
                byte[] csd=key?headers.csd():EMPTY;
                if(key && csd==null){sync();return;}
                if(!HostNative.video(host.policy.generation,host.policy.sid,epoch,sourceW,sourceH,width,height,key,csd,frame)){sync();return;}
                needKey=false;
                if(!announced){announced=true;listener.frameSent(HostEncoder.this);}
            }catch(RuntimeException ex){if(c==codec)listener.error(HostEncoder.this);}
            finally{try{c.releaseOutputBuffer(i,false);}catch(IllegalStateException ignored){}}
        }
    };
    void release(){
        MediaCodec old=codec;codec=null;
        if(old!=null){try{old.stop();}catch(RuntimeException ignored){}try{old.release();}catch(RuntimeException ignored){}}
        if(surface!=null){surface.release();surface=null;}
        partial=null;partialKey=partialConfig=false;
    }
}
