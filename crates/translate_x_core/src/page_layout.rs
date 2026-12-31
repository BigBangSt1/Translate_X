//! Groups the positioned characters of a page into text blocks that can be translated one by one
//! and put back where they were. Pure geometry: reading the PDF happens in `layout_ir`.
//!
//! Coordinates are PDF points with the origin at the top-left corner of the displayed page.
//! Anything that is not turned into a block (numbers, formulas, code, rotated text) simply stays
//! in the page background.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }
    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }
    pub fn center_x(&self) -> f32 {
        (self.x0 + self.x1) / 2.0
    }
    fn center_y(&self) -> f32 {
        (self.y0 + self.y1) / 2.0
    }
    fn union(&self, o: &Rect) -> Rect {
        Rect::new(self.x0.min(o.x0), self.y0.min(o.y0), self.x1.max(o.x1), self.y1.max(o.y1))
    }
    /// Length of the shared horizontal extent (negative: distance).
    fn overlap_x(&self, o: &Rect) -> f32 {
        self.x1.min(o.x1) - self.x0.max(o.x0)
    }
    fn overlap_y(&self, o: &Rect) -> f32 {
        self.y1.min(o.y1) - self.y0.max(o.y0)
    }
    fn contains(&self, o: &Rect, slack: f32) -> bool {
        self.x0 <= o.x0 + slack && self.y0 <= o.y0 + slack && self.x1 >= o.x1 - slack && self.y1 >= o.y1 - slack
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontFamily {
    #[default]
    Sans,
    Serif,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct TextStyle {
    pub family: FontFamily,
    pub bold: bool,
    pub italic: bool,
    pub color: [u8; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

/// One character as found on the page, in content order.
#[derive(Debug, Clone, PartialEq)]
pub struct Glyph {
    /// Index of the character in the PDF text page.
    pub index: usize,
    pub ch: char,
    pub rect: Rect,
    pub baseline: f32,
    pub size: f32,
    pub style: TextStyle,
    /// Set in a mathematical font.
    pub math: bool,
    /// Runs left to right on the displayed page. Rotated text is left alone.
    pub upright: bool,
}

/// Line, box or picture on the page: text must not grow across its edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shape {
    pub rect: Rect,
    pub image: bool,
}

impl Shape {
    fn is_vertical_line(&self) -> bool {
        self.rect.width() < 2.5 && self.rect.height() > 6.0
    }
    fn is_horizontal_line(&self) -> bool {
        self.rect.height() < 2.5 && self.rect.width() > 6.0
    }
    fn is_line(&self) -> bool {
        self.is_vertical_line() || self.is_horizontal_line()
    }
}

/// Where a block sits and how it is set. Serialized with the review session.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct BlockGeometry {
    /// Area of the original text.
    pub rect: Rect,
    /// Free area around it that a longer translation may use.
    pub room: Rect,
    pub first_baseline: f32,
    pub size: f32,
    /// Distance between lines, relative to `size`.
    pub line_height: f32,
    pub lines: u32,
    pub align: Align,
    pub style: TextStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub text: String,
    pub geometry: BlockGeometry,
    /// `Glyph::index` of every character it consists of.
    pub glyphs: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageText {
    /// Text to translate, in reading order.
    pub blocks: Vec<Piece>,
    /// Lines that stay as they are.
    pub kept: Vec<Piece>,
}

/// A run of characters on one line without a large gap.
#[derive(Debug, Clone)]
struct Segment {
    glyphs: Vec<(Glyph, bool)>, // (glyph, space before it)
    rect: Rect,
    baseline: f32,
    size: f32,
    /// Follows a bullet, so it always starts a new block.
    after_bullet: bool,
    /// Nothing may continue it (table-of-contents line).
    line_end: bool,
    /// Single symbol with text at some distance: a list bullet, whatever character the font says.
    bullet: bool,
}

const BULLETS: &str = "•◦▪▫●○■□‣⁃➢➤✓✔❖◆◇►▶–-*·";

fn is_private(c: char) -> bool {
    ('\u{e000}'..='\u{f8ff}').contains(&c)
}

fn superscript(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰', '1' => '¹', '2' => '²', '3' => '³', '4' => '⁴',
        '5' => '⁵', '6' => '⁶', '7' => '⁷', '8' => '⁸', '9' => '⁹',
        '+' => '⁺', '-' | '−' | '–' => '⁻', 'n' => 'ⁿ', ',' => ',',
        _ => return None,
    })
}

fn subscript(c: char) -> Option<char> {
    Some(match c {
        '0'..='9' => char::from_u32('₀' as u32 + c as u32 - '0' as u32)?,
        '+' => '₊', '-' | '−' | '–' => '₋', ',' => ',',
        _ => return None,
    })
}

impl Segment {
    fn new(g: &Glyph) -> Self {
        Self {
            rect: g.rect,
            baseline: g.baseline,
            size: g.size,
            glyphs: vec![(g.clone(), false)],
            after_bullet: false,
            line_end: false,
            bullet: false,
        }
    }

    fn from_glyphs(glyphs: Vec<(Glyph, bool)>) -> Option<Self> {
        let mut it = glyphs.into_iter();
        let mut seg = Self::new(&it.next()?.0);
        for (g, space) in it {
            seg.push(&g, space);
        }
        Some(seg)
    }

    fn push(&mut self, g: &Glyph, space: bool) {
        self.rect = self.rect.union(&g.rect);
        if g.size > self.size * 1.1 {
            // What came so far was a superscript or subscript of the line that starts here.
            self.size = g.size;
            self.baseline = g.baseline;
        }
        self.glyphs.push((g.clone(), space));
    }

    /// Whether text with this baseline and size sits on the same line (scripts included).
    fn same_line(&self, baseline: f32, size: f32) -> bool {
        let (big, small) = (self.size.max(size), self.size.min(size));
        let dy = (self.baseline - baseline).abs();
        dy < 0.15 * big || (small < 0.85 * big && dy < 0.6 * big)
    }

    fn text(&self) -> String {
        let mut out = String::new();
        let mut i = 0;
        while i < self.glyphs.len() {
            let shift = self.script_shift(i);
            let mut j = i + 1;
            while shift != 0 && j < self.glyphs.len() && self.script_shift(j) == shift {
                j += 1;
            }
            let run = &self.glyphs[i..j];
            let map = if shift > 0 { superscript } else { subscript };
            let mapped: Option<Vec<char>> = if shift == 0 { None } else { run.iter().map(|(g, _)| map(g.ch)).collect() };
            // Indices without a character of their own: x_i. Raised letters outside of formulas are
            // more likely "1st" or a footnote mark.
            let sign = match (shift, &mapped) {
                (-1, None) => Some('_'),
                (1, None) if run[0].0.math => Some('^'),
                _ => None,
            };
            for (k, (g, space)) in run.iter().enumerate() {
                if *space && !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                if let Some(sign) = sign.filter(|_| k == 0 && out.ends_with(char::is_alphanumeric)) {
                    out.push(sign);
                }
                push_char(&mut out, mapped.as_ref().map_or(g.ch, |m| m[k]));
            }
            i = j;
        }
        out.trim().to_string()
    }

    /// 1: superscript, -1: subscript, 0: on the line.
    fn script_shift(&self, i: usize) -> i32 {
        let g = &self.glyphs[i].0;
        let dy = self.baseline - g.baseline;
        if g.size >= 0.85 * self.size || dy.abs() < 0.08 * self.size {
            0
        } else if dy > 0.0 {
            1
        } else {
            -1
        }
    }

    /// Index of the glyph the `n`-th word starts at.
    fn word_start(&self, n: usize) -> Option<usize> {
        self.glyphs.iter().enumerate().filter(|(i, (_, space))| *i > 0 && *space).map(|(i, _)| i).nth(n.checked_sub(1)?)
    }

    fn first_word_width(&self) -> f32 {
        let end = self.word_start(1).unwrap_or(self.glyphs.len());
        self.glyphs[..end].iter().map(|(g, _)| g.rect.x1).fold(self.rect.x0, f32::max) - self.rect.x0
    }

    /// Splits off everything from glyph `at` on.
    fn split_at(mut self, at: usize) -> (Self, Option<Self>) {
        let tail = self.glyphs.split_off(at);
        let head = Self::from_glyphs(self.glyphs).expect("split keeps at least one glyph");
        (Self { after_bullet: self.after_bullet, ..head }, Self::from_glyphs(tail))
    }
}

/// Letters of the mathematical alphabets (𝑥, 𝛼, 𝟏) as ordinary ones, which every font has.
fn plain_math(c: char) -> char {
    let v = c as u32;
    let plain = match v {
        0x210e => u32::from('h'),
        0x1d400..=0x1d6a3 => {
            let n = (v - 0x1d400) % 52;
            if n < 26 { u32::from('A') + n } else { u32::from('a') + n - 26 }
        }
        0x1d6a8..=0x1d7c9 => match (v - 0x1d6a8) % 58 {
            17 => u32::from('ϴ'),
            25 => u32::from('∇'),
            n @ 0..=24 => u32::from('Α') + n,
            n @ 26..=50 => u32::from('α') + n - 26,
            n => u32::from(['∂', 'ε', 'ϑ', 'ϰ', 'φ', 'ϱ', 'ϖ'][n as usize - 51]),
        },
        0x1d7ce..=0x1d7ff => u32::from('0') + (v - 0x1d7ce) % 10,
        _ => v,
    };
    char::from_u32(plain).unwrap_or(c)
}

fn push_char(out: &mut String, c: char) {
    let c = plain_math(c);
    match c {
        'ﬀ' => out.push_str("ff"),
        'ﬁ' => out.push_str("fi"),
        'ﬂ' => out.push_str("fl"),
        'ﬃ' => out.push_str("ffi"),
        'ﬄ' => out.push_str("ffl"),
        // PDFium reports a hyphen at the end of a broken word as U+0002.
        '\u{2}' | '\u{ad}' => out.push('-'),
        c if c.is_control() => {}
        c => out.push(c),
    }
}

/// A vertical line (or the side of a box) stands between `left` and `right` at this height.
fn separated(shapes: &[Shape], left: f32, right: f32, y0: f32, y1: f32, size: f32) -> bool {
    let mid = (y0 + y1) / 2.0;
    shapes.iter().filter(|s| s.rect.y0 < mid && s.rect.y1 > mid).any(|s| {
        let inside = |x: f32| x > left - 0.5 && x < right + 0.5;
        if s.is_vertical_line() {
            inside(s.rect.center_x())
        } else {
            // Low boxes are highlights behind a word, not table cells.
            s.rect.height() > 1.7 * size && (inside(s.rect.x0) || inside(s.rect.x1))
        }
    })
}

fn build_segments(glyphs: &[Glyph], shapes: &[Shape]) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut cur: Option<Segment> = None;
    let mut pending_space = false;
    for g in glyphs.iter().filter(|g| g.upright) {
        if g.ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        let spaced = std::mem::take(&mut pending_space);
        let mut after_bullet = false;
        if let Some(seg) = &mut cur {
            let last = &seg.glyphs[seg.glyphs.len() - 1].0;
            let size = seg.size.max(g.size);
            let gap = g.rect.x0 - last.rect.x1;
            let on_line = seg.same_line(g.baseline, g.size);
            // PDFium reports a ligature such as "fi" as its letters, each with the box of the
            // whole. Only "ff" repeats a letter, and it is wider than a single "f".
            let same_box = (g.rect.x0 - last.rect.x0).abs() < 0.01 && (g.rect.x1 - last.rect.x1).abs() < 0.01;
            if on_line && same_box && (last.ch != g.ch || (g.ch == 'f' && g.rect.width() > 0.45 * size)) {
                seg.push(g, false);
                continue;
            }
            if on_line && last.ch == g.ch && (g.rect.x0 - last.rect.x0).abs() < 0.1 * size {
                // Printed twice to look bold: one letter, but both copies belong to it.
                let mut copy = g.clone();
                copy.ch = '\u{1}';
                seg.glyphs.push((copy, false));
                continue;
            }
            let space = spaced || gap > 0.22 * size;
            // Symbol fonts often report their bullets as letters such as 'ï', 'n' or 'Ø'.
            let odd = seg.glyphs.len() == 1 && gap > 0.8 * size && !last.ch.is_ascii_digit() && !last.ch.is_ascii_uppercase();
            after_bullet = on_line && (is_lone_bullet(seg) || odd) && space && gap > 0.0 && gap < 5.0 * size;
            seg.bullet = after_bullet;
            let joins = on_line
                && !after_bullet
                && gap > -0.5 * size
                && gap <= size
                && !(gap > 0.15 * size
                    && separated(shapes, last.rect.x1, g.rect.x0, g.rect.y0, g.rect.y1, size));
            if joins {
                seg.push(g, space);
                continue;
            }
        }
        out.extend(cur.take());
        let mut seg = Segment::new(g);
        seg.after_bullet = after_bullet;
        cur = Some(seg);
    }
    out.extend(cur);
    join_out_of_order(&mut out, shapes);
    out.into_iter().flat_map(split_leader).collect()
}

