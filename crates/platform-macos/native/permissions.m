#import <AppKit/AppKit.h>
#import <Network/Network.h>
#include <dns_sd.h>
#include <poll.h>

// Keep the callback alive through cancellation, including any state handler
// already queued by Network.framework. The browser never supplies peer data.
@interface LDBrowseSink : NSObject {
@public
    void *context;
    void (*releaseContext)(void *);
}
@end

@implementation LDBrowseSink
- (void)dealloc { releaseContext(context); }
@end

@interface LDBrowseWatch : NSObject {
@public
    nw_browser_t browser;
    id wakeObserver;
    id screenWakeObserver;
}
@end

@implementation LDBrowseWatch
@end

void *ld_observe_browse_policy(void *context, void (*report)(void *, int32_t, bool),
                               void (*woke)(void *),
                               void (*releaseContext)(void *)) {
    @autoreleasepool {
        LDBrowseSink *sink = [LDBrowseSink new];
        sink->context = context;
        sink->releaseContext = releaseContext;
        LDBrowseWatch *watch = [LDBrowseWatch new];
        if (@available(macOS 15.0, *)) {
            nw_browse_descriptor_t service = nw_browse_descriptor_create_bonjour_service(
                "_ldpresence._udp", "local.");
            nw_browser_t browser = nw_browser_create(service, NULL);
            if (!browser) return NULL;
            nw_browser_set_queue(browser, dispatch_get_main_queue());
            // Required before start. Results are deliberately ignored, including
            // any cached local advertisements without a working multicast path.
            nw_browser_set_browse_results_changed_handler(browser,
                ^(nw_browse_result_t old, nw_browse_result_t current, bool complete) {
                    (void)old; (void)current; (void)complete;
                });
            nw_browser_set_state_changed_handler(browser, ^(nw_browser_state_t state, nw_error_t error) {
                if (state == nw_browser_state_ready) {
                    report(sink->context, 0, false);
                } else if (state == nw_browser_state_waiting || state == nw_browser_state_failed) {
                    int32_t code = error && nw_error_get_error_domain(error) == nw_error_domain_dns
                        ? nw_error_get_error_code(error) : kDNSServiceErr_Unknown;
                    report(sink->context, code, state == nw_browser_state_failed);
                }
            });
            nw_browser_start(browser);
            watch->browser = browser;
        }
        NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
        NSNotificationCenter *notifications = workspace.notificationCenter;
        void (^afterWake)(NSNotification *) = ^(NSNotification *notification) {
            (void)notification;
            woke(sink->context);
        };
        watch->wakeObserver = [notifications addObserverForName:NSWorkspaceDidWakeNotification
            object:workspace queue:NSOperationQueue.mainQueue usingBlock:afterWake];
        watch->screenWakeObserver = [notifications addObserverForName:NSWorkspaceScreensDidWakeNotification
            object:workspace queue:NSOperationQueue.mainQueue usingBlock:afterWake];
        return (__bridge_retained void *)watch;
    }
}

void ld_cancel_browse_policy(void *handle) {
    LDBrowseWatch *watch = (__bridge_transfer LDBrowseWatch *)handle;
    NSNotificationCenter *notifications = NSWorkspace.sharedWorkspace.notificationCenter;
    [notifications removeObserver:watch->wakeObserver];
    [notifications removeObserver:watch->screenWakeObserver];
    if (watch->browser) nw_browser_cancel(watch->browser);
}

bool ld_open_network_settings(void) {
    @autoreleasepool {
        NSString *pane = @"x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension";
        // Open the parent pane. Do not assume a Local Network anchor exists.
        return [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:pane]];
    }
}

// A raw multicast timeout is inconclusive. Ask the system browser in this
// process, once, so a policy rejection isn't blamed on a trusted receiver.
// No service data is retained, looked up, or returned as a route.
static void presence_result(DNSServiceRef service, DNSServiceFlags flags, uint32_t interface,
                            DNSServiceErrorType error, const char *name, const char *type,
                            const char *domain, void *context) {
    (void)service; (void)flags; (void)interface;
    (void)name; (void)type; (void)domain;
    *(DNSServiceErrorType *)context = error;
}

int32_t ld_presence_diagnostic(void) {
    DNSServiceErrorType result = kDNSServiceErr_Timeout;
    DNSServiceRef browser = NULL;
    DNSServiceErrorType status = DNSServiceBrowse(&browser, 0, kDNSServiceInterfaceIndexAny,
                                                 "_ldpresence._udp", "local.",
                                                 presence_result, &result);
    if (status == kDNSServiceErr_NoError) {
        struct pollfd descriptor = { .fd = DNSServiceRefSockFD(browser), .events = POLLIN };
        if (descriptor.fd >= 0 && poll(&descriptor, 1, 1000) > 0 && (descriptor.revents & POLLIN)) {
            status = DNSServiceProcessResult(browser);
        }
        DNSServiceRefDeallocate(browser);
        if (status == kDNSServiceErr_NoError) status = result;
    }
    if (status == kDNSServiceErr_PolicyDenied) return -1;
    return status == kDNSServiceErr_NoError ? 1 : 0;
}

static CFStringRef const onboarding_key = CFSTR("HostScreenRecordingOnboarding");

static bool open_privacy_settings(NSString *section) {
    @autoreleasepool {
        NSString *pane = @"x-apple.systempreferences:com.apple.preference.security";
        if (@available(macOS 13, *)) {
            pane = @"x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension";
        }
        NSURL *direct = [NSURL URLWithString:[pane stringByAppendingString:section]];
        return [NSWorkspace.sharedWorkspace openURL:direct] ||
               [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:pane]];
    }
}

bool ld_open_screen_recording_settings(void) {
    return open_privacy_settings(@"?Privacy_ScreenCapture");
}

bool ld_open_accessibility_settings(void) {
    return open_privacy_settings(@"?Privacy_Accessibility");
}

uint32_t ld_load_host_onboarding(void) {
    Boolean present = false;
    CFIndex value = CFPreferencesGetAppIntegerValue(onboarding_key, kCFPreferencesCurrentApplication, &present);
    return present && value >= 0 && value <= 31 ? (uint32_t)value : 0;
}

bool ld_save_host_onboarding(uint32_t bits) {
    CFIndex value = bits;
    CFNumberRef number = CFNumberCreate(kCFAllocatorDefault, kCFNumberCFIndexType, &value);
    if (number == NULL) {
        return false;
    }
    CFPreferencesSetAppValue(onboarding_key, number, kCFPreferencesCurrentApplication);
    CFRelease(number);
    return CFPreferencesAppSynchronize(kCFPreferencesCurrentApplication);
}
