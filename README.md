# lkg

Native Linux tooling for Looking Glass lightfield displays. No vendor
binaries: calibration, lenticular rendering, and (eventually) the Bridge
wire protocol, in Rust.

- `lkg-core` - calibration parsing + derivation, quilt geometry, lenticular
  math. No GPU or Wayland dependencies.
- `lkg-verify` - the CPU reference compositor and the image forensics that
  validated it against Looking Glass Bridge 2.6.3's own output: `quilt` /
  `composite` to produce a frame, `diff` / `tone` / `sweep` / `period` /
  `stripe` / `cycles` to measure one. No GPU. `testdata/` holds the
  comparison pair everything was checked against.
- `lkg-display` - fullscreen wayland-client + ash Vulkan renderer; on-panel
  output is pixel-identical to the CPU reference (MAE 0.007).
- `lkg-bridged` - drop-in Bridge replacement: NNG/CBOR server on Bridge's
  socket feeding the same renderer. Alice/LG connects unchanged and cannot
  tell the difference; quilt BMP decode verified bit-exact against bytes from
  the real client encoder.
- `lkg-cube` - the realtime demo: a spinning cube drawn once per view
  straight into a GPU-resident quilt. Everything else in this repo consumes
  quilts; this is the one thing that makes them.

Window placement. Compositors that map new windows onto the focused output
(kosmos does) can land a fullscreen surface on the wrong monitor. The
re-assert loop that used to chase this is gone: it fought the compositor, it
silently overrode `--windowed` - so that flag put the surface on the panel
anyway - and it still lost often enough to be worth nothing. What works on
every compositor is to start windowed, drag the window onto the panel and
fullscreen it there, which is what `lkg-cube` now defaults to. Fullscreen is
still requested once at map time when an output is named, and a compositor
rule for app_id `lkg-display` remains the durable fix for the unattended
case.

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

Found by `LD_PRELOAD`ing `tools/hidspy.c` over Bridge and logging its hidapi
traffic: Bridge only ever asks the panel for a firmware version
(`{"cmd":"VERG","rid":1}` over a 3-byte HID header), never for calibration.
Verified field-by-field: what `lkg-bridged` serves from the EDID matches
Bridge's own calibration exactly, all 15 fields.

The shim is kept as the provenance for the claims above, not because
anything still needs it:

    cc -shared -fPIC -o /tmp/hidspy.so tools/hidspy.c -ldl
    HIDSPY_LOG=/tmp/hidspy.log LD_PRELOAD=/tmp/hidspy.so <bridge-binary>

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

## Realtime 3D (lkg-cube)

    cargo run --release -p lkg-cube                   # windowed: drag onto the panel, fullscreen it
    cargo run --release -p lkg-cube -- --fullscreen   # ask at map time, if your compositor obliges

A client that hands over finished quilts - a BMP `show`, or the shared-memory
stream below - still has to get its pixels onto the CPU first, which for a
live 3D scene means a GPU readback and a stall. An application that draws its
own scene should never do that: it should render the views straight into the
quilt and leave them there.

`Renderer::enable_quilt_target` makes that the same renderer rather than a
second one. The quilt image already carried `SAMPLED`; it now also carries
`COLOR_ATTACHMENT` and gets a depth buffer, so `begin_quilt_pass` /
`end_quilt_pass` open one rendering pass across the whole quilt, let the
caller draw each view into its own tile with nothing but a viewport change
between them, and then run the *unchanged* lenticular pass over the result.
Views and the pass that samples them share one command buffer and one
submission; no pixel touches the CPU.

Measured on the Go, at Bridge's own advertised quilt for the panel - 4092x4092,
11x6 = 66 views of 372x682 - the cube holds ~85 fps, about 1.4 Gpixel/s of
view rasterization. `--views` and `--quilt` trade view count against
resolution; `--focal` moves the zero-parallax plane, which is the framing
knob and the depth knob at once.

    cargo run --release -p lkg-cube -- --views 3x3 --quilt 1116x2046 \
        --dump /tmp/quilt.png

`--dump` renders one frame at a fixed three-quarter pose and writes the quilt
back out as a PNG. It exists because the failure modes of this display all
look the same from the sofa - "the cube is inside out" is inverted view
order, inverted culling, or nothing but a framing accident, and only one of
them survives being looked at as a flat image.

It has already earned its keep. The cube did render inside out, and none of
the plausible explanations was the cause: the front faces were being culled
and the interior drawn. Three faces meeting at a corner look identical
whether it is the near corner or the far one, so the dump alone would not
have shown it either - what did was giving opposite faces complementary
hues, so a quilt full of the wrong three colours is unambiguous. The winding
sign was measured correctly by a unit test and then paired with the wrong
`VkFrontFace` on a spec argument; the test now records that the pairing is
empirical.

A cube that reads as a hollow box being looked *into* rather than a solid
being looked *at* can also be inverted depth - the far face reaching one eye
before the near one. `--invert` reflects the view order and is the one-flag
test for that. Framing causes the same impression again on its own: a cube
large enough to be clipped by both frustum walls loses the convexity cue and
flips, which is why the default is sized by a test
(`the_default_framing_keeps_the_cube_on_screen`) rather than by eye - worst
case across the spin and both ends of the cone is 0.76 of the half-frame.

The camera math is the piece none of the rest of the repo needed:
`lkg-core::camera`. Views are sheared frusta, not rotated cameras - the
camera slides along its right vector and the projection shears back onto the
focal plane. Toe-in instead gives every view its own vertical keystone, which
survives a screenshot and falls apart in the hand. `viewCone` is the only
calibration field `derive()` does not carry through, because it is the only
one a *producer* needs and a consumer does not.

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
