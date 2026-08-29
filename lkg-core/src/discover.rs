//! Find Looking Glass panels among the DRM connectors.
//!
//! The kernel exposes each connector's EDID at
//! `/sys/class/drm/card*-<connector>/edid`; a Looking Glass panel is
//! recognized by its EDID manufacturer ID ("LKG"). This works on any
//! session type - it reads the same bytes the compositor does - and is the
//! same trick the lkg-edid daemon uses to work around XWayland.
//!
//! The EDID also *carries the factory calibration*, which is why Bridge can
//! identify a panel with only its HID interface present. Discovered by
//! logging Bridge's hidapi traffic (it only ever asks for a firmware
//! version) and then decoding the EDID fields:
//!
//! * bytes 12..16, nominally the "serial number", are `center` as a
//!   little-endian f32;
//! * the 0xFF serial *descriptor* holds base64 of two little-endian f32s,
//!   `pitch` then `slope`.
//!
//! Verified bit-exact against what Bridge 2.6.3 reports for the same panel.
//! Everything else in the calibration (DPI, viewCone, flips) is per-model,
//! not per-unit, so it comes from [`crate::calibration::model_defaults`].

use std::fs;

/// One connected Looking Glass panel.
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    /// DRM connector name, e.g. "DP-4". Matches `wl_output.name` on any
    /// compositor that names outputs after connectors (all major ones do).
    pub connector: String,
    /// The panel's display name from the EDID, e.g. "LKG-E15357".
    pub name: String,
    /// Native resolution from the EDID's preferred timing.
    pub width: u32,
    pub height: u32,
    /// Per-unit calibration carried in the EDID.
    pub pitch: f32,
    pub slope: f32,
    pub center: f32,
}

const EDID_HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

/// Decode the three-letter manufacturer ID packed into EDID bytes 8-9.
fn manufacturer(edid: &[u8]) -> Option<String> {
    if edid.len() < 10 {
        return None;
    }
    let v = u16::from_be_bytes([edid[8], edid[9]]);
    Some(
        [10u16, 5, 0]
            .iter()
            .map(|s| (b'A' + ((v >> s) & 0x1F) as u8 - 1) as char)
            .collect(),
    )
}

/// Text of the descriptor with the given tag (0xFC name, 0xFF serial).
fn descriptor_text(edid: &[u8], tag: u8) -> Option<String> {
    // Four 18-byte descriptor blocks at offset 54.
    for i in 0..4 {
        let d = edid.get(54 + i * 18..54 + (i + 1) * 18)?;
        if d[0..3] == [0, 0, 0] && d[3] == tag {
            let text: String = d[5..18]
                .iter()
                .take_while(|&&b| b != 0x0A)
                .map(|&b| b as char)
                .collect();
            return Some(text.trim().to_string());
        }
    }
    None
}

/// `center`: an f32 in the EDID's serial-number field.
fn edid_center(edid: &[u8]) -> Option<f32> {
    Some(f32::from_le_bytes(edid.get(12..16)?.try_into().ok()?))
}

/// `pitch` and `slope`: base64 in the 0xFF serial descriptor, decoding to
/// two little-endian f32s.
fn edid_pitch_slope(edid: &[u8]) -> Option<(f32, f32)> {
    let text = descriptor_text(edid, 0xFF)?;
    let raw = base64_decode(text.trim())?;
    if raw.len() < 8 {
        return None;
    }
    Some((
        f32::from_le_bytes(raw[0..4].try_into().ok()?),
        f32::from_le_bytes(raw[4..8].try_into().ok()?),
    ))
}

/// Native resolution from the first detailed timing descriptor.
fn edid_native_size(edid: &[u8]) -> Option<(u32, u32)> {
    let d = edid.get(54..72)?;
    let w = ((d[4] as u32 & 0xF0) << 4) | d[2] as u32;
    let h = ((d[7] as u32 & 0xF0) << 4) | d[5] as u32;
    (w > 0 && h > 0).then_some((w, h))
}

/// Minimal standard-alphabet base64 decoder (the EDID field is short and
/// always well-formed; a dependency would be overkill).
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a') as u32 + 26,
            b'0'..=b'9' => (c - b'0') as u32 + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }
    let bytes: Vec<u8> = s.bytes().filter(|&b| b != b'=' && !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        let n = chunk.len() * 6 / 8;
        for i in 0..n {
            out.push((acc >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

/// Scan sysfs for connected Looking Glass panels.
pub fn panels() -> Vec<Panel> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return found;
    };
    for entry in entries.flatten() {
        let dir = entry.file_name().to_string_lossy().into_owned();
        // card1-DP-4 -> DP-4
        let Some((_, connector)) = dir.split_once('-') else {
            continue;
        };
        let Ok(edid) = fs::read(entry.path().join("edid")) else {
            continue;
        };
        if !edid.starts_with(&EDID_HEADER) {
            continue;
        }
        if manufacturer(&edid).as_deref() != Some("LKG") {
            continue;
        }
        let (pitch, slope) = edid_pitch_slope(&edid).unwrap_or((0.0, 0.0));
        let (width, height) = edid_native_size(&edid).unwrap_or((0, 0));
        found.push(Panel {
            connector: connector.to_string(),
            name: descriptor_text(&edid, 0xFC).unwrap_or_else(|| "LKG".to_string()),
            width,
            height,
            pitch,
            slope,
            center: edid_center(&edid).unwrap_or(0.0),
        });
    }
    found
}
