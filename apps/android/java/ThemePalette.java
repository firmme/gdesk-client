package fun.gblg.udphole;

/** Semantic colors for application chrome. Remote-video canvas stays dark. */
final class ThemePalette {
    static final String PREF="appearanceTheme";
    static final int AUTO=0,LIGHT=1,DARK=2;
    static final String[] LABELS={"跟随系统","浅色","深色"};
    final int paper,surface,text,sub,blue,primary,soft,accentBg,accentText,nav,line,offline,danger,dangerBg,green;
    final boolean dark;
    static int mode(int value){return value>=AUTO&&value<=DARK?value:AUTO;}
    static boolean isDark(int value,boolean systemDark){return mode(value)==DARK || (mode(value)==AUTO&&systemDark);}
    ThemePalette(boolean dark){
        this.dark=dark;
        paper=dark?0xff111821:0xffeef3f7; surface=dark?0xff1c2633:0xffffffff;
        text=dark?0xffe5edf6:0xff172332; sub=dark?0xffa8b7ca:0xff596b7c;
        blue=dark?0xff79b8ff:0xff1079ec; primary=0xff1467c7;
        soft=dark?0xff293545:0xffe0e8ee; accentBg=dark?0xff253b55:0xffeaf3ff;
        accentText=dark?0xffa8d0ff:0xff105cbb; nav=dark?0xff17212d:0xfff9fcfe;
        line=dark?0xff354355:0xffd9e2eb; offline=dark?0xff8898ad:0xff657486;
        danger=dark?0xffff9d96:0xffb42318; dangerBg=dark?0xff472d33:0xfffdf0ee;
        green=dark?0xff88ddbb:0xff08775f;
    }
}
