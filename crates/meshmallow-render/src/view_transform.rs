//! Display transforms from scene-linear Rec.709 to display-encoded sRGB: the
//! CPU twin of `view_display` in shader.wgsl, used for denoised frames and
//! their exports. Keep the constants of both in sync.
//!
//! AgX follows Blender 5's "AgX Base" view (Eary Chow's AgX), analytically:
//! Rec.709 to Rec.2020, the inset matrix of Blender's AgX Log, a log2
//! encoding from -10 to +6.5 stops around 0.18, the AgX power sigmoid
//! (slope 2.4, toe and shoulder powers 1.5, pivot at 0.18 mapped to
//! 0.18^(1/2.4)), linearisation with 2.4, a hue restore that keeps 40 % of the
//! per-channel hue shift, the outset matrix, Rec.2020 to Rec.709 and the sRGB
//! encoding of Blender's sRGB display. Against Blender's OCIO transform it is
//! within 0.3 of an 8-bit level on average.

/// Largest scene-linear value either side feeds the transforms, so the GPU
/// never overflows; AgX and ACES are both saturated long before it.
pub const MAX_LINEAR: f64 = 65504.0;

/// Piecewise sRGB encoding of a display-linear value in 0..1.
pub fn srgb_oetf(v: f64) -> f64 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// The renderer's historical tone curve: Narkowicz's ACES fit per channel.
pub fn aces(rgb: [f64; 3]) -> [f64; 3] {
    rgb.map(|x| {
        let x = x.clamp(0.0, MAX_LINEAR);
        srgb_oetf((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14))
    })
}

/// Blender's Standard: the sRGB encoding of the clipped linear value.
pub fn standard(rgb: [f64; 3]) -> [f64; 3] {
    rgb.map(srgb_oetf)
}

// Rec.709 to Rec.2020, then the AgX inset (Blender's "AgX Log" matrix).
const AGX_INSET: [[f64; 3]; 3] = [
    [0.5448148158838267, 0.3737864660846888, 0.08139819451206926],
    [0.14041675882690663, 0.7541371002874192, 0.10544469543469456],
    [0.0888105397580592, 0.17887152236561357, 0.7323175926176142],
];
// The AgX outset, then Rec.2020 to Rec.709.
const AGX_OUTSET: [[f64; 3]; 3] = [
    [1.9648865734731156, -0.8559858717811577, -0.1089011098165509],
    [
        -0.29931300596717303,
        1.3263977763316406,
        -0.02708278263418931,
    ],
    [-0.16435319848747504, -0.2381837525316096, 1.402536986462909],
];
/// log2(0.18) - 10 and log2(0.18) + 6.5.
const AGX_MIN_EV: f64 = -12.473931188332411;
const AGX_MAX_EV: f64 = 4.026068811667588;
/// Share of the per-channel hue shift AgX keeps.
const AGX_HUE_SHIFT: f64 = 0.4;

