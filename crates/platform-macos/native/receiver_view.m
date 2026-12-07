#import <AppKit/AppKit.h>
#import <objc/runtime.h>

@interface LDReceiverCloseObserver : NSObject
@property(nonatomic, weak) NSView *view;
- (void)windowWillClose:(NSNotification *)notification;
@end

@implementation LDReceiverCloseObserver
- (void)windowWillClose:(NSNotification *)notification {
    [NSNotificationCenter.defaultCenter removeObserver:self];
    __weak NSView *view = self.view;
    NSWindow *closingWindow = notification.object;
    // Run after AppKit finishes closing. Keep the NSWindow alive until GPUI's
    // NSView callbacks during detachment have returned.
    dispatch_async(dispatch_get_main_queue(), ^{
        __attribute__((objc_precise_lifetime)) NSWindow *window = closingWindow;
        (void)window;
        [view removeFromSuperview];
    });
}
@end

static char receiver_close_observer_key;

bool ld_detach_receiver_view_on_close(void *raw_view) {
    NSView *view = (__bridge NSView *)raw_view;
    NSWindow *window = view.window;
    if (window == nil) {
        return false;
    }

    LDReceiverCloseObserver *observer = [LDReceiverCloseObserver new];
    observer.view = view;
    objc_setAssociatedObject(window, &receiver_close_observer_key, observer, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    [NSNotificationCenter.defaultCenter addObserver:observer
                                           selector:@selector(windowWillClose:)
                                               name:NSWindowWillCloseNotification
                                             object:window];
    return true;
}

bool ld_request_receiver_close(void *raw_view) {
    NSView *view = (__bridge NSView *)raw_view;
    NSWindow *window = view.window;
    if (window == nil) {
        return false;
    }
    [window performClose:nil];
    return true;
}
