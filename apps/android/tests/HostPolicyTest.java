package fun.gblg.udphole;

import java.util.Arrays;

/** Standalone JVM test; no phone, Android permissions, or network needed. */
public final class HostPolicyTest {
    private static int count;
    private static void ok(boolean pass,String name){if(!pass)throw new AssertionError(name);count++;}
    private static HostPolicy h(boolean ask){return new HostPolicy(11,"test-session",ask);}
    private static boolean input(HostPolicy h){return h.canInput(true,true,true,true);}
    private static byte[] b(int... a){byte[] b=new byte[a.length];for(int i=0;i<b.length;i++)b[i]=(byte)a[i];return b;}
    private static void bytes(byte[] a,byte[] e,String name){ok(Arrays.equals(a,e),name);}
    private static void state(){
        HostPolicy p=h(false);
        ok(p.matches(11,"test-session"),"belongs to session");ok(!p.matches(12,"test-session"),"stale connection");
        ok(!p.matches(11,"other"),"unrelated offer");ok(!input(p),"requested != allowed");ok(!p.beginCapture(),"cannot project before local choice");
        ok(!p.approve(true,true),"view request cannot authorize control");ok(!p.ready(true,true),"remote ready cannot open");
        ok(p.approve(false,false),"view without accessibility");ok(!p.approve(true,true),"single use consent");
        ok(p.beginCapture(),"system result starts capture");ok(!p.beginCapture(),"no token replay");ok(!input(p),"cannot input before pixels");
        ok(p.ready(true,false),"view starts without accessibility");ok(!input(p),"view host rejects input");ok(!p.ready(true,true),"no double ready");
        ok(!p.grantUpgrade(true,true),"no unsolicited upgrade");ok(p.askUpgrade(),"upgrade goes to owner");ok(!p.askUpgrade(),"one prompt at a time");
        ok(!p.grantUpgrade(true,false),"service not authorized");p.viewOnly();ok(!p.grantUpgrade(true,true),"denied upgrade invalidated");
        ok(p.askUpgrade(),"new upgrade request");ok(!p.grantUpgrade(false,true),"single-window capture remains view-only");
        ok(p.grantUpgrade(true,true),"owner accepted upgrade");ok(input(p),"local control works");
        ok(!p.canInput(false,true,true,true),"no first frame");ok(!p.canInput(true,false,true,true),"locked");ok(!p.canInput(true,true,false,true),"coordinates changed");
        ok(!p.canInput(true,true,true,false),"accessibility revoked");p.viewOnly();ok(!input(p),"downgrade immediate");p.close();
        ok(!p.matches(11,"test-session"),"ended session invalid");ok(!p.approve(true,true),"cannot reauthorize an expired offer");
        HostPolicy q=h(true);ok(!q.approve(true,false),"must have locally enabled accessibility");ok(q.approve(true,true),"host authorizes control");
        ok(!input(q),"system prompt not accepted");ok(q.beginCapture(),"fresh grant");ok(q.ready(false,true),"ambiguous capture retained");
        ok(!input(q)&&!q.control,"ambiguous capture downgrades instead of blind control");
        HostPolicy t=h(true);ok(t.approve(true,true)&&t.beginCapture()&&t.ready(true,true)&&input(t),"attended control");
        t.close();ok(!input(t),"on stop disables input");
    }
    private static void shape(){
        ok(HostPolicy.axis(-1,1080)==-1&&HostPolicy.axis(65536,1080)==-1,"outside input refused");
        ok(HostPolicy.axis(0,1080)==0&&HostPolicy.axis(65535,1080)==1079,"portrait edges");
        ok(HostPolicy.axis(65535,2400)==2399,"landscape edge");ok(HostPolicy.axis(32768,1001)==500,"center pixel");
        int[] a=HostPolicy.output(1080,2400,2,2,2),b=HostPolicy.output(2400,1080,2,2,2);
        ok(a[0]==720 && a[1]==1600 &&b[0]==1600&&b[1]==720,"rotated stream dims");
        int[] c=HostPolicy.output(512,384,11,16,16);ok(c[0]==512&&c[1]==384,"avoids upscaling");
        int[] wide=HostPolicy.output(3000,16000,10,16,16);ok(wide[1]<=4096&&wide[0]%16==0&&wide[1]%16==0,"codec limits");
    }
    private static void avc(){
        bytes(HostAvc.annex(b(0,0,1,0x65,9),false),b(0,0,1,0x65,9),"Annex-B");
        bytes(HostAvc.annex(b(0,0,0,2,0x65,9),false),b(0,0,0,1,0x65,9),"AVCC lengths");
        bytes(HostAvc.annex(b(1,77,0,31,255,225,0,2,0x67,1,1,0,2,0x68,2),true),
              b(0,0,0,1,0x67,1,0,0,0,1,0x68,2),"avcC record");
        ok(HostAvc.annex(b(0,0,0,32,0x65),false)==null,"malformed length");
        ok(HostAvc.annex(new byte[HostAvc.MAX_CSD+1],true)==null,"oversized csd");
        ok(HostAvc.annex(new byte[HostAvc.MAX_AU+1],false)==null,"oversized AU");
        HostAvc.Headers headers=new HostAvc.Headers();ok(headers.csd()==null,"no config");
        ok(!headers.key(b(0,0,1,0x67,1,0,0,0,1,0x68,2)),"config is not frame");
        bytes(headers.csd(),b(0,0,0,1,0x67,1,0,0,0,1,0x68,2),"SPS+PPS repeated at IDR");
        ok(headers.key(b(0,0,1,0x65,10)),"IDR");ok(!headers.key(b(0,0,1,0x41,21)),"P frame cannot start epoch");
    }
    private static void edits(){
        HostEdit t=HostEdit.apply("XAB",1,2,"你好",0);ok(t.value.equals("X你好B")&&t.caret==3,"Chinese commit replaces selection");
        t=HostEdit.apply("a🐂b",3,3,"",8);ok(t.value.equals("ab")&&t.caret==1,"backspace scalar");
        t=HostEdit.apply("a🐂b",1,1,"",46);ok(t.value.equals("ab")&&t.caret==1,"forward delete scalar");
        t=HostEdit.apply("12",1,1,"",13);ok(t.value.equals("1\n2"),"multiline Enter");
        ok(HostEdit.apply("",0,0,"",8)==null,"empty delete");ok(HostEdit.apply("abc",2,1,"",99)==null,"unknown key");
        ok(HostEdit.apply("a",0,0,new String(new char[8193]),0)==null,"oversized edit");
    }
    public static void main(String[] args){state();shape();avc();edits();System.out.println(count+" native host policy/geometry/AVC/edit assertions passed");}
}
