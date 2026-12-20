static const float TEXT_INVERSE_GAMMA = 1.0 / 1.45;
static const uint32_t IMAGE_SLOT_NONE = 0xFFFFFFu;

struct GpuPrimitive {
    float2   pos;                    // 0..8 device pixels (x, y)
    float2   size;                   // 8..16 device pixels (w, h)
    uint32_t bg_color;               // 16..20 straight 0xRRGGBBAA
    uint32_t border_color;           // 20..24 straight 0xRRGGBBAA
    float    radius;                 // 24..28 corner radius (px)
    uint32_t shadow_blur;            // 28..32 f32 blur (px) bits in KIND 0 and 3, low 16 bits of dest_w and dest_h in KIND 2
    uint32_t clip_min_xy;            // 32..36 min_x | (min_y << 16)
    uint32_t clip_max_xy;            // 36..40 max_x | (max_y << 16)
    // 40..44 (kind << 24) | atlas byte offset in KIND 1, image slot in KIND 2 or IMAGE_SLOT_NONE, part in KIND 4
    uint32_t kind_and_offset;
    // 44..48 border width (px) in bits 0..7 and BORDER_* sides in bits 8..11 with 0 for all four, and in KIND 2 the
    // opacity in bits 12..19, the nearest sampler in bit 20 and the high 4 bits of dest_w and dest_h in bits 24..31
    uint32_t border_width_and_sides;
};

struct PushConstants {
    uint4*        prims;        // 8B: 64-bit GPU pointer (BufferDeviceAddress, with frame ring offset)
    uint32_t*     atlas;        // 8B: 64-bit GPU pointer of the 1D Font & Icon Atlas
    float2        viewport;     // 8B: Window width, height in device pixels
};

[[vk::push_constant]]
PushConstants pc;

[[vk::binding(0, 0)]] SamplerState linear_sampler;
[[vk::binding(1, 0)]] SamplerState nearest_sampler;
[[vk::binding(2, 0)]] Texture2D textures[];

GpuPrimitive read_primitive(uint32_t idx) {
    uint4 w0 = pc.prims[idx * 3u];
    uint4 w1 = pc.prims[idx * 3u + 1u];
    uint4 w2 = pc.prims[idx * 3u + 2u];
    GpuPrimitive p;
    p.pos = asfloat(w0.xy);
    p.size = asfloat(w0.zw);
    p.bg_color = w1.x;
    p.border_color = w1.y;
    p.radius = asfloat(w1.z);
    p.shadow_blur = w1.w;
    p.clip_min_xy = w2.x;
    p.clip_max_xy = w2.y;
    p.kind_and_offset = w2.z;
    p.border_width_and_sides = w2.w;
    return p;
}

struct VertexOutput {
    float4   sv_position  : SV_Position;
    float2   local_center : LOCAL_CENTER;
    nointerpolation uint32_t prim_idx : PRIM_IDX;
};

[shader("vertex")]
VertexOutput vs_main(uint32_t vertex_idx : SV_VertexID, uint32_t instance_idx : SV_InstanceID) {
    GpuPrimitive p = read_primitive(instance_idx);

    uint32_t kind = p.kind_and_offset >> 24u;
    float2 corner = float2(vertex_idx & 1u, (vertex_idx >> 1u) & 1u);
    float blur = asfloat(p.shadow_blur);
    float2 pad = ((kind == 0u && blur > 0.0) || kind == 3u)
        ? float2(max(blur, 0.5))
        : float2(0.0);
    float2 clip_min = float2(float(p.clip_min_xy & 0xFFFFu), float(p.clip_min_xy >> 16u));
    float2 clip_max = float2(float(p.clip_max_xy & 0xFFFFu), float(p.clip_max_xy >> 16u));
    float2 quad_min = max(p.pos - pad, clip_min);
    float2 quad_max = max(min(p.pos + p.size + pad, clip_max), quad_min);
    float2 pixel_pos = quad_min + corner * (quad_max - quad_min);

    VertexOutput out;
    out.sv_position = float4((pixel_pos / pc.viewport) * 2.0 - 1.0, 0.0, 1.0);
    out.local_center = pixel_pos - (p.pos + p.size * 0.5);
    out.prim_idx = instance_idx;
    return out;
}

float sdf_rounded_box(float2 p, float2 half_size, float r) {
    float clamped_r = clamp(r, 0.0, min(half_size.x, half_size.y));
    float2 q = abs(p) - half_size + clamped_r;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - clamped_r;
}

