#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <objc/runtime.h>

#include <math.h>
#include <stdbool.h>
#include <stdio.h>
#include <unistd.h>

// CoreGraphics does not expose this creation API in its public SDK.
// Keep the runtime-only signatures isolated here. No private class is linked.
@protocol ProbeDisplayDescriptor
- (void)setName:(NSString *)name;
- (void)setVendorID:(unsigned int)vendor;
- (void)setProductID:(unsigned int)product;
- (void)setSerialNum:(unsigned int)serial;
- (void)setSerialNumber:(unsigned int)serial;
- (void)setMaxPixelsWide:(unsigned int)width;
- (void)setMaxPixelsHigh:(unsigned int)height;
- (void)setSizeInMillimeters:(CGSize)size;
- (void)setQueue:(dispatch_queue_t)queue;
@end

@protocol ProbeDisplayMode
- (instancetype)initWithWidth:(unsigned int)width
                       height:(unsigned int)height
                  refreshRate:(double)refreshRate;
@end

@protocol ProbeDisplaySettings
- (void)setModes:(NSArray *)modes;
- (void)setHiDPI:(unsigned int)enabled;
@end

@protocol ProbeDisplay
- (instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
- (CGDirectDisplayID)displayID;
@end

static bool has_methods(Class cls, const SEL *methods, size_t count) {
    if (cls == Nil) {
        return false;
    }
    for (size_t i = 0; i < count; i++) {
        if (![cls instancesRespondToSelector:methods[i]]) {
            fprintf(stderr, "%s does not expose %s\n",
                    class_getName(cls), sel_getName(methods[i]));
            return false;
        }
    }
    return true;
}

static bool display_is_listed(CGDirectDisplayID display, bool active_list, bool *listed) {
    CGDirectDisplayID ids[64];
    uint32_t count = 0;
    CGError error = active_list ? CGGetActiveDisplayList(64, ids, &count)
                                : CGGetOnlineDisplayList(64, ids, &count);
    if (error != kCGErrorSuccess || count == 64) {
        fprintf(stderr, "Could not enumerate %s displays (%d).\n",
                active_list ? "active" : "online", error);
        return false;
    }

    *listed = false;
    for (uint32_t i = 0; i < count; i++) {
        if (ids[i] == display) {
            *listed = true;
            break;
        }
    }
    return true;
}

static bool wait_for_display(CGDirectDisplayID display, bool expected) {
    for (unsigned attempt = 0; attempt < 100; attempt++) {
        bool online;
        if (!display_is_listed(display, false, &online)) {
            return false;
        }
        if (online == expected) {
            if (!expected) {
                return true;
            }
            // CGDisplayIsActive can return a nonzero error for an unknown ID.
            bool active;
            if (display_is_listed(display, true, &active) && active) {
                return true;
            }
        }
        usleep(20 * 1000);
    }
    return false;
}

enum {
    display_virtual_ok = 0,
    display_virtual_api_unavailable = 1,
    display_virtual_creation_failed = 2,
    display_virtual_topology_invalid = 3,
    display_virtual_cleanup_timeout = 4,
    display_virtual_activation_timeout = 5,
};

typedef struct {
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t logical_width;
    uint32_t logical_height;
    double x;
    double y;
    double refresh_hz;
} DisplayVirtualInfo;

static bool is_independent_display(CGDirectDisplayID display) {
    if (display == kCGNullDirectDisplay || display == CGMainDisplayID() ||
        CGDisplayIsInMirrorSet(display)) {
        return false;
    }
    CGDirectDisplayID ids[64];
    uint32_t count = 0;
    if (CGGetActiveDisplayList(64, ids, &count) != kCGErrorSuccess || count == 64) {
        return false;
    }
    CGRect bounds = CGDisplayBounds(display);
    if (CGRectIsEmpty(bounds)) {
        return false;
    }
    bool listed = false;
    for (uint32_t index = 0; index < count; index++) {
        if (ids[index] == display) {
            listed = true;
        } else if (!CGRectIsEmpty(CGRectIntersection(bounds, CGDisplayBounds(ids[index])))) {
            return false;
        }
    }
    return listed;
}

bool display_virtual_inspect(CGDirectDisplayID display, DisplayVirtualInfo *info) {
    if (!is_independent_display(display)) {
        return false;
    }
    CGRect bounds = CGDisplayBounds(display);
    size_t width = 0;
    size_t height = 0;
    double refresh_hz = 0;
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display);
    if (mode != NULL) {
        width = CGDisplayModeGetPixelWidth(mode);
        height = CGDisplayModeGetPixelHeight(mode);
        refresh_hz = CGDisplayModeGetRefreshRate(mode);
        CFRelease(mode);
    }
    *info = (DisplayVirtualInfo){
        .display_id = display,
        .width = (uint32_t)width,
        .height = (uint32_t)height,
        .logical_width = (uint32_t)bounds.size.width,
        .logical_height = (uint32_t)bounds.size.height,
        .x = bounds.origin.x,
        .y = bounds.origin.y,
        .refresh_hz = refresh_hz,
    };
    return true;
}

