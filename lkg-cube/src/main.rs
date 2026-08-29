//! A spinning cube, rendered live into the quilt.
//!
//!   lkg-cube [--fullscreen] [--connector DP-4] [--calibration f.json]
//!            [--views 11x6] [--quilt 4092x4092] [--focal 6.0] [--fov 40]
//!
//! Windowed by default. Drag the window onto the panel and fullscreen it
//! there, and the effect comes up - which is both more reliable than asking
//! the compositor to place a fresh window on a named output and the only
//! thing that works when the panel is not the focused one. `--fullscreen`
//! asks at map time for anyone who wants it and whose compositor obliges.
//!
//! The smallest thing that exercises the whole realtime path: discover the
//! panel and its calibration, open a fullscreen surface on it, and every
//! frame draw the scene once per view straight into a GPU-resident quilt,
//! which the lenticular pass then samples. No quilt ever touches the CPU,
//! no image is encoded, and nothing goes over a socket - the pixels are
//! written and read on the GPU inside one command buffer.
//!
//! That is the difference between this and `lkg-bridged`'s clients: they
//! hand over finished quilts, this *is* the thing that makes them. What a
//! game would do.
//!
//! Structure follows the mAId visualizer's: [`scene`] owns the cube - its
//! pipeline, its geometry, its cameras - and the display library owns the
//! device, swapchain, depth buffer and lenticular pass beneath it.
//!
//! `--invert` reflects the view order. A cube that reads as a hollow box you
//! are looking *into* rather than a solid you are looking *at* is inverted
//! depth, not a modelling or culling mistake, and this is the one-flag test
//! for it - the far face is nearer to one eye than the near face, so the
//! shape turns itself inside out. If it takes `--invert` to look solid, the
//! quilt's view order and the panel's disagree and it is the packing that
//! wants fixing, not the flag that wants leaving on.

mod cube;
mod scene;

use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use glam::Mat4;
use lkg_core::{Calibration, QuiltLayout};
use lkg_display::{push_constants, vk, write_png, Platform, DEFAULT_CALIBRATION};

use crate::scene::{Camera, Scene};

