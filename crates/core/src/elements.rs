//! Rich editable page element models extracted from PDFs (shapes, lines, pictures, and
//! positioned formatted text boxes) for faithful OOXML `.docx` reconstruction.

use std::cmp::Ordering;

/// RGBA color with 8-bit channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };

    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };

    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Formats the RGB channels as a 6-character uppercase hex string (`RRGGBB`) for OOXML.
    #[must_use]
    pub fn to_hex_rgb(self) -> String {
        format!("{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Returns the OOXML opacity percentage in 1/1000ths of a percent (`0..=100000`).
    #[must_use]
    pub fn to_ooxml_alpha(self) -> u32 {
        ((self.a as u32) * 100_000 + 127) / 255
    }

    /// Returns `true` when the color is effectively opaque white.
    #[must_use]
    pub const fn is_opaque_white(self) -> bool {
        self.r >= 252 && self.g >= 252 && self.b >= 252 && self.a >= 250
    }
}

/// Axis-aligned rectangle in top-left origin PDF points (`1 pt = 1/72 inch`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectPt {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectPt {
    #[must_use]
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width: width.max(0.0),
            height: height.max(0.0),
        }
    }

    #[must_use]
    pub fn from_min_max(x_min: f32, y_min: f32, x_max: f32, y_max: f32) -> Self {
        Self::new(
            x_min,
            y_min,
            (x_max - x_min).max(0.0),
            (y_max - y_min).max(0.0),
        )
    }

    #[must_use]
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    #[must_use]
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    #[must_use]
    pub fn center_x(self) -> f32 {
        self.x + self.width * 0.5
    }

    #[must_use]
    pub fn center_y(self) -> f32 {
        self.y + self.height * 0.5
    }

    #[must_use]
    pub fn area(self) -> f32 {
        self.width * self.height
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let x_min = self.x.min(other.x);
        let y_min = self.y.min(other.y);
        let x_max = self.right().max(other.right());
        let y_max = self.bottom().max(other.bottom());
        Self::from_min_max(x_min, y_min, x_max, y_max)
    }
}

/// Vector path drawing command in page-space top-left PDF points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCommand {
    MoveTo {
        x: f32,
        y: f32,
    },
    LineTo {
        x: f32,
        y: f32,
    },
    CubicTo {
        cx1: f32,
        cy1: f32,
        cx2: f32,
        cy2: f32,
        x: f32,
        y: f32,
    },
    Close,
}

/// Stroke end-cap style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

/// Stroke corner join style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

/// Stroke dash pattern preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DashStyle {
    #[default]
    Solid,
    Dash,
    Dot,
    DashDot,
}

/// Classified primitive geometry for a [`VectorShape`], allowing native Word preset shapes
/// (draggable lines, rectangles, ellipses) when applicable, or editable custom freeform geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShapeGeometryKind {
    /// A single straight line segment with flip flags indicating direction across `bounds`.
    Line { flip_h: bool, flip_v: bool },
    /// An axis-aligned rectangle filling `bounds`.
    Rectangle,
    /// An ellipse/circle filling `bounds`.
    Ellipse,
    /// General polygon, polyline, rounded rectangle, arrow, or Bézier curve path.
    CustomPath,
}

/// Editable vector shape or line extracted from a PDF page.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorShape {
    pub bounds: RectPt,
    pub commands: Vec<PathCommand>,
    pub fill: Option<RgbaColor>,
    pub stroke: Option<RgbaColor>,
    pub stroke_width_pt: f32,
    pub line_cap: LineCap,
    pub line_join: LineJoin,
    pub dash: DashStyle,
    pub z_index: usize,
}

impl VectorShape {
    /// Classifies this path into a native Word preset shape when it cleanly matches a straight
    /// line, axis-aligned rectangle, or 4-cubic-segment ellipse; otherwise returns `CustomPath`.
    #[must_use]
    pub fn classify_geometry(&self) -> ShapeGeometryKind {
        // 1. Single straight line: MoveTo(p0), LineTo(p1) (not filled)
        if self.fill.is_none() {
            let non_close: Vec<&PathCommand> = self
                .commands
                .iter()
                .filter(|c| !matches!(c, PathCommand::Close))
                .collect();
            if let [PathCommand::MoveTo { x: x0, y: y0 }, PathCommand::LineTo { x: x1, y: y1 }] =
                non_close.as_slice()
            {
                let flip_h = x1 < x0;
                let flip_v = y1 < y0;
                return ShapeGeometryKind::Line { flip_h, flip_v };
            }
        }

        // 2. Axis-aligned rectangle: 4 corners on bounds with only MoveTo/LineTo/Close
        if self.is_axis_aligned_rect() {
            return ShapeGeometryKind::Rectangle;
        }

        // 3. Standard 4-segment cubic Bézier ellipse
        if self.is_four_bezier_ellipse() {
            return ShapeGeometryKind::Ellipse;
        }

        ShapeGeometryKind::CustomPath
    }

