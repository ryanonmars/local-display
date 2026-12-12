// --bench-capture never opens a socket. Only explicit debug encode arms start VT.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import "capture_settings.h"
#import "capture_tag.h"
#import <IOSurface/IOSurface.h>

#ifdef LD_ENCODER_TRIAL
int ld_bench_encoder(uint32_t, uint32_t, uint32_t, uint32_t, NSString *);
#endif

typedef struct {
    double arrival;
    double pts;
    double display;
    size_t idleBefore;
    double ready, finish;
    uint32_t surface, tag;
} CaptureTime;

static double host_seconds(void) { return CMTimeGetSeconds(CMClockGetTime(CMClockGetHostTimeClock())); }

API_AVAILABLE(macos(12.3))
@interface LDCaptureProbe : NSObject <SCStreamOutput, SCStreamDelegate> {
  @public
    // Accessed only on the sample queue (including reset and summarization).
    CaptureTime *samples;
    size_t count, capacity, idle, other, omitted;
    BOOL collecting, trace, readTag, retainOne;
    CVPixelBufferRef previous;
}
@property(atomic, strong) NSError *error;
@end

@implementation LDCaptureProbe
- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sample
                   ofType:(SCStreamOutputType)type {
    if (!collecting || type != SCStreamOutputTypeScreen) {
        return;
    }
    double arrival = host_seconds();
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSDictionary *metadata = attachments && CFArrayGetCount(attachments)
                                 ? (__bridge NSDictionary *)CFArrayGetValueAtIndex(attachments, 0)
                                 : nil;
    NSNumber *status = metadata[SCStreamFrameInfoStatus];
    if (status && status.integerValue == SCFrameStatusIdle) {
        idle++;
        return;
    }
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
    if (!status || status.integerValue != SCFrameStatusComplete || !CMTIME_IS_NUMERIC(pts) ||
        !CMSampleBufferDataIsReady(sample) || !CMSampleBufferGetImageBuffer(sample)) {
        other++;
        return;
    }
    if (count >= capacity) {
        omitted++;
        return;
    }
    NSNumber *display = metadata[SCStreamFrameInfoDisplayTime];
    samples[count++] = (CaptureTime){
        .arrival = arrival, .pts = CMTimeGetSeconds(pts),
        .display = display ? CMTimeGetSeconds(CMClockMakeHostTimeFromSystemUnits(display.unsignedLongLongValue)) : NAN,
        .idleBefore = idle};
    if (trace) {
        CaptureTime *entry = &samples[count - 1];
        entry->ready = host_seconds();
        CVPixelBufferRef pixels = CMSampleBufferGetImageBuffer(sample);
        IOSurfaceRef surface = CVPixelBufferGetIOSurface(pixels);
        entry->surface = surface ? IOSurfaceGetID(surface) : 0;
        if (readTag) entry->tag = ld_read_tag(pixels);
        if (retainOne) {
            CVPixelBufferRelease(previous);
            previous = CVPixelBufferRetain(pixels);
        }
        entry->finish = host_seconds();
    }
}
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    self.error = error;
}
- (void)dealloc {
    CVPixelBufferRelease(previous);
    free(samples);
}
@end

