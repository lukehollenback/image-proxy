//! The options segment: parsing, validation, and canonical form (spec §3.3, §3.4).

use crate::error::{ProxyError, excerpt};

/// The largest output width or height, in output pixels (spec §3.3, AC-U15).
pub const MAX_OUTPUT_SIDE: u32 = 4096;

/// How `w` and `h` are both honored (spec §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fit {
    #[default]
    Contain,
    Cover,
    Fill,
}

/// The resampling algorithm (spec §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    Lanczos3,
    Mitchell,
    CatmullRom,
    Bilinear,
    Hamming,
    Gaussian,
    Box,
    Nearest,
}

/// The corner radius as written in the URL (spec §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Radius {
    /// CSS pixels, multiplied by `dpr`.
    Pixels(u32),
    /// Percent of the output's shorter side, 1–50. A zero percent parses as `Pixels(0)`.
    Percent(u32),
}

impl Default for Radius {
    fn default() -> Self {
        Self::Pixels(0)
    }
}

impl Radius {
    fn is_zero(self) -> bool {
        self == Self::default()
    }
}

/// The output format (spec §5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    #[default]
    Auto,
    Png,
    Jpeg,
    Webp,
}

/// An opaque background color (spec §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub [u8; 3]);

/// The default JPEG quality (spec §3.3).
pub const DEFAULT_QUALITY: u8 = 85;

/// Parsed, validated options. Defaults match the table in spec §3.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fit: Fit,
    pub filter: Filter,
    /// The device pixel ratio in hundredths, 100–400.
    pub dpr_hundredths: u32,
    pub radius: Radius,
    pub background: Option<Rgb>,
    pub format: Format,
    pub quality: u8,
    pub version: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            width: None,
            height: None,
            fit: Fit::default(),
            filter: Filter::default(),
            dpr_hundredths: 100,
            radius: Radius::default(),
            background: None,
            format: Format::default(),
            quality: DEFAULT_QUALITY,
            version: None,
        }
    }
}

/// Short key and long alias for each option, in the order of the table in spec §3.3.
const KEYS: [(&str, &str); 10] = [
    ("w", "width"),
    ("h", "height"),
    ("fit", "fit"),
    ("filter", "filter"),
    ("dpr", "dpr"),
    ("r", "radius"),
    ("bg", "background"),
    ("f", "format"),
    ("q", "quality"),
    ("v", "version"),
];

const FILTERS: [(&str, Filter); 8] = [
    ("lanczos3", Filter::Lanczos3),
    ("mitchell", Filter::Mitchell),
    ("catmull-rom", Filter::CatmullRom),
    ("bilinear", Filter::Bilinear),
    ("hamming", Filter::Hamming),
    ("gaussian", Filter::Gaussian),
    ("box", Filter::Box),
    ("nearest", Filter::Nearest),
];

const FITS: [(&str, Fit); 3] = [("contain", Fit::Contain), ("cover", Fit::Cover), ("fill", Fit::Fill)];

const FORMATS: [(&str, Format); 4] = [
    ("auto", Format::Auto),
    ("png", Format::Png),
    ("jpeg", Format::Jpeg),
    ("webp", Format::Webp),
];

fn bad(message: String) -> ProxyError {
    ProxyError::BadRequest(message)
}

fn invalid(key: &str, value: &str, accepted: &str) -> ProxyError {
    bad(format!(
        "invalid value {} for option `{key}`; accepted: {accepted}",
        excerpt(value)
    ))
}

fn parse_int(key: &str, value: &str, min: u32, max: u32) -> Result<u32, ProxyError> {
    let accepted = format!("an integer from {min} to {max}");
    if value.is_empty() || value.len() > 5 || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid(key, value, &accepted));
    }
    let n: u32 = value.parse().map_err(|_| invalid(key, value, &accepted))?;
    if n < min || n > max {
        return Err(invalid(key, value, &accepted));
    }
    Ok(n)
}

fn parse_enum<T: Copy>(key: &str, value: &str, table: &[(&str, T)]) -> Result<T, ProxyError> {
    table
        .iter()
        .find(|(name, _)| *name == value)
        .map(|(_, v)| *v)
        .ok_or_else(|| {
            let names: Vec<&str> = table.iter().map(|(name, _)| *name).collect();
            invalid(key, value, &names.join(", "))
        })
}

