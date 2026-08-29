# lkg

Native Linux tooling for Looking Glass lightfield displays. No vendor
binaries: calibration, lenticular rendering, and (eventually) the Bridge
wire protocol, in Rust.

- `lkg-core` - calibration parsing + derivation, quilt geometry, lenticular
  math. No GPU or Wayland dependencies.
- `lkg-m0` - milestone-0 harness: CPU lenticular compositor validated against
  Looking Glass Bridge 2.6.3's own output (`quilt` / `composite` / `diff` /
  `tone` subcommands).

Planned: `lkg-display` (wayland-client + ash Vulkan renderer) and
`lkg-bridged` (drop-in Bridge replacement speaking the NNG/CBOR protocol, so
Alice/LG and other HoloPlay clients work unchanged).

## Protocol notes (captured from Bridge 2.6.3)

- Transport: NNG Req0/Rep0 on `ipc:///tmp/holoplay-driver.ipc`.
- Encoding: CBOR `{'cmd': {...}, 'bin': <payload>}`; quilt payload is a
  windows BMP (BGR, bottom-up, rows padded to 4 bytes).
- `init {appid}` / `info {}` reply with
  `{devices: [{calibration, defaultQuilt, hardwareVersion, hwid, index,
  state, windowCoords}], error: 0, version}`.
- `show {targetDisplay, source: 'bindata', quilt: {type: 'image', settings:
  {vx, vy, vtotal, aspect, invert}}}` + BMP in `bin`; replies `{error: 0}`.
