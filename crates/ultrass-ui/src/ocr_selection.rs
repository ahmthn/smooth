//! Reading order and hit testing shared by preview and full-screen OCR.
use smooth_shapes::{rect, Rect};
use ultrass_imaging::ocr::OcrOutcome;

#[derive(Clone, Debug)]
pub(crate) struct FlatWord {
    pub(crate) line_idx: usize,
    pub(crate) text: String,
    pub(crate) rect: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DragMode {
    None,
    WordRange(usize),
    Marquee,
}

pub(crate) struct OcrSelection {
    pub(crate) full_text: String,
    pub(crate) words: Vec<FlatWord>,
    pub(crate) selected: Vec<bool>,
    pub(crate) drag_mode: DragMode,
    pub(crate) marquee_start: (f32, f32),
    pub(crate) marquee_curr: (f32, f32),
    pub(crate) hovered_word: Option<usize>,
}

pub(crate) fn rect_contains(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}

fn rect_intersects(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

impl OcrSelection {
    pub(crate) fn new(outcome: OcrOutcome, origin: (f32, f32), scale: f32) -> Self {
        let mut words = Vec::new();
        for (line_idx, line) in outcome.lines.into_iter().enumerate() {
            for word in line.words {
                if word.text.is_empty() {
                    continue;
                }
                let r = word.rect;
                words.push(FlatWord {
                    line_idx,
                    text: word.text,
                    rect: rect(
                        origin.0 + scale * r.x,
                        origin.1 + scale * r.y,
                        (scale * r.w).max(1.0),
                        (scale * r.h).max(1.0),
                    ),
                });
            }
        }
        Self {
            full_text: outcome.text,
            selected: vec![false; words.len()],
            words,
            drag_mode: DragMode::None,
            marquee_start: (0.0, 0.0),
            marquee_curr: (0.0, 0.0),
            hovered_word: None,
        }
    }

    pub(crate) fn begin(&mut self, x: f32, y: f32, double: bool) {
        self.drag_mode = DragMode::None;
        if let Some(idx) = self.find_word_at(x, y, 1.0) {
            if double {
                self.select_line(self.words[idx].line_idx);
            } else {
                self.select_range(idx, idx);
                self.drag_mode = DragMode::WordRange(idx);
            }
        } else {
            self.clear_selection();
            self.drag_mode = DragMode::Marquee;
            self.marquee_start = (x, y);
            self.marquee_curr = (x, y);
        }
    }

    pub(crate) fn marquee(&self) -> Option<Rect> {
        let (x, y) = self.marquee_start;
        let (u, v) = self.marquee_curr;
        (self.drag_mode == DragMode::Marquee).then(|| {
            rect(
                x.min(u),
                y.min(v),
                (u - x).abs().max(1.0),
                (v - y).abs().max(1.0),
            )
        })
    }

    pub(crate) fn pointer(&mut self, x: f32, y: f32) {
        self.hovered_word = self.find_word_at(x, y, 1.0);
        match self.drag_mode {
            DragMode::WordRange(anchor) => {
                if let Some(cur) = self.find_nearest_word(x, y) {
                    self.select_range(anchor, cur);
                }
            }
            DragMode::Marquee => {
                self.marquee_curr = (x, y);
                if let Some(mr) = self.marquee() {
                    for (i, wd) in self.words.iter().enumerate() {
                        self.selected[i] = rect_intersects(wd.rect, mr);
                    }
                }
            }
            DragMode::None => {}
        }
    }

    pub(crate) fn copy_content(&self, all: bool) -> String {
        if all || self.selected_count() == 0 {
            self.full_text.clone()
        } else {
            self.selected_text()
        }
    }

    pub(crate) fn selected_count(&self) -> usize {
        self.selected.iter().filter(|&&b| b).count()
    }

    pub(crate) fn selected_text(&self) -> String {
        let mut lines_out: Vec<String> = Vec::new();
        let mut cur_line: Option<usize> = None;
        let mut buf: Vec<&str> = Vec::new();

        for (i, w) in self.words.iter().enumerate() {
            if !self.selected.get(i).copied().unwrap_or(false) {
                continue;
            }
            if cur_line != Some(w.line_idx) {
                if !buf.is_empty() {
                    lines_out.push(buf.join(" "));
                    buf.clear();
                }
                cur_line = Some(w.line_idx);
            }
            buf.push(&w.text);
        }
        if !buf.is_empty() {
            lines_out.push(buf.join(" "));
        }
        lines_out.join("\r\n")
    }

    pub(crate) fn find_word_at(&self, x: f32, y: f32, pad: f32) -> Option<usize> {
        for (i, w) in self.words.iter().enumerate() {
            let expanded = rect(
                w.rect.x - pad,
                w.rect.y - pad,
                w.rect.w + pad * 2.0,
                w.rect.h + pad * 2.0,
            );
            if rect_contains(expanded, x, y) {
                return Some(i);
            }
        }
        None
    }

    pub(crate) fn find_nearest_word(&self, x: f32, y: f32) -> Option<usize> {
        if let Some(hit) = self.find_word_at(x, y, 1.0) {
            return Some(hit);
        }
        let mut best: Option<(usize, f32)> = None;
        for (i, w) in self.words.iter().enumerate() {
            let cx = x.clamp(w.rect.x, w.rect.right());
            let cy = y.clamp(w.rect.y, w.rect.bottom());
            let dx = x - cx;
            let dy = (y - cy) * 2.2; // favor same line vertically
            let d2 = dx * dx + dy * dy;
            if best.is_none_or(|(_, bd)| d2 < bd) {
                best = Some((i, d2));
            }
        }
        best.map(|(i, _)| i)
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selected.fill(false);
    }

    pub(crate) fn select_all(&mut self) {
        self.selected.fill(true);
    }

    pub(crate) fn select_range(&mut self, a: usize, b: usize) {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        for (i, slot) in self.selected.iter_mut().enumerate() {
            *slot = i >= lo && i <= hi;
        }
    }

    pub(crate) fn select_line(&mut self, line_idx: usize) {
        for (i, w) in self.words.iter().enumerate() {
            self.selected[i] = w.line_idx == line_idx;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultrass_imaging::ocr::{OcrBackend, OcrLine, OcrRect, OcrWord};

    fn sample() -> OcrSelection {
        let lines = [["Bir", "iki"], ["üç", "dört"]]
            .iter()
            .enumerate()
            .map(|(i, text)| OcrLine {
                text: text.join(" "),
                rect: OcrRect::default(),
                words: text
                    .iter()
                    .enumerate()
                    .map(|(j, s)| OcrWord {
                        text: s.to_string(),
                        rect: OcrRect {
                            x: j as f32 * 30.,
                            y: i as f32 * 20.,
                            w: 20.,
                            h: 10.,
                        },
                    })
                    .collect(),
            })
            .collect();
        OcrSelection::new(
            OcrOutcome {
                lines,
                text: "Bir iki\r\nüç dört".into(),
                angle: 0.,
                backend: OcrBackend::NativeWinRt,
            },
            (140., 260.),
            1.,
        )
    }

    #[test]
    fn original_pixel_offset_click_and_reverse_drag_preserve_reading_order() {
        let mut s = sample();
        assert_eq!(s.find_word_at(5., 5., 0.), None);
        s.begin(145., 285., false);
        assert_eq!(s.selected_text(), "üç");
        s.pointer(175., 265.);
        assert_eq!(s.selected_text(), "iki\r\nüç");
        assert_eq!(s.copy_content(true), "Bir iki\r\nüç dört");
        assert_eq!(s.copy_content(false), "iki\r\nüç");
    }

    #[test]
    fn marquee_line_and_all_are_independent() {
        let mut s = sample();
        s.begin(165., 296., false);
        s.pointer(141., 261.);
        assert_eq!(s.copy_content(false), "Bir\r\nüç");
        s.begin(178., 282., true);
        assert_eq!(s.drag_mode, DragMode::None);
        assert_eq!(s.selected_text(), "üç dört");
        s.select_all();
        assert_eq!(s.selected_count(), 4);
        s.clear_selection();
        assert_eq!(s.selected_count(), 0);
        assert_eq!(s.copy_content(false), s.full_text);
    }
}