/// Some programs write parts of a line (bold words, for example) out of order.
fn join_out_of_order(segs: &mut Vec<Segment>, shapes: &[Shape]) {
    let mut i = 0;
    while i < segs.len() {
        let mut j = i + 1;
        while j < segs.len() {
            let (a, b) = (&segs[i], &segs[j]);
            let size = a.size.max(b.size);
            let gap = b.rect.x0.max(a.rect.x0) - a.rect.x1.min(b.rect.x1);
            let joins = a.same_line(b.baseline, b.size)
                && !b.after_bullet
                && !a.after_bullet
                && !is_lone_bullet(a)
                && !is_lone_bullet(b)
                && gap > -0.2 * size
                && gap <= 0.35 * size
                && a.rect.overlap_y(&b.rect) > 0.0
                && !separated(shapes, a.rect.x1.min(b.rect.x1), a.rect.x0.max(b.rect.x0), b.rect.y0, b.rect.y1, size);
            if !joins {
                j += 1;
                continue;
            }
            let b = segs.remove(j);
            let a = &mut segs[i];
            let space = gap > 0.22 * size;
            let (mut left, mut right) = if a.rect.x0 <= b.rect.x0 {
                (std::mem::take(&mut a.glyphs), b.glyphs)
            } else {
                (b.glyphs, std::mem::take(&mut a.glyphs))
            };
            right[0].1 |= space;
            left.append(&mut right);
            *a = Segment::from_glyphs(left).expect("joined segments are not empty");
            j = i + 1;
        }
        i += 1;
    }
}

