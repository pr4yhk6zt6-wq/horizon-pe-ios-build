//! What the settings' automatic modes decide from each rendered frame: GPU Culling's Auto
//! (`autotune`) and Dynamic Resolution (`dynamic_resolution`).

use horizon_client::autotune::GpuCullingAuto;
use horizon_client::dynamic_resolution::{DynamicResolution, Pace};
use horizon_client::gfx::Renderer;
use horizon_client::graphics::{
    AUTO_PROFILE, GpuCullingMode, Graphics, auto_shader_scale, light_shader_pack,
};
use horizon_client::perf_overlay::FrameGraph;

/// One rendered frame of `r`, its CPU and whole time in milliseconds. `settled`: the player is
/// in a world that has loaded, the only frames either mode counts (a chunk load's slow frames
/// would read as a slow scene).
pub(super) fn observe(
    g: &Graphics,
    settled: bool,
    (culling, dynamic): (&mut GpuCullingAuto, &mut DynamicResolution),
    graph: &mut FrameGraph,
    r: &mut Renderer,
    (cpu_ms, frame_ms): (f32, f32),
    target_fps: u32,
) {
    // Auto's pack case runs Dynamic Resolution though the setting is off: the scale the pack
    // draws the world at is the GPU's to give, within what Auto promises it.
    let pack_auto = runs_the_pack_scale(g, r.shader_pack_kind().is_some());
    // The floor it works from: the player's Resolution Scale, which Auto's pack case lowers
    // to what the pack needs (`auto_shader_scale`), never past the player's own.
    let floor = if pack_auto {
        ((auto_shader_scale() * 100.0) as u32).min(g.resolution_scale)
    } else {
        g.resolution_scale
    };
    // The performance overlay names the scale while it moves on its own.
    graph.dynamic_scale = (g.dynamic_resolution || pack_auto).then(|| dynamic.scale(floor));
    if !settled {
        return;
    }
    let gpu_ms = r.gpu_times.last().copied();
    // GPU Culling's Auto, only where it can be switched.
    if g.gpu_culling == GpuCullingMode::Auto
        && horizon_client::graphics::gpu_culling_offer()
            .reason()
            .is_none()
        && let Some(on) = culling.observe(cpu_ms, gpu_ms, frame_ms)
    {
        log::info!(
            "Horizon: GPU Culling Auto turns it {} ({})",
            if on { "on" } else { "off" },
            culling.state()
        );
        if r.set_gpu_culling(on).is_err() {
            culling.reset();
        }
    }
    // Dynamic Resolution: gentle while a shader pack runs (its history starts over at each
    // change), quick for Horizon's own renderer. The target is the player's, less what the
    // thermal governor has taken off it (`runtime/thermal.rs`).
    if g.dynamic_resolution || pack_auto {
        let pace = if r.shader_pack_kind().is_some() {
            Pace::Gentle
        } else {
            Pace::Quick
        };
        if let Some(scale) = dynamic.observe(gpu_ms, frame_ms, floor, target_fps, pace) {
            // Debug only: it changes as often as the scene does, which would flood the log.
            log::debug!("Horizon: Dynamic Resolution sets the world to {scale}%");
            // Auto's pack case holds the player's Resolution Scale as the top: the scale
            // rises to it and no further.
            let scale = if pack_auto {
                scale.min(g.resolution_scale)
            } else {
                scale
            };
            apply_world_post(r, g, scale);
        }
    }
}

/// Whether Dynamic Resolution runs the pack's scale though the setting is off: a phone's Auto
/// profile over a pack that isn't a light one. A computer keeps the scale the player picked,
/// and so does a light pack (`light_shader_pack`).
fn runs_the_pack_scale(g: &Graphics, pack_running: bool) -> bool {
    g.dynamic_resolution
        || (crate::PHONE
            && pack_running
            && g.shader_profile == AUTO_PROFILE
            && !light_shader_pack(&g.shader_pack))
}

/// The world's resolution scale in percent: Dynamic Resolution's where it runs, else the
/// setting's, never below the floor `floor` (the player's Resolution Scale, or Auto's for its
/// pack's case).
pub(super) fn world_scale(g: &Graphics, dynamic: &DynamicResolution, floor: u32) -> u32 {
    if g.dynamic_resolution || floor < g.resolution_scale {
        dynamic.scale(floor)
    } else {
        g.resolution_scale
    }
}

/// The world's post-processing settings, at the resolution scale `scale` (percent).
pub(super) fn apply_world_post(r: &mut Renderer, g: &Graphics, scale: u32) {
    r.set_world_post(
        scale as f32 / 100.0,
        g.fxaa,
        g.taa,
        g.upscaling.ratio(),
        g.upscaling_sharpness as f32 / 100.0,
    );
}

#[cfg(test)]
mod pack_scale_tests {
    use super::*;

    #[test]
    fn a_phone_s_auto_pack_runs_the_scale_without_the_setting() {
        let mut g = Graphics::default();
        g.dynamic_resolution = false;
        g.shader_profile = AUTO_PROFILE.to_owned();
        g.shader_pack = "BSL".to_owned();
        assert_eq!(runs_the_pack_scale(&g, true), crate::PHONE);
        // A light pack keeps the player's resolution, and so does another profile's.
        g.shader_pack = "StarlingVisuals 8".to_owned();
        assert!(!runs_the_pack_scale(&g, true));
        g.shader_pack = "BSL".to_owned();
        g.shader_profile = "high".to_owned();
        assert!(!runs_the_pack_scale(&g, true));
        assert!(!runs_the_pack_scale(&g, false));
        // The setting's on: it runs whatever the pack and the profile are.
        g.dynamic_resolution = true;
        g.shader_profile = AUTO_PROFILE.to_owned();
        assert!(runs_the_pack_scale(&g, false));
    }

    #[test]
    fn the_pack_s_floor_is_auto_s_and_never_past_the_player_s() {
        let mut g = Graphics::default();
        g.resolution_scale = 100;
        g.shader_profile = AUTO_PROFILE.to_owned();
        g.shader_pack = "BSL".to_owned();
        let auto = (auto_shader_scale() * 100.0) as u32;
        let floor = if runs_the_pack_scale(&g, crate::PHONE) {
            auto.min(g.resolution_scale)
        } else {
            g.resolution_scale
        };
        assert!(floor <= g.resolution_scale);
        if crate::PHONE {
            assert_eq!(floor, auto);
        }
    }
}
