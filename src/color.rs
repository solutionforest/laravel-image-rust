//! RGBA colors, hex parsing, background fill options, and dominant color extraction.

use std::fmt;
use std::str::FromStr;

use image::{Rgba, RgbaImage};

use crate::Error;

/// An 8-bit RGBA color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
    /// Alpha channel (`0..=255`, where `255` is opaque).
    pub a: u8,
}

impl Color {
    /// Opaque white (`#ffffff`).
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    /// Opaque black (`#000000`).
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    /// Fully transparent (`#00000000`).
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);

    /// Creates an opaque RGB color.
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Creates an RGBA color.
    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parses a hex color string such as `#fff`, `ffffff`, `#112233`, or `11223380`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidParameter`] when the string is not 3, 4, 6, or 8 hex digits.
    pub fn from_hex(value: &str) -> Result<Self, Error> {
        let trimmed = value.trim();
        let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
        match hex.len() {
            3 => {
                let r = parse_hex_nibble(&hex[0..1])?;
                let g = parse_hex_nibble(&hex[1..2])?;
                let b = parse_hex_nibble(&hex[2..3])?;
                Ok(Self::rgb(r * 17, g * 17, b * 17))
            }
            4 => {
                let r = parse_hex_nibble(&hex[0..1])?;
                let g = parse_hex_nibble(&hex[1..2])?;
                let b = parse_hex_nibble(&hex[2..3])?;
                let a = parse_hex_nibble(&hex[3..4])?;
                Ok(Self::rgba(r * 17, g * 17, b * 17, a * 17))
            }
            6 => {
                let r = parse_hex_byte(&hex[0..2])?;
                let g = parse_hex_byte(&hex[2..4])?;
                let b = parse_hex_byte(&hex[4..6])?;
                Ok(Self::rgb(r, g, b))
            }
            8 => {
                let r = parse_hex_byte(&hex[0..2])?;
                let g = parse_hex_byte(&hex[2..4])?;
                let b = parse_hex_byte(&hex[4..6])?;
                let a = parse_hex_byte(&hex[6..8])?;
                Ok(Self::rgba(r, g, b, a))
            }
            _ => Err(Error::InvalidParameter(format!(
                "invalid hex color `{value}`: expected 3, 4, 6, or 8 hex digits"
            ))),
        }
    }

    /// Formats the color as `#rrggbb` (or `#rrggbbaa` when `a < 255`).
    #[must_use]
    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    /// Formats the color without a leading `#` for canonical URL query parameters.
    #[must_use]
    pub fn to_query_hex(self) -> String {
        if self.a == 255 {
            format!("{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    /// Converts to an `image::Rgba<u8>` pixel.
    #[must_use]
    pub const fn to_rgba(self) -> Rgba<u8> {
        Rgba([self.r, self.g, self.b, self.a])
    }
}

impl FromStr for Color {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_hex(s)
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Background fill specification for operations like `contain` and `rotate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Background {
    /// A fixed RGBA color.
    Color(Color),
    /// Automatically fill with the image's dominant (average) color.
    Dominant,
}

impl Default for Background {
    fn default() -> Self {
        Self::Color(Color::TRANSPARENT)
    }
}

impl Background {
    /// Resolves this background against an image, computing its dominant color if requested.
    #[must_use]
    pub fn resolve(self, image: &RgbaImage) -> Color {
        match self {
            Self::Color(color) => color,
            Self::Dominant => dominant_color(image),
        }
    }
}

impl From<Color> for Background {
    fn from(color: Color) -> Self {
        Self::Color(color)
    }
}

impl FromStr for Background {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("dominant") {
            Ok(Self::Dominant)
        } else if s.eq_ignore_ascii_case("transparent") {
            Ok(Self::Color(Color::TRANSPARENT))
        } else {
            Color::from_hex(s).map(Self::Color)
        }
    }
}

impl fmt::Display for Background {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dominant => f.write_str("dominant"),
            Self::Color(color) => f.write_str(&color.to_query_hex()),
        }
    }
}

/// Computes the dominant (alpha-weighted average) color of an image.
#[must_use]
pub fn dominant_color(image: &RgbaImage) -> Color {
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Color::BLACK;
    }

    // Subsample large images so dominant-color computation stays sub-millisecond.
    let total = u64::from(width) * u64::from(height);
    let step = if total > 65_536 {
        ((total / 65_536) as f64).sqrt().ceil() as u32
    } else {
        1
    }
    .max(1);

    let mut r_sum: u64 = 0;
    let mut g_sum: u64 = 0;
    let mut b_sum: u64 = 0;
    let mut weight_sum: u64 = 0;

    let mut row = 0;
    while row < height {
        let mut col = 0;
        while col < width {
            let Rgba([r, g, b, a]) = *image.get_pixel(col, row);
            let weight = u64::from(a);
            if weight > 0 {
                r_sum += u64::from(r) * weight;
                g_sum += u64::from(g) * weight;
                b_sum += u64::from(b) * weight;
                weight_sum += weight;
            }
            col += step;
        }
        row += step;
    }

    if weight_sum == 0 {
        return Color::BLACK;
    }

    Color::rgb(
        (r_sum / weight_sum) as u8,
        (g_sum / weight_sum) as u8,
        (b_sum / weight_sum) as u8,
    )
}

fn parse_hex_nibble(s: &str) -> Result<u8, Error> {
    u8::from_str_radix(s, 16)
        .map_err(|_| Error::InvalidParameter(format!("invalid hex digit `{s}`")))
}

fn parse_hex_byte(s: &str) -> Result<u8, Error> {
    u8::from_str_radix(s, 16)
        .map_err(|_| Error::InvalidParameter(format!("invalid hex byte `{s}`")))
}
