// Coverage bytes are packed into a linear atlas. Each quad carries the original
// (unclipped) glyph origin and row stride, so clipping never rescales a mask.
@group(0) @binding(0) var<storage, read> masks: array<u32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) origin: vec2<i32>,
    @location(1) @interpolate(flat) mask: vec2<u32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vs_main(
    @builtin(vertex_index) vertex: u32,
    @location(0) bounds: vec4<f32>,
    @location(1) origin: vec2<i32>,
    @location(2) mask: vec2<u32>,
    @location(3) color: vec4<f32>,
) -> VertexOutput {
    // Triangle strip: top left, top right, bottom left, bottom right.
    let x = select(bounds.x, bounds.z, (vertex & 1u) != 0u);
    let y = select(bounds.y, bounds.w, (vertex & 2u) != 0u);
    return VertexOutput(vec4<f32>(x, y, 0.0, 1.0), origin, mask, color);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let stride = in.mask.y;
    if stride == 0u {
        return in.color;
    }
    let pixel = vec2<u32>(vec2<i32>(in.position.xy) - in.origin);
    let index = in.mask.x + pixel.y * stride + pixel.x;
    let byte = (masks[index / 4u] >> ((index % 4u) * 8u)) & 255u;
    return vec4<f32>(in.color.rgb, in.color.a * (f32(byte) / 255.0));
}
