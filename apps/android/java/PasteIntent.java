package fun.gblg.udphole;

// One explicit paste, one acknowledgement, same session and unchanged clipboard.
final class PasteIntent {
    private long session, stamp;
    void arm(long id,long generation) {session=id; stamp=generation;}
    void cancel() {session=0;}
    boolean take(long id,long generation,boolean targetReady) {
        if(id==0 || id!=session) return false;
        boolean paste=targetReady && generation==stamp;
        cancel();
        return paste;
    }
}
