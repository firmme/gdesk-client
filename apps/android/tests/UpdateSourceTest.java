package fun.gblg.udphole;
import java.net.URL;
public final class UpdateSourceTest {
    private static void expect(boolean value,String url,boolean mirror)throws Exception {
        if(Updates.trusted(new URL(url),mirror)!=value)throw new AssertionError(url+" mirror="+mirror);
    }
    public static void main(String[] args)throws Exception{
        expect(true,"https://github.212900.xyz/repos/firmme/gdesk-client/releases/latest",true);
        expect(false,"https://api.github.com/repos/firmme/gdesk-client/releases/latest",true);
        expect(false,"http://github.212900.xyz/",true);
        expect(false,"https://github.212900.xyz.evil.test/",true);
        expect(false,"https://someone@github.212900.xyz/",true);
        expect(false,"https://github.212900.xyz:444/",true);
        expect(true,"https://github.com/firmme/gdesk-client/releases/download/v0.6.9/x.apk",false);
        expect(true,"https://release-assets.githubusercontent.com/a",false);
        expect(false,"https://github.212900.xyz/a",false);
        System.out.println("9 Android update source trust assertions passed");
    }
}