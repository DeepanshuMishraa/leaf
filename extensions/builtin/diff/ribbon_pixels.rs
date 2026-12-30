//! The pixels of a split diff's ribbons, drawn at the terminal's cell size.
//! `ribbons` decides which images a frame needs and keeps them in the
//! terminal. This module only draws one: a strip of the gap between the
//! panes, or the hairline that continues a ribbon into a pane.

use super::ribbons::{Change, Link};
use crate::difftint::RibbonColors;
use crate::mono::Rgb;
use image::{Rgba, RgbaImage};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Sprite {
    /// `rows` rows of the gap, `cols` wide. The rows of `links` count from
    /// the first one's top, and the image starts `skip` rows below it, so
    /// the same shape anywhere in a diff is the same image.
    Strip {
        cols: u16,
        rows: u16,
        skip: usize,
        links: Vec<Link>,
    },
    /// The hairline across a pane where an insertion or a deletion has no
    /// lines. One pixel wide, stretched over the pane. It hangs from the
    /// top of its row, or with `up` sits on the bottom.
    Rule { edit: Change, up: bool },
}

/// The height of a ribbon's edge at each pixel column, from `left` to
/// `right`. A longer drop gets more room to turn. The edge leaves both
/// sides level, where it meets the line numbers.
fn curve([left, right]: [f64; 2], width: u32, unit: f64) -> impl Fn(u32) -> f64 {
    let delta = right - left;
    let span = (unit * (unit + 1.2 * delta.abs()))
        .sqrt()
        .clamp(1.0, f64::from(width.saturating_sub(2).max(1)));
    let start = (f64::from(width) - span) * 0.5;
    move |x| {
        let t = ((f64::from(x) - start) / span).clamp(0.0, 1.0);
        let a = t * t;
        let b = (1.0 - t) * (1.0 - t);
        left + delta * (a / (a + b))
    }
}

/// An edge's heights at the two sides of a pixel column, the upper first.
struct Edge {
    low: f64,
    high: f64,
}

impl Edge {
    fn new(a: f64, b: f64) -> Self {
        Self {
            low: a.min(b),
            high: a.max(b),
        }
    }

    /// How much of the pixel at row `y` lies above the edge. The sloping
    /// part is a trapezoid; a steep edge also leaves a part fully above.
    fn above(&self, y: f64) -> f64 {
        let a = self.low - y;
        let b = self.high - y;
        if a >= 1.0 {
            return 1.0;
        }
        if b <= 0.0 {
            return 0.0;
        }
        if a >= 0.0 && b <= 1.0 {
            return (a + b) * 0.5;
        }
        let p = a.max(0.0);
        let q = b.min(1.0);
        ((q - p) * (q + p) * 0.5 + (b - 1.0).max(0.0)) / (b - a)
    }
}

/// Fills pixel column `x` between two edges, each pixel by the share of it
/// that lies between them.
fn fill_column(image: &mut RgbaImage, x: u32, top: Edge, bottom: Edge, rgb: Rgb) {
    let [r, g, b] = rgb;
    let first = top.low.floor() as u32;
    let last = bottom.high.ceil() as u32;
    for y in first..image.height().min(last) {
        let coverage = bottom.above(f64::from(y)) - top.above(f64::from(y));
        let alpha = (coverage * 255.0).round() as u8;
        if alpha == 0 {
            continue;
        }
        let px = image.get_pixel_mut(x, y);
        if px[3] == 0 || alpha == 255 {
            *px = Rgba([r, g, b, alpha]);
            continue;
        }
        // Two ribbons that meet in this pixel cover separate parts of it.
        // Add them, so the edge they share shows no seam.
        let old = u32::from(px[3].min(255 - alpha));
        let new = u32::from(alpha);
        let total = old + new;
        for (i, channel) in rgb.into_iter().enumerate() {
            px[i] = ((old * u32::from(px[i]) + new * u32::from(channel) + total / 2) / total) as u8;
        }
        px[3] = total as u8;
    }
}

