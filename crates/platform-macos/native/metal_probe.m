#import <Foundation/Foundation.h>
#import <CoreVideo/CoreVideo.h>
#import <Metal/Metal.h>

#include <stdbool.h>
#include <stdio.h>

// The input is full-range NV12. These BT.709 coefficients also apply to the
// neutral-chroma synthetic frames used by this probe.
static NSString *const shader_source =
    @"#include <metal_stdlib>\n"
    @"using namespace metal;\n"
    @"struct Vertex { float4 position [[position]]; float2 uv; };\n"
    @"vertex Vertex video_vertex(uint index [[vertex_id]]) {\n"
    @"    float2 uv = float2((index << 1) & 2, index & 2);\n"
    @"    return {float4(2.0 * uv.x - 1.0, 1.0 - 2.0 * uv.y, 0, 1), uv};\n"
    @"}\n"
    @"fragment float4 video_fragment(Vertex in [[stage_in]], texture2d<float> y [[texture(0)]],\n"
    @"                               texture2d<float> cbcr [[texture(1)]]) {\n"
    @"    constexpr sampler sample_filter(address::clamp_to_edge, filter::linear);\n"
    @"    float luma = y.sample(sample_filter, in.uv).r;\n"
    @"    float2 chroma = cbcr.sample(sample_filter, in.uv).rg - (128.0 / 255.0);\n"
    @"    float3 color = luma + float3(1.5748 * chroma.y,\n"
    @"                                 -0.1873 * chroma.x - 0.4681 * chroma.y,\n"
    @"                                 1.8556 * chroma.x);\n"
    @"    return float4(clamp(color, 0.0, 1.0), 1.0);\n"
    @"}\n";

static id<MTLRenderPipelineState> make_pipeline(id<MTLDevice> device) {
    NSError *error;
    id<MTLLibrary> library = [device newLibraryWithSource:shader_source options:nil error:&error];
    if (library == nil) {
        fprintf(stderr, "Compile Metal shader failed (%s).\n", error.localizedDescription.UTF8String);
        return nil;
    }

    MTLRenderPipelineDescriptor *descriptor = [[MTLRenderPipelineDescriptor alloc] init];
    descriptor.vertexFunction = [library newFunctionWithName:@"video_vertex"];
    descriptor.fragmentFunction = [library newFunctionWithName:@"video_fragment"];
    descriptor.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
    id<MTLRenderPipelineState> pipeline = [device newRenderPipelineStateWithDescriptor:descriptor
                                                                               error:&error];
    if (pipeline == nil) {
        fprintf(stderr, "Create Metal render pipeline failed (%s).\n", error.localizedDescription.UTF8String);
    }
    return pipeline;
}

static CVMetalTextureRef texture_for_plane(CVMetalTextureCacheRef cache, CVPixelBufferRef pixels,
                                           size_t plane, MTLPixelFormat format) {
    CVMetalTextureRef plane_texture = NULL;
    CVReturn status = CVMetalTextureCacheCreateTextureFromImage(
        kCFAllocatorDefault, cache, pixels, NULL, format,
        CVPixelBufferGetWidthOfPlane(pixels, plane), CVPixelBufferGetHeightOfPlane(pixels, plane),
        plane, &plane_texture);
    if (status != kCVReturnSuccess) {
        fprintf(stderr, "Map decoded NV12 plane %zu to Metal failed (%d).\n", plane, status);
        return NULL;
    }
    return plane_texture;
}

