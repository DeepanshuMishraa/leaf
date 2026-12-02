//! Shape and draw the reader's proportional text. A line owns the glyph
//! positions and source ranges used for painting, selection and links.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use image::{Pixel, Rgba, RgbaImage};
use parley::{
    Alignment, AlignmentOptions, FontData, FontFamily, FontStyle, FontWeight, Layout,
    LayoutContext, LineHeight, OverflowWrap, StyleProperty,
};
use ratatui::style::{Color, Modifier, Style};
use swash::scale::{Render, ScaleContext, Source, StrikeWith, image::Content};
use swash::zeno::{Angle, Format, Transform};

use crate::mono::Rgb;
use crate::readerfont::FONTS;
use crate::scheme::Colors;

thread_local! {
    static LAYOUT: RefCell<LayoutContext<Style>> = RefCell::new(LayoutContext::new());
    static SCALE: RefCell<ScaleContext> = RefCell::new(ScaleContext::new());
}

const SOURCES: &[Source] = &[
    Source::ColorOutline(0),
    Source::ColorBitmap(StrikeWith::BestFit),
    Source::Outline,
    Source::Bitmap(StrikeWith::BestFit),
];

pub struct Span {
    pub bytes: Range<usize>,
    pub style: Style,
}

#[derive(Debug)]
pub struct Line {
    pub id: u64,
    pub bytes: Range<usize>,
    pub clusters: Vec<Cluster>,
    pub left: f32,
    runs: Vec<Glyphs>,
    height: u16,
}

#[derive(Debug)]
pub struct Cluster {
    pub source: Option<Range<usize>>,
    pub style: Style,
    left: f32,
    right: f32,
    rtl: bool,
}

#[derive(Debug)]
struct Glyphs {
    font: FontData,
    size: f32,
    coords: Vec<i16>,
    skew: Option<f32>,
    bold: bool,
    glyphs: Vec<Glyph>,
}

#[derive(Debug)]
struct Glyph {
    id: u16,
    x: f32,
    y: f32,
    cluster: usize,
}

/// A character set on the terminal grid: where it starts in the shaped text,
/// its column and width in cells, and its offset in the page text.
pub struct Slot {
    pub byte: usize,
    pub col: u16,
    pub cells: u16,
    pub source: Option<usize>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Rows shorter than this many pixels are drawn at a multiple of the size.
const SHARP_HEIGHT: u16 = 28;

/// The pixels each cell is drawn with. Some terminals, Rex among them, report
/// their cells in points, which is half the pixels on a Retina display, so
/// text drawn at that size looks blurred once the terminal scales it up.
/// Small cells are drawn at a whole multiple, up to three, and the terminal
/// scales the image to fit its cells. Text is still sharp where cells are
/// already in pixels, as the terminal shrinks the image down.
pub fn raster_cell((width, height): (u16, u16)) -> (u16, u16) {
    let (width, height) = (width.max(1), height.max(1));
    let scale = SHARP_HEIGHT.div_ceil(height).clamp(1, 3);
    (width * scale, height * scale)
}

/// The type size for text in the reader font at the regular size.
fn text_size(height: u16) -> f32 {
    f32::from(height) * 0.75
}

/// How text is set: flowing like a paragraph, or one character to a cell.
#[derive(Clone, Copy)]
enum Set {
    Flow,
    /// Ligatures are off, since one glyph for two characters would leave a
    /// cell empty and push its neighbors out of their columns.
    Grid,
}

fn shape(
    family: &str,
    text: &str,
    spans: &[Span],
    size: f32,
    height: u16,
    set: Set,
) -> Layout<Style> {
    FONTS.with_borrow_mut(|fonts| {
        LAYOUT.with_borrow_mut(|context| {
            let mut builder = context.ranged_builder(fonts, text, 1.0, false);
            builder.push_default(StyleProperty::FontFamily(FontFamily::named(family)));
            if let Set::Grid = set {
                builder.push_default(StyleProperty::FontFeatures(
                    r#""liga" 0, "clig" 0, "dlig" 0, "calt" 0"#.into(),
                ));
            }
            builder.push_default(StyleProperty::FontSize(size));
            builder.push_default(StyleProperty::LineHeight(LineHeight::Absolute(f32::from(
                height,
            ))));
            builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::Anywhere));
            for span in spans {
                builder.push(StyleProperty::Brush(span.style), span.bytes.clone());
                if span.style.add_modifier.contains(Modifier::BOLD) {
                    builder.push(
                        StyleProperty::FontWeight(FontWeight::BOLD),
                        span.bytes.clone(),
                    );
                }
                if span.style.add_modifier.contains(Modifier::ITALIC) {
                    builder.push(
                        StyleProperty::FontStyle(FontStyle::Italic),
                        span.bytes.clone(),
                    );
                }
            }
            builder.build(text)
        })
    })
}

