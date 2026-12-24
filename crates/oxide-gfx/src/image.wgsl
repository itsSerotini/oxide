// Textured quads: images, CSS backgrounds (tiled via repeat sampling) and masks.

struct Globals {
    screen: vec2<f32>,
    scale: f32,
    _pad: f32,
};
@group(0) @binding(0) var<uniform> g: Globals;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct Inst {
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) clip: vec4<f32>,
    @location(3) tint: vec4<f32>,
    // radius, opacity, mode (0 image, 1 mask), unused
    @location(4) params: vec4<f32>,
};

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) rect: vec4<f32>,
    @location(3) @interpolate(flat) clip: vec4<f32>,
    @location(4) @interpolate(flat) tint: vec4<f32>,
    @location(5) @interpolate(flat) params: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, inst: Inst) -> VOut {
    let s = g.scale;
    let r = inst.rect * s;
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let p = r.xy + corner * r.zw;
    var out: VOut;
    out.pos = vec4<f32>(p.x / g.screen.x * 2.0 - 1.0, 1.0 - p.y / g.screen.y * 2.0, 0.0, 1.0);
    out.uv = mix(inst.uv.xy, inst.uv.zw, corner);
    out.rect = r;
    // Clips that end in the middle of a pixel do so wherever they are scrolled to.
    out.clip = inst.clip * s - vec4<f32>(1.0 / 1024.0);
    out.tint = inst.tint;
    out.params = vec4<f32>(inst.params.x * s, inst.params.y, inst.params.z, 0.0);
    return out;
}

fn sd_rrect(p: vec2<f32>, c: vec2<f32>, half: vec2<f32>, r: f32) -> f32 {
    let q = abs(p - c) - half + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    // `pos` is the middle of the pixel, exactly: places passed on from the corners would be
    // a little off, another way each time something scrolls.
    if (in.pos.x < in.clip.x || in.pos.y < in.clip.y || in.pos.x >= in.clip.z || in.pos.y >= in.clip.w) {
        discard;
    }
    var cov = 1.0;
    if (in.params.x > 0.0) {
        let half = in.rect.zw * 0.5;
        let d = sd_rrect(in.pos.xy, in.rect.xy + half, half, min(in.params.x, min(half.x, half.y)));
        cov = clamp(0.5 - d, 0.0, 1.0);
    }
    let texel = textureSample(tex, samp, in.uv);
    if (in.params.z > 0.5) {
        // Mask: the texture's alpha cuts out the (straight-alpha) tint colour.
        let a = texel.a * in.tint.a * in.params.y * cov;
        return vec4<f32>(in.tint.rgb * a, a);
    }
    // Texels are premultiplied.
    return texel * (in.params.y * cov);
}