fn is_lone_bullet(s: &Segment) -> bool {
    s.bullet || (s.glyphs.len() == 1 && (BULLETS.contains(s.glyphs[0].0.ch) || is_private(s.glyphs[0].0.ch)))
}

/// "Introduction ........ 5" becomes "Introduction" and "........ 5".
fn split_leader(seg: Segment) -> Vec<Segment> {
    let dots = |i: usize| matches!(seg.glyphs[i].0.ch, '.' | '…' | '·' | '_');
    let start = (1..seg.glyphs.len()).find(|&i| dots(i) && (i..i + 4).all(|k| k < seg.glyphs.len() && dots(k)));
    match start {
        Some(at) => {
            let (mut head, tail) = seg.split_at(at);
            head.line_end = true;
            std::iter::once(head).chain(tail.map(|t| Segment { line_end: true, ..t })).collect()
        }
        None => vec![seg],
    }
}

/// Lines that belong to one paragraph. Each line is one or more segments from left to right.
#[derive(Debug, Clone)]
struct Draft {
    lines: Vec<Vec<Segment>>,
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end_matches(['"', '”', '’', ')', ']']).ends_with(['.', ':', ';', '?', '!'])
}

/// Number of glyphs of a leading "1.", "2.3", "(a)", "iv)" and the like, if the line has more text.
fn number_marker(seg: &Segment) -> Option<usize> {
    let end = seg.word_start(1)?;
    let word: String = seg.glyphs[..end].iter().map(|(g, _)| g.ch).collect();
    let core = word.trim_start_matches(['(', '[']).trim_end_matches([')', ']', '.', ':']);
    let marked = core.len() < word.len();
    let numeric = core.chars().all(|c| c.is_ascii_digit() || c == '.') && core.starts_with(|c: char| c.is_ascii_digit());
    let short = core.len() <= if numeric { 12 } else { 6 } && !core.is_empty();
    let letter = core.len() == 1 && core.chars().all(|c| c.is_ascii_alphabetic());
    let roman = core.len() <= 4 && core.chars().all(|c| "ivxIVX".contains(c));
    let dotted = numeric && core.contains('.');
    // A bare "3" may start a heading ("3   Method") but also continue a sentence ("3 people").
    let apart = seg.glyphs[end].0.rect.x0 - seg.glyphs[end - 1].0.rect.x1 > 0.6 * seg.size;
    (short && ((marked && (numeric || letter || roman)) || dotted || (numeric && apart))).then_some(end)
}

