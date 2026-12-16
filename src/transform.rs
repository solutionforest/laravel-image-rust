//! Canonical URL transform specification, strict query parser, and HMAC-SHA256 signing.
//!
//! The canonical parameter order and signature format are shared identically with
//! `solutionforest/laravel-image-go` (see `contracts/golden-vectors.json`).

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::str::FromStr;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::color::{Background, Color};
use crate::filters::Filter;
use crate::format::{Format, OutputFormat};
use crate::image::{CropRect, Flip, Image, Position, hex_prefix, scaled_size};
use crate::quality::AutoQuality;
use crate::{Error, ImageConfig};

type HmacSha256 = Hmac<Sha256>;

/// Canonical parameter serialization order shared with `solutionforest/laravel-image-go`.
const PARAM_ORDER: [&str; 32] = [
    "w",
    "h",
    "dpr",
    "fit",
    "pos",
    "crop",
    "trim",
    "bg",
    "rot",
    "flip",
    "sharpen",
    "contrast",
    "brightness",
    "gamma",
    "saturation",
    "blur",
    "pixelate",
    "filter",
    "fm",
    "q",
    "icc",
    "anim",
    "progressive",
    "metadata",
    "addon",
    "addon_opt",
    "border",
    "radius",
    "pad",
    "overlay",
    "remote",
    "exp",
];

fn is_known_param(key: &str) -> bool {
    PARAM_ORDER.contains(&key)
}

/// Returns `true` when `name` is non-empty and only uses URL-safe `[A-Za-z0-9_.-]` characters,
/// so `p=<name>` never needs escaping and Rust/Go build identical URLs.
pub(crate) fn valid_preset_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn parse_preset_definition(query: &str) -> Result<HashMap<String, String>, Error> {
    let mut params = HashMap::new();
    for pair in query.trim().split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((raw_key, raw_val)) = pair.split_once('=') else {
            return Err(Error::InvalidParameter(format!(
                "preset parameter `{pair}` is missing `=value`"
            )));
        };
        let key = raw_key.trim();
        match key {
            "p" => {
                return Err(Error::InvalidParameter(
                    "a preset may not reference another preset".to_owned(),
                ));
            }
            "s" => {
                return Err(Error::InvalidParameter(
                    "a preset may not contain a signature".to_owned(),
                ));
            }
            "exp" => {
                return Err(Error::InvalidParameter(
                    "a preset may not contain `exp`; set expiry per link with `signed_url_until`"
                        .to_owned(),
                ));
            }
            other if !is_known_param(other) => {
                return Err(Error::InvalidParameter(format!(
                    "unknown preset parameter `{other}`"
                )));
            }
            other => {
                if params.contains_key(other) {
                    return Err(Error::InvalidParameter(format!(
                        "duplicate preset parameter `{other}`"
                    )));
                }
                params.insert(other.to_owned(), percent_decode(raw_val)?);
            }
        }
    }
    Ok(params)
}

#[allow(clippy::too_many_lines)]
fn apply_param(transform: &mut Transform, key: &str, val: &str) -> Result<(), Error> {
    match key {
        "w" => {
            if val.trim().eq_ignore_ascii_case("auto") {
                transform.auto_width = true;
                transform.width = None;
            } else {
                let w: u32 = parse_num(key, val)?;
                if w == 0 {
                    return Err(Error::InvalidParameter(
                        "w must be greater than 0".to_owned(),
                    ));
                }
                transform.width = Some(w);
                transform.auto_width = false;
            }
        }
        "h" => {
            let h: u32 = parse_num(key, val)?;
            if h == 0 {
                return Err(Error::InvalidParameter(
                    "h must be greater than 0".to_owned(),
                ));
            }
            transform.height = Some(h);
        }
        "dpr" => {
            let dpr: u8 = parse_num(key, val)?;
            if !(1..=4).contains(&dpr) {
                return Err(Error::InvalidParameter(
                    "dpr must be between 1 and 4".to_owned(),
                ));
            }
            transform.dpr = (dpr > 1).then_some(dpr);
        }
        "fit" => transform.fit = val.parse()?,
        "pos" => transform.position = val.parse()?,
        "crop" => transform.crop = Some(val.parse()?),
        "trim" => transform.trim = Some(val.parse()?),
        "bg" => transform.background = Some(val.parse()?),
        "rot" => {
            let deg: i16 = parse_num(key, val)?;
            if !(-359..=359).contains(&deg) {
                return Err(Error::InvalidParameter(
                    "rot must be between -359 and 359".to_owned(),
                ));
            }
            let norm = deg.rem_euclid(360) as u16;
            transform.rotate = (norm != 0).then_some(norm);
        }
        "flip" => transform.flip = Some(val.parse()?),
        "sharpen" => {
            let v: u8 = parse_num(key, val)?;
            if !(1..=100).contains(&v) {
                return Err(Error::InvalidParameter(
                    "sharpen must be between 1 and 100".to_owned(),
                ));
            }
            transform.sharpen = Some(v);
        }
        "contrast" => {
            let v: i8 = parse_num(key, val)?;
            if !(-100..=100).contains(&v) {
                return Err(Error::InvalidParameter(
                    "contrast must be between -100 and 100".to_owned(),
                ));
            }
            transform.contrast = (v != 0).then_some(v);
        }
        "brightness" => {
            let v: i8 = parse_num(key, val)?;
            if !(-100..=100).contains(&v) {
                return Err(Error::InvalidParameter(
                    "brightness must be between -100 and 100".to_owned(),
                ));
            }
            transform.brightness = (v != 0).then_some(v);
        }
        "gamma" => {
            let g: f32 = parse_num(key, val)?;
            if !(0.1..=10.0).contains(&g) || !g.is_finite() {
                return Err(Error::InvalidParameter(
                    "gamma must be between 0.1 and 10.0".to_owned(),
                ));
            }
            let h = (g * 100.0).round() as u16;
            transform.gamma_hundredths = (h != 100).then_some(h);
        }
        "saturation" => {
            let v: i8 = parse_num(key, val)?;
            if !(-100..=100).contains(&v) {
                return Err(Error::InvalidParameter(
                    "saturation must be between -100 and 100".to_owned(),
                ));
            }
            transform.saturation = (v != 0).then_some(v);
        }
        "blur" => {
            let v: u8 = parse_num(key, val)?;
            if !(1..=100).contains(&v) {
                return Err(Error::InvalidParameter(
                    "blur must be between 1 and 100".to_owned(),
                ));
            }
            transform.blur = Some(v);
        }
        "pixelate" => {
            let v: u8 = parse_num(key, val)?;
            if !(1..=100).contains(&v) {
                return Err(Error::InvalidParameter(
                    "pixelate must be between 1 and 100".to_owned(),
                ));
            }
            transform.pixelate = Some(v);
        }
        "filter" => {
            for part in val.split(',') {
                if part.trim().is_empty() {
                    return Err(Error::InvalidParameter(
                        "filter list contains an empty entry".to_owned(),
                    ));
                }
                let f: Filter = part.parse()?;
                if !transform.filters.contains(&f) {
                    transform.filters.push(f);
                }
            }
        }
        "fm" => transform.format = Some(val.parse()?),
        "q" => {
            let trimmed = val.trim();
            if trimmed.eq_ignore_ascii_case("auto")
                || trimmed.eq_ignore_ascii_case("auto:eco")
                || trimmed.eq_ignore_ascii_case("auto:best")
            {
                transform.auto_quality = Some(trimmed.parse()?);
                transform.quality = None;
            } else {
                let q: u8 = parse_num(key, val)?;
                if !(1..=100).contains(&q) {
                    return Err(Error::InvalidParameter(
                        "q must be between 1 and 100".to_owned(),
                    ));
                }
                transform.quality = Some(q);
                transform.auto_quality = None;
            }
        }
        "icc" => match val.trim().to_ascii_lowercase().as_str() {
            "strip" => transform.strip_icc = Some(true),
            "keep" => transform.strip_icc = Some(false),
            other => {
                return Err(Error::InvalidParameter(format!(
                    "icc must be strip or keep, not `{other}`"
                )));
            }
        },
        "anim" => match val.trim().to_ascii_lowercase().as_str() {
            "first" => transform.animation = AnimationMode::First,
            other => {
                return Err(Error::InvalidParameter(format!(
                    "anim must be first, not `{other}`"
                )));
            }
        },
        "progressive" => {
            transform.progressive = match val.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => true,
                "false" | "0" => false,
                other => {
                    return Err(Error::InvalidParameter(format!(
                        "progressive must be true or false, not `{other}`"
                    )));
                }
            };
        }
        "metadata" => {
            transform.metadata = match val.trim().to_ascii_lowercase().as_str() {
                "strip" | "none" => MetadataMode::Strip,
                "copyright" => MetadataMode::Copyright,
                "keep" => MetadataMode::Keep,
                other => {
                    return Err(Error::InvalidParameter(format!(
                        "metadata must be strip, copyright, or keep, not `{other}`"
                    )));
                }
            };
        }
        "addon" => {
            let name = val.trim();
            if !crate::addon::valid_addon_name(name) {
                return Err(Error::InvalidParameter(format!(
                    "addon name `{name}` must match [A-Za-z0-9_.-] and be at most 64 characters"
                )));
            }
            transform.addon = Some(AddonSpec {
                name: name.to_owned(),
                options: transform
                    .addon
                    .as_ref()
                    .and_then(|existing| existing.options.clone()),
            });
        }
        "addon_opt" => {
            let Some(addon) = transform.addon.as_mut() else {
                return Err(Error::InvalidParameter(
                    "addon_opt requires an addon parameter".to_owned(),
                ));
            };
            addon.options = if val.is_empty() {
                None
            } else {
                Some(val.to_owned())
            };
        }
        "border" => transform.border = Some(parse_border(val)?),
        "radius" => {
            let radius: u16 = parse_num(key, val)?;
            if radius > 1000 {
                return Err(Error::InvalidParameter(
                    "radius must be between 0 and 1000".to_owned(),
                ));
            }
            transform.radius = (radius > 0).then_some(radius);
        }
        "pad" => {
            let pad = parse_pad(val)?;
            if pad != [0; 4] {
                transform.pad = Some(pad);
            }
        }
        "overlay" => {
            let overlay = parse_overlay(val)?;
            normalize_path(&overlay.path)?;
            transform.overlay = Some(overlay);
        }
        "remote" => {
            let url = val.trim();
            if url.is_empty() {
                return Err(Error::InvalidParameter(
                    "remote must be a non-empty URL".to_owned(),
                ));
            }
            transform.remote = Some(url.to_owned());
        }
        "exp" => {
            let exp: u64 = parse_num(key, val)?;
            if exp == 0 {
                return Err(Error::InvalidParameter(
                    "exp must be a positive unix timestamp".to_owned(),
                ));
            }
            transform.expires_at = Some(exp);
        }
        other => {
            return Err(Error::InvalidParameter(format!(
                "unknown image parameter `{other}`"
            )));
        }
    }
    Ok(())
}