fn glyphs(run: &parley::Run<'_, Style>, glyphs: Vec<Glyph>) -> Glyphs {
    let synthesis = run.synthesis();
    Glyphs {
        font: run.font().clone(),
        size: run.font_size(),
        coords: run
            .normalized_coords()
            .iter()
            .map(|value| value.to_bits())
            .collect(),
        skew: synthesis.skew(),
        bold: synthesis.embolden(),
        glyphs,
    }
}

/// The size that fits the reader font's `m` in one cell, so text set on the
/// grid doesn't run into its neighbors. Never larger than body text. `None`
/// when the font is proportional: its narrow letters would sit alone in wide
/// cells and the row would read as letter-spaced.
pub fn grid_size(family: &str, (cell_w, height): (u16, u16)) -> Option<f32> {
    let size = text_size(height);
    let advance = |text: &str| {
        let mut layout = shape(family, text, &[], size, height, Set::Grid);
        layout.break_all_lines(None);
        layout.width()
    };
    let wide = advance("m");
    if wide <= 0.0 {
        return Some(size);
    }
    if advance("i") < wide * 0.9 {
        return None;
    }
    Some(size * (f32::from(cell_w) / wide).min(1.0))
}

/// Shapes one row of grid text, such as a line of code or a table row, and
/// centers each cluster in the cells its characters take in the terminal
/// layout, so columns line up as they do in the terminal font. `left` is the
/// row's first column; the terminal still draws anything added left of it.
pub fn grid(
    family: &str,
    text: &str,
    spans: &[Span],
    slots: &[Slot],
    left: u16,
    (cell_w, height): (u16, u16),
    size: f32,
) -> Line {
    let mut layout = shape(family, text, spans, size, height, Set::Grid);
    layout.break_all_lines(None);
    layout.align(Alignment::Left, AlignmentOptions::default());
    let cell_w = f32::from(cell_w);
    let mut output = Line {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        bytes: 0..text.len(),
        clusters: Vec::new(),
        left: f32::from(left) * cell_w,
        runs: Vec::new(),
        height,
    };
    for line in layout.lines() {
        let metrics = line.metrics();
        let baseline = metrics.baseline - metrics.block_min_coord;
        for run in line.runs() {
            let mut placed = Vec::new();
            for cluster in run.visual_clusters() {
                let bytes = cluster.text_range();
                let start = slots.partition_point(|slot| slot.byte < bytes.start);
                let end = slots.partition_point(|slot| slot.byte < bytes.end);
                let Some(first) = slots[start..end].first() else {
                    continue;
                };
                let cells: u16 = slots[start..end].iter().map(|slot| slot.cells).sum();
                let cluster_left = f32::from(first.col) * cell_w;
                let width = f32::from(cells) * cell_w;
                let advance: f32 = cluster.glyphs().map(|glyph| glyph.advance).sum();
                let mut glyph_x = cluster_left + (width - advance) / 2.0;
                let slot = output.clusters.len();
                for glyph in cluster.glyphs() {
                    placed.push(Glyph {
                        id: glyph.id as u16,
                        x: glyph_x + glyph.x,
                        y: baseline + glyph.y,
                        cluster: slot,
                    });
                    glyph_x += glyph.advance;
                }
                let mut sources = slots[start..end].iter().filter_map(|slot| slot.source);
                output.clusters.push(Cluster {
                    source: sources
                        .next()
                        .map(|first| first..sources.next_back().unwrap_or(first) + 1),
                    style: cluster.style().brush,
                    left: cluster_left,
                    right: cluster_left + width,
                    rtl: false,
                });
            }
            if !placed.is_empty() {
                output.runs.push(glyphs(&run, placed));
            }
        }
    }
    output.sort_clusters();
    output
}

