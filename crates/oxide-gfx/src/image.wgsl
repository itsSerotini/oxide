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
    // opacity, mode (0 image, 1 mask, 2 and 3 the same through a filter), how much it is shrunk (log2: the mipmap;
    // through a filter: how blurred, in its pixels), tiled (1 across, 2 down, 3 both)
    @location(4) params: vec4<f32>,
    // A rounded rect that cuts it off, and its corners.
    @location(5) round: vec4<f32>,
    @location(6) radii: vec4<f32>,
    // How it is turned about its corner: what a step right and a step down are.
    @location(7) turn: vec4<f32>,
    // A rounded rect around it that cuts it off too, and its corners.
    @location(8) cut: vec4<f32>,
    @location(9) cut_radii: vec4<f32>,
    // What red, green and blue become.
    @location(10) red: vec4<f32>,
    @location(11) green: vec4<f32>,
    @location(12) blue: vec4<f32>,
    // A mask over it: how far along something is (across, down, more, whether there is one),
    // four places on that line, and how much is seen there.
    @location(13) along: vec4<f32>,
    @location(14) places: vec4<f32>,
    @location(15) seen: vec4<f32>,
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
    @location(9) @interpolate(flat) red: vec4<f32>,
    @location(10) @interpolate(flat) green: vec4<f32>,
    @location(11) @interpolate(flat) blue: vec4<f32>,
    @location(12) @interpolate(flat) along: vec4<f32>,
    @location(13) @interpolate(flat) places: vec4<f32>,
    @location(14) @interpolate(flat) seen: vec4<f32>,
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
    out.red = inst.red;
    out.green = inst.green;
    out.blue = inst.blue;
    out.along = inst.along;
    out.places = inst.places;
    out.seen = inst.seen;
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

// How much of what is at `t` on its line a mask lets through.
fn faded(t: f32, at: vec4<f32>, seen: vec4<f32>) -> f32 {
    var a = seen.x;
    for (var i = 1; i < 4; i++) {
        if (t >= at[i]) {
            a = seen[i];
        } else {
            if (t > at[i - 1]) {
                a = mix(seen[i - 1], seen[i], (t - at[i - 1]) / (at[i] - at[i - 1]));
            }
            break;
        }
    }
    return a;
}

// The texture blurred by `sigma` of its pixels. (What is much blurred is painted small.)
// `endless`: around it is what is at its edges, and it is read from mipmap `lod`.
fn blurred(uv: vec2<f32>, sigma: f32, endless: bool, lod: f32) -> vec4<f32> {
    let one = 1.0 / vec2<f32>(textureDimensions(tex));
    let step = max(0.7 * sigma, 0.5);
    var sum = vec4<f32>(0.0);
    var weights = 0.0;
    for (var j = -4; j <= 4; j++) {
        for (var i = -4; i <= 4; i++) {
            let d = vec2<f32>(f32(i), f32(j)) * step;
            let w = exp(-dot(d, d) / (2.0 * sigma * sigma));
            var at = uv + d * one;
            if (endless) {
                // Turned around at the edges, and never half of the pixel on the other side.
                let half = min(0.5 * exp2(ceil(lod)) * one, vec2<f32>(0.5));
                at = clamp(1.0 - abs(1.0 - abs(at)), half, 1.0 - half);
            }
            // Nothing is around it.
            if (all(at >= vec2<f32>(0.0)) && all(at <= vec2<f32>(1.0))) {
                sum += textureSampleLevel(tex, samp, at, lod) * w;
            }
            weights += w;
        }
    }
    return sum / weights;
}

