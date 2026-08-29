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
        let cal = Calibration {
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
        };
        cal.validate()?;
        Ok(cal)
    }

    /// Reject a calibration whose numbers [`derive`](Self::derive) cannot
    /// use.
    ///
    /// Every field here is a divisor or a factor of the lenticular mapping,
    /// and a zero in any of them fails quietly rather than loudly: a zero
    /// `slope` makes `tilt` infinite, a zero `pitch` or `dpi` collapses the
    /// mapping so every subpixel selects the same view. Both reach the
    /// shader as uniforms and show up as a dead or garbage panel, a long way
    /// from the cause.
    ///
    /// This is not hypothetical for the EDID path: `pitch` and `slope` come
    /// from an *optional* descriptor, and a panel that does not carry one
    /// reads as zero rather than as absent.
    pub fn validate(&self) -> Result<(), String> {
        let checks = [
            ("slope", self.slope),
            ("pitch", self.pitch),
            ("DPI", self.dpi),
            ("screenW", self.screen_w),
            ("screenH", self.screen_h),
        ];
        for (name, v) in checks {
            if !v.is_finite() || v == 0.0 {
                return Err(format!("calibration {name} is {v}, which derive() cannot use"));
            }
        }
        Ok(())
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
            slope: self.slope,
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
    /// The raw calibration slope, kept for [`crate::lenticular::YTerm`].
    pub slope: f64,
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

impl Calibration {
    /// Serialize back to the JSON shape clients expect (the `{"value": N}`
    /// wrapping Bridge uses), so a daemon can serve what it resolved.
    pub fn to_json(&self) -> String {
        let v = |x: f64| format!("{{\"value\": {x}}}");
        format!(
            concat!(
                "{{\"DPI\": {}, \"center\": {}, \"configVersion\": \"{}\", ",
                "\"flipImageX\": {}, \"flipImageY\": {}, \"flipSubp\": {}, ",
                "\"fringe\": {}, \"invView\": {}, \"pitch\": {}, ",
                "\"screenH\": {}, \"screenW\": {}, \"serial\": \"{}\", ",
                "\"slope\": {}, \"verticalAngle\": {}, \"viewCone\": {}}}"
            ),
            v(self.dpi), v(self.center), self.config_version,
            v(self.flip_image_x), v(self.flip_image_y), v(self.flip_subp),
            v(self.fringe), v(self.inv_view), v(self.pitch),
            v(self.screen_h), v(self.screen_w), self.serial,
            v(self.slope), v(0.0), v(self.view_cone),
        )
    }
}

/// Build a full [`Calibration`] from what the EDID carries.
///
/// The EDID holds the three per-unit values (pitch, slope, center) plus the
/// panel size and serial. Everything else is per-*model* - the optics and
/// panel geometry are the same across units - so it comes from a table
/// keyed on resolution.
///
/// Returns `None` for a resolution this table does not know; dumping the
/// calibration from Bridge on such a panel is how a new row gets added.
///
/// Also `None` when the EDID did not actually carry usable per-unit values.
/// `pitch` and `slope` live in an *optional* descriptor, so
/// [`crate::panels`] reports zero for a panel that omits it - indistinguishable
/// from a real reading until [`Calibration::validate`] rejects it. Falling
/// back to the built-in calibration is wrong but visible; deriving from a
/// zero slope is wrong and silent.
pub fn from_edid(
    serial: &str,
    width: u32,
    height: u32,
    pitch: f32,
    slope: f32,
    center: f32,
) -> Option<Calibration> {
    // (screen_w, screen_h) -> (dpi, view_cone, inv_view, flip_subp)
    // Go (portrait 1440x2560): every field verified bit-exact against what
    // Bridge 2.6.3 reports for LKG-E15357.
    let (dpi, view_cone, inv_view, flip_subp) = match (width, height) {
        (1440, 2560) => (491.0, 54.0, 1.0, 0.0),
        _ => return None,
    };
    let cal = Calibration {
        dpi,
        pitch: pitch as f64,
        slope: slope as f64,
        center: center as f64,
        view_cone,
        inv_view,
        flip_image_x: 0.0,
        flip_image_y: 0.0,
        flip_subp,
        fringe: 0.0,
        screen_w: width as f64,
        screen_h: height as f64,
        serial: serial.to_string(),
        config_version: "3.0".to_string(),
    };
    cal.validate().ok().map(|()| cal)
}

/// The calibration this crate was developed against, as dumped from Bridge
/// 2.6.3 for a Looking Glass Go. Last-resort fallback when no panel is
/// present or its model is not in the [`from_edid`] table.
pub const DEFAULT_CALIBRATION: &str = include_str!("../testdata-go-calibration.json");

/// Which of the three sources a [`resolve_calibration`] result came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalibrationSource {
    /// An explicit file, e.g. a `--calibration` flag.
    File,
    /// The panel's own EDID - the normal path, no vendor software needed.
    Edid,
    /// A panel was found but [`from_edid`] does not know its model.
    BuiltinUnknownModel { width: u32, height: u32 },
    /// No Looking Glass panel was found at all.
    BuiltinNoPanel,
}

