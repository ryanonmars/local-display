#import <AppKit/AppKit.h>
#include <dns_sd.h>
#include <poll.h>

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

bool ld_open_screen_recording_settings(void) {
    @autoreleasepool {
        NSString *pane = @"x-apple.systempreferences:com.apple.preference.security";
        if (@available(macOS 13, *)) {
            pane = @"x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension";
        }
        NSURL *direct = [NSURL URLWithString:[pane stringByAppendingString:@"?Privacy_ScreenCapture"]];
        return [NSWorkspace.sharedWorkspace openURL:direct] ||
               [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:pane]];
    }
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
