#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <dlfcn.h>
#import <math.h>

// Query the optional visibility API at runtime. Apple marks the symbol as no
// longer supported. A missing symbol must keep the cursor in the video.
typedef boolean_t (*Visibility)(void);
static Visibility visibilityFunction(void) {
    static Visibility visible;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ visible = (Visibility)dlsym(RTLD_DEFAULT, "CGCursorIsVisible"); });
    return visible;
}

bool ld_cursor_location(uint32_t display, uint16_t *x, uint16_t *y) {
    Visibility visible = visibilityFunction();
    if (!visible || !visible() || !CGDisplayIsActive(display)) return false;
    CGEventRef event = CGEventCreate(NULL);
    if (!event) return false;
    CGPoint point = CGEventGetLocation(event);
    CFRelease(event);
    CGRect bounds = CGDisplayBounds(display);
    if (CGRectIsEmpty(bounds) || point.x < CGRectGetMinX(bounds) || point.x >= CGRectGetMaxX(bounds)
        || point.y < CGRectGetMinY(bounds) || point.y >= CGRectGetMaxY(bounds)) return false;
    *x = (uint16_t)llround(65535 * (point.x - CGRectGetMinX(bounds)) / bounds.size.width);
    *y = (uint16_t)llround(65535 * (point.y - CGRectGetMinY(bounds)) / bounds.size.height);
    return true;
}

typedef void (*ShapeCallback)(void *, uint16_t, uint16_t, const float *, const uint8_t *);
void ld_request_cursor_shape(uint32_t display, bool requireInside, void *context, ShapeCallback callback) {
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            uint16_t x, y;
            if (requireInside && !ld_cursor_location(display, &x, &y)) {
                callback(context, 0, 0, NULL, NULL);
                return;
            }
            CGRect bounds = CGDisplayBounds(display);
            NSCursor *cursor = NSCursor.currentSystemCursor;
            NSImage *image = cursor.image;
            NSSize size = image.size;
            NSPoint hot = cursor.hotSpot;
            NSRect rect = NSMakeRect(0, 0, size.width, size.height);
            CGImageRef cg = [image CGImageForProposedRect:&rect context:nil hints:nil];
            if (!cg || !visibilityFunction() || CGRectIsEmpty(bounds) || !(size.width > 0 && size.height > 0)) {
                callback(context, 0, 0, NULL, NULL);
                return;
            }
            size_t w = CGImageGetWidth(cg), h = CGImageGetHeight(cg);
            double down = fmax(1, fmax(w, h) / 128.);
            w = MAX(1, lround(w / down));
            h = MAX(1, lround(h / down));
            CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            CGContextRef bitmap = CGBitmapContextCreate(NULL, w, h, 8, w * 4, space,
                                                        kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
            CGColorSpaceRelease(space);
            if (!bitmap) { callback(context, 0, 0, NULL, NULL); return; }
            CGContextDrawImage(bitmap, CGRectMake(0, 0, w, h), cg);
            float geometry[] = {size.width / bounds.size.width, size.height / bounds.size.height,
                                hot.x / bounds.size.width, hot.y / bounds.size.height};
            callback(context, (uint16_t)w, (uint16_t)h, geometry, CGBitmapContextGetData(bitmap));
            CGContextRelease(bitmap);
        }
    });
}