pub fn layout(
    family: &str,
    text: &str,
    spans: &[Span],
    sources: &[(usize, Option<usize>)],
    column: Range<f32>,
    height: u16,
    centered: bool,
) -> Vec<Line> {
    let mut layout = shape(family, text, spans, text_size(height), height, Set::Flow);
    layout.break_all_lines(Some(column.end - column.start));
    if centered {
        layout.align(Alignment::Center, AlignmentOptions::default());
    } else {
        layout.align(Alignment::Left, AlignmentOptions::default());
    }
    layout
        .lines()
        .map(|line| {
            let metrics = line.metrics();
            let baseline = metrics.baseline - metrics.block_min_coord;
            let mut output = Line {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                bytes: line.text_range(),
                clusters: Vec::new(),
                left: column.start,
                runs: Vec::new(),
                height,
            };
            let mut left = column.start + metrics.offset;
            for run in line.runs() {
                let mut placed = Vec::new();
                for cluster in run.visual_clusters() {
                    let bytes = cluster.text_range();
                    let start = sources.partition_point(|&(byte, _)| byte < bytes.start);
                    let end = sources.partition_point(|&(byte, _)| byte < bytes.end);
                    let mut offsets = sources[start..end].iter().filter_map(|&(_, offset)| offset);
                    let source = offsets
                        .next()
                        .map(|first| first..offsets.next_back().unwrap_or(first) + 1);
                    let right = left + cluster.advance();
                    let slot = output.clusters.len();
                    // In an RTL ligature its first logical cluster is on the right.
                    let mut glyph_x = if cluster.is_rtl() && cluster.is_ligature_start() {
                        right - cluster.glyphs().map(|glyph| glyph.advance).sum::<f32>()
                    } else {
                        left
                    };
                    for glyph in cluster.glyphs() {
                        placed.push(Glyph {
                            id: glyph.id as u16,
                            x: glyph_x + glyph.x,
                            y: baseline + glyph.y,
                            cluster: slot,
                        });
                        glyph_x += glyph.advance;
                    }
                    output.clusters.push(Cluster {
                        source,
                        style: cluster.style().brush,
                        left,
                        right,
                        rtl: cluster.is_rtl(),
                    });
                    left = right;
                }
                if !placed.is_empty() {
                    output.runs.push(glyphs(&run, placed));
                }
            }
            output
        })
        .collect()
}

impl Line {
    /// Puts clusters in left-to-right order, as hit testing expects. A grid
    /// row places each cluster in its character's column, so a right-to-left
    /// run's visual order runs backwards across the cells.
    fn sort_clusters(&mut self) {
        let mut order: Vec<usize> = (0..self.clusters.len()).collect();
        order.sort_by(|&a, &b| self.clusters[a].left.total_cmp(&self.clusters[b].left));
        let mut moved_to = vec![0; order.len()];
        for (new, &old) in order.iter().enumerate() {
            moved_to[old] = new;
        }
        let mut clusters: Vec<Option<Cluster>> = self.clusters.drain(..).map(Some).collect();
        self.clusters = order
            .iter()
            .filter_map(|&old| clusters[old].take())
            .collect();
        for glyph in self.runs.iter_mut().flat_map(|run| &mut run.glyphs) {
            glyph.cluster = moved_to[glyph.cluster];
        }
    }

    pub fn offset_at(&self, x: f32, nearest: bool) -> Option<usize> {
        let mut last = None;
        for cluster in &self.clusters {
            let Some(source) = &cluster.source else {
                continue;
            };
            if (cluster.left..cluster.right).contains(&x) {
                return Some(source.start);
            }
            if nearest && x < cluster.left {
                return Some(if cluster.rtl {
                    source.end
                } else {
                    source.start
                });
            }
            last = Some(if cluster.rtl {
                source.start
            } else {
                source.end
            });
        }
        last.filter(|_| nearest)
    }

