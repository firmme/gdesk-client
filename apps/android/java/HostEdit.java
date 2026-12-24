package fun.gblg.udphole;

/** Focused-field edits only. Input/selection indices are Android UTF-16 offsets. */
final class HostEdit {
    final String value; final int caret;
    HostEdit(String value,int caret){this.value=value;this.caret=caret;}
    static HostEdit apply(String before,int a,int b,String insert,int key){
        if(before==null || before.length()>32768 || insert==null||insert.length()>8192)return null;
        int n=before.length();if(a<0||b<0){a=n;b=n;}
        int lo=Math.max(0,Math.min(n,Math.min(a,b))),hi=Math.max(0,Math.min(n,Math.max(a,b)));
        if(lo>0&&lo<n&&Character.isHighSurrogate(before.charAt(lo-1))&&Character.isLowSurrogate(before.charAt(lo)))lo--;
        if(hi>0&&hi<n&&Character.isHighSurrogate(before.charAt(hi-1))&&Character.isLowSurrogate(before.charAt(hi)))hi++;
        if(key==8&&lo==hi&&lo>0)lo=before.offsetByCodePoints(lo,-1);
        if(key==46&&lo==hi&&hi<n)hi=before.offsetByCodePoints(hi,1);
        if(key!=0&&key!=8&&key!=46&&key!=13)return null;
        String add=key==13?"\n":(key==0?insert:"");
        if(n-hi+lo+add.length()>32768 || (lo==hi && add.isEmpty()))return null;
        return new HostEdit(before.substring(0,lo)+add+before.substring(hi),lo+add.length());
    }
}
