// One invocation writes a 4x2 tile into a packed NV12 surface.
// Each uint holds four bytes in little-endian order.
Texture2D<float4> desktop : register(t0);
SamplerState linearClamp : register(s0);
RWTexture2D<uint> packed : register(u0);

float3 pixel(uint2 xy) {
    float2 uv = (float2(xy) + 0.5) / float2(WIDTH, HEIGHT);
    float3 rgb = desktop.SampleLevel(linearClamp, uv, 0).rgb;
#if RED_LEVELS < 255
    float3 levels = float3(RED_LEVELS, GREEN_LEVELS, BLUE_LEVELS);
    rgb = round(rgb * levels) / levels;
#endif
    return rgb;
}

uint luma(float3 rgb) {
    return uint(round(16.0 + dot(rgb, float3(0.2126, 0.7152, 0.0722)) * 219.0));
}

uint chroma(float3 rgb) {
#if GRAY
    return 0x8080;
#else
    uint u = uint(round(128.0 + dot(rgb, float3(-0.114572, -0.385428, 0.5)) * 224.0));
    uint v = uint(round(128.0 + dot(rgb, float3(0.5, -0.454153, -0.045847)) * 224.0));
    return u | (v << 8);
#endif
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint2 base = id.xy * uint2(4, 2);
    if (base.x >= WIDTH || base.y >= HEIGHT) return;
    float3 left = 0, right = 0;
    [unroll] for (uint row = 0; row < 2; row++) {
        float3 a = pixel(base + uint2(0, row));
        float3 b = pixel(base + uint2(1, row));
        float3 c = pixel(base + uint2(2, row));
        float3 d = pixel(base + uint2(3, row));
        packed[uint2(id.x, base.y + row)] =
            luma(a) | (luma(b) << 8) | (luma(c) << 16) | (luma(d) << 24);
        left += a + b;
        right += c + d;
    }
    packed[uint2(id.x, HEIGHT + id.y)] = chroma(left * 0.25) | (chroma(right * 0.25) << 16);
}
