# lkg

Native Linux tooling for Looking Glass lightfield displays. No vendor
binaries: calibration, lenticular rendering, and (eventually) the Bridge
wire protocol, in Rust.

- `lkg-core` - calibration parsing + derivation, quilt geometry, lenticular
  math. No GPU or Wayland dependencies.
- `lkg-m0` - milestone-0 harness: CPU lenticular compositor validated against
  Looking Glass Bridge 2.6.3's own output (`quilt` / `composite` / `diff` /
  `tone` subcommands).

- `lkg-display` - fullscreen wayland-client + ash Vulkan renderer; on-panel
  output is pixel-identical to the CPU reference (MAE 0.007).
- `lkg-bridged` - drop-in Bridge replacement: NNG/CBOR server on Bridge's
  socket feeding the same renderer. Alice/LG connects unchanged and cannot
  tell the difference; quilt BMP decode verified bit-exact against bytes from
  the real client encoder.

Known gap: window placement. Compositors that map new windows onto the
focused output (kosmos does) can land the fullscreen surface on the wrong
monitor; fullscreen-on-output is re-asserted until the configure matches the
panel size, but a compositor-side rule for app_id `lkg-display` is the real
fix.

## Calibration lives in the EDID

The panel's factory calibration is carried in its own EDID, so no vendor
software is needed to bootstrap a machine:

| Value | Where |
|---|---|
| `center` | bytes 12..16, the nominal "serial number" field, as LE f32 |
| `pitch`, `slope` | base64 in the 0xFF serial descriptor -> two LE f32 |
| `screenW`, `screenH` | first detailed timing descriptor |
| `serial` | 0xFC display-name descriptor |

Everything else (DPI, viewCone, flips) is per-model, not per-unit, and comes
from a small table keyed on resolution in `lkg-core::calibration`.

Found by `LD_PRELOAD`ing `hidspy.c` over Bridge and logging its hidapi
traffic: Bridge only ever asks the panel for a firmware version
(`{"cmd":"VERG","rid":1}` over a 3-byte HID header), never for calibration.
Verified field-by-field: what `lkg-bridged` serves from the EDID matches
Bridge's own calibration exactly, all 15 fields.

## HID protocol (informational)

Bridge's HID traffic is JSON in a 3-byte frame (`45 05 07`), terminated
`\r`: request `{"cmd":"VERG","rid":1}`, reply
`{"cmd":"VERG","rid":1,"ack":3}`. `FVER` also appears in the binary. Not
needed for display - kept here because it is the only other thing the panel
is known to answer.

## Protocol notes (captured from Bridge 2.6.3)

- Transport: NNG Req0/Rep0 on `ipc:///tmp/holoplay-driver.ipc`.
- Encoding: CBOR `{'cmd': {...}, 'bin': <payload>}`; quilt payload is a
  windows BMP (BGR, bottom-up, rows padded to 4 bytes).
- `init {appid}` / `info {}` reply with
  `{devices: [{calibration, defaultQuilt, hardwareVersion, hwid, index,
  state, windowCoords}], error: 0, version}`.
- `show {targetDisplay, source: 'bindata', quilt: {type: 'image', settings:
  {vx, vy, vtotal, aspect, invert}}}` + BMP in `bin`; replies `{error: 0}`.

## Live quilt streams (lkg-bridged extension)

A BMP `show` costs a CBOR round-trip of ~3 bytes/pixel plus an encode and a
per-pixel decode every frame - fine for stills, too slow for a live
viewport. `lkg-bridged` adds a shared-memory path: the client puts raw RGBA
frames in a file under `/dev/shm` (a 64-byte header plus a ring of 2-8
buffers) and the ordinary `show` message - with `settings: {shm: <name>}`
and no `bin` - registers the stream and doubles as the per-frame nudge, so
clients still speak plain NNG/CBOR. NNG cannot pass file descriptors, which
is also why dmabuf is out of reach on this transport.

Header layout, counters, and the flow-control rule (never overwrite a ring
buffer until `consumed + nbuf > frame`) are documented in
`lkg-bridged/src/shm.rs`. Geometry is fixed at stream creation; to change
it, create a new stream under a new name. `hide`/`wipe` drop all
registrations.

The reference client doubles as the benchmark:

    cargo run --release --example live-demo              # shm path
    cargo run --release --example live-demo -- --bmp     # old path, for A/B

Renderer side, frames now update in place: a persistent, permanently-mapped
staging buffer receives the pixels and the copy is recorded into the same
command buffer as the draw that samples them. A same-size frame costs one
memcpy and zero allocations; the old path (destroy image, reallocate,
one-shot submit, `device_wait_idle`) only remains for size changes. This
speeds up BMP clients too.
