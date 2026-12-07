#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <objc/runtime.h>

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

static bool display_is_online(CGDirectDisplayID display, bool *online) {
    CGDirectDisplayID ids[64];
    uint32_t count;
    CGError error = CGGetOnlineDisplayList(64, ids, &count);
    if (error != kCGErrorSuccess || count == 64) {
        fprintf(stderr, "Could not enumerate online displays (%d).\n", error);
        return false;
    }

    *online = false;
    for (uint32_t i = 0; i < count; i++) {
        if (ids[i] == display) {
            *online = true;
            break;
        }
    }
    return true;
}

static bool wait_for_display(CGDirectDisplayID display, bool expected) {
    for (unsigned attempt = 0; attempt < 100; attempt++) {
        bool online;
        if (!display_is_online(display, &online)) {
            return false;
        }
        if (online == expected && (!expected || CGDisplayIsActive(display))) {
            return true;
        }
        usleep(20 * 1000);
    }
    return false;
}

static bool is_independent_display(CGDirectDisplayID display) {
    return display != CGMainDisplayID() && !CGDisplayIsInMirrorSet(display) &&
           !CGRectIntersectsRect(CGDisplayBounds(display), CGDisplayBounds(CGMainDisplayID()));
}

static bool matches_mode(CGDisplayModeRef mode, unsigned width, unsigned height, double refresh_rate) {
    return mode != NULL && CGDisplayModeGetPixelWidth(mode) == width &&
           CGDisplayModeGetPixelHeight(mode) == height && CGDisplayModeGetRefreshRate(mode) == refresh_rate;
}

int display_probe_virtual_display(unsigned hold_seconds) {
    @autoreleasepool {
        Class descriptor_class = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class mode_class = NSClassFromString(@"CGVirtualDisplayMode");
        Class settings_class = NSClassFromString(@"CGVirtualDisplaySettings");
        Class display_class = NSClassFromString(@"CGVirtualDisplay");
        const SEL descriptor_methods[] = {
            @selector(setName:), @selector(setVendorID:), @selector(setProductID:),
            @selector(setSerialNum:), @selector(setMaxPixelsWide:),
            @selector(setMaxPixelsHigh:), @selector(setSizeInMillimeters:),
            @selector(setQueue:)
        };
        const SEL mode_methods[] = {@selector(initWithWidth:height:refreshRate:)};
        const SEL settings_methods[] = {@selector(setModes:), @selector(setHiDPI:)};
        const SEL display_methods[] = {
            @selector(initWithDescriptor:), @selector(applySettings:), @selector(displayID)
        };
        if (!has_methods(descriptor_class, descriptor_methods, sizeof descriptor_methods / sizeof(SEL)) ||
            !has_methods(mode_class, mode_methods, sizeof mode_methods / sizeof(SEL)) ||
            !has_methods(settings_class, settings_methods, sizeof settings_methods / sizeof(SEL)) ||
            !has_methods(display_class, display_methods, sizeof display_methods / sizeof(SEL))) {
            fprintf(stderr, "The virtual-display creation API is unavailable.\n");
            return 1;
        }

        const unsigned int width = 1280;
        const unsigned int height = 720;
        const double refresh_rate = 60.0;
        CGDirectDisplayID display_id = kCGNullDirectDisplay;
        bool extended = false;
        @autoreleasepool {
            id<ProbeDisplayDescriptor> descriptor = [[descriptor_class alloc] init];
            [descriptor setName:@"Display Lab Probe"];
            [descriptor setVendorID:0xF405];
            [descriptor setProductID:1];
            unsigned int serial = (unsigned int)getpid();
            [descriptor setSerialNum:serial];
            if ([descriptor_class instancesRespondToSelector:@selector(setSerialNumber:)]) {
                [descriptor setSerialNumber:serial];
            }
            [descriptor setMaxPixelsWide:width];
            [descriptor setMaxPixelsHigh:height];
            [descriptor setSizeInMillimeters:CGSizeMake(300, 169)];
            [descriptor setQueue:dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)];

            id<ProbeDisplayMode> mode = [[mode_class alloc] initWithWidth:width
                                                                  height:height
                                                             refreshRate:refresh_rate];
            id<ProbeDisplaySettings> settings = [[settings_class alloc] init];
            if (descriptor == nil || mode == nil || settings == nil) {
                fputs("Could not allocate virtual-display settings.\n", stderr);
                return 1;
            }
            [settings setHiDPI:0];
            [settings setModes:@[mode]];

            // ARC must preserve ownership until the verification below finishes.
            __attribute__((objc_precise_lifetime)) id<ProbeDisplay> display =
                [[display_class alloc] initWithDescriptor:descriptor];
            if (display == nil) {
                fputs("CoreGraphics rejected the virtual-display descriptor.\n", stderr);
                return 1;
            }
            display_id = [display displayID];
            if (display_id != kCGNullDirectDisplay && [display applySettings:settings] &&
                wait_for_display(display_id, true)) {
                CGRect bounds = CGDisplayBounds(display_id);
                CGDisplayModeRef actual = CGDisplayCopyDisplayMode(display_id);
                extended = matches_mode(actual, width, height, refresh_rate) &&
                           is_independent_display(display_id);
                if (actual != NULL) {
                    CFRelease(actual);
                }
                if (extended) {
                    printf("Display %u is online and active at (%g, %g), %ux%u at %g Hz, mirror=no\n",
                           display_id, bounds.origin.x, bounds.origin.y, width, height, refresh_rate);
                    fflush(stdout);
                    if (hold_seconds > 0) {
                        sleep(hold_seconds);
                    }
                }
            } else {
                fputs("CoreGraphics did not activate the virtual display.\n", stderr);
            }
        }

        if (display_id != kCGNullDirectDisplay) {
            if (!wait_for_display(display_id, false)) {
                fprintf(stderr, "Display %u remained online after its owner released it.\n", display_id);
                return 1;
            }
            printf("Display %u disappeared from the online list after release.\n", display_id);
        }
        if (!extended) {
            fputs("Could not verify an independent 1280x720 extended display.\n", stderr);
            return 1;
        }
        return 0;
    }
}

bool display_probe_capture_access(void) {
    return CGPreflightScreenCaptureAccess();
}
