// SDF primitives in device pixels. Output is premultiplied alpha.

struct Globals {
    screen: vec2<f32>,
    scale: f32,
    _pad: f32,
};
@group(0) @binding(0) var<uniform> g: Globals;

struct Inst {
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) color2: vec4<f32>,
    @location(3) border_color: vec4<f32>,
    @location(4) clip: vec4<f32>,
    @location(5) params: vec4<f32>,
    @location(6) line: vec4<f32>,
};

// The nearest pixel edge. Halves always go up (`round` sends them to the even one), so that
// what is scrolled by whole pixels keeps its shape.
const NUDGE: f32 = 1.0 / 1024.0;
fn on_pixel(v: vec2<f32>) -> vec2<f32> {
    return floor(v + vec2<f32>(0.5 + NUDGE));
}

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(1) @interpolate(flat) rect: vec4<f32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) color2: vec4<f32>,
    @location(4) @interpolate(flat) border_color: vec4<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
    @location(6) @interpolate(flat) params: vec4<f32>,
    @location(7) @interpolate(flat) line: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, inst: Inst) -> VOut {
    let s = g.scale;
    let kind = inst.params.z;
    var r = inst.rect * s;
    var bw = 0.0;
    if (kind < 1.5 || kind > 3.5) {
        // Snap rect edges to the device pixel grid so hairlines stay crisp.
        let at = on_pixel(r.xy);
        r = vec4<f32>(at, on_pixel(r.xy + r.zw) - at);
        if (kind < 1.5 && inst.params.y > 0.0) {
            bw = max(1.0, round(inst.params.y * s));
        }
    }
    var pad = 1.0;
    if (kind > 1.5 && kind < 2.5) {
        pad = inst.params.w * s + 1.0;
        bw = inst.params.y;
    }
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let p = r.xy - vec2<f32>(pad) + corner * (r.zw + vec2<f32>(2.0 * pad));

    var out: VOut;
    out.pos = vec4<f32>(p.x / g.screen.x * 2.0 - 1.0, 1.0 - p.y / g.screen.y * 2.0, 0.0, 1.0);
    out.rect = r;
    out.color = inst.color;
    out.color2 = inst.color2;
    out.border_color = inst.border_color;
    if (kind > 1.5 && kind < 2.5) {
        // What the shadow leaves out, on the same pixels as the box itself.
        let h = inst.border_color * s;
        let at = on_pixel(h.xy);
        out.border_color = vec4<f32>(at, on_pixel(h.xy + h.zw) - at);
        out.color2 = inst.color2 * s;
    }
    if (kind > 3.5) {
        // The hole in an inner shadow, and its corners. A sharp one is on whole pixels.
        let h = inst.border_color * s;
        let at = on_pixel(h.xy);
        out.border_color = select(h, vec4<f32>(at, on_pixel(h.xy + h.zw) - at), inst.params.w * s < 0.5);
        out.color2 = inst.color2 * s;
    }
    out.clip = inst.clip * s - vec4<f32>(NUDGE);
    out.params = vec4<f32>(inst.params.x * s, bw, kind, inst.params.w * s);
    out.line = inst.line * s;
    return out;
}

// The radius of the corner `p` is nearest to (top-left, top-right, bottom-right, bottom-left).
fn corner_radius(p: vec2<f32>, c: vec2<f32>, radii: vec4<f32>, half: vec2<f32>) -> f32 {
    var r = radii.x;
    if (p.x >= c.x && p.y < c.y) {
        r = radii.y;
    } else if (p.x >= c.x && p.y >= c.y) {
        r = radii.z;
    } else if (p.x < c.x && p.y >= c.y) {
        r = radii.w;
    }
    return min(r, min(half.x, half.y));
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
    let kind = in.params.z;
    let half = in.rect.zw * 0.5;
    let c = in.rect.xy + half;
    // Rects and shadows carry per-corner radii in `line`.
    let radius = corner_radius(in.pos.xy, c, in.line, half);

    if (kind < 1.5) {
        let d = sd_rrect(in.pos.xy, c, half, radius);
        let cov = clamp(0.5 - d, 0.0, 1.0);
        var t = 0.0;
        if (kind < 0.5) {
            t = clamp((in.pos.x - in.rect.x) / max(in.rect.z, 1.0), 0.0, 1.0);
        } else {
            t = clamp((in.pos.y - in.rect.y) / max(in.rect.w, 1.0), 0.0, 1.0);
        }
        let fill = mix(in.color, in.color2, t);
        let bw = in.params.y;
        var bm = 0.0;
        if (bw > 0.0) {
            bm = clamp(d + bw + 0.5, 0.0, 1.0);
        }
        let b = in.border_color.a * bm;
        let rgb = in.border_color.rgb * b + fill.rgb * fill.a * (1.0 - b);
        let a = b + fill.a * (1.0 - b);
        return vec4<f32>(rgb, a) * cov;
    } else if (kind < 2.5) {
        let blur = max(in.params.w, 1.0);
        let d = sd_rrect(in.pos.xy, c, half, radius);
        var a = in.color.a * (1.0 - smoothstep(-blur, blur, d));
        if (in.params.y > 0.0) {
            let h = in.border_color.zw * 0.5;
            let hc = in.border_color.xy + h;
            a *= clamp(0.5 + sd_rrect(in.pos.xy, hc, h, corner_radius(in.pos.xy, hc, in.color2, h)), 0.0, 1.0);
        }
        return vec4<f32>(in.color.rgb * a, a);
    } else if (kind > 3.5) {
        // An inner shadow: the box, but for a hole.
        let blur = max(in.params.w, 0.5);
        let h = in.border_color.zw * 0.5;
        let hc = in.border_color.xy + h;
        // (Without a hole it is all shadow.)
        let d = select(sd_rrect(in.pos.xy, hc, h, corner_radius(in.pos.xy, hc, in.color2, h)), 1e6, min(h.x, h.y) <= 0.0);
        let cov = clamp(0.5 - sd_rrect(in.pos.xy, c, half, radius), 0.0, 1.0);
        let a = in.color.a * smoothstep(-blur, blur, d) * cov;
        return vec4<f32>(in.color.rgb * a, a);
    } else {
        let a = in.line.xy;
        let b = in.line.zw;
        let pa = in.pos.xy - a;
        let ba = b - a;
        let h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-4), 0.0, 1.0);
        let d = length(pa - ba * h) - in.params.w * 0.5;
        let cov = clamp(0.5 - d, 0.0, 1.0) * in.color.a;
        return vec4<f32>(in.color.rgb * cov, cov);
    }
}
