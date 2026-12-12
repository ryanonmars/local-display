// A separate motion source for a leased test display. The middle scanline
// carries a guarded 16-bit sequence number and its complement, independently
// readable from an NV12 or BGRA capture without saving any desktop imagery.
// clang -O2 -fobjc-arc -framework AppKit -framework Metal -framework QuartzCore tagged-motion.m -o tagged-motion
#import <AppKit/AppKit.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>

static NSString *const shader =
    @"#include <metal_stdlib>\nusing namespace metal;\n"
     "vertex float4 vertexMain(uint id [[vertex_id]]) {"
     "return float4(id==1 ? 3.0 : -1.0, id==2 ? 3.0 : -1.0, 0.0, 1.0); }\n"
     "fragment float4 fragmentMain(float4 pixel [[position]], constant uint3 &args [[buffer(0)]]) {"
     "float2 uv=pixel.xy/float2(args.xy); uint n=args.z;"
     "if(abs(uv.y-0.5)<0.04) {"
     "uint idx=min(uint(uv.x*40),39u);"
     "uint word=idx<8 ? 0xa5u : (idx<24 ? n : ~n);"
     "uint shift=idx<8 ? idx : ((idx-8)%16);"
     "float y=float((word>>shift)&1u); return float4(y,y,y,1); }"
     "float x=fract(uv.x-float(n%120u)/120.0);"
     "float v=step(0.5,fract(x*8.0+floor(uv.y*10.0)*0.5));"
     "return mix(float4(.12,.15,.19,1),float4(.91,.55,.34,1),v); }";

API_AVAILABLE(macos(14.0))
@interface Source : NSObject {
  @public
    CAMetalLayer *layer;
    id<MTLCommandQueue> queue;
    id<MTLRenderPipelineState> pipeline;
    unsigned number;
    bool lateOnce, drainOnce, phaseTest, holdPresentation, releaseBacklog;
}
- (void)tick:(CADisplayLink *)link;
@end

@implementation Source
- (void)tick:(CADisplayLink *)link {
    @autoreleasepool {
        if (number >= UINT16_MAX) return;
        double entry = CACurrentMediaTime();
        unsigned seq = ++number;
        // Deliberate, recorded source intervention. No duplicated frame
        // and no change to the capture tool, refresh rate or receiver.
        if ((drainOnce && seq == 480) ||
            (phaseTest && (seq == 280 || seq == 281)) ||
            (releaseBacklog && seq == 670)) {
            printf("miss %u %.9f\n", seq, entry);
            return;
        }
        id<CAMetalDrawable> drawable = [layer nextDrawable];
        double acquired = CACurrentMediaTime();
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        if (!drawable || !cb) {
            printf("miss %u %.9f\n", seq, entry);
            return;
        }
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = drawable.texture;
        pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTLRenderCommandEncoder> encoder = [cb renderCommandEncoderWithDescriptor:pass];
        [encoder setRenderPipelineState:pipeline];
        const uint32_t args[4] = {(uint32_t)drawable.texture.width, (uint32_t)drawable.texture.height, seq, 0};
        [encoder setFragmentBytes:args length:sizeof(args) atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [encoder endEncoding];
        [drawable addPresentedHandler:^(id<MTLDrawable> frame) {
            printf("shown %u %.9f %.9f\n", seq, frame.presentedTime, CACurrentMediaTime());
        }];
        [cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
            printf("gpu %u %.9f %.9f %ld\n", seq, done.GPUStartTime, done.GPUEndTime, (long)done.status);
        }];
        if (phaseTest && seq == 440) {
            // Same manual presentation path in all three arms. Commit GPU
            // work early. Only the challenged arms defer the present call.
            // This blocks the synthetic producer once, never the host.
            [cb commit];
            [cb waitUntilScheduled];
            if (holdPresentation) {
                double remaining = link.targetTimestamp - CACurrentMediaTime();
                if (remaining > 0) [NSThread sleepForTimeInterval:remaining];
            }
            [drawable present];
        } else if (lateOnce && seq == 240) {
            // Ask for exactly one later refresh. A target is a request,
            // so analysis verifies whether the handler really moved.
            [cb presentDrawable:drawable atTime:link.targetTimestamp + 0.5 * (link.targetTimestamp - link.timestamp)];
            [cb commit];
        } else {
            [cb presentDrawable:drawable];
            [cb commit];
        }
        printf("submit %u %.9f %.9f %.9f %.9f %.9f\n", seq, entry, acquired, CACurrentMediaTime(),
               link.timestamp, link.targetTimestamp);
    }
}
@end

static bool still_active(CGDirectDisplayID display) {
    CGDirectDisplayID ids[64];
    uint32_t count = 0;
    if (CGGetActiveDisplayList(64, ids, &count) != kCGErrorSuccess) return false;
    for (uint32_t i = 0; i < count; i++) {
        if (ids[i] == display) return true;
    }
    return false;
}

