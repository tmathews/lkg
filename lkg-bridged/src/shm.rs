//! Shared-memory quilt stream: the M3 live-ingest path.
//!
//! A BMP `show` round-trips ~9 MB of pixels through CBOR, a BMP encode and
//! a per-pixel decode for every frame. For live sources the pixels instead
//! live in a file the client creates (under `/dev/shm`, so it is plain
//! POSIX shm), laid out as a small header plus a ring of raw RGBA frames.
//! The existing NNG `show` message - with an `shm` key in the quilt
//! settings and no bindata - both registers the stream and serves as the
//! per-frame nudge, so no second channel is needed. NNG cannot carry file
//! descriptors, which also rules out dmabuf; a named path is what is left,
//! and it costs one extra memcpy (shm -> staging) per frame.
//!
//! ## Layout (all little-endian, 64-byte header)
//!
//! | offset | field    | who writes | meaning                              |
//! |--------|----------|------------|--------------------------------------|
//! | 0      | magic    | client     | `"LKGQ"` (0x5147_4B4C)               |
//! | 4      | version  | client     | 1                                    |
//! | 8      | width    | client     | quilt width in pixels                |
//! | 12     | height   | client     | quilt height in pixels               |
//! | 16     | vx       | client     | tile columns                         |
//! | 20     | vy       | client     | tile rows                            |
//! | 24     | nbuf     | client     | frames in the ring (2..=8; use 3)    |
//! | 28     | format   | client     | 1 = tightly packed RGBA8             |
//! | 32     | ready    | client     | atomic u64: highest complete frame   |
//! | 40     | consumed | server     | atomic u64: highest frame copied out |
//! | 48     | invert   | client     | nonzero = reflected view order       |
//! | 52..64 | reserved | -          | zero                                 |
//!
//! Frame `f` (numbered from 1) occupies buffer `f % nbuf` at offset
//! `64 + (f % nbuf) * width * height * 4`. Everything but the two counters
//! is fixed at creation; to change size or layout, create a new stream
//! under a new name.
//!
//! ## Protocol
//!
//! Client: write frame `f` into buffer `f % nbuf`, store `ready = f`
//! (release), send `show` with `settings.shm = <name>`. Before *writing*
//! frame `f`, wait until `consumed + nbuf > f` - the buffer about to be
//! overwritten may otherwise still be mid-copy on the server. The server
//! advances `consumed` to the `ready` it saw on every nudge (it renders
//! only the latest frame, skipping stale ones), so the wait always
//! terminates as long as each written frame is nudged.
//!
//! Server: on each nudge, load `ready` (acquire), memcpy that buffer into
//! the renderer's staging memory, store `consumed` (release), render.

use std::sync::atomic::{AtomicU64, Ordering};

pub const MAGIC: u32 = 0x5147_4B4C; // "LKGQ"
pub const VERSION: u32 = 1;
pub const HEADER_SIZE: usize = 64;
pub const FORMAT_RGBA8: u32 = 1;
pub const MAX_NBUF: u32 = 8;

const OFF_READY: usize = 32;
const OFF_CONSUMED: usize = 40;

/// The fixed (non-counter) header fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub vx: u32,
    pub vy: u32,
    pub nbuf: u32,
    pub invert: u32,
}

impl Header {
    pub fn frame_size(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 || self.width > 16384 || self.height > 16384 {
            return Err(format!("bad quilt size {}x{}", self.width, self.height));
        }
        if self.vx == 0
            || self.vy == 0
            || !self.width.is_multiple_of(self.vx)
            || !self.height.is_multiple_of(self.vy)
        {
            return Err(format!(
                "quilt {}x{} not divisible into {}x{} views",
                self.width, self.height, self.vx, self.vy
            ));
        }
        if self.nbuf < 2 || self.nbuf > MAX_NBUF {
            return Err(format!("nbuf {} outside 2..={MAX_NBUF}", self.nbuf));
        }
        Ok(())
    }
}

/// Resolve a client-supplied stream name to a filesystem path. Bare names
/// go under /dev/shm; absolute paths must be under /dev/shm or /tmp (the
/// latter because sandboxed clients - Blender's flatpak shares /tmp but
/// gets a private /dev/shm - and /tmp is tmpfs on the systems we care
/// about anyway). Anything that could walk elsewhere is rejected - the
/// socket is same-user IPC, but a path is still not something to take
/// verbatim.
pub fn resolve_path(name: &str) -> Result<String, String> {
    if let Some(rest) = name.strip_prefix("/dev/shm/").or_else(|| name.strip_prefix("/tmp/")) {
        resolve_path(rest).map(|_| name.to_string())
    } else if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.starts_with('.')
    {
        Ok(format!("/dev/shm/{name}"))
    } else {
        Err(format!("bad shm name {name:?} (want [A-Za-z0-9._-]+, not starting with '.')"))
    }
}

/// A mapped quilt stream. Role-agnostic: the server reads frames and
/// writes `consumed`, a client writes frames and `ready`.
pub struct ShmStream {
    ptr: *mut u8,
    len: usize,
    /// Identity of the mapped file, to notice when a client has replaced
    /// the file under the same name (the mapping would silently keep the
    /// dead inode alive otherwise).
    dev_ino: (u64, u64),
    pub header: Header,
    pub name: String,
}

