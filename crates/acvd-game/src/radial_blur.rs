//! Action-107 radial-blur shockwave (`FXParticleAppearance_RadialBlur`).
//!
//! 360 chain: registry `0x83197ba0` -> appearance `0x831971b0` -> draw `0x835b3658`
//! (`FXParticleAppearance_RadialBlur.cpp`). The appearance is a screen-space filter, not a
//! world-space billboard: it samples the scene `8` times along the line to the effect origin
//! (`Sfx_BlurType1.fpo`: `tfetch2D` loop `a=001f0006`), masks the ring with `s1036`'s alpha
//! (`tf1<NormalSampler>`), and scales the accumulation by the appearance colour keys.
//!
//! The live marker is [`crate::sfx::RadialBlurFx`]; this pass projects its world origin and
//! authored 30->60 m radius into screen UV. `f0000766` drives slots 3/4 (radius), 5 (colour)
//! and 6 (strength 1.0 -> 0.2 -> 0) over the node's 0.083 s life, so High Boost and the
//! 303/304/305 QB flashes get the retail shockwave.

use bevy::asset::embedded_asset;
use bevy::core_pipeline::fullscreen_material::FullscreenMaterial;
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::core_pipeline::Core3dSystems;
use bevy::ecs::schedule::ScheduleConfigs;
use bevy::ecs::system::BoxedSystem;
use bevy::post_process::bloom::bloom;
use bevy::prelude::*;
use bevy::render::extract_component::ExtractComponent;
use bevy::render::render_resource::ShaderType;
use bevy::shader::ShaderRef;

use acvd_formats::tpf;
use acvd_formats::vfs::{self, Disc};

/// `s1036` is 64x64; an 8x8 CPU table is enough for its smooth radial alpha and rides in the
/// pass uniform like the heat-haze normal table.
const MASK_N: usize = 8;
const MASK_TABLE: usize = MASK_N * MASK_N;
const MASK_TEXTURE: &str = "s1036";
const MASK_PACK: &str = "model/sfx/sfx_t_01.tpf.dcx";

/// Per-camera action-107 pass. `mask` is `s1036`'s alpha sampled into an 8x8 table.
#[derive(Component, ExtractComponent, Clone, Copy, ShaderType)]
pub struct RadialBlurPass {
    /// Effect origin in screen UV (top-left origin, 0..1).
    center: Vec2,
    /// Projected authored radius along the camera right/up axes, in UV.
    radius: Vec2,
    /// Appearance slot 6 (1.0 -> 0.2 on f0000766).
    strength: f32,
    /// Appearance slot 5: `xyz` tint, `w` alpha ramp.
    color: Vec4,
    mask: [Vec4; MASK_TABLE],
}

impl Default for RadialBlurPass {
    fn default() -> Self {
        Self {
            center: Vec2::ZERO,
            radius: Vec2::ZERO,
            strength: 0.0,
            color: Vec4::ZERO,
            mask: fallback_mask_table(),
        }
    }
}

impl FullscreenMaterial for RadialBlurPass {
    fn fragment_shader() -> ShaderRef {
        "embedded://acvd_game/radial_blur.wgsl".into()
    }

    fn schedule_configs(system: ScheduleConfigs<BoxedSystem>) -> ScheduleConfigs<BoxedSystem> {
        // The 360 appearance runs in the transparent particle pass, before bloom and the
        // tone-map; keep it ahead of both Bevy post passes.
        system
            .in_set(Core3dSystems::PostProcess)
            .before(bloom)
            .before(tonemapping)
    }
}

#[derive(Resource)]
struct RadialBlurMask([Vec4; MASK_TABLE]);

pub struct RadialBlurPlugin {
    pub disc: Disc,
}

impl Plugin for RadialBlurPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "radial_blur.wgsl");
        let mask = load_mask(&self.disc).unwrap_or_else(|| {
            warn!("radial blur: {MASK_TEXTURE} not available, using the fallback disc mask");
            fallback_mask_table()
        });
        app.insert_resource(RadialBlurMask(mask))
            .add_plugins(crate::fullscreen_extra::ExtraFullscreenMaterialPlugin::<
                RadialBlurPass,
            >::default())
            .add_systems(PostUpdate, (ensure_pass, update_blur).chain());
    }
}

