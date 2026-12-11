// Standalone AppKit foreground fixture and independent background observer.
// Run cursor-source.sh with the pointer parked on the built-in display.
#import <AppKit/AppKit.h>
#include <math.h>

extern bool ld_cursor_location(uint32_t display, uint16_t *x, uint16_t *y);
typedef void (*ShapeCallback)(void *, uint16_t, uint16_t, const float *, const uint8_t *);
extern void ld_request_cursor_shape(uint32_t display, bool requireInside, void *context, ShapeCallback callback);

typedef struct {
    uint32_t display;
    bool expectVisible, complete, passed;
} Result;

static void inspect(void *context, uint16_t width, uint16_t height, const float *geometry, const uint8_t *pixels) {
    Result *result = context;
    if (!result->expectVisible) {
        result->passed = !pixels && !geometry && width == 0 && height == 0;
    } else if (pixels && geometry && width >= 20 && height >= 24) {
        CGRect bounds = CGDisplayBounds(result->display);
        const uint8_t *top = pixels + (width / 2 + width * (height / 4)) * 4;
        const uint8_t *bottom = pixels + (width / 2 + width * (3 * height / 4)) * 4;
        double w = geometry[0] * bounds.size.width, h = geometry[1] * bounds.size.height;
        double x = geometry[2] * bounds.size.width, y = geometry[3] * bounds.size.height;
        result->passed = fabs(w - 20) < .01 && fabs(h - 24) < .01
                      && fabs(x - 3) < .01 && fabs(y - 6) < .01
                      && top[0] == 255 && top[2] == 0 && bottom[0] == 0 && bottom[2] == 255;
        printf("Custom cursor %u×%u pixels, %.2f×%.2f points, hotspot %.2f,%.2f.\n", width,height,w,h,x,y);
    }
    result->complete = true;
}

static void pump(void) {
    [NSRunLoop.currentRunLoop runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:.02]];
}

static bool observe(bool visible) {
    NSTask *task = [NSTask new];
    task.executableURL = NSBundle.mainBundle.executableURL;
    task.arguments = @[visible ? @"visible" : @"hidden"];
    NSError *error = nil;
    if (![task launchAndReturnError:&error]) {
        fprintf(stderr, "Could not start cursor observer: %s\n", error.localizedDescription.UTF8String);
        return false;
    }
    [task waitUntilExit];
    return task.terminationStatus == 0;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        CGEventRef event = CGEventCreate(NULL);
        if (!event) return 2;
        uint32_t display = 0, count = 0;
        CGGetDisplaysWithPoint(CGEventGetLocation(event), 1, &display, &count);
        CFRelease(event);
        if (!count || !CGDisplayIsBuiltin(display)) {
            fprintf(stderr, "Park the pointer on the MacBook built-in display and run again.\n");
            return 2;
        }
        if (argc == 2) {
            Result result = {.display = display, .expectVisible = strcmp(argv[1], "visible") == 0};
            uint16_t x, y;
            if (ld_cursor_location(display, &x, &y) != result.expectVisible) return 1;
            ld_request_cursor_shape(display, true, &result, inspect);
            NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:2];
            while (!result.complete && deadline.timeIntervalSinceNow > 0) pump();
            return result.passed ? 0 : 1;
        }
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        [NSApp finishLaunching];
        NSPoint mouse = NSEvent.mouseLocation;
        NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(mouse.x-48,mouse.y-48,96,96)
                                                      styleMask:NSWindowStyleMaskBorderless
                                                        backing:NSBackingStoreBuffered defer:NO];
        [window orderFrontRegardless];
        NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:.4];
        while (deadline.timeIntervalSinceNow > 0) pump();
        if (!NSApp.active) return 2;

        NSImage *image = [NSImage imageWithSize:NSMakeSize(20,24) flipped:NO drawingHandler:^BOOL(NSRect rect) {
            [NSColor.redColor setFill]; NSRectFill(NSMakeRect(0,12,20,12));
            [NSColor.blueColor setFill]; NSRectFill(NSMakeRect(0,0,20,12));
            return YES;
        }];
        NSCursor *cursor = [[NSCursor alloc] initWithImage:image hotSpot:NSMakePoint(3,6)];
        [cursor set];
        [NSThread sleepForTimeInterval:.08];
        if (!observe(true) || CGDisplayHideCursor(display) != kCGErrorSuccess) return 1;
        bool hidden = false;
        @try {
            [NSThread sleepForTimeInterval:.08];
            hidden = observe(false);
        } @finally {
            CGDisplayShowCursor(display);
        }
        [NSThread sleepForTimeInterval:.08];
        bool restored = observe(true);
        [window orderOut:nil];
        if (!hidden || !restored) return 1;
        puts("Cross-process cursor checks passed.");
        return 0;
    }
}