fn parse_dpr(value: &str) -> Result<u32, ProxyError> {
    const ACCEPTED: &str = "a number from 1 to 4 with at most two decimals";
    let (whole, frac) = value.split_once('.').unwrap_or((value, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty()
        || whole.len() > 1
        || !digits(whole)
        || frac.len() > 2
        || (value.contains('.') && frac.is_empty())
        || !digits(frac)
    {
        return Err(invalid("dpr", value, ACCEPTED));
    }
    let frac_hundredths = match frac.len() {
        0 => 0,
        1 => frac.parse::<u32>().unwrap_or(0) * 10,
        _ => frac.parse::<u32>().unwrap_or(0),
    };
    let hundredths = whole.parse::<u32>().unwrap_or(0) * 100 + frac_hundredths;
    if !(100..=400).contains(&hundredths) {
        return Err(invalid("dpr", value, ACCEPTED));
    }
    Ok(hundredths)
}

fn parse_radius(value: &str) -> Result<Radius, ProxyError> {
    const ACCEPTED: &str = "an integer from 0 to 4096 (pixels), or 0p to 50p (percent)";
    match value.strip_suffix('p') {
        // AC-U19: a zero percent is the default radius, so it can't differ from `_`.
        Some(n) => parse_int("r", n, 0, 50)
            .map(|percent| {
                if percent == 0 {
                    Radius::default()
                } else {
                    Radius::Percent(percent)
                }
            })
            .map_err(|_| invalid("r", value, ACCEPTED)),
        None => parse_int("r", value, 0, 4096)
            .map(Radius::Pixels)
            .map_err(|_| invalid("r", value, ACCEPTED)),
    }
}

fn parse_background(value: &str) -> Result<Rgb, ProxyError> {
    const ACCEPTED: &str = "a 3- or 6-digit hex color without #, such as fff or 1a2b3c";
    if !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("bg", value, ACCEPTED));
    }
    let hex = |s: &str| u8::from_str_radix(s, 16).map_err(|_| invalid("bg", value, ACCEPTED));
    match value.len() {
        3 => {
            let expand = |i: usize| hex(&value[i..=i].repeat(2));
            Ok(Rgb([expand(0)?, expand(1)?, expand(2)?]))
        }
        6 => Ok(Rgb([hex(&value[0..2])?, hex(&value[2..4])?, hex(&value[4..6])?])),
        _ => Err(invalid("bg", value, ACCEPTED)),
    }
}

fn parse_version(value: &str) -> Result<String, ProxyError> {
    let ok = !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(value.to_string())
    } else {
        Err(invalid(
            "v",
            value,
            "1 to 32 characters of letters, digits, '.', '_' and '-'",
        ))
    }
}

/// Multiplies CSS pixels by a device pixel ratio and rounds to the nearest pixel, at least 1 (spec §5.2).
pub fn scale_by_dpr(css_pixels: u32, dpr_hundredths: u32) -> u32 {
    let scaled = (u64::from(css_pixels) * u64::from(dpr_hundredths) + 50) / 100;
    u32::try_from(scaled.max(1)).unwrap_or(u32::MAX)
}

