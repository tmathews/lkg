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