impl Draft {
    fn new(seg: Segment) -> Self {
        Self { lines: vec![vec![seg]] }
    }
    fn last(&self) -> &[Segment] {
        &self.lines[self.lines.len() - 1]
    }
    fn first(&self) -> &Segment {
        &self.lines[0][0]
    }
    fn segments(&self) -> impl Iterator<Item = &Segment> {
        self.lines.iter().flatten()
    }
    fn rect(&self) -> Rect {
        self.segments().map(|s| s.rect).reduce(|a, b| a.union(&b)).unwrap_or_default()
    }
    fn line_rect(line: &[Segment]) -> Rect {
        line.iter().map(|s| s.rect).reduce(|a, b| a.union(&b)).unwrap_or_default()
    }
    fn line_text(line: &[Segment]) -> String {
        line.iter().map(Segment::text).collect::<Vec<_>>().join(" ")
    }
    fn baseline(line: &[Segment]) -> f32 {
        line.iter().max_by(|a, b| a.size.total_cmp(&b.size)).map_or(0.0, |s| s.baseline)
    }
    fn text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            let text = Self::line_text(line);
            if out.is_empty() {
                out = text;
            } else {
                append_dehyphenated(&mut out, &text);
            }
        }
        out
    }
    fn glyphs(&self) -> impl Iterator<Item = &Glyph> {
        self.segments().flat_map(|s| s.glyphs.iter().map(|(g, _)| g))
    }
    fn size(&self) -> f32 {
        dominant(self.glyphs().map(|g| (g.size * 10.0).round() as i32)).map_or(self.first().size, |s| s as f32 / 10.0)
    }
    fn style(&self) -> TextStyle {
        dominant(self.glyphs().map(|g| g.style)).unwrap_or_default()
    }
    /// Median distance between lines in points.
    fn leading(&self) -> Option<f32> {
        let base: Vec<f32> = self.lines.iter().map(|l| Self::baseline(l)).collect();
        let mut d: Vec<f32> = base.windows(2).map(|w| w[1] - w[0]).collect();
        d.sort_by(f32::total_cmp);
        d.get(d.len() / 2).copied()
    }
    /// Left edge of the text without a leading "1." or "(a)".
    fn text_left(&self) -> f32 {
        let s = self.first();
        number_marker(s).map_or(s.rect.x0, |n| s.glyphs[n].0.rect.x0)
    }

    /// How far right a line at the left edge of `seg` could have gone, judging by the lines around
    /// it that start there too and by what stands to its right.
    fn column_right(&self, seg: &Segment, around: &Context) -> f32 {
        let (last, size) = (Self::line_rect(self.last()), seg.size);
        let near = |r: &&Rect| r.y0 < seg.rect.y1 + 15.0 * size && r.y1 > last.y0 - 15.0 * size;
        let widest = around
            .lines
            .iter()
            .filter(near)
            .filter(|r| (r.x0 - seg.rect.x0).abs() < 0.35 * size || (r.x0 - last.x0).abs() < 0.35 * size)
            .map(|r| r.x1)
            .fold(last.x1.max(seg.rect.x1), f32::max);
        let beside = |r: &Rect| {
            [&last, &seg.rect].iter().any(|own| r.x0 > own.x1 - 0.5 && r.overlap_y(own) > 0.3 * size)
        };
        let shapes = around.shapes.iter().map(|s| &s.rect);
        let limit = around.lines.iter().chain(shapes).filter(|r| beside(r)).map(|r| r.x0).fold(f32::MAX, f32::min);
        // The box or cell around it.
        let inside = |s: &&Shape| s.rect.contains(&last, 1.0) && !s.is_line();
        let boxed = around.shapes.iter().filter(inside).map(|s| s.rect.x1).fold(f32::MAX, f32::min);
        widest.min(limit - size).min(boxed)
    }

    /// Whether `seg` is the next line of this paragraph.
    fn continued_by(&self, seg: &Segment, around: &Context) -> bool {
        let (shapes, body_size) = (around.shapes, around.body_size);
        let last = self.last();
        if seg.after_bullet || is_lone_bullet(seg) || last.iter().any(|s| s.line_end || is_lone_bullet(s)) {
            return false;
        }
        let (mine, other) = (self.style(), Draft::new(seg.clone()).style());
        let size = self.size();
        let last_text = Self::line_text(last);
        let seg_text = seg.text();
        let flows = !ends_sentence(&last_text) && seg_text.starts_with(|c: char| c.is_lowercase());

        let last_rect = Self::line_rect(last);
        // The first word of this line would still have fitted on the previous one, so the author
        // ended the paragraph there.
        let first_word = 0.3 * size + seg.first_word_width();
        let ended = |right: f32| last_rect.x1 + first_word < right - 0.3 * size;
        let column_ended = !flows && ended(self.column_right(seg, around));
        // A full line without a full stop goes on, even if the next one is mostly in italics.
        let slanted = TextStyle { italic: other.italic, ..mine } == other;
        let runs_on = slanted && !ends_sentence(&last_text) && last_rect.width() > 15.0 * size && !column_ended;

        if (seg.size - size).abs() > 0.08 * size || (mine != other && !flows && !runs_on) {
            return false;
        }
        let dy = seg.baseline - Self::baseline(last);
        let spacing_ok = match self.leading() {
            // Fractions and other tall formulas push a line down.
            Some(leading) if flows => dy > leading - 0.15 * size && dy < 1.6 * leading,
            Some(leading) => (dy - leading).abs() < 0.15 * size,
            None if flows => dy <= 2.6 * size,
            // Short statements below each other, set apart like paragraphs.
            None if ends_sentence(&last_text) => dy <= 1.45 * size,
            None => dy <= 1.75 * size,
        };
        if dy < 0.8 * size || !spacing_ok {
            return false;
        }
        let (from, to) = (Self::baseline(last) + 0.3 * size, seg.baseline - 0.6 * size);
        let ruled = shapes.iter().filter(|s| !s.image && s.rect.overlap_x(&seg.rect) > 0.0).any(|s| {
            let between = |y: f32| y > from && y < to;
            if s.is_horizontal_line() {
                between(s.rect.center_y())
            } else {
                s.rect.height() > 1.7 * size && (between(s.rect.y0) || between(s.rect.y1))
            }
        });
        if ruled || last_rect.overlap_x(&seg.rect) <= 0.0 {
            return false;
        }

        // A new item of a numbered list.
        if number_marker(seg).is_some() && (ends_sentence(&last_text) || number_marker(self.first()).is_some()) {
            return false;
        }

        // Large headings are often broken by hand.
        let rect = self.rect();
        let broken_early = ended(rect.x1.max(seg.rect.x1));
        let heading = size > 1.2 * body_size && dy < 1.4 * size;

        let on_page_axis = |r: &Rect| (r.center_x() - around.page_width / 2.0).abs() < 0.3 * size && r.x0 > around.left + 1.5 * size;
        let centered = self.lines.iter().all(|l| (Self::line_rect(l).center_x() - seg.rect.center_x()).abs() < 0.4 * size)
            && ((last_rect.x0 - seg.rect.x0).abs() > 0.5 * size || (on_page_axis(&last_rect) && on_page_axis(&seg.rect)));
        if centered {
            // Names, affiliations and dates below a title: one short line each.
            let short = last_rect.width().max(seg.rect.width()) < 0.45 * around.page_width;
            if short && on_page_axis(&seg.rect) && !flows && !heading {
                return false;
            }
            return !broken_early || flows || heading;
        }
        if (broken_early || column_ended) && !heading {
            return false;
        }
        if self.lines.len() > 1 {
            let left = Self::line_rect(&self.lines[1]).x0;
            return (seg.rect.x0 - left).abs() < 0.35 * size;
        }
        let shift = seg.rect.x0 - self.text_left();
        let full = last_rect.x1 >= seg.rect.x1 - 1.5 * size;
        shift.abs() < 0.35 * size
            || (seg.rect.x0 - rect.x0).abs() < 0.35 * size
            || (full && shift > -5.0 * size && shift < 5.0 * size)
    }

    /// Whether `seg` is a further part of the last line of a paragraph (stretched word spacing).
    fn extends_line(&self, seg: &Segment, shapes: &[Shape]) -> bool {
        let (rect, last) = (self.rect(), Self::line_rect(self.last()));
        let size = self.size();
        self.lines.len() > 1
            && self.last()[0].same_line(seg.baseline, seg.size)
            && !is_lone_bullet(seg)
            && seg.rect.x0 >= last.x1 - if seg.rect.x1 > last.x1 + size { 1.5 } else { 0.2 } * size
            && seg.rect.x0 - last.x1 < 2.5 * size
            && seg.rect.x1 <= rect.x1 + 0.5 * size
            && !separated(shapes, last.x1, seg.rect.x0, seg.rect.y0, seg.rect.y1, size)
    }

    fn align(&self) -> Align {
        let rects: Vec<Rect> = self.lines.iter().map(|l| Self::line_rect(l)).collect();
        let size = self.size();
        let spread = |v: &mut dyn Iterator<Item = f32>| {
            let (lo, hi) = v.fold((f32::MAX, f32::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
            hi - lo
        };
        let lefts = spread(&mut rects[1..].iter().map(|r| r.x0));
        let centers = spread(&mut rects.iter().map(|r| r.center_x()));
        let all_lefts = spread(&mut rects.iter().map(|r| r.x0));
        let rights = spread(&mut rects[..rects.len() - 1].iter().map(|r| r.x1));
        if all_lefts > 0.5 * size && centers < 0.4 * size {
            Align::Center
        } else if rects.len() > 2 && rights < 0.15 * size && lefts < 0.35 * size {
            Align::Justify
        } else {
            Align::Left
        }
    }
}

fn dominant<T: std::hash::Hash + Eq + Copy>(items: impl Iterator<Item = T>) -> Option<T> {
    let mut counts: HashMap<T, (usize, usize)> = HashMap::new();
    for (i, item) in items.enumerate() {
        counts.entry(item).or_insert((0, i)).0 += 1;
    }
    // Ties go to the one seen first, so results never depend on hash order.
    counts.into_iter().max_by_key(|(_, (n, first))| (*n, std::cmp::Reverse(*first))).map(|(t, _)| t)
}

/// What the lines of a page are compared with when they are joined to paragraphs.
struct Context<'a> {
    shapes: &'a [Shape],
    /// Every segment of the page.
    lines: Vec<Rect>,
    body_size: f32,
    page_width: f32,
    /// Left edge of the text on the page.
    left: f32,
}

