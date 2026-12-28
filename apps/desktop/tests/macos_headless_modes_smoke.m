// Non-mutating unit smoke for the native virtual mode planner.
// Run with clang -fobjc-arc -fblocks -framework AppKit -framework CoreGraphics.
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <objc/runtime.h>
#include <stdbool.h>
#include <math.h>
#include <unistd.h>
#include <assert.h>

static NSObject *uh_privacy_lock(void) { static NSObject *lock; if (!lock) lock=[NSObject new]; return lock; }
static bool uh_privacy_active(void) { return false; }
static bool uh_privacy_layout_verified(void) { return true; }
static uint8_t uh_app_desktop_state(void) { return 1; }
#include "../src/macos/virtual_display.h"

static void verify(uint32_t w,uint32_t h,bool retina) {
    NSArray<NSValue *> *modes=gd_primary_sizes(w,h,retina);
    assert(modes.count>=2);
    bool exact=false;
    double area=INFINITY;
    for (NSValue *value in modes) {
        NSSize size=value.sizeValue;
        uint32_t x=(uint32_t)size.width,y=(uint32_t)size.height;
        assert(gd_primary_dimensions(x,y,retina));
        assert(size.width*size.height<=area);
        area=size.width*size.height;
        assert(fabs((double)x/y-(double)w/h)<0.02);
        if (x==w && y==h) exact=true;
        if (retina) for (NSValue *other in modes) {
            if (other==value) continue;
            NSSize z=other.sizeValue;
            assert(x!=2*(uint32_t)z.width-1 && y!=2*(uint32_t)z.height-1);
        }
    }
    assert(exact);
}

int main(int argc,const char **argv) {
    @autoreleasepool {
        verify(2560,1440,true);verify(1920,1080,true);
        verify(1280,720,true);verify(550,968,true);verify(968,550,true);
        verify(1920,1080,false);
        assert(gd_primary_sizes(524,968,true).count==0);
        assert(gd_primary_sizes(550,799,true).count==0);
        int stable=0;
        for (int i=0;i<10;i++) assert(gd_mode_stability(&stable,true)==0);
        assert(gd_mode_stability(&stable,false)==-1);
        for (int i=0;i<29;i++) assert(gd_mode_stability(&stable,true)==0);
        assert(gd_mode_stability(&stable,true)==1);
        assert(gd_headless_set_mode(0,1280,720,2)!=0);
        CGDirectDisplayID main=CGMainDisplayID();
        // Real foreign display isolation: never attempt mutation if the
        // currently active display happens to be the actual GDesk primary.
        if (main && !gd_only_primary(main)) {
            assert(gd_headless_set_mode(main,1280,720,2)!=0);
            printf("Foreign active display safely rejected.\n");
        }
        printf("Native smoke: 6 valid tables, one-second revert and 3-second acceptance, invalid dimensions/identity rejected.\n");
    }
}
