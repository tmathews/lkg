//! Debug tool: open a live quilt stream and print what the server would
//! see - header, counters, and the leading bytes of the newest frame.
//!
//!   cargo run --release --example shm-inspect -- <name-or-path>

use lkg_bridged::shm::ShmStream;

fn main() {
    let name = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: shm-inspect <name-or-path>");
        std::process::exit(2);
    });
    let s = match ShmStream::open(&name) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot open stream: {e}");
            std::process::exit(1);
        }
    };
    let h = &s.header;
    println!(
        "{name}: {}x{} quilt, {}x{} views, {} ring buffers, invert={}",
        h.width, h.height, h.vx, h.vy, h.nbuf, h.invert
    );
    let (ready, consumed) = (s.ready(), s.consumed());
    println!("ready={ready} consumed={consumed}");
    if ready > 0 {
        let frame = unsafe { s.frame(ready) };
        let head: Vec<u8> = frame.iter().take(16).copied().collect();
        println!("frame {ready} first 16 bytes: {head:?}");
    }
}
