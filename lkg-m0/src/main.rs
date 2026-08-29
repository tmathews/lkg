//! Milestone 0: prove the lenticular math with no graphics stack.
//!
//! Subcommands:
//!   quilt <out.png> <cols> <rows>          generate a parallax test quilt
//!   composite <cal.json> <quilt.png> <cols> <rows> <out.png>
//!                                          CPU lenticular pass at panel size
//!
//! The output of `composite` is compared against what Looking Glass Bridge
//! renders for the same quilt - when the stripe structure matches, the math
//! is right and everything downstream is plumbing.

use lkg_core::{composite_rgba, Calibration, Quilt, QuiltLayout};
use std::fs::File;
use std::io::BufWriter;

const VIEW_W: u32 = 384;
const VIEW_H: u32 = 512;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let usage = "usage: lkg-m0 quilt <out.png> <cols> <rows>\n       \
                 lkg-m0 composite <cal.json> <quilt.png> <cols> <rows> <out.png>\n       \
                 lkg-m0 diff <a.png> <b.png> <diff.png>\n       \
                 lkg-m0 tone <a.png> <b.png>";
    match args.get(1).map(String::as_str) {
        Some("quilt") if args.len() == 5 => {
            let (out, cols, rows) = (&args[2], parse(&args[3]), parse(&args[4]));
            let layout = QuiltLayout { columns: cols, rows, view_width: VIEW_W, view_height: VIEW_H };
            let rgba = test_quilt(&layout);
            write_png(out, layout.width(), layout.height(), &rgba);
            println!("wrote {out}: {}x{} = {} views", cols, rows, layout.total_views());
        }
        Some("composite") if args.len() == 7 => {
            let cal_json = std::fs::read_to_string(&args[2]).expect("read calibration");
            let cal = Calibration::from_json(&cal_json).expect("parse calibration");
            let d = cal.derive();
            let (qw, qh, qdata) = read_png(&args[3]);
            let layout = QuiltLayout {
                columns: parse(&args[4]),
                rows: parse(&args[5]),
                view_width: qw / parse(&args[4]),
                view_height: qh / parse(&args[5]),
            };
            assert_eq!(layout.width(), qw, "png width vs layout");
            assert_eq!(layout.height(), qh, "png height vs layout");
            let quilt = Quilt::new(layout, &qdata).expect("quilt");
            let mut out = vec![0u8; d.screen_w as usize * d.screen_h as usize * 4];
            composite_rgba(&d, &quilt, &mut out);
            write_png(&args[6], d.screen_w, d.screen_h, &out);
            println!(
                "wrote {}: {}x{} composited from {} views (panel {}, serial {})",
                args[6], d.screen_w, d.screen_h, layout.total_views(),
                cal.config_version, cal.serial
            );
        }
        Some("tone") if args.len() == 4 => {
            // For each source intensity bucket (16 buckets), the mean intensity
            // the other image shows at the same pixels. A smooth monotone map
            // means the difference is a tone curve, not geometry.
            let (wa, ha, a) = read_png(&args[2]);
            let (wb, hb, b) = read_png(&args[3]);
            assert_eq!((wa, ha), (wb, hb));
            let mut sum = [0u64; 16];
            let mut cnt = [0u64; 16];
            for p in 0..(wa as usize * ha as usize) {
                for c in 0..3 {
                    let va = a[p * 4 + c] as usize;
                    sum[va / 16] += b[p * 4 + c] as u64;
                    cnt[va / 16] += 1;
                }
            }
            println!("ours-bucket -> bridge-mean");
            for i in 0..16 {
                if cnt[i] > 0 {
                    println!("  {:3}-{:3} -> {:6.1}  (n={})", i * 16, i * 16 + 15,
                             sum[i] as f64 / cnt[i] as f64, cnt[i]);
                }
            }
        }
        Some("diff") if args.len() == 5 => {
            let (wa, ha, a) = read_png(&args[2]);
            let (wb, hb, b) = read_png(&args[3]);
            assert_eq!((wa, ha), (wb, hb), "image sizes differ");
            let n = wa as usize * ha as usize;
            let mut diff = vec![0u8; n * 4];
            let (mut sum, mut worst, mut exceed) = (0u64, 0u8, 0usize);
            for p in 0..n {
                let mut e_max = 0u8;
                for c in 0..3 {
                    let e = a[p * 4 + c].abs_diff(b[p * 4 + c]);
                    sum += e as u64;
                    e_max = e_max.max(e);
                }
                worst = worst.max(e_max);
                if e_max > 32 {
                    exceed += 1;
                }
                // Amplified error map: readable at a glance.
                let v = (e_max as u16 * 4).min(255) as u8;
                diff[p * 4] = v;
                diff[p * 4 + 1] = if e_max > 32 { 0 } else { v };
                diff[p * 4 + 2] = if e_max > 32 { 0 } else { v };
                diff[p * 4 + 3] = 255;
            }
            write_png(&args[4], wa, ha, &diff);
            let mae = sum as f64 / (n * 3) as f64;
            println!(
                "MAE {mae:.3}  worst {worst}  pixels with channel error >32: {exceed} ({:.3}%)",
                100.0 * exceed as f64 / n as f64
            );
        }
        _ => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    }
}