/// Writes an inline fraction as a/(b+1): `line` ends with the numerator, `seg` starts with the
/// denominator below it. Returns `seg` if that is not the case.
fn join_fraction(line: &mut [Segment], mut seg: Segment) -> Option<Segment> {
    let Some(top) = line.last_mut() else { return Some(seg) };
    let above = (0..top.glyphs.len()).rev().take_while(|&i| top.script_shift(i) > 0).count();
    let below = (0..seg.glyphs.len()).take_while(|&i| seg.script_shift(i) < 0).count();
    if above == 0 || below == 0 || seg.rect.x0 > top.rect.x1 {
        return Some(seg);
    }
    // The added signs stand on the line and repeat the index of a neighbour, so nothing else changes.
    let sign = |near: &Glyph, ch: char, baseline: f32| (Glyph { ch, baseline, ..near.clone() }, false);
    let start = top.glyphs.len() - above;
    if above > 1 {
        let space = std::mem::take(&mut top.glyphs[start].1);
        let (open, close) = (top.glyphs[start].0.clone(), top.glyphs[top.glyphs.len() - 1].0.clone());
        top.glyphs.insert(start, (sign(&open, '(', top.baseline).0, space));
        top.glyphs.push(sign(&close, ')', top.baseline));
    }
    if below > 1 {
        let close = seg.glyphs[below - 1].0.clone();
        seg.glyphs.insert(below, sign(&close, ')', seg.baseline));
        let open = seg.glyphs[0].0.clone();
        seg.glyphs.insert(0, sign(&open, '(', seg.baseline));
    }
    let first = seg.glyphs[0].0.clone();
    seg.glyphs.insert(0, sign(&first, '/', seg.baseline));
    top.rect = top.rect.union(&seg.rect);
    top.glyphs.append(&mut seg.glyphs);
    None
}

fn build_drafts(segments: Vec<Segment>, shapes: &[Shape], body_size: f32, page_width: f32) -> Vec<Draft> {
    let lines: Vec<Rect> = segments.iter().map(|s| s.rect).collect();
    let left = lines.iter().map(|r| r.x0).fold(f32::MAX, f32::min);
    let around = Context { shapes, lines, body_size, page_width, left };
    let mut drafts: Vec<Draft> = Vec::new();
    for seg in segments {
        let count = drafts.len();
        // Parts of an inline fraction may come between two parts of a line.
        let host = drafts[count.saturating_sub(4)..].iter_mut().rev().find(|d| d.extends_line(&seg, shapes));
        if let Some(host) = host {
            let line = host.lines.last_mut().expect("draft has lines");
            if let Some(seg) = join_fraction(line, seg) {
                line.push(seg);
            }
            continue;
        }
        let target = (count.saturating_sub(4)..count).rev().find(|&i| {
            let d = &drafts[i];
            // Files written line by line across columns: only join long lines, since short ones
            // are more likely the cells of a table column.
            let prose = |r: Rect| r.width() > 15.0 * seg.size;
            (i + 1 == count || (prose(d.rect()) && prose(seg.rect))) && d.continued_by(&seg, &around)
        });
        match target {
            Some(i) => drafts[i].lines.push(vec![seg]),
            None => drafts.push(Draft::new(seg)),
        }
    }
    drafts
}

/// Has words a translator should look at (as opposed to numbers, formulas, code, addresses).
fn is_translatable(draft: &Draft, code_stays: bool) -> bool {
    let text = draft.text();
    let total = draft.glyphs().count().max(1);
    let share = |n: usize| n as f32 / total as f32;
    let is_bad = |g: &&Glyph| g.ch == '\u{fffd}' || is_private(g.ch);
    let mut words = text.split_whitespace().peekable();
    let single = text.split_whitespace().count() == 1;
    let address = single && (text.contains("://") || text.starts_with("www.") || text.contains('@'));
    words.any(|w| w.split(|c: char| !c.is_alphabetic()).any(|part| part.chars().count() >= 2))
        && !address
        && share(draft.glyphs().filter(|g| g.math).count()) <= 0.5
        && share(draft.glyphs().filter(is_bad).count()) <= 0.2
        && !(code_stays && draft.style().family == FontFamily::Mono)
}

/// Pieces of a formula or a stray number inside a paragraph would collide with the re-wrapped
/// translation, so they become part of its text.
fn absorb_strays(blocks: &mut [Draft], kept: Vec<Draft>) -> Vec<Draft> {
    let mut rest = Vec::new();
    for draft in kept {
        let r = draft.rect();
        let host = blocks.iter_mut().find(|b| {
            let area = b.rect();
            b.lines.len() > 1
                && r.center_x() > area.x0
                && r.center_x() < area.x1
                && r.center_y() > area.y0
                && r.center_y() < area.y1
                && r.width() < area.width()
        });
        let Some(host) = host else {
            rest.push(draft);
            continue;
        };
        for seg in draft.lines.into_iter().flatten() {
            let line = host
                .lines
                .iter_mut()
                .min_by(|a, b| {
                    let dist = |l: &[Segment]| (Draft::line_rect(l).center_y() - seg.rect.center_y()).abs();
                    dist(a).total_cmp(&dist(b))
                })
                .expect("draft has lines");
            insert_into_line(line, seg);
        }
    }
    rest
}

fn insert_into_line(line: &mut Vec<Segment>, seg: Segment) {
    let x = seg.rect.center_x();
    // Inside an existing segment: cut that one at the gap.
    if let Some(i) = line.iter().position(|s| s.rect.x0 < x && s.rect.x1 > x) {
        let cut = line[i].glyphs.iter().position(|(g, _)| g.rect.center_x() > x);
        if let Some(at) = cut.filter(|&at| at > 0) {
            let host = line.remove(i);
            let (head, tail) = host.split_at(at);
            line.insert(i, head);
            line.insert(i + 1, seg);
            if let Some(tail) = tail {
                line.insert(i + 2, tail);
            }
            return;
        }
    }
    let at = line.iter().position(|s| s.rect.x0 > x).unwrap_or(line.len());
    line.insert(at, seg);
}

/// Takes "1." off the front if the text next to it has its own left edge.
fn split_number(draft: &mut Draft) -> Option<Draft> {
    let at = number_marker(draft.first())?;
    let left = draft.first().glyphs[at].0.rect.x0;
    if draft.lines.len() > 1 && (Draft::line_rect(&draft.lines[1]).x0 - left).abs() > 0.5 * draft.size() {
        return None;
    }
    let (marker, tail) = draft.lines[0][0].clone().split_at(at);
    draft.lines[0][0] = tail?;
    Some(Draft::new(marker))
}

/// Groups the characters of one page. `page` is its size in points.
pub fn layout_page(glyphs: &[Glyph], shapes: &[Shape], page: (f32, f32)) -> PageText {
    let visible: Vec<&Glyph> = glyphs.iter().filter(|g| g.upright && !g.ch.is_whitespace()).collect();
    let body_size = dominant(visible.iter().map(|g| (g.size * 10.0).round() as i32)).unwrap_or(100) as f32 / 10.0;
    let mono = visible.iter().filter(|g| g.style.family == FontFamily::Mono).count();
    // In a document typed in Courier, monospace does not mean code.
    let code_stays = mono * 10 < visible.len() * 9;

    let segments = build_segments(glyphs, shapes);
    let (mut blocks, kept): (Vec<Draft>, Vec<Draft>) = build_drafts(segments, shapes, body_size, page.0)
        .into_iter()
        .partition(|d| is_translatable(d, code_stays));
    let mut kept = absorb_strays(&mut blocks, kept);
    for block in &mut blocks {
        kept.extend(split_number(block));
    }

    let block_rects: Vec<Rect> = blocks.iter().map(Draft::rect).collect();
    let mut texts = block_rects.clone();
    texts.extend(kept.iter().flat_map(|d| d.segments().map(|s| s.rect)));
    let columns: Vec<Rect> = blocks.iter().filter(|b| b.lines.len() > 1).map(Draft::rect).collect();
    let around = Surroundings { shapes, texts: &texts, columns: &columns, page };
    PageText {
        blocks: blocks.iter().map(|b| around.finish(b)).collect(),
        // Drawn exactly like the original if at all, so line by line.
        kept: kept
            .iter()
            .flat_map(|d| d.segments().map(|s| around.finish(&Draft::new(s.clone()))).collect::<Vec<_>>())
            .collect(),
    }
}