    /// Logical offsets of clusters overlapping the horizontal pixel `span`,
    /// preferring the cluster under its center when one covers it.
    pub fn offsets_in(&self, span: Range<f32>) -> Vec<usize> {
        let center = (span.start + span.end) * 0.5;
        let mut offsets = Vec::new();
        if let Some(offset) = self.offset_at(center, false) {
            offsets.push(offset);
        }
        for cluster in &self.clusters {
            let Some(source) = &cluster.source else {
                continue;
            };
            if cluster.right > span.start
                && cluster.left < span.end
                && !offsets.contains(&source.start)
            {
                offsets.push(source.start);
            }
        }
        offsets
    }

    pub fn column_at(&self, offset: usize, cell_width: u16) -> Option<u16> {
        self.clusters.iter().find_map(|cluster| {
            cluster
                .source
                .as_ref()
                .filter(|source| source.contains(&offset))
                .map(|_| (cluster.left / f32::from(cell_width.max(1))) as u16)
        })
    }

    pub fn pixels(&self, width: u32, paints: &[Paint]) -> RgbaImage {
        let mut pixels = RgbaImage::new(width, u32::from(self.height));
        for (cluster, paint) in self.clusters.iter().zip(paints) {
            if let Some(background) = paint.bg {
                fill(
                    &mut pixels,
                    cluster.left,
                    cluster.right,
                    0..self.height,
                    background,
                );
            }
        }
        SCALE.with_borrow_mut(|context| {
            let mut glyph_image = swash::scale::image::Image::new();
            for run in &self.runs {
                let Some(font) =
                    swash::FontRef::from_index(run.font.data.as_ref(), run.font.index as usize)
                else {
                    continue;
                };
                let mut scaler = context
                    .builder(font)
                    .size(run.size)
                    .normalized_coords(&run.coords)
                    .build();
                let mut render = Render::new(SOURCES);
                render.format(Format::Alpha);
                if let Some(skew) = run.skew {
                    render.transform(Some(Transform::skew(
                        Angle::from_degrees(skew),
                        Angle::ZERO,
                    )));
                }
                // Terminals thicken their own text (Core Text's font smoothing,
                // Ghostty's `font-thicken`); without the same, the reader font
                // looks a weight lighter beside it.
                let smear = if run.bold { bold_smear(run.size) } else { 0 };
                for glyph in &run.glyphs {
                    render.embolden(embolden_direction(&mut scaler, glyph.id) * THICKEN);
                    render.offset((glyph.x.fract(), -glyph.y.fract()).into());
                    // The rasterizer can leave untouched pixels in a reused mask.
                    glyph_image.clear();
                    if !render.render_into(&mut scaler, glyph.id, &mut glyph_image) {
                        continue;
                    }
                    smear_right(&mut glyph_image, smear);
                    blit(&mut pixels, &glyph_image, glyph, paints[glyph.cluster].fg);
                }
            }
        });
        for (cluster, paint) in self.clusters.iter().zip(paints) {
            if paint.underline {
                let y = self.height.saturating_sub(2);
                fill(&mut pixels, cluster.left, cluster.right, y..y + 1, paint.fg);
            }
            if paint.strike {
                let y = self.height / 2;
                fill(&mut pixels, cluster.left, cluster.right, y..y + 1, paint.fg);
            }
        }
        pixels
    }
}

/// How far each glyph's coverage is grown, in pixels.
const THICKEN: f32 = 0.2;

/// The sign that makes swash's embolden push a glyph's outline out. swash
/// guesses one winding for the whole glyph from all its points at once, and
/// for some glyphs, such as Paper Mono's `i`, it guesses wrong and pulls the
/// outline in, so the letter thins to a hairline. A trial embolden shows which
/// way the outline goes.
fn embolden_direction(scaler: &mut swash::scale::Scaler<'_>, id: u16) -> f32 {
    let Some(outline) = scaler.scale_outline(id) else {
        return 1.0;
    };
    let before = area(&outline);
    let mut trial = outline;
    trial.embolden(1.0, 1.0);
    if area(&trial) < before { -1.0 } else { 1.0 }
}

