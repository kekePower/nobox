use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    hash::{Hash, Hasher},
    path::Path,
};

use fontdb::{Database, Family, Query};
use fontdue::{Font, FontSettings, Metrics};
use nobox_config::RgbColor;
use nobox_core::Geometry;
use thiserror::Error;

const MAX_CACHED_GLYPHS: usize = 4_096;
const MAX_FONT_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Failure to find or parse a usable system font.
#[derive(Debug, Error)]
pub(crate) enum TextRendererError {
    /// No matching TrueType/OpenType face was installed.
    #[error("no usable system font was found")]
    MissingFont,
    /// The selected face could not be parsed by the safe rasterizer.
    #[error("the selected system font could not be parsed")]
    InvalidFont,
}

/// One same-coverage horizontal glyph run ready for compositor rendering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TextRun {
    pub(crate) geometry: Geometry,
    pub(crate) coverage: u8,
}

#[derive(Clone, Copy, Debug, Eq)]
struct GlyphKey {
    character: char,
    pixels: u16,
}

impl PartialEq for GlyphKey {
    fn eq(&self, other: &Self) -> bool {
        self.character == other.character && self.pixels == other.pixels
    }
}

impl Hash for GlyphKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.character.hash(state);
        self.pixels.hash(state);
    }
}

#[derive(Debug)]
struct GlyphRaster {
    metrics: Metrics,
    bitmap: Box<[u8]>,
    runs: Vec<TextRun>,
}

/// System-font loader and bounded glyph raster cache shared by compositor UI.
pub(crate) struct TextRenderer {
    font: Font,
    glyphs: RefCell<HashMap<GlyphKey, GlyphRaster>>,
}

impl TextRenderer {
    /// Loads the configured family with predictable common sans-serif fallbacks.
    pub(crate) fn load(configured_font: &str) -> Result<Self, TextRendererError> {
        let requested = configured_family(configured_font).unwrap_or("DejaVu Sans");
        if let Some(font) = try_load_direct_font(requested) {
            return Ok(Self {
                font,
                glyphs: RefCell::new(HashMap::new()),
            });
        }
        let mut database = Database::new();
        database.load_system_fonts();
        let families = [
            Family::Name(requested),
            Family::Name("DejaVu Sans"),
            Family::Name("Liberation Sans"),
            Family::Name("Noto Sans"),
            Family::SansSerif,
        ];
        let id = database
            .query(&Query {
                families: &families,
                ..Query::default()
            })
            .ok_or(TextRendererError::MissingFont)?;
        let font = database
            .with_face_data(id, |data, collection_index| {
                Font::from_bytes(
                    data,
                    FontSettings {
                        collection_index,
                        ..FontSettings::default()
                    },
                )
            })
            .ok_or(TextRendererError::MissingFont)?
            .map_err(|_| TextRendererError::InvalidFont)?;
        Ok(Self {
            font,
            glyphs: RefCell::new(HashMap::new()),
        })
    }

    /// Measures the horizontal advance of text at a whole-pixel Em size.
    pub(crate) fn measure(&self, text: &str, pixels: u16) -> i32 {
        let em = pixels.max(1);
        let pixels = f32::from(em);
        let mut width = 0.0_f32;
        let mut previous = None;
        let glyphs = self.glyphs.borrow();
        for character in text.chars() {
            if let Some(previous) = previous {
                width += self
                    .font
                    .horizontal_kern(previous, character, pixels)
                    .unwrap_or(0.0);
            }
            let advance = glyphs
                .get(&GlyphKey {
                    character,
                    pixels: em,
                })
                .map_or_else(
                    || self.font.metrics(character, pixels).advance_width,
                    |glyph| glyph.metrics.advance_width,
                );
            width += advance;
            previous = Some(character);
        }
        width.ceil().clamp(0.0, i32::MAX as f32) as i32
    }

