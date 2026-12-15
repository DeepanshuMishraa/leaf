//! The Mermaid diagrams in a plan under review. A JavaScript runtime takes a
//! moment to start, so they're drawn on another thread while the plan is read,
//! and kept by source, so a later round draws only the diagrams that changed.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use crate::mermaid::Diagram;

/// Draws each source, in order; `None` for one that can't be drawn.
pub type Draw = fn(&[String]) -> Vec<Option<Diagram>>;

/// Sources being drawn, and where their drawings arrive, in the same order.
struct Drawing {
    sources: Vec<String>,
    arrive: Receiver<Vec<Option<Diagram>>>,
}

pub struct Diagrams {
    draw: Draw,
    /// Each source drawn so far; `None` for one that can't be.
    drawn: HashMap<String, Option<Diagram>>,
    drawing: Option<Drawing>,
}

impl Diagrams {
    pub fn new(draw: Draw) -> Self {
        Diagrams {
            draw,
            drawn: HashMap::new(),
            drawing: None,
        }
    }

    /// Starts drawing whichever of `sources` aren't drawn yet, unless a
    /// drawing is on its way already; the next call after it lands starts
    /// the rest. Drawings of sources no longer wanted are dropped.
    pub fn want(&mut self, sources: &[String]) {
        self.drawn.retain(|source, _| sources.contains(source));
        if self.drawing.is_some() {
            return;
        }
        let mut missing: Vec<String> = Vec::new();
        for source in sources {
            if !self.drawn.contains_key(source) && !missing.contains(source) {
                missing.push(source.clone());
            }
        }
        if missing.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (draw, asked) = (self.draw, missing.clone());
        std::thread::spawn(move || {
            // An SVG resvg can't read would leave a blank where the source
            // was, so it counts as not drawn.
            let readable = |diagram: &Diagram| {
                diagram
                    .rasterize(
                        1,
                        crate::viewer::FALLBACK_INK,
                        crate::viewer::FALLBACK_PAPER,
                    )
                    .is_some()
            };
            let drawn = draw(&asked)
                .into_iter()
                .map(|diagram| diagram.filter(readable))
                .collect();
            // The plan may have closed by now; then nobody needs the drawings.
            let _ = tx.send(drawn);
        });
        self.drawing = Some(Drawing {
            sources: missing,
            arrive: rx,
        });
    }

    /// Takes in drawings that arrived; `true` when any did.
    pub fn receive(&mut self) -> bool {
        let Some(drawing) = &self.drawing else {
            return false;
        };
        let drawn = match drawing.arrive.try_recv() {
            Ok(drawn) => Some(drawn),
            Err(TryRecvError::Empty) => return false,
            // The drawing thread died: its sources stay as code.
            Err(TryRecvError::Disconnected) => None,
        };
        let sources = self
            .drawing
            .take()
            .expect("a drawing is on its way")
            .sources;
        match drawn {
            Some(drawn) => {
                assert_eq!(drawn.len(), sources.len(), "one drawing per source");
                self.drawn.extend(sources.into_iter().zip(drawn));
            }
            None => self.drawn.extend(sources.into_iter().map(|s| (s, None))),
        }
        true
    }

    /// Whether a drawing is on its way.
    pub fn is_drawing(&self) -> bool {
        self.drawing.is_some()
    }

    /// The drawing of `source`, once it's drawn and if it could be.
    pub fn get(&self, source: &str) -> Option<&Diagram> {
        self.drawn.get(source)?.as_ref()
    }

    /// Waits for the drawing on its way, as a test does in place of the screen's ticks.
    #[cfg(test)]
    pub fn settle(&mut self) {
        let Some(Drawing { sources, arrive }) = self.drawing.take() else {
            return;
        };
        let drawn = arrive
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the drawing arrives");
        self.drawn.extend(sources.into_iter().zip(drawn));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQUARE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"></svg>"#;

    fn squares(sources: &[String]) -> Vec<Option<Diagram>> {
        sources
            .iter()
            .map(|source| (source != "broken").then(|| Diagram::new(SQUARE).expect("has a size")))
            .collect()
    }

    #[test]
    fn sources_are_drawn_once_and_one_that_cannot_be_stays_undrawn() {
        let mut diagrams = Diagrams::new(squares);
        let sources = vec!["graph LR".to_owned(), "broken".to_owned()];
        diagrams.want(&sources);
        diagrams.settle();
        assert_eq!(diagrams.get("graph LR").map(|d| d.size), Some((40, 20)));
        assert!(diagrams.get("broken").is_none());
        // Everything wanted is known, drawn or not, so nothing is drawn again.
        diagrams.want(&sources);
        assert!(diagrams.drawing.is_none());
    }

    #[test]
    fn a_source_no_longer_wanted_is_forgotten() {
        let mut diagrams = Diagrams::new(squares);
        diagrams.want(&["graph LR".to_owned()]);
        diagrams.settle();
        diagrams.want(&["graph TD".to_owned()]);
        diagrams.settle();
        assert!(diagrams.get("graph LR").is_none());
        assert!(diagrams.get("graph TD").is_some());
    }
}