impl CalibrationSource {
    /// What the operator should be told when the resolution fell back.
    /// `None` when the calibration is real.
    pub fn warning(&self) -> Option<String> {
        match self {
            CalibrationSource::BuiltinUnknownModel { width, height } => Some(format!(
                "unknown panel model {width}x{height}; falling back to built-in calibration"
            )),
            _ => None,
        }
    }
}

impl std::fmt::Display for CalibrationSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CalibrationSource::File => "file",
            CalibrationSource::Edid => "EDID",
            CalibrationSource::BuiltinUnknownModel { .. } | CalibrationSource::BuiltinNoPanel => {
                "built-in fallback"
            }
        })
    }
}

/// Resolve a panel's calibration from the best source available.
///
/// Precedence: an explicit `path`, then `panel`'s EDID, then
/// [`DEFAULT_CALIBRATION`]. Every binary in this workspace resolves
/// calibration this way, so they all agree on what a given panel is.
///
/// Silent by design - the returned [`CalibrationSource`] carries both the
/// banner text (via `Display`) and any [`warning`](CalibrationSource::warning)
/// for the caller to print.
pub fn resolve_calibration(
    path: Option<&str>,
    panel: Option<&crate::Panel>,
) -> Result<(Calibration, CalibrationSource), String> {
    if let Some(p) = path {
        let json = std::fs::read_to_string(p)
            .map_err(|e| format!("read calibration {p}: {e}"))?;
        return Ok((Calibration::from_json(&json)?, CalibrationSource::File));
    }
    // The panel's own EDID carries pitch/slope/center; the rest is
    // per-model. No vendor software needed.
    let source = match panel {
        Some(p) => {
            if let Some(c) = from_edid(&p.name, p.width, p.height, p.pitch, p.slope, p.center) {
                return Ok((c, CalibrationSource::Edid));
            }
            CalibrationSource::BuiltinUnknownModel { width: p.width, height: p.height }
        }
        None => CalibrationSource::BuiltinNoPanel,
    };
    Ok((Calibration::from_json(DEFAULT_CALIBRATION)?, source))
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

    /// `pitch`/`slope` come from an optional EDID descriptor, so a panel
    /// that omits it reports zero - which is a Go-sized panel with no
    /// calibration, not a Go. Deriving from it gives `tilt = inf`.
    #[test]
    fn edid_without_calibration_is_rejected() {
        // Same size and serial as the real Go, but the descriptor was absent.
        assert!(
            from_edid("LKG-E15357", 1440, 2560, 0.0, 0.0, 0.0).is_none(),
            "zero pitch and slope must not pass as calibration"
        );
        // One missing field is enough.
        assert!(from_edid("LKG-E15357", 1440, 2560, 80.73, 0.0, 0.78).is_none(), "zero slope");
        assert!(from_edid("LKG-E15357", 1440, 2560, 0.0, -7.68, 0.78).is_none(), "zero pitch");
        // The real values still resolve.
        assert!(from_edid("LKG-E15357", 1440, 2560, 80.73, -7.68, 0.78).is_some());
    }

    /// The same guard on the file path: a hand-edited or truncated
    /// calibration must fail at parse, not as infinities in the shader.
    #[test]
    fn json_with_an_unusable_number_is_rejected() {
        for (field, bad) in [("slope", "0.0"), ("pitch", "0.0"), ("DPI", "0.0"), ("screenW", "0.0")]
        {
            let json = GO.replace(
                &format!("\"{field}\": {{\"value\": "),
                &format!("\"{field}\": {{\"value\": {bad}, \"unused\": "),
            );
            let err = Calibration::from_json(&json)
                .expect_err(&format!("{field} = {bad} must be rejected"));
            assert!(err.contains(field), "{field}: {err}");
        }
        assert!(Calibration::from_json(GO).is_ok(), "the real calibration still parses");
    }

    /// The EDID-derived calibration must equal what Bridge reports for the
    /// same panel - that equivalence is the whole basis for not needing
    /// Bridge to bootstrap a new machine.
    #[test]
    fn edid_calibration_matches_bridge() {
        // Values decoded from LKG-E15357's EDID: center from the
        // serial-number field, pitch/slope from base64 in the 0xFF
        // descriptor.
        let from_edid = super::from_edid(
            "LKG-E15357",
            1440,
            2560,
            80.731_308,
            -6.607_852_5,
            0.784_204,
        )
        .expect("known model");
        let from_bridge = Calibration::from_json(GO).unwrap();
        assert_eq!(from_edid.derive(), from_bridge.derive());
    }

    /// to_json must round-trip: a daemon serves this to clients, so any
    /// drift would hand them a subtly wrong calibration.
    #[test]
    fn to_json_round_trips() {
        let c = Calibration::from_json(GO).unwrap();
        let back = Calibration::from_json(&c.to_json()).expect("round trip parses");
        assert_eq!(c, back);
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
