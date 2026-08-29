//! Find Looking Glass panels among the DRM connectors.
//!
//! The kernel exposes each connector's EDID at
//! `/sys/class/drm/card*-<connector>/edid`; a Looking Glass panel is
//! recognized by its EDID manufacturer ID ("LKG"). This works on any
//! session type - it reads the same bytes the compositor does - and is the
//! same trick the lkg-edid daemon uses to work around XWayland.

use std::fs;

/// One connected Looking Glass panel.
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    /// DRM connector name, e.g. "DP-4". Matches `wl_output.name` on any
    /// compositor that names outputs after connectors (all major ones do).
    pub connector: String,
    /// The panel's display name from the EDID, e.g. "LKG-E15357".
    pub name: String,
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

/// The display product name (descriptor tag 0xFC), trimmed.
fn display_name(edid: &[u8]) -> Option<String> {
    // Four 18-byte descriptor blocks at offset 54.
    for i in 0..4 {
        let d = edid.get(54 + i * 18..54 + (i + 1) * 18)?;
        if d[0..3] == [0, 0, 0] && d[3] == 0xFC {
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
        found.push(Panel {
            connector: connector.to_string(),
            name: display_name(&edid).unwrap_or_else(|| "LKG".to_string()),
        });
    }
    found
}
