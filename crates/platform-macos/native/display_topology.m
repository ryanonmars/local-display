#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>

typedef struct {
    uint32_t id;
    uint32_t pixel_width;
    uint32_t pixel_height;
    uint32_t mirrors;
    double refresh_hz;
    float x;
    float y;
    float width;
    float height;
    bool main;
    bool built_in;
} DisplayTopologyEntry;

static bool contains_display(const CGDirectDisplayID *ids, uint32_t count,
                             CGDirectDisplayID display) {
    for (uint32_t index = 0; index < count; index++) {
        if (ids[index] == display) {
            return true;
        }
    }
    return false;
}

uint32_t ld_display_topology(DisplayTopologyEntry *entries, uint32_t capacity) {
    CGDirectDisplayID ids[64];
    uint32_t count = 0;
    CGDirectDisplayID main = CGMainDisplayID();
    // Include connected displays that are sleeping or hardware-mirrored, which
    // can be absent from the active list. A full buffer could be truncated.
    if (CGGetOnlineDisplayList(64, ids, &count) != kCGErrorSuccess || count >= 64 ||
        count > capacity || !contains_display(ids, count, main)) {
        return 0;
    }

    for (uint32_t index = 0; index < count; index++) {
        CGDirectDisplayID id = ids[index];
        CGRect bounds = CGDisplayBounds(id);
        CGDirectDisplayID mirrors = CGDisplayMirrorsDisplay(id);
        if (id == kCGNullDirectDisplay || CGRectIsEmpty(bounds) || CGRectIsInfinite(bounds) ||
            !isfinite(bounds.origin.x) || !isfinite(bounds.origin.y) ||
            !isfinite(bounds.size.width) || !isfinite(bounds.size.height) ||
            (mirrors != kCGNullDirectDisplay &&
             (mirrors == id || !contains_display(ids, count, mirrors)))) {
            return 0;
        }

        DisplayTopologyEntry entry = {
            .id = id,
            .mirrors = mirrors,
            .x = bounds.origin.x,
            .y = bounds.origin.y,
            .width = bounds.size.width,
            .height = bounds.size.height,
            .main = id == main,
            .built_in = CGDisplayIsBuiltin(id) == 1,
        };
        // A newly added display may have live bounds before this process can
        // obtain its mode. Do not substitute logical bounds for backing pixels.
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode(id);
        if (mode != NULL) {
            size_t width = CGDisplayModeGetPixelWidth(mode);
            size_t height = CGDisplayModeGetPixelHeight(mode);
            if (width <= UINT32_MAX && height <= UINT32_MAX) {
                entry.pixel_width = (uint32_t)width;
                entry.pixel_height = (uint32_t)height;
            }
            entry.refresh_hz = CGDisplayModeGetRefreshRate(mode);
            CGDisplayModeRelease(mode);
        }
        entries[index] = entry;
    }
    return main == CGMainDisplayID() ? count : 0;
}

bool ld_open_display_settings(void) {
    @autoreleasepool {
        NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
        if (@available(macOS 13, *)) {
            NSURL *url = [NSURL URLWithString:@"x-apple.systempreferences:com.apple.Displays-Settings.extension"];
            if ([workspace openURL:url]) {
                return true;
            }
        }
        NSURL *legacy = [NSURL URLWithString:@"x-apple.systempreferences:com.apple.preference.displays"];
        return [workspace openURL:legacy];
    }
}