static int compare_ms(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

static void distribution(const char *name, double *values, size_t n) {
    if (!n) {
        printf(" %s=unavailable", name);
        return;
    }
    qsort(values, n, sizeof(*values), compare_ms);
    printf(" %s_ms_p50_p95_p99_max=%.2f/%.2f/%.2f/%.2f", name, values[(size_t)ceil(0.50 * n) - 1],
           values[(size_t)ceil(0.95 * n) - 1], values[(size_t)ceil(0.99 * n) - 1], values[n - 1]);
}

static void pump(double seconds) {
    NSDate *until = [NSDate dateWithTimeIntervalSinceNow:seconds];
    while ([until timeIntervalSinceNow] > 0) {
        @autoreleasepool {
            [[NSRunLoop mainRunLoop] runMode:NSDefaultRunLoopMode beforeDate:until];
        }
    }
}

API_AVAILABLE(macos(12.3))
static BOOL measure_phase(LDCaptureProbe *sink, dispatch_queue_t queue, const char *phase, double seconds) {
    double *values = calloc(sink->capacity, sizeof(double));
    if (!values) {
        return NO;
    }
    __block double start, end;
    dispatch_sync(queue, ^{
        sink->count = sink->idle = sink->other = sink->omitted = 0;
        sink->collecting = YES;
        start = host_seconds();
    });
    pump(seconds);
    dispatch_sync(queue, ^{
        end = host_seconds();
        sink->collecting = NO;
    });
    if (sink->trace) {
        printf("span %s %.9f %.9f %.9f\n", phase, start, end, NSDate.date.timeIntervalSince1970 - host_seconds());
        for (size_t i = 0; i < sink->count; ++i) {
            CaptureTime s = sink->samples[i];
            printf("sample %.9f %.9f %.9f %.9f %.9f %u %u %zu\n",
                   s.arrival, s.pts, s.display, s.ready, s.finish, s.surface, s.tag, s.idleBefore);
        }
    }
    size_t n = sink->count, k = 0, overTwo = 0, overThree = 0;
    printf("phase=%s seconds=%.3f complete=%zu idle=%zu other=%zu omitted=%zu complete_fps=%.2f", phase,
           end - start, n, sink->idle, sink->other, sink->omitted, n / (end - start));
    // Compare intervals on each clock separately. A delivery stall can coincide
    // with a long source PTS gap or with late delivery of regularly timed samples.
    size_t sourceStalls = 0, callbackOnlyStalls = 0, withIdle = 0;
    for (size_t i = 1; i < n; ++i) {
        CaptureTime a = sink->samples[i - 1], b = sink->samples[i];
        double gap = (b.arrival - a.arrival) * 1000;
        values[k++] = gap;
        overTwo += gap > 2000.0 / 60;
        if (gap > 3000.0 / 60) {
            overThree++;
            if (b.pts - a.pts > 0.050) {
                sourceStalls++;
            } else {
                callbackOnlyStalls++;
            }
            withIdle += b.idleBefore != a.idleBefore;
        }
    }
    printf(" delivery_gaps_over_50ms_with_source_gap=%zu without_source_gap=%zu with_idle=%zu",
           sourceStalls, callbackOnlyStalls, withIdle);
    // Include silence at either edge: an extended freeze can contain no callback.
    double leading = n ? sink->samples[0].arrival - start : end - start;
    double trailing = n ? end - sink->samples[n - 1].arrival : end - start;
    printf(" leading_silence_ms=%.2f trailing_silence_ms=%.2f", leading * 1000, trailing * 1000);
    distribution("delivery_gap", values, k);
    printf(" gaps_over_2_periods=%zu gaps_over_3_periods=%zu", overTwo, overThree);
    k = 0;
    for (size_t i = 1; i < n; ++i) {
        double gap = (sink->samples[i].pts - sink->samples[i - 1].pts) * 1000;
        if (gap > 0) {
            values[k++] = gap;
        }
    }
    distribution("source_pts_gap", values, k);
    size_t futureDisplayTimes = 0;
    k = 0;
    for (size_t i = 0; i < n; ++i) {
        double ms = (sink->samples[i].arrival - sink->samples[i].display) * 1000;
        if (isfinite(ms)) {
            values[k++] = ms;
            futureDisplayTimes += ms < 0;
        }
    }
    // WindowServer can attach a display time later than callback entry.
    // Preserve the signed offset and its coverage instead of reporting it as frame age.
    distribution("callback_minus_display", values, k);
    printf(" display_times_missing=%zu display_times_ahead_of_callback=%zu\n", n - k, futureDisplayTimes);
    fflush(stdout);
    free(values);
    return sink.error == nil && sink->omitted == 0;
}

API_AVAILABLE(macos(12.3))
static int run_stream(SCDisplay *target, uint32_t width, uint32_t height, uint32_t seconds,
                      NSString *variant, BOOL matrix, CALayer *tile, NSRect area, CGFloat side) {
    LDCaptureProbe *sink = [LDCaptureProbe new];
    sink->capacity = (seconds + 2) * 240;
    sink->samples = calloc(sink->capacity, sizeof(CaptureTime));
    if (!sink->samples) {
        return 4;
    }
    SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:target excludingWindows:@[]];
    BOOL shortInterval = matrix && ([variant isEqualToString:@"short"] ||
                                    [variant isEqualToString:@"short-depth2"]);
    SCStreamConfiguration *settings = ld_stream_settings(width, height, 60, shortInterval);
    if (matrix) settings.showsCursor = NO;
    sink->trace = matrix;
    sink->readTag = matrix && ld_read_tags_enabled();
    dispatch_queue_attr_t attr = DISPATCH_QUEUE_SERIAL;
    if ([variant isEqualToString:@"unthrottled"]) {
        settings.minimumFrameInterval = kCMTimeZero;
    } else if ([variant isEqualToString:@"interactive"]) {
        attr = dispatch_queue_attr_make_with_qos_class(attr, QOS_CLASS_USER_INTERACTIVE, 0);
    } else if (matrix && ([variant isEqualToString:@"depth2"] || [variant isEqualToString:@"short-depth2"])) {
        settings.queueDepth = 2;
    } else if (matrix && [variant isEqualToString:@"bgra"]) {
        settings.pixelFormat = kCVPixelFormatType_32BGRA;
    } else if (matrix && [variant isEqualToString:@"retain"]) {
        sink->retainOne = YES;
    } else if ([variant isEqualToString:@"depth5"]) {
        settings.queueDepth = 5;
    } else if (!shortInterval && ![variant isEqualToString:@"baseline"]) {
        fprintf(stderr, "Unknown capture benchmark configuration.\n");
        return 5;
    }
    printf("capture_variant=%s depth=%ld\n", variant.UTF8String, (long)settings.queueDepth);
    SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:settings delegate:sink];
    dispatch_queue_t queue = dispatch_queue_create("local-display.capture-probe", attr);
    NSError *error = nil;
    if (![stream addStreamOutput:sink type:SCStreamOutputTypeScreen sampleHandlerQueue:queue error:&error]) {
        fprintf(stderr, "SCStream output: %s\n", error.localizedDescription.UTF8String);
        return 5;
    }

    dispatch_semaphore_t started = dispatch_semaphore_create(0);
    [stream startCaptureWithCompletionHandler:^(NSError *error) {
        if (error) {
            sink.error = error;
        }
        dispatch_semaphore_signal(started);
    }];
    BOOL running =
        !dispatch_semaphore_wait(started, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) && !sink.error;
    BOOL success = NO;
    if (running && matrix) {
        pump(1);
        success = measure_phase(sink, queue, variant.UTF8String, seconds) && sink->count >= 2;
    } else if (running) {
        pump(1);
        success = measure_phase(sink, queue, "static", 5);
        if (success) {
            CABasicAnimation *motion = [CABasicAnimation animationWithKeyPath:@"transform.translation.x"];
            motion.fromValue = @0;
            motion.toValue = @(area.size.width - side);
            motion.duration = 1.5;
            motion.autoreverses = YES;
            motion.repeatCount = HUGE_VALF;
            motion.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionLinear];
            [tile addAnimation:motion forKey:@"benchmark-motion"];
            [CATransaction flush];
            pump(1);
            success = measure_phase(sink, queue, "continuous_motion", seconds) && sink->count >= 2;
        }
    }
    dispatch_semaphore_t stopped = dispatch_semaphore_create(0);
    [stream stopCaptureWithCompletionHandler:^(NSError *error) {
        if (error) {
            sink.error = error;
        }
        dispatch_semaphore_signal(stopped);
    }];
    BOOL didStop = !dispatch_semaphore_wait(stopped, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
    if (sink.error) {
        fprintf(stderr, "SCStream: %s\n", sink.error.localizedDescription.UTF8String);
    }
    return success && didStop && !sink.error ? 0 : 6;
}

