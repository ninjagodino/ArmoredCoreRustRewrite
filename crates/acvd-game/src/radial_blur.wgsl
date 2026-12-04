// Action-107 radial-blur shockwave (`FXParticleAppearance_RadialBlur`, 0x835b3658;
// `Sfx_BlurType1.fpo`). The 360 pixel shader runs an 8-iteration `tfetch2D` loop that marches
// the scene UV toward the effect origin by `mask * (centre - uv) / 8`, accumulates the samples,
// and scales the result by the appearance colour keys. `s1036`'s alpha is the radial mask and
// rides in the uniform as an 8x8 table (the texture is 64x64).
#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput

const MASK_N: u32 = 8u;

struct RadialBlurPass {
    center: vec2<f32>,
    radius: vec2<f32>,
    strength: f32,
    color: vec4<f32>,
    mask: array<vec4<f32>, 64>,
}

@group(0) @binding(0) var screen: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@group(0) @binding(2) var<uniform> pass: RadialBlurPass;

fn mask_at(uv: vec2<f32>) -> f32 {
    let p = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)) * f32(MASK_N);
    let i = vec2<u32>(min(floor(p), vec2<f32>(f32(MASK_N) - 1.0)));
    let f = fract(p);
    let x0 = i.x % MASK_N;
    let y0 = i.y % MASK_N;
    let x1 = (x0 + 1u) % MASK_N;
    let y1 = (y0 + 1u) % MASK_N;
    let a00 = pass.mask[y0 * MASK_N + x0].x;
    let a10 = pass.mask[y0 * MASK_N + x1].x;
    let a01 = pass.mask[y1 * MASK_N + x0].x;
    let a11 = pass.mask[y1 * MASK_N + x1].x;
    return mix(mix(a00, a10, f.x), mix(a01, a11, f.x), f.y);
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let base = textureSampleLevel(screen, screen_sampler, in.uv, 0.0);
    let energy = clamp(pass.strength, 0.0, 1.0) * clamp(pass.color.a, 0.0, 1.0);
    if energy <= 0.0001 {
        return base;
    }
    let d = (in.uv - pass.center) / max(pass.radius, vec2<f32>(0.0001));
    // s1036 fills the centre of its 64x64 page; map the authored radius to its disc.
    let m = mask_at(d * vec2<f32>(0.5) + vec2<f32>(0.5));
    if m <= 0.001 {
        return base;
    }
    // Sfx_BlurType1.fpo: eight samples marching from the pixel toward the effect origin.
    let delta = (pass.center - in.uv) * (energy * m / 8.0);
    var uv = in.uv;
    var accum = vec3<f32>(0.0);
    for (var i = 0; i < 8; i++) {
        accum += textureSampleLevel(
            screen,
            screen_sampler,
            clamp(uv, vec2<f32>(0.001), vec2<f32>(0.999)),
            0.0,
        ).rgb;
        uv += delta;
    }
    let blurred = accum * 0.125;
    let a = clamp(energy * m, 0.0, 1.0);
    return vec4<f32>(mix(base.rgb, blurred * pass.color.rgb, a), base.a);
}