/// The ink an outline covers: the size of its contours' summed signed areas,
/// with curves approximated by their control points.
fn area(outline: &swash::scale::outline::Outline) -> f32 {
    use swash::zeno::Verb;
    let shoelace = |points: &[swash::zeno::Point]| {
        let Some(last) = points.last() else {
            return 0.0;
        };
        let mut previous = last;
        let mut sum = 0.0;
        for point in points {
            sum += previous.x * point.y - point.x * previous.y;
            previous = point;
        }
        sum
    };
    let points = outline.points();
    let (mut total, mut start, mut pos) = (0.0, 0, 0);
    for verb in outline.verbs() {
        match verb {
            Verb::MoveTo | Verb::Close => {
                total += shoelace(points.get(start..pos).unwrap_or(&[]));
                start = pos;
                pos += usize::from(*verb == Verb::MoveTo);
            }
            Verb::LineTo => pos += 1,
            Verb::QuadTo => pos += 2,
            Verb::CurveTo => pos += 3,
        }
    }
    total += shoelace(points.get(start..pos).unwrap_or(&[]));
    total.abs() / 2.0
}

/// How many whole pixels a synthetic bold glyph is widened by.
fn bold_smear(size: f32) -> u32 {
    (size * 0.07).round().max(1.0) as u32
}

/// Synthetic bold: the glyph's mask laid over itself `pixels` times, a pixel
/// further right each time, as terminals draw bold without a bold face.
/// Moving the outline instead runs a letter's overlapping parts together,
/// such as the dot and stem of Paper Mono's `i`, and a fractional spread
/// leaves a soft edge. Whole pixels keep the edges as sharp as regular text.
fn smear_right(image: &mut swash::scale::image::Image, pixels: u32) {
    let (width, height) = (image.placement.width, image.placement.height);
    if pixels == 0 || width == 0 || image.content != Content::Mask {
        return;
    }
    let grown_width = width + pixels;
    let mut grown = vec![0u8; (grown_width * height) as usize];
    for (row, source) in grown
        .chunks_mut(grown_width as usize)
        .zip(image.data.chunks(width as usize))
    {
        for shift in 0..=pixels as usize {
            for (target, &value) in row[shift..].iter_mut().zip(source) {
                *target = (*target).max(value);
            }
        }
    }
    image.data = grown;
    image.placement.width = grown_width;
}

/// Raises a glyph's partial coverage, as terminals do, so the soft pixels on
/// a stem's edges read as part of it rather than as a pale fringe.
/// Full and empty coverage stay as they are.
static COVERAGE: LazyLock<[u8; 256]> = LazyLock::new(|| {
    const GAMMA: f32 = 1.6;
    std::array::from_fn(|alpha| {
        let alpha = alpha as f32 / 255.0;
        (alpha.powf(1.0 / GAMMA) * 255.0).round() as u8
    })
});

fn fill(pixels: &mut RgbaImage, left: f32, right: f32, rows: Range<u16>, [r, g, b]: Rgb) {
    for y in rows {
        for x in left.round().max(0.0) as u32..(right.round() as u32).min(pixels.width()) {
            pixels.put_pixel(x, u32::from(y), Rgba([r, g, b, 255]));
        }
    }
}