impl Options {
    /// Parses the options segment of a request path (spec §3.3).
    pub fn parse(segment: &str) -> Result<Self, ProxyError> {
        if segment == "_" {
            return Ok(Self::default());
        }
        if segment.is_empty() {
            return Err(bad("the options segment is empty; use `_` for no options".to_string()));
        }

        let mut options = Self::default();
        let mut seen: Vec<&str> = Vec::new();
        let mut quality_given = false;

        for pair in segment.split(',') {
            let Some((key, value)) = pair.split_once('=') else {
                return Err(bad(format!("option {} is missing `=`", excerpt(pair))));
            };
            let Some((short, _)) = KEYS.iter().find(|(short, alias)| key == *short || key == *alias) else {
                return Err(bad(format!("unknown option {}", excerpt(key))));
            };
            if seen.contains(short) {
                return Err(bad(format!("option `{short}` is given more than once")));
            }
            seen.push(short);

            match *short {
                "w" => options.width = Some(parse_int("w", value, 1, MAX_OUTPUT_SIDE)?),
                "h" => options.height = Some(parse_int("h", value, 1, MAX_OUTPUT_SIDE)?),
                "fit" => options.fit = parse_enum("fit", value, &FITS)?,
                "filter" => options.filter = parse_enum("filter", value, &FILTERS)?,
                "dpr" => options.dpr_hundredths = parse_dpr(value)?,
                "r" => options.radius = parse_radius(value)?,
                "bg" => options.background = Some(parse_background(value)?),
                "f" => options.format = parse_enum("f", value, &FORMATS)?,
                "q" => {
                    options.quality = u8::try_from(parse_int("q", value, 1, 100)?).unwrap_or(DEFAULT_QUALITY);
                    quality_given = true;
                }
                "v" => options.version = Some(parse_version(value)?),
                other => unreachable!("KEYS lists `{other}` without a parser"),
            }
        }

        options.validate_combination(quality_given)?;
        Ok(options)
    }

    /// Checks rules that span options (AC-U15, AC-U16, AC-U17).
    fn validate_combination(&self, quality_given: bool) -> Result<(), ProxyError> {
        for (key, side) in [("w", self.width), ("h", self.height)] {
            if let Some(css) = side
                && scale_by_dpr(css, self.dpr_hundredths) > MAX_OUTPUT_SIDE
            {
                return Err(bad(format!(
                    "`{key}` times `dpr` is {} pixels, over the {MAX_OUTPUT_SIDE}-pixel limit",
                    scale_by_dpr(css, self.dpr_hundredths)
                )));
            }
        }
        if quality_given && matches!(self.format, Format::Png | Format::Webp) {
            return Err(bad(
                "`q` only applies to JPEG; PNG and WebP output here is lossless".to_string()
            ));
        }
        if self.format == Format::Jpeg && !self.radius.is_zero() && self.background.is_none() {
            return Err(bad(
                "JPEG cannot hold transparent corners; add a background color such as `bg=fff`".to_string(),
            ));
        }
        Ok(())
    }

    /// Whether any option other than `v` differs from its default, which means the source is
    /// transformed rather than passed through (spec §5.1, §5.6).
    pub fn has_transforms(&self) -> bool {
        let without_version = Self {
            version: None,
            ..self.clone()
        };
        without_version != Self::default()
    }

    /// The radius in output pixels for an output of the given size, clamped to half the shorter
    /// side (spec §5.3).
    pub fn radius_pixels(&self, width: u32, height: u32) -> f32 {
        let shorter = width.min(height) as f32;
        let radius = match self.radius {
            Radius::Pixels(0) => 0.0,
            Radius::Pixels(css) => scale_by_dpr(css, self.dpr_hundredths) as f32,
            Radius::Percent(percent) => shorter * percent as f32 / 100.0,
        };
        radius.min(shorter / 2.0)
    }