int main(int argc, char **argv) {
    // Automated workload blocks can end on SIGTERM between ticks.
    setvbuf(stdout, NULL, _IOLBF, 0);
    @autoreleasepool {
        if (@available(macOS 14.0, *)) {
            if (argc != 3) return 1;
            // Explicit, short manual mirror calibration only. Does not
            // capture, connect, move the cursor or change any displays.
            bool reference = !strcmp(argv[1], "--optical-reference");
            CGDirectDisplayID display = reference ? CGMainDisplayID() : (uint32_t)strtoul(argv[1], NULL, 10);
            int seconds = atoi(argv[2]);
            // Sidecar may mirror at the OS level. Permit only the primary
            // source for explicit calibration. Automation stays extension-only.
            if (!display || (reference ? CGDisplayMirrorsDisplay(display) != kCGNullDirectDisplay
                                        : display == CGMainDisplayID() || CGDisplayIsInMirrorSet(display)) ||
                seconds < 1 || seconds > (reference ? 20 : 600)) return 2;
            [NSApplication sharedApplication];
            [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
            [NSApp finishLaunching];
            NSScreen *screen = nil;
            for (NSScreen *s in NSScreen.screens) {
                if ([s.deviceDescription[@"NSScreenNumber"] unsignedIntValue] == display) screen = s;
            }
            if (!screen || (!reference && ![screen.localizedName hasPrefix:@"Local Display"])) return 3;
            NSWindow *window = [[NSWindow alloc] initWithContentRect:screen.frame styleMask:NSWindowStyleMaskBorderless
                                                             backing:NSBackingStoreBuffered defer:NO];
            window.releasedWhenClosed = NO;
            window.level = NSFloatingWindowLevel;
            window.ignoresMouseEvents = YES;
            Source *source = [Source new];
            id<MTLDevice> device = MTLCreateSystemDefaultDevice();
            source->layer = [CAMetalLayer layer];
            source->layer.device = device;
            // A source-only control. The virtual display, receiver, and SC
            // cadence are unchanged. Never enable this in a real renderer.
            NSString *mode = NSProcessInfo.processInfo.environment[@"LOCAL_DISPLAY_SOURCE_MODE"] ?: @"default";
            if ([mode isEqualToString:@"immediate"]) source->layer.displaySyncEnabled = NO;
            else if ([mode isEqualToString:@"double"]) source->layer.maximumDrawableCount = 2;
            else if ([mode isEqualToString:@"late"] || [mode isEqualToString:@"late-drain"]) {
                source->lateOnce = true;
                source->drainOnce = [mode isEqualToString:@"late-drain"];
            } else if ([mode isEqualToString:@"phase-control"] || [mode isEqualToString:@"phase-delayed"] ||
                       [mode isEqualToString:@"phase-recover"]) {
                source->phaseTest = true;
                source->holdPresentation = ![mode isEqualToString:@"phase-control"];
                source->releaseBacklog = [mode isEqualToString:@"phase-recover"];
                // Only vary the test producer's surface budget. Keep display
                // sync enabled and leave the capture/receiver queues alone.
                NSString *budget = NSProcessInfo.processInfo.environment[@"LOCAL_DISPLAY_PHASE_DRAWABLES"];
                if (budget != nil) {
                    if (![budget isEqualToString:@"2"] && ![budget isEqualToString:@"3"]) return 1;
                    source->layer.maximumDrawableCount = budget.integerValue;
                    if (source->layer.maximumDrawableCount != (NSUInteger)budget.integerValue) return 1;
                }
            } else if (![mode isEqualToString:@"default"]) return 1;
            fprintf(stderr, "source_mode=%s sync=%d drawable_count=%lu\n", mode.UTF8String,
                    source->layer.displaySyncEnabled, (unsigned long)source->layer.maximumDrawableCount);
            source->layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
            source->layer.contentsScale = screen.backingScaleFactor;
            source->layer.drawableSize = [screen convertRectToBacking:screen.frame].size;
            source->queue = [device newCommandQueue];
            NSError *error = nil;
            id<MTLLibrary> library = [device newLibraryWithSource:shader options:nil error:&error];
            if (!library) { NSLog(@"%@", error); return 4; }
            MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
            desc.vertexFunction = [library newFunctionWithName:@"vertexMain"];
            desc.fragmentFunction = [library newFunctionWithName:@"fragmentMain"];
            desc.colorAttachments[0].pixelFormat = source->layer.pixelFormat;
            source->pipeline = [device newRenderPipelineStateWithDescriptor:desc error:&error];
            if (!source->pipeline || !source->queue) return 5;
            window.contentView.layer = source->layer;
            window.contentView.wantsLayer = YES;
            [window orderFrontRegardless];
            if (window.screen != screen) return 6;
            CADisplayLink *link = [screen displayLinkWithTarget:source selector:@selector(tick:)];
            link.preferredFrameRateRange = CAFrameRateRangeMake(60, 60, 60);
            [link addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
            NSDate *until = [NSDate dateWithTimeIntervalSinceNow:seconds];
            while (until.timeIntervalSinceNow > 0 && source->number < UINT16_MAX &&
                   window.screen == screen && still_active(display)) {
                @autoreleasepool {
                    [NSRunLoop.mainRunLoop runMode:NSDefaultRunLoopMode beforeDate:until];
                }
            }
            [link invalidate];
            [NSRunLoop.mainRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.2]];
            [window close];
            return source->number >= UINT16_MAX ? 8 : 0;
        }
        return 7;
    }
}
