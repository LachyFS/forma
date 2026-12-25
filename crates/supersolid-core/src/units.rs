//! Document units: how lengths and angles are written, read back and stepped.
//!
//! Geometry is stored in metres and radians everywhere. A unit exists only at
//! the edges, where text comes in or goes out, so changing the document unit
//! never changes a model. Reading text is in [`crate::expression`].
use serde::{Deserialize, Serialize};
use std::fmt::Write;

/// Radians in one degree, the factor every typed angle is multiplied by.
pub(crate) const DEGREE: f64 = std::f64::consts::PI / 180.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum LengthUnit {
    #[serde(rename = "mm")]
    Millimetre,
    #[serde(rename = "cm")]
    Centimetre,
    #[serde(rename = "m")]
    Metre,
    #[serde(rename = "in")]
    Inch,
    #[serde(rename = "ft")]
    Foot,
}

impl LengthUnit {
    /// Every unit, in the order menus list them.
    pub const ALL: [Self; 5] = [
        Self::Millimetre,
        Self::Centimetre,
        Self::Metre,
        Self::Inch,
        Self::Foot,
    ];

    /// Metres in one of this unit.
    pub fn metres(self) -> f64 {
        match self {
            Self::Millimetre => 0.001,
            Self::Centimetre => 0.01,
            Self::Metre => 1.0,
            Self::Inch => 0.0254,
            Self::Foot => 0.3048,
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Millimetre => "mm",
            Self::Centimetre => "cm",
            Self::Metre => "m",
            Self::Inch => "in",
            Self::Foot => "ft",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Millimetre => "Millimetres",
            Self::Centimetre => "Centimetres",
            Self::Metre => "Metres",
            Self::Inch => "Inches",
            Self::Foot => "Feet",
        }
    }

    /// The unit written as `symbol`, in any case.
    pub fn from_symbol(symbol: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|unit| unit.symbol().eq_ignore_ascii_case(symbol))
    }

    /// How far the camera of an empty new document stands from its target, in
    /// metres, so a first part of an everyday size fills a good share of the
    /// view.
    pub fn default_view_distance(self) -> f32 {
        match self {
            Self::Millimetre | Self::Inch => 0.25,
            Self::Centimetre => 0.5,
            Self::Metre => 9.5,
            Self::Foot => 3.0,
        }
    }

    /// Decimals of a label, which is read at a glance. Fields show one more.
    fn label_places(self) -> i32 {
        match self {
            Self::Millimetre => 2,
            Self::Centimetre | Self::Inch => 3,
            Self::Metre | Self::Foot => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum AngleUnit {
    #[serde(rename = "deg")]
    Degree,
    #[serde(rename = "rad")]
    Radian,
}

impl AngleUnit {
    /// Radians in one of this unit.
    pub fn radians(self) -> f64 {
        match self {
            Self::Degree => DEGREE,
            Self::Radian => 1.0,
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Degree => "deg",
            Self::Radian => "rad",
        }
    }
}

/// The units a document is written in. Angles are degrees in every document,
/// so only the length unit is a choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Units {
    pub length: LengthUnit,
}

impl Units {
    /// The unit of bare angles in every document.
    pub const ANGLE: AngleUnit = AngleUnit::Degree;

    pub const fn new(length: LengthUnit) -> Self {
        Self { length }
    }

    /// Metres: what a file without a unit has always meant.
    pub const fn legacy() -> Self {
        Self::new(LengthUnit::Metre)
    }

    pub fn is_legacy(&self) -> bool {
        *self == Self::legacy()
    }

    /// What a new document starts with.
    pub const fn new_document() -> Self {
        Self::new(LengthUnit::Millimetre)
    }
}

/// Where a number is shown, which sets its precision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Viewport labels, history and status text.
    Label,
    /// A field that is not being edited.
    Field,
    /// Every digit needed to read the same number back.
    Exact,
}

/// A length in document units, without the unit.
pub fn length(metres: f32, units: Units, role: Role) -> String {
    let unit = units.length;
    let Some(exact) = Decimal::exact(metres, unit.metres()) else {
        return NOT_A_NUMBER.into();
    };
    match role {
        Role::Label => exact.shown(unit.label_places()),
        Role::Field => exact.shown(unit.label_places() + 1),
        Role::Exact => exact,
    }
    .text(false)
}