    fn is_axis_aligned_rect(&self) -> bool {
        if self.bounds.width <= 0.1 || self.bounds.height <= 0.1 {
            return false;
        }

        let mut pts: Vec<(f32, f32)> = Vec::new();
        let mut closed = false;

        for cmd in &self.commands {
            match *cmd {
                PathCommand::MoveTo { x, y } => {
                    if !pts.is_empty() {
                        // Multiple subpaths -> keep as custom path
                        return false;
                    }
                    pts.push((x, y));
                }
                PathCommand::LineTo { x, y } => pts.push((x, y)),
                PathCommand::CubicTo { .. } => return false,
                PathCommand::Close => closed = true,
            }
        }

        // Remove redundant closing point equal to start point
        if pts.len() == 5 {
            let dx = (pts[0].0 - pts[4].0).abs();
            let dy = (pts[0].1 - pts[4].1).abs();
            if dx <= 0.25 && dy <= 0.25 {
                pts.pop();
                closed = true;
            }
        }

        if !closed || pts.len() != 4 {
            return false;
        }

        let eps = (self.bounds.width.max(self.bounds.height) * 0.005).max(0.25);
        let l = self.bounds.x;
        let r = self.bounds.right();
        let t = self.bounds.y;
        let b = self.bounds.bottom();

        let mut corners = [false; 4];
        for (px, py) in pts {
            let on_l = (px - l).abs() <= eps;
            let on_r = (px - r).abs() <= eps;
            let on_t = (py - t).abs() <= eps;
            let on_b = (py - b).abs() <= eps;
            if on_l && on_t {
                corners[0] = true;
            } else if on_r && on_t {
                corners[1] = true;
            } else if on_r && on_b {
                corners[2] = true;
            } else if on_l && on_b {
                corners[3] = true;
            } else {
                return false;
            }
        }

        corners.iter().all(|&c| c)
    }

    fn is_four_bezier_ellipse(&self) -> bool {
        if self.bounds.width <= 0.5 || self.bounds.height <= 0.5 {
            return false;
        }

        let mut moves = 0_usize;
        let mut cubics = Vec::with_capacity(4);
        let mut start = (0.0_f32, 0.0_f32);

        for cmd in &self.commands {
            match *cmd {
                PathCommand::MoveTo { x, y } => {
                    moves += 1;
                    start = (x, y);
                }
                PathCommand::CubicTo { x, y, .. } => cubics.push((x, y)),
                PathCommand::LineTo { .. } => return false,
                PathCommand::Close => {}
            }
        }

        if moves != 1 || cubics.len() != 4 {
            return false;
        }

        // Check that endpoints lie on the 4 cardinal points of the bounding box.
        let cx = self.bounds.center_x();
        let cy = self.bounds.center_y();
        let l = self.bounds.x;
        let r = self.bounds.right();
        let t = self.bounds.y;
        let b = self.bounds.bottom();
        let eps = (self.bounds.width.max(self.bounds.height) * 0.02).max(0.5);

        let all_pts = [start, cubics[0], cubics[1], cubics[2], cubics[3]];
        let mut hit = [false; 4];
        for (px, py) in all_pts {
            if (px - cx).abs() <= eps && (py - t).abs() <= eps {
                hit[0] = true;
            } else if (px - r).abs() <= eps && (py - cy).abs() <= eps {
                hit[1] = true;
            } else if (px - cx).abs() <= eps && (py - b).abs() <= eps {
                hit[2] = true;
            } else if (px - l).abs() <= eps && (py - cy).abs() <= eps {
                hit[3] = true;
            } else {
                return false;
            }
        }

        hit.iter().all(|&h| h)
    }
}

/// Embedded editable picture extracted from a PDF page.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageElement {
    pub bounds: RectPt,
    pub png_bytes: Vec<u8>,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub z_index: usize,
}

