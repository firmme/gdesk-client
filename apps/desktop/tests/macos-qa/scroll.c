#include <ApplicationServices/ApplicationServices.h>
#include <unistd.h>
#include <stdlib.h>
#include <stdio.h>
int main(int argc,char **argv){if(argc<4)return 2;double x=atof(argv[1]),y=atof(argv[2]);int seconds=atoi(argv[3]);if(!CGPreflightPostEventAccess())return 3;CGPoint p=CGPointMake(x,y);CGEventSourceRef s=CGEventSourceCreate(kCGEventSourceStatePrivate);if(!s)return 4;CGEventRef move=CGEventCreateMouseEvent(s,kCGEventMouseMoved,p,kCGMouseButtonLeft);CGEventPost(kCGHIDEventTap,move);CFRelease(move);for(int i=0;i<seconds*20;i++){int delta=((i/40)%2==0)?-32:32;CGEventRef e=CGEventCreateScrollWheelEvent(s,kCGScrollEventUnitPixel,1,delta);CGEventSetLocation(e,p);CGEventPost(kCGHIDEventTap,e);CFRelease(e);usleep(50000);}CFRelease(s);return 0;}
