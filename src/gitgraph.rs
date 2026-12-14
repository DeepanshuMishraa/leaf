//! The commit graph for the history list. Leaf lays out the lanes itself
//! from each commit's parents, rather than parsing `git log --graph`, so
//! it can draw them as smooth curves with Kitty graphics, or as rounded
//! box-drawing lanes in a terminal without them.

use image::{Rgba, RgbaImage};

/// Lanes past this many are still laid out but not drawn.
pub const MAX_LANES: usize = 12;

/// Lane colors for the image, chosen to read on dark and light backgrounds.
const COLORS: [[u8; 3]; 7] = [
    [0x7a, 0xa2, 0xf7],
    [0xbb, 0x9a, 0xf7],
    [0x9e, 0xce, 0x6a],
    [0xe0, 0xaf, 0x68],
    [0x7d, 0xcf, 0xff],
    [0xf7, 0x76, 0x8e],
    [0x73, 0xda, 0xca],
];

/// Lane colors for the text graph, as terminal palette indexes.
pub const INDEXED: [u8; 7] = [12, 13, 10, 11, 14, 9, 6];

/// A line through one row, from the row's top or the commit's dot to its
/// bottom or the dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub color: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    /// The commit's lane.
    pub lane: usize,
    pub color: usize,
    pub merge: bool,
    /// Lanes that end at this commit, from the row's top to its dot.
    pub incoming: Vec<Edge>,
    /// Lanes that pass by this commit, top to bottom.
    pub through: Vec<Edge>,
    /// One per parent, from the dot to the row's bottom.
    pub outgoing: Vec<Edge>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Graph {
    pub rows: Vec<Row>,
    /// How many lanes the widest row uses, capped at `MAX_LANES`.
    pub lanes: usize,
}

