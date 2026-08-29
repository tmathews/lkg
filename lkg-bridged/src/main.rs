//! Drop-in replacement for Looking Glass Bridge's display path.
//!
//! Speaks Bridge's wire protocol - NNG Req0/Rep0 on
//! `ipc:///tmp/holoplay-driver.ipc`, CBOR `{cmd, bin}` messages, quilts as
//! BMP - so existing clients (Alice/LG, anything on pylightio/HoloPlay)
//! connect unchanged. Renders through lkg-display's Vulkan lenticular pass
//! instead of the vendor binary.
//!
//! Protocol reference: captured from Bridge 2.6.3 (see the repo README).

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lkg_bridged::shm::ShmStream;
use lkg_core::{Calibration, QuiltLayout};
use lkg_display::{push_constants, vk, Pc, Platform, DEFAULT_CALIBRATION};

const SOCKET_URL: &str = "ipc:///tmp/holoplay-driver.ipc";

/// A quilt handed from the protocol thread to the render loop.
struct Job {
    frame: Frame,
    pc: Pc,
}

enum Frame {
    /// Pixels decoded from a BMP `show` (or a synthetic wipe).
    Owned { width: u32, height: u32, rgba: Vec<u8> },
    /// A live stream: the render loop reads the newest complete frame
    /// straight out of the mapping (see the shm module for the protocol).
    Shm(Arc<ShmStream>),
}

/// Per-connection state the protocol thread keeps across requests.
#[derive(Default)]
struct ServeState {
    /// Streams by client-supplied name. Cleared on hide/wipe; a client
    /// changing geometry must use a fresh name (the mapping is fixed).
    streams: HashMap<String, Arc<ShmStream>>,
    /// Last announced BMP quilt shape, to log geometry changes once
    /// instead of once per frame.
    last_banner: Option<(u32, u32, u32, u32)>,
}