    /// Rasterizes clipped text into quantized horizontal coverage runs.
    pub(crate) fn runs(
        &self,
        text: &str,
        origin_x: i32,
        clip: Geometry,
        pixels: u16,
    ) -> Vec<TextRun> {
        let pixels = pixels.max(1);
        let pixels_f32 = f32::from(pixels);
        let line = self.font.horizontal_line_metrics(pixels_f32);
        let line_height = line.map_or(pixels_f32, |metrics| metrics.ascent - metrics.descent);
        let ascent = line.map_or(pixels_f32 * 0.8, |metrics| metrics.ascent);
        let baseline = f64::from(clip.y)
            + (f64::from(clip.height) - f64::from(line_height)).max(0.0) / 2.0
            + f64::from(ascent);
        let clip_right = i64::from(clip.x).saturating_add(i64::from(clip.width));
        let mut pen_x = f64::from(origin_x);
        let mut previous = None;
        let mut output = Vec::new();
        for character in text.chars() {
            if let Some(previous) = previous {
                pen_x += f64::from(
                    self.font
                        .horizontal_kern(previous, character, pixels_f32)
                        .unwrap_or(0.0),
                );
            }
            self.ensure_glyph(character, pixels);
            let glyphs = self.glyphs.borrow();
            let Some(glyph) = glyphs.get(&GlyphKey { character, pixels }) else {
                continue;
            };
            let glyph_x = pen_x.round() as i32;
            let glyph_top = baseline.round() as i32
                - i32::try_from(glyph.metrics.height).unwrap_or(i32::MAX)
                - glyph.metrics.ymin;
            for run in &glyph.runs {
                let translated = Geometry::new(
                    glyph_x
                        .saturating_add(glyph.metrics.xmin)
                        .saturating_add(run.geometry.x),
                    glyph_top.saturating_add(run.geometry.y),
                    run.geometry.width,
                    run.geometry.height,
                );
                if let Some(geometry) = intersect(translated, clip) {
                    output.push(TextRun {
                        geometry,
                        coverage: run.coverage,
                    });
                }
            }
            pen_x += f64::from(glyph.metrics.advance_width);
            previous = Some(character);
            if pen_x.round() as i64 >= clip_right {
                break;
            }
        }
        output
    }

