package fun.gblg.udphole;
public final class ThemePaletteTest {
    private static double luminance(int color){
        double[] c={((color>>>16)&255)/255.0,((color>>>8)&255)/255.0,(color&255)/255.0};
        for(int i=0;i<3;i++)c[i]=c[i]<=.04045?c[i]/12.92:Math.pow((c[i]+.055)/1.055,2.4);
        return c[0]*.2126+c[1]*.7152+c[2]*.0722;
    }
    private static void contrast(int fg,int bg){double a=luminance(fg),b=luminance(bg);assert (Math.max(a,b)+.05)/(Math.min(a,b)+.05)>=4.5;}
    public static void main(String[] args){
        assert !ThemePalette.isDark(ThemePalette.AUTO,false);assert ThemePalette.isDark(ThemePalette.AUTO,true);
        assert !ThemePalette.isDark(ThemePalette.LIGHT,true);assert ThemePalette.isDark(ThemePalette.DARK,false);
        assert ThemePalette.mode(-1)==ThemePalette.AUTO;
        for(boolean dark:new boolean[]{false,true}){
            ThemePalette p=new ThemePalette(dark);contrast(p.text,p.paper);contrast(p.text,p.surface);contrast(p.sub,p.surface);contrast(p.accentText,p.accentBg);contrast(0xffffffff,p.primary);contrast(p.danger,p.dangerBg);
        }
        System.out.println("Auto theme and semantic color contrast passed");
    }
}