/// How a dynamic [`Transform`] fits an image into its requested width and height (`fit=...`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Fit {
    /// `resize`: exact width and height (stretches if aspect ratio differs).
    Resize,
    /// `scale`: inside width/height preserving aspect ratio (may upscale).
    Scale,
    /// `scale-down` (default): inside width/height preserving aspect ratio (never upscales).
    #[default]
    ScaleDown,
    /// `cover`: fills width and height, cropping overflow around `pos`.
    Cover,
    /// `contain`: fits inside width and height, padding empty space with `bg`.
    Contain,
}

impl Fit {
    /// Canonical lowercase value for the `fit` URL parameter.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resize => "resize",
            Self::Scale => "scale",
            Self::ScaleDown => "scale-down",
            Self::Cover => "cover",
            Self::Contain => "contain",
        }
    }
}

impl FromStr for Fit {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "resize" => Ok(Self::Resize),
            "scale" => Ok(Self::Scale),
            "scale-down" => Ok(Self::ScaleDown),
            "cover" => Ok(Self::Cover),
            "contain" => Ok(Self::Contain),
            other => Err(Error::InvalidParameter(format!(
                "fit must be resize, scale, scale-down, cover, or contain, not `{other}`"
            ))),
        }
    }
}

impl fmt::Display for Fit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Auto-trim specification (`trim=true` or `trim=<1..=100>` tolerance).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Trim {
    /// `trim=true` — trim with the default tolerance of 10.
    True,
    /// `trim=<tolerance>` — trim with an explicit `1..=100` tolerance.
    Tolerance(u8),
}

impl Trim {
    /// Tolerance percentage used by the pure trim scanner.
    #[must_use]
    pub const fn tolerance(self) -> u8 {
        match self {
            Self::True => 10,
            Self::Tolerance(value) => value,
        }
    }
}

impl FromStr for Trim {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("true") {
            return Ok(Self::True);
        }
        let tolerance: u8 = trimmed.parse().map_err(|_| {
            Error::InvalidParameter(format!(
                "trim must be true or a tolerance between 1 and 100, not `{value}`"
            ))
        })?;
        if !(1..=100).contains(&tolerance) {
            return Err(Error::InvalidParameter(
                "trim tolerance must be between 1 and 100".to_owned(),
            ));
        }
        Ok(Self::Tolerance(tolerance))
    }
}

impl fmt::Display for Trim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::True => f.write_str("true"),
            Self::Tolerance(value) => write!(f, "{value}"),
        }
    }
}

/// How an animated source (GIF/WebP) is handled (`anim=...`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnimationMode {
    /// Preserve animation when the output format supports it; otherwise resize frame-by-frame for
    /// GIF. Identity requests are served as the original bytes.
    #[default]
    Auto,
    /// Explicitly flatten to the first frame (`anim=first`).
    First,
}

impl AnimationMode {
    /// Canonical query value, or `None` for the default (`Auto`).
    #[must_use]
    pub const fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::First => Some("first"),
        }
    }
}

