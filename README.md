# lkg

Native Linux tooling for Looking Glass lightfield displays. No vendor
binaries and none needed: calibration, lenticular rendering, and the Bridge
wire protocol, in Rust. The panel is driven from its own EDID, and
applications that speak to Bridge speak to `lkg-bridged` unmodified.

- `lkg-core` - calibration parsing + derivation, quilt geometry, lenticular
  and camera math. No GPU or Wayland dependencies; start here if you are
  embedding rather than running.
- `lkg-display` - fullscreen Wayland + Vulkan renderer. Puts a quilt PNG on
  the panel.
- `lkg-bridged` - drop-in Looking Glass Bridge replacement. Existing clients
  connect unchanged.
- `lkg-cube` - realtime 3D demo, and the worked example of drawing your own
  scene straight into a GPU-resident quilt.
- `lkg-verify` - CPU reference compositor and image forensics. No GPU. Used
  to check the renderers against Bridge's own output.

## Requirements

A Wayland compositor, a Vulkan driver, and a Rust toolchain. Shaders are
committed as SPIR-V, so there is no shader compiler in the build.

    cargo build --release

## Show a quilt

    cargo run --release -p lkg-display -- quilt.png 8 6

The trailing numbers are the quilt's view columns and rows, which a quilt
file does not carry. `testdata/testquilt-4x4.png` is a 4x4 to try it with.

## Replace Bridge

    cargo run --release -p lkg-bridged

Serves Bridge's own socket (`ipc:///tmp/holoplay-driver.ipc`), so Alice and
anything else built against Bridge finds it without being reconfigured and
cannot tell the difference. Start it before the client. If the socket is
busy, the real Bridge is probably still running - note that it ignores
SIGTERM, so `pkill -9 -f LookingGlassBridge`.

`--socket URL` moves it elsewhere for side-by-side testing.

Clients that push live frames can skip the per-frame BMP encode with the
shared-memory path described in [DOCS.md](DOCS.md#live-quilt-streams). The
reference client for it doubles as an A/B benchmark:

    cargo run --release --example live-demo              # shared memory
    cargo run --release --example live-demo -- --bmp     # BMP, for comparison

## Realtime 3D

    cargo run --release -p lkg-cube

Starts windowed - drag it onto the panel and fullscreen it there. It draws
each view directly into a GPU-resident quilt, which is what an application
rendering its own scene should do rather than handing over finished quilts.

    cargo run --release -p lkg-cube -- --views 3x3 --quilt 1116x2046

`--views` and `--quilt` trade view count against resolution. `--focal` moves
the zero-parallax plane, which is the framing knob and the depth knob at
once; `--fov` and `--invert` are the other two worth reaching for.

    cargo run --release -p lkg-cube -- --dump /tmp/quilt.png

`--dump` writes one frame's quilt out as a flat PNG instead of displaying
it. Reach for it when something looks wrong on the panel - most of this
display's failure modes are indistinguishable from the sofa and obvious in
a quilt.

## Check the math

    cargo run --release -p lkg-verify -- quilt /tmp/q.png 4 4
    cargo run --release -p lkg-verify -- composite <cal.json> /tmp/q.png 4 4 /tmp/out.png
    cargo run --release -p lkg-verify -- diff /tmp/out.png <reference.png> /tmp/diff.png

`quilt` generates a parallax test pattern, `composite` runs the lenticular
pass on the CPU at panel size, and `diff` reports MAE and writes an
amplified error map. `tone`, `sweep`, `period`, `stripe`, and `cycles`
measure specific properties of a rendered frame; what each one is for is in
[DOCS.md](DOCS.md#validating-the-lenticular-math).

## Calibration

Automatic. Every binary here resolves calibration the same way, in order:

1. `--calibration <file.json>`, if given.
2. The panel's own EDID, which carries its factory calibration.
3. A built-in fallback, if no panel is found or the model is unrecognized.

Each binary prints which source it used at startup, and warns when it falls
back. There is nothing to install and no vendor software to run first - see
[DOCS.md](DOCS.md#calibration-lives-in-the-edid) for what is stored where.

## Getting it onto the panel

Some compositors map new windows onto the focused output, which can land a
fullscreen surface on the wrong monitor. What works everywhere is to start
windowed, drag the window onto the panel, and fullscreen it there.

`--connector NAME` names the output to use. `lkg-cube` is windowed by
default and takes `--fullscreen` to ask at map time; `lkg-display` and
`lkg-bridged` go fullscreen by default and take `--windowed` to stay off the
panel, which is also how to work on a machine with no Looking Glass
attached. Either way the compositor may decline. For an unattended setup, a
compositor rule for app_id `lkg-display` is the durable fix.

## Shared flags

`--calibration f` and `--connector NAME` work on all three binaries that
drive a panel. `lkg-display` and `lkg-bridged` also take `--y-term
tilt|raw`, `--no-blend`, and `--half-offset`, which switch the lenticular
pass between the variants that were tested against Bridge; the defaults are
the ones that matched, and the alternatives are kept because they are what
`lkg-verify sweep` searches over.

## More

[DOCS.md](DOCS.md) has the technical findings: how calibration was located
in the EDID, the captured Bridge wire protocol, how the lenticular math was
validated, the design of the quilt render target and the shared-memory
stream, and the bugs that were hard enough to be worth writing down.