fn blit(pixels: &mut RgbaImage, image: &swash::scale::image::Image, glyph: &Glyph, [r, g, b]: Rgb) {
    let placement = image.placement;
    let left = glyph.x.floor() as i32 + placement.left;
    let top = glyph.y.floor() as i32 - placement.top;
    for y in 0..placement.height {
        for x in 0..placement.width {
            let Some(pixel) =
                pixels.get_pixel_mut_checked((left + x as i32) as u32, (top + y as i32) as u32)
            else {
                continue;
            };
            let index = (y * placement.width + x) as usize;
            let rgba = match image.content {
                Content::Mask => Rgba([r, g, b, COVERAGE[usize::from(image.data[index])]]),
                Content::Color => {
                    let rgba = &image.data[index * 4..index * 4 + 4];
                    Rgba([rgba[0], rgba[1], rgba[2], rgba[3]])
                }
                Content::SubpixelMask => continue,
            };
            if rgba.0[3] != 0 {
                pixel.blend(&rgba);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Paint {
    fg: Rgb,
    bg: Option<Rgb>,
    underline: bool,
    strike: bool,
}

impl Paint {
    pub fn new(style: Style, colors: Colors, foreground: Rgb) -> Self {
        let paper = colors
            .theme
            .map_or(if colors.light { [255; 3] } else { [0; 3] }, |theme| {
                theme.background
            });
        let mut fg = rgb(style.fg, colors).unwrap_or(foreground);
        let mut bg = rgb(style.bg, colors);
        if style.add_modifier.contains(Modifier::REVERSED) {
            (fg, bg) = (bg.unwrap_or(paper), Some(fg));
        }
        Self {
            fg,
            bg,
            underline: style.add_modifier.contains(Modifier::UNDERLINED),
            strike: style.add_modifier.contains(Modifier::CROSSED_OUT),
        }
    }
}

fn rgb(color: Option<Color>, colors: Colors) -> Option<Rgb> {
    const ANSI: [Rgb; 16] = [
        [0, 0, 0],
        [205, 49, 49],
        [13, 188, 121],
        [229, 229, 16],
        [36, 114, 200],
        [188, 63, 188],
        [17, 168, 205],
        [229, 229, 229],
        [102, 102, 102],
        [241, 76, 76],
        [35, 209, 139],
        [245, 245, 67],
        [59, 142, 234],
        [214, 112, 214],
        [41, 184, 219],
        [255, 255, 255],
    ];
    let index = match color? {
        Color::Reset => return None,
        Color::Rgb(r, g, b) => return Some([r, g, b]),
        Color::Black => 0,
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::Gray => 7,
        Color::DarkGray => 8,
        Color::LightRed => 9,
        Color::LightGreen => 10,
        Color::LightYellow => 11,
        Color::LightBlue => 12,
        Color::LightMagenta => 13,
        Color::LightCyan => 14,
        Color::White => 15,
        Color::Indexed(index) => index,
    };
    if let Some(theme) = colors.theme {
        if let Some(Some(color)) = theme.ansi.get(usize::from(index)) {
            return Some(*color);
        }
        match index {
            1 => return Some(theme.red),
            2 => return Some(theme.green),
            4 => return Some(theme.blue),
            5 => return Some(theme.magenta),
            _ => {}
        }
    }
    Some(match index {
        0..=15 => ANSI[usize::from(index)],
        16..=231 => {
            let index = index - 16;
            let level = |n| if n == 0 { 0 } else { 55 + 40 * n };
            [level(index / 36), level(index / 6 % 6), level(index % 6)]
        }
        _ => [8 + (index - 232) * 10; 3],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glyph_does_not_inherit_pixels_from_the_previous_mask() {
        let Some(family) = ["Georgia", "DejaVu Serif", "Liberation Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let mut lines = layout(
            family,
            "Wi",
            &[],
            &[(0, Some(0)), (1, Some(1))],
            0.0..100.0,
            32,
            false,
        );
        let line = &mut lines[0];
        assert_eq!(line.runs[0].glyphs.len(), 2);
        line.runs[0].glyphs[1].x = 60.0;
        let paint = Paint::new(Style::default(), Colors::DARK, [255; 3]);
        let both = line.pixels(100, &[paint; 2]);
        line.runs[0].glyphs.remove(0);
        let one = line.pixels(100, &[paint; 2]);
        let alone = image::imageops::crop_imm(&one, 50, 0, 50, 32).to_image();
        assert!(alone.pixels().any(|pixel| pixel.0[3] > 0));
        assert_eq!(
            image::imageops::crop_imm(&both, 50, 0, 50, 32).to_image(),
            alone
        );
    }

    #[test]
    fn every_ansi_color_takes_the_terminals_own_palette() {
        let mut ansi = [None; 16];
        ansi[3] = Some([150, 110, 20]);
        ansi[11] = Some([170, 130, 30]);
        let theme = crate::theme::Theme {
            background: [250; 3],
            red: [160, 35, 55],
            green: [35, 146, 77],
            blue: [24, 62, 133],
            accent: [24, 62, 133],
            magenta: [120, 40, 140],
            ansi,
        };
        let colors = Colors {
            theme: Some(theme),
            light: true,
        };
        assert_eq!(rgb(Some(Color::Yellow), colors), Some([150, 110, 20]));
        assert_eq!(rgb(Some(Color::LightYellow), colors), Some([170, 130, 30]));
        // Where the terminal didn't say, the theme's named colors still apply.
        assert_eq!(rgb(Some(Color::Blue), colors), Some([24, 62, 133]));
    }

    #[test]
    fn small_cells_are_drawn_at_a_multiple_so_retina_text_stays_sharp() {
        // Rex on a Retina display reports 8 by 16 points for 16 by 32 pixels.
        assert_eq!(raster_cell((8, 16)), (16, 32));
        assert_eq!(raster_cell((7, 9)), (21, 27));
        // Cells already given in Retina pixels are drawn as they are.
        assert_eq!(raster_cell((16, 32)), (16, 32));
        assert_eq!(raster_cell((0, 0)), (3, 3));
    }

    #[test]
    fn partial_coverage_is_raised_and_full_and_empty_stay() {
        assert_eq!(COVERAGE[0], 0);
        assert_eq!(COVERAGE[255], 255);
        assert!(COVERAGE.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!(COVERAGE[64] > 64 && COVERAGE[128] > 128);
    }

    #[test]
    fn regular_text_carries_more_ink_than_its_bare_outline() {
        let Some(family) = ["Georgia", "DejaVu Serif", "Liberation Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let lines = layout(
            family,
            "lll",
            &[],
            &[(0, Some(0)), (1, Some(1)), (2, Some(2))],
            0.0..100.0,
            20,
            false,
        );
        let line = &lines[0];
        let run = &line.runs[0];
        let ink = |image: &RgbaImage| image.pixels().map(|p| u32::from(p.0[3])).sum::<u32>();
        let paint = Paint::new(Style::default(), Colors::DARK, [255; 3]);
        let drawn = ink(&line.pixels(100, &[paint; 3]));
        // The same glyphs straight from the rasterizer, with nothing added.
        let mut bare = 0;
        SCALE.with_borrow_mut(|context| {
            let font = swash::FontRef::from_index(run.font.data.as_ref(), run.font.index as usize)
                .unwrap();
            let mut scaler = context.builder(font).size(run.size).build();
            let mut image = swash::scale::image::Image::new();
            for glyph in &run.glyphs {
                image.clear();
                let mut render = Render::new(SOURCES);
                render.format(Format::Alpha);
                render.offset((glyph.x.fract(), -glyph.y.fract()).into());
                assert!(render.render_into(&mut scaler, glyph.id, &mut image));
                bare += image.data.iter().map(|&a| u32::from(a)).sum::<u32>();
            }
        });
        assert!(drawn > bare * 11 / 10, "drawn {drawn} vs bare {bare}");
    }

    #[test]
    fn bold_thickens_every_letter_even_where_the_font_winds_contours_backwards() {
        // Paper Mono's `i` is one where swash's own winding guess thins it.
        let Some(family) = ["Paper Mono", "Georgia", "DejaVu Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
        else {
            return;
        };
        let text = "iljmnoW";
        let sources: Vec<_> = (0..text.len()).map(|n| (n, Some(n))).collect();
        let ink = |bold: bool| {
            let style = if bold {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let spans = [Span {
                bytes: 0..text.len(),
                style,
            }];
            let lines = layout(family, text, &spans, &sources, 0.0..400.0, 32, false);
            let line = &lines[0];
            let paint = Paint::new(Style::default(), Colors::DARK, [255; 3]);
            let pixels = line.pixels(400, &vec![paint; line.clusters.len()]);
            line.clusters
                .iter()
                .map(|cluster| {
                    let (left, right) = (cluster.left.floor() as u32, cluster.right.ceil() as u32);
                    pixels
                        .enumerate_pixels()
                        .filter(|(x, _, _)| (left..right).contains(x))
                        .map(|(_, _, p)| u32::from(p.0[3]))
                        .sum::<u32>()
                })
                .collect::<Vec<_>>()
        };
        let (regular, bold) = (ink(false), ink(true));
        for ((letter, regular), bold) in text.chars().zip(&regular).zip(&bold) {
            assert!(bold > regular, "{letter}: bold {bold} vs regular {regular}");
        }
    }

    fn grid_row(family: &str, text: &str) -> Line {
        let slots: Vec<_> = text
            .char_indices()
            .enumerate()
            .map(|(n, (byte, _))| Slot {
                byte,
                col: 2 + n as u16,
                cells: 1,
                source: Some(n),
            })
            .collect();
        grid(family, text, &[], &slots, 2, (8, 16), 10.0)
    }

    fn serif() -> Option<&'static str> {
        ["Georgia", "DejaVu Serif", "Liberation Serif"]
            .into_iter()
            .find(|family| crate::readerfont::available(family))
    }

    #[test]
    fn a_right_to_left_grid_row_hits_the_character_under_the_pointer() {
        let Some(family) = serif() else { return };
        let line = grid_row(family, "אבג");
        let lefts: Vec<f32> = line.clusters.iter().map(|c| c.left).collect();
        assert_eq!(lefts, [16.0, 24.0, 32.0]);
        assert_eq!(line.offset_at(20.0, true), Some(0));
        assert_eq!(line.offset_at(36.0, true), Some(2));
        for glyph in line.runs.iter().flat_map(|run| &run.glyphs) {
            let cluster = &line.clusters[glyph.cluster];
            assert!(cluster.left <= glyph.x && glyph.x < cluster.right);
        }
    }

    #[test]
    fn a_grid_row_draws_each_character_of_a_ligature_pair_in_its_own_cell() {
        let Some(family) = serif() else { return };
        let line = grid_row(family, "fi");
        let glyphs: Vec<_> = line.runs.iter().flat_map(|run| &run.glyphs).collect();
        assert_eq!(glyphs.len(), 2);
        assert_eq!(glyphs[0].cluster, 0);
        assert_eq!(glyphs[1].cluster, 1);
    }

    #[test]
    fn nearest_hit_left_of_rtl_run_returns_logical_end() {
        let line = Line {
            id: 0,
            bytes: 0..6,
            clusters: vec![
                Cluster {
                    source: Some(2..3),
                    style: Style::default(),
                    left: 20.0,
                    right: 30.0,
                    rtl: true,
                },
                Cluster {
                    source: Some(1..2),
                    style: Style::default(),
                    left: 30.0,
                    right: 40.0,
                    rtl: true,
                },
                Cluster {
                    source: Some(0..1),
                    style: Style::default(),
                    left: 40.0,
                    right: 50.0,
                    rtl: true,
                },
            ],
            left: 20.0,
            runs: Vec::new(),
            height: 16,
        };
        assert_eq!(line.offset_at(5.0, true), Some(3));
        assert_eq!(line.offset_at(5.0, false), None);
        assert_eq!(line.offset_at(25.0, true), Some(2));
        assert_eq!(line.offset_at(55.0, true), Some(0));
    }

    #[test]
    fn offsets_in_finds_narrow_clusters_that_miss_the_cell_center() {
        let line = Line {
            id: 0,
            bytes: 0..1,
            clusters: vec![Cluster {
                source: Some(0..1),
                style: Style::default(),
                left: 0.0,
                right: 4.0,
                rtl: false,
            }],
            left: 0.0,
            runs: Vec::new(),
            height: 16,
        };
        assert_eq!(line.offset_at(5.0, false), None);
        assert_eq!(line.offsets_in(0.0..10.0), vec![0]);
    }
}
