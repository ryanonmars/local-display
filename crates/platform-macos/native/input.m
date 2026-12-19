#import <CoreGraphics/CoreGraphics.h>

// A private event source owns the remote buttons. Never suppress events from
// the Mac's own mouse or keyboard, including during a synthetic left drag.
CGEventSourceRef ld_input_source(void) {
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStatePrivate);
    if (source) {
        CGEventSourceSetLocalEventsSuppressionInterval(source, 0);
        CGEventSourceSetLocalEventsFilterDuringSuppressionState(source,
            kCGEventFilterMaskPermitAllEvents, kCGEventSuppressionStateRemoteMouseDrag);
        CGEventSourceSetLocalEventsFilterDuringSuppressionState(source,
            kCGEventFilterMaskPermitAllEvents, kCGEventSuppressionStateSuppressionInterval);
    }
    return source;
}

bool ld_input_bounds(CGDirectDisplayID display, CGRect *bounds) {
    if (!display || !CGDisplayIsActive(display) || CGDisplayMirrorsDisplay(display)) return false;
    *bounds = CGDisplayBounds(display);
    return !CGRectIsEmpty(*bounds);
}

bool ld_input_cursor(CGPoint *point) {
    CGEventRef event = CGEventCreate(NULL);
    if (!event) return false;
    *point = CGEventGetLocation(event);
    CFRelease(event);
    return true;
}

bool ld_input_local_drag(void) {
    return CGEventSourceButtonState(kCGEventSourceStateHIDSystemState, kCGMouseButtonLeft)
        || CGEventSourceButtonState(kCGEventSourceStateHIDSystemState, kCGMouseButtonRight);
}

// Keep the event vocabulary closed. No peer-supplied Quartz type, flags,
// target PID or key code ever reaches the event APIs.
bool ld_input_post(CGEventSourceRef source, CGDirectDisplayID display, CGPoint point,
                   uint8_t kind, bool right, uint8_t clicks, int32_t dx, int32_t dy) {
    CGRect bounds;
    if (!source || !CGPreflightPostEventAccess()) return false;
    if (!ld_input_bounds(display, &bounds) || !CGRectContainsPoint(bounds, point)) {
        // Only a release of an existing synthetic press may outlive its
        // assigned display. Release in place if WindowServer removed it.
        if (kind != 2 || !ld_input_cursor(&point)) return false;
    }
    CGEventRef event;
    if (kind == 4) {
        event = CGEventCreateScrollWheelEvent2(source, kCGScrollEventUnitPixel, 2, dy, dx, 0);
        if (!event) return false;
        CGEventSetLocation(event, point);
    } else {
        CGEventType type;
        switch (kind) {
            case 0: type = kCGEventMouseMoved; break;
            case 1: type = right ? kCGEventRightMouseDown : kCGEventLeftMouseDown; break;
            case 2: type = right ? kCGEventRightMouseUp : kCGEventLeftMouseUp; break;
            case 3: type = right ? kCGEventRightMouseDragged : kCGEventLeftMouseDragged; break;
            default: return false;
        }
        event = CGEventCreateMouseEvent(source, type, point,
                                        right ? kCGMouseButtonRight : kCGMouseButtonLeft);
        if (!event) return false;
        CGEventSetIntegerValueField(event, kCGMouseEventClickState, clicks);
        CGEventSetIntegerValueField(event, kCGMouseEventDeltaX, dx);
        CGEventSetIntegerValueField(event, kCGMouseEventDeltaY, dy);
    }
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
    return true;
}