struct Surroundings<'a> {
    shapes: &'a [Shape],
    texts: &'a [Rect],
    columns: &'a [Rect],
    page: (f32, f32),
}

impl Surroundings<'_> {
    fn finish(&self, d: &Draft) -> Piece {
        let rect = d.rect();
        let size = d.size();
        let lines = d.lines.len() as u32;
        let (cell_left, cell_right) = self.cell(&rect, size);
        let align = if lines > 1 { d.align() } else { self.single_line_align(&rect, size, cell_left, cell_right) };
        let geometry = BlockGeometry {
            rect,
            room: self.room(&rect, size, lines),
            first_baseline: Draft::baseline(&d.lines[0]),
            size,
            line_height: d.leading().map_or(1.2, |l| (l / size).clamp(1.0, 3.0)),
            lines,
            align,
            style: d.style(),
        };
        Piece {
            text: d.text(),
            geometry,
            glyphs: d.glyphs().map(|g| g.index).collect(),
        }
    }

    /// Inner edges of the table cell or box around a text, where there are any.
    fn cell(&self, r: &Rect, size: f32) -> (Option<f32>, Option<f32>) {
        let mid = r.center_y();
        let mut left: Option<f32> = None;
        let mut right: Option<f32> = None;
        for s in self.shapes.iter().filter(|s| s.rect.y0 < mid && s.rect.y1 > mid && s.rect.height() > 1.25 * size) {
            for x in [s.rect.x0, s.rect.x1] {
                if x <= r.x0 + 0.5 {
                    left = Some(left.map_or(x, |l| l.max(x)));
                } else if x >= r.x1 - 0.5 {
                    right = Some(right.map_or(x, |l| l.min(x)));
                }
            }
        }
        (left, right)
    }

    fn single_line_align(&self, r: &Rect, size: f32, left: Option<f32>, right: Option<f32>) -> Align {
        let centered_in = |x0: f32, x1: f32| {
            (r.center_x() - (x0 + x1) / 2.0).abs() < 1.5 && r.x0 - x0 > 0.8 * size
        };
        if let (Some(l), Some(rr)) = (left, right) {
            let (gap_left, gap_right) = (r.x0 - l, rr - r.x1);
            return if centered_in(l, rr) {
                Align::Center
            } else if gap_right < 0.9 * size && gap_left > 3.0 * gap_right.max(1.0) {
                Align::Right
            } else {
                Align::Left
            };
        }
        // Lines in the middle by chance usually share their left edge with others.
        let same_left = |t: &&Rect| (t.x0 - r.x0).abs() < 1.0 && (t.center_x() - r.center_x()).abs() > 1.0;
        if r.width() > 6.0 * size && self.texts.iter().any(|t| same_left(&t)) {
            return Align::Left;
        }
        let in_column = self.columns.iter().any(|c| c.x0 <= r.x0 && c.x1 >= r.x1 && centered_in(c.x0, c.x1) && r.x0 - c.x0 > 1.5 * size);
        let margin = self.texts.iter().map(|t| t.x0).fold(f32::MAX, f32::min);
        if in_column || (centered_in(0.0, self.page.0) && r.x0 - margin > 1.5 * size) {
            return Align::Center;
        }
        let content_right = self.texts.iter().map(|t| t.x1).fold(0.0, f32::max);
        if (content_right - r.x1).abs() < 1.0 && r.x0 > self.page.0 / 2.0 && r.width() < 0.3 * self.page.0 {
            Align::Right
        } else {
            Align::Left
        }
    }

    fn room(&self, r: &Rect, size: f32, lines: u32) -> Rect {
        let content = self.texts.iter().copied().reduce(|a, b| a.union(&b)).unwrap_or(*r);
        let mut room = Rect::new(content.x0.min(r.x0), r.y0, content.x1.max(r.x1), content.y1.max(r.y1));
        // Boxes around the text limit it from the inside, everything else from the outside.
        let around = |s: &&Shape| s.rect.contains(r, 1.0) && s.rect.height() > 1.25 * size;
        for s in self.shapes.iter().filter(|s| !s.is_line()).filter(around) {
            room.x0 = room.x0.max(s.rect.x0 + 2.0);
            room.x1 = room.x1.min(s.rect.x1 - 2.0);
            room.y1 = room.y1.min(s.rect.y1 - 1.0);
        }
        let obstacles = || {
            let shapes = self.shapes.iter().filter(|s| !s.rect.contains(r, 1.0)).map(|s| (s.rect, 2.0));
            shapes.chain(self.texts.iter().filter(|t| *t != r).map(|t| (*t, 0.6 * size)))
        };
        let core = Rect::new(r.x0, r.y0 + 0.2 * r.height(), r.x1, r.y1 - 0.2 * r.height());
        for (o, gap) in obstacles().filter(|(o, _)| o.overlap_y(&core) > 0.0) {
            if o.x0 >= r.x1 - 1.0 {
                room.x1 = room.x1.min(o.x0 - gap);
            } else if o.x1 <= r.x0 + 1.0 {
                room.x0 = room.x0.max(o.x1 + gap);
            }
        }
        room.x0 = room.x0.min(r.x0);
        room.x1 = room.x1.max(r.x1);
        // Short texts may become wider, so whatever lies below that wider area counts as well.
        let span = if lines > 2 { *r } else { room };
        for (o, _) in obstacles().filter(|(o, _)| o.overlap_x(&span) > 1.0) {
            if o.y0 > r.y1 - 0.35 * size {
                room.y1 = room.y1.min(o.y0 - 0.15 * size);
            }
        }
        room.y1 = room.y1.max(r.y1);
        room
    }
}