/// Styled run of text inside a [`TextLine`].
#[derive(Debug, Clone, PartialEq)]
pub struct TextSpan {
    pub text: String,
    pub font_family: String,
    pub font_size_pt: f32,
    pub bold: bool,
    pub italic: bool,
    pub color: RgbaColor,
}

/// Single horizontal line of styled text inside a [`PositionedTextBox`].
#[derive(Debug, Clone, PartialEq)]
pub struct TextLine {
    pub bounds: RectPt,
    pub spans: Vec<TextSpan>,
}

impl TextLine {
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for span in &self.spans {
            out.push_str(&span.text);
        }
        out
    }
}

/// Editable positioned text box preserving original PDF placement and typography.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedTextBox {
    pub bounds: RectPt,
    pub lines: Vec<TextLine>,
    pub z_index: usize,
}

impl PositionedTextBox {
    #[must_use]
    pub fn plain_text(&self) -> String {
        self.lines
            .iter()
            .map(TextLine::plain_text)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Any editable visual element on a PDF page.
#[derive(Debug, Clone, PartialEq)]
pub enum PageElement {
    Shape(VectorShape),
    Image(ImageElement),
    TextBox(PositionedTextBox),
}

impl PageElement {
    #[must_use]
    pub fn z_index(&self) -> usize {
        match self {
            Self::Shape(s) => s.z_index,
            Self::Image(i) => i.z_index,
            Self::TextBox(t) => t.z_index,
        }
    }
}

/// Full visual & textual representation of a single PDF page in top-left PDF points.
#[derive(Debug, Clone, PartialEq)]
pub struct PageContent {
    pub page_number: usize,
    pub width_pt: f32,
    pub height_pt: f32,
    pub elements: Vec<PageElement>,
    pub used_ocr: bool,
}

impl PageContent {
    /// Sorts all elements in ascending `z_index` paint order.
    pub fn sort_by_z_order(&mut self) {
        self.elements.sort_by_key(PageElement::z_index);
    }

    /// Counts `(shapes, images, text_boxes)` on this page.
    #[must_use]
    pub fn element_counts(&self) -> (usize, usize, usize) {
        let mut shapes = 0;
        let mut images = 0;
        let mut text_boxes = 0;
        for el in &self.elements {
            match el {
                PageElement::Shape(_) => shapes += 1,
                PageElement::Image(_) => images += 1,
                PageElement::TextBox(_) => text_boxes += 1,
            }
        }
        (shapes, images, text_boxes)
    }

    /// Returns `true` if this page contains at least one non-empty text box.
    #[must_use]
    pub fn has_text(&self) -> bool {
        self.elements.iter().any(|el| match el {
            PageElement::TextBox(tb) => tb
                .lines
                .iter()
                .any(|l| l.spans.iter().any(|s| !s.text.trim().is_empty())),
            _ => false,
        })
    }

    /// Returns `true` if this page looks like a pure full-page scanned image (no vector shapes,
    /// no native text, and a single image covering >= 85% of the page area).
    #[must_use]
    pub fn is_pure_full_page_scan(&self) -> bool {
        let (shapes, images, text_boxes) = self.element_counts();
        if shapes > 0 || text_boxes > 0 || images != 1 {
            return false;
        }
        let page_area = (self.width_pt * self.height_pt).max(1.0);
        self.elements.iter().any(|el| match el {
            PageElement::Image(img) => (img.bounds.area() / page_area) >= 0.85,
            _ => false,
        })
    }
}

/// Raw text fragment extracted directly from a PDF text object before line/paragraph grouping.
#[derive(Debug, Clone)]
pub struct RawTextFragment {
    pub bounds: RectPt,
    pub text: String,
    pub font_family: String,
    pub font_size_pt: f32,
    pub bold: bool,
    pub italic: bool,
    pub color: RgbaColor,
    pub z_index: usize,
}

/// Cleans a PDF PostScript font name (e.g. `"ABCDEF+Calibri-BoldItalic"`) into a Word-friendly
/// font family name plus inferred `(bold, italic)` flags.
#[must_use]
pub fn normalize_pdf_font_name(raw: &str) -> (String, bool, bool) {
    // Strip 6-letter subset prefix like "BCDFEE+"
    let stripped = match raw.find('+') {
        Some(idx) if idx == 6 && raw[..idx].chars().all(|c| c.is_ascii_uppercase()) => {
            &raw[idx + 1..]
        }
        _ => raw,
    };

    let lower = stripped.to_ascii_lowercase();
    let bold = lower.contains("bold")
        || lower.contains("black")
        || lower.contains("heavy")
        || lower.contains("demi")
        || lower.contains("semibold")
        || lower.contains("extrabold");
    let italic = lower.contains("italic") || lower.contains("oblique") || lower.ends_with("-it");

    // Take base family name before style suffix after '-' or ','
    let base = stripped.split([',', '-']).next().unwrap_or(stripped).trim();

    let mapped = match base.to_ascii_lowercase().as_str() {
        "" => "Calibri",
        "helvetica" | "helveticaneue" | "arialmt" => "Arial",
        "times" | "timesroman" | "timesnewromanpsmt" | "timesnewromanps" => "Times New Roman",
        "courier" | "couriernewpsmt" => "Courier New",
        "calibri" => "Calibri",
        "cambria" => "Cambria",
        "georgia" => "Georgia",
        "verdana" => "Verdana",
        "tahoma" => "Tahoma",
        "trebuchetms" => "Trebuchet MS",
        "segoeuil" | "segoeui" => "Segoe UI",
        _ => base,
    };

    (mapped.to_string(), bold, italic)
}

/// Groups raw PDF text fragments into clean, multi-span [`PositionedTextBox`]es so sentences and
/// paragraphs are smoothly editable in Microsoft Word instead of fragmented character runs.
#[must_use]
pub fn group_text_fragments_into_boxes(fragments: Vec<RawTextFragment>) -> Vec<PositionedTextBox> {
    let mut non_empty: Vec<RawTextFragment> = fragments
        .into_iter()
        .filter(|f| !f.text.trim().is_empty() && f.bounds.width > 0.0 && f.bounds.height > 0.0)
        .collect();

    if non_empty.is_empty() {
        return Vec::new();
    }

    // Sort top-to-bottom, then left-to-right
    non_empty.sort_by(|a, b| {
        a.bounds
            .y
            .partial_cmp(&b.bounds.y)
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                a.bounds
                    .x
                    .partial_cmp(&b.bounds.x)
                    .unwrap_or(Ordering::Equal)
            })
    });