/// Addon selection (`addon=<name>` plus optional `addon_opt=<percent-encoded value>`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct AddonSpec {
    name: String,
    options: Option<String>,
}

impl fmt::Display for AddonSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

/// Border drawn around the transformed image (`border=<width>[,<hex>]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Border {
    width: u16,
    color: Color,
}

impl fmt::Display for Border {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.color == Color::WHITE {
            write!(f, "{}", self.width)
        } else {
            write!(f, "{},{}", self.width, Background::Color(self.color))
        }
    }
}

/// Overlay image placement (`overlay=<path>[,<opacity>[,<anchor>[,<x>,<y>]]]`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Overlay {
    path: String,
    opacity: u8,
    position: Position,
    x: i32,
    y: i32,
}

impl fmt::Display for Overlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.opacity == 100
            && self.position == Position::BottomRight
            && self.x == 0
            && self.y == 0
        {
            f.write_str(&self.path)
        } else {
            write!(
                f,
                "{},{},{},{},{}",
                self.path, self.opacity, self.position, self.x, self.y
            )
        }
    }
}

/// Parses `border=<width>[,<color>]`.
fn parse_border(value: &str) -> Result<Border, Error> {
    let mut parts = value.split(',');
    let width_text = parts.next().unwrap_or("").trim();
    let width: u16 = width_text.parse().map_err(|_| {
        Error::InvalidParameter("border width must be an integer between 1 and 1000".to_owned())
    })?;
    if !(1..=1000).contains(&width) {
        return Err(Error::InvalidParameter(
            "border width must be between 1 and 1000".to_owned(),
        ));
    }
    let color = match parts.next() {
        Some(text) => match text.trim().parse::<Background>()? {
            Background::Color(color) => color,
            Background::Dominant => {
                return Err(Error::InvalidParameter(
                    "border color must be a hex color or transparent".to_owned(),
                ));
            }
        },
        None => Color::WHITE,
    };
    if parts.next().is_some() {
        return Err(Error::InvalidParameter(
            "border must be `<width>` or `<width>,<color>`".to_owned(),
        ));
    }
    Ok(Border { width, color })
}

/// Parses `pad=<all>|<v>,<h>|<t>,<r>,<b>,<l>` with each value `0..=1000`.
fn parse_pad(value: &str) -> Result<[u16; 4], Error> {
    let mut parts = value.split(',');
    let mut nums = [0_u16; 4];
    let mut count = 0;
    for part in &mut parts {
        let text = part.trim();
        if text.is_empty() {
            return Err(Error::InvalidParameter(
                "pad values must be integers between 0 and 1000".to_owned(),
            ));
        }
        let n: u16 = text.parse().map_err(|_| {
            Error::InvalidParameter("pad values must be integers between 0 and 1000".to_owned())
        })?;
        if n > 1000 {
            return Err(Error::InvalidParameter(
                "pad values must be between 0 and 1000".to_owned(),
            ));
        }
        if count < 4 {
            nums[count] = n;
        }
        count += 1;
    }
    match count {
        1 => Ok([nums[0]; 4]),
        2 => Ok([nums[0], nums[1], nums[0], nums[1]]),
        4 => Ok(nums),
        _ => Err(Error::InvalidParameter(
            "pad must have 1, 2, or 4 comma-separated values".to_owned(),
        )),
    }
}

/// Parses `overlay=<path>[,<opacity>[,<anchor>[,<x>,<y>]]]`.
fn parse_overlay(value: &str) -> Result<Overlay, Error> {
    let parts: Vec<&str> = value.split(',').collect();
    if parts.is_empty() || parts.len() > 5 {
        return Err(Error::InvalidParameter(
            "overlay must be `<path>[,<opacity>[,<anchor>[,<x>,<y>]]]`".to_owned(),
        ));
    }
    let path = parts[0].trim();
    if path.is_empty() {
        return Err(Error::InvalidParameter(
            "overlay path must not be empty".to_owned(),
        ));
    }
    let opacity = if let Some(text) = parts.get(1) {
        let value: u8 = text.trim().parse().map_err(|_| {
            Error::InvalidParameter("overlay opacity must be between 0 and 100".to_owned())
        })?;
        if value > 100 {
            return Err(Error::InvalidParameter(
                "overlay opacity must be between 0 and 100".to_owned(),
            ));
        }
        value
    } else {
        100
    };
    let position = if let Some(text) = parts.get(2) {
        let position: Position = text.trim().parse()?;
        if matches!(
            position,
            Position::Focal { .. } | Position::Smart | Position::Face
        ) {
            return Err(Error::InvalidParameter(
                "overlay anchor must be center/top/bottom/left/right or a corner".to_owned(),
            ));
        }
        position
    } else {
        Position::BottomRight
    };
    let x = if let Some(text) = parts.get(3) {
        text.trim().parse::<i32>().map_err(|_| {
            Error::InvalidParameter("overlay x offset must be an integer".to_owned())
        })?
    } else {
        0
    };
    let y = if let Some(text) = parts.get(4) {
        text.trim().parse::<i32>().map_err(|_| {
            Error::InvalidParameter("overlay y offset must be an integer".to_owned())
        })?
    } else {
        0
    };
    if x.unsigned_abs() > 10_000 || y.unsigned_abs() > 10_000 {
        return Err(Error::InvalidParameter(
            "overlay offsets must be between -10000 and 10000".to_owned(),
        ));
    }
    Ok(Overlay {
        path: path.to_owned(),
        opacity,
        position,
        x,
        y,
    })
}

/// Metadata preservation mode (`metadata=...`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MetadataMode {
    /// Strip EXIF/GPS/XMP/IPTC/C2PA metadata (default).
    #[default]
    Strip,
    /// Preserve attribution-only metadata (C2PA/APP11, IPTC/APP13, XMP; not full EXIF).
    Copyright,
    /// Preserve source EXIF/XMP/IPTC/C2PA segments on JPEG/PNG output.
    Keep,
}

impl MetadataMode {
    /// Canonical query value, or `None` for the default (`Strip`).
    #[must_use]
    pub const fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Strip => None,
            Self::Copyright => Some("copyright"),
            Self::Keep => Some("keep"),
        }
    }
}