    /// Draws anti-aliased text directly into an `Argb8888` pixel buffer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_argb8888(
        &self,
        pixels: &mut [u32],
        stride: usize,
        surface_height: usize,
        origin_x: i32,
        clip: Geometry,
        text: &str,
        color: RgbColor,
        em: u16,
    ) {
        if clip.width == 0 || clip.height == 0 {
            return;
        }
        let em = em.max(1);
        let em_f32 = f32::from(em);
        let line = self.font.horizontal_line_metrics(em_f32);
        let line_height = line.map_or(em_f32, |metrics| metrics.ascent - metrics.descent);
        let ascent = line.map_or(em_f32 * 0.8, |metrics| metrics.ascent);
        let baseline = f64::from(clip.y)
            + (f64::from(clip.height) - f64::from(line_height)).max(0.0) / 2.0
            + f64::from(ascent);
        let clip_left = clip.x.max(0);
        let clip_top = clip.y.max(0);
        let clip_right = i64::from(clip.x)
            .saturating_add(i64::from(clip.width))
            .min(i64::try_from(stride).unwrap_or(i64::MAX)) as i32;
        let clip_bottom = i64::from(clip.y)
            .saturating_add(i64::from(clip.height))
            .min(i64::try_from(surface_height).unwrap_or(i64::MAX))
            as i32;
        if clip_left >= clip_right || clip_top >= clip_bottom {
            return;
        }
        let foreground = 0xff00_0000 | color.pixel();
        let mut pen_x = f64::from(origin_x);
        let mut previous = None;
        for character in text.chars() {
            if let Some(previous) = previous {
                pen_x += f64::from(
                    self.font
                        .horizontal_kern(previous, character, em_f32)
                        .unwrap_or(0.0),
                );
            }
            self.ensure_glyph(character, em);
            let glyphs = self.glyphs.borrow();
            let Some(glyph) = glyphs.get(&GlyphKey {
                character,
                pixels: em,
            }) else {
                continue;
            };
            let metrics = glyph.metrics;
            let glyph_left = (pen_x.round() as i32).saturating_add(metrics.xmin);
            let glyph_top = (baseline.round() as i32)
                .saturating_sub(i32::try_from(metrics.height).unwrap_or(i32::MAX))
                .saturating_sub(metrics.ymin);
            for row in 0..metrics.height {
                let y = glyph_top.saturating_add(i32::try_from(row).unwrap_or(i32::MAX));
                if y < clip_top || y >= clip_bottom {
                    continue;
                }
                let row_offset = usize::try_from(y)
                    .unwrap_or(usize::MAX)
                    .saturating_mul(stride);
                let bitmap_row = row * metrics.width;
                for column in 0..metrics.width {
                    let x = glyph_left.saturating_add(i32::try_from(column).unwrap_or(i32::MAX));
                    if x < clip_left || x >= clip_right {
                        continue;
                    }
                    let coverage = glyph.bitmap[bitmap_row + column];
                    if coverage == 0 {
                        continue;
                    }
                    let index = row_offset.saturating_add(usize::try_from(x).unwrap_or(usize::MAX));
                    if let Some(pixel) = pixels.get_mut(index) {
                        *pixel = blend_argb(*pixel, foreground, coverage);
                    }
                }
            }
            pen_x += f64::from(metrics.advance_width);
            previous = Some(character);
            if pen_x.round() as i32 >= clip_right {
                break;
            }
        }
    }

    fn ensure_glyph(&self, character: char, pixels: u16) {
        let key = GlyphKey { character, pixels };
        if self.glyphs.borrow().contains_key(&key) {
            return;
        }
        let (metrics, bitmap) = self.font.rasterize(character, f32::from(pixels));
        let mut runs = Vec::new();
        for row in 0..metrics.height {
            let mut column = 0;
            while column < metrics.width {
                let coverage = quantized_coverage(bitmap[row * metrics.width + column]);
                if coverage == 0 {
                    column += 1;
                    continue;
                }
                let start = column;
                column += 1;
                while column < metrics.width
                    && quantized_coverage(bitmap[row * metrics.width + column]) == coverage
                {
                    column += 1;
                }
                runs.push(TextRun {
                    geometry: Geometry::new(
                        i32::try_from(start).unwrap_or(i32::MAX),
                        i32::try_from(row).unwrap_or(i32::MAX),
                        u32::try_from(column - start).unwrap_or(u32::MAX),
                        1,
                    ),
                    coverage,
                });
            }
        }
        let glyph = GlyphRaster {
            metrics,
            bitmap: bitmap.into_boxed_slice(),
            runs,
        };
        let mut glyphs = self.glyphs.borrow_mut();
        if glyphs.len() >= MAX_CACHED_GLYPHS {
            glyphs.clear();
        }
        glyphs.insert(key, glyph);
    }
}

fn try_load_direct_font(requested: &str) -> Option<Font> {
    let candidates: &[&str] = if requested.eq_ignore_ascii_case("dejavu sans")
        || requested.eq_ignore_ascii_case("fixed")
        || requested.eq_ignore_ascii_case("sans")
        || requested.eq_ignore_ascii_case("sans-serif")
    {
        &[
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        ]
    } else if requested.eq_ignore_ascii_case("liberation sans") {
        &[
            "/usr/share/fonts/TTF/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
        ]
    } else if requested.eq_ignore_ascii_case("noto sans") {
        &[
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
        ]
    } else {
        return None;
    };
    for path in candidates.iter().map(Path::new) {
        let Ok(metadata) = fs::metadata(path) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_FONT_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
            return Some(font);
        }
    }
    None
}