// The mmap is plain memory; the counters are only touched through
// atomics.
unsafe impl Send for ShmStream {}
unsafe impl Sync for ShmStream {}

impl ShmStream {
    /// Map an existing stream created by a client.
    pub fn open(name: &str) -> Result<ShmStream, String> {
        let path = resolve_path(name)?;
        let cpath = std::ffi::CString::new(path.clone()).map_err(|_| "NUL in path")?;
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(format!("open {path}: {}", std::io::Error::last_os_error()));
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            unsafe { libc::close(fd) };
            return Err(format!("fstat {path}: {}", std::io::Error::last_os_error()));
        }
        let r = Self::map(fd, st.st_size as usize, name);
        unsafe { libc::close(fd) };
        r
    }

    /// Create a stream (client side). Fails if the file already exists so
    /// a stale stream is never silently reused with the wrong geometry.
    pub fn create(name: &str, header: Header) -> Result<ShmStream, String> {
        header.validate()?;
        let path = resolve_path(name)?;
        let cpath = std::ffi::CString::new(path.clone()).map_err(|_| "NUL in path")?;
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(format!("create {path}: {}", std::io::Error::last_os_error()));
        }
        let len = HEADER_SIZE + header.nbuf as usize * header.frame_size();
        if unsafe { libc::ftruncate(fd, len as libc::off_t) } != 0 {
            unsafe { libc::close(fd) };
            return Err(format!("ftruncate {path}: {}", std::io::Error::last_os_error()));
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        unsafe { libc::close(fd) };
        if ptr == libc::MAP_FAILED {
            return Err(format!("mmap {path}: {}", std::io::Error::last_os_error()));
        }
        let ptr = ptr as *mut u8;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let dev_ino = if unsafe { libc::stat(cpath.as_ptr(), &mut st) } == 0 {
            (st.st_dev, st.st_ino)
        } else {
            (0, 0)
        };
        let w32 = |off: usize, v: u32| unsafe {
            std::ptr::write(ptr.add(off) as *mut u32, v.to_le());
        };
        w32(0, MAGIC);
        w32(4, VERSION);
        w32(8, header.width);
        w32(12, header.height);
        w32(16, header.vx);
        w32(20, header.vy);
        w32(24, header.nbuf);
        w32(28, FORMAT_RGBA8);
        w32(48, header.invert);
        Ok(ShmStream { ptr, len, dev_ino, header, name: name.to_string() })
    }

    fn map(fd: i32, len: usize, name: &str) -> Result<ShmStream, String> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let dev_ino = if unsafe { libc::fstat(fd, &mut st) } == 0 {
            (st.st_dev, st.st_ino)
        } else {
            (0, 0)
        };
        if len < HEADER_SIZE {
            return Err(format!("{name}: {len} bytes is smaller than the header"));
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(format!("mmap {name}: {}", std::io::Error::last_os_error()));
        }
        let ptr = ptr as *mut u8;
        let r32 = |off: usize| -> u32 {
            u32::from_le(unsafe { std::ptr::read(ptr.add(off) as *const u32) })
        };
        let fail = |msg: String| {
            unsafe { libc::munmap(ptr as *mut _, len) };
            Err(msg)
        };
        if r32(0) != MAGIC {
            return fail(format!("{name}: bad magic {:#010x}", r32(0)));
        }
        if r32(4) != VERSION {
            return fail(format!("{name}: unsupported version {}", r32(4)));
        }
        if r32(28) != FORMAT_RGBA8 {
            return fail(format!("{name}: unsupported format {}", r32(28)));
        }
        let header = Header {
            width: r32(8),
            height: r32(12),
            vx: r32(16),
            vy: r32(20),
            nbuf: r32(24),
            invert: r32(48),
        };
        if let Err(e) = header.validate() {
            return fail(format!("{name}: {e}"));
        }
        let need = HEADER_SIZE + header.nbuf as usize * header.frame_size();
        if len < need {
            return fail(format!("{name}: {len} bytes, need {need}"));
        }
        Ok(ShmStream { ptr, len, dev_ino, header, name: name.to_string() })
    }

    /// Is the mapped file still the one at this stream's path? False once
    /// a client has unlinked or replaced it - a cached registration must
    /// then be reopened instead of silently serving the dead inode.
    pub fn is_current(&self) -> bool {
        let Ok(path) = resolve_path(&self.name) else { return false };
        let Ok(cpath) = std::ffi::CString::new(path) else { return false };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let exists = unsafe { libc::stat(cpath.as_ptr(), &mut st) } == 0;
        exists && (st.st_dev, st.st_ino) == self.dev_ino
    }

    fn counter(&self, off: usize) -> &AtomicU64 {
        // In-bounds (len >= HEADER_SIZE) and 8-aligned (mmap is
        // page-aligned, offsets 32/40).
        unsafe { &*(self.ptr.add(off) as *const AtomicU64) }
    }

    pub fn ready(&self) -> u64 {
        self.counter(OFF_READY).load(Ordering::Acquire)
    }

    pub fn set_ready(&self, v: u64) {
        self.counter(OFF_READY).store(v, Ordering::Release)
    }

    pub fn consumed(&self) -> u64 {
        self.counter(OFF_CONSUMED).load(Ordering::Acquire)
    }

    pub fn set_consumed(&self, v: u64) {
        self.counter(OFF_CONSUMED).store(v, Ordering::Release)
    }

    /// The ring buffer holding frame `seq`.
    ///
    /// # Safety
    /// The returned slice aliases client-writable memory; only read it for
    /// a `seq` the flow-control protocol guarantees stable (between
    /// loading `ready` and storing `consumed`).
    pub unsafe fn frame(&self, seq: u64) -> &[u8] {
        let size = self.header.frame_size();
        let off = HEADER_SIZE + (seq % self.header.nbuf as u64) as usize * size;
        std::slice::from_raw_parts(self.ptr.add(off), size)
    }

    /// Client side: the buffer to fill for frame `seq`.
    ///
    /// # Safety
    /// Only write a buffer the server is done with (`consumed + nbuf >
    /// seq`), and take at most one live `frame_mut` at a time.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn frame_mut(&self, seq: u64) -> &mut [u8] {
        let size = self.header.frame_size();
        let off = HEADER_SIZE + (seq % self.header.nbuf as u64) as usize * size;
        std::slice::from_raw_parts_mut(self.ptr.add(off), size)
    }

    /// Remove the backing file (client side, on shutdown).
    pub fn unlink(&self) {
        if let Ok(path) = resolve_path(&self.name) {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for ShmStream {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut _, self.len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_name(tag: &str) -> String {
        format!("lkg-shm-test-{tag}-{}", std::process::id())
    }

    #[test]
    fn roundtrip() {
        let name = tmp_name("roundtrip");
        let header =
            Header { width: 8, height: 4, vx: 4, vy: 2, nbuf: 3, invert: 1 };
        let w = ShmStream::create(&name, header).expect("create");
        let r = ShmStream::open(&name).expect("open");
        assert_eq!(r.header, header);
        // Frame 5 lands in buffer 5 % 3 = 2, distinct from frame 4's.
        unsafe { w.frame_mut(5).fill(0xAB) };
        unsafe { w.frame_mut(4).fill(0xCD) };
        w.set_ready(5);
        assert_eq!(r.ready(), 5);
        assert!(unsafe { r.frame(5) }.iter().all(|&b| b == 0xAB));
        r.set_consumed(5);
        assert_eq!(w.consumed(), 5);
        w.unlink();
    }

    #[test]
    fn create_rejects_bad_geometry() {
        let name = tmp_name("badgeo");
        let bad = Header { width: 10, height: 4, vx: 4, vy: 2, nbuf: 3, invert: 0 };
        assert!(ShmStream::create(&name, bad).is_err());
        let bad = Header { width: 8, height: 4, vx: 4, vy: 2, nbuf: 1, invert: 0 };
        assert!(ShmStream::create(&name, bad).is_err());
    }

    #[test]
    fn open_rejects_truncated() {
        let name = tmp_name("trunc");
        let header = Header { width: 8, height: 4, vx: 4, vy: 2, nbuf: 3, invert: 0 };
        let w = ShmStream::create(&name, header).expect("create");
        let path = resolve_path(&name).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(HEADER_SIZE as u64 + 10).unwrap();
        assert!(ShmStream::open(&name).is_err());
        w.unlink();
    }

    #[test]
    fn replaced_file_detected() {
        let name = tmp_name("replace");
        let header = Header { width: 8, height: 4, vx: 4, vy: 2, nbuf: 3, invert: 0 };
        let first = ShmStream::create(&name, header).expect("create");
        let server = ShmStream::open(&name).expect("open");
        assert!(server.is_current());
        // Client goes away and a new one recreates the same name.
        first.unlink();
        assert!(!server.is_current(), "unlinked file must invalidate the mapping");
        let second = ShmStream::create(&name, header).expect("recreate");
        assert!(!server.is_current(), "replaced file must invalidate the mapping");
        let reopened = ShmStream::open(&name).expect("reopen");
        assert!(reopened.is_current());
        second.unlink();
    }

    #[test]
    fn path_rules() {
        assert_eq!(resolve_path("a-b.c_1").unwrap(), "/dev/shm/a-b.c_1");
        assert_eq!(resolve_path("/dev/shm/ok").unwrap(), "/dev/shm/ok");
        assert_eq!(resolve_path("/tmp/lkg-quilt-1").unwrap(), "/tmp/lkg-quilt-1");
        assert!(resolve_path("../etc/passwd").is_err());
        assert!(resolve_path("/dev/shm/../etc").is_err());
        assert!(resolve_path("/tmp/../etc/passwd").is_err());
        assert!(resolve_path("/tmp/a/b").is_err());
        assert!(resolve_path("/etc/passwd").is_err());
        assert!(resolve_path(".hidden").is_err());
        assert!(resolve_path("").is_err());
    }
}
