# Technical notes

How the pieces work, and how the unknowns were resolved. The README covers
installing and using this; what follows is the reverse engineering, the
design decisions behind the renderers, and the failures worth remembering.

- [Calibration lives in the EDID](#calibration-lives-in-the-edid)
- [HID protocol](#hid-protocol)
- [Bridge wire protocol](#bridge-wire-protocol-captured-from-bridge-263)
- [Validating the lenticular math](#validating-the-lenticular-math)
- [Window placement](#window-placement)
- [Rendering into the quilt](#rendering-into-the-quilt)
- [The inside-out cube](#the-inside-out-cube)
- [Camera math](#camera-math)
- [Live quilt streams](#live-quilt-streams)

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

## HID protocol

Informational. Bridge's HID traffic is JSON in a 3-byte frame (`45 05 07`),
terminated `\r`: request `{"cmd":"VERG","rid":1}`, reply
`{"cmd":"VERG","rid":1,"ack":3}`. `FVER` also appears in the binary. Not
needed for display - kept here because it is the only other thing the panel
is known to answer.

## Bridge wire protocol (captured from Bridge 2.6.3)

- Transport: NNG Req0/Rep0 on `ipc:///tmp/holoplay-driver.ipc`.
- Encoding: CBOR `{'cmd': {...}, 'bin': <payload>}`; quilt payload is a
  windows BMP (BGR, bottom-up, rows padded to 4 bytes).
- `init {appid}` / `info {}` reply with
  `{devices: [{calibration, defaultQuilt, hardwareVersion, hwid, index,
  state, windowCoords}], error: 0, version}`.
- `show {targetDisplay, source: 'bindata', quilt: {type: 'image', settings:
  {vx, vy, vtotal, aspect, invert}}}` + BMP in `bin`; replies `{error: 0}`.

`lkg-bridged --verify-bmp` checks the decoder against bytes captured from
the real client encoder.

## Validating the lenticular math

`testdata/` holds the pair everything was checked against: `testquilt-4x4.png`
going in, and `bridge-reference-4x4.png` - what Bridge itself rendered for
that quilt - coming out. The CPU compositor is diffed against that capture,
and the GPU renderers are diffed against the CPU compositor.

    cargo run --release -p lkg-verify -- \
        composite lkg-core/data/go-calibration.json testdata/testquilt-4x4.png 4 4 /tmp/ours.png
    cargo run --release -p lkg-verify -- \
        diff /tmp/ours.png testdata/bridge-reference-4x4.png /tmp/diff.png

That reports MAE 9.902, which is the tuned minimum, not an error budget that
happened to be met: the residual is the capture's tone curve rather than
geometry, which is what `tone` establishes by showing the mapping between the
two images is smooth and monotone. On-panel output from `lkg-display` is
pixel-identical to this CPU reference (MAE 0.007).

Several shader choices were genuinely ambiguous from reading Bridge's
uniforms, so they were settled by measurement instead:

- `sweep` runs every combination of the ambiguous options (`y_term`,
  view blending, half-view offset) against the capture and reports which
  reproduces it.
- `period` measures the lenticular period along a scanline by
  autocorrelation. This is what MAE cannot see: a view pattern that cycles
  over a shorter distance than Bridge's still scores well per-pixel, but the
  hologram sweeps faster in the hand and wraps early.
- `stripe` correlates a scanline against one some rows below and reports the
  lag that lines them up. The sign of that drift is the lenticular diagonal -
  the thing a mixed-up y convention silently mirrors, and which
  `lkg-core::lenticular` cites at the point the convention is chosen.
- `cycles` recovers the number of view cycles across the panel width per
  channel, a direct read of the view-progression rate stereo depends on.

The `invView` fold is the finding that most resisted reading. Bridge folds
`invView` into the uniforms it uploads rather than branching in the shader,
and measured against the capture that fold nets out to *no reflection at
all*: reflecting z reverses the physical view progression and every center
offset of the reflected family stays at the ~21-MAE zero-overlap plateau,
while the forward order plus a constant phase of 75/256 drops to MAE ~9.9.
In the hand, the reflected order is "sweeps the wrong way, too fast, snaps
through other angles". See `lkg-core::lenticular::INV_VIEW_PHASE`.

## Window placement

Compositors that map new windows onto the focused output (kosmos does) can
land a fullscreen surface on the wrong monitor. The re-assert loop that used
to chase this is gone: it fought the compositor, it silently overrode
`--windowed` - so that flag put the surface on the panel anyway - and it
still lost often enough to be worth nothing. What works on every compositor
is to start windowed, drag the window onto the panel and fullscreen it there,
which is what `lkg-cube` now defaults to. Fullscreen is still requested once
at map time when an output is named, and a compositor rule for app_id
`lkg-display` remains the durable fix for the unattended case.

## Rendering into the quilt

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
view rasterization.

## The inside-out cube

`lkg-cube --dump` renders one frame at a fixed three-quarter pose and writes
the quilt back out as a PNG. It exists because the failure modes of this
display all look the same from the sofa - "the cube is inside out" is
inverted view order, inverted culling, or nothing but a framing accident, and
only one of them survives being looked at as a flat image.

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

## Camera math

The camera math is the piece none of the rest of the repo needed:
`lkg-core::camera`. Views are sheared frusta, not rotated cameras - the
camera slides along its right vector and the projection shears back onto the
focal plane. Toe-in instead gives every view its own vertical keystone, which
survives a screenshot and falls apart in the hand. `viewCone` is the only
calibration field `derive()` does not carry through, because it is the only
one a *producer* needs and a consumer does not.

## Live quilt streams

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

Renderer side, frames update in place: a persistent, permanently-mapped
staging buffer receives the pixels and the copy is recorded into the same
command buffer as the draw that samples them. A same-size frame costs one
memcpy and zero allocations; the old path (destroy image, reallocate,
one-shot submit, `device_wait_idle`) only remains for size changes. This
speeds up BMP clients too.
