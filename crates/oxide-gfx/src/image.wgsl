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
    // opacity, mode (0 image, 1 mask), how much it is shrunk (log2: the mipmap), tiled (1 across, 2 down, 3 both)
    @location(4) params: vec4<f32>,
    // A rounded rect that cuts it off, and its corners.
    @location(5) round: vec4<f32>,
    @location(6) radii: vec4<f32>,
    // How it is turned about its corner: what a step right and a step down are.
    @location(7) turn: vec4<f32>,
    // A rounded rect around it that cuts it off too, and its corners.
    @location(8) cut: vec4<f32>,
    @location(9) cut_radii: vec4<f32>,
};

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) round: vec4<f32>,
    @location(3) @interpolate(flat) clip: vec4<f32>,
    @location(4) @interpolate(flat) tint: vec4<f32>,
    @location(5) @interpolate(flat) params: vec4<f32>,
    @location(6) @interpolate(flat) radii: vec4<f32>,
    @location(7) @interpolate(flat) cut: vec4<f32>,
    @location(8) @interpolate(flat) cut_radii: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, inst: Inst) -> VOut {
    let s = g.scale;
    let r = inst.rect * s;
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let step = corner * r.zw;
    let p = r.xy + inst.turn.xy * step.x + inst.turn.zw * step.y;
    var out: VOut;
    out.pos = vec4<f32>(p.x / g.screen.x * 2.0 - 1.0, 1.0 - p.y / g.screen.y * 2.0, 0.0, 1.0);
    out.uv = mix(inst.uv.xy, inst.uv.zw, corner);
    out.round = inst.round * s;
    out.radii = inst.radii * s;
    out.cut = inst.cut * s;
    out.cut_radii = inst.cut_radii * s;
    // Clips that end in the middle of a pixel do so wherever they are scrolled to.
    out.clip = inst.clip * s - vec4<f32>(1.0 / 1024.0);
    out.tint = inst.tint;
    out.params = inst.params;
    return out;
}

fn sd_rrect(p: vec2<f32>, c: vec2<f32>, half: vec2<f32>, r: f32) -> f32 {
    let q = abs(p - c) - half + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// How much of the pixel at `p` a rounded rect leaves.
fn cut_off(p: vec2<f32>, rect: vec4<f32>, radii: vec4<f32>) -> f32 {
    if (all(radii <= vec4<f32>(0.0))) {
        return 1.0;
    }
    let half = rect.zw * 0.5;
    let c = rect.xy + half;
    // The corner this is nearest to.
    let right = p.x >= c.x;
    let r = select(select(radii.x, radii.y, right), select(radii.w, radii.z, right), p.y >= c.y);
    return clamp(0.5 - sd_rrect(p, c, half, min(r, min(half.x, half.y))), 0.0, 1.0);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    // `pos` is the middle of the pixel, exactly: places passed on from the corners would be
    // a little off, another way each time something scrolls.
    if (in.pos.x < in.clip.x || in.pos.y < in.clip.y || in.pos.x >= in.clip.z || in.pos.y >= in.clip.w) {
        discard;
    }
    let cov = cut_off(in.pos.xy, in.round, in.radii) * cut_off(in.pos.xy, in.cut, in.cut_radii);
    var uv = in.uv;
    let lod = in.params.z;
    // Where it isn't tiled, the other side doesn't show at the edges.
    let edge = min(0.5 * exp2(ceil(lod)) / vec2<f32>(textureDimensions(tex)), vec2<f32>(0.5));
    let tiled = vec2<bool>(in.params.w == 1.0 || in.params.w == 3.0, in.params.w >= 2.0);
    uv = select(clamp(uv, edge, 1.0 - edge), uv, tiled);
    let texel = textureSampleLevel(tex, samp, uv, lod);
    if (in.params.y > 0.5) {
        // Mask: the texture's alpha cuts out the (straight-alpha) tint colour.
        let a = texel.a * in.tint.a * in.params.x * cov;
        return vec4<f32>(in.tint.rgb * a, a);
    }
    // Texels are premultiplied.
    return texel * (in.params.x * cov);
}