fn ensure_pass(
    mut commands: Commands,
    mask: Res<RadialBlurMask>,
    cams: Query<
        Entity,
        (
            With<Camera3d>,
            Without<RadialBlurPass>,
            Without<crate::env::WaterReflectionCamera>,
        ),
    >,
) {
    for e in &cams {
        commands.entity(e).insert(RadialBlurPass {
            mask: mask.0,
            ..default()
        });
    }
}

fn update_blur(
    mask: Res<RadialBlurMask>,
    mut cams: Query<
        (&GlobalTransform, &Camera, &mut RadialBlurPass),
        Without<crate::env::WaterReflectionCamera>,
    >,
    blurs: Query<(&GlobalTransform, &crate::sfx::RadialBlurFx)>,
) {
    for (cam_gt, camera, mut pass) in &mut cams {
        let mut best = RadialBlurPass {
            mask: mask.0,
            ..default()
        };
        let mut best_score = 0.0;
        for (bgt, b) in &blurs {
            if b.strength <= 0.0 || b.color.w <= 0.0 {
                continue;
            }
            let center = bgt.translation();
            let Some(c0) = project(camera, cam_gt, center) else {
                continue;
            };
            let right = cam_gt.rotation() * Vec3::X;
            let up = cam_gt.rotation() * Vec3::Y;
            let Some(cx) = project(camera, cam_gt, center + right * b.radius_x) else {
                continue;
            };
            let Some(cy) = project(camera, cam_gt, center + up * b.radius_y) else {
                continue;
            };
            let score = b.strength * b.color.w;
            if score > best_score {
                best_score = score;
                best.center = c0;
                best.radius = Vec2::new((cx - c0).length(), (cy - c0).length()).max(Vec2::splat(0.001));
                best.strength = b.strength;
                best.color = b.color;
            }
        }
        *pass = best;
    }
}

fn project(camera: &Camera, cam_gt: &GlobalTransform, p: Vec3) -> Option<Vec2> {
    let ndc = camera.world_to_ndc(cam_gt, p)?;
    if !(0.0..=1.0).contains(&ndc.z) {
        return None;
    }
    Some(Vec2::new(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5))
}

fn load_mask(disc: &Disc) -> Option<[Vec4; MASK_TABLE]> {
    let bytes = vfs::open(disc, MASK_PACK).ok()?;
    let pack = tpf::read(&bytes).ok()?;
    let tex = pack
        .textures
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(MASK_TEXTURE))?;
    let linear = tex.linear(pack.platform, &bytes, 16).ok()?;
    let rgba = tpf::decode_bc3(&linear, tex.width, tex.height).ok()?;
    let w = tex.width as usize;
    let h = tex.height as usize;
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }
    let mut table = [Vec4::ZERO; MASK_TABLE];
    for y in 0..MASK_N {
        for x in 0..MASK_N {
            let sx = ((x as f32 + 0.5) / MASK_N as f32 * w as f32) as usize;
            let sy = ((y as f32 + 0.5) / MASK_N as f32 * h as f32) as usize;
            let sx = sx.min(w - 1);
            let sy = sy.min(h - 1);
            let mut acc = 0.0;
            for dy in 0..2 {
                for dx in 0..2 {
                    let px = (sx + dx).min(w - 1);
                    let py = (sy + dy).min(h - 1);
                    acc += rgba[(py * w + px) * 4 + 3] as f32 / 255.0;
                }
            }
            table[y * MASK_N + x] = Vec4::new(acc * 0.25, 0.0, 0.0, 0.0);
        }
    }
    Some(table)
}

/// Analytic stand-in for `s1036`: a soft alpha disc filling the centre of the texture.
fn fallback_mask_table() -> [Vec4; MASK_TABLE] {
    let mut table = [Vec4::ZERO; MASK_TABLE];
    for y in 0..MASK_N {
        for x in 0..MASK_N {
            let u = (x as f32 + 0.5) / MASK_N as f32 * 2.0 - 1.0;
            let v = (y as f32 + 0.5) / MASK_N as f32 * 2.0 - 1.0;
            let r = (u * u + v * v).sqrt() / 0.82;
            let a = (1.0 - r).clamp(0.0, 1.0);
            table[y * MASK_N + x] = Vec4::new(a * a * (3.0 - 2.0 * a), 0.0, 0.0, 0.0);
        }
    }
    table
}
