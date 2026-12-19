#import <Foundation/Foundation.h>
#import <UserNotifications/UserNotifications.h>

@interface GDPortNoticeDelegate : NSObject <UNUserNotificationCenterDelegate>
@end

@implementation GDPortNoticeDelegate
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))done {
    done(UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionList);
}
@end

static UNUserNotificationCenter *notice_center(void) {
    if (!NSBundle.mainBundle.bundleIdentifier) return nil;
    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    static GDPortNoticeDelegate *delegate;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        delegate = [GDPortNoticeDelegate new];
        center.delegate = delegate;
    });
    return center;
}

void gd_port_notice_permission(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [notice_center() requestAuthorizationWithOptions:UNAuthorizationOptionAlert
            completionHandler:^(__unused BOOL granted, __unused NSError *error) {}];
    });
}

void gd_port_notice_post(const char *text) {
    @autoreleasepool {
        NSString *body = [NSString stringWithUTF8String:text];
        if (!body) return;
        dispatch_async(dispatch_get_main_queue(), ^{
            UNUserNotificationCenter *center = notice_center();
            [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
                if (settings.authorizationStatus != UNAuthorizationStatusAuthorized &&
                    settings.authorizationStatus != UNAuthorizationStatusProvisional) return;
                UNMutableNotificationContent *content = [UNMutableNotificationContent new];
                content.title = @"GDesk · 端口映射";
                content.body = body;
                [center addNotificationRequest:[UNNotificationRequest
                    requestWithIdentifier:NSUUID.UUID.UUIDString content:content trigger:nil]
                    withCompletionHandler:nil];
            }];
        });
    }
}
