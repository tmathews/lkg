//! Reference client and throughput benchmark for the live quilt path.
//!
//!   cargo run --release --example live-demo -- [--seconds 10]
//!       [--quilt 1680x1680] [--views 4x4] [--fps N] [--bmp]
//!       [--socket ipc:///tmp/holoplay-driver.ipc] [--invert]
//!
//! Renders an animated test quilt (each view tinted by its index, plus a
//! moving bar so motion and view order are judgeable on the panel) and
//! pumps it at lkg-bridged as fast as allowed. Default is the M3
//! shared-memory stream; `--bmp` pushes the same frames as BMP `show`
//! messages - the pre-M3 wire format - for an A/B number.
//!
//! Doubles as the worked example of the client side of the shm protocol:
//! create the stream, fill buffer `f % nbuf`, publish `ready`, nudge over
//! NNG, and never overwrite a buffer before `consumed + nbuf > f`.

use std::time::{Duration, Instant};

use ciborium::Value as Cv;
use lkg_bridged::shm::{Header, ShmStream};

fn main() {
    let mut socket_url = "ipc:///tmp/holoplay-driver.ipc".to_string();
    let mut quilt = (1680u32, 1680u32);
    let mut views = (4u32, 4u32);
    let mut seconds = 10u64;
    let mut fps_cap: Option<f64> = None;
    let mut bmp = false;
    let mut invert = 0u32;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--socket" => socket_url = it.next().expect("--socket URL"),
            "--quilt" => quilt = parse_pair(&it.next().expect("--quilt WxH"), 'x'),
            "--views" => views = parse_pair(&it.next().expect("--views XxY"), 'x'),
            "--seconds" => seconds = it.next().expect("--seconds N").parse().expect("seconds"),
            "--fps" => fps_cap = Some(it.next().expect("--fps N").parse().expect("fps")),
            "--bmp" => bmp = true,
            "--invert" => invert = 1,
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let (qw, qh) = quilt;
    let (vx, vy) = views;
    assert!(qw % vx == 0 && qh % vy == 0, "quilt {qw}x{qh} not divisible into {vx}x{vy} views");

    let socket = nng::Socket::new(nng::Protocol::Req0).expect("nng socket");
    socket.dial(&socket_url).unwrap_or_else(|e| {
        eprintln!("cannot reach lkg-bridged at {socket_url}: {e}");
        std::process::exit(1);
    });
    let init_reply = request(
        &socket,
        &Cv::Map(vec![(
            text("cmd"),
            Cv::Map(vec![(text("init"), Cv::Map(vec![(text("appid"), text("live-demo"))]))]),
        )]),
    );
    let version = init_reply
        .as_map()
        .and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some("version")))
        .and_then(|(_, v)| v.as_text().map(String::from))
        .unwrap_or_else(|| "?".into());
    println!("connected to {version}");

    let frame_bytes = (qw * qh * 4) as u64;
    let mode = if bmp { "bmp" } else { "shm" };
    println!(
        "{mode} mode: {qw}x{qh} quilt ({} MB/frame), {vx}x{vy} views, {seconds}s",
        frame_bytes / (1024 * 1024),
    );

    let stream = if bmp {
        None
    } else {
        let name = format!("lkg-live-demo-{}", std::process::id());
        let header = Header { width: qw, height: qh, vx, vy, nbuf: 3, invert };
        Some(ShmStream::create(&name, header).expect("create shm stream"))
    };

    let mut rgba = vec![0u8; frame_bytes as usize]; // scratch for --bmp
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let started = Instant::now();
    let mut f = 0u64;
    let mut sec_frames = 0u32;
    let mut sec_since = Instant::now();
    while Instant::now() < deadline {
        f += 1;
        if let Some(s) = &stream {
            // Flow control: buffer f % nbuf is free once the server has
            // consumed the frame that last used it.
            while s.consumed() + s.header.nbuf as u64 <= f {
                std::thread::sleep(Duration::from_micros(200));
            }
            paint(unsafe { s.frame_mut(f) }, qw, qh, vx, vy, f);
            s.set_ready(f);
            request(&socket, &show_shm(&s.name));
        } else {
            paint(&mut rgba, qw, qh, vx, vy, f);
            let bin = encode_bmp(&rgba, qw, qh);
            request(&socket, &show_bmp(bin, vx, vy, qw, qh, invert));
        }
        if let Some(cap) = fps_cap {
            let next = started + Duration::from_secs_f64(f as f64 / cap);
            if let Some(wait) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        sec_frames += 1;
        if sec_since.elapsed() >= Duration::from_secs(1) {
            let dt = sec_since.elapsed().as_secs_f64();
            println!(
                "{:.1} fps, {:.0} MB/s pixel throughput",
                sec_frames as f64 / dt,
                sec_frames as f64 * frame_bytes as f64 / dt / (1024.0 * 1024.0),
            );
            sec_frames = 0;
            sec_since = Instant::now();
        }
    }
    let total = started.elapsed().as_secs_f64();
    println!("total: {f} frames in {total:.2}s = {:.1} fps average", f as f64 / total);

    request(
        &socket,
        &Cv::Map(vec![(text("cmd"), Cv::Map(vec![(text("hide"), Cv::Map(vec![]))]))]),
    );
    if let Some(s) = &stream {
        s.unlink();
    }
}