/// Builds a canonical query string and HMAC-SHA256 signature for on-the-fly dynamic URLs.
///
/// ```
/// use laravel_image::{Filter, Fit, Position, Transform, signed_url};
///
/// let transform = Transform::new()
///     .width(800)
///     .height(600)
///     .fit(Fit::Cover)
///     .position(Position::focal(0.5, 0.3))
///     .sharpen(15)
///     .filter(Filter::Warm)
///     .auto_format();
///
/// let url = signed_url("/img", "my-secret-key", "photos/hero.jpg", &transform)?;
/// assert!(url.starts_with("/img/photos/hero.jpg?w=800&h=600&fit=cover"));
/// # Ok::<(), laravel_image::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Transform {
    width: Option<u32>,
    auto_width: bool,
    height: Option<u32>,
    dpr: Option<u8>,
    fit: Fit,
    position: Position,
    crop: Option<CropRect>,
    trim: Option<Trim>,
    background: Option<Background>,
    rotate: Option<u16>,
    flip: Option<Flip>,
    sharpen: Option<u8>,
    contrast: Option<i8>,
    brightness: Option<i8>,
    gamma_hundredths: Option<u16>,
    saturation: Option<i8>,
    blur: Option<u8>,
    pixelate: Option<u8>,
    filters: Vec<Filter>,
    format: Option<OutputFormat>,
    quality: Option<u8>,
    auto_quality: Option<AutoQuality>,
    strip_icc: Option<bool>,
    animation: AnimationMode,
    progressive: bool,
    metadata: MetadataMode,
    addon: Option<AddonSpec>,
    border: Option<Border>,
    radius: Option<u16>,
    pad: Option<[u16; 4]>,
    overlay: Option<Overlay>,
    remote: Option<String>,
    expires_at: Option<u64>,
}

impl Transform {
    /// Creates an empty (identity) transform.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets width in CSS pixels (`w`).
    #[must_use]
    pub const fn width(mut self, width: u32) -> Self {
        self.width = if width > 0 { Some(width) } else { None };
        self
    }

    /// Enables responsive width selection from client hints (`w=auto`).
    #[must_use]
    pub const fn auto_width(mut self) -> Self {
        self.auto_width = true;
        self.width = None;
        self
    }

    /// Reports whether `w=auto` was requested.
    #[must_use]
    pub const fn is_auto_width(&self) -> bool {
        self.auto_width
    }

    /// Returns a copy with the auto width resolved to a concrete pixel width.
    #[must_use]
    pub fn with_resolved_width(&self, width: u32) -> Self {
        let mut transform = self.clone();
        transform.auto_width = false;
        transform.width = (width > 0).then_some(width);
        transform
    }

    /// Sets height in CSS pixels (`h`).
    #[must_use]
    pub const fn height(mut self, height: u32) -> Self {
        self.height = if height > 0 { Some(height) } else { None };
        self
    }

    /// Sets device pixel ratio `1..=4` (`dpr`).
    #[must_use]
    pub const fn dpr(mut self, dpr: u8) -> Self {
        self.dpr = if dpr > 1 { Some(dpr) } else { None };
        self
    }

    /// Sets fit mode (`fit`).
    #[must_use]
    pub const fn fit(mut self, fit: Fit) -> Self {
        self.fit = fit;
        self
    }

    /// Sets crop/contain anchor or focal point (`pos`).
    #[must_use]
    pub const fn position(mut self, position: Position) -> Self {
        self.position = position;
        self
    }

    /// Sets explicit pre-resize crop rectangle (`crop=w,h,x,y`).
    #[must_use]
    pub const fn crop(mut self, width: u32, height: u32, x: u32, y: u32) -> Self {
        self.crop = Some(CropRect {
            width,
            height,
            x,
            y,
        });
        self
    }

    /// Sets background fill color or `Background::Dominant` (`bg`).
    #[must_use]
    pub const fn background(mut self, background: Background) -> Self {
        self.background = Some(background);
        self
    }

    /// Auto-trims a solid border or whitespace before resize (`trim=<tolerance>`).
    #[must_use]
    pub fn trim(mut self, tolerance: u8) -> Self {
        self.trim = Some(Trim::Tolerance(tolerance.clamp(1, 100)));
        self
    }

    /// Auto-trims with the default tolerance (`trim=true`).
    #[must_use]
    pub const fn trim_auto(mut self) -> Self {
        self.trim = Some(Trim::True);
        self
    }

    /// Sets clockwise rotation in degrees (`rot`).
    #[must_use]
    pub const fn rotate(mut self, degrees: i16) -> Self {
        let norm = degrees.rem_euclid(360) as u16;
        self.rotate = if norm == 0 { None } else { Some(norm) };
        self
    }

    /// Sets flip direction (`flip`).
    #[must_use]
    pub const fn flip(mut self, flip: Flip) -> Self {
        self.flip = Some(flip);
        self
    }

    /// Sets sharpen strength `1..=100` (`sharpen`).
    #[must_use]
    pub const fn sharpen(mut self, amount: u8) -> Self {
        self.sharpen = if amount > 0 { Some(amount) } else { None };
        self
    }

    /// Sets contrast `-100..=100` (`contrast`).
    #[must_use]
    pub const fn contrast(mut self, amount: i8) -> Self {
        self.contrast = if amount != 0 { Some(amount) } else { None };
        self
    }

    /// Sets brightness `-100..=100` (`brightness`).
    #[must_use]
    pub const fn brightness(mut self, amount: i8) -> Self {
        self.brightness = if amount != 0 { Some(amount) } else { None };
        self
    }

    /// Sets gamma `0.10..=10.00` (`gamma`).
    #[must_use]
    pub fn gamma(mut self, value: f32) -> Self {
        let h = (value * 100.0).round() as u16;
        self.gamma_hundredths = if h == 100 || h == 0 { None } else { Some(h) };
        self
    }

    /// Sets saturation `-100..=100` (`saturation`).
    #[must_use]
    pub const fn saturation(mut self, amount: i8) -> Self {
        self.saturation = if amount != 0 { Some(amount) } else { None };
        self
    }

    /// Sets Gaussian blur `1..=100` (`blur`).
    #[must_use]
    pub const fn blur(mut self, amount: u8) -> Self {
        self.blur = if amount > 0 { Some(amount) } else { None };
        self
    }

    /// Sets pixelation block size `1..=100` (`pixelate`).
    #[must_use]
    pub const fn pixelate(mut self, size: u8) -> Self {
        self.pixelate = if size > 0 { Some(size) } else { None };
        self
    }

    /// Appends a named [`Filter`] preset (`filter`).
    #[must_use]
    pub fn filter(mut self, filter: Filter) -> Self {
        if !self.filters.contains(&filter) {
            self.filters.push(filter);
        }
        self
    }

    /// Sets the requested output format (`fm`).
    #[must_use]
    pub fn format(mut self, format: impl Into<OutputFormat>) -> Self {
        self.format = Some(format.into());
        self
    }

    /// Sets automatic format negotiation (`fm=auto`).
    #[must_use]
    pub const fn auto_format(mut self) -> Self {
        self.format = Some(OutputFormat::Auto);
        self
    }

    /// Sets output encoding quality `1..=100` (`q`).
    #[must_use]
    pub const fn quality(mut self, quality: u8) -> Self {
        self.quality = Some(quality);
        self.auto_quality = None;
        self
    }

    /// Selects perceptual auto-quality (`q=auto`, `q=auto:eco`, `q=auto:best`).
    #[must_use]
    pub const fn auto_quality(mut self, auto: AutoQuality) -> Self {
        self.auto_quality = Some(auto);
        self.quality = None;
        self
    }

    /// Drops the ICC colour profile from output (`icc=strip`). Pass `false` for `icc=keep`.
    #[must_use]
    pub const fn strip_icc(mut self, strip: bool) -> Self {
        self.strip_icc = Some(strip);
        self
    }