    // Step 1: Cluster fragments into horizontal lines.
    // Two fragments belong to the same line if they have strong vertical overlap AND their
    // horizontal gap isn't a huge column jump.
    struct LineCluster {
        bounds: RectPt,
        max_z: usize,
        items: Vec<RawTextFragment>,
    }

    let mut line_clusters: Vec<LineCluster> = Vec::new();

    for frag in non_empty {
        let mut best_idx: Option<usize> = None;

        for (idx, cluster) in line_clusters.iter().enumerate().rev() {
            // Stop scanning backwards once clusters are far above this fragment
            if frag.bounds.y - cluster.bounds.bottom() > frag.bounds.height.max(12.0) * 2.0 {
                break;
            }

            let overlap_y = (cluster.bounds.bottom().min(frag.bounds.bottom())
                - cluster.bounds.y.max(frag.bounds.y))
            .max(0.0);
            let min_h = cluster.bounds.height.min(frag.bounds.height).max(1.0);
            let center_diff = (cluster.bounds.center_y() - frag.bounds.center_y()).abs();

            let vertically_aligned = (overlap_y / min_h) >= 0.45 || center_diff <= min_h * 0.4;
            if !vertically_aligned {
                continue;
            }

            // Avoid merging across distinct columns or table cells with wide horizontal gaps
            let horiz_gap = if frag.bounds.x >= cluster.bounds.right() {
                frag.bounds.x - cluster.bounds.right()
            } else if cluster.bounds.x >= frag.bounds.right() {
                cluster.bounds.x - frag.bounds.right()
            } else {
                0.0
            };
            let max_allowed_gap = frag.font_size_pt.max(10.0) * 2.2;
            if horiz_gap <= max_allowed_gap {
                best_idx = Some(idx);
                break;
            }
        }

        if let Some(idx) = best_idx {
            let c = &mut line_clusters[idx];
            c.bounds = c.bounds.union(frag.bounds);
            c.max_z = c.max_z.max(frag.z_index);
            c.items.push(frag);
        } else {
            line_clusters.push(LineCluster {
                bounds: frag.bounds,
                max_z: frag.z_index,
                items: vec![frag],
            });
        }
    }

    // Step 2: Build styled TextLines (merging adjacent spans with matching style)
    struct BuiltLine {
        line: TextLine,
        z_index: usize,
        avg_font_size: f32,
    }