/// A length with its unit, such as `24.5 mm`.
pub fn length_unit(metres: f32, units: Units, role: Role) -> String {
    format!("{} {}", length(metres, units, role), units.length.symbol())
}

/// The text a length field opens with. Reading it back in the same unit gives
/// the identical `f32`, so a field that is opened and closed changes nothing.
pub fn edit_text(metres: f32, units: Units) -> String {
    Decimal::exact(metres, units.length.metres())
        .map(|exact| exact.text(false))
        .unwrap_or_default()
}

/// An angle in degrees with its sign, such as `45°`.
pub fn angle(radians: f32, role: Role) -> String {
    let Some(exact) = Decimal::exact(radians, DEGREE) else {
        return NOT_A_NUMBER.into();
    };
    let shown = match role {
        Role::Label | Role::Field => exact.shown(2),
        Role::Exact => exact,
    };
    format!("{}°", shown.text(false))
}

/// The text an angle field opens with: degrees that read back exactly.
pub fn angle_edit_text(radians: f32) -> String {
    Decimal::exact(radians, DEGREE)
        .map(|exact| exact.text(false))
        .unwrap_or_default()
}

/// An area with its unit, such as `1,440 mm²`.
pub fn area(square_metres: f64, units: Units) -> String {
    let unit = units.length;
    let value = square_metres / (unit.metres() * unit.metres());
    format!("{} {}²", measured(value), unit.symbol())
}

/// A volume with its unit. Cubic millimetres run into six digits for anything
/// larger than a bottle cap, so metric parts switch to cubic centimetres there.
pub fn volume(cubic_metres: f64, units: Units) -> String {
    let unit = match units.length {
        LengthUnit::Millimetre if cubic_metres.abs() >= 1.0e-4 * (1.0 - 1.0e-12) => {
            LengthUnit::Centimetre
        }
        unit => unit,
    };
    let value = cubic_metres / unit.metres().powi(3);
    format!("{} {}³", measured(value), unit.symbol())
}

/// Whole numbers in full, and decimals only until three digits are shown.
fn measured(value: f64) -> String {
    match Decimal::shortest(value) {
        Some(exact) => {
            let places = (2 - exact.leading()).max(0);
            exact.shown(places).text(true)
        }
        None => NOT_A_NUMBER.into(),
    }
}

/// Help for a length field, naming the unit a bare number gets.
pub fn length_hint(units: Units) -> String {
    let unit = match units.length {
        LengthUnit::Inch => "inches",
        LengthUnit::Foot => "feet",
        unit => unit.symbol(),
    };
    format!("Length in {unit}, or type a unit: 25.4mm, 1in, 3cm")
}

/// Write out the lengths in a kernel message. The kernel does not know the
/// document unit, and its messages are saved with the part, so it writes each
/// length as `{len:0.0123}` in metres and the reader picks the unit.
pub fn show_lengths(text: &str, units: Units) -> String {
    const OPEN: &str = "{len:";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let number = &rest[start + OPEN.len()..];
        let metres = number
            .find('}')
            .and_then(|end| Some((number[..end].trim().parse::<f64>().ok()?, end)));
        let Some((metres, end)) = metres else {
            // Not a length after all. Keep it, and look on behind it.
            out.push_str(&rest[..start + OPEN.len()]);
            rest = number;
            continue;
        };
        out.push_str(&rest[..start]);
        out.push_str(&length_unit(metres as f32, units, Role::Label));
        rest = &number[end + 1..];
    }
    out.push_str(rest);
    out
}

const NOT_A_NUMBER: &str = "?";

/// `si / factor` with enough digits that arithmetic on it still rounds to the
/// same `f32`.
pub(crate) fn full_text(si: f64, factor: f64) -> String {
    let value = si / factor;
    Decimal::search(value, 15, |read| {
        (read - value).abs() <= value.abs() * 1.0e-13
    })
    .or_else(|| Decimal::shortest(value))
    .map(|exact| exact.text(false))
    .unwrap_or_default()
}

/// A number as decimal digits: `digits * 10^exponent`. Rounding digits rather
/// than binary values shows what was typed: 0.0125 stored as an `f32` is a
/// little below 0.0125, and would otherwise round down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Decimal {
    negative: bool,
    digits: u64,
    exponent: i32,
}

