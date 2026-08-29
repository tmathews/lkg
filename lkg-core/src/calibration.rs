//! Factory calibration: the JSON the panel carries, and the derived values the
//! lenticular shader actually consumes.

use serde::Deserialize;

/// The calibration JSON wraps every number as `{"value": N}`.
#[derive(Deserialize)]
struct V {
    value: f64,
}

/// Raw calibration exactly as the panel (via Bridge or HID) reports it.
///
/// Field names match the JSON; see `go-calibration.json` for a real example
/// from a Looking Glass Go (config version 3.0).
#[derive(Deserialize)]
struct RawCalibration {
    #[serde(rename = "DPI")]
    dpi: V,
    pitch: V,
    slope: V,
    center: V,
    #[serde(rename = "viewCone")]
    view_cone: V,
    #[serde(rename = "invView")]
    inv_view: V,
    #[serde(rename = "flipImageX")]
    flip_image_x: V,
    #[serde(rename = "flipImageY")]
    flip_image_y: V,
    #[serde(rename = "flipSubp")]
    flip_subp: V,
    fringe: V,
    #[serde(rename = "screenW")]
    screen_w: V,
    #[serde(rename = "screenH")]
    screen_h: V,
    serial: String,
    #[serde(rename = "configVersion")]
    config_version: String,
}

/// A panel's factory calibration, flattened into plain numbers.
#[derive(Debug, Clone, PartialEq)]
pub struct Calibration {
    pub dpi: f64,
    /// Lenticular line frequency, in lines per inch.
    pub pitch: f64,
    /// Slope of the lenticular lines relative to the panel columns.
    pub slope: f64,
    /// Phase offset of the lenticular pattern.
    pub center: f64,
    /// Total viewing cone, degrees.
    pub view_cone: f64,
    /// 1.0 = the view order is inverted.
    pub inv_view: f64,
    pub flip_image_x: f64,
    pub flip_image_y: f64,
    pub flip_subp: f64,
    pub fringe: f64,
    /// Native panel size in pixels. Note the Go is a portrait panel:
    /// 1440x2560.
    pub screen_w: f64,
    pub screen_h: f64,
    /// Unit serial, e.g. "LKG-E15357".
    pub serial: String,
    pub config_version: String,
}

impl Calibration {
    /// Parse the calibration JSON as delivered by Bridge / the panel.
    pub fn from_json(json: &str) -> Result<Calibration, String> {
        let raw: RawCalibration =
            serde_json::from_str(json).map_err(|e| format!("calibration JSON: {e}"))?;
        Ok(Calibration {
            dpi: raw.dpi.value,
            pitch: raw.pitch.value,
            slope: raw.slope.value,
            center: raw.center.value,
            view_cone: raw.view_cone.value,
            inv_view: raw.inv_view.value,
            flip_image_x: raw.flip_image_x.value,
            flip_image_y: raw.flip_image_y.value,
            flip_subp: raw.flip_subp.value,
            fringe: raw.fringe.value,
            screen_w: raw.screen_w.value,
            screen_h: raw.screen_h.value,
            serial: raw.serial,
            config_version: raw.config_version,
        })
    }

    /// Compute the values the lenticular pass consumes.
    ///
    /// This is a verbatim port of pylightio's `__calculate_derived` (Looking
    /// Glass's own client library), including its sign conventions:
    ///
    /// ```text
    /// tilt  = screenH / (screenW * slope)
    /// pitch = -screenW / DPI * pitch_cal * sin(atan(|slope|))
    /// subp  = pitch / (3 * screenW)
    /// ri,bi = (2,0) if flipSubp else (0,2)
    /// ```
    pub fn derive(&self) -> Derived {
        let tilt = self.screen_h / (self.screen_w * self.slope);
        let pitch =
            -self.screen_w / self.dpi * self.pitch * self.slope.abs().atan().sin();
        let subp = pitch / (3.0 * self.screen_w);
        let (ri, bi) = if self.flip_subp != 0.0 { (2, 0) } else { (0, 2) };
        Derived {
            tilt,
            pitch,
            subp,
            center: self.center,
            inv_view: self.inv_view != 0.0,
            flip_x: self.flip_image_x != 0.0,
            flip_y: self.flip_image_y != 0.0,
            ri,
            bi,
            aspect: self.screen_w / self.screen_h,
            screen_w: self.screen_w as u32,
            screen_h: self.screen_h as u32,
        }
    }
}

/// Calibration reduced to what the lenticular mapping needs, with the pitch
/// pre-scaled to normalized screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Derived {
    pub tilt: f64,
    pub pitch: f64,
    /// One RGB subpixel's step along x, already scaled by `pitch`.
    pub subp: f64,
    pub center: f64,
    pub inv_view: bool,
    pub flip_x: bool,
    pub flip_y: bool,
    /// Which of the three per-subpixel samples feeds the red channel.
    pub ri: usize,
    /// Which feeds blue. Red and blue swap when `flipSubp` is set.
    pub bi: usize,
    pub aspect: f64,
    pub screen_w: u32,
    pub screen_h: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The calibration of the Looking Glass Go this crate was developed
    /// against, as dumped from Bridge 2.6.3.
    const GO: &str = r#"{
        "DPI": {"value": 491.0},
        "center": {"value": 0.7842040061950684},
        "configVersion": "3.0",
        "flipImageX": {"value": 0.0},
        "flipImageY": {"value": 0.0},
        "flipSubp": {"value": 0.0},
        "fringe": {"value": 0.0},
        "invView": {"value": 1.0},
        "pitch": {"value": 80.73130798339844},
        "screenH": {"value": 2560.0},
        "screenW": {"value": 1440.0},
        "serial": "LKG-E15357",
        "slope": {"value": -6.607852458953857},
        "verticalAngle": {"value": 0.0},
        "viewCone": {"value": 54.0}
    }"#;

    #[test]
    fn parses_real_go_calibration() {
        let c = Calibration::from_json(GO).unwrap();
        assert_eq!(c.serial, "LKG-E15357");
        assert_eq!(c.screen_w, 1440.0);
        assert_eq!(c.screen_h, 2560.0);
        assert!((c.slope - -6.607852458953857).abs() < 1e-12);
    }

    #[test]
    fn derived_matches_pylightio() {
        // Expected values computed by running pylightio's __calculate_derived
        // on the same JSON.
        let d = Calibration::from_json(GO).unwrap().derive();
        assert!((d.tilt - -0.269_040_174_371_453).abs() < 1e-9, "tilt {}", d.tilt);
        assert!((d.pitch - -234.102_422_991_461_05).abs() < 1e-6, "pitch {}", d.pitch);
        assert!((d.subp - d.pitch / 4320.0).abs() < 1e-12);
        assert_eq!((d.ri, d.bi), (0, 2));
        assert!(d.inv_view);
    }
}