fn main() {
    // Hidden self-check: `lkg-bridged --verify-bmp <client.bmp> <reference.png>`
    // decodes a BMP exactly as a real pylightio client encodes one and
    // compares it byte-wise with the PNG the client loaded.
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 4 && args[1] == "--verify-bmp" {
        let bmp = std::fs::read(&args[2]).expect("read bmp");
        let (bw, bh, ours) = decode_bmp(&bmp).expect("decode bmp");
        let (pw, ph, reference) = lkg_display::read_png(&args[3]);
        assert_eq!((bw, bh), (pw, ph), "dimensions");
        let bad = ours
            .chunks(4)
            .zip(reference.chunks(4))
            .filter(|(a, b)| a[..3] != b[..3])
            .count();
        println!("{bw}x{bh}: {bad} of {} pixels differ", (bw * bh));
        std::process::exit(if bad == 0 { 0 } else { 1 });
    }
    let mut calibration_path = None;
    let mut connector_override = None;
    let mut windowed = false;
    let mut y_term_raw = false;
    let mut no_blend = false;
    let mut half_offset = false;
    let mut url = SOCKET_URL.to_string();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--calibration" => calibration_path = it.next(),
            "--connector" => connector_override = it.next(),
            "--windowed" => windowed = true,
            // Bridge's shader has a uniform named `slope` in the position
            // the canonical formulation uses `tilt`; the binary does not
            // reveal which it uploads and stills cannot tell them apart, so
            // it is switchable and judged on the panel.
            "--y-term" => {
                y_term_raw = matches!(it.next().as_deref(), Some("raw"));
            }
            "--no-blend" => no_blend = true,
            "--half-offset" => half_offset = true,
            "--socket" => url = it.next().expect("--socket URL"),
            other => {
                eprintln!("unknown argument {other}");
                eprintln!("usage: lkg-bridged [--calibration f] [--connector NAME] [--windowed]\n       [--socket URL] [--y-term tilt|raw] [--no-blend] [--half-offset]");
                std::process::exit(2);
            }
        }
    }

    let panels = lkg_core::panels();
    for p in &panels {
        println!("panel: {} on {} ({}x{})", p.name, p.connector, p.width, p.height);
    }
    let panel = match &connector_override {
        Some(c) => panels.iter().find(|p| &p.connector == c),
        None => panels.first(),
    };
    let (cal, cal_source) = resolve_calibration(calibration_path.as_deref(), panel);
    println!("calibration: {} (from {cal_source})", cal.serial);
    let derived = cal.derive();
    // Clients receive the calibration verbatim, so serve what we resolved.
    let cal_json = cal.to_json();

    let target = connector_override.clone().or_else(|| panels.first().map(|p| p.connector.clone()));
    if target.is_none() && !windowed {
        eprintln!("no Looking Glass panel found; use --connector or --windowed");
        std::process::exit(1);
    }

    // Window + renderer, starting on a 1x1 black quilt.
    let mut platform = Platform::connect(target.as_deref(), windowed).expect("platform");
    let (mut w, mut h) = platform
        .wait_configured((derived.screen_w as i32, derived.screen_h as i32))
        .expect("configure");
    println!("surface {w}x{h} on {}", target.as_deref().unwrap_or("window"));
    let blank_layout = QuiltLayout { columns: 1, rows: 1, view_width: 1, view_height: 1 };
    let (display_ptr, surface_ptr) = platform.vk_ptrs();
    let mut renderer = unsafe {
        vk::Renderer::new(
            display_ptr,
            surface_ptr,
            w as u32,
            h as u32,
            1,
            1,
            &[0, 0, 0, 255],
            {
                let mut pc = push_constants(&derived, &blank_layout);
                if y_term_raw { pc.flags |= 16; }
                if no_blend { pc.flags |= 32; }
                if half_offset { pc.flags |= 64; }
                pc
            },
        )
        .expect("vulkan init")
    };
    unsafe { renderer.draw().expect("draw") };
    platform.reassert_fullscreen();
    // kosmos (and others) may re-place the window on the focused output
    // after mapping, clobbering the request - keep re-asserting until a
    // configure arrives at the panel's own size.
    let want = (derived.screen_w as i32, derived.screen_h as i32);
    let mut fullscreen_tries = 0u32;

    // Protocol thread -> render loop handoff: a slot plus a wake pipe.
    let slot: Arc<Mutex<Option<Job>>> = Arc::new(Mutex::new(None));
    let mut fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) }, 0);
    let (pipe_r, pipe_w) = (fds[0], fds[1]);

    // Wait for the socket to actually bind before claiming to listen -
    // the bind can fail (a stale Bridge still holding it is the common
    // case) and a premature banner sends you hunting the wrong bug.
    let mut shader_flags = 0u32;
    if y_term_raw { shader_flags |= 16; }
    if no_blend { shader_flags |= 32; }
    if half_offset { shader_flags |= 64; }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    {
        let slot = slot.clone();
        let reply_template = device_reply(&cal_json, &cal.serial, derived.aspect);
        let derived = derived;
        let url_thread = url.clone();
        std::thread::spawn(move || {
            serve(&url_thread, slot, pipe_w, reply_template, derived, shader_flags, ready_tx);
        });
    }
    match ready_rx.recv() {
        Ok(Ok(())) => println!("listening on {url}"),
        Ok(Err(e)) => {
            eprintln!("cannot listen on {url}: {e}");
            eprintln!("is Looking Glass Bridge (or another lkg-bridged) still running?");
            eprintln!("note: Bridge ignores SIGTERM - `pkill -9 -f LookingGlassBridge`");
            std::process::exit(1);
        }
        Err(_) => {
            eprintln!("protocol thread died during startup");
            std::process::exit(1);
        }
    }

    // Event loop: wake on Wayland events or on a new quilt.
    let mut stat_frames = 0u32;
    let mut stat_busy = Duration::ZERO;
    let mut stat_since = Instant::now();
    loop {
        platform.conn.flush().ok();
        let guard = platform.conn.prepare_read();
        let wl_fd = platform.conn.backend().poll_fd().as_raw_fd();
        let mut poll_fds = [
            libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: pipe_r, events: libc::POLLIN, revents: 0 },
        ];
        if guard.is_some() {
            let r = unsafe { libc::poll(poll_fds.as_mut_ptr(), 2, -1) };
            assert!(r >= 0, "poll failed");
        }
        match guard {
            Some(g) if poll_fds[0].revents & libc::POLLIN != 0 => {
                g.read().ok();
            }
            Some(g) => drop(g),
            None => {}
        }
        platform.app.configured = false;
        platform
            .queue
            .dispatch_pending(&mut platform.app)
            .expect("dispatch");
        if platform.app.closed {
            break;
        }
        if platform.app.configured {
            let (nw, nh) = platform.app.pending;
            if nw > 0 && nh > 0 && (nw != w || nh != h) {
                (w, h) = (nw, nh);
                unsafe { renderer.resize(w as u32, h as u32).expect("resize") };
            }
            if platform.fullscreen_output.is_some() && (w, h) != want && fullscreen_tries < 10 {
                fullscreen_tries += 1;
                println!("configured {w}x{h}, want {}x{} - re-asserting fullscreen ({fullscreen_tries})", want.0, want.1);
                platform.reassert_fullscreen();
            }
            unsafe { renderer.draw().expect("draw") };
        }
        if poll_fds[1].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 64];
            while unsafe { libc::read(pipe_r, buf.as_mut_ptr() as *mut _, 64) } > 0 {}
            if let Some(job) = slot.lock().unwrap().take() {
                let t0 = Instant::now();
                match &job.frame {
                    Frame::Owned { width, height, rgba } => unsafe {
                        renderer.set_quilt(*width, *height, rgba, job.pc).expect("set_quilt");
                    },
                    Frame::Shm(stream) => {
                        // Latest complete frame wins; anything older is
                        // skipped. consumed is published as soon as the
                        // pixels are in staging, freeing the ring slot.
                        let seq = stream.ready();
                        if seq == 0 {
                            continue;
                        }
                        let h = &stream.header;
                        let pixels = unsafe { stream.frame(seq) };
                        unsafe {
                            renderer.set_quilt(h.width, h.height, pixels, job.pc).expect("set_quilt");
                        }
                        stream.set_consumed(seq);
                    }
                }
                unsafe { renderer.draw().expect("draw") };
                stat_frames += 1;
                stat_busy += t0.elapsed();
                let elapsed = stat_since.elapsed();
                if elapsed >= Duration::from_secs(1) {
                    // Only worth a line when frames are actually streaming.
                    if stat_frames > 2 {
                        println!(
                            "live: {:.1} fps, {:.1} ms/frame upload+draw",
                            stat_frames as f64 / elapsed.as_secs_f64(),
                            stat_busy.as_secs_f64() * 1e3 / stat_frames as f64,
                        );
                    }
                    stat_frames = 0;
                    stat_busy = Duration::ZERO;
                    stat_since = Instant::now();
                }
            }
        }
    }
    unsafe { renderer.destroy() };
}