impl Decimal {
    const ZERO: Self = Self {
        negative: false,
        digits: 0,
        exponent: 0,
    };

    /// Fewest digits that read back as the same `f32` after `* factor`.
    fn exact(si: f32, factor: f64) -> Option<Self> {
        Self::search(f64::from(si) / factor, 17, |read| {
            (read * factor) as f32 == si
        })
    }

    fn shortest(value: f64) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        Self::from_scientific(&format!("{value:e}"))
    }

    fn search(value: f64, max_digits: usize, accept: impl Fn(f64) -> bool) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        if value == 0.0 {
            return Some(Self::ZERO);
        }
        let mut text = String::with_capacity(24);
        for places in 0..max_digits {
            text.clear();
            write!(text, "{value:.places$e}").ok()?;
            if text.parse().is_ok_and(&accept) {
                return Self::from_scientific(&text);
            }
        }
        None
    }

    /// From Rust's own `1.25e-3` form.
    fn from_scientific(text: &str) -> Option<Self> {
        let (mantissa, exponent) = text.split_once('e')?;
        let mut exponent: i32 = exponent.parse().ok()?;
        let negative = mantissa.starts_with('-');
        let mut digits = 0u64;
        let mut after_point = false;
        for c in mantissa.bytes() {
            match c {
                b'.' => after_point = true,
                b'0'..=b'9' => {
                    digits = digits.checked_mul(10)?.checked_add(u64::from(c - b'0'))?;
                    exponent -= i32::from(after_point);
                }
                _ => {}
            }
        }
        Some(
            Self {
                negative,
                digits,
                exponent,
            }
            .trimmed(),
        )
    }

    fn trimmed(mut self) -> Self {
        if self.digits == 0 {
            return Self::ZERO;
        }
        while self.digits.is_multiple_of(10) {
            self.digits /= 10;
            self.exponent += 1;
        }
        self
    }

    /// The power of ten of the first digit: 2 for 340, -3 for 0.0012.
    fn leading(self) -> i32 {
        self.exponent + self.digits.checked_ilog10().unwrap_or(0) as i32
    }

    /// Keep `places` decimals. Halves round away from zero.
    fn round(self, places: i32) -> Self {
        let drop = -places - self.exponent;
        if drop <= 0 {
            return self;
        }
        let Some(unit) = 10u64.checked_pow(drop as u32) else {
            return Self::ZERO;
        };
        Self {
            // Halving the unit first cannot overflow, unlike adding to digits.
            digits: self.digits / unit + u64::from(self.digits % unit >= unit / 2),
            exponent: self.exponent + drop,
            ..self
        }
        .trimmed()
    }

    fn significant(self, count: i32) -> Self {
        self.round(count - 1 - self.leading())
    }

    /// Rounded for reading. A number that is not zero never reads as zero, and
    /// one above a million keeps six digits.
    fn shown(self, places: i32) -> Self {
        if self.digits == 0 {
            return self;
        }
        if self.leading() >= 6 {
            return self.significant(6);
        }
        match self.round(places) {
            rounded if rounded.digits == 0 => self.significant(2),
            rounded => rounded,
        }
    }

    /// Plain decimals from a millionth up to a billion, scientific outside.
    /// `grouped` separates thousands.
    fn text(self, grouped: bool) -> String {
        let mut out = String::with_capacity(24);
        if self.negative {
            out.push('-');
        }
        let digits = self.digits.to_string();
        let leading = self.leading();
        if self.digits != 0 && !(-6..9).contains(&leading) {
            out.push_str(&digits[..1]);
            if digits.len() > 1 {
                out.push('.');
                out.push_str(&digits[1..]);
            }
            let _ = write!(out, "e{leading}");
            return out;
        }
        let whole = (leading + 1).max(0) as usize;
        if whole == 0 {
            out.push('0');
        }
        for place in 0..whole {
            if grouped && place > 0 && (whole - place).is_multiple_of(3) {
                out.push(',');
            }
            out.push(digits.as_bytes().get(place).map_or('0', |&c| c.into()));
        }
        if digits.len() > whole {
            out.push('.');
            for _ in leading + 1..0 {
                out.push('0');
            }
            out.push_str(&digits[whole..]);
        }
        out
    }
}