float sdf_border_inner_edge(float2 p, float2 half_size, float radius, float4 side_widths) {
    float2 widths = float2(p.x < 0.0 ? side_widths.w : side_widths.y, p.y < 0.0 ? side_widths.x : side_widths.z);
    float2 edge = half_size - widths;
    float2 corner_radii = max(float2(radius) - widths, float2(0.0));
    float2 k = abs(p) - (edge - corner_radii);
    if (k.x <= 0.0 || k.y <= 0.0 || min(corner_radii.x, corner_radii.y) == 0.0) {
        float2 q = abs(p) - edge;
        return min(max(q.x, q.y), 0.0) + length(max(q, 0.0));
    }
    float k1 = length(k / corner_radii);
    float k2 = length(k / (corner_radii * corner_radii));
    return k1 * (k1 - 1.0) / k2;
}

float4 unpack_raw(uint32_t c) {
    return float4(
        float((c >> 24u) & 0xFFu),
        float((c >> 16u) & 0xFFu),
        float((c >> 8u)  & 0xFFu),
        float(c & 0xFFu)
    ) * (1.0 / 255.0);
}

float4 unpack_premul(uint32_t c) {
    float4 s = unpack_raw(c);
    return float4(s.rgb * s.a, s.a);
}

uint32_t read_atlas_byte(uint32_t byte_idx) {
    uint32_t word = pc.atlas[byte_idx >> 2u];
    return (word >> ((byte_idx & 3u) * 8u)) & 0xFFu;
}

float4 sample_image(GpuPrimitive p, float2 local_center) {
    uint32_t fields = p.border_width_and_sides;
    float2 dest = max(float2(
        float((p.shadow_blur & 0xFFFFu) | (((fields >> 24u) & 0xFu) << 16u)),
        float((p.shadow_blur >> 16u) | ((fields >> 28u) << 16u))
    ), float2(1.0));
    // A box and a drawn size of another parity put the picture half a pixel toward the start, as the solver centers a child,
    // so its edges lie between two pixels and no pixel center falls on an edge
    float2 uv = (local_center + frac((p.size - dest) * 0.5)) / dest + 0.5;
    uint32_t slot = p.kind_and_offset & 0x00FFFFFFu;
    if (slot == IMAGE_SLOT_NONE || any(uv < 0.0) || any(uv > 1.0)) {
        return float4(0.0);
    }
    float2 uv_dx = float2(1.0 / dest.x, 0.0);
    float2 uv_dy = float2(0.0, 1.0 / dest.y);
    if ((fields & (1u << 20u)) != 0u) {
        return textures[NonUniformResourceIndex(slot)].SampleGrad(nearest_sampler, uv, uv_dx, uv_dy);
    }
    return textures[NonUniformResourceIndex(slot)].SampleGrad(linear_sampler, uv, uv_dx, uv_dy);
}

float4 blend_border(GpuPrimitive p, float4 card_pm, float dist, float fill_alpha, float2 local_center) {
    float border_width = float(p.border_width_and_sides & 0xFFu);
    if (border_width > 0.0) {
        uint32_t sides = (p.border_width_and_sides >> 8u) & 0xFu;
        float border_mask;
        if (sides == 0u) {
            border_mask = smoothstep(-0.5, 0.5, dist + border_width);
        } else {
            float radius = min(p.radius, min(p.size.x, p.size.y) * 0.5);
            float4 side_widths = border_width * float4(uint4(sides, sides >> 1u, sides >> 2u, sides >> 3u) & 1u);
            float inner_dist = sdf_border_inner_edge(local_center, p.size * 0.5, radius, side_widths);
            float inner_alpha = 1.0 - smoothstep(-0.5, 0.5, inner_dist);
            border_mask = saturate(1.0 - inner_alpha / fill_alpha);
        }
        float4 border_pm = unpack_premul(p.border_color) * border_mask;
        card_pm = border_pm + card_pm * (1.0 - border_pm.a);
    }
    return card_pm;
}