/// Tint each view by its index and sweep a white bar through every view,
/// one bar position per frame - cheap to draw, obvious on the panel.
fn paint(buf: &mut [u8], qw: u32, qh: u32, vx: u32, vy: u32, frame: u64) {
    let (vw, vh) = (qw / vx, qh / vy);
    let bar = (frame * 4 % vw as u64) as u32;
    for y in 0..qh {
        let tile_row = y / vh;
        let row = &mut buf[(y * qw * 4) as usize..((y + 1) * qw * 4) as usize];
        for tx in 0..vx {
            // Quilts are bottom-up: view 0 is the bottom-left tile.
            let view = (vy - 1 - tile_row) * vx + tx;
            let shade = (frame as u32 * 3) as u8;
            let px = [
                (view * 255 / (vx * vy - 1).max(1)) as u8,
                shade,
                255 - (view * 255 / (vx * vy - 1).max(1)) as u8,
                255,
            ];
            let seg = &mut row[(tx * vw * 4) as usize..((tx + 1) * vw * 4) as usize];
            for p in seg.chunks_exact_mut(4) {
                p.copy_from_slice(&px);
            }
            if vw >= 8 {
                let b0 = (bar.min(vw - 4) * 4) as usize;
                seg[b0..b0 + 16].fill(255);
            }
        }
    }
}

// ------------------------------------------------------------------- wire

fn text(s: &str) -> Cv {
    Cv::Text(s.into())
}

fn int(v: u32) -> Cv {
    Cv::Integer(v.into())
}

fn show_shm(name: &str) -> Cv {
    let settings = Cv::Map(vec![(text("shm"), text(name))]);
    show(settings, None)
}

fn show_bmp(bin: Vec<u8>, vx: u32, vy: u32, qw: u32, qh: u32, invert: u32) -> Cv {
    // The settings pylightio sends with a quilt show.
    let settings = Cv::Map(vec![
        (text("vx"), int(vx)),
        (text("vy"), int(vy)),
        (text("vtotal"), int(vx * vy)),
        (text("aspect"), Cv::Float(qw as f64 / qh as f64)),
        (text("invert"), int(invert)),
    ]);
    show(settings, Some(bin))
}

fn show(settings: Cv, bin: Option<Vec<u8>>) -> Cv {
    let quilt = Cv::Map(vec![(text("settings"), settings)]);
    let mut top = vec![(
        text("cmd"),
        Cv::Map(vec![(text("show"), Cv::Map(vec![(text("quilt"), quilt)]))]),
    )];
    if let Some(b) = bin {
        top.push((text("bin"), Cv::Bytes(b)));
    }
    Cv::Map(top)
}

fn request(socket: &nng::Socket, msg: &Cv) -> Cv {
    let mut out = Vec::new();
    ciborium::into_writer(msg, &mut out).expect("cbor encode");
    let mut m = nng::Message::new();
    m.push_back(&out);
    socket.send(m).expect("send");
    let reply = socket.recv().expect("recv");
    ciborium::from_reader(reply.as_slice()).expect("cbor reply")
}

/// 24-bit BMP exactly as pylightio's encoder writes it: BGR, bottom-up,
/// rows padded to 4 bytes.
fn encode_bmp(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let row_bytes = (w as usize * 3 + 3) & !3;
    let size = 54 + row_bytes * h as usize;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    let mut row = vec![0u8; row_bytes];
    for y in (0..h as usize).rev() {
        let src = &rgba[y * w as usize * 4..];
        for x in 0..w as usize {
            row[x * 3] = src[x * 4 + 2];
            row[x * 3 + 1] = src[x * 4 + 1];
            row[x * 3 + 2] = src[x * 4];
        }
        out.extend_from_slice(&row);
    }
    out
}

fn parse_pair(s: &str, sep: char) -> (u32, u32) {
    let (a, b) = s.split_once(sep).expect("expected WxH");
    (a.parse().expect("number"), b.parse().expect("number"))
}