// ---------------------------------------------------------------- protocol

/// The `init`/`info` reply: the captured Bridge 2.6.3 schema with our
/// version string. `defaultQuilt` matches what Bridge advertises for the Go.
fn device_reply(cal_json: &str, serial: &str, aspect: f64) -> serde_json::Value {
    let calibration: serde_json::Value = serde_json::from_str(cal_json).expect("calibration json");
    serde_json::json!({
        "devices": [{
            "calibration": calibration,
            "defaultQuilt": {
                "quiltAspect": aspect,
                "quiltX": 4092, "quiltY": 4092, "tileX": 11, "tileY": 6
            },
            "hardwareVersion": if serial.starts_with("LKG-") { "go_p" } else { "thirdparty" },
            "hwid": serial,
            "index": 0,
            "state": "ok",
            // Position on the desktop; meaningless under Wayland, and no
            // client we know of acts on it.
            "windowCoords": [0, 0],
        }],
        "error": 0,
        "version": "2.6.3-lkg",
    })
}

fn cbor_encode(v: &serde_json::Value) -> Vec<u8> {
    let mut out = Vec::new();
    ciborium::into_writer(v, &mut out).expect("cbor encode");
    out
}

fn serve(
    url: &str,
    slot: Arc<Mutex<Option<Job>>>,
    pipe_w: i32,
    reply_template: serde_json::Value,
    derived: lkg_core::Derived,
    shader_flags: u32,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) {
    let socket = match nng::Socket::new(nng::Protocol::Rep0) {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    if let Err(e) = socket.listen(url) {
        let _ = ready.send(Err(e.to_string()));
        return;
    }
    let _ = ready.send(Ok(()));
    let ok = cbor_encode(&serde_json::json!({"error": 0}));
    let mut state = ServeState::default();
    loop {
        let msg = match socket.recv() {
            Ok(m) => m,
            Err(e) => {
                eprintln!("recv: {e}");
                continue;
            }
        };
        let reply = handle(&msg, &slot, pipe_w, &reply_template, &derived, shader_flags, &mut state)
            .unwrap_or_else(|e| {
                eprintln!("bad request: {e}");
                ok.clone()
            });
        let mut m = nng::Message::new();
        m.push_back(&reply);
        // The client may have already moved on (`show` is fire-and-forget
        // in pylightio) - a failed send is not an error for us.
        let _ = socket.send(m);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle(
    raw: &[u8],
    slot: &Arc<Mutex<Option<Job>>>,
    pipe_w: i32,
    reply_template: &serde_json::Value,
    derived: &lkg_core::Derived,
    shader_flags: u32,
    state: &mut ServeState,
) -> Result<Vec<u8>, String> {
    use ciborium::Value;
    let msg: Value = ciborium::from_reader(raw).map_err(|e| format!("cbor: {e}"))?;
    let top = msg.as_map().ok_or("not a map")?;
    let cmd = top
        .iter()
        .find(|(k, _)| k.as_text() == Some("cmd"))
        .and_then(|(_, v)| v.as_map())
        .ok_or("no cmd")?;
    let bin = top
        .iter()
        .find(|(k, _)| k.as_text() == Some("bin"))
        .and_then(|(_, v)| v.as_bytes().cloned())
        .unwrap_or_default();

    let (name, args) = cmd.first().ok_or("empty cmd")?;
    let name = name.as_text().ok_or("cmd key not text")?;
    match name {
        "init" => {
            let appid = args
                .as_map()
                .and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some("appid")).and_then(|(_, v)| v.as_text().map(String::from)))
                .unwrap_or_default();
            println!("client connected: {appid:?}");
            Ok(cbor_encode(reply_template))
        }
        "info" => Ok(cbor_encode(reply_template)),
        "show" => {
            let quilt = args
                .as_map()
                .and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some("quilt")).map(|(_, v)| v));
            let settings = quilt
                .and_then(|q| q.as_map())
                .and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some("settings")).map(|(_, v)| v))
                .and_then(|s| s.as_map());
            let get_int = |key: &str| -> Option<u32> {
                settings?.iter().find(|(k, _)| k.as_text() == Some(key)).and_then(|(_, v)| {
                    v.as_integer().and_then(|i| u32::try_from(i).ok()).or_else(|| v.as_float().map(|f| f as u32))
                })
            };
            // Live path (our extension, see the shm module): settings name
            // a shared-memory stream instead of carrying bindata. The
            // first show registers the stream, every one is a nudge.
            let shm_name = settings.and_then(|m| {
                m.iter()
                    .find(|(k, _)| k.as_text() == Some("shm"))
                    .and_then(|(_, v)| v.as_text().map(String::from))
            });
            if let Some(name) = shm_name {
                // A cached mapping is only good while the client hasn't
                // replaced the file under the same name (it may not - a
                // crashed-and-restarted client can't know).
                let cached = state.streams.get(&name).filter(|s| s.is_current()).cloned();
                let stream = match cached {
                    Some(s) => s,
                    None => {
                        let s = Arc::new(ShmStream::open(&name)?);
                        let h = &s.header;
                        println!(
                            "live stream {name:?}: {}x{} quilt, {}x{} = {} views, {} ring buffers",
                            h.width, h.height, h.vx, h.vy, h.vx * h.vy, h.nbuf,
                        );
                        state.streams.insert(name, s.clone());
                        s
                    }
                };
                let h = &stream.header;
                let layout = QuiltLayout {
                    columns: h.vx,
                    rows: h.vy,
                    view_width: h.width / h.vx,
                    view_height: h.height / h.vy,
                };
                let mut pc = push_constants(derived, &layout);
                if h.invert != 0 {
                    pc.flags |= 128;
                }
                pc.flags |= shader_flags;
                *slot.lock().unwrap() = Some(Job { frame: Frame::Shm(stream), pc });
                unsafe { libc::write(pipe_w, [1u8].as_ptr() as *const _, 1) };
                return Ok(cbor_encode(&serde_json::json!({"error": 0})));
            }
            let vx = get_int("vx").ok_or("no vx")?;
            let vy = get_int("vy").ok_or("no vy")?;
            let invert = get_int("invert").unwrap_or(0);
            if bin.is_empty() {
                // A show without bindata (e.g. the demo request): nothing
                // we can render yet; acknowledge and keep the last frame.
                return Ok(cbor_encode(&serde_json::json!({"error": 0})));
            }
            let (bw, bh, rgba) = decode_bmp(&bin)?;
            if bw % vx != 0 || bh % vy != 0 {
                return Err(format!("quilt {bw}x{bh} not divisible by {vx}x{vy}"));
            }
            let layout = QuiltLayout { columns: vx, rows: vy, view_width: bw / vx, view_height: bh / vy };
            let mut pc = push_constants(derived, &layout);
            if invert != 0 {
                pc.flags |= 128; // client asks for the reflected view order
            }
            pc.flags |= shader_flags;
            if state.last_banner != Some((bw, bh, vx, vy)) {
                println!("show: {bw}x{bh} quilt, {vx}x{vy} = {} views", vx * vy);
                state.last_banner = Some((bw, bh, vx, vy));
            }
            *slot.lock().unwrap() =
                Some(Job { frame: Frame::Owned { width: bw, height: bh, rgba }, pc });
            unsafe { libc::write(pipe_w, [1u8].as_ptr() as *const _, 1) };
            Ok(cbor_encode(&serde_json::json!({"error": 0})))
        }
        "hide" | "wipe" => {
            // Also the moment live streams end; a client restarting with
            // different geometry must use a fresh name anyway, so drop
            // every mapping here.
            state.streams.clear();
            state.last_banner = None;
            let layout = QuiltLayout { columns: 1, rows: 1, view_width: 1, view_height: 1 };
            *slot.lock().unwrap() = Some(Job {
                frame: Frame::Owned { width: 1, height: 1, rgba: vec![0, 0, 0, 255] },
                pc: push_constants(derived, &layout),
            });
            unsafe { libc::write(pipe_w, [1u8].as_ptr() as *const _, 1) };
            Ok(cbor_encode(&serde_json::json!({"error": 0})))
        }
        other => {
            println!("unhandled cmd {other:?} - replying ok");
            Ok(cbor_encode(&serde_json::json!({"error": 0})))
        }
    }
}