impl Sprite {
    pub(super) fn render(&self, cell: (u16, u16), colors: RibbonColors) -> RgbaImage {
        let unit = f64::from(cell.1);
        let thickness = (unit / 11.0).round().max(2.0).min(unit);
        match self {
            Self::Rule { edit, up } => {
                let mut rule = RgbaImage::new(1, cell.1.into());
                let top = if *up { unit - thickness } else { 0.0 };
                let bottom = top + thickness;
                fill_column(
                    &mut rule,
                    0,
                    Edge::new(top, top),
                    Edge::new(bottom, bottom),
                    edit.color(colors),
                );
                rule
            }
            Self::Strip {
                cols,
                rows,
                skip,
                links,
            } => {
                let width = u32::from(*cols) * u32::from(cell.0);
                let mut strip = RgbaImage::new(width, u32::from(*rows) * u32::from(cell.1));
                let pixel = |row: usize| (row as f64 - *skip as f64) * unit;
                for link in links {
                    let mut top = link.top.map(pixel);
                    let mut bottom = link.bottom.map(pixel);
                    // The side without lines is as thick as its hairline.
                    if let Some((side, _, up)) = link.rule() {
                        if up {
                            top[side] -= thickness;
                        } else {
                            bottom[side] += thickness;
                        }
                    }
                    let upper = curve(top, width, unit);
                    let lower = curve(bottom, width, unit);
                    for x in 0..width {
                        let top = Edge::new(upper(x), upper(x + 1));
                        let bottom = Edge::new(lower(x), lower(x + 1));
                        fill_column(&mut strip, x, top, bottom, link.edit.color(colors));
                    }
                }
                strip
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::difftint::Palette;
    use crate::scheme::Colors;
    use ratatui::layout::Rect;

    /// A strip and the hairlines of its links, each with the cells it
    /// covers, to compare pixels where they join.
    struct Drawing {
        rect: Rect,
        pane: u16,
        colors: RibbonColors,
        links: Vec<Link>,
    }

    fn colors(light: bool) -> RibbonColors {
        Palette::of(Colors { theme: None, light }).ribbons
    }

    impl Drawing {
        fn render(&self, cell: (u16, u16)) -> Vec<(RgbaImage, Rect)> {
            let strip = Sprite::Strip {
                cols: self.rect.width,
                rows: self.rect.height,
                skip: 0,
                links: self.links.clone(),
            };
            let mut out = vec![(strip.render(cell, self.colors), self.rect)];
            for link in &self.links {
                if let Some((side, row, up)) = link.rule() {
                    let rule = Sprite::Rule {
                        edit: link.edit,
                        up,
                    }
                    .render(cell, self.colors);
                    let mut pane =
                        RgbaImage::new(1, u32::from(self.rect.height) * u32::from(cell.1));
                    image::imageops::replace(
                        &mut pane,
                        &rule,
                        0,
                        (row * usize::from(cell.1)) as i64,
                    );
                    let x = if side == 0 {
                        self.rect.x - self.pane
                    } else {
                        self.rect.right()
                    };
                    out.push((pane, Rect::new(x, self.rect.y, self.pane, self.rect.height)));
                }
            }
            out
        }
    }

    fn picture() -> Drawing {
        Drawing {
            rect: Rect::new(24, 2, 8, 12),
            pane: 22,
            colors: colors(true),
            links: vec![
                Link {
                    edit: Change::Modified,
                    top: [1, 3],
                    bottom: [3, 5],
                },
                Link {
                    edit: Change::Inserted,
                    top: [6, 6],
                    bottom: [6, 8],
                },
                Link {
                    edit: Change::Deleted,
                    top: [8, 9],
                    bottom: [11, 9],
                },
            ],
        }
    }

    #[test]
    fn edits_keep_one_flat_fill_and_bend_only_in_the_center() {
        let images = picture().render((10, 20));
        let image = &images[0].0;
        assert_eq!(image.dimensions(), (80, 240));
        let blue = [0xc2, 0xd8, 0xf3, 255];
        for (x, y) in [(0, 20), (2, 40), (27, 40), (40, 60), (79, 80)] {
            assert_eq!(image.get_pixel(x, y).0, blue);
        }
        assert!(image.pixels().any(|p| (1..255).contains(&p[3])));
        assert!((0..80).all(|x| image.get_pixel(x, 110)[3] == 0));
    }

    #[test]
    fn a_long_drop_turns_across_the_gap_and_joins_both_rows_flush() {
        let mut frame = picture();
        frame.rect.width = 11;
        frame.rect.height = 24;
        frame.links = vec![Link {
            edit: Change::Modified,
            top: [1, 1],
            bottom: [23, 10],
        }];
        let images = frame.render((20, 50));
        let strip = &images[0].0;
        let alpha = |x, y| strip.get_pixel(x, y)[3];
        for (x, y) in [(0, 1150), (219, 500)] {
            assert_eq!(alpha(x, y - 1), 255);
            assert_eq!(alpha(x, y), 0);
        }
        // Half a line from either end, the bend is still in the outer
        // quarter of the available width.
        assert_eq!(alpha(165, 525), 255);
        assert_eq!(alpha(55, 1125), 0);
        for y in 500..1150 {
            assert!((0..219).all(|x| alpha(x, y) >= alpha(x + 1, y)));
        }
    }

    #[test]
    fn steep_edges_cover_each_pixel_in_proportion_to_its_area() {
        let edge = Edge::new(4.0, 0.0);
        let areas = [0.0, 1.0, 2.0, 3.0].map(|y| edge.above(y));
        assert_eq!(areas, [0.875, 0.625, 0.375, 0.125]);
        assert_eq!(Edge::new(0.0, 0.5).above(0.0), 0.25);
    }

    #[test]
    fn a_change_thousands_of_rows_long_keeps_a_sharp_edge() {
        // The rows count from the top of the change, so the far end of a
        // long one is millions of pixels down.
        let strip = Sprite::Strip {
            cols: 8,
            rows: 4,
            skip: 199_998,
            links: vec![Link {
                edit: Change::Inserted,
                top: [0, 0],
                bottom: [0, 200_000],
            }],
        }
        .render((10, 40), colors(true));
        let alpha = |x, y| strip.get_pixel(x, y)[3];
        // Its last two rows are full at the new pane, and nothing is below.
        assert!((0..80).all(|y| alpha(79, y) == 255));
        assert!((80..160).all(|y| (0..80).all(|x| alpha(x, y) == 0)));
        assert_eq!(alpha(0, 40), 0);
        // One antialiased pixel at most separates full from empty.
        for y in 0..80 {
            let soft = (0..80).filter(|&x| (1..255).contains(&alpha(x, y)));
            assert!(soft.count() <= 1, "row {y}");
        }
    }

    #[test]
    fn rules_keep_the_shared_edge_of_an_addition_or_deletion_level() {
        for edit in [Change::Inserted, Change::Deleted] {
            for at_top in [true, false] {
                let empty = usize::from(edit == Change::Deleted);
                let mut link = Link {
                    edit,
                    top: [1, 1],
                    bottom: [2, 2],
                };
                if at_top {
                    link.bottom[empty] = 1;
                } else {
                    link.top[empty] = 2;
                }
                let mut frame = picture();
                frame.links = vec![link];
                for cell in [(14, 35), (28, 70)] {
                    let h = u32::from(cell.1);
                    let (inside, outside) = if at_top {
                        (h, h - 1)
                    } else {
                        (2 * h - 1, 2 * h)
                    };
                    for (image, _) in frame.render(cell) {
                        for x in 0..image.width() {
                            assert_eq!(image.get_pixel(x, outside)[3], 0);
                            assert_eq!(image.get_pixel(x, inside)[3], 255);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_two_hairlines_meet_the_correct_empty_endpoints() {
        let images = picture().render((10, 20));
        assert_eq!(images.len(), 3);
        let (strip, rect) = &images[0];
        assert_eq!(images[1].1.right(), rect.x);
        assert_eq!(images[2].1.x, rect.right());
        for (i, x, y, color) in [(1, 0, 120, [0xbe, 0xe6, 0xbe]), (2, 79, 180, [0xd6; 3])] {
            let rule = &images[i].0;
            for row in y - 3..=y + 3 {
                assert_eq!(rule.get_pixel(0, row), strip.get_pixel(x, row));
            }
            assert_eq!(rule.get_pixel(0, y)[3], 255);
            assert_eq!(rule.get_pixel(0, y + 2)[3], 0);
            assert_eq!(&rule.get_pixel(0, y).0[..3], &color);
        }
    }

    #[test]
    fn the_dark_palette_keeps_all_three_kinds_distinct() {
        let mut frame = picture();
        frame.colors = colors(false);
        let images = frame.render((10, 20));
        let px = |x, y| images[0].0.get_pixel(x, y).0;
        let (blue, green, gray) = (px(0, 40), px(79, 140), px(0, 190));
        assert!(blue[2] > blue[0] && blue[2] > blue[1]);
        assert!(green[1] > green[0] && green[1] > green[2]);
        assert!(gray[0].abs_diff(gray[2]) < 10 && gray[0] < 100);
    }

    #[test]
    fn touching_changes_cover_the_whole_pixel_at_their_shared_edge() {
        let mut frame = picture();
        frame.links = vec![
            Link {
                edit: Change::Inserted,
                top: [1, 1],
                bottom: [1, 4],
            },
            Link {
                edit: Change::Modified,
                top: [1, 4],
                bottom: [5, 8],
            },
        ];
        for light in [true, false] {
            frame.colors = colors(light);
            let strip = frame.render((18, 40)).remove(0).0;
            for y in 40..200 {
                assert!((0..strip.width()).all(|x| strip.get_pixel(x, y)[3] == 255));
            }
        }
    }
}
