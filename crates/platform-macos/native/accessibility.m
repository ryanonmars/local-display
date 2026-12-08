#import <AppKit/AppKit.h>

bool ld_prefers_reduced_motion(void) {
    @autoreleasepool {
        return NSWorkspace.sharedWorkspace.accessibilityDisplayShouldReduceMotion;
    }
}
