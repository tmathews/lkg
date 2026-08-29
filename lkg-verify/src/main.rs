//! The CPU reference compositor, and the measurements that keep it honest.
//!
//! Everything here runs without a graphics stack: `composite` is the
//! ground truth the GPU renderers are diffed against, and the analysis
//! subcommands are what resolved the shader ambiguities against real
//! Bridge captures in the first place.
//!
//! Subcommands:
//!   quilt <out.png> <cols> <rows>          generate a parallax test quilt
//!   composite <cal.json> <quilt.png> <cols> <rows> <out.png>
//!                                          CPU lenticular pass at panel size
//!
//! The output of `composite` is compared against what Looking Glass Bridge
//! renders for the same quilt - when the stripe structure matches, the math
//! is right and everything downstream is plumbing. `testdata/` holds that
//! comparison pair: `testquilt-4x4.png` in, `bridge-reference-4x4.png` out.

use lkg_core::{composite_rgba, Calibration, Quilt, QuiltLayout};
use std::fs::File;
use std::io::BufWriter;

const VIEW_W: u32 = 384;
const VIEW_H: u32 = 512;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let usage = "usage: lkg-verify quilt <out.png> <cols> <rows>\n       \
                 lkg-verify composite <cal.json> <quilt.png> <cols> <rows> <out.png>\n       \
                 lkg-verify diff <a.png> <b.png> <diff.png>\n       \
                 lkg-verify tone <a.png> <b.png>\n       \
                 lkg-verify sweep <cal.json> <quilt.png> <cols> <rows> <bridge-capture.png>\n       \
                 lkg-verify period <image.png>\n       \
                 lkg-verify stripe <image.png>\n       \
                 lkg-verify cycles <image.png>";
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
        // Try every combination of the ambiguous shader choices against a
        // real Bridge capture, and report which reproduces it. Evidence
        // beats reading uniform names.
        Some("sweep") if args.len() == 7 => {
            let cal_json = std::fs::read_to_string(&args[2]).expect("read calibration");
            let d = Calibration::from_json(&cal_json).expect("calibration").derive();
            let (qw, qh, qdata) = read_png(&args[3]);
            let (cols, rows) = (parse(&args[4]), parse(&args[5]));
            let layout = QuiltLayout {
                columns: cols, rows,
                view_width: qw / cols, view_height: qh / rows,
            };
            let quilt = Quilt::new(layout, &qdata).expect("quilt");
            let (rw, rh, reference) = read_png(&args[6]);
            assert_eq!((rw, rh), (d.screen_w, d.screen_h), "reference size");

            let mut out = vec![0u8; rw as usize * rh as usize * 4];
            let mut best: Option<(f64, String)> = None;
            println!("{:<10} {:>6} {:>6}   {:>9}  {:>9}", "y_term", "blend", "half", "MAE", ">32");
            for y_term in [lkg_core::YTerm::Tilt, lkg_core::YTerm::RawSlope] {
                for view_blend in [true, false] {
                    for half_view_offset in [true, false] {
                        let opt = lkg_core::Options { y_term, view_blend, half_view_offset };
                        lkg_core::composite_rgba_with(&d, &quilt, &opt, &mut out);
                        let (mut sum, mut exceed) = (0u64, 0usize);
                        let n = rw as usize * rh as usize;
                        for p in 0..n {
                            let mut e_max = 0u8;
                            for c in 0..3 {
                                let e = out[p * 4 + c].abs_diff(reference[p * 4 + c]);
                                sum += e as u64;
                                e_max = e_max.max(e);
                            }
                            if e_max > 32 { exceed += 1; }
                        }
                        let mae = sum as f64 / (n * 3) as f64;
                        let label = format!("{y_term:?} blend={view_blend} half={half_view_offset}");
                        println!("{:<10} {:>6} {:>6}   {:>9.3}  {:>8.2}%",
                                 format!("{y_term:?}"), view_blend, half_view_offset,
                                 mae, 100.0 * exceed as f64 / n as f64);
                        if best.as_ref().map_or(true, |(b, _)| mae < *b) {
                            best = Some((mae, label));
                        }
                    }
                }
            }
            if let Some((mae, label)) = best {
                println!("\nbest: {label}  (MAE {mae:.3})");
            }
        }
        // Measure the lenticular period along a scanline by autocorrelation.
        // This is what MAE cannot see: if our view pattern cycles over a
        // shorter distance than Bridge's, the hologram sweeps faster in the
        // hand and wraps early.
        Some("period") if args.len() == 3 => {
            let (w, h, img) = read_png(&args[2]);
            let row = h / 2;
            let line: Vec<f64> = (0..w as usize)
                .map(|x| {
                    let i = (row as usize * w as usize + x) * 4;
                    (img[i] as f64 + img[i + 1] as f64 + img[i + 2] as f64) / 3.0
                })
                .collect();
            let mean = line.iter().sum::<f64>() / line.len() as f64;
            let centered: Vec<f64> = line.iter().map(|v| v - mean).collect();
            let energy: f64 = centered.iter().map(|v| v * v).sum();
            println!("scanline y={row}, {} px", w);
            let mut best = (0usize, f64::MIN);
            for lag in 2..40usize {
                let corr: f64 = centered[..centered.len() - lag]
                    .iter()
                    .zip(&centered[lag..])
                    .map(|(a, b)| a * b)
                    .sum::<f64>()
                    / energy;
                if corr > best.1 {
                    best = (lag, corr);
                }
                if lag <= 16 {
                    println!("  lag {lag:2}px  corr {corr:+.4}");
                }
            }
            println!("dominant period: {} px (corr {:+.4})", best.0, best.1);
        }
        // The stripe-slope check the period metric cannot do: correlate a
        // scanline against one dy rows below and report which lag lines
        // them up. The sign of that drift is the lenticular diagonal - the
        // thing a mixed-up y convention silently mirrors.
        Some("stripe") if args.len() == 3 => {
            let (w, h, img) = read_png(&args[2]);
            let line = |y: usize| -> Vec<f64> {
                let mut v: Vec<f64> = (0..w as usize)
                    .map(|x| {
                        let i = (y * w as usize + x) * 4;
                        (img[i] as f64 + img[i + 1] as f64 + img[i + 2] as f64) / 3.0
                    })
                    .collect();
                let m = v.iter().sum::<f64>() / v.len() as f64;
                v.iter_mut().for_each(|p| *p -= m);
                v
            };
            let y0 = h as usize / 2;
            for dy in [4usize, 8, 16] {
                let a = line(y0);
                let b = line(y0 + dy);
                let mut best = (0i32, f64::MIN);
                for lag in -12i32..=12 {
                    let mut corr = 0.0;
                    for x in 12..(w as usize - 12) {
                        corr += a[x] * b[(x as i32 + lag) as usize];
                    }
                    if corr > best.1 {
                        best = (lag, corr);
                    }
                }
                println!("  dy={dy:2}: stripes drift {} px  (lag {:+})", best.0.abs(), best.0);
            }
        }
        // Recover the number of quilt-view cycles across the panel width
        // from a rendered frame, per RGB channel. The test quilt's tick
        // band puts each view's marker at a known x, so the interwoven
        // output has one bright blip per (view, screen-cycle); counting the
        // dominant horizontal frequency of a mid-band row is a direct read
        // of the view-progression rate that stereo depends on.
        Some("cycles") if args.len() == 3 => {
            let (w, h, img) = read_png(&args[2]);
            // Row inside the tick band: bottom ~46..24 px of each view maps
            // to the top image rows for view 0 (bottom-left tile). Sample a
            // band near the panel bottom where ticks are dense.
            let row = (h as f64 * 0.90) as usize;
            for (ci, cname) in ["R", "G", "B"].iter().enumerate() {
                let line: Vec<f64> = (0..w as usize)
                    .map(|x| img[(row * w as usize + x) * 4 + ci] as f64)
                    .collect();
                let mean = line.iter().sum::<f64>() / line.len() as f64;
                let centered: Vec<f64> = line.iter().map(|v| v - mean).collect();
                // Dominant spatial frequency by brute DFT over plausible k.
                let mut best = (0.0f64, f64::MIN);
                for k100 in 50..=8000 {
                    let k = k100 as f64 / 100.0; // cycles across the width
                    let (mut re, mut im) = (0.0, 0.0);
                    for (x, &c) in centered.iter().enumerate() {
                        let ph = -2.0 * std::f64::consts::PI * k * x as f64 / w as f64;
                        re += c * ph.cos();
                        im += c * ph.sin();
                    }
                    let mag = re * re + im * im;
                    if mag > best.1 {
                        best = (k, mag);
                    }
                }
                println!("  {cname}: {:.2} cycles across width", best.0);
            }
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
