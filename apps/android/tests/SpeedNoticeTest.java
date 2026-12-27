package fun.gblg.udphole;

public final class SpeedNoticeTest {
    public static void main(String[] args){
        SpeedNotice n=new SpeedNotice("7.25 Mbps  ·  8 ms",1234);
        if(!n.active(1234)||!n.active(61233)||n.active(61234)||n.active(1233))throw new AssertionError("expiry boundary");
        if(n.remaining(1234)!=60000||n.remaining(61233)!=1||n.remaining(61234)!=0)throw new AssertionError("remaining");
        if(!n.shortText().equals("7.25 Mbps"))throw new AssertionError("compact speed");
        SpeedNotice newer=new SpeedNotice("9 Mbps",60000);
        if(!newer.active(61234)||n.active(61234)||newer.active(120000))throw new AssertionError("independent expiry");
        System.out.println("PASS transient device speed text expires after 60 seconds");
    }
}