fn painted(in: VOut) -> vec4<f32> {
    // `pos` is the middle of the pixel, exactly: places passed on from the corners would be
    // a little off, another way each time something scrolls.
    if (in.pos.x < in.clip.x || in.pos.y < in.clip.y || in.pos.x >= in.clip.z || in.pos.y >= in.clip.w) {
        discard;
    }
    var cov = cut_off(in.pos.xy, in.round, in.radii) * cut_off(in.pos.xy, in.cut, in.cut_radii);
    if (in.along.w > 0.5) {
        cov *= faded(dot(in.uv, in.along.xy) + in.along.z, in.places, in.seen);
    }
    var uv = in.uv;
    let lod = in.params.z;
    // Where it isn't tiled, the other side doesn't show at the edges.
    let edge = min(0.5 * exp2(ceil(lod)) / vec2<f32>(textureDimensions(tex)), vec2<f32>(0.5));
    let tiled = vec2<bool>(in.params.w == 1.0 || in.params.w == 3.0, in.params.w >= 2.0);
    uv = select(clamp(uv, edge, 1.0 - edge), uv, tiled);
    if (in.params.y > 1.5) {
        let sigma = in.params.z;
        var c: vec4<f32>;
        if (sigma > 0.05) {
            c = blurred(in.uv, sigma, in.params.y > 3.5, select(0.0, in.params.w, in.params.y > 3.5));
        } else {
            c = textureSampleLevel(tex, samp, in.uv, 0.0);
        }
        if (in.params.y > 2.5 && in.params.y < 3.5) {
            let a = c.a * in.tint.a * in.params.x * cov;
            return vec4<f32>(in.tint.rgb * a, a);
        }
        // The filter is for colours as they are without their alpha.
        let own = vec4<f32>(c.rgb / max(c.a, 1.0 / 1024.0), 1.0);
        let rgb = clamp(vec3<f32>(dot(in.red, own), dot(in.green, own), dot(in.blue, own)), vec3<f32>(0.0), vec3<f32>(1.0));
        return vec4<f32>(rgb * c.a, c.a) * (in.params.x * cov);
    }
    let texel = textureSampleLevel(tex, samp, uv, lod);
    if (in.params.y > 0.5) {
        // Mask: the texture's alpha cuts out the (straight-alpha) tint colour.
        let a = texel.a * in.tint.a * in.params.x * cov;
        return vec4<f32>(in.tint.rgb * a, a);
    }
    // Texels are premultiplied.
    return texel * (in.params.x * cov);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return painted(in);
}

// What is behind something that is mixed with it, pixel by pixel.
@group(2) @binding(0) var below: texture_2d<f32>;

fn lum(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.3, 0.59, 0.11));
}

fn with_lum(c: vec3<f32>, l: f32) -> vec3<f32> {
    let d = c + vec3<f32>(l - lum(c));
    let least = min(d.x, min(d.y, d.z));
    let most = max(d.x, max(d.y, d.z));
    var o = d;
    if (least < 0.0) {
        o = vec3<f32>(l) + (o - l) * l / max(l - least, 1e-5);
    }
    if (most > 1.0) {
        o = vec3<f32>(l) + (o - l) * (1.0 - l) / max(most - l, 1e-5);
    }
    return o;
}

fn sat(c: vec3<f32>) -> f32 {
    return max(c.x, max(c.y, c.z)) - min(c.x, min(c.y, c.z));
}

fn with_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let least = min(c.x, min(c.y, c.z));
    return (c - least) * s / max(sat(c), 1e-5);
}

// `b` behind, `s` in front: the numbers are those of `Blend`.
fn mixed(how: i32, b: vec3<f32>, s: vec3<f32>) -> vec3<f32> {
    let one = vec3<f32>(1.0);
    switch how {
        case 1: { return b * s; }
        case 2: { return b + s - b * s; }
        case 3: { return select(one - 2.0 * (one - b) * (one - s), 2.0 * b * s, b <= vec3<f32>(0.5)); }
        case 4: { return min(b, s); }
        case 5: { return max(b, s); }
        case 6: {
            let c = select(min(one, b / max(one - s, vec3<f32>(1e-5))), one, s >= one);
            return select(c, vec3<f32>(0.0), b <= vec3<f32>(0.0));
        }
        case 7: {
            let c = select(one - min(one, (one - b) / max(s, vec3<f32>(1e-5))), vec3<f32>(0.0), s <= vec3<f32>(0.0));
            return select(c, one, b >= one);
        }
        case 8: { return select(one - 2.0 * (one - b) * (one - s), 2.0 * b * s, s <= vec3<f32>(0.5)); }
        case 9: {
            let d = select(sqrt(b), ((16.0 * b - 12.0) * b + 4.0) * b, b <= vec3<f32>(0.25));
            return select(b + (2.0 * s - one) * (d - b), b - (one - 2.0 * s) * b * (one - b), s <= vec3<f32>(0.5));
        }
        case 10: { return abs(b - s); }
        case 11: { return b + s - 2.0 * b * s; }
        case 12: { return with_lum(with_sat(s, sat(b)), lum(b)); }
        case 13: { return with_lum(with_sat(b, sat(s)), lum(b)); }
        case 14: { return with_lum(s, lum(b)); }
        case 15: { return with_lum(b, lum(s)); }
        default: { return s; }
    }
}

@fragment
fn fs_mixed(in: VOut) -> @location(0) vec4<f32> {
    let s = painted(in);
    let b = textureLoad(below, vec2<i32>(in.pos.xy), 0);
    let how = i32(in.params.w + 0.5);
    if (how == 16) {
        return min(s + b, vec4<f32>(1.0));
    }
    let both = mixed(how, b.rgb / max(b.a, 1.0 / 1024.0), s.rgb / max(s.a, 1.0 / 1024.0));
    let rgb = s.rgb * (1.0 - b.a) + b.rgb * (1.0 - s.a) + s.a * b.a * clamp(both, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, s.a + b.a * (1.0 - s.a));
}