/// Decode the BMP pylightio wraps quilts in: BGR, bottom-up, rows padded
/// to 4 bytes. Returns top-down RGBA.
fn decode_bmp(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if data.len() < 54 || &data[0..2] != b"BM" {
        return Err("not a BMP".into());
    }
    let u32le = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
    let offset = u32le(10) as usize;
    let width = u32le(18);
    let height_raw = u32le(22) as i32;
    let bpp = u16::from_le_bytes([data[28], data[29]]);
    if bpp != 24 {
        return Err(format!("unsupported BMP bpp {bpp}"));
    }
    let bottom_up = height_raw > 0;
    let height = height_raw.unsigned_abs();
    let row_bytes = (width as usize * 3 + 3) & !3;
    let need = offset + row_bytes * height as usize;
    if data.len() < need {
        return Err(format!("BMP truncated: {} < {need}", data.len()));
    }
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height as usize {
        let src_y = if bottom_up { height as usize - 1 - y } else { y };
        let row = &data[offset + src_y * row_bytes..];
        for x in 0..width as usize {
            let (b, g, r) = (row[x * 3], row[x * 3 + 1], row[x * 3 + 2]);
            let o = (y * width as usize + x) * 4;
            rgba[o] = r;
            rgba[o + 1] = g;
            rgba[o + 2] = b;
            rgba[o + 3] = 255;
        }
    }
    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ciborium::Value as Cv;
    use lkg_bridged::shm::Header;

    fn text(s: &str) -> Cv {
        Cv::Text(s.into())
    }

    fn show_msg(settings: Vec<(Cv, Cv)>, bin: Option<Vec<u8>>) -> Vec<u8> {
        let quilt = Cv::Map(vec![(text("settings"), Cv::Map(settings))]);
        let mut top = vec![(
            text("cmd"),
            Cv::Map(vec![(text("show"), Cv::Map(vec![(text("quilt"), quilt)]))]),
        )];
        if let Some(b) = bin {
            top.push((text("bin"), Cv::Bytes(b)));
        }
        let mut out = Vec::new();
        ciborium::into_writer(&Cv::Map(top), &mut out).unwrap();
        out
    }

    struct Fixture {
        slot: Arc<Mutex<Option<Job>>>,
        pipe: [i32; 2],
        template: serde_json::Value,
        derived: lkg_core::Derived,
        state: ServeState,
    }

    impl Fixture {
        fn new() -> Fixture {
            let mut pipe = [0i32; 2];
            assert_eq!(
                unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
                0
            );
            let cal = Calibration::from_json(DEFAULT_CALIBRATION).unwrap();
            Fixture {
                slot: Arc::new(Mutex::new(None)),
                pipe,
                template: serde_json::json!({"error": 0}),
                derived: cal.derive(),
                state: ServeState::default(),
            }
        }

        fn handle(&mut self, raw: &[u8]) -> Result<Vec<u8>, String> {
            handle(raw, &self.slot, self.pipe[1], &self.template, &self.derived, 0, &mut self.state)
        }

        fn woken(&self) -> bool {
            let mut buf = [0u8; 8];
            unsafe { libc::read(self.pipe[0], buf.as_mut_ptr() as *mut _, 8) > 0 }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.pipe[0]);
                libc::close(self.pipe[1]);
            }
        }
    }

    #[test]
    fn shm_show_registers_and_nudges() {
        let mut fx = Fixture::new();
        let name = format!("lkg-handle-test-{}", std::process::id());
        let header = Header { width: 16, height: 8, vx: 4, vy: 2, nbuf: 3, invert: 1 };
        let client = ShmStream::create(&name, header).unwrap();
        unsafe { client.frame_mut(1).fill(0x77) };
        client.set_ready(1);

        let msg = show_msg(vec![(text("shm"), text(&name))], None);
        fx.handle(&msg).expect("shm show");
        assert!(fx.woken());
        let job = fx.slot.lock().unwrap().take().expect("job posted");
        match &job.frame {
            Frame::Shm(s) => {
                assert_eq!(s.header, header);
                assert_eq!(s.ready(), 1);
                assert!(unsafe { s.frame(1) }.iter().all(|&b| b == 0x77));
                // What the render loop does: consume, then the client's
                // flow control sees it.
                s.set_consumed(1);
            }
            Frame::Owned { .. } => panic!("expected shm frame"),
        }
        assert_eq!(job.pc.cols, 4);
        assert_eq!(job.pc.rows, 2);
        assert_eq!(job.pc.view_w, 4);
        assert_eq!(job.pc.view_h, 4);
        assert_ne!(job.pc.flags & 128, 0, "header invert must set the reflect flag");
        assert_eq!(client.consumed(), 1);

        // The second show is a pure nudge: same mapping, no reopen.
        fx.handle(&msg).expect("nudge");
        assert_eq!(fx.state.streams.len(), 1);

        // hide drops the registration.
        let mut hide = Vec::new();
        ciborium::into_writer(
            &Cv::Map(vec![(text("cmd"), Cv::Map(vec![(text("hide"), Cv::Map(vec![]))]))]),
            &mut hide,
        )
        .unwrap();
        fx.handle(&hide).expect("hide");
        assert!(fx.state.streams.is_empty());

        client.unlink();
    }

    #[test]
    fn shm_show_rejects_missing_stream() {
        let mut fx = Fixture::new();
        let msg = show_msg(vec![(text("shm"), text("lkg-no-such-stream"))], None);
        assert!(fx.handle(&msg).is_err());
        assert!(!fx.woken());
    }

    #[test]
    fn bmp_show_still_works() {
        let mut fx = Fixture::new();
        // 4x2 24-bit BMP, bottom-up, all-red pixels.
        let mut bmp = Vec::new();
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&[0; 8]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&4u32.to_le_bytes());
        bmp.extend_from_slice(&2i32.to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 24]);
        bmp.extend_from_slice(&[0, 0, 255].repeat(8));
        let msg = show_msg(
            vec![
                (text("vx"), Cv::Integer(2.into())),
                (text("vy"), Cv::Integer(2.into())),
            ],
            Some(bmp),
        );
        fx.handle(&msg).expect("bmp show");
        assert!(fx.woken());
        let job = fx.slot.lock().unwrap().take().expect("job posted");
        match &job.frame {
            Frame::Owned { width, height, rgba } => {
                assert_eq!((*width, *height), (4, 2));
                assert!(rgba.chunks(4).all(|p| p == [255, 0, 0, 255]));
            }
            Frame::Shm(_) => panic!("expected owned frame"),
        }
    }
}

/// Where the calibration came from, for the startup banner.
fn resolve_calibration(
    path: Option<&str>,
    panel: Option<&lkg_core::Panel>,
) -> (lkg_core::Calibration, &'static str) {
    if let Some(p) = path {
        let json = std::fs::read_to_string(p).expect("read calibration");
        return (Calibration::from_json(&json).expect("parse calibration"), "file");
    }
    // The panel's own EDID carries pitch/slope/center; the rest is
    // per-model. No vendor software needed.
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