    /// Sets the animation handling mode (`anim=first` flattens to the first frame).
    #[must_use]
    pub const fn animation(mut self, mode: AnimationMode) -> Self {
        self.animation = mode;
        self
    }

    /// Enables progressive JPEG or interlaced PNG output (`progressive=true`).
    #[must_use]
    pub const fn progressive(mut self, enabled: bool) -> Self {
        self.progressive = enabled;
        self
    }

    /// Reports whether progressive/interlaced output was requested.
    #[must_use]
    pub const fn is_progressive(&self) -> bool {
        self.progressive
    }

    /// Sets the metadata preservation mode (`metadata=strip|copyright|keep`).
    #[must_use]
    pub const fn metadata(mut self, mode: MetadataMode) -> Self {
        self.metadata = mode;
        self
    }

    /// Configured metadata preservation mode.
    #[must_use]
    pub const fn metadata_mode(&self) -> MetadataMode {
        self.metadata
    }

    /// Selects a registered addon/plugin (`addon=<name>` + optional `addon_opt`).
    #[must_use]
    pub fn addon(mut self, name: impl Into<String>, options: impl Into<String>) -> Self {
        let options = options.into();
        self.addon = Some(AddonSpec {
            name: name.into(),
            options: (!options.is_empty()).then_some(options),
        });
        self
    }

    /// Selected addon name and decoded options (empty string when omitted).
    #[must_use]
    pub fn addon_spec(&self) -> Option<(&str, &str)> {
        self.addon
            .as_ref()
            .map(|a| (a.name.as_str(), a.options.as_deref().unwrap_or("")))
    }

    /// Draws a solid border of `width` pixels in `color` around the output (`border`).
    #[must_use]
    pub const fn border(mut self, width: u16, color: Color) -> Self {
        self.border = Some(Border { width, color });
        self
    }

    /// Rounds the output corners with `radius` pixels (`radius`).
    #[must_use]
    pub fn radius(mut self, radius: u16) -> Self {
        self.radius = (radius > 0).then_some(radius);
        self
    }

    /// Adds transparent/background padding around the output (`pad=t,r,b,l`).
    #[must_use]
    pub const fn pad(mut self, top: u16, right: u16, bottom: u16, left: u16) -> Self {
        if top != 0 || right != 0 || bottom != 0 || left != 0 {
            self.pad = Some([top, right, bottom, left]);
        }
        self
    }

    /// Places an overlay image from the source disk (`overlay=<path>,...`).
    #[must_use]
    pub fn overlay(
        mut self,
        path: impl Into<String>,
        opacity: u8,
        position: Position,
        x: i32,
        y: i32,
    ) -> Self {
        self.overlay = Some(Overlay {
            path: path.into(),
            opacity: opacity.min(100),
            position,
            x,
            y,
        });
        self
    }

    /// Overlay asset path, opacity, anchor, and offset when `overlay` was requested.
    #[must_use]
    pub fn overlay_asset(&self) -> Option<(&str, u8, Position, i32, i32)> {
        self.overlay
            .as_ref()
            .map(|o| (o.path.as_str(), o.opacity, o.position, o.x, o.y))
    }

    /// Sets a remote HTTPS origin URL for the signed route (`remote=<url>`).
    #[must_use]
    pub fn remote(mut self, url: impl Into<String>) -> Self {
        self.remote = Some(url.into());
        self
    }

    /// Remote origin URL when `remote` was requested.
    #[must_use]
    pub fn remote_url(&self) -> Option<&str> {
        self.remote.as_deref()
    }

    /// Sets the signed URL expiry as a unix timestamp (`exp`). The value is bound into the HMAC;
    /// the dynamic route returns `403` once it passes and caps `Cache-Control` to the remainder.
    #[must_use]
    pub const fn expires_at(mut self, unix: u64) -> Self {
        self.expires_at = if unix > 0 { Some(unix) } else { None };
        self
    }

    /// Configured signed URL expiry (unix seconds), if any.
    #[must_use]
    pub const fn expiry(&self) -> Option<u64> {
        self.expires_at
    }

    /// Configured output format preference, if any.
    #[must_use]
    pub const fn output_format(&self) -> Option<OutputFormat> {
        self.format
    }

    /// The explicitly requested fixed format (`fm=jpg`), or `None` when `fm` is absent or `auto`.
    #[must_use]
    pub const fn explicit_format(&self) -> Option<Format> {
        match self.format {
            Some(OutputFormat::Fixed(format)) => Some(format),
            _ => None,
        }
    }

    /// Configured quality preference, if any.
    #[must_use]
    pub const fn output_quality(&self) -> Option<u8> {
        self.quality
    }

    /// Configured perceptual auto-quality tier, if any (`q=auto*`).
    #[must_use]
    pub const fn auto_quality_mode(&self) -> Option<AutoQuality> {
        self.auto_quality
    }

    /// Configured auto-trim tolerance, if any (`trim`).
    #[must_use]
    pub fn trim_tolerance(&self) -> Option<u8> {
        self.trim.map(Trim::tolerance)
    }

    /// Configured animation mode (`anim`).
    #[must_use]
    pub const fn animation_mode(&self) -> AnimationMode {
        self.animation
    }

    /// Whether the ICC profile should be stripped, applying the URL override over `default_strip`.
    #[must_use]
    pub const fn effective_strip_icc(&self, default_strip: bool) -> bool {
        match self.strip_icc {
            Some(strip) => strip,
            None => default_strip,
        }
    }