fn main() {
    let mut calibration_path = None;
    let mut connector = None;
    let mut fullscreen = false;
    // Bridge's own advertised default for the Go, so the demo and the
    // `defaultQuilt` lkg-bridged reports to clients describe the same shape.
    let mut views = (11u32, 6u32);
    let mut quilt = (4092u32, 4092u32);
    let mut focal = scene::DEFAULT_FOCAL;
    let mut fov_deg = scene::DEFAULT_FOV_DEG;
    let mut invert = false;
    let mut dump: Option<String> = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--calibration" => calibration_path = it.next(),
            "--connector" => connector = it.next(),
            "--fullscreen" => fullscreen = true,
            "--views" => views = parse_pair(&it.next().expect("--views CxR")),
            "--quilt" => quilt = parse_pair(&it.next().expect("--quilt WxH")),
            "--focal" => focal = it.next().expect("--focal N").parse().expect("focal"),
            "--fov" => fov_deg = it.next().expect("--fov DEG").parse().expect("fov"),
            "--invert" => invert = true,
            "--dump" => dump = it.next(),
            other => {
                eprintln!("unknown argument {other}");
                eprintln!("usage: lkg-cube [--fullscreen] [--connector NAME] [--calibration f]\n       [--views CxR] [--quilt WxH] [--focal N] [--fov DEG] [--invert]");
                std::process::exit(2);
            }
        }
    }
    let (cols, rows) = views;
    let (qw, qh) = quilt;
    assert!(cols > 0 && rows > 0, "--views needs non-zero columns and rows");
    assert!(
        qw % cols == 0 && qh % rows == 0,
        "quilt {qw}x{qh} does not divide into {cols}x{rows} views",
    );
    let layout = QuiltLayout {
        columns: cols,
        rows,
        view_width: qw / cols,
        view_height: qh / rows,
    };

    let panels = lkg_core::panels();
    for p in &panels {
        println!("panel: {} on {} ({}x{})", p.name, p.connector, p.width, p.height);
    }
    let panel = match &connector {
        Some(c) => panels.iter().find(|p| &p.connector == c),
        None => panels.first(),
    };
    let (cal, cal_source) = resolve_calibration(calibration_path.as_deref(), panel);
    println!("calibration: {} (from {cal_source})", cal.serial);
    let derived = cal.derive();

    let target = connector.clone().or_else(|| panels.first().map(|p| p.connector.clone()));
    if target.is_none() && fullscreen {
        eprintln!("--fullscreen needs a panel; none found, and none named with --connector");
        std::process::exit(1);
    }

    let mut platform = Platform::connect(target.as_deref(), !fullscreen).expect("platform");
    let want = (derived.screen_w as i32, derived.screen_h as i32);
    let (mut w, mut h) = platform.wait_configured(want).expect("configure");
    let placement = if fullscreen { target.as_deref() } else { None };
    println!("surface {w}x{h} on {}", placement.unwrap_or("window"));
    println!(
        "quilt {qw}x{qh}: {cols}x{rows} = {} views of {}x{}",
        layout.total_views(),
        layout.view_width,
        layout.view_height,
    );

    let (display_ptr, surface_ptr) = platform.vk_ptrs();
    let mut pc = push_constants(&derived, &layout);
    if invert {
        pc.flags |= 128;
    }
    // Start on a 1x1 quilt and immediately hand the image over to the GPU:
    // the render-target path never uploads, so allocating a full-size
    // staging buffer for pixels nothing will ever write would be pure waste.
    let mut renderer = unsafe {
        vk::Renderer::new(display_ptr, surface_ptr, w as u32, h as u32, 1, 1, &[0, 0, 0, 255], pc)
            .expect("vulkan init")
    };
    unsafe { renderer.enable_quilt_target(qw, qh).expect("quilt target") };
    let scene = unsafe { Scene::new(&renderer).expect("scene") };
    let cam = Camera {
        focal,
        fov_y: fov_deg.to_radians(),
        aspect: derived.aspect as f32,
        view_cone: cal.view_cone,
    };

    let start = Instant::now();
    let mut stat_frames = 0u32;
    let mut stat_since = Instant::now();
    loop {
        // Non-blocking: the cube is always moving, so a frame must never
        // wait on a Wayland event that may not be coming.
        platform.conn.flush().ok();
        if let Some(guard) = platform.conn.prepare_read() {
            let fd = platform.conn.backend().poll_fd().as_raw_fd();
            let mut poll_fds = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }];
            if unsafe { libc::poll(poll_fds.as_mut_ptr(), 1, 0) } > 0 {
                guard.read().ok();
            } else {
                drop(guard);
            }
        }
        platform.app.configured = false;
        platform.queue.dispatch_pending(&mut platform.app).expect("dispatch");
        if platform.app.closed {
            break;
        }
        if platform.app.configured {
            let (nw, nh) = platform.app.pending;
            if nw > 0 && nh > 0 && (nw != w || nh != h) {
                (w, h) = (nw, nh);
                unsafe { renderer.resize(w as u32, h as u32).expect("resize") };
            }
        }

        // A fixed pose for --dump, so two dumps are comparable and the
        // cube is caught at three-quarters rather than square-on - a face
        // seen flat on tells you nothing about which way it faces.
        let t = if dump.is_some() { 1.0 } else { start.elapsed().as_secs_f32() };
        // Two incommensurate rates, so the cube keeps presenting new
        // corners instead of cycling back to the same pose.
        let model = Mat4::from_rotation_y(t * 0.62) * Mat4::from_rotation_x(t * 0.27);
        unsafe {
            let cmd = renderer.begin_quilt_pass().expect("begin quilt pass");
            scene.record(&renderer, cmd, &layout, &cam, model, t);
            renderer.end_quilt_pass(pc).expect("end quilt pass");
        }

        if let Some(path) = &dump {
            let rgba = unsafe { renderer.read_quilt().expect("read quilt") };
            write_png(path, qw, qh, &rgba);
            println!("wrote {path} ({qw}x{qh})");
            break;
        }

        stat_frames += 1;
        let elapsed = stat_since.elapsed();
        if elapsed >= Duration::from_secs(1) {
            println!(
                "{:.1} fps, {} views/frame",
                stat_frames as f64 / elapsed.as_secs_f64(),
                layout.total_views(),
            );
            stat_frames = 0;
            stat_since = Instant::now();
        }
    }
    unsafe {
        scene.destroy(&renderer);
        renderer.destroy();
    }
}

fn parse_pair(s: &str) -> (u32, u32) {
    let (a, b) = s.split_once('x').unwrap_or_else(|| panic!("want WxH, got {s:?}"));
    (a.parse().expect("number"), b.parse().expect("number"))
}

/// Where the calibration came from, for the startup banner. The panel's own
/// EDID carries pitch/slope/center; the rest is per-model.
fn resolve_calibration(
    path: Option<&str>,
    panel: Option<&lkg_core::Panel>,
) -> (Calibration, &'static str) {
    if let Some(p) = path {
        let json = std::fs::read_to_string(p).expect("read calibration");
        return (Calibration::from_json(&json).expect("parse calibration"), "file");
    }
    if let Some(p) = panel {
        if let Some(c) = lkg_core::from_edid(&p.name, p.width, p.height, p.pitch, p.slope, p.center)
        {
            return (c, "EDID");
        }
        eprintln!(
            "warning: unknown panel model {}x{}; falling back to built-in calibration",
            p.width, p.height
        );
    }
    (
        Calibration::from_json(DEFAULT_CALIBRATION).expect("built-in calibration"),
        "built-in fallback",
    )
}
