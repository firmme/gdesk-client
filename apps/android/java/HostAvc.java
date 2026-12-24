package fun.gblg.udphole;

import java.io.ByteArrayOutputStream;
import java.util.Arrays;

/** Convert Android AVC CSD/access units to the Annex-B format consumed by GDesk. */
final class HostAvc {
    static final int MAX_AU=4*1024*1024, MAX_CSD=64*1024;
    private static int start(byte[] b,int p){
        if(p<0 || p+3>b.length || b[p]!=0 || b[p+1]!=0)return 0;
        if(b[p+2]==1)return 3;
        return p+4<=b.length && b[p+2]==0 && b[p+3]==1?4:0;
    }
    static byte[] annex(byte[] data,boolean config){
        if(data==null || data.length==0 || data.length>(config?MAX_CSD:MAX_AU))return null;
        if(start(data,0)>0)return data;
        ByteArrayOutputStream out=new ByteArrayOutputStream();
        if(config && data.length>6 && data[0]==1){
            int pos=6,s=data[5]&31;
            for(int group=0;group<2;group++){
                if(group==1){if(pos>=data.length)return null;s=data[pos++]&255;}
                if(s==0)return null;
                for(int i=0;i<s;i++){if(pos+2>data.length)return null;
                    int n=(data[pos]&255)*256+(data[pos+1]&255);pos+=2;
                    if(n<1 || n>data.length-pos || out.size()+4+n>MAX_CSD)return null;
                    unit(out,data,pos,n);pos+=n;}
            }
            return out.toByteArray();
        }
        int pos=0;
        while(pos+4<=data.length){
            int n=((data[pos]&255)<<24)|((data[pos+1]&255)<<16)|((data[pos+2]&255)<<8)|(data[pos+3]&255);
            if(n<1 || n>data.length-(pos+4))break;
            pos+=4;unit(out,data,pos,n);pos+=n;
        }
        if(pos>0 && pos==data.length)return out.toByteArray();
        int type=data[0]&31;
        if(pos==0 && type>0 && type<24 && data.length+4<=(config?MAX_CSD:MAX_AU)){unit(out,data,0,data.length);return out.toByteArray();}
        return null;
    }
    private static void unit(ByteArrayOutputStream o,byte[] b,int p,int n){
        o.write(0);o.write(0);o.write(0);o.write(1);o.write(b,p,n);
    }
    static final class Headers {
        private byte[] sps,pps,combined;
        boolean key(byte[] b){
            boolean idr=false;
            if(b==null)return false;
            for(int p=0;p<b.length;){
                int pre=start(b,p);if(pre==0){p++;continue;}int begin=p+pre;
                if(begin>=b.length)break;
                int next=begin+1;while(next<b.length && start(b,next)==0)next++;
                int type=b[begin]&31;
                if((type==7||type==8) && next-begin<=MAX_CSD/2-4){
                    byte[] n=Arrays.copyOfRange(b,begin,next);
                    if(type==7&&!Arrays.equals(sps,n)){sps=n;combined=null;}
                    if(type==8&&!Arrays.equals(pps,n)){pps=n;combined=null;}
                }
                idr|=type==5;
                // With asynchronous MediaCodec callbacks the key flag is reliable; caller only
                // scans key/config frames. Frames may also contain both parameter sets and IDR.
                p=next;
            }
            return idr;
        }
        byte[] csd(){
            if(sps==null||pps==null)return null;
            if(combined==null){
                ByteArrayOutputStream out=new ByteArrayOutputStream(sps.length+pps.length+8);
                unit(out,sps,0,sps.length);unit(out,pps,0,pps.length);combined=out.toByteArray();
            }
            return combined;
        }
    }
}
