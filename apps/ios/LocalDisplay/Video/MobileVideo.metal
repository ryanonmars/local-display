#include <metal_stdlib>
using namespace metal;

struct VideoVertex {
    float4 position [[position]];
    float2 uv;
};

struct ColorConversion {
    float4 offsetAndScale;
    float4 colorMatrix;
};

vertex VideoVertex local_display_video_vertex(uint index [[vertex_id]], constant float2 &scale [[buffer(0)]]) {
    float2 uv = float2(index & 1, index >> 1);
    float2 position = (uv * float2(2.0, -2.0) + float2(-1.0, 1.0)) * scale;
    return { float4(position, 0.0, 1.0), uv };
}

fragment float4 local_display_video_fragment(
    VideoVertex input [[stage_in]], constant ColorConversion &conversion [[buffer(0)]],
    texture2d<float> luma [[texture(0)]], texture2d<float> chroma [[texture(1)]]
) {
    constexpr sampler sampleVideo(coord::normalized, address::clamp_to_edge, filter::linear);
    float y = (luma.sample(sampleVideo, input.uv).r - conversion.offsetAndScale.x)
        * conversion.offsetAndScale.y;
    float2 uv = (chroma.sample(sampleVideo, input.uv).rg - conversion.offsetAndScale.z)
        * conversion.offsetAndScale.w;
    float3 rgb = float3(
        y + conversion.colorMatrix.x * uv.y,
        y + conversion.colorMatrix.y * uv.x + conversion.colorMatrix.z * uv.y,
        y + conversion.colorMatrix.w * uv.x
    );
    return float4(saturate(rgb), 1.0);
}
