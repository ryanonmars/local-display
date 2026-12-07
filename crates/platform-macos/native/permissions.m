#import <AppKit/AppKit.h>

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
    return present && value >= 0 && value <= 15 ? (uint32_t)value : 0;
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