fn blend_argb(background: u32, foreground: u32, coverage: u8) -> u32 {
    if coverage == u8::MAX {
        return foreground;
    }
    let alpha = u32::from(coverage);
    let inverse = 255_u32.saturating_sub(alpha);
    let channel = |shift: u32| -> u32 {
        (((foreground >> shift) & 0xff_u32) * alpha + ((background >> shift) & 0xff_u32) * inverse)
            / 255_u32
    };
    0xff00_0000 | (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

fn configured_family(configured: &str) -> Option<&str> {
    if configured.starts_with('-') {
        return configured
            .split('-')
            .nth(2)
            .filter(|family| !family.is_empty() && *family != "*");
    }
    configured
        .split([':', ','])
        .next()
        .map(str::trim)
        .filter(|family| !family.is_empty())
}

const fn quantized_coverage(coverage: u8) -> u8 {
    match coverage {
        0..=31 => 0,
        32..=95 => 64,
        96..=159 => 128,
        160..=223 => 192,
        224..=255 => 255,
    }
}

fn intersect(left: Geometry, right: Geometry) -> Option<Geometry> {
    let x = i64::from(left.x).max(i64::from(right.x));
    let y = i64::from(left.y).max(i64::from(right.y));
    let end_x = i64::from(left.x)
        .saturating_add(i64::from(left.width))
        .min(i64::from(right.x).saturating_add(i64::from(right.width)));
    let end_y = i64::from(left.y)
        .saturating_add(i64::from(left.height))
        .min(i64::from(right.y).saturating_add(i64::from(right.height)));
    (end_x > x && end_y > y).then(|| {
        Geometry::new(
            i32::try_from(x).unwrap_or(if x.is_negative() { i32::MIN } else { i32::MAX }),
            i32::try_from(y).unwrap_or(if y.is_negative() { i32::MIN } else { i32::MAX }),
            u32::try_from(end_x - x).unwrap_or(u32::MAX),
            u32::try_from(end_y - y).unwrap_or(u32::MAX),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xlfd_and_plain_font_names_select_a_family() {
        assert_eq!(
            configured_family("-*-helvetica-medium-r-normal--12-*-*-*-p-*-iso10646-1"),
            Some("helvetica")
        );
        assert_eq!(
            configured_family("DejaVu Sans:style=Book"),
            Some("DejaVu Sans")
        );
        assert_eq!(configured_family(""), None);
    }

    #[test]
    fn clipping_and_coverage_are_bounded() {
        assert_eq!(quantized_coverage(31), 0);
        assert_eq!(quantized_coverage(32), 64);
        assert_eq!(quantized_coverage(255), 255);
        assert_eq!(
            intersect(Geometry::new(-2, 4, 10, 5), Geometry::new(0, 0, 4, 8)),
            Some(Geometry::new(0, 4, 4, 4))
        );
        assert_eq!(
            intersect(Geometry::new(10, 10, 2, 2), Geometry::new(0, 0, 4, 4)),
            None
        );
    }

    #[test]
    fn draw_argb8888_clips_blends_and_caches_glyphs() {
        let Ok(renderer) = TextRenderer::load("DejaVu Sans") else {
            return;
        };
        let background = 0xff10_2030_u32;
        let width = 80_usize;
        let height = 24_usize;
        let mut pixels = vec![background; width * height];
        let clip = Geometry::new(8, 2, 32, 20);
        renderer.draw_argb8888(
            &mut pixels,
            width,
            height,
            10,
            clip,
            "Nobox Title",
            RgbColor::new(0xff, 0xff, 0xff),
            12,
        );
        let mut drew_inside = false;
        for y in 0..height {
            for x in 0..width {
                let inside = (8..40).contains(&x) && (2..22).contains(&y);
                if pixels[y * width + x] != background {
                    assert!(inside, "pixel ({x}, {y}) modified outside clip rectangle");
                    drew_inside = true;
                }
            }
        }
        assert!(drew_inside, "expected text pixels inside clip rectangle");
        let cached_after_first = renderer.glyphs.borrow().len();
        assert!(cached_after_first > 0);
        renderer.draw_argb8888(
            &mut pixels,
            width,
            height,
            10,
            clip,
            "Nobox Title",
            RgbColor::new(0xff, 0xff, 0xff),
            12,
        );
        assert_eq!(renderer.glyphs.borrow().len(), cached_after_first);
    }
}