    /// `true` when the transform requests no pixel work and no re-encode, so an animated source can
    /// be served verbatim without breaking playback.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.width.is_none()
            && !self.auto_width
            && self.height.is_none()
            && self.dpr.is_none()
            && self.fit == Fit::ScaleDown
            && self.position == Position::Center
            && self.crop.is_none()
            && self.trim.is_none()
            && self.background.is_none()
            && self.rotate.is_none()
            && self.flip.is_none()
            && self.sharpen.is_none()
            && self.contrast.is_none()
            && self.brightness.is_none()
            && self.gamma_hundredths.is_none()
            && self.saturation.is_none()
            && self.blur.is_none()
            && self.pixelate.is_none()
            && self.filters.is_empty()
            && self.format.is_none()
            && self.quality.is_none()
            && self.auto_quality.is_none()
            && self.animation == AnimationMode::Auto
            && !self.progressive
            && self.metadata == MetadataMode::Strip
            && self.addon.is_none()
            && self.border.is_none()
            && self.radius.is_none()
            && self.pad.is_none()
            && self.overlay.is_none()
            && self.remote.is_none()
    }

    /// Computes the size this transform will resize to, expressed in the *decoded* image's frame
    /// (before rotation), so a driver can shrink-on-load.
    ///
    /// Returns `None` when there is no resize, when an explicit `crop` is set (its rectangle is in
    /// full-resolution source pixels), or for arbitrary-angle rotations (the canvas grows).
    #[must_use]
    pub(crate) fn decode_target(&self) -> Option<(u32, u32)> {
        if self.crop.is_some() || !matches!(self.rotate, None | Some(0 | 90 | 180 | 270)) {
            return None;
        }
        let dpr = u32::from(self.dpr.unwrap_or(1));
        let width = self.width.map_or(0, |w| w.saturating_mul(dpr));
        let height = self.height.map_or(0, |h| h.saturating_mul(dpr));
        if width == 0 && height == 0 {
            return None;
        }
        // A quarter turn swaps the axes between the decoded frame and the output frame.
        if matches!(self.rotate, Some(90 | 270)) {
            Some((height, width))
        } else {
            Some((width, height))
        }
    }

    /// Serializes the transform in canonical parameter order, omitting default values.
    #[must_use]
    pub fn query(&self) -> String {
        self.query_with(true)
    }

    /// Serializes the transform like [`Self::query`] but omits `exp`, so a derivative is cached
    /// once regardless of the link's expiry. Presets are already expanded in `self`, so preset and
    /// explicit URLs produce the same cache key.
    #[must_use]
    pub fn cache_query(&self) -> String {
        self.query_with(false)
    }

    #[allow(clippy::too_many_lines)]
    fn query_with(&self, include_exp: bool) -> String {
        let mut out = String::new();
        let mut push = |key: &str, val: &dyn fmt::Display| {
            if !out.is_empty() {
                out.push('&');
            }
            let _ = write!(out, "{key}={val}");
        };

        if self.auto_width {
            push("w", &"auto");
        } else if let Some(w) = self.width {
            push("w", &w);
        }
        if let Some(h) = self.height {
            push("h", &h);
        }
        if let Some(dpr) = self.dpr
            && dpr > 1
        {
            push("dpr", &dpr);
        }
        if self.fit != Fit::ScaleDown {
            push("fit", &self.fit);
        }
        if self.position != Position::Center {
            push("pos", &self.position);
        }
        if let Some(crop) = self.crop {
            push("crop", &crop);
        }
        if let Some(trim) = self.trim {
            push("trim", &trim);
        }
        if let Some(bg) = self.background {
            push("bg", &bg);
        }
        if let Some(rot) = self.rotate
            && rot != 0
        {
            push("rot", &rot);
        }
        if let Some(flip) = self.flip {
            push("flip", &flip);
        }
        if let Some(sharpen) = self.sharpen {
            push("sharpen", &sharpen);
        }
        if let Some(contrast) = self.contrast {
            push("contrast", &contrast);
        }
        if let Some(brightness) = self.brightness {
            push("brightness", &brightness);
        }
        if let Some(gamma) = self.gamma_hundredths {
            push("gamma", &format_hundredths(gamma));
        }
        if let Some(saturation) = self.saturation {
            push("saturation", &saturation);
        }
        if let Some(blur) = self.blur {
            push("blur", &blur);
        }
        if let Some(pixelate) = self.pixelate {
            push("pixelate", &pixelate);
        }
        if !self.filters.is_empty() {
            let joined = self
                .filters
                .iter()
                .copied()
                .map(Filter::as_str)
                .collect::<Vec<_>>()
                .join(",");
            push("filter", &joined);
        }
        if let Some(fm) = self.format {
            push("fm", &fm);
        }
        if let Some(q) = self.quality {
            push("q", &q);
        }
        if let Some(auto) = self.auto_quality {
            push("q", &auto);
        }
        if let Some(strip) = self.strip_icc {
            push("icc", if strip { &"strip" } else { &"keep" });
        }
        if let Some(anim) = self.animation.as_str() {
            push("anim", &anim);
        }
        if self.progressive {
            push("progressive", &"true");
        }
        if let Some(metadata) = self.metadata.as_str() {
            push("metadata", &metadata);
        }
        if let Some(addon) = &self.addon {
            push("addon", addon);
            if let Some(options) = &addon.options {
                push("addon_opt", &percent_encode(options));
            }
        }
        if let Some(border) = self.border {
            push("border", &border);
        }
        if let Some(radius) = self.radius {
            push("radius", &radius);
        }
        if let Some(pad) = self.pad {
            if pad[0] == pad[1] && pad[1] == pad[2] && pad[2] == pad[3] {
                push("pad", &pad[0]);
            } else {
                push(
                    "pad",
                    &format!("{},{},{},{}", pad[0], pad[1], pad[2], pad[3]),
                );
            }
        }
        if let Some(overlay) = &self.overlay {
            push("overlay", overlay);
        }
        if let Some(remote) = &self.remote {
            push("remote", &percent_encode(remote));
        }
        if include_exp && let Some(exp) = self.expires_at {
            push("exp", &exp);
        }

        out
    }

    /// Parses a URL query string, expanding a `p=<name>` preset from `presets` before validating.
    ///
    /// Explicit parameters override the preset. When `presets_only` is true, only `p`, `s`, and
    /// `exp` are accepted, so a public site cannot mint unbounded signed visual variants.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidParameter`] on malformed, duplicate, unknown, or out-of-range keys,
    /// or when the named preset does not exist.
    pub fn parse_with_presets<S: std::hash::BuildHasher>(
        query: &str,
        presets: &HashMap<String, String, S>,
        presets_only: bool,
    ) -> Result<(Self, Option<String>), Error> {
        let mut signature: Option<String> = None;
        let mut preset: Option<String> = None;
        let mut explicit: HashMap<String, String> = HashMap::new();
        let mut seen = HashSet::new();

        if query.is_empty() {
            if presets_only {
                return Err(Error::InvalidParameter(
                    "presets-only mode requires a `p=` preset".to_owned(),
                ));
            }
            return Ok((Self::new(), None));
        }

        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let Some((raw_key, raw_val)) = pair.split_once('=') else {
                return Err(Error::InvalidParameter(format!(
                    "parameter `{pair}` is missing `=value`"
                )));
            };
            let key = raw_key.trim();
            let val = percent_decode(raw_val)?;
            if !seen.insert(key.to_owned()) {
                return Err(Error::InvalidParameter(format!(
                    "duplicate parameter `{key}`"
                )));
            }
            match key {
                "s" => signature = Some(val),
                "p" => {
                    let name = val.trim();
                    if name.is_empty() {
                        return Err(Error::InvalidParameter(
                            "preset name must not be empty".to_owned(),
                        ));
                    }
                    preset = Some(name.to_owned());
                }
                other => {
                    if !is_known_param(other) {
                        return Err(Error::InvalidParameter(format!(
                            "unknown image parameter `{other}`"
                        )));
                    }
                    explicit.insert(other.to_owned(), val);
                }
            }
        }

        if presets_only {
            if preset.is_none() {
                return Err(Error::InvalidParameter(
                    "presets-only mode requires a `p=` preset".to_owned(),
                ));
            }
            if let Some(key) = explicit.keys().find(|key| key.as_str() != "exp") {
                return Err(Error::InvalidParameter(format!(
                    "presets-only mode rejects parameter `{key}`; use a named preset"
                )));
            }
        }

        let mut merged: HashMap<String, String> = HashMap::new();
        if let Some(name) = preset {
            let Some(preset_query) = presets.get(&name) else {
                return Err(Error::InvalidParameter(format!("unknown preset `{name}`")));
            };
            for (key, val) in parse_preset_definition(preset_query)? {
                merged.insert(key, val);
            }
        }
        for (key, val) in explicit {
            merged.insert(key, val);
        }

        let mut transform = Self::new();
        for key in PARAM_ORDER {
            if let Some(val) = merged.get(key) {
                apply_param(&mut transform, key, val)?;
            }
        }

        Ok((transform, signature))
    }

    /// Parses a URL query string into `(Transform, Option<signature>)` with no presets.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidParameter`] on malformed, duplicate, unknown, or out-of-range keys.
    pub fn parse(query: &str) -> Result<(Self, Option<String>), Error> {
        Self::parse_with_presets(query, &HashMap::new(), false)
    }

    /// Validates dimension, DPR, quality, and pixel guardrails against [`ImageConfig`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidParameter`] or [`Error::TooLarge`].
    pub fn validate(&self, config: &ImageConfig) -> Result<(), Error> {
        let dpr = u32::from(self.dpr.unwrap_or(1));
        if dpr == 0 || dpr > 4 {
            return Err(Error::InvalidParameter(
                "dpr must be between 1 and 4".to_owned(),
            ));
        }
        let eff_w = self.width.and_then(|w| w.checked_mul(dpr));
        let eff_h = self.height.and_then(|h| h.checked_mul(dpr));
        if self.width.is_some() && eff_w.is_none() || self.height.is_some() && eff_h.is_none() {
            return Err(Error::InvalidParameter("dimension overflow".to_owned()));
        }
        if let Some(w) = eff_w
            && (w == 0 || w > config.max_dimension)
        {
            return Err(Error::InvalidParameter(format!(
                "effective width {w} exceeds IMAGE_MAX_DIMENSION ({})",
                config.max_dimension
            )));
        }
        if let Some(h) = eff_h
            && (h == 0 || h > config.max_dimension)
        {
            return Err(Error::InvalidParameter(format!(
                "effective height {h} exceeds IMAGE_MAX_DIMENSION ({})",
                config.max_dimension
            )));
        }
        if let (Some(w), Some(h)) = (eff_w, eff_h)
            && u64::from(w) * u64::from(h) > config.max_pixels
        {
            return Err(Error::TooLarge {
                width: w,
                height: h,
                max_pixels: config.max_pixels,
            });
        }
        if let Some(q) = self.quality
            && !(1..=100).contains(&q)
        {
            return Err(Error::InvalidParameter(
                "q must be between 1 and 100".to_owned(),
            ));
        }
        Ok(())
    }

    /// Resolves the output format using `Accept` negotiation, `IMAGE_FORMAT`, path extension, or JPEG.
    #[must_use]
    pub fn resolve_format(
        &self,
        path: &str,
        accept: Option<&str>,
        default_format: Option<Format>,
    ) -> Format {
        let fallback = default_format
            .or_else(|| Format::from_path(path))
            .unwrap_or(Format::Jpeg);
        self.format
            .map_or(fallback, |out| out.resolve(accept, fallback))
    }

    /// Applies the transformation pipeline to `image` enforcing `max_pixels`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`] if the output exceeds `max_pixels`.
    pub fn apply_with_limit(&self, image: Image, max_pixels: u64) -> Result<Image, Error> {
        self.apply_inner(image, Some(max_pixels))
    }

    /// Applies the transformation pipeline without changing pixel limits.
    #[must_use]
    pub fn apply(&self, image: Image) -> Image {
        self.apply_inner(image, None).unwrap_or_else(|_| {
            // Unreachable when limit is `None`, fallback preserves panic-free guarantee.
            Image::create(1, 1)
        })
    }

    #[allow(clippy::too_many_lines)]
    fn apply_inner(&self, mut image: Image, max_pixels: Option<u64>) -> Result<Image, Error> {
        let bg = self.background.unwrap_or_default();

        // Right-angle rotations commute with resizing when the target dimensions are swapped for
        // 90/270, so run them after the resize on far fewer pixels. Arbitrary angles expand the
        // canvas, so they stay before the resize.
        //
        // Only safe when the crop/padding anchor is centred: `pos=top` (or a focal point) is
        // expressed in the rotated/flipped frame, so with a non-centre anchor the rotation and
        // flip must happen first or `cover`/`contain` would keep the wrong edge.
        let right_angle = self.position == Position::Center
            && matches!(self.rotate, None | Some(0 | 90 | 180 | 270));
        let swap_dims = right_angle && matches!(self.rotate, Some(90 | 270));

        // 1. Explicit pre-resize crop
        if let Some(rect) = self.crop {
            image = image.crop(rect.width, rect.height, rect.x, rect.y);
        }

        // 1b. Auto-trim a uniform border before resize/cover.
        if let Some(trim) = self.trim {
            image = image.trim(trim.tolerance());
        }

        // 2a. Arbitrary rotation & flips happen before the resize (canvas grows with the angle).
        if !right_angle {
            if let Some(deg) = self.rotate
                && deg != 0
            {
                image = image.rotate(deg as i16, bg);
            }
            if let Some(flip) = self.flip {
                image = image.flip(flip);
            }
        }

        // 3. Resize / Fit (applying DPR)
        let dpr = u32::from(self.dpr.unwrap_or(1));
        let mut target_w = self.width.map(|w| w.saturating_mul(dpr));
        let mut target_h = self.height.map(|h| h.saturating_mul(dpr));
        if swap_dims {
            core::mem::swap(&mut target_w, &mut target_h);
        }

        if target_w.is_some() || target_h.is_some() {
            let (out_w, out_h) =
                self.output_dimensions(image.width(), image.height(), target_w, target_h);
            if let Some(limit) = max_pixels
                && u64::from(out_w) * u64::from(out_h) > limit
            {
                return Err(Error::TooLarge {
                    width: out_w,
                    height: out_h,
                    max_pixels: limit,
                });
            }
            image = match self.fit {
                Fit::Resize => image.resize(out_w, out_h),
                Fit::Scale => image.scale(target_w, target_h),
                Fit::ScaleDown => image.scale_down(target_w, target_h),
                Fit::Cover => image.cover_at(out_w, out_h, self.position),
                Fit::Contain => image.contain_at(out_w, out_h, self.position, bg),
            };
        }

        // 3b. Right-angle rotation & flips run on the resized pixels.
        if right_angle {
            if let Some(deg) = self.rotate
                && deg != 0
            {
                image = image.rotate(deg as i16, bg);
            }
            if let Some(flip) = self.flip {
                image = image.flip(flip);
            }
        }

        // 4. Adjustments & Filters. Brightness, contrast, and gamma are per-channel LUTs, so
        // compose them into a single LUT and make one pass over the pixels.
        let gamma = self.gamma_hundredths.map(|g| f32::from(g) / 100.0);
        if let Some(lut) =
            crate::filters::combined_adjustment_lut(self.brightness, self.contrast, gamma)
        {
            crate::filters::apply_rgb_lut(image.rgba_mut(), &lut);
        }
        if let Some(s) = self.saturation {
            image = image.saturation(s);
        }
        if let Some(blur) = self.blur {
            image = image.blur(blur);
        }
        if let Some(sharpen) = self.sharpen {
            image = image.sharpen(sharpen);
        }
        if let Some(pixelate) = self.pixelate {
            image = image.pixelate(pixelate);
        }
        for &filter in &self.filters {
            image = image.filter(filter);
        }

        // 5. Padding, border and rounded corners. Applied last so they frame the finished image.
        if self.pad.is_some() || self.border.is_some() || self.radius.is_some() {
            let [top, right, bottom, left] = self.pad.unwrap_or([0; 4]);
            let border = self.border.map_or(0, |b| b.width);
            let extra_w = u64::from(left)
                .saturating_add(u64::from(right))
                .saturating_add(u64::from(border).saturating_mul(2));
            let extra_h = u64::from(top)
                .saturating_add(u64::from(bottom))
                .saturating_add(u64::from(border).saturating_mul(2));
            let out_w = u64::from(image.width()).saturating_add(extra_w);
            let out_h = u64::from(image.height()).saturating_add(extra_h);
            if let Some(limit) = max_pixels
                && out_w.saturating_mul(out_h) > limit
            {
                return Err(Error::TooLarge {
                    width: u32::try_from(out_w).unwrap_or(u32::MAX),
                    height: u32::try_from(out_h).unwrap_or(u32::MAX),
                    max_pixels: limit,
                });
            }
            if self.pad.is_some() {
                let fill = bg.resolve(image.rgba());
                image = image.pad(top.into(), right.into(), bottom.into(), left.into(), fill);
            }
            if let Some(border) = self.border {
                let w = u32::from(border.width);
                image = image.pad(w, w, w, w, border.color);
            }
            if let Some(radius) = self.radius {
                image = image.round_corners(u32::from(radius));
            }
        }

        Ok(image)
    }

    fn output_dimensions(
        &self,
        src_w: u32,
        src_h: u32,
        target_w: Option<u32>,
        target_h: Option<u32>,
    ) -> (u32, u32) {
        match self.fit {
            Fit::Resize | Fit::Cover | Fit::Contain => {
                let (sw, sh) = scaled_size(src_w, src_h, target_w, target_h, true);
                (target_w.unwrap_or(sw), target_h.unwrap_or(sh))
            }
            Fit::Scale => scaled_size(src_w, src_h, target_w, target_h, true),
            Fit::ScaleDown => scaled_size(src_w, src_h, target_w, target_h, false),
        }
    }
}