static bool wait_for_mode(CGDirectDisplayID display, unsigned width, unsigned height,
                          double refresh_rate, unsigned scale, DisplayVirtualInfo *info) {
    for (unsigned attempt = 0; attempt < 100; attempt++) {
        if (display_virtual_inspect(display, info)) {
            // Logical bounds remain live even when this process's mode
            // cache predates the display. Rust verifies the missing backing
            // metadata separately in a fresh process before streaming.
            if (info->logical_width == width / scale && info->logical_height == height / scale &&
                (!info->width || (info->width == width && info->height == height &&
                                  fabs(info->refresh_hz - refresh_rate) < 0.1))) {
                return true;
            }
        }
        usleep(20 * 1000);
    }
    CGRect bounds = CGDisplayBounds(display);
    fprintf(stderr, "Display %u geometry: %ux%u pixels, %gx%g bounds.\n",
            display, info->width, info->height, bounds.size.width, bounds.size.height);
    return false;
}

// Keep the original serial on single-display hosts. For overlapping leases
// of one mode, reuse a bounded set of descriptors so macOS can keep its ICC
// profiles without accumulating a new profile on every connection.
static bool available_serial(unsigned base_serial, unsigned *serial_out) {
    CGDirectDisplayID ids[64];
    uint32_t count = 0;
    if (CGGetOnlineDisplayList(64, ids, &count) != kCGErrorSuccess || count == 64) {
        return false;
    }
    const unsigned mode_mask = 0x03ffffff;
    uint64_t used = 0;
    for (uint32_t i = 0; i < count; ++i) {
        if (CGDisplayVendorNumber(ids[i]) != 0xF405 || CGDisplayModelNumber(ids[i]) != 1) {
            continue;
        }
        unsigned serial = CGDisplaySerialNumber(ids[i]);
        if ((serial & mode_mask) == (base_serial & mode_mask)) {
            used |= UINT64_C(1) << (serial >> 26);
        }
    }
    for (unsigned i = 0; i < 64; ++i) {
        unsigned slot = ((base_serial >> 26) + i) % 64;
        if ((used & (UINT64_C(1) << slot)) == 0) {
            *serial_out = (slot << 26) | (base_serial & mode_mask);
            return true;
        }
    }
    return false;
}

