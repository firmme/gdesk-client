#include <CoreGraphics/CoreGraphics.h>
#include <stdio.h>
#include <stdlib.h>
int main(int argc,char **argv){CGDirectDisplayID ds[32];uint32_t n=0;CGGetActiveDisplayList(32,ds,&n);for(uint32_t i=0;i<n;i++){CGDirectDisplayID d=ds[i];if(argc>1&&d!=(CGDirectDisplayID)atoi(argv[1]))continue;CGDisplayModeRef m=CGDisplayCopyDisplayMode(d);if(m){printf("id=%u %zux%zu points %zux%zu backing refresh=%f\n",d,CGDisplayModeGetWidth(m),CGDisplayModeGetHeight(m),CGDisplayModeGetPixelWidth(m),CGDisplayModeGetPixelHeight(m),CGDisplayModeGetRefreshRate(m));CFRelease(m);}else{CGRect r=CGDisplayBounds(d);printf("id=%u MODE_NULL bounds %.0fx%.0f CGDisplayPixelsWide=%zu height=%zu\n",d,r.size.width,r.size.height,CGDisplayPixelsWide(d),CGDisplayPixelsHigh(d));}}}
