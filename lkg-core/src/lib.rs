//! Looking Glass lightfield display fundamentals.
//!
//! This crate owns everything about the display that is *not* graphics or
//! transport: the factory calibration and the values derived from it, quilt
//! geometry, the lenticular mapping from screen subpixels to quilt views, and
//! (eventually) device discovery and HID calibration reads.
//!
//! It deliberately has no GPU or Wayland dependencies so that renderers,
//! daemons, and offline tools can all share it. The lenticular math here is a
//! straight port of the derivation Looking Glass's own client library
//! (pylightio) performs on the calibration JSON, validated pixel-wise against
//! Looking Glass Bridge 2.6.3 output.

pub mod calibration;
pub mod camera;
pub mod discover;
pub mod lenticular;
pub mod quilt;

pub use calibration::{
    from_edid, resolve_calibration, Calibration, CalibrationSource, Derived,
    DEFAULT_CALIBRATION,
};
pub use camera::{view_offsets, ViewOffsets};
pub use discover::{panels, Panel};
pub use lenticular::{composite_rgba, composite_rgba_with, Options, YTerm, INV_VIEW_PHASE};
pub use quilt::{default_quilt, Quilt, QuiltLayout, QuiltSource};