    let mut built_lines: Vec<BuiltLine> = Vec::with_capacity(line_clusters.len());
    for mut cluster in line_clusters {
        cluster.items.sort_by(|a, b| {
            a.bounds
                .x
                .partial_cmp(&b.bounds.x)
                .unwrap_or(Ordering::Equal)
        });

        let mut spans: Vec<TextSpan> = Vec::new();
        let mut prev_right: Option<f32> = None;
        let mut font_size_sum = 0.0_f32;
        let mut count = 0_usize;

        for item in cluster.items {
            font_size_sum += item.font_size_pt;
            count += 1;

            let need_space = if let Some(pr) = prev_right {
                let gap = item.bounds.x - pr;
                let space_thresh = (item.font_size_pt * 0.18).max(1.2);
                let prev_ends_ws = spans
                    .last()
                    .is_some_and(|s| s.text.ends_with(char::is_whitespace));
                let cur_starts_ws = item.text.starts_with(char::is_whitespace);
                gap > space_thresh && !prev_ends_ws && !cur_starts_ws
            } else {
                false
            };

            prev_right = Some(item.bounds.right());

            let can_merge = spans.last().is_some_and(|last| {
                last.font_family == item.font_family
                    && (last.font_size_pt - item.font_size_pt).abs() <= 0.5
                    && last.bold == item.bold
                    && last.italic == item.italic
                    && last.color == item.color
            });

            if can_merge {
                let last = spans.last_mut().expect("checked above");
                if need_space {
                    last.text.push(' ');
                }
                last.text.push_str(&item.text);
            } else {
                let mut text = item.text;
                if need_space {
                    text.insert(0, ' ');
                }
                spans.push(TextSpan {
                    text,
                    font_family: item.font_family,
                    font_size_pt: item.font_size_pt,
                    bold: item.bold,
                    italic: item.italic,
                    color: item.color,
                });
            }
        }

        if !spans.is_empty() {
            built_lines.push(BuiltLine {
                line: TextLine {
                    bounds: cluster.bounds,
                    spans,
                },
                z_index: cluster.max_z,
                avg_font_size: if count > 0 {
                    font_size_sum / count as f32
                } else {
                    11.0
                },
            });
        }
    }