pub(crate) fn append_dehyphenated(target: &mut String, next: &str) {
    let before = target.chars().nth_back(1);
    if target.ends_with('-')
        && before.is_some_and(char::is_alphabetic)
        && next.chars().next().is_some_and(char::is_lowercase)
    {
        target.pop();
    } else {
        target.push(' ');
    }
    target.push_str(next);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const PAGE: (f32, f32) = (595.0, 842.0);

    /// Test page builder: every character is half as wide as the font size.
    #[derive(Default)]
    pub(crate) struct Page {
        pub glyphs: Vec<Glyph>,
        pub shapes: Vec<Shape>,
    }

    impl Page {
        fn styled(&mut self, x: f32, baseline: f32, size: f32, text: &str, style: TextStyle) -> &mut Self {
            for (i, ch) in text.chars().enumerate() {
                let x0 = x + i as f32 * size * 0.5;
                self.glyphs.push(Glyph {
                    index: self.glyphs.len(),
                    ch,
                    rect: Rect::new(x0, baseline - size * 0.9, x0 + size * 0.5, baseline + size * 0.2),
                    baseline,
                    size,
                    style,
                    math: false,
                    upright: true,
                });
            }
            self
        }
        fn text(&mut self, x: f32, baseline: f32, text: &str) -> &mut Self {
            self.styled(x, baseline, 10.0, text, TextStyle::default())
        }
        /// A ligature the way PDFium reports it: its letters, each with the box of the whole.
        fn ligature(&mut self, x: f32, width: f32, baseline: f32, letters: &str) -> &mut Self {
            for ch in letters.chars() {
                self.glyphs.push(Glyph {
                    index: self.glyphs.len(),
                    ch,
                    rect: Rect::new(x, baseline - 9.0, x + width, baseline + 2.0),
                    baseline,
                    size: 10.0,
                    style: TextStyle::default(),
                    math: false,
                    upright: true,
                });
            }
            self
        }
        fn shape(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) -> &mut Self {
            self.shapes.push(Shape { rect: Rect::new(x0, y0, x1, y1), image: false });
            self
        }
        fn layout(&self) -> PageText {
            layout_page(&self.glyphs, &self.shapes, PAGE)
        }
        fn blocks(&self) -> Vec<String> {
            self.layout().blocks.into_iter().map(|b| b.text).collect()
        }
        fn kept(&self) -> Vec<String> {
            self.layout().kept.into_iter().map(|b| b.text).collect()
        }
    }

    #[test]
    fn the_letters_of_a_ligature_stay_in_their_word() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "We used the de")
            .ligature(120.0, 5.6, 100.0, "fi")
            .text(125.6, 100.0, "nition to o")
            .ligature(180.6, 5.8, 100.0, "ff")
            .text(186.4, 100.0, "er an o")
            .ligature(221.4, 8.3, 100.0, "ffi")
            .text(229.7, 100.0, "ce");
        assert_eq!(p.blocks(), ["We used the definition to offer an office"]);
    }

    #[test]
    fn two_columns_with_the_same_baselines_stay_apart() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "The left column has one long line of text")
            .text(50.0, 112.0, "and it continues on the next line here ok")
            .text(310.0, 100.0, "The right column is a different paragraph")
            .text(310.0, 112.0, "with a second line that belongs to it too");
        assert_eq!(
            p.blocks(),
            [
                "The left column has one long line of text and it continues on the next line here ok",
                "The right column is a different paragraph with a second line that belongs to it too",
            ]
        );
    }

    #[test]
    fn columns_written_line_by_line_are_still_joined_per_column() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "The left column has one long line of text")
            .text(310.0, 100.0, "The right column is a different paragraph")
            .text(50.0, 112.0, "and it continues on the next line here ok")
            .text(310.0, 112.0, "with a second line that belongs to it too");
        assert_eq!(p.blocks().len(), 2);
    }

    #[test]
    fn a_short_line_ends_the_paragraph_and_words_are_dehyphenated() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "This paragraph contains a hyphen-")
            .text(50.0, 112.0, "ated word and stops.")
            .text(50.0, 124.0, "Another paragraph begins on this l");
        assert_eq!(
            p.blocks(),
            ["This paragraph contains a hyphenated word and stops.", "Another paragraph begins on this l"]
        );
    }

    #[test]
    fn table_cells_are_separate_blocks_and_numbers_stay() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "Method").text(150.0, 100.0, "Quality score")
            .text(50.0, 113.0, "Text only").text(150.0, 113.0, "31.2")
            .text(50.0, 126.0, "Position aware").text(150.0, 126.0, "35.8");
        assert_eq!(p.blocks(), ["Method", "Quality score", "Text only", "Position aware"]);
        assert_eq!(p.kept(), ["31.2", "35.8"]);
    }

    #[test]
    fn a_ruled_line_splits_cells_that_are_close_together() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "Name").text(76.0, 100.0, "Value").shape(72.5, 88.0, 73.0, 105.0);
        assert_eq!(p.blocks(), ["Name", "Value"]);
        p.shapes.clear();
        assert_eq!(p.blocks(), ["Name Value"]);
    }

    #[test]
    fn cell_text_may_grow_only_to_the_cell_border() {
        let mut p = Page::default();
        p.text(54.0, 100.0, "Name").text(154.0, 100.0, "Value");
        p.shape(50.0, 88.0, 150.0, 106.0).shape(150.0, 88.0, 250.0, 106.0);
        let room = p.layout().blocks[0].geometry.room;
        assert!(room.x1 <= 150.0 && room.x1 > 140.0, "{room:?}");
        assert!(room.y1 <= 106.0, "{room:?}");
    }

    #[test]
    fn text_does_not_grow_into_a_picture_below() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "Figure caption").text(50.0, 700.0, "Last line of the page");
        p.shapes.push(Shape { rect: Rect::new(50.0, 130.0, 300.0, 400.0), image: true });
        let room = p.layout().blocks[0].geometry.room;
        assert!(room.y1 > 110.0 && room.y1 < 130.0, "{room:?}");
    }

    #[test]
    fn centered_cell_heading_is_recognised() {
        let mut p = Page::default();
        p.text(85.0, 100.0, "Header").text(54.0, 120.0, "Left cell");
        p.shape(50.0, 88.0, 150.0, 106.0).shape(50.0, 106.0, 150.0, 126.0);
        let aligns: Vec<Align> = p.layout().blocks.iter().map(|b| b.geometry.align).collect();
        assert_eq!(aligns, [Align::Center, Align::Left]);
    }

    #[test]
    fn heading_is_not_glued_to_the_paragraph_below() {
        let mut p = Page::default();
        let bold = TextStyle { bold: true, ..Default::default() };
        p.styled(50.0, 100.0, 10.0, "Results of the first experiment", bold)
            .text(50.0, 112.0, "We ran the first experiment again");
        let layout = p.layout();
        assert_eq!(layout.blocks.len(), 2);
        assert!(layout.blocks[0].geometry.style.bold && !layout.blocks[1].geometry.style.bold);
    }

    #[test]
    fn bullets_and_numbers_keep_their_place() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "•").text(62.0, 100.0, "First point of the list is long")
            .text(62.0, 112.0, "enough to need another line now")
            .text(50.0, 130.0, "•").text(62.0, 130.0, "Second point")
            .text(50.0, 160.0, "1. Numbered heading");
        let layout = p.layout();
        let blocks: Vec<&str> = layout.blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(
            blocks,
            ["First point of the list is long enough to need another line now", "Second point", "Numbered heading"]
        );
        assert_eq!(p.kept(), ["•", "•", "1."]);
        assert_eq!(layout.blocks[2].geometry.rect.x0, 65.0);
    }

    #[test]
    fn contents_lines_do_not_merge_and_keep_their_page_number() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "Introduction............ 5").text(50.0, 112.0, "Related work............ 9");
        assert_eq!(p.blocks(), ["Introduction", "Related work"]);
        assert_eq!(p.kept(), ["............ 5", "............ 9"]);
    }

    #[test]
    fn superscripts_and_ligatures_become_plain_unicode() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "An eﬃcient area in m")
            .styled(150.0, 96.0, 6.0, "2", TextStyle::default())
            .text(156.0, 100.0, "and more");
        assert_eq!(p.blocks(), ["An efficient area in m² and more"]);
    }

    #[test]
    fn formulas_code_and_rotated_text_stay_in_the_background() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "Ordinary words are translated as usual");
        p.styled(50.0, 150.0, 10.0, "print(hello)", TextStyle { family: FontFamily::Mono, ..Default::default() });
        let from = p.glyphs.len();
        p.text(50.0, 200.0, "loss = max(xy, zz)");
        p.glyphs[from..].iter_mut().for_each(|g| g.math = true);
        let from = p.glyphs.len();
        p.text(50.0, 250.0, "sideways label");
        p.glyphs[from..].iter_mut().for_each(|g| g.upright = false);
        assert_eq!(p.blocks(), ["Ordinary words are translated as usual"]);
    }

    #[test]
    fn stray_formula_parts_inside_a_paragraph_join_its_text() {
        let mut p = Page::default();
        // The gap in the last line holds a number that the file writes at the very end.
        p.text(50.0, 100.0, "and the result did not change from one to")
            .text(50.0, 112.0, "the next one at all in any of the runs we")
            .text(50.0, 124.0, "had made in").text(129.0, 124.0, "seconds or less")
            .text(112.0, 124.0, "42");
        let text = p.blocks().join(" | ");
        assert!(text.ends_with("we had made in 42 seconds or less"), "{text}");
        assert!(p.kept().is_empty(), "{:?}", p.kept());
    }

    #[test]
    fn bold_letters_printed_twice_are_read_once_but_hidden_twice() {
        let mut p = Page::default();
        for (i, ch) in "Bold".chars().enumerate() {
            for shift in [0.0, 0.3] {
                p.text(50.0 + i as f32 * 5.0 + shift, 100.0, &ch.to_string());
            }
        }
        let layout = p.layout();
        assert_eq!(layout.blocks[0].text, "Bold");
        assert_eq!(layout.blocks[0].glyphs.len(), 8);
    }

    #[test]
    fn bullets_from_symbol_fonts_separate_the_items() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "ï").text(72.0, 100.0, "Only the parts that are not blank are read back.")
            .text(50.0, 112.0, "ï").text(72.0, 112.0, "Free licenses are available.")
            .text(50.0, 124.0, "ï").text(72.0, 124.0, ".hex and .bin support");
        assert_eq!(
            p.blocks(),
            ["Only the parts that are not blank are read back.", "Free licenses are available.", ".hex and .bin support"]
        );
        assert_eq!(p.kept(), ["ï", "ï", "ï"]);
    }

    #[test]
    fn short_statements_below_each_other_are_separate() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "Lines that start with a semicolon will be ignored when the file is loaded")
            .text(50.0, 112.0, "later.")
            .text(50.0, 128.0, "Columns are separated with blanks.")
            .text(50.0, 140.0, "One message or warning on a line.")
            .text(50.0, 152.0, "Supported protocols are listed.");
        assert_eq!(p.blocks().len(), 4, "{:?}", p.blocks());
    }

    #[test]
    fn a_wrapped_cell_is_not_measured_by_the_text_around_the_table() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "A long line of ordinary text stands above the table and is much wider.")
            .text(50.0, 130.0, "Position Aware").text(50.0, 142.0, "Systems Only").text(140.0, 130.0, "35.8");
        assert_eq!(p.blocks()[1..], ["Position Aware Systems Only"]);
    }

    #[test]
    fn a_full_line_goes_on_in_italics() {
        let mut p = Page::default();
        let italic = TextStyle { italic: true, ..Default::default() };
        p.text(50.0, 100.0, "Support for most external chips, please refer to")
            .styled(50.0, 112.0, 10.0, "Target systems on page 75", italic);
        assert_eq!(p.blocks().len(), 1, "{:?}", p.blocks());
    }

    #[test]
    fn an_inline_fraction_does_not_break_the_paragraph() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "Let us look at the sum of both values and at")
            .text(50.0, 112.0, "the time it takes; the ratio")
            .styled(195.0, 108.0, 7.0, "a", TextStyle::default())
            .styled(193.0, 117.0, 7.0, "b", TextStyle::default())
            .text(203.0, 112.0, "of both is low")
            .text(50.0, 126.0, "enough for us");
        let blocks = p.blocks();
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        assert!(blocks[0].ends_with("of both is low enough for us"), "{blocks:?}");
    }

    #[test]
    fn inline_fractions_and_indices_stay_readable() {
        let mut p = Page::default();
        let math = |p: &mut Page, x: f32, baseline: f32, size: f32, text: &str| {
            let from = p.glyphs.len();
            p.styled(x, baseline, size, text, TextStyle::default());
            p.glyphs[from..].iter_mut().for_each(|g| g.math = true);
        };
        p.text(50.0, 100.0, "We look at the sum of all the values that we");
        p.text(50.0, 112.0, "have for");
        math(&mut p, 95.0, 112.0, 10.0, "𝑥");
        math(&mut p, 100.0, 114.0, 6.0, "𝑖");
        p.text(108.0, 112.0, "and");
        math(&mut p, 132.0, 108.0, 6.0, "𝑎");
        math(&mut p, 129.0, 117.0, 6.0, "𝑏+1");
        p.text(143.0, 112.0, "in the first run");
        assert_eq!(p.blocks(), ["We look at the sum of all the values that we have for x_i and a/(b+1) in the first run"]);
    }

    #[test]
    fn math_letters_become_plain() {
        assert_eq!("𝑥𝐀𝑧𝛼𝝎𝟏𝟿ℎ∑".chars().map(plain_math).collect::<String>(), "xAzαω19h∑");
    }

    #[test]
    fn centered_names_below_a_title_stay_on_their_own_lines() {
        let mut p = Page::default();
        p.text(50.0, 60.0, "Body text at the left margin")
            .text(247.5, 100.0, "Jane Doe, John Smith")
            .text(247.5, 112.0, "University Of London");
        let blocks = p.layout().blocks;
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[1].geometry.align, Align::Center);
    }

    #[test]
    fn a_chapter_number_with_a_gap_stays() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "11").text(68.0, 100.0, "Support and contact");
        assert_eq!(p.blocks(), ["Support and contact"]);
        assert_eq!(p.kept(), ["11"]);
    }

    #[test]
    fn contents_entries_stop_before_their_own_dots() {
        let mut p = Page::default();
        p.text(50.0, 100.0, "Intro.................... 5").text(50.0, 112.0, "General procedure........ 9");
        let layout = p.layout();
        assert!(layout.blocks[1].geometry.room.x1 <= 136.0, "{:?}", layout.blocks[1].geometry);
    }

    #[test]
    fn empty_page_has_no_blocks() {
        assert_eq!(layout_page(&[], &[], PAGE), PageText::default());
    }

    #[test]
    fn dehyphenation_keeps_real_hyphens() {
        let mut s = "arthro-".to_string();
        append_dehyphenated(&mut s, "scopic procedure");
        assert_eq!(s, "arthroscopic procedure");
        let mut s = "end-to-end".to_string();
        append_dehyphenated(&mut s, "Pipeline");
        assert_eq!(s, "end-to-end Pipeline");
    }
}