impl Graph {
    /// Lays out commits given newest first, each with its parent IDs.
    pub fn layout<'a>(commits: impl IntoIterator<Item = (&'a str, &'a [String])>) -> Self {
        // Each slot holds the commit a lane is waiting for, and its color.
        let mut slots: Vec<Option<(String, usize)>> = Vec::new();
        let mut next_color = 0;
        let mut rows = Vec::new();
        let mut widest = 0;
        let fresh = |slots: &mut Vec<Option<(String, usize)>>| {
            slots.iter().position(Option::is_none).unwrap_or_else(|| {
                slots.push(None);
                slots.len() - 1
            })
        };
        for (oid, parents) in commits {
            let waiting: Vec<usize> = slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.as_ref().is_some_and(|(want, _)| want == oid))
                .map(|(i, _)| i)
                .collect();
            let (lane, color) = match waiting.first() {
                Some(&lane) => (lane, slots[lane].as_ref().map_or(0, |(_, c)| *c)),
                None => {
                    let lane = fresh(&mut slots);
                    next_color += 1;
                    (lane, next_color - 1)
                }
            };
            let mut row = Row {
                lane,
                color,
                merge: parents.len() > 1,
                ..Row::default()
            };
            for &from in &waiting {
                let color = slots[from].as_ref().map_or(color, |(_, c)| *c);
                row.incoming.push(Edge {
                    from,
                    to: lane,
                    color,
                });
                slots[from] = None;
            }
            for (i, slot) in slots.iter().enumerate() {
                if let Some((_, color)) = slot {
                    row.through.push(Edge {
                        from: i,
                        to: i,
                        color: *color,
                    });
                }
            }
            for (n, parent) in parents.iter().enumerate() {
                let existing = slots
                    .iter()
                    .position(|slot| slot.as_ref().is_some_and(|(want, _)| want == parent));
                let (to, edge_color) = match existing {
                    Some(to) => (to, slots[to].as_ref().map_or(color, |(_, c)| *c)),
                    None if n == 0 => {
                        slots[lane] = Some((parent.clone(), color));
                        (lane, color)
                    }
                    None => {
                        let to = fresh(&mut slots);
                        let c = next_color;
                        next_color += 1;
                        slots[to] = Some((parent.clone(), c));
                        (to, c)
                    }
                };
                row.outgoing.push(Edge {
                    from: lane,
                    to,
                    color: edge_color,
                });
            }
            while slots.last().is_some_and(Option::is_none) {
                slots.pop();
            }
            widest = widest.max(slots.len()).max(lane + 1);
            rows.push(row);
        }
        Graph {
            rows,
            lanes: widest.min(MAX_LANES),
        }
    }

    /// One row as box-drawing text, two cells a lane, with each cell's lane
    /// color. Used when the terminal can't draw images.
    pub fn text(&self, index: usize) -> Vec<(char, Option<usize>)> {
        let mut cells = vec![(' ', None); self.lanes * 2];
        let Some(row) = self.rows.get(index) else {
            return cells;
        };
        let put = |cells: &mut Vec<(char, Option<usize>)>, at: usize, ch: char, color| {
            if let Some(cell) = cells.get_mut(at) {
                cell.0 = merge(cell.0, ch);
                cell.1 = Some(color);
            }
        };
        for edge in &row.through {
            put(&mut cells, edge.from * 2, '│', edge.color);
        }
        // Lines that join or leave the dot sideways, then their corners.
        for (edge, side) in row
            .incoming
            .iter()
            .map(|e| (e, e.from))
            .chain(row.outgoing.iter().map(|e| (e, e.to)))
        {
            if side == row.lane {
                continue;
            }
            let (low, high) = (side.min(row.lane) * 2, side.max(row.lane) * 2);
            for x in low + 1..high {
                put(&mut cells, x, '─', edge.color);
            }
            let incoming = row.incoming.contains(edge);
            let corner = match (side > row.lane, incoming) {
                (true, true) => '╯',
                (true, false) => '╮',
                (false, true) => '╰',
                (false, false) => '╭',
            };
            put(&mut cells, side * 2, corner, edge.color);
        }
        let dot = if row.merge { '◉' } else { '●' };
        if let Some(cell) = cells.get_mut(row.lane * 2) {
            *cell = (dot, Some(row.color));
        }
        cells.truncate(MAX_LANES * 2);
        cells
    }

    /// Draws `count` rows starting at `first` into an image of `cols` ×
    /// `count` cells, each `cell` pixels. The background stays see-through.
    pub fn image(&self, first: usize, count: usize, cols: u16, cell: (u16, u16)) -> RgbaImage {
        let (cw, ch) = (f32::from(cell.0.max(1)), f32::from(cell.1.max(1)));
        let width = u32::from(cols) * u32::from(cell.0.max(1));
        let height = count as u32 * u32::from(cell.1.max(1));
        let mut canvas = Canvas {
            image: RgbaImage::new(width.max(1), height.max(1)),
        };
        let spacing = self.spacing(cols, cw);
        let x = |lane: usize| spacing * 0.5 + lane as f32 * spacing + cw * 0.25;
        let stroke = (ch / 12.0).clamp(1.2, 2.6);
        let radius = (spacing * 0.32).min(ch * 0.26).max(2.5);
        for (n, row) in self.rows.iter().enumerate().skip(first).take(count) {
            let top = (n - first) as f32 * ch;
            let mid = top + ch / 2.0;
            let bottom = top + ch;
            for edge in &row.through {
                if edge.from < MAX_LANES {
                    canvas.line(
                        (x(edge.from), top),
                        (x(edge.to), bottom),
                        stroke,
                        edge.color,
                    );
                }
            }
            for edge in &row.incoming {
                canvas.curve((x(edge.from), top), (x(edge.to), mid), stroke, edge.color);
            }
            for edge in &row.outgoing {
                canvas.curve(
                    (x(edge.from), mid),
                    (x(edge.to), bottom),
                    stroke,
                    edge.color,
                );
            }
        }
        for (n, row) in self.rows.iter().enumerate().skip(first).take(count) {
            if row.lane >= MAX_LANES {
                continue;
            }
            let center = (x(row.lane), (n - first) as f32 * ch + ch / 2.0);
            if row.merge {
                canvas.ring(center, radius, stroke, row.color);
            } else {
                canvas.dot(center, radius, row.color);
            }
        }
        canvas.image
    }

    /// Pixels between lanes: about one and a half cells, closer when the
    /// lanes wouldn't fit.
    fn spacing(&self, cols: u16, cw: f32) -> f32 {
        let room = f32::from(cols) * cw - cw * 0.5;
        (cw * 1.6).min(room / self.lanes.max(1) as f32).max(4.0)
    }

    /// Cells the image needs for its lanes.
    pub fn columns(&self) -> u16 {
        ((self.lanes.max(1) as f32 * 1.6).ceil() as u16) + 1
    }
}