int display_virtual_create(unsigned width, unsigned height, unsigned refresh_hz,
                           unsigned scale, unsigned base_serial, unsigned *serial_out,
                           DisplayVirtualInfo *info, void **owner_out) {
    *owner_out = NULL;
    CGDirectDisplayID display_id = kCGNullDirectDisplay;
    int status = display_virtual_creation_failed;
    @autoreleasepool {
        Class descriptor_class = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class mode_class = NSClassFromString(@"CGVirtualDisplayMode");
        Class settings_class = NSClassFromString(@"CGVirtualDisplaySettings");
        Class display_class = NSClassFromString(@"CGVirtualDisplay");
        const SEL descriptor_methods[] = {
            @selector(setName:), @selector(setVendorID:), @selector(setProductID:),
            @selector(setMaxPixelsWide:), @selector(setMaxPixelsHigh:),
            @selector(setSizeInMillimeters:), @selector(setQueue:)
        };
        const SEL mode_methods[] = {@selector(initWithWidth:height:refreshRate:)};
        const SEL settings_methods[] = {@selector(setModes:), @selector(setHiDPI:)};
        const SEL display_methods[] = {
            @selector(initWithDescriptor:), @selector(applySettings:), @selector(displayID)
        };
        bool has_serial_num = [descriptor_class instancesRespondToSelector:@selector(setSerialNum:)];
        bool has_serial_number = [descriptor_class instancesRespondToSelector:@selector(setSerialNumber:)];
        if (!has_methods(descriptor_class, descriptor_methods, sizeof descriptor_methods / sizeof(SEL)) ||
            !has_methods(mode_class, mode_methods, sizeof mode_methods / sizeof(SEL)) ||
            !has_methods(settings_class, settings_methods, sizeof settings_methods / sizeof(SEL)) ||
            !has_methods(display_class, display_methods, sizeof display_methods / sizeof(SEL)) ||
            (!has_serial_num && !has_serial_number)) {
            return display_virtual_api_unavailable;
        }

        // Virtual mode dimensions are logical points. Descriptor limits and
        // screen capture dimensions remain physical backing pixels.
        bool hi_dpi = scale == 2;
        double pixels_per_inch = hi_dpi ? 166.0 : 96.0;
        id<ProbeDisplayDescriptor> descriptor = [[descriptor_class alloc] init];
        id<ProbeDisplayMode> mode = [[mode_class alloc] initWithWidth:width / scale
                                                              height:height / scale
                                                         refreshRate:refresh_hz];
        id<ProbeDisplaySettings> settings = [[settings_class alloc] init];
        if (descriptor == nil || mode == nil || settings == nil) {
            return display_virtual_creation_failed;
        }
        [descriptor setName:@"Local Display"];
        [descriptor setVendorID:0xF405];
        [descriptor setProductID:1];
        unsigned serial;
        if (!available_serial(base_serial, &serial)) {
            return display_virtual_topology_invalid;
        }
        if (has_serial_num) {
            [descriptor setSerialNum:serial];
        }
        if (has_serial_number) {
            [descriptor setSerialNumber:serial];
        }
        [descriptor setMaxPixelsWide:width];
        [descriptor setMaxPixelsHigh:height];
        [descriptor setSizeInMillimeters:CGSizeMake(width * 25.4 / pixels_per_inch,
                                                    height * 25.4 / pixels_per_inch)];
        [descriptor setQueue:dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)];
        [settings setHiDPI:hi_dpi ? 1 : 0];
        [settings setModes:@[mode]];

        __attribute__((objc_precise_lifetime)) id<ProbeDisplay> display =
            [[display_class alloc] initWithDescriptor:descriptor];
        if (display == nil) {
            return display_virtual_creation_failed;
        }
        display_id = [display displayID];
        if (display_id == kCGNullDirectDisplay) {
            fputs("CoreGraphics returned no virtual display ID.\n", stderr);
        } else if (![display applySettings:settings]) {
            fprintf(stderr, "CoreGraphics rejected the mode list for display %u.\n", display_id);
        } else if (!wait_for_display(display_id, true)) {
            bool online = false;
            bool active = false;
            bool has_online_list = display_is_listed(display_id, false, &online);
            bool has_active_list = display_is_listed(display_id, true, &active);
            fprintf(stderr, "Display %u activation timed out after applying its mode (online=%s, active=%s).\n",
                    display_id, has_online_list ? (online ? "yes" : "no") : "unknown",
                    has_active_list ? (active ? "yes" : "no") : "unknown");
            status = display_virtual_activation_timeout;
        } else {
            if (wait_for_mode(display_id, width, height, refresh_hz, scale, info)) {
                *owner_out = (void *)CFBridgingRetain(display);
                *serial_out = serial;
                return display_virtual_ok;
            }
            status = display_virtual_topology_invalid;
        }
    }

    if (display_id != kCGNullDirectDisplay && !wait_for_display(display_id, false)) {
        return display_virtual_cleanup_timeout;
    }
    return status;
}

void display_virtual_release(void *owner) {
    @autoreleasepool {
        CFRelease(owner);
    }
}