API_AVAILABLE(macos(12.3))
static int run_capture_probe(uint32_t displayID, uint32_t width, uint32_t height, uint32_t seconds) {
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
    [NSApp finishLaunching];
    NSScreen *screen = nil;
    for (NSScreen *candidate in NSScreen.screens) {
        if ([candidate.deviceDescription[@"NSScreenNumber"] unsignedIntValue] == displayID) {
            screen = candidate;
        }
    }
    if (!screen || displayID == CGMainDisplayID() || CGDisplayIsInMirrorSet(displayID)) {
        return 1;
    }
    NSRect area = NSInsetRect(screen.frame, screen.frame.size.width / 8, screen.frame.size.height / 8);
    NSWindow *window = [[NSWindow alloc] initWithContentRect:area
                                                   styleMask:NSWindowStyleMaskBorderless
                                                     backing:NSBackingStoreBuffered
                                                       defer:NO];
    window.releasedWhenClosed = NO;
    window.backgroundColor = NSColor.darkGrayColor;
    window.contentView.wantsLayer = YES;
    CALayer *tile = [CALayer layer];
    tile.backgroundColor = NSColor.orangeColor.CGColor;
    CGFloat side = area.size.height * 0.3;
    tile.frame = CGRectMake(0, (area.size.height - side) / 2, side, side);
    [window.contentView.layer addSublayer:tile];
    [window orderFrontRegardless];
    pump(0.5);
    if ([window.screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue] != displayID) {
        [window close];
        return 2;
    }

    __block SCDisplay *target = nil;
    dispatch_semaphore_t listed = dispatch_semaphore_create(0);
    [SCShareableContent
        getShareableContentExcludingDesktopWindows:NO
                               onScreenWindowsOnly:YES
                                 completionHandler:^(SCShareableContent *content, NSError *err) {
                                     if (err) {
                                         fprintf(stderr, "ScreenCaptureKit enumeration: %s\n",
                                                 err.localizedDescription.UTF8String);
                                     }
                                     for (SCDisplay *entry in content.displays) {
                                         if (entry.displayID == displayID) {
                                             target = entry;
                                         }
                                     }
                                     dispatch_semaphore_signal(listed);
                                 }];
    if (dispatch_semaphore_wait(listed, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) || !target) {
        [window close];
        return 3;
    }

    NSString *matrix = NSProcessInfo.processInfo.environment[@"LOCAL_DISPLAY_CAPTURE_MATRIX"];
    NSArray<NSString *> *variants = matrix ? [matrix componentsSeparatedByString:@","]
        : @[NSProcessInfo.processInfo.environment[@"LOCAL_DISPLAY_CAPTURE_PROBE"] ?: @"baseline"];
    int status = 5;
    // External source drives the matrix, including a no-capture control.
    if (matrix) pump(2);
    if (variants.count <= 10 && (!matrix || seconds * variants.count <= 180)) {
        for (NSString *variant in variants) {
            @autoreleasepool {
                if (matrix && [variant isEqualToString:@"source"]) {
                    double start = host_seconds();
                    pump(seconds);
                    printf("span source %.9f %.9f %.9f\n", start, host_seconds(),
                           NSDate.date.timeIntervalSince1970 - host_seconds());
                    fflush(stdout);
                    status = 0;
#ifdef LD_ENCODER_TRIAL
                } else if (matrix && [@[@"encode", @"encode-short", @"encode-short-depth5"] containsObject:variant]) {
                    dispatch_group_t workers = dispatch_group_create();
                    __block int result = 6;
                    dispatch_group_async(workers, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                        @autoreleasepool {
                            result = ld_bench_encoder(displayID, width, height, seconds, variant);
                        }
                    });
                    while (dispatch_group_wait(workers, DISPATCH_TIME_NOW)) pump(0.02);
                    status = result;
#endif
                } else {
                    status = run_stream(target, width, height, seconds, variant, matrix != nil, tile, area, side);
                }
                if (status) break;
            }
        }
    }
    fflush(stdout);
    [tile removeAllAnimations];
    [window close];
    return status;
}

int ld_capture_probe(uint32_t displayID, uint32_t width, uint32_t height, uint32_t seconds) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            if (![NSThread isMainThread] || seconds < 5 || seconds > 120) {
                return 1;
            }
            return run_capture_probe(displayID, width, height, seconds);
        }
        return 1;
    }
}
