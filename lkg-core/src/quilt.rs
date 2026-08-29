//! Quilt geometry: a grid of views packed into one image.
//!
//! Convention (matches Looking Glass throughout): view 0 is the **leftmost**
//! camera position and lives in the **bottom-left** tile; views fill
//! left-to-right, bottom-to-top. Image row 0 is the top row of pixels.

/// How views are packed into a quilt image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuiltLayout {
    pub columns: u32,
    pub rows: u32,
    pub view_width: u32,
    pub view_height: u32,
}

impl QuiltLayout {
    pub fn total_views(&self) -> u32 {
        self.columns * self.rows
    }
    pub fn width(&self) -> u32 {
        self.columns * self.view_width
    }
    pub fn height(&self) -> u32 {
        self.rows * self.view_height
    }
}

/// The quilt shape Bridge advertises for this panel as its `defaultQuilt`.
///
/// Per-*model*, like the rest of the optics table in
/// [`crate::calibration::from_edid`], and keyed the same way - on the native
/// resolution. `lkg-bridged` reports this to clients and `lkg-cube` renders
/// it, so the shape a client is told to produce and the shape this workspace
/// produces are the same number in one place.
///
/// Unknown models get the Go's shape, which is the same fallback
/// [`crate::resolve_calibration`] already makes for their calibration.
pub fn default_quilt(cal: &crate::Calibration) -> QuiltLayout {
    let (w, h, columns, rows) = match (cal.screen_w as u32, cal.screen_h as u32) {
        // Go (portrait 1440x2560): 11x6 = 66 views of 372x682.
        (1440, 2560) => (4092, 4092, 11, 6),
        // Unknown model: the Go's shape, the same fallback
        // `resolve_calibration` makes for such a panel's calibration.
        _ => (4092, 4092, 11, 6),
    };
    QuiltLayout { columns, rows, view_width: w / columns, view_height: h / rows }
}

/// A quilt: tightly packed RGBA8 pixels plus their layout.
pub struct Quilt<'a> {
    pub layout: QuiltLayout,
    /// RGBA8, row-major, `layout.width() * layout.height() * 4` bytes,
    /// row 0 at the top.
    pub rgba: &'a [u8],
}

impl<'a> Quilt<'a> {
    pub fn new(layout: QuiltLayout, rgba: &'a [u8]) -> Result<Quilt<'a>, String> {
        let need = layout.width() as usize * layout.height() as usize * 4;
        if rgba.len() != need {
            return Err(format!(
                "quilt buffer is {} bytes, layout {}x{} needs {}",
                rgba.len(),
                layout.width(),
                layout.height(),
                need
            ));
        }
        Ok(Quilt { layout, rgba })
    }

    /// Nearest-neighbour sample of `view` at normalized (u, v), v = 0 at the
    /// **bottom** of the view (GL texture convention, which the quilt tiling
    /// is defined in).
    pub fn sample(&self, view: u32, u: f64, v: f64) -> [u8; 4] {
        let l = &self.layout;
        let view = view.min(l.total_views() - 1);
        let tx = view % l.columns;
        let ty = view / l.columns; // 0 = bottom row of tiles

        let px = (u.clamp(0.0, 1.0) * (l.view_width - 1) as f64).round() as u32;
        let py = (v.clamp(0.0, 1.0) * (l.view_height - 1) as f64).round() as u32;

        // Flip both the tile row and the in-view v to image coordinates
        // (row 0 = top).
        let x = tx * l.view_width + px;
        let y = (l.rows - 1 - ty) * l.view_height + (l.view_height - 1 - py);

        let i = (y as usize * l.width() as usize + x as usize) * 4;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2], self.rgba[i + 3]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Go's default quilt is what Bridge 2.6.3 advertises, and it is
    /// the one number `lkg-bridged` reports to clients and `lkg-cube`
    /// renders. Changing it should be a deliberate edit here, not a drift
    /// between two crates.
    #[test]
    fn the_go_default_quilt_is_bridges() {
        let cal = crate::Calibration::from_json(crate::DEFAULT_CALIBRATION).unwrap();
        assert_eq!((cal.screen_w as u32, cal.screen_h as u32), (1440, 2560), "the Go");
        let q = default_quilt(&cal);
        assert_eq!((q.width(), q.height()), (4092, 4092), "quiltX/quiltY");
        assert_eq!((q.columns, q.rows), (11, 6), "tileX/tileY");
        assert_eq!(q.total_views(), 66);
        assert_eq!((q.view_width, q.view_height), (372, 682));
    }

    #[test]
    fn tile_addressing() {
        // 2x2 quilt of 1x1 views: view N's pixel is value N.
        let l = QuiltLayout { columns: 2, rows: 2, view_width: 1, view_height: 1 };
        // Image rows top->bottom: tiles (2,3) then (0,1).
        let rgba: Vec<u8> = [2u8, 3, 0, 1]
            .iter()
            .flat_map(|&v| [v, v, v, 255])
            .collect();
        let q = Quilt::new(l, &rgba).unwrap();
        for view in 0..4 {
            assert_eq!(q.sample(view, 0.5, 0.5)[0], view as u8, "view {view}");
        }
    }
}