// Part 0 is the square over the hue in bg_color, part 1 the hues, part 2 bg_color over a checkerboard
float4 draw_color_field(GpuPrimitive p, float2 uv) {
    uint32_t part = p.kind_and_offset & 0x00FFFFFFu;
    float3 color = unpack_raw(p.bg_color).rgb;
    if (part == 0u) {
        return float4(lerp(float3(1.0), color, uv.x) * (1.0 - uv.y), 1.0);
    }
    if (part == 1u) {
        return float4(saturate(abs(frac(uv.x + float3(0.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0 - 3.0) - 1.0), 1.0);
    }
    float2 cell = floor(uv * p.size / (p.size.y * 0.5));
    float checker = frac((cell.x + cell.y) * 0.5) * 2.0;
    return float4(lerp(float3(lerp(1.0, 0.8, checker)), color, uv.x), 1.0);
}

[shader("fragment")]
float4 fs_main(VertexOutput input) : SV_Target0 {
    GpuPrimitive p = read_primitive(input.prim_idx);

    float2 frag_px = input.sv_position.xy;
    float2 clip_min = float2(float(p.clip_min_xy & 0xFFFFu), float(p.clip_min_xy >> 16u));
    float2 clip_max = float2(float(p.clip_max_xy & 0xFFFFu), float(p.clip_max_xy >> 16u));
    if (any(frag_px < clip_min) || any(frag_px >= clip_max)) {
        discard;
    }

    uint32_t kind = p.kind_and_offset >> 24u;
    uint32_t atlas_offset = p.kind_and_offset & 0x00FFFFFFu;

    // KIND 1: 1D Grayscale Glyph (Premultiplied output)
    if (kind == 1u) {
        int2 glyph_size = max(int2(p.size), int2(1));
        int2 local_px = clamp(int2(floor(frag_px - p.pos)), int2(0), glyph_size - int2(1));
        uint32_t byte_idx = atlas_offset + uint32_t(local_px.y * glyph_size.x + local_px.x);
        float coverage = float(read_atlas_byte(byte_idx)) * (1.0 / 255.0);
        float4 color = unpack_premul(p.bg_color);
        float luma = dot(unpack_raw(p.bg_color).rgb, float3(0.2126, 0.7152, 0.0722));
        // A driver that fuses this subtraction with the division by 255 lands a full pixel below 0, where pow is NaN
        float dark = 1.0 - pow(saturate(1.0 - coverage), TEXT_INVERSE_GAMMA);
        float light = pow(coverage, TEXT_INVERSE_GAMMA);
        return color * lerp(dark, light, luma);
    }

    // KIND 3 draws the shadow of a box outside the box, as the shadow term of KIND 0 does, so a translucent box drawn over
    // it shows what lies under the box
    float dist = sdf_rounded_box(input.local_center, p.size * 0.5, p.radius);
    float blur = asfloat(p.shadow_blur);
    if (kind == 3u) {
        float shadow_mask = 1.0 - smoothstep(-max(blur, 0.5), max(blur, 0.5), dist);
        return unpack_premul(p.bg_color) * (shadow_mask * smoothstep(-0.5, 0.5, dist));
    }

    float fill_alpha = 1.0 - smoothstep(-0.5, 0.5, dist);

    // KIND 4 and KIND 2 get separate tests, as one test of KIND 0 around both made the dashboard draw 1 % slower on the GPU.
    // Pass 4 leaves out a field with a side of 0
    if (kind == 4u) {
        return draw_color_field(p, input.local_center / p.size + 0.5) * fill_alpha;
    }
    // KIND 2 draws an image over bg_color in an SDF box with its border and opacity
    if (kind == 2u) {
        float4 image_pm = float4(0.0);
        if (fill_alpha > 0.0) {
            float4 texel = sample_image(p, input.local_center);
            image_pm = texel + unpack_premul(p.bg_color) * (1.0 - texel.a);
            image_pm = blend_border(p, image_pm, dist, fill_alpha, input.local_center);
        }
        float opacity = float((p.border_width_and_sides >> 12u) & 0xFFu) * (1.0 / 255.0);
        return image_pm * (fill_alpha * opacity);
    }

    // KIND 0 draws an SDF rounded box with its border and inline shadow
    float4 card_pm = float4(0.0);
    if (fill_alpha > 0.0) {
        card_pm = blend_border(p, unpack_premul(p.bg_color), dist, fill_alpha, input.local_center);
    }

    float shadow_a = (blur > 0.0)
        ? (1.0 - smoothstep(-blur, blur, dist)) * 0.4
        : 0.0;
    float4 shadow_pm = float4(0.0, 0.0, 0.0, shadow_a);

    return lerp(shadow_pm, card_pm, fill_alpha);
}