/// Normalizes a storage path (strips leading `/`) and rejects unsafe path traversal segments.
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] if the path is empty or contains `.`, `..`, `\\`, or empty segments.
pub fn normalize_path(path: &str) -> Result<&str, Error> {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(Error::InvalidParameter(format!(
            "invalid image path `{path}`"
        )));
    }
    Ok(trimmed)
}

/// Computes the canonical 32-character lowercase hex HMAC-SHA256 signature for `(path, transform)`.
#[must_use]
pub fn sign(key: &str, path: &str, transform: &Transform) -> String {
    let bytes = compute_hmac_tag(key, path, transform);
    hex_prefix(&bytes)
}

/// Verifies `signature` against `(key, path, transform)` in constant time.
#[must_use]
pub fn verify(key: &str, path: &str, transform: &Transform, signature: &str) -> bool {
    let Ok(provided) = decode_hex_16(signature) else {
        return false;
    };
    let expected = compute_hmac_tag(key, path, transform);
    constant_time_eq_16(&expected, &provided)
}

/// Computes a 16-byte truncated HMAC-SHA256 tag without any fallible/panicking key init.
fn compute_hmac_tag(key: &str, path: &str, transform: &Transform) -> [u8; 16] {
    use sha2::Digest as _;

    // Standard RFC 2104 key normalization to SHA-256 block size (64 bytes) so `Hmac::new` is infallible.
    let key_bytes = key.as_bytes();
    let mut block = [0u8; 64];
    if key_bytes.len() > 64 {
        let hashed = Sha256::digest(key_bytes);
        block[..32].copy_from_slice(&hashed);
    } else {
        block[..key_bytes.len()].copy_from_slice(key_bytes);
    }

    let norm = path.trim_start_matches('/');
    let query = transform.query();
    let mut mac = HmacSha256::new(&block.into());
    mac.update(norm.as_bytes());
    if !query.is_empty() {
        mac.update(b"?");
        mac.update(query.as_bytes());
    }
    let full = mac.finalize().into_bytes();
    let mut out = [0u8; 16];
    out.copy_from_slice(&full[..16]);
    out
}