/// A round step: 1, 2 or 5 times a power of ten of a unit. Kept as a mantissa
/// and exponent so multiples of it are the nearest number to a short decimal,
/// and a scrubbed field reads `3.2`, not `3.2000001`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    /// Metres or radians in the unit the step counts.
    factor: f64,
    mantissa: u8,
    exponent: i32,
}

impl Step {
    /// The largest round step of `unit` that is at most `metres`.
    pub fn floor(metres: f64, unit: LengthUnit) -> Self {
        // Out of range input comes from a view that has collapsed or not been
        // laid out yet. Any small step keeps a drag usable.
        let factor = unit.metres();
        let value = metres.abs() / factor;
        let value = if value.is_finite() {
            value.clamp(1.0e-9, 1.0e12)
        } else {
            1.0
        };
        // A value that is a round step already may sit just under it.
        let value = value * (1.0 + 1.0e-9);
        let mut exponent = value.log10().floor() as i32;
        let mut mantissa = value / 10f64.powi(exponent);
        if mantissa < 1.0 {
            exponent -= 1;
            mantissa *= 10.0;
        }
        Self {
            factor,
            mantissa: match mantissa {
                m if m >= 5.0 => 5,
                m if m >= 2.0 => 2,
                _ => 1,
            },
            exponent,
        }
    }

    /// Half a degree, the step of every angle field.
    pub fn angle() -> Self {
        Self {
            factor: DEGREE,
            mantissa: 5,
            exponent: -1,
        }
    }

    /// The step for precise dragging with Shift held.
    pub fn tenth(self) -> Self {
        Self {
            exponent: self.exponent - 1,
            ..self
        }
    }

    /// The step in metres or radians.
    pub fn size(self) -> f64 {
        self.multiple(1.0)
    }

    fn multiple(self, count: f64) -> f64 {
        let count = count * f64::from(self.mantissa);
        // Dividing by an exact power of ten rounds once, so the result is the
        // number a person would have typed.
        let value = if self.exponent < 0 {
            count / 10f64.powi(-self.exponent)
        } else {
            count * 10f64.powi(self.exponent)
        };
        value * self.factor
    }

    /// The nearest multiple of the step.
    pub fn snap(self, value: f64) -> f64 {
        self.multiple((value / self.size()).round())
    }

    /// The value of a field after dragging `pixels` sideways from `start`, one
    /// step a pixel. The result lands on a multiple of the step, and a drag
    /// that returns to where it began gives back exactly `start`.
    pub fn scrub(self, start: f32, pixels: f32) -> f32 {
        let moved = f64::from(pixels).round();
        if moved == 0.0 || !moved.is_finite() {
            return start;
        }
        self.snap(f64::from(start) + moved * self.size()) as f32
    }
}

/// The largest 1, 2 or 5 times a power of ten of `unit` that is at most
/// `metres`, in metres.
pub fn floor_125(metres: f64, unit: LengthUnit) -> f32 {
    Step::floor(metres, unit).size() as f32
}

/// A quantity with no natural step, such as light power, after dragging
/// `pixels`: one percent a pixel, or a tenth of that with `fine`. Three digits
/// are kept so the field stays short.
///
/// No ratio leads away from zero, so a drag upwards from there begins at
/// `least`, the smallest amount that is of use, with its first pixel.
pub fn scrub_ratio(start: f32, pixels: f32, fine: bool, least: f32) -> f32 {
    let rate = if fine { 1.001f64 } else { 1.01 };
    if pixels == 0.0 {
        return start;
    }
    let (from, pixels) = if start == 0.0 && pixels > 0.0 {
        (least, (pixels - 1.0).max(0.0))
    } else {
        (start, pixels)
    };
    let value = f64::from(from) * rate.powf(f64::from(pixels));
    Decimal::shortest(value)
        .map(|exact| exact.significant(if fine { 4 } else { 3 }).text(false))
        .and_then(|text| text.parse().ok())
        .filter(|value: &f32| value.is_finite())
        .unwrap_or(start)
}

#[cfg(test)]
mod tests {
    use super::{
        AngleUnit, DEGREE, Decimal, LengthUnit, Role, Step, Units, angle, angle_edit_text, area,
        edit_text, floor_125, length, length_hint, length_unit, scrub_ratio, show_lengths, volume,
    };
    use crate::expression::{ParseContext, Quantity, parse};