bool display_virtual_wait_removed(CGDirectDisplayID display_id) {
    return wait_for_display(display_id, false);
}

bool display_probe_capture_access(void) {
    return CGPreflightScreenCaptureAccess();
}

static CGDirectDisplayID screen_id(NSScreen *screen) {
    return [screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue];
}

static NSScreen *find_screen(CGDirectDisplayID display) {
    for (NSScreen *screen in NSScreen.screens) {
        if (screen_id(screen) == display) {
            return screen;
        }
    }
    return nil;
}

static NSPoint centered_origin(NSSize size, NSScreen *screen) {
    NSRect frame = screen.visibleFrame;
    return NSMakePoint(NSMidX(frame) - size.width / 2, NSMidY(frame) - size.height / 2);
}

static bool verify_window_display(NSWindow *window, CGDirectDisplayID display) {
    CGWindowID window_id = (CGWindowID)window.windowNumber;
    NSArray<NSDictionary *> *windows = CFBridgingRelease(
        CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, window_id)
    );
    for (NSDictionary *info in windows) {
        if ([info[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] != window_id ||
            [info[(__bridge NSString *)kCGWindowOwnerPID] intValue] != getpid() ||
            ![info[(__bridge NSString *)kCGWindowIsOnscreen] boolValue]) {
            continue;
        }
        CGRect bounds;
        NSDictionary *dictionary = info[(__bridge NSString *)kCGWindowBounds];
        if (dictionary != nil &&
            CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)dictionary, &bounds) &&
            CGRectContainsRect(CGDisplayBounds(display), bounds)) {
            return screen_id(window.screen) == display;
        }
    }
    return false;
}

static bool wait_for_window(NSWindow *window, CGDirectDisplayID display) {
    for (unsigned attempt = 0; attempt < 100; attempt++) {
        if (verify_window_display(window, display)) {
            return true;
        }
        [[NSRunLoop mainRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
    }
    return false;
}

int display_probe_window_on_display(CGDirectDisplayID display_id, unsigned hold_seconds) {
    @autoreleasepool {
        if (![NSThread isMainThread]) {
            return 1;
        }
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp finishLaunching];

        CGDirectDisplayID main_id = CGMainDisplayID();
        NSScreen *main_screen = find_screen(main_id);
        NSScreen *target_screen = find_screen(display_id);
        if (main_screen == nil || target_screen == nil || main_id == display_id ||
            !is_independent_display(display_id)) {
            fputs("The requested independent display is unavailable.\n", stderr);
            return 1;
        }

        NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 432, 228)
                                                      styleMask:NSWindowStyleMaskTitled |
                                                                NSWindowStyleMaskClosable |
                                                                NSWindowStyleMaskResizable
                                                        backing:NSBackingStoreBuffered
                                                          defer:NO
                                                         screen:main_screen];
        window.releasedWhenClosed = NO;
        window.title = @"Local Display Test Window";
        window.backgroundColor = [NSColor colorWithSRGBRed:0.12 green:0.38 blue:0.84 alpha:1.0];

        NSTextField *label = [NSTextField labelWithString:@"Local Display · real desktop window"];
        label.textColor = NSColor.whiteColor;
        label.font = [NSFont systemFontOfSize:18 weight:NSFontWeightSemibold];
        [label sizeToFit];
        [label setFrameOrigin:NSMakePoint(24, 178)];
        [window.contentView addSubview:label];

        [window setFrameOrigin:centered_origin(window.frame.size, main_screen)];
        [window orderFrontRegardless];
        bool on_main = wait_for_window(window, main_id);
        bool on_target = false;
        if (on_main) {
            [window setFrameOrigin:centered_origin(window.frame.size, target_screen)];
            on_target = wait_for_window(window, display_id);
        }
        if (on_target) {
            printf("Window %ld moved from display %u to display %u.\n",
                   (long)window.windowNumber, main_id, display_id);
            fflush(stdout);
            [[NSRunLoop mainRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:hold_seconds]];
        } else {
            fprintf(stderr, "WindowServer did not confirm the window move (source=%s).\n",
                    on_main ? "verified" : "unverified");
        }
        [window close];
        return on_target ? 0 : 1;
    }
}