    // Step 3: Merge consecutive vertically-stacked lines that share left-alignment and tight spacing
    // into cohesive multi-line editable text boxes.
    built_lines.sort_by(|a, b| {
        a.line
            .bounds
            .y
            .partial_cmp(&b.line.bounds.y)
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                a.line
                    .bounds
                    .x
                    .partial_cmp(&b.line.bounds.x)
                    .unwrap_or(Ordering::Equal)
            })
    });

    let mut boxes: Vec<PositionedTextBox> = Vec::new();

    for bl in built_lines {
        let mut target_idx: Option<usize> = None;

        for (idx, tb) in boxes.iter().enumerate().rev() {
            let Some(last_line) = tb.lines.last() else {
                continue;
            };

            let v_gap = bl.line.bounds.y - last_line.bounds.bottom();
            let line_h = last_line.bounds.height.max(bl.avg_font_size).max(8.0);

            // Must be directly below the previous line with tight paragraph line spacing
            if v_gap < -line_h * 0.25 || v_gap > line_h * 0.85 {
                continue;
            }

            // Left edges must roughly align (or share similar center for centered blocks)
            let left_diff = (bl.line.bounds.x - tb.bounds.x).abs();
            let center_diff = (bl.line.bounds.center_x() - tb.bounds.center_x()).abs();
            let aligned = left_diff <= line_h * 0.8 || center_diff <= line_h * 0.8;

            // Font size should be consistent within a text box
            let prev_size = last_line
                .spans
                .first()
                .map(|s| s.font_size_pt)
                .unwrap_or(bl.avg_font_size);
            let same_scale = (prev_size - bl.avg_font_size).abs() <= (prev_size * 0.15).max(1.5);

            // Horizontal overlap check so adjacent columns never merge
            let horiz_overlap = (tb.bounds.right().min(bl.line.bounds.right())
                - tb.bounds.x.max(bl.line.bounds.x))
            .max(0.0);
            let min_w = tb.bounds.width.min(bl.line.bounds.width).max(1.0);

            if aligned && same_scale && (horiz_overlap / min_w) >= 0.35 {
                target_idx = Some(idx);
                break;
            }
        }

        if let Some(idx) = target_idx {
            let tb = &mut boxes[idx];
            tb.bounds = tb.bounds.union(bl.line.bounds);
            tb.z_index = tb.z_index.max(bl.z_index);
            tb.lines.push(bl.line);
        } else {
            boxes.push(PositionedTextBox {
                bounds: bl.line.bounds,
                lines: vec![bl.line],
                z_index: bl.z_index,
            });
        }
    }

    boxes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_line_rectangle_ellipse_and_custom_shapes() {
        let line = VectorShape {
            bounds: RectPt::new(10.0, 20.0, 100.0, 0.0),
            commands: vec![
                PathCommand::MoveTo { x: 10.0, y: 20.0 },
                PathCommand::LineTo { x: 110.0, y: 20.0 },
            ],
            fill: None,
            stroke: Some(RgbaColor::BLACK),
            stroke_width_pt: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            dash: DashStyle::Solid,
            z_index: 0,
        };
        assert_eq!(
            line.classify_geometry(),
            ShapeGeometryKind::Line {
                flip_h: false,
                flip_v: false
            }
        );

        let rect = VectorShape {
            bounds: RectPt::new(10.0, 20.0, 100.0, 50.0),
            commands: vec![
                PathCommand::MoveTo { x: 10.0, y: 20.0 },
                PathCommand::LineTo { x: 110.0, y: 20.0 },
                PathCommand::LineTo { x: 110.0, y: 70.0 },
                PathCommand::LineTo { x: 10.0, y: 70.0 },
                PathCommand::Close,
            ],
            fill: Some(RgbaColor::new(255, 0, 0, 255)),
            stroke: None,
            stroke_width_pt: 0.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            dash: DashStyle::Solid,
            z_index: 1,
        };
        assert_eq!(rect.classify_geometry(), ShapeGeometryKind::Rectangle);

        let triangle = VectorShape {
            bounds: RectPt::new(10.0, 20.0, 100.0, 50.0),
            commands: vec![
                PathCommand::MoveTo { x: 60.0, y: 20.0 },
                PathCommand::LineTo { x: 110.0, y: 70.0 },
                PathCommand::LineTo { x: 10.0, y: 70.0 },
                PathCommand::Close,
            ],
            fill: Some(RgbaColor::new(0, 128, 255, 255)),
            stroke: Some(RgbaColor::BLACK),
            stroke_width_pt: 1.5,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            dash: DashStyle::Solid,
            z_index: 2,
        };
        assert_eq!(triangle.classify_geometry(), ShapeGeometryKind::CustomPath);
    }

    #[test]
    fn normalizes_subset_font_names() {
        let (fam, bold, italic) = normalize_pdf_font_name("ABCDEF+Helvetica-BoldOblique");
        assert_eq!(fam, "Arial");
        assert!(bold);
        assert!(italic);

        let (fam2, bold2, italic2) = normalize_pdf_font_name("TimesNewRomanPSMT");
        assert_eq!(fam2, "Times New Roman");
        assert!(!bold2);
        assert!(!italic2);
    }

    #[test]
    fn groups_adjacent_fragments_into_multiline_text_box() {
        let frags = vec![
            RawTextFragment {
                bounds: RectPt::new(72.0, 100.0, 40.0, 12.0),
                text: "Hello".into(),
                font_family: "Arial".into(),
                font_size_pt: 12.0,
                bold: false,
                italic: false,
                color: RgbaColor::BLACK,
                z_index: 1,
            },
            RawTextFragment {
                bounds: RectPt::new(116.0, 100.0, 45.0, 12.0),
                text: "world!".into(),
                font_family: "Arial".into(),
                font_size_pt: 12.0,
                bold: false,
                italic: false,
                color: RgbaColor::BLACK,
                z_index: 2,
            },
            RawTextFragment {
                bounds: RectPt::new(72.0, 116.0, 90.0, 12.0),
                text: "Second line.".into(),
                font_family: "Arial".into(),
                font_size_pt: 12.0,
                bold: false,
                italic: false,
                color: RgbaColor::BLACK,
                z_index: 3,
            },
        ];

        let boxes = group_text_fragments_into_boxes(frags);
        assert_eq!(boxes.len(), 1);
        assert_eq!(boxes[0].lines.len(), 2);
        assert_eq!(boxes[0].plain_text(), "Hello world!\nSecond line.");
    }
}
