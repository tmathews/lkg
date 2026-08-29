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

## Protocol notes (captured from Bridge 2.6.3)

- Transport: NNG Req0/Rep0 on `ipc:///tmp/holoplay-driver.ipc`.
- Encoding: CBOR `{'cmd': {...}, 'bin': <payload>}`; quilt payload is a
  windows BMP (BGR, bottom-up, rows padded to 4 bytes).
- `init {appid}` / `info {}` reply with
  `{devices: [{calibration, defaultQuilt, hardwareVersion, hwid, index,
  state, windowCoords}], error: 0, version}`.
- `show {targetDisplay, source: 'bindata', quilt: {type: 'image', settings:
  {vx, vy, vtotal, aspect, invert}}}` + BMP in `bin`; replies `{error: 0}`.