fn parse(s: &str) -> u32 {
    s.parse().unwrap_or_else(|_| panic!("not a number: {s}"))
}

/// The same parallax pattern as scripts/lkg_view_test.py: a bar that sweeps
/// with the view index over a static frame, plus per-view tick marks.
fn test_quilt(l: &QuiltLayout) -> Vec<u8> {
    let (w, h) = (l.width() as usize, l.height() as usize);
    let mut img = vec![0u8; w * h * 4];
    let total = l.total_views();
    for view in 0..total {
        let tx = (view % l.columns) as usize * l.view_width as usize;
        // view 0 = bottom-left tile; image row 0 = top.
        let ty = (l.rows - 1 - view / l.columns) as usize * l.view_height as usize;
        let (vw, vh) = (l.view_width as usize, l.view_height as usize);
        let t = view as f64 / (total.max(2) - 1) as f64;
        let bar_x = 30 + (t * (vw as f64 - 60.0)) as usize;
        let tick_w = vw / total as usize;
        for y in 0..vh {
            for x in 0..vw {
                let (mut r, mut g, mut b) = (12u8, 16u8, 22u8);
                let frame = y < 6 || y >= vh - 6 || x < 6 || x >= vw - 6;
                let center_line = y == vh / 2 || y == vh / 2 - 1;
                let bar = y >= 60 && y < vh - 60 && x + 14 > bar_x && x < bar_x + 14;
                let tick = y >= vh - 46 && y < vh - 24
                    && x >= view as usize * tick_w && x < (view as usize + 1) * tick_w;
                if frame { r = 90; g = 90; b = 90; }
                if center_line { r = 60; g = 60; b = 60; }
                if bar { r = 70; g = 210; b = 220; }
                if tick { r = 200; g = 200; b = 200; }
                let i = ((ty + y) * w + tx + x) * 4;
                img[i] = r; img[i + 1] = g; img[i + 2] = b; img[i + 3] = 255;
            }
        }
    }
    img
}

fn write_png(path: &str, w: u32, h: u32, rgba: &[u8]) {
    let mut enc = png::Encoder::new(BufWriter::new(File::create(path).expect("create png")), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(rgba).unwrap();
}

fn read_png(path: &str) -> (u32, u32, Vec<u8>) {
    let dec = png::Decoder::new(File::open(path).expect("open png"));
    let mut reader = dec.read_info().expect("png info");
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("png frame");
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => panic!("unsupported png color type {other:?}"),
    };
    (info.width, info.height, rgba)
}
