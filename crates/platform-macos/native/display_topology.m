#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdatomic.h>
#include <libproc.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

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
    bool independent;
    uint32_t vendor;
    uint32_t model;
    uint32_t serial;
} DisplayTopologyEntry;

// Quartz can call back synchronously from a configuration transaction. Never
// take a lock or dispatch back to the app from this callback.
static _Atomic(uint64_t) generation;
static void display_changed(CGDirectDisplayID display, CGDisplayChangeSummaryFlags flags,
                            void *context) {
    (void)display;
    (void)context;
    if (!(flags & kCGDisplayBeginConfigurationFlag)) {
        atomic_fetch_add_explicit(&generation, 1, memory_order_relaxed);
    }
}

bool ld_display_generation(uint64_t *value) {
    static dispatch_once_t once;
    static bool registered;
    dispatch_once(&once, ^{
        registered = CGDisplayRegisterReconfigurationCallback(display_changed, NULL) == kCGErrorSuccess;
    });
    *value = atomic_load_explicit(&generation, memory_order_relaxed);
    return registered;
}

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
            .independent = CGDisplayIsActive(id) && !CGDisplayIsInMirrorSet(id),
            .vendor = CGDisplayVendorNumber(id),
            .model = CGDisplayModelNumber(id),
            .serial = CGDisplaySerialNumber(id),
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

// A helper invocation from a shell, other process or redirected input cannot
// move a display. Check the socketpair's creator as well as our current parent.
bool ld_move_parent(void) {
    pid_t parent = getppid();
    pid_t creator = 0;
    socklen_t len = sizeof(creator);
    char owner[PROC_PIDPATHINFO_MAXSIZE];
    char child[PROC_PIDPATHINFO_MAXSIZE];
    return parent > 1 &&
           getsockopt(STDIN_FILENO, SOL_LOCAL, LOCAL_PEERPID, &creator, &len) == 0 &&
           creator == parent &&
           proc_pidpath(parent, owner, sizeof(owner)) > 0 &&
           proc_pidpath(getpid(), child, sizeof(child)) > 0 &&
           strcmp(owner, child) == 0;
}

typedef struct {
    uint32_t id;
    uint32_t serial;
    int32_t x;
    int32_t y;
} DisplayOrigin;

// Only the process's own single-mode extensions can be moved. Never configure
// physical monitors, mirroring, modes, or permanent display preferences.
static int32_t move_extensions(const DisplayOrigin *origins, uint32_t count) {
    CGDisplayConfigRef config = NULL;
    CGError result = CGBeginDisplayConfiguration(&config);
    if (result != kCGErrorSuccess) {
        return result;
    }
    if (!ld_move_parent()) {
        CGCancelDisplayConfiguration(config);
        return kCGErrorInvalidOperation;
    }
    for (uint32_t index = 0; index < count; index++) {
        DisplayOrigin origin = origins[index];
        CGDirectDisplayID display = origin.id;
        if (!CGDisplayIsActive(display) || CGDisplayIsMain(display) ||
            CGDisplayIsBuiltin(display) || CGDisplayIsInMirrorSet(display) ||
            CGDisplayVendorNumber(display) != 0xF405 || CGDisplayModelNumber(display) != 1 ||
            CGDisplaySerialNumber(display) != origin.serial) {
            CGCancelDisplayConfiguration(config);
            return kCGErrorInvalidOperation;
        }
        result = CGConfigureDisplayOrigin(config, display, origin.x, origin.y);
        if (result != kCGErrorSuccess) {
            CGCancelDisplayConfiguration(config);
            return result;
        }
    }
    // App-only changes would be rolled back as soon as the helper exits.
    return CGCompleteDisplayConfiguration(config, kCGConfigureForSession);
}

int32_t ld_move_extensions(const DisplayOrigin *origins, uint32_t count) {
    @autoreleasepool {
        return move_extensions(origins, count);
    }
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