fn mul(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// The AgX tone curve on log-encoded 0..1, returning a 2.4-power encoding.
/// Its scales make it pass through (0, 0) and (1, 1).
pub fn agx_sigmoid(x: f64) -> f64 {
    const X_PIVOT: f64 = 10.0 / 16.5;
    const Y_PIVOT: f64 = 0.4894370895738783;
    const SLOPE: f64 = 2.4;
    const POWER: f64 = 1.5;
    const TOE: f64 = 0.5656756066543747;
    const SHOULDER: f64 = 0.7151982862790444;
    let d = SLOPE * (x - X_PIVOT);
    let scale = if d < 0.0 { TOE } else { SHOULDER };
    Y_PIVOT + d / (1.0 + (d.abs() / scale).powf(POWER)).powf(1.0 / POWER)
}

/// HSV hue in 0..1 (0 for greys).
fn hue(c: [f64; 3]) -> f64 {
    let max = c[0].max(c[1]).max(c[2]);
    let delta = max - c[0].min(c[1]).min(c[2]);
    if delta <= 0.0 {
        return 0.0;
    }
    let h = if max == c[0] {
        let h = (c[1] - c[2]) / delta;
        if h < 0.0 { h + 6.0 } else { h }
    } else if max == c[1] {
        (c[2] - c[0]) / delta + 2.0
    } else {
        (c[0] - c[1]) / delta + 4.0
    };
    h / 6.0
}

/// `c` with its HSV hue replaced, keeping its HSV saturation and value.
fn with_hue(c: [f64; 3], h: f64) -> [f64; 3] {
    let v = c[0].max(c[1]).max(c[2]);
    if v <= 0.0 {
        return [0.0; 3];
    }
    let s = (v - c[0].min(c[1]).min(c[2])) / v;
    [5.0, 3.0, 1.0].map(|n: f64| {
        let k = (n + h * 6.0).rem_euclid(6.0);
        v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
    })
}

/// Blender's AgX Base view, from scene-linear Rec.709 to sRGB display values.
pub fn agx(rgb: [f64; 3]) -> [f64; 3] {
    let c = mul(&AGX_INSET, rgb.map(|v| v.clamp(0.0, MAX_LINEAR)));
    let before = hue(c);
    let formed = c.map(|v| {
        let log = (v.max(1e-10).log2() - AGX_MIN_EV) / (AGX_MAX_EV - AGX_MIN_EV);
        agx_sigmoid(log.clamp(0.0, 1.0)).max(0.0).powf(2.4)
    });
    let after = hue(formed);
    let shift = (after - before + 0.5).rem_euclid(1.0) - 0.5;
    let restored = with_hue(formed, (before + shift * AGX_HUE_SHIFT).rem_euclid(1.0));
    mul(&AGX_OUTSET, restored).map(srgb_oetf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(rgb: [f64; 3]) -> [f64; 3] {
        agx(rgb).map(|v| v * 255.0)
    }

    // Reference values: Blender 5.0.1's OCIO "AgX" view on the sRGB display,
    // in 8-bit levels, for the given scene-linear Rec.709 inputs.
    const BLENDER_AGX: [([f64; 3], [f64; 3]); 9] = [
        ([0.18; 3], [117.637, 117.636, 117.645]),
        ([1.0; 3], [196.594, 196.594, 196.600]),
        ([10.0; 3], [248.520, 248.520, 248.522]),
        ([0.0018; 3], [2.206, 2.206, 2.206]),
        // Skin and sky.
        ([0.45, 0.28, 0.21], [165.819, 140.993, 127.809]),
        ([0.35, 0.2, 0.14], [154.293, 122.476, 105.361]),
        ([0.6, 0.4, 0.32], [177.900, 159.239, 149.591]),
        ([0.25, 0.4, 0.8], [141.996, 162.523, 191.114]),
        ([0.4, 0.55, 0.85], [161.982, 175.260, 192.003]),
    ];
    // Pure primaries: the darkest channel sits where Blender's 57^3 LUT
    // interpolates steeply, so it differs by several levels.
    const BLENDER_PRIMARIES: [([f64; 3], [f64; 3]); 3] = [
        ([1.0, 0.0, 0.0], [218.787, 57.142, 32.943]),
        ([0.0, 1.0, 0.0], [110.276, 197.020, 81.198]),
        ([0.0, 0.0, 1.0], [20.168, 86.088, 209.479]),
    ];

    #[test]
    fn agx_matches_blender() {
        for (input, expected) in BLENDER_AGX {
            let actual = levels(input);
            for (a, e) in actual.iter().zip(expected) {
                assert!(
                    (a - e).abs() < 1.0,
                    "{input:?}: {actual:?} vs Blender {expected:?}"
                );
            }
        }
        for (input, expected) in BLENDER_PRIMARIES {
            let actual = levels(input);
            for (a, e) in actual.iter().zip(expected) {
                assert!(
                    (a - e).abs() < 10.0,
                    "{input:?}: {actual:?} vs Blender {expected:?}"
                );
            }
        }
        // Middle grey lands on Blender's value to a fraction of a level.
        assert!((levels([0.18; 3])[0] - 117.637).abs() < 0.3);
    }

    #[test]
    fn agx_sigmoid_spans_the_unit_square_through_its_pivot() {
        assert!(agx_sigmoid(0.0).abs() < 1e-9);
        assert!((agx_sigmoid(1.0) - 1.0).abs() < 1e-9);
        assert!((agx_sigmoid(10.0 / 16.5) - 0.18f64.powf(1.0 / 2.4)).abs() < 1e-12);
    }

    #[test]
    fn agx_keeps_black_black_and_greys_neutral_and_rising() {
        assert_eq!(agx([0.0; 3]).map(|v| (v * 255.0).round()), [0.0; 3]);
        let mut last = -1.0;
        for step in 0..=160 {
            let g = 0.18 * 2f64.powf(-10.0 + step as f64 * 0.1);
            let out = agx([g; 3]);
            assert!(out[0] >= last, "grey ramp must not fall at {g}");
            assert!((out[0] - out[1]).abs() < 1e-3 && (out[1] - out[2]).abs() < 1e-3);
            last = out[0];
        }
        assert!(
            last < 1.0 && last > 0.97,
            "the ramp approaches white: {last}"
        );
    }

    #[test]
    fn agx_desaturates_bright_colours_toward_white() {
        let spread = |c: [f64; 3]| {
            c.iter().cloned().fold(f64::MIN, f64::max) - c.iter().cloned().fold(f64::MAX, f64::min)
        };
        let red = agx([1.0, 0.0, 0.0]);
        let bright = agx([64.0, 0.0, 0.0]);
        let blinding = agx([4096.0, 0.0, 0.0]);
        assert!(spread(bright) < spread(red) && spread(blinding) < spread(bright));
        assert!(blinding.iter().all(|v| *v > 0.85), "{blinding:?}");
    }

    #[test]
    fn aces_and_standard_keep_their_curves() {
        // The fit maps 0.18 to 0.2669 linear, 141.13 in sRGB levels.
        assert!((aces([0.18; 3])[0] * 255.0 - 141.13).abs() < 0.02);
        assert!(
            aces([f64::from(f32::MAX); 3])
                .iter()
                .all(|v| (v - 1.0).abs() < 1e-12)
        );
        assert!((standard([0.18; 3])[0] * 255.0 - 117.65).abs() < 0.02);
        let clipped = standard([2.0, 0.0, -1.0]);
        assert!((clipped[0] - 1.0).abs() < 1e-12 && clipped[1] == 0.0 && clipped[2] == 0.0);
    }
}