    /// The canonical options segment: short keys, defaults dropped, sorted by key, `_` when empty
    /// (spec §3.4).
    pub fn canonical(&self) -> String {
        let defaults = Self::default();
        let mut pairs: Vec<(&str, String)> = Vec::new();

        if let Some(Rgb([r, g, b])) = self.background {
            pairs.push(("bg", format!("{r:02x}{g:02x}{b:02x}")));
        }
        if self.dpr_hundredths != defaults.dpr_hundredths {
            let (whole, frac) = (self.dpr_hundredths / 100, self.dpr_hundredths % 100);
            let dpr = match frac {
                0 => format!("{whole}"),
                f if f % 10 == 0 => format!("{whole}.{}", f / 10),
                f => format!("{whole}.{f:02}"),
            };
            pairs.push(("dpr", dpr));
        }
        if self.format != defaults.format {
            pairs.push(("f", name_of(&FORMATS, self.format).to_string()));
        }
        if self.filter != defaults.filter {
            pairs.push(("filter", name_of(&FILTERS, self.filter).to_string()));
        }
        if self.fit != defaults.fit {
            pairs.push(("fit", name_of(&FITS, self.fit).to_string()));
        }
        if let Some(h) = self.height {
            pairs.push(("h", h.to_string()));
        }
        if self.quality != defaults.quality {
            pairs.push(("q", self.quality.to_string()));
        }
        match self.radius {
            r if r.is_zero() => {}
            Radius::Pixels(px) => pairs.push(("r", px.to_string())),
            Radius::Percent(percent) => pairs.push(("r", format!("{percent}p"))),
        }
        if let Some(v) = &self.version {
            pairs.push(("v", v.clone()));
        }
        if let Some(w) = self.width {
            pairs.push(("w", w.to_string()));
        }

        if pairs.is_empty() {
            return "_".to_string();
        }
        pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn name_of<T: Copy + PartialEq>(table: &[(&'static str, T)], value: T) -> &'static str {
    table
        .iter()
        .find(|(_, v)| *v == value)
        .map(|(name, _)| *name)
        .expect("every variant is in its table")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(segment: &str) -> Options {
        Options::parse(segment).unwrap_or_else(|e| panic!("{segment} should parse: {e:?}"))
    }

    fn reject(segment: &str) -> String {
        match Options::parse(segment) {
            Err(ProxyError::BadRequest(message)) => message,
            other => panic!("{segment} should be a 400, got {other:?}"),
        }
    }

    // AC-U10: `_` means no options.
    #[test]
    fn underscore_means_no_options_ac_u10() {
        assert_eq!(parse("_"), Options::default());
        assert!(!parse("_").has_transforms());
    }

    #[test]
    fn parses_every_option_in_short_and_long_form() {
        let short = parse("w=800,h=600,fit=cover,filter=mitchell,dpr=2,r=16,bg=fff,f=jpeg,q=70,v=abc");
        let long = parse(
            "width=800,height=600,fit=cover,filter=mitchell,dpr=2,radius=16,background=ffffff,format=jpeg,quality=70,version=abc",
        );
        assert_eq!(short, long);
        assert_eq!(short.width, Some(800));
        assert_eq!(short.height, Some(600));
        assert_eq!(short.fit, Fit::Cover);
        assert_eq!(short.filter, Filter::Mitchell);
        assert_eq!(short.dpr_hundredths, 200);
        assert_eq!(short.radius, Radius::Pixels(16));
        assert_eq!(short.background, Some(Rgb([255, 255, 255])));
        assert_eq!(short.format, Format::Jpeg);
        assert_eq!(short.quality, 70);
        assert_eq!(short.version.as_deref(), Some("abc"));
    }

    #[test]
    fn parses_every_filter_name() {
        for (name, filter) in FILTERS {
            assert_eq!(parse(&format!("filter={name}")).filter, filter);
        }
    }

    // AC-U11: an unknown key is named in the error.
    #[test]
    fn unknown_key_is_rejected_ac_u11() {
        assert!(reject("border-radius=16").contains("border-radius"));
    }

    // AC-U12: a key given twice, including as short form and alias.
    #[test]
    fn duplicate_key_is_rejected_ac_u12() {
        assert!(reject("w=1,w=2").contains("`w`"));
        assert!(reject("r=1,radius=2").contains("`r`"));
    }

    // AC-U13: out-of-range and unknown values name the key and the accepted values.
    #[test]
    fn invalid_values_are_rejected_ac_u13() {
        for (segment, key, accepted) in [
            ("w=0", "`w`", "1 to 4096"),
            ("w=4097", "`w`", "1 to 4096"),
            ("w=-1", "`w`", "1 to 4096"),
            ("w=1.5", "`w`", "1 to 4096"),
            ("h=abc", "`h`", "1 to 4096"),
            ("fit=stretch", "`fit`", "contain, cover, fill"),
            ("filter=cubic", "`filter`", "lanczos3"),
            ("dpr=0.5", "`dpr`", "1 to 4"),
            ("dpr=5", "`dpr`", "1 to 4"),
            ("dpr=1.234", "`dpr`", "two decimals"),
            ("dpr=1.", "`dpr`", "two decimals"),
            ("r=51p", "`r`", "50p"),
            ("r=4097", "`r`", "4096"),
            ("bg=#fff", "`bg`", "hex"),
            ("bg=ffff", "`bg`", "hex"),
            ("bg=ggg", "`bg`", "hex"),
            ("f=gif", "`f`", "auto, png, jpeg, webp"),
            ("q=0", "`q`", "1 to 100"),
            ("q=101", "`q`", "1 to 100"),
            ("v=", "`v`", "1 to 32"),
            ("v=a/b", "`v`", "1 to 32"),
        ] {
            let message = reject(segment);
            assert!(message.contains(key), "{segment}: {message}");
            assert!(message.contains(accepted), "{segment}: {message}");
        }
    }

    // AC-U14: an empty options segment, or a pair without `=`.
    #[test]
    fn empty_segment_and_missing_equals_are_rejected_ac_u14() {
        reject("");
        reject("w");
        reject("w=1,,h=2");
    }

    // AC-U15: `w` or `h` times `dpr` above 4096.
    #[test]
    fn output_over_limit_is_rejected_ac_u15() {
        reject("w=2049,dpr=2");
        reject("h=4096,dpr=1.01");
        assert_eq!(parse("w=2048,dpr=2").width, Some(2048));
    }

    // AC-U16: `q` with PNG or WebP output.
    #[test]
    fn quality_with_lossless_format_is_rejected_ac_u16() {
        assert!(reject("f=png,q=80").contains("`q`"));
        reject("f=webp,q=80");
        parse("f=jpeg,q=80");
        parse("q=80");
    }

    // AC-U17: JPEG with rounded corners needs a background.
    #[test]
    fn jpeg_with_radius_needs_background_ac_u17() {
        let message = reject("f=jpeg,r=16");
        assert!(message.contains("JPEG") && message.contains("bg="));
        reject("f=jpeg,r=5p");
        parse("f=jpeg,r=16,bg=fff");
        parse("f=jpeg,r=0");
    }

    // AC-U18: option order, aliases, and defaults don't change the canonical form.
    #[test]
    fn canonical_form_normalizes_order_aliases_and_defaults_ac_u18() {
        for segment in ["radius=16,w=800", "w=800,r=16", "r=16,fit=contain,w=800"] {
            assert_eq!(parse(segment).canonical(), "r=16,w=800");
        }
    }

    // AC-U19: a zero radius, in pixels or percent, is the default: it drops out of the canonical
    // form and leaves nothing to transform, so the shared cache key holds the passthrough.
    #[test]
    fn zero_radius_is_canonically_empty_ac_u19() {
        for segment in ["r=0", "r=0p", "_"] {
            let options = parse(segment);
            assert_eq!(options.canonical(), "_", "{segment}");
            assert_eq!(options, Options::default(), "{segment}");
            assert!(!options.has_transforms(), "{segment}");
        }
    }

    #[test]
    fn canonical_form_spells_every_option() {
        let options = parse("w=8,h=6,fit=cover,filter=catmull-rom,dpr=1.5,r=10p,bg=ABC,f=jpeg,q=70,v=x");
        assert_eq!(
            options.canonical(),
            "bg=aabbcc,dpr=1.5,f=jpeg,filter=catmull-rom,fit=cover,h=6,q=70,r=10p,v=x,w=8"
        );
        assert_eq!(parse("dpr=1.25").canonical(), "dpr=1.25");
        assert_eq!(parse("dpr=2.00").canonical(), "dpr=2");
        assert_eq!(parse(&options.canonical()), options);
    }

    #[test]
    fn version_alone_is_not_a_transform() {
        assert!(!parse("v=2").has_transforms());
        assert!(parse("f=png").has_transforms());
    }

    #[test]
    fn dpr_scales_and_rounds() {
        assert_eq!(scale_by_dpr(400, 200), 800);
        assert_eq!(scale_by_dpr(3, 150), 5);
        assert_eq!(scale_by_dpr(1, 100), 1);
    }

    // AC-T12, AC-T13, AC-T14: radius in output pixels, percent of the shorter side, clamped.
    #[test]
    fn radius_resolves_to_output_pixels() {
        assert_eq!(parse("r=16,dpr=2").radius_pixels(200, 100), 32.0);
        assert_eq!(parse("r=50p").radius_pixels(100, 100), 50.0);
        assert_eq!(parse("r=500").radius_pixels(100, 40), 20.0);
        assert_eq!(parse("_").radius_pixels(100, 40), 0.0);
    }
}