static bool render_and_check(id<MTLDevice> device, id<MTLTexture> luma, id<MTLTexture> chroma) {
    enum { width = 128, height = 72, bytes_per_pixel = 4, stride = width * bytes_per_pixel };
    id<MTLRenderPipelineState> pipeline = make_pipeline(device);
    id<MTLCommandQueue> queue = [device newCommandQueue];
    if (pipeline == nil || queue == nil) {
        return false;
    }

    MTLTextureDescriptor *target = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                     width:width
                                                                                    height:height
                                                                                 mipmapped:NO];
    target.usage = MTLTextureUsageRenderTarget;
    target.storageMode = MTLStorageModePrivate;
    id<MTLTexture> rgba = [device newTextureWithDescriptor:target];
    id<MTLBuffer> readback = [device newBufferWithLength:stride * height
                                                options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> commands = [queue commandBuffer];
    if (rgba == nil || readback == nil || commands == nil) {
        fputs("Allocate Metal output resources failed.\n", stderr);
        return false;
    }

    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = rgba;
    pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> encoder = [commands renderCommandEncoderWithDescriptor:pass];
    if (encoder == nil) {
        fputs("Create Metal render command encoder failed.\n", stderr);
        return false;
    }
    [encoder setRenderPipelineState:pipeline];
    [encoder setFragmentTexture:luma atIndex:0];
    [encoder setFragmentTexture:chroma atIndex:1];
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [encoder endEncoding];

    // Readback belongs to the probe only. A receiver targets the window's drawable.
    id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
    if (blit == nil) {
        fputs("Create Metal readback encoder failed.\n", stderr);
        return false;
    }
    [blit copyFromTexture:rgba
              sourceSlice:0
              sourceLevel:0
             sourceOrigin:MTLOriginMake(0, 0, 0)
               sourceSize:MTLSizeMake(width, height, 1)
                 toBuffer:readback
        destinationOffset:0
   destinationBytesPerRow:stride
 destinationBytesPerImage:stride * height];
    [blit endEncoding];
    [commands commit];
    [commands waitUntilCompleted];
    if (commands.status != MTLCommandBufferStatusCompleted) {
        fprintf(stderr, "Metal GPU commands failed (%s).\n", commands.error.localizedDescription.UTF8String);
        return false;
    }

    const uint8_t *row = (const uint8_t *)readback.contents + (height / 2) * stride;
    const uint8_t *left = row + (width / 4) * bytes_per_pixel;
    const uint8_t *right = row + (width * 3 / 4) * bytes_per_pixel;
    for (size_t channel = 0; channel < 3; channel++) {
        if (abs((int)left[channel] - 36) > 12 || abs((int)right[channel] - 74) > 12) {
            return false;
        }
    }
    return left[3] == 255 && right[3] == 255;
}

bool display_probe_render_decoded_frame(CVPixelBufferRef pixels) {
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (device == nil) {
            fputs("Metal has no default GPU.\n", stderr);
            return false;
        }
        CVMetalTextureCacheRef cache;
        CVReturn status = CVMetalTextureCacheCreate(kCFAllocatorDefault, NULL, device, NULL, &cache);
        if (status != kCVReturnSuccess) {
            fprintf(stderr, "Create Core Video Metal texture cache failed (%d).\n", status);
            return false;
        }

        // Keep both Core Video texture wrappers alive until the GPU completes.
        CVMetalTextureRef luma_texture = texture_for_plane(cache, pixels, 0, MTLPixelFormatR8Unorm);
        CVMetalTextureRef chroma_texture = texture_for_plane(cache, pixels, 1, MTLPixelFormatRG8Unorm);
        bool rendered = false;
        if (luma_texture != NULL && chroma_texture != NULL) {
            id<MTLTexture> luma = CVMetalTextureGetTexture(luma_texture);
            id<MTLTexture> chroma = CVMetalTextureGetTexture(chroma_texture);
            IOSurfaceRef surface = CVPixelBufferGetIOSurface(pixels);
            if (surface != NULL && luma.iosurface == surface && chroma.iosurface == surface &&
                luma.iosurfacePlane == 0 && chroma.iosurfacePlane == 1) {
                rendered = render_and_check(device, luma, chroma);
            } else {
                fputs("Metal textures did not reuse the decoder's IOSurface planes.\n", stderr);
            }
        }

        if (luma_texture != NULL) {
            CFRelease(luma_texture);
        }
        if (chroma_texture != NULL) {
            CFRelease(chroma_texture);
        }
        CFRelease(cache);
        if (rendered) {
            printf("Metal rendered and verified decoded NV12 offscreen on %s using the same IOSurface planes.\n",
                   device.name.UTF8String);
        }
        return rendered;
    }
}
