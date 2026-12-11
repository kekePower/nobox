//! Safe-Rust anti-aliased overlay renderer shared by X11 and Wayland backends.
//!
//! Renders the window switcher card, key-chain HUD, and compact workspace/resize
//! OSD pills directly into ARGB8888 (`0xAA_RR_GG_BB`) pixel buffers with zero C
//! toolkit dependencies and zero idle allocations when overlays are hidden.

use std::{collections::HashMap, fs, path::Path};

use fontdue::{Font, FontSettings, Metrics};
use nobox_config::{RgbColor, ThemeConfig, TitleAlignment};

const MAX_FONT_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CACHED_GLYPHS: usize = 1_024;

/// Outer card padding in logical pixels for the focus switcher.
pub const SWITCHER_CARD_PADDING: u32 = 10;
/// Header height in logical pixels for the focus switcher.
pub const SWITCHER_HEADER_HEIGHT: u32 = 28;
/// Gap below the header divider in logical pixels.
pub const SWITCHER_HEADER_GAP: u32 = 6;
/// Vertical gap between switcher rows in logical pixels.
pub const SWITCHER_ROW_GAP: u32 = 4;
/// Footer height when the switcher list scrolls.
pub const SWITCHER_FOOTER_HEIGHT: u32 = 18;

/// Computes the exact logical pixel height of the redesigned focus switcher card.
#[must_use]
pub const fn switcher_card_height(rows: usize, row_height: u32, scrollable: bool) -> u32 {
    let rows_u32 = if rows > u32::MAX as usize {
        u32::MAX
    } else {
        rows as u32
    };
    let rows_height = rows_u32.saturating_mul(row_height);
    let gaps = rows_u32.saturating_sub(1).saturating_mul(SWITCHER_ROW_GAP);
    let footer = if scrollable {
        SWITCHER_FOOTER_HEIGHT
    } else {
        0
    };
    SWITCHER_CARD_PADDING
        .saturating_mul(2)
        .saturating_add(SWITCHER_HEADER_HEIGHT)
        .saturating_add(SWITCHER_HEADER_GAP)
        .saturating_add(rows_height)
        .saturating_add(gaps)
        .saturating_add(footer)
}

/// Optional RGBA icon slice (`0xAA_RR_GG_BB` straight alpha) for a switcher row.
#[derive(Clone, Copy, Debug)]
pub struct SwitcherIcon<'a> {
    /// Icon width in pixels.
    pub width: u32,
    /// Icon height in pixels.
    pub height: u32,
    /// Row-major ARGB8888 pixels.
    pub pixels: &'a [u32],
}

/// One display row inside the redesigned Alt+Tab window switcher.
#[derive(Clone, Copy, Debug)]
pub struct SwitcherItem<'a> {
    /// Primary window title (full UTF-8).
    pub title: &'a str,
    /// Optional application class/name shown as a subtle secondary label or monogram.
    pub app_class: &'a str,
    /// Optional workspace/state badge (e.g. `"WS 2"`, `"All"`, `"min"`).
    pub badge: Option<&'a str>,
    /// Whether this row is currently selected.
    pub selected: bool,
    /// Whether this client is iconified/minimized.
    pub iconic: bool,
    /// Whether this client demands attention/urgency.
    pub urgent: bool,
    /// Optional decoded window icon.
    pub icon: Option<SwitcherIcon<'a>>,
}

/// One candidate entry displayed in the Key-Chain HUD.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyChainHint {
    /// Next key chord string (e.g. `"l"`, `"S-f"`, `"Return"`).
    pub chord: String,
    /// Human-readable action or sub-chain summary.
    pub label: String,
    /// Whether this chord descends into a nested prefix rather than executing immediately.
    pub is_prefix: bool,
}

/// Software ARGB8888 (`0xAA_RR_GG_BB`) surface for one overlay frame.
#[derive(Clone, Debug)]
pub struct OverlayCanvas {
    /// Surface width in pixels.
    pub width: u32,
    /// Surface height in pixels.
    pub height: u32,
    /// Row-major `0xAA_RR_GG_BB` pixels.
    pub pixels: Vec<u32>,
}

