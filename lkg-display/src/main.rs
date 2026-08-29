//! Static-quilt viewer: `lkg-display <quilt.png> <cols> <rows>`.
//! See the library crate for the platform and renderer this drives.

use lkg_display::{push_constants, read_png, vk, Platform, DEFAULT_CALIBRATION};
use lkg_core::{Calibration, QuiltLayout};

fn main() {
    let mut calibration_path = None;
    let mut connector_override = None;
    let mut windowed = false;
    let mut positional = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--calibration" => calibration_path = it.next(),
            "--connector" => connector_override = it.next(),
            "--windowed" => windowed = true,
            _ => positional.push(a),
        }
    }
    if positional.len() != 3 {
        eprintln!("usage: lkg-display <quilt.png> <cols> <rows> [--calibration f] [--connector NAME] [--windowed]");
        std::process::exit(2);
    }
    let cols: u32 = positional[1].parse().expect("cols");
    let rows: u32 = positional[2].parse().expect("rows");

    let cal_json = match &calibration_path {
        Some(p) => std::fs::read_to_string(p).expect("read calibration"),
        None => DEFAULT_CALIBRATION.to_string(),
    };
    let cal = Calibration::from_json(&cal_json).expect("parse calibration");
    let derived = cal.derive();

    let (quilt_w, quilt_h, quilt_rgba) = read_png(&positional[0]);
    let layout = QuiltLayout {
        columns: cols,
        rows,
        view_width: quilt_w / cols,
        view_height: quilt_h / rows,
    };
    assert_eq!(layout.width(), quilt_w, "png width not divisible into {cols} columns");
    assert_eq!(layout.height(), quilt_h, "png height not divisible into {rows} rows");

    let target = connector_override.or_else(|| {
        let found = lkg_core::panels();
        for p in &found {
            println!("panel: {} on {}", p.name, p.connector);
        }
        found.first().map(|p| p.connector.clone())
    });
    if target.is_none() && !windowed {
        eprintln!("no Looking Glass panel found; use --connector or --windowed");
        std::process::exit(1);
    }

    let mut platform = Platform::connect(target.as_deref(), windowed).expect("platform");
    if platform.fullscreen_output.is_some() {
        println!("fullscreen on {}", target.as_deref().unwrap_or("?"));
    } else {
        println!("running windowed");
    }
    let (mut w, mut h) =
        platform.wait_configured((derived.screen_w as i32, derived.screen_h as i32)).expect("configure");
    println!("surface {w}x{h}");

    let (display_ptr, surface_ptr) = platform.vk_ptrs();
    let pc = push_constants(&derived, &layout);
    let mut renderer = unsafe {
        vk::Renderer::new(display_ptr, surface_ptr, w as u32, h as u32, quilt_w, quilt_h, &quilt_rgba, pc)
            .expect("vulkan init")
    };
    unsafe { renderer.draw().expect("draw") };
    println!("presented");
    platform.reassert_fullscreen();
    let want = (derived.screen_w as i32, derived.screen_h as i32);
    let mut fullscreen_tries = 0u32;

    loop {
        platform.app.configured = false;
        platform.queue.blocking_dispatch(&mut platform.app).expect("dispatch");
        if platform.app.closed {
            break;
        }
        if platform.app.configured {
            let (nw, nh) = platform.app.pending;
            if nw > 0 && nh > 0 && (nw != w || nh != h) {
                (w, h) = (nw, nh);
                unsafe { renderer.resize(w as u32, h as u32).expect("resize") };
                println!("resized to {w}x{h}");
            }
            if platform.fullscreen_output.is_some() && (w, h) != want && fullscreen_tries < 10 {
                fullscreen_tries += 1;
                platform.reassert_fullscreen();
            }
            unsafe { renderer.draw().expect("draw") };
        }
    }
    unsafe { renderer.destroy() };
}