    const MM: Units = Units::new(LengthUnit::Millimetre);
    const CM: Units = Units::new(LengthUnit::Centimetre);
    const M: Units = Units::new(LengthUnit::Metre);
    const IN: Units = Units::new(LengthUnit::Inch);
    const FT: Units = Units::new(LengthUnit::Foot);

    fn random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    fn read(text: &str, units: Units) -> f32 {
        parse(text, Quantity::Length, &ParseContext::new(units))
            .unwrap()
            .value as f32
    }

    #[test]
    fn units_save_as_their_symbols() {
        assert_eq!(serde_json::to_string(&MM).unwrap(), r#"{"length":"mm"}"#);
        for unit in LengthUnit::ALL {
            let text = serde_json::to_string(&Units::new(unit)).unwrap();
            assert!(text.contains(&format!("\"{}\"", unit.symbol())));
            assert_eq!(
                serde_json::from_str::<Units>(&text).unwrap(),
                Units::new(unit)
            );
            assert_eq!(
                LengthUnit::from_symbol(&unit.symbol().to_uppercase()),
                Some(unit)
            );
        }
        assert!(Units::legacy().is_legacy() && !Units::new_document().is_legacy());
        assert_eq!(Units::new_document(), MM);
        assert_eq!(LengthUnit::from_symbol("yd"), None);
        assert_eq!(Units::ANGLE, AngleUnit::Degree);
    }

    #[test]
    fn edit_text_reads_back_the_identical_number_in_every_unit() {
        let mut state = 0x2545_f491_4f6c_dd1d;
        let mut longest = 0;
        for unit in LengthUnit::ALL {
            let units = Units::new(unit);
            for _ in 0..100_000 {
                // A tenth of a micrometre up to ten kilometres, either sign.
                let bits = random(&mut state);
                let power = (bits >> 40) as f64 / (1u64 << 24) as f64 * 11.0 - 7.0;
                let value = 10f64.powf(power) as f32 * if bits & 1 == 0 { 1.0 } else { -1.0 };
                let text = edit_text(value, units);
                assert_eq!(read(&text, units).to_bits(), value.to_bits(), "{text}");
                let digits = text.bytes().filter(u8::is_ascii_digit).count();
                longest = longest.max(digits - text.matches("0.").count());
                assert_eq!(length(value, units, Role::Exact), text);
            }
        }
        assert!(longest <= 16, "{longest} digits");
        for value in [f32::MAX, f32::MIN_POSITIVE, 1.0e-45, 1.0e8, -1.0e-9] {
            for unit in LengthUnit::ALL {
                let exact = Decimal::exact(value, unit.metres()).unwrap();
                let back: f64 = exact.text(false).parse().unwrap();
                assert_eq!((back * unit.metres()) as f32, value);
            }
        }
        assert_eq!(edit_text(0.0, MM), "0");
        assert_eq!(edit_text(-0.0, MM), "0");
        assert_eq!(edit_text(f32::NAN, MM), "");
    }

    #[test]
    fn typed_values_come_back_as_they_were_typed() {
        for thousandths in 1..200_000u32 {
            let text = Decimal {
                negative: false,
                digits: thousandths.into(),
                exponent: -3,
            }
            .trimmed()
            .text(false);
            assert_eq!(edit_text(read(&text, MM), MM), text);
        }
        for sixteenths in 1..20_000u32 {
            let text = (f64::from(sixteenths) / 16.0).to_string();
            assert_eq!(edit_text(read(&text, IN), IN), text);
        }
        for tenths in -3600..=3600 {
            let text = (f64::from(tenths) / 10.0).to_string();
            let cx = ParseContext::new(MM);
            let radians = parse(&text, Quantity::Angle, &cx).unwrap().value as f32;
            assert_eq!(angle_edit_text(radians), text);
        }
    }

    #[test]
    fn precision_follows_the_unit_and_the_role() {
        let value = 0.123_456_78_f32;
        for (units, label, field) in [
            (MM, "123.46", "123.457"),
            (CM, "12.346", "12.3457"),
            (M, "0.1235", "0.12346"),
            (IN, "4.861", "4.8605"),
            (FT, "0.405", "0.40504"),
        ] {
            assert_eq!(length(value, units, Role::Label), label);
            assert_eq!(length(value, units, Role::Field), field);
        }
        assert_eq!(length_unit(0.0245, MM, Role::Label), "24.5 mm");
        assert_eq!(length_unit(-0.0245, MM, Role::Label), "-24.5 mm");
        assert_eq!(length_unit(1.5, MM, Role::Label), "1500 mm");
        assert_eq!(length_unit(0.02, MM, Role::Field), "20 mm");
        assert_eq!(length(0.0, MM, Role::Label), "0");
        assert_eq!(length(f32::NAN, MM, Role::Label), "?");
    }

    #[test]
    fn halves_round_away_from_zero_as_typed() {
        // None of these is exact in binary; 0.0125 mm is stored just below.
        for (typed, label) in [
            ("0.125", "0.13"),
            ("2.345", "2.35"),
            ("-2.345", "-2.35"),
            ("1.005", "1.01"),
            ("0.995", "1"),
            ("9.999", "10"),
        ] {
            assert_eq!(length(read(typed, MM), MM, Role::Label), label, "{typed}");
        }
        assert_eq!(length(read("0.0125", MM), MM, Role::Field), "0.013");
    }

    #[test]
    fn small_and_large_numbers_stay_readable() {
        for (metres, label) in [
            (0.000_000_4, "0.0004 mm"),
            (0.000_000_123, "0.00012 mm"),
            (-0.000_000_4, "-0.0004 mm"),
            (1.0e-12, "1e-9 mm"),
            (1_234.567_8, "1234570 mm"),
            (100_000.0, "100000000 mm"),
            (1_234_567.0, "1.23457e9 mm"),
        ] {
            assert_eq!(length_unit(metres, MM, Role::Label), label);
        }
        assert_eq!(length_unit(999_999.0, M, Role::Label), "999999 m");
    }

    #[test]
    fn angles_are_degrees_with_two_decimals() {
        for (degrees, text) in [
            (45.0, "45°"),
            (-90.0, "-90°"),
            (22.5, "22.5°"),
            (33.333, "33.33°"),
            (0.001, "0.001°"),
            (0.0, "0°"),
        ] {
            assert_eq!(angle((degrees * DEGREE) as f32, Role::Label), text);
        }
        assert_eq!(
            angle(std::f32::consts::FRAC_PI_3, Role::Exact),
            "60°",
            "exact text is still the shortest"
        );
    }

    #[test]
    fn areas_and_volumes_keep_three_digits_and_group_thousands() {
        assert_eq!(area(0.024 * 0.060, MM), "1,440 mm²");
        assert_eq!(area(1.234_567e-6, MM), "1.23 mm²");
        assert_eq!(area(45.678e-6, MM), "45.7 mm²");
        assert_eq!(area(1_477.35e-6, MM), "1,477 mm²");
        assert_eq!(area(0.0014, M), "0.0014 m²");
        assert_eq!(area(0.0254 * 0.0254 * 2.5, IN), "2.5 in²");
        assert_eq!(volume(21_796.1e-9, MM), "21,796 mm³");
        assert_eq!(volume(99_999.0e-9, MM), "99,999 mm³");
        assert_eq!(volume(100_000.0e-9, MM), "100 cm³");
        assert_eq!(volume(123_456.0e-9, MM), "123 cm³");
        assert_eq!(volume(2_500.0e-9, CM), "2.5 cm³");
        assert_eq!(volume(12_345_678.0e-9, CM), "12,346 cm³");
        assert_eq!(volume(2.0, M), "2 m³");
        assert_eq!(volume(f64::INFINITY, M), "? m³");
    }

    #[test]
    fn round_steps_are_one_two_or_five_of_the_unit() {
        for (metres, unit, expected) in [
            (0.0517, LengthUnit::Millimetre, 0.05),
            (0.001, LengthUnit::Millimetre, 0.001),
            (0.000_999, LengthUnit::Millimetre, 0.0005),
            (0.000_04, LengthUnit::Millimetre, 0.000_02),
            (0.02, LengthUnit::Metre, 0.02),
            (0.0254, LengthUnit::Inch, 0.0254),
            (0.02, LengthUnit::Inch, 0.0127),
            (0.7, LengthUnit::Foot, 0.6096),
        ] {
            let step = floor_125(metres, unit);
            assert!((step - expected).abs() <= expected * 1.0e-6, "{step}");
        }
        for bad in [0.0, f64::NAN, f64::INFINITY] {
            let step = floor_125(bad, LengthUnit::Millimetre);
            assert!(step > 0.0 && step.is_finite(), "{bad}: {step}");
        }
    }

    #[test]
    fn scrubbing_lands_on_the_step_and_returns_to_the_start() {
        // A 60 mm view on a 1200 pixel tall viewport.
        let step = Step::floor(0.060 / 1200.0, LengthUnit::Millimetre);
        assert!((step.size() - 0.000_05).abs() < 1.0e-12);
        let start = read("3", MM);
        assert_eq!(edit_text(step.scrub(start, 2.0), MM), "3.1");
        assert_eq!(edit_text(step.scrub(start, -4.0), MM), "2.8");
        assert_eq!(edit_text(step.tenth().scrub(start, 1.0), MM), "3.005");
        let uneven = read("3.0171", MM);
        assert_eq!(step.scrub(uneven, 0.0), uneven);
        assert_eq!(edit_text(step.scrub(uneven, 1.0), MM), "3.05");
        // Every stop is a short number, in inches as well.
        for unit in LengthUnit::ALL {
            let units = Units::new(unit);
            let step = Step::floor(0.000_07, unit);
            for pixels in -500..500 {
                let text = edit_text(step.scrub(0.0123, pixels as f32), units);
                assert!(pixels == 0 || text.len() <= 9, "{text} {}", unit.symbol());
            }
        }
        let degrees = (30.0 * DEGREE) as f32;
        assert_eq!(angle_edit_text(Step::angle().scrub(degrees, 3.0)), "31.5");
        assert_eq!(
            angle_edit_text(Step::angle().tenth().scrub(degrees, -1.0)),
            "29.95"
        );
    }

    #[test]
    fn power_scrubs_by_ratio_at_any_size() {
        assert_eq!(scrub_ratio(300.0, 1.0, false, 0.1), 303.0);
        assert_eq!(scrub_ratio(0.3, 10.0, false, 0.1), 0.331);
        assert_eq!(scrub_ratio(0.3, -10.0, true, 0.1), 0.297);
        assert_eq!(scrub_ratio(123.456, 0.0, false, 0.1), 123.456);
        assert_eq!(scrub_ratio(f32::MAX, 500.0, false, 0.1), f32::MAX);
    }

    #[test]
    fn power_can_be_dragged_up_from_zero() {
        assert_eq!(scrub_ratio(0.0, 1.0, false, 0.05), 0.05);
        assert_eq!(scrub_ratio(0.0, 0.5, false, 0.05), 0.05);
        assert_eq!(scrub_ratio(0.0, 2.0, false, 0.05), 0.0505);
        assert_eq!(scrub_ratio(0.0, 201.0, false, 0.05), 0.366);
        assert_eq!(scrub_ratio(0.0, 0.0, false, 0.05), 0.0);
        assert_eq!(scrub_ratio(0.0, -40.0, false, 0.05), 0.0);
        // A light that is on follows its own power, however small.
        assert_eq!(scrub_ratio(0.001, 1.0, false, 0.05), 0.00101);
    }

    #[test]
    fn kernel_messages_show_lengths_in_the_document_unit() {
        let message = "The largest fillet here is {len:0.0123}, not {len:2.54e-2}.";
        assert_eq!(
            show_lengths(message, MM),
            "The largest fillet here is 12.3 mm, not 25.4 mm."
        );
        assert_eq!(
            show_lengths(message, IN),
            "The largest fillet here is 0.484 in, not 1 in."
        );
        assert_eq!(
            show_lengths(message, Units::legacy()),
            "The largest fillet here is 0.0123 m, not 0.0254 m."
        );
        for plain in [
            "",
            "No lengths, only {braces}.",
            "{len:",
            "{len:wide}",
            "ü{len:0.1",
        ] {
            assert_eq!(show_lengths(plain, MM), plain);
        }
        assert_eq!(show_lengths("{len:{len:0.001}", MM), "{len:1 mm");
    }

    #[test]
    fn hints_name_the_document_unit() {
        assert_eq!(
            length_hint(MM),
            "Length in mm, or type a unit: 25.4mm, 1in, 3cm"
        );
        assert!(length_hint(IN).starts_with("Length in inches,"));
    }
}