/// Box-drawing pieces that meet in one cell.
fn merge(old: char, new: char) -> char {
    match (old, new) {
        (' ', n) => n,
        ('│', '─') | ('─', '│') => '┼',
        ('│', '╯' | '╮') => '┤',
        ('│', '╰' | '╭') => '├',
        ('─', '╯' | '╰') => '┴',
        ('─', '╮' | '╭') => '┬',
        (o, _) => o,
    }
}

struct Canvas {
    image: RgbaImage,
}

impl Canvas {
    /// Paints coverage `alpha` of a lane color over what's there.
    fn blend(&mut self, x: i64, y: i64, alpha: f32, color: usize) {
        if x < 0 || y < 0 || alpha <= 0.0 {
            return;
        }
        let (x, y) = (x as u32, y as u32);
        if x >= self.image.width() || y >= self.image.height() {
            return;
        }
        let [r, g, b] = COLORS[color % COLORS.len()];
        let Rgba([or, og, ob, oa]) = *self.image.get_pixel(x, y);
        let a = alpha.clamp(0.0, 1.0);
        let old = f32::from(oa) / 255.0;
        let out = a + old * (1.0 - a);
        if out <= 0.0 {
            return;
        }
        let mix = |new: u8, old_c: u8| {
            ((f32::from(new) * a + f32::from(old_c) * old * (1.0 - a)) / out).round() as u8
        };
        self.image.put_pixel(
            x,
            y,
            Rgba([
                mix(r, or),
                mix(g, og),
                mix(b, ob),
                (out * 255.0).round() as u8,
            ]),
        );
    }

    /// Antialiased shape from a distance function over a bounding box.
    fn shape(
        &mut self,
        bounds: (f32, f32, f32, f32),
        color: usize,
        distance: impl Fn(f32, f32) -> f32,
    ) {
        let (x0, y0, x1, y1) = bounds;
        for y in (y0.floor() as i64)..=(y1.ceil() as i64) {
            for x in (x0.floor() as i64)..=(x1.ceil() as i64) {
                let d = distance(x as f32 + 0.5, y as f32 + 0.5);
                self.blend(x, y, 0.5 - d, color);
            }
        }
    }

    fn polyline(&mut self, points: &[(f32, f32)], width: f32, color: usize) {
        let half = width / 2.0;
        let pad = half + 1.0;
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &(x, y) in points {
            x0 = x0.min(x - pad);
            y0 = y0.min(y - pad);
            x1 = x1.max(x + pad);
            y1 = y1.max(y + pad);
        }
        let segments: Vec<_> = points.windows(2).map(|w| (w[0], w[1])).collect();
        self.shape((x0, y0, x1, y1), color, |px, py| {
            segments
                .iter()
                .map(|&(a, b)| segment_distance((px, py), a, b))
                .fold(f32::MAX, f32::min)
                - half
        });
    }

    fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: usize) {
        self.polyline(&[a, b], width, color);
    }

    /// A curve that leaves `a` and arrives at `b` going straight down.
    fn curve(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: usize) {
        if (a.0 - b.0).abs() < 0.5 {
            return self.line(a, b, width, color);
        }
        let mid = (a.1 + b.1) / 2.0;
        let (c1, c2) = ((a.0, mid), (b.0, mid));
        let points: Vec<_> = (0..=16)
            .map(|i| {
                let t = i as f32 / 16.0;
                let u = 1.0 - t;
                (
                    u * u * u * a.0
                        + 3.0 * u * u * t * c1.0
                        + 3.0 * u * t * t * c2.0
                        + t * t * t * b.0,
                    u * u * u * a.1
                        + 3.0 * u * u * t * c1.1
                        + 3.0 * u * t * t * c2.1
                        + t * t * t * b.1,
                )
            })
            .collect();
        self.polyline(&points, width, color);
    }

    fn dot(&mut self, c: (f32, f32), r: f32, color: usize) {
        self.shape(
            (c.0 - r - 1.0, c.1 - r - 1.0, c.0 + r + 1.0, c.1 + r + 1.0),
            color,
            |x, y| ((x - c.0).powi(2) + (y - c.1).powi(2)).sqrt() - r,
        );
    }

    fn ring(&mut self, c: (f32, f32), r: f32, width: f32, color: usize) {
        // Clear the line under the ring's hole, so a merge reads as hollow.
        let hole = r - width;
        for y in ((c.1 - hole).floor() as i64)..=((c.1 + hole).ceil() as i64) {
            for x in ((c.0 - hole).floor() as i64)..=((c.0 + hole).ceil() as i64) {
                let d = ((x as f32 + 0.5 - c.0).powi(2) + (y as f32 + 0.5 - c.1).powi(2)).sqrt();
                if d < hole - 0.5 && x >= 0 && y >= 0 {
                    let (ux, uy) = (x as u32, y as u32);
                    if ux < self.image.width() && uy < self.image.height() {
                        self.image.put_pixel(ux, uy, Rgba([0, 0, 0, 0]));
                    }
                }
            }
        }
        self.shape(
            (c.0 - r - 1.0, c.1 - r - 1.0, c.0 + r + 1.0, c.1 + r + 1.0),
            color,
            |x, y| {
                (((x - c.0).powi(2) + (y - c.1).powi(2)).sqrt() - (r - width / 2.0)).abs()
                    - width / 2.0
            },
        );
    }
}

fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0)
    };
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(commits: &[(&str, &[&str])]) -> Graph {
        let owned: Vec<(String, Vec<String>)> = commits
            .iter()
            .map(|(oid, parents)| {
                (
                    (*oid).to_owned(),
                    parents.iter().map(|p| (*p).to_owned()).collect(),
                )
            })
            .collect();
        Graph::layout(owned.iter().map(|(o, p)| (o.as_str(), p.as_slice())))
    }

    #[test]
    fn a_straight_history_stays_in_one_lane() {
        let g = graph(&[("c", &["b"]), ("b", &["a"]), ("a", &[])]);
        assert_eq!(g.lanes, 1);
        assert!(g.rows.iter().all(|row| row.lane == 0));
        assert_eq!(g.text(1).iter().map(|c| c.0).collect::<String>(), "● ");
    }

    #[test]
    fn a_merge_opens_a_lane_that_closes_at_the_fork() {
        // m merges side branch s into main; both come from base.
        let g = graph(&[
            ("m", &["main", "s"]),
            ("main", &["base"]),
            ("s", &["base"]),
            ("base", &[]),
        ]);
        assert_eq!(g.lanes, 2);
        assert!(g.rows[0].merge);
        assert_eq!(g.rows[0].outgoing.len(), 2);
        assert_eq!(g.rows[2].lane, 1);
        // The side lane folds back into the main lane at its own row, so
        // base, their shared parent, has one line coming in.
        assert_eq!(g.rows[2].outgoing[0].to, 0);
        assert_eq!(g.rows[3].incoming.len(), 1);
        assert_eq!(g.text(0).iter().map(|c| c.0).collect::<String>(), "◉─╮ ");
        assert_eq!(g.text(2).iter().map(|c| c.0).collect::<String>(), "├─● ");
        let image = g.image(0, 4, g.columns(), (10, 20));
        assert_eq!(image.dimensions(), (u32::from(g.columns()) * 10, 80));
        assert!(image.pixels().any(|p| p.0[3] == 255));
    }
}