fn constant_time_eq_16(a: &[u8], b: &[u8; 16]) -> bool {
    if a.len() != 16 {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..16 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn decode_hex_16(s: &str) -> Result<[u8; 16], ()> {
    if s.len() != 32 {
        return Err(());
    }
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| ())?;
    }
    Ok(out)
}

fn format_hundredths(v: u16) -> String {
    if v.is_multiple_of(100) {
        format!("{}", v / 100)
    } else if v.is_multiple_of(10) {
        format!("{}.{}", v / 100, (v % 100) / 10)
    } else {
        format!("{}.{:02}", v / 100, v % 100)
    }
}

fn parse_num<T: FromStr>(key: &str, value: &str) -> Result<T, Error> {
    value
        .trim()
        .parse::<T>()
        .map_err(|_| Error::InvalidParameter(format!("invalid `{key}` value `{value}`")))
}

fn percent_decode(input: &str) -> Result<String, Error> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .map_err(|_| Error::InvalidParameter("invalid percent-encoding".to_owned()))?;
                let byte = u8::from_str_radix(hex, 16)
                    .map_err(|_| Error::InvalidParameter("invalid percent-encoding".to_owned()))?;
                out.push(byte);
                i += 3;
            }
            b'%' => {
                return Err(Error::InvalidParameter(
                    "truncated percent-encoding".to_owned(),
                ));
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out)
        .map_err(|_| Error::InvalidParameter("parameter value is not valid UTF-8".to_owned()))
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

#[cfg(test)]
mod decode_target_tests {
    use super::Transform;

    #[test]
    fn decode_target_is_disabled_for_crop_and_arbitrary_rotation() {
        let base = Transform::new().width(100).height(50);
        assert_eq!(base.decode_target(), Some((100, 50)));
        // Crop rectangles are in full-resolution source pixels.
        assert_eq!(base.clone().crop(10, 10, 0, 0).decode_target(), None);
        assert_eq!(base.clone().rotate(45).decode_target(), None);
        // Quarter turns swap the axes into the decoded frame.
        assert_eq!(base.clone().rotate(90).decode_target(), Some((50, 100)));
        assert_eq!(base.rotate(180).decode_target(), Some((100, 50)));
    }
}