impl OverlayCanvas {
    /// Creates a new canvas filled with `fill` (use `0` for transparent).
    #[must_use]
    pub fn new(width: u32, height: u32, fill: u32) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .unwrap_or(1);
        Self {
            width,
            height,
            pixels: vec![fill; count],
        }
    }

    /// Exports pixels as native-endian BGRA bytes suitable for Wayland `Fourcc::Argb8888`.
    #[must_use]
    pub fn to_argb8888_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.pixels.len().saturating_mul(4));
        for &pixel in &self.pixels {
            bytes.extend_from_slice(&pixel.to_ne_bytes());
        }
        bytes
    }

    fn blend_pixel(&mut self, x: i32, y: i32, argb: u32, coverage: u8) {
        if coverage == 0 || x < 0 || y < 0 {
            return;
        }
        let Ok(ux) = u32::try_from(x) else {
            return;
        };
        let Ok(uy) = u32::try_from(y) else {
            return;
        };
        if ux >= self.width || uy >= self.height {
            return;
        }
        let idx = (uy as usize) * (self.width as usize) + (ux as usize);
        let src_a = (((argb >> 24) & 0xff) * u32::from(coverage) + 127) / 255;
        if src_a == 0 {
            return;
        }
        if src_a >= 255 {
            self.pixels[idx] = 0xff00_0000 | (argb & 0x00ff_ffff);
            return;
        }
        let dst = self.pixels[idx];
        let dst_a = (dst >> 24) & 0xff;
        let inv = 255 - src_a;
        let out_a = src_a + (dst_a * inv + 127) / 255;
        let blend_channel = |shift: u32| -> u32 {
            let s = (argb >> shift) & 0xff;
            let d = (dst >> shift) & 0xff;
            if dst_a == 0 {
                s
            } else {
                (s * src_a + d * inv + 127) / 255
            }
        };
        self.pixels[idx] =
            (out_a << 24) | (blend_channel(16) << 16) | (blend_channel(8) << 8) | blend_channel(0);
    }

    /// Fills an axis-aligned rectangle with straight-alpha blending.
    pub fn fill_rect(&mut self, x: i32, y: i32, w: u32, h: u32, argb: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = i64::from(x)
            .saturating_add(i64::from(w))
            .min(i64::from(self.width)) as i32;
        let y1 = i64::from(y)
            .saturating_add(i64::from(h))
            .min(i64::from(self.height)) as i32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let alpha = (argb >> 24) & 0xff;
        if alpha == 0xff {
            let opaque = 0xff00_0000 | (argb & 0x00ff_ffff);
            let stride = self.width as usize;
            for py in y0..y1 {
                let row = (py as usize) * stride;
                self.pixels[row + (x0 as usize)..row + (x1 as usize)].fill(opaque);
            }
            return;
        }
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend_pixel(px, py, argb, 255);
            }
        }
    }

    /// Fills an anti-aliased rounded rectangle.
    pub fn fill_rounded_rect(&mut self, x: i32, y: i32, w: u32, h: u32, radius: u32, argb: u32) {
        if w == 0 || h == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2);
        if r == 0 {
            self.fill_rect(x, y, w, h, argb);
            return;
        }
        let rf = f64::from(r);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = i64::from(x)
            .saturating_add(i64::from(w))
            .min(i64::from(self.width)) as i32;
        let y1 = i64::from(y)
            .saturating_add(i64::from(h))
            .min(i64::from(self.height)) as i32;
        let left = f64::from(x) + rf;
        let right = f64::from(x) + f64::from(w) - rf;
        let top = f64::from(y) + rf;
        let bottom = f64::from(y) + f64::from(h) - rf;
        for py in y0..y1 {
            let cy = f64::from(py) + 0.5;
            let in_y_mid = cy >= top && cy <= bottom;
            for px in x0..x1 {
                let cx = f64::from(px) + 0.5;
                if in_y_mid || (cx >= left && cx <= right) {
                    self.blend_pixel(px, py, argb, 255);
                } else {
                    let dx = if cx < left { left - cx } else { cx - right };
                    let dy = if cy < top { top - cy } else { cy - bottom };
                    let dist = (dx * dx + dy * dy).sqrt();
                    let cov = ((rf + 0.5 - dist).clamp(0.0, 1.0) * 255.0).round() as u8;
                    if cov > 0 {
                        self.blend_pixel(px, py, argb, cov);
                    }
                }
            }
        }
    }

    /// Strokes an anti-aliased rounded rectangle outline along its inner edge.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        radius: u32,
        thickness: u32,
        argb: u32,
    ) {
        if w == 0 || h == 0 || thickness == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2);
        let rf = f64::from(r);
        let tf = f64::from(thickness);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = i64::from(x)
            .saturating_add(i64::from(w))
            .min(i64::from(self.width)) as i32;
        let y1 = i64::from(y)
            .saturating_add(i64::from(h))
            .min(i64::from(self.height)) as i32;
        let left = f64::from(x) + rf;
        let right = f64::from(x) + f64::from(w) - rf;
        let top = f64::from(y) + rf;
        let bottom = f64::from(y) + f64::from(h) - rf;
        let inner_left = f64::from(x) + tf;
        let inner_right = f64::from(x) + f64::from(w) - tf;
        let inner_top = f64::from(y) + tf;
        let inner_bottom = f64::from(y) + f64::from(h) - tf;
        let inner_r = (rf - tf).max(0.0);

        for py in y0..y1 {
            let cy = f64::from(py) + 0.5;
            for px in x0..x1 {
                let cx = f64::from(px) + 0.5;
                if cx >= inner_left
                    && cx <= inner_right
                    && cy >= inner_top
                    && cy <= inner_bottom
                    && ((cx >= left && cx <= right) || (cy >= top && cy <= bottom))
                {
                    continue;
                }
                let outer_cov = if (cy >= top && cy <= bottom) || (cx >= left && cx <= right) {
                    1.0
                } else {
                    let dx = if cx < left { left - cx } else { cx - right };
                    let dy = if cy < top { top - cy } else { cy - bottom };
                    (rf + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
                };
                if outer_cov <= 0.0 {
                    continue;
                }
                let inner_cov =
                    if cx < inner_left || cx > inner_right || cy < inner_top || cy > inner_bottom {
                        0.0
                    } else if (cy >= top && cy <= bottom) || (cx >= left && cx <= right) {
                        1.0
                    } else {
                        let dx = if cx < left { left - cx } else { cx - right };
                        let dy = if cy < top { top - cy } else { cy - bottom };
                        (inner_r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
                    };
                let cov = ((outer_cov - inner_cov).clamp(0.0, 1.0) * 255.0).round() as u8;
                if cov > 0 {
                    self.blend_pixel(px, py, argb, cov);
                }
            }
        }
    }

    /// Alpha-blends a scaled ARGB8888 icon (`0xAA_RR_GG_BB`) into `(dst_x, dst_y, dst_w, dst_h)`.
    pub fn blend_icon(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        dst_w: u32,
        dst_h: u32,
        icon: SwitcherIcon<'_>,
    ) {
        if dst_w == 0 || dst_h == 0 || icon.width == 0 || icon.height == 0 {
            return;
        }
        let expected = usize::try_from(icon.width).ok().and_then(|w| {
            usize::try_from(icon.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        });
        if expected.is_none_or(|len| icon.pixels.len() < len) {
            return;
        }
        let sw = f64::from(icon.width);
        let sh = f64::from(icon.height);
        let dw = f64::from(dst_w);
        let dh = f64::from(dst_h);
        for dy in 0..dst_h {
            let sy_f = (f64::from(dy) + 0.5) * sh / dh - 0.5;
            let sy0 = (sy_f.floor().max(0.0) as u32).min(icon.height - 1);
            let sy1 = (sy0 + 1).min(icon.height - 1);
            let fy = (sy_f - f64::from(sy0)).clamp(0.0, 1.0);
            for dx in 0..dst_w {
                let sx_f = (f64::from(dx) + 0.5) * sw / dw - 0.5;
                let sx0 = (sx_f.floor().max(0.0) as u32).min(icon.width - 1);
                let sx1 = (sx0 + 1).min(icon.width - 1);
                let fx = (sx_f - f64::from(sx0)).clamp(0.0, 1.0);

                let p00 = icon.pixels[(sy0 as usize) * (icon.width as usize) + (sx0 as usize)];
                let p10 = icon.pixels[(sy0 as usize) * (icon.width as usize) + (sx1 as usize)];
                let p01 = icon.pixels[(sy1 as usize) * (icon.width as usize) + (sx0 as usize)];
                let p11 = icon.pixels[(sy1 as usize) * (icon.width as usize) + (sx1 as usize)];

                let sample = |shift: u32| -> u32 {
                    let c00 = f64::from((p00 >> shift) & 0xff);
                    let c10 = f64::from((p10 >> shift) & 0xff);
                    let c01 = f64::from((p01 >> shift) & 0xff);
                    let c11 = f64::from((p11 >> shift) & 0xff);
                    let top = c00 * (1.0 - fx) + c10 * fx;
                    let bot = c01 * (1.0 - fx) + c11 * fx;
                    (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u32
                };
                let argb = (sample(24) << 24) | (sample(16) << 16) | (sample(8) << 8) | sample(0);
                self.blend_pixel(
                    dst_x.saturating_add(i32::try_from(dx).unwrap_or(i32::MAX)),
                    dst_y.saturating_add(i32::try_from(dy).unwrap_or(i32::MAX)),
                    argb,
                    255,
                );
            }
        }
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct GlyphKey {
    character: char,
    em: u16,
}

struct CachedGlyph {
    metrics: Metrics,
    bitmap: Box<[u8]>,
}

/// Lazy, bounded TrueType font renderer for Nobox overlays.
pub struct OverlayFont {
    font: Font,
    glyphs: HashMap<GlyphKey, CachedGlyph>,
}

impl OverlayFont {
    /// Loads a TrueType font matching `configured`, checking common system sans paths first.
    #[must_use]
    pub fn load(configured: &str) -> Option<Self> {
        let requested = configured_family(configured).unwrap_or("DejaVu Sans");
        if let Some(font) = try_load_direct_font(requested) {
            return Some(Self {
                font,
                glyphs: HashMap::new(),
            });
        }
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let query = fontdb::Query {
            families: &[
                fontdb::Family::Name(requested),
                fontdb::Family::SansSerif,
                fontdb::Family::Monospace,
            ],
            ..fontdb::Query::default()
        };
        let face_id = db.query(&query)?;
        let mut loaded = None;
        db.with_face_data(face_id, |bytes, index| {
            let settings = FontSettings {
                collection_index: index,
                ..FontSettings::default()
            };
            loaded = Font::from_bytes(bytes, settings).ok();
        });
        loaded.map(|font| Self {
            font,
            glyphs: HashMap::new(),
        })
    }

    fn glyph(&mut self, character: char, em: u16) -> &CachedGlyph {
        let key = GlyphKey { character, em };
        if !self.glyphs.contains_key(&key) {
            if self.glyphs.len() >= MAX_CACHED_GLYPHS {
                self.glyphs.clear();
            }
            let (metrics, bitmap) = self.font.rasterize(character, f32::from(em));
            self.glyphs.insert(
                key,
                CachedGlyph {
                    metrics,
                    bitmap: bitmap.into_boxed_slice(),
                },
            );
        }
        &self.glyphs[&key]
    }

    /// Measures the horizontal advance width of `text` in logical pixels.
    pub fn measure_width(&mut self, text: &str, em: u16) -> u32 {
        let em = em.max(1);
        let em_f32 = f32::from(em);
        let mut width = 0.0_f64;
        let mut previous = None;
        for ch in text.chars() {
            if let Some(prev) = previous {
                width += f64::from(self.font.horizontal_kern(prev, ch, em_f32).unwrap_or(0.0));
            }
            width += f64::from(self.glyph(ch, em).metrics.advance_width);
            previous = Some(ch);
        }
        width.ceil().clamp(0.0, f64::from(u32::MAX)) as u32
    }

    /// Fits `text` into `max_width`, appending `"…"` if truncated.
    pub fn fit_text(&mut self, text: &str, max_width: u32, em: u16) -> String {
        if max_width == 0 {
            return String::new();
        }
        if self.measure_width(text, em) <= max_width {
            return text.to_owned();
        }
        let ellipsis = "…";
        let ellipsis_w = self.measure_width(ellipsis, em);
        if ellipsis_w >= max_width {
            return String::new();
        }
        let budget = max_width - ellipsis_w;
        let em = em.max(1);
        let em_f32 = f32::from(em);
        let mut out = String::new();
        let mut width = 0.0_f64;
        let mut previous = None;
        for ch in text.chars() {
            let kern = previous
                .and_then(|prev| self.font.horizontal_kern(prev, ch, em_f32))
                .unwrap_or(0.0);
            let advance = self.glyph(ch, em).metrics.advance_width;
            let next_width = width + f64::from(kern) + f64::from(advance);
            if next_width.ceil() as u32 > budget {
                break;
            }
            out.push(ch);
            width = next_width;
            previous = Some(ch);
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
        out
    }

    /// Draws anti-aliased UTF-8 text vertically centered inside `[y, y + box_height)`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        canvas: &mut OverlayCanvas,
        x: i32,
        y: i32,
        max_width: u32,
        box_height: u32,
        text: &str,
        argb: u32,
        em: u16,
    ) {
        if max_width == 0 || box_height == 0 || text.is_empty() {
            return;
        }
        let fitted = self.fit_text(text, max_width, em);
        let em = em.max(1);
        let em_f32 = f32::from(em);
        let line = self.font.horizontal_line_metrics(em_f32);
        let line_height = line.map_or(em_f32, |m| m.ascent - m.descent);
        let ascent = line.map_or(em_f32 * 0.8, |m| m.ascent);
        let baseline = f64::from(y)
            + (f64::from(box_height) - f64::from(line_height)).max(0.0) / 2.0
            + f64::from(ascent);
        let clip_right = i64::from(x).saturating_add(i64::from(max_width));
        let mut pen_x = f64::from(x);
        let mut previous = None;
        for ch in fitted.chars() {
            if let Some(prev) = previous {
                pen_x += f64::from(self.font.horizontal_kern(prev, ch, em_f32).unwrap_or(0.0));
            }
            let (metrics, bitmap_len) = {
                let g = self.glyph(ch, em);
                (g.metrics, g.bitmap.len())
            };
            let gx = pen_x.round() as i32 + metrics.xmin;
            let gy = baseline.round() as i32
                - i32::try_from(metrics.height).unwrap_or(i32::MAX)
                - metrics.ymin;
            if metrics.width > 0
                && metrics.height > 0
                && bitmap_len >= metrics.width * metrics.height
            {
                let key = GlyphKey { character: ch, em };
                let bitmap = &self.glyphs[&key].bitmap;
                for row in 0..metrics.height {
                    let py = gy.saturating_add(i32::try_from(row).unwrap_or(i32::MAX));
                    for col in 0..metrics.width {
                        let px = gx.saturating_add(i32::try_from(col).unwrap_or(i32::MAX));
                        if i64::from(px) >= clip_right {
                            continue;
                        }
                        let cov = bitmap[row * metrics.width + col];
                        if cov > 0 {
                            canvas.blend_pixel(px, py, argb, cov);
                        }
                    }
                }
            }
            pen_x += f64::from(metrics.advance_width);
            previous = Some(ch);
            if pen_x.round() as i64 >= clip_right {
                break;
            }
        }
    }
}

struct OverlayPalette {
    surface: u32,
    border: u32,
    hairline: u32,
    selected_fill: u32,
    selected_border: u32,
    accent: u32,
    urgent: u32,
    text_primary: u32,
    text_muted: u32,
    pill_bg: u32,
    keycap_bg: u32,
}

impl OverlayPalette {
    fn from_theme(theme: &ThemeConfig, alpha: u8) -> Self {
        let surface_rgb = theme.inactive_titlebar;
        let selected_rgb = theme.active_titlebar;
        let accent_rgb = theme.active_border;
        let text_rgb = theme.title_text;
        let urgent_rgb = theme.urgent_border;
        Self {
            surface: argb(surface_rgb, alpha),
            border: argb(accent_rgb, 255),
            hairline: argb(mix_rgb(surface_rgb, text_rgb, 0.14), alpha),
            selected_fill: argb(selected_rgb, 255),
            selected_border: argb(mix_rgb(selected_rgb, accent_rgb, 0.45), 255),
            accent: argb(accent_rgb, 255),
            urgent: argb(urgent_rgb, 255),
            text_primary: argb(text_rgb, 255),
            text_muted: argb(mix_rgb(surface_rgb, text_rgb, 0.62), 255),
            pill_bg: argb(mix_rgb(surface_rgb, text_rgb, 0.12), 255),
            keycap_bg: argb(mix_rgb(surface_rgb, accent_rgb, 0.24), 255),
        }
    }
}

/// Renders the redesigned Alt+Tab window switcher card.
#[allow(clippy::too_many_arguments)]
pub fn render_switcher_card(
    theme: &ThemeConfig,
    font: &mut Option<OverlayFont>,
    width: u32,
    row_height: u32,
    items: &[SwitcherItem<'_>],
    selected_global: usize,
    total_candidates: usize,
    has_above: bool,
    has_below: bool,
    transparent_corners: bool,
) -> OverlayCanvas {
    let scrollable = has_above || has_below;
    let height = switcher_card_height(items.len(), row_height, scrollable);
    let palette = OverlayPalette::from_theme(theme, if transparent_corners { 244 } else { 255 });
    let radius = if transparent_corners { 10 } else { 0 };
    let mut canvas = OverlayCanvas::new(
        width,
        height,
        if transparent_corners {
            0
        } else {
            palette.surface
        },
    );

    // Card surface + crisp border.
    canvas.fill_rounded_rect(0, 0, width, height, radius, palette.surface);
    canvas.stroke_rounded_rect(0, 0, width, height, radius, 2, palette.border);
    if width > 6 && height > 6 {
        canvas.stroke_rounded_rect(
            2,
            2,
            width.saturating_sub(4),
            height.saturating_sub(4),
            radius.saturating_sub(2),
            1,
            palette.hairline,
        );
    }

    let pad = i32::try_from(SWITCHER_CARD_PADDING).unwrap_or(10);
    let inner_w = width.saturating_sub(SWITCHER_CARD_PADDING.saturating_mul(2));

    // Header row: "Switch Window" on left, rounded counter pill "2 / 6" on right.
    let header_y = pad;
    let counter_text = format!(
        "{} / {}",
        selected_global
            .saturating_add(1)
            .min(total_candidates.max(1)),
        total_candidates.max(1)
    );
    let counter_w = font.as_mut().map_or(44, |f| {
        f.measure_width(&counter_text, 11).saturating_add(16)
    });
    let counter_h = 20_u32;
    let counter_x = pad + i32::try_from(inner_w.saturating_sub(counter_w)).unwrap_or(0);
    let counter_y =
        header_y + i32::try_from(SWITCHER_HEADER_HEIGHT.saturating_sub(counter_h) / 2).unwrap_or(0);
    canvas.fill_rounded_rect(
        counter_x,
        counter_y,
        counter_w,
        counter_h,
        6,
        palette.pill_bg,
    );
    if let Some(f) = font.as_mut() {
        f.draw_text(
            &mut canvas,
            pad + 4,
            header_y,
            inner_w.saturating_sub(counter_w.saturating_add(12)),
            SWITCHER_HEADER_HEIGHT,
            "Switch Window",
            palette.text_muted,
            12,
        );
        let text_w = f.measure_width(&counter_text, 11);
        let tx = counter_x + i32::try_from(counter_w.saturating_sub(text_w) / 2).unwrap_or(0);
        f.draw_text(
            &mut canvas,
            tx,
            counter_y,
            text_w.saturating_add(2),
            counter_h,
            &counter_text,
            palette.text_primary,
            11,
        );
    }
    // Hairline divider beneath header.
    let divider_y = header_y + i32::try_from(SWITCHER_HEADER_HEIGHT).unwrap_or(28);
    canvas.fill_rect(pad, divider_y, inner_w, 1, palette.hairline);

    // Rows.
    let mut row_y = divider_y + i32::try_from(SWITCHER_HEADER_GAP).unwrap_or(6);
    let title_em = u16::try_from(
        row_height
            .saturating_mul(46)
            .saturating_div(100)
            .clamp(11, 18),
    )
    .unwrap_or(13);
    let badge_em = title_em.saturating_sub(2).max(10);
    let icon_size = row_height.saturating_sub(8).clamp(14, 22);

    for item in items {
        if item.selected {
            canvas.fill_rounded_rect(pad, row_y, inner_w, row_height, 6, palette.selected_fill);
            canvas.stroke_rounded_rect(
                pad,
                row_y,
                inner_w,
                row_height,
                6,
                1,
                if item.urgent {
                    palette.urgent
                } else {
                    palette.selected_border
                },
            );
            // Left accent indicator strip.
            let bar_h = row_height.saturating_sub(10).max(8);
            let bar_y = row_y + i32::try_from(row_height.saturating_sub(bar_h) / 2).unwrap_or(0);
            canvas.fill_rounded_rect(
                pad + 3,
                bar_y,
                3,
                bar_h,
                2,
                if item.urgent {
                    palette.urgent
                } else {
                    palette.accent
                },
            );
        } else if item.urgent {
            let bar_h = row_height.saturating_sub(12).max(6);
            let bar_y = row_y + i32::try_from(row_height.saturating_sub(bar_h) / 2).unwrap_or(0);
            canvas.fill_rounded_rect(pad + 3, bar_y, 3, bar_h, 2, palette.urgent);
        }

        // Icon or clean monogram badge.
        let icon_x = pad + 12;
        let icon_y = row_y + i32::try_from(row_height.saturating_sub(icon_size) / 2).unwrap_or(0);
        if let Some(icon) = item.icon {
            canvas.blend_icon(icon_x, icon_y, icon_size, icon_size, icon);
        } else {
            let badge_bg = if item.selected {
                palette.keycap_bg
            } else {
                palette.pill_bg
            };
            canvas.fill_rounded_rect(icon_x, icon_y, icon_size, icon_size, 5, badge_bg);
            let initial = monogram_initial(item.app_class, item.title);
            if let Some(f) = font.as_mut() {
                let mut buf = [0_u8; 4];
                let s = initial.encode_utf8(&mut buf);
                let em = u16::try_from(icon_size.saturating_mul(58) / 100)
                    .unwrap_or(10)
                    .max(9);
                let tw = f.measure_width(s, em);
                let tx = icon_x + i32::try_from(icon_size.saturating_sub(tw) / 2).unwrap_or(0);
                f.draw_text(
                    &mut canvas,
                    tx,
                    icon_y,
                    icon_size,
                    icon_size,
                    s,
                    palette.text_primary,
                    em,
                );
            }
        }

        // Right-aligned metadata pills (badge + optional app class).
        let mut right_cursor = pad + i32::try_from(inner_w).unwrap_or(0) - 10;
        if let Some(badge) = item.badge
            && !badge.is_empty()
        {
            let bw = font
                .as_mut()
                .map_or(32, |f| f.measure_width(badge, badge_em).saturating_add(12));
            let bh = row_height.saturating_sub(10).clamp(16, 20);
            let bx = right_cursor - i32::try_from(bw).unwrap_or(0);
            let by = row_y + i32::try_from(row_height.saturating_sub(bh) / 2).unwrap_or(0);
            canvas.fill_rounded_rect(bx, by, bw, bh, 5, palette.pill_bg);
            if let Some(f) = font.as_mut() {
                let tw = f.measure_width(badge, badge_em);
                let tx = bx + i32::try_from(bw.saturating_sub(tw) / 2).unwrap_or(0);
                f.draw_text(
                    &mut canvas,
                    tx,
                    by,
                    tw.saturating_add(2),
                    bh,
                    badge,
                    palette.text_muted,
                    badge_em,
                );
            }
            right_cursor = bx - 8;
        }

        // Subtle class label if distinct from title and space permits.
        let text_x = icon_x + i32::try_from(icon_size).unwrap_or(18) + 10;
        let show_class = !item.app_class.is_empty()
            && !item.title.eq_ignore_ascii_case(item.app_class)
            && right_cursor > text_x + 170;
        if show_class && let Some(f) = font.as_mut() {
            let class_budget = u32::try_from((right_cursor - text_x) / 3)
                .unwrap_or(0)
                .min(110);
            let fitted_class = f.fit_text(item.app_class, class_budget, badge_em);
            let cw = f.measure_width(&fitted_class, badge_em);
            let cx = right_cursor - i32::try_from(cw).unwrap_or(0);
            f.draw_text(
                &mut canvas,
                cx,
                row_y,
                cw.saturating_add(2),
                row_height,
                &fitted_class,
                palette.text_muted,
                badge_em,
            );
            right_cursor = cx - 10;
        }

        let title_width = u32::try_from(right_cursor - text_x).unwrap_or(0);
        let title_color = if item.selected {
            palette.text_primary
        } else if item.iconic {
            palette.text_muted
        } else {
            argb(
                mix_rgb(theme.inactive_titlebar, theme.title_text, 0.85),
                255,
            )
        };
        if let Some(f) = font.as_mut() {
            f.draw_text(
                &mut canvas,
                text_x,
                row_y,
                title_width,
                row_height,
                item.title,
                title_color,
                title_em,
            );
        }

        row_y += i32::try_from(row_height.saturating_add(SWITCHER_ROW_GAP)).unwrap_or(32);
    }

    if scrollable && let Some(f) = font.as_mut() {
        let footer = match (has_above, has_below) {
            (true, true) => "▲ more above  ·  ▼ more below",
            (true, false) => "▲ more above",
            (false, true) => "▼ more below",
            (false, false) => "",
        };
        let fw = f.measure_width(footer, 10);
        let fx = (i32::try_from(width).unwrap_or(0) - i32::try_from(fw).unwrap_or(0)) / 2;
        let fy =
            i32::try_from(height.saturating_sub(SWITCHER_CARD_PADDING + SWITCHER_FOOTER_HEIGHT))
                .unwrap_or(0);
        f.draw_text(
            &mut canvas,
            fx.max(pad),
            fy,
            inner_w,
            SWITCHER_FOOTER_HEIGHT,
            footer,
            palette.text_muted,
            10,
        );
    }

    canvas
}

/// Renders the compact Key-Chain HUD card for an active multi-chord prefix.
pub fn render_key_chain_hud(
    theme: &ThemeConfig,
    font: &mut Option<OverlayFont>,
    prefix_label: &str,
    quit_key_label: &str,
    hints: &[KeyChainHint],
    max_width: u32,
    transparent_corners: bool,
) -> OverlayCanvas {
    const PAD: u32 = 12;
    const HEADER_H: u32 = 26;
    const ROW_H: u32 = 24;
    const ROW_GAP: u32 = 4;
    const MAX_ROWS: usize = 10;

    let visible = hints.len().min(MAX_ROWS);
    let overflow = hints.len().saturating_sub(MAX_ROWS);
    let cancel_hint = format!("{quit_key_label} cancel");

    let mut max_chord_w = 28_u32;
    let mut max_label_w = 120_u32;
    if let Some(f) = font.as_mut() {
        for hint in &hints[..visible] {
            max_chord_w = max_chord_w.max(f.measure_width(&hint.chord, 11).saturating_add(14));
            max_label_w = max_label_w.max(f.measure_width(&hint.label, 12));
        }
    }
    let header_needed = font.as_mut().map_or(200, |f| {
        f.measure_width(prefix_label, 12)
            .saturating_add(f.measure_width(&cancel_hint, 11))
            .saturating_add(36)
    });
    let body_needed = max_chord_w.saturating_add(max_label_w).saturating_add(16);
    let width = body_needed
        .max(header_needed)
        .saturating_add(PAD.saturating_mul(2))
        .clamp(220, max_width.max(220));
    let overflow_h = if overflow > 0 { 18 } else { 0 };
    let rows_u32 = u32::try_from(visible).unwrap_or(0);
    let height = PAD
        .saturating_mul(2)
        .saturating_add(HEADER_H)
        .saturating_add(8)
        .saturating_add(rows_u32.saturating_mul(ROW_H))
        .saturating_add(rows_u32.saturating_sub(1).saturating_mul(ROW_GAP))
        .saturating_add(overflow_h);

    let palette = OverlayPalette::from_theme(theme, if transparent_corners { 244 } else { 255 });
    let radius = if transparent_corners { 10 } else { 0 };
    let mut canvas = OverlayCanvas::new(
        width,
        height,
        if transparent_corners {
            0
        } else {
            palette.surface
        },
    );
    canvas.fill_rounded_rect(0, 0, width, height, radius, palette.surface);
    canvas.stroke_rounded_rect(0, 0, width, height, radius, 2, palette.border);

    let pad = i32::try_from(PAD).unwrap_or(12);
    let inner_w = width.saturating_sub(PAD.saturating_mul(2));

    // Prefix badge + cancel hint.
    let prefix_w = font
        .as_mut()
        .map_or(60, |f| f.measure_width(prefix_label, 12).saturating_add(16));
    let badge_h = 20_u32;
    let badge_y = pad + i32::try_from(HEADER_H.saturating_sub(badge_h) / 2).unwrap_or(0);
    canvas.fill_rounded_rect(pad, badge_y, prefix_w, badge_h, 5, palette.keycap_bg);
    canvas.stroke_rounded_rect(pad, badge_y, prefix_w, badge_h, 5, 1, palette.border);
    if let Some(f) = font.as_mut() {
        let pw = f.measure_width(prefix_label, 12);
        let px = pad + i32::try_from(prefix_w.saturating_sub(pw) / 2).unwrap_or(0);
        f.draw_text(
            &mut canvas,
            px,
            badge_y,
            pw.saturating_add(2),
            badge_h,
            prefix_label,
            palette.text_primary,
            12,
        );
        let cw = f.measure_width(&cancel_hint, 11);
        let cx = pad + i32::try_from(inner_w.saturating_sub(cw)).unwrap_or(0);
        f.draw_text(
            &mut canvas,
            cx,
            pad,
            cw.saturating_add(2),
            HEADER_H,
            &cancel_hint,
            palette.text_muted,
            11,
        );
    }

    let divider_y = pad + i32::try_from(HEADER_H).unwrap_or(26) + 2;
    canvas.fill_rect(pad, divider_y, inner_w, 1, palette.hairline);

    let mut row_y = divider_y + 6;
    for hint in &hints[..visible] {
        let cap_h = 20_u32;
        let cap_y = row_y + i32::try_from(ROW_H.saturating_sub(cap_h) / 2).unwrap_or(0);
        canvas.fill_rounded_rect(pad, cap_y, max_chord_w, cap_h, 5, palette.pill_bg);
        canvas.stroke_rounded_rect(pad, cap_y, max_chord_w, cap_h, 5, 1, palette.hairline);
        if let Some(f) = font.as_mut() {
            let cw = f.measure_width(&hint.chord, 11);
            let cx = pad + i32::try_from(max_chord_w.saturating_sub(cw) / 2).unwrap_or(0);
            f.draw_text(
                &mut canvas,
                cx,
                cap_y,
                max_chord_w,
                cap_h,
                &hint.chord,
                palette.text_primary,
                11,
            );
            let label_x = pad + i32::try_from(max_chord_w).unwrap_or(28) + 10;
            let label_w = inner_w.saturating_sub(max_chord_w.saturating_add(10));
            let color = if hint.is_prefix {
                palette.accent
            } else {
                palette.text_primary
            };
            f.draw_text(
                &mut canvas,
                label_x,
                row_y,
                label_w,
                ROW_H,
                &hint.label,
                color,
                12,
            );
        }
        row_y += i32::try_from(ROW_H + ROW_GAP).unwrap_or(28);
    }

    if overflow > 0
        && let Some(f) = font.as_mut()
    {
        let more = format!("+{overflow} more…");
        f.draw_text(
            &mut canvas,
            pad,
            row_y,
            inner_w,
            18,
            &more,
            palette.text_muted,
            11,
        );
    }

    canvas
}

/// Renders a compact OSD pill for workspace switches or live resize geometry.
pub fn render_osd_pill(
    theme: &ThemeConfig,
    font: &mut Option<OverlayFont>,
    primary: &str,
    secondary: Option<&str>,
    workspace_dots: Option<(usize, usize)>,
    transparent_corners: bool,
) -> OverlayCanvas {
    const PAD_X: u32 = 16;
    const PAD_Y: u32 = 10;
    const TEXT_H: u32 = 22;

    let primary_w = font.as_mut().map_or(110, |f| f.measure_width(primary, 14));
    let secondary_w = secondary.map_or(0, |sec| {
        font.as_mut()
            .map_or(56, |f| f.measure_width(sec, 11).saturating_add(14))
    });
    let dots_row_w = workspace_dots.map_or(0, |(_, count)| {
        let count = u32::try_from(count.min(16)).unwrap_or(0);
        if count == 0 {
            0
        } else {
            // Active pill (18px) + (count-1) dots (7px) + gaps (6px).
            18_u32
                .saturating_add(count.saturating_sub(1).saturating_mul(7))
                .saturating_add(count.saturating_sub(1).saturating_mul(6))
        }
    });
    let text_row_w = primary_w.saturating_add(if secondary_w > 0 {
        secondary_w.saturating_add(10)
    } else {
        0
    });
    let width = text_row_w
        .max(dots_row_w)
        .saturating_add(PAD_X.saturating_mul(2))
        .clamp(120, 420);
    let dots_h = if workspace_dots.is_some_and(|(_, c)| c > 1) {
        14
    } else {
        0
    };
    let height = PAD_Y
        .saturating_mul(2)
        .saturating_add(TEXT_H)
        .saturating_add(dots_h);

    let palette = OverlayPalette::from_theme(theme, if transparent_corners { 244 } else { 255 });
    let radius = if transparent_corners { 10 } else { 0 };
    let mut canvas = OverlayCanvas::new(
        width,
        height,
        if transparent_corners {
            0
        } else {
            palette.surface
        },
    );
    canvas.fill_rounded_rect(0, 0, width, height, radius, palette.surface);
    canvas.stroke_rounded_rect(0, 0, width, height, radius, 2, palette.border);

    let mut content_y = i32::try_from(PAD_Y).unwrap_or(10);
    if let Some((active, count)) = workspace_dots
        && count > 1
    {
        let shown = count.min(16);
        let mut dot_x =
            (i32::try_from(width).unwrap_or(0) - i32::try_from(dots_row_w).unwrap_or(0)) / 2;
        for idx in 0..shown {
            let is_active = idx == active;
            let dot_w = if is_active { 18 } else { 7 };
            let dot_color = if is_active {
                palette.accent
            } else {
                palette.pill_bg
            };
            canvas.fill_rounded_rect(dot_x, content_y + 1, dot_w, 7, 3, dot_color);
            dot_x += i32::try_from(dot_w + 6).unwrap_or(13);
        }
        content_y += 14;
    }

    let start_x = (i32::try_from(width).unwrap_or(0) - i32::try_from(text_row_w).unwrap_or(0)) / 2;
    if let Some(f) = font.as_mut() {
        f.draw_text(
            &mut canvas,
            start_x,
            content_y,
            primary_w.saturating_add(2),
            TEXT_H,
            primary,
            palette.text_primary,
            14,
        );
    }
    if let Some(sec) = secondary
        && secondary_w > 0
    {
        let bx = start_x + i32::try_from(primary_w + 10).unwrap_or(0);
        let by = content_y + 2;
        let bh = 18_u32;
        canvas.fill_rounded_rect(bx, by, secondary_w, bh, 5, palette.pill_bg);
        if let Some(f) = font.as_mut() {
            let sw = f.measure_width(sec, 11);
            let sx = bx + i32::try_from(secondary_w.saturating_sub(sw) / 2).unwrap_or(0);
            f.draw_text(
                &mut canvas,
                sx,
                by,
                sw.saturating_add(2),
                bh,
                sec,
                palette.text_muted,
                11,
            );
        }
    }

    canvas
}

/// One visible row inside an X11/Wayland popup menu card.
#[derive(Clone, Copy, Debug)]
pub struct MenuCardRow<'a> {
    /// Entry label text (UTF-8); empty for separators.
    pub label: &'a str,
    /// Whether this row is a horizontal separator line.
    pub separator: bool,
    /// Whether this row opens a submenu (`›` indicator on right).
    pub submenu: bool,
    /// Whether this row is currently selected.
    pub selected: bool,
    /// Whether this row is disabled/non-selectable.
    pub disabled: bool,
}

/// Renders an anti-aliased UTF-8 titlebar text strip with the requested alignment.
#[allow(clippy::too_many_arguments)]
pub fn render_titlebar_strip(
    font: &mut OverlayFont,
    width: u32,
    height: u32,
    background: RgbColor,
    foreground: RgbColor,
    title: &str,
    alignment: TitleAlignment,
) -> OverlayCanvas {
    let bg = argb(background, 255);
    let fg = argb(foreground, 255);
    let mut canvas = OverlayCanvas::new(width, height, bg);
    if title.is_empty() || width == 0 || height == 0 {
        return canvas;
    }
    let em =
        u16::try_from(height.saturating_mul(52).saturating_div(100).clamp(9, 24)).unwrap_or(12);
    let fitted = font.fit_text(title, width, em);
    let text_w = font.measure_width(&fitted, em).min(width);
    let x = match alignment {
        TitleAlignment::Left => 0,
        TitleAlignment::Center => i32::try_from(width.saturating_sub(text_w) / 2).unwrap_or(0),
        TitleAlignment::Right => i32::try_from(width.saturating_sub(text_w)).unwrap_or(0),
    };
    font.draw_text(&mut canvas, x, 0, width, height, &fitted, fg, em);
    canvas
}

/// Renders a crisp anti-aliased TrueType popup menu preserving exact `row_height * (1 + rows)` geometry.
pub fn render_menu_card(
    theme: &ThemeConfig,
    font: &mut OverlayFont,
    width: u32,
    height: u32,
    row_height: u32,
    title: &str,
    rows: &[MenuCardRow<'_>],
) -> OverlayCanvas {
    let palette = OverlayPalette::from_theme(theme, 255);
    let mut canvas = OverlayCanvas::new(width, height, palette.surface);
    let em = u16::try_from(
        row_height
            .saturating_mul(48)
            .saturating_div(100)
            .clamp(10, 18),
    )
    .unwrap_or(12);

    // Header bar.
    canvas.fill_rect(0, 0, width, row_height, palette.selected_fill);
    if row_height > 1 {
        canvas.fill_rect(
            0,
            i32::try_from(row_height.saturating_sub(1)).unwrap_or(0),
            width,
            1,
            palette.hairline,
        );
    }
    let title_budget = width.saturating_sub(24);
    font.draw_text(
        &mut canvas,
        12,
        0,
        title_budget,
        row_height,
        title,
        palette.text_primary,
        em,
    );

    // Entries (row 1..=rows.len()).
    for (idx, row) in rows.iter().enumerate() {
        let y = i32::try_from(
            row_height.saturating_mul(u32::try_from(idx.saturating_add(1)).unwrap_or(u32::MAX)),
        )
        .unwrap_or(i32::MAX);
        if row.separator {
            let line_y = y.saturating_add(i32::try_from(row_height / 2).unwrap_or(0));
            canvas.fill_rect(10, line_y, width.saturating_sub(20), 1, palette.hairline);
            continue;
        }
        if row.selected {
            canvas.fill_rounded_rect(
                4,
                y.saturating_add(1),
                width.saturating_sub(8),
                row_height.saturating_sub(2),
                4,
                palette.selected_fill,
            );
            let bar_h = row_height.saturating_sub(10).max(6);
            let bar_y =
                y.saturating_add(i32::try_from(row_height.saturating_sub(bar_h) / 2).unwrap_or(0));
            canvas.fill_rounded_rect(6, bar_y, 3, bar_h, 2, palette.accent);
        }
        let text_color = if row.disabled {
            palette.text_muted
        } else if row.selected {
            palette.text_primary
        } else {
            argb(
                mix_rgb(theme.inactive_titlebar, theme.title_text, 0.88),
                255,
            )
        };
        let chevron_space = if row.submenu { 22 } else { 0 };
        let label_budget = width.saturating_sub(26_u32.saturating_add(chevron_space));
        font.draw_text(
            &mut canvas,
            14,
            y,
            label_budget,
            row_height,
            row.label,
            text_color,
            em,
        );
        if row.submenu {
            let cx = i32::try_from(width.saturating_sub(18)).unwrap_or(0);
            font.draw_text(
                &mut canvas,
                cx,
                y,
                14,
                row_height,
                "›",
                if row.selected {
                    palette.accent
                } else {
                    palette.text_muted
                },
                em.saturating_add(2),
            );
        }
    }

    canvas
}

fn monogram_initial(app_class: &str, title: &str) -> char {
    app_class
        .chars()
        .chain(title.chars())
        .find(|c| c.is_alphanumeric())
        .and_then(|c| c.to_uppercase().next())
        .unwrap_or('·')
}

fn argb(rgb: RgbColor, alpha: u8) -> u32 {
    (u32::from(alpha) << 24) | (rgb.pixel() & 0x00ff_ffff)
}

fn mix_rgb(base: RgbColor, target: RgbColor, ratio: f64) -> RgbColor {
    let t = ratio.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let bp = base.pixel();
    let tp = target.pixel();
    let blend = |shift: u32| -> u8 {
        let a = ((bp >> shift) & 0xff) as u8;
        let b = ((tp >> shift) & 0xff) as u8;
        (f64::from(a) * inv + f64::from(b) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    RgbColor::new(blend(16), blend(8), blend(0))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switcher_card_renders_icons_badges_and_utf8_titles() {
        let theme = ThemeConfig::default();
        let mut font = OverlayFont::load(&theme.font);
        let icon_pixels = vec![0xff33_99ff_u32; 16 * 16];
        let items = [
            SwitcherItem {
                title: "Firefox — ÆØÅ",
                app_class: "Firefox",
                badge: Some("WS 2"),
                selected: true,
                iconic: false,
                urgent: false,
                icon: Some(SwitcherIcon {
                    width: 16,
                    height: 16,
                    pixels: &icon_pixels,
                }),
            },
            SwitcherItem {
                title: "Terminal",
                app_class: "XTerm",
                badge: Some("min"),
                selected: false,
                iconic: true,
                urgent: false,
                icon: None,
            },
        ];
        let canvas =
            render_switcher_card(&theme, &mut font, 420, 32, &items, 0, 2, false, false, true);
        assert_eq!(canvas.width, 420);
        assert_eq!(canvas.height, switcher_card_height(2, 32, false));
        assert_eq!(canvas.pixels.len(), (canvas.width * canvas.height) as usize);
        // Corner pixel outside rounded radius is transparent when transparent_corners is true.
        assert_eq!(canvas.pixels[0], 0);
    }

    #[test]
    fn key_chain_hud_and_osd_pill_render_bounded_surfaces() {
        let theme = ThemeConfig::default();
        let mut font = OverlayFont::load(&theme.font);
        let hints = vec![
            KeyChainHint {
                chord: "l".to_owned(),
                label: "Move Left".to_owned(),
                is_prefix: false,
            },
            KeyChainHint {
                chord: "s".to_owned(),
                label: "+2 more…".to_owned(),
                is_prefix: true,
            },
        ];
        let hud = render_key_chain_hud(&theme, &mut font, "W-w", "Escape", &hints, 480, false);
        assert!(hud.width >= 220 && hud.width <= 480);
        assert!(hud.height >= 80);

        let pill = render_osd_pill(&theme, &mut font, "2 · Web", None, Some((1, 4)), true);
        assert!(pill.width >= 120 && pill.height >= 42);

        let geom = render_osd_pill(&theme, &mut font, "800 × 600", Some("80 × 24"), None, false);
        assert!(geom.width >= 120 && geom.height >= 42);
    }

    #[test]
    fn titlebar_strip_and_menu_card_render_utf8_text() {
        let theme = ThemeConfig::default();
        let Some(mut font) = OverlayFont::load(&theme.font) else {
            return;
        };
        let strip = render_titlebar_strip(
            &mut font,
            240,
            24,
            theme.active_titlebar,
            theme.title_text,
            "Nobox — ÆØÅ",
            TitleAlignment::Center,
        );
        assert_eq!((strip.width, strip.height), (240, 24));
        let bg = argb(theme.active_titlebar, 255);
        assert!(strip.pixels.iter().any(|&p| p != bg));

        let rows = [
            MenuCardRow {
                label: "Applications",
                separator: false,
                submenu: true,
                selected: true,
                disabled: false,
            },
            MenuCardRow {
                label: "",
                separator: true,
                submenu: false,
                selected: false,
                disabled: false,
            },
            MenuCardRow {
                label: "Close Window",
                separator: false,
                submenu: false,
                selected: false,
                disabled: false,
            },
        ];
        let menu = render_menu_card(&theme, &mut font, 220, 28 * 4, 28, "Window", &rows);
        assert_eq!((menu.width, menu.height), (220, 112));
    }
}
