//! Layout reconstruction: multi-column splitting, line grouping, paragraph breaks, and headings.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::elements::PageContent;
use crate::ocr::TextBox;

/// Structural role inferred for a reconstructed text block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Heading1,
    Heading2,
    Heading3,
    Paragraph,
}

/// Reconstructed document block on a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextBlock {
    pub kind: BlockKind,
    pub text: String,
}

/// Complete reconstructed reading-order output for a single PDF page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageLayout {
    pub page_number: usize,
    pub blocks: Vec<TextBlock>,
    pub plain_text: String,
    /// Optional rich editable page elements (vector shapes, lines, pictures, positioned text boxes)
    /// extracted from the source PDF. Skipped during IPC serialization to keep preview events light.
    #[serde(skip)]
    pub elements: Option<PageContent>,
}

#[derive(Debug, Clone)]
struct ReconstructedLine {
    text: String,
    y_min: f32,
    y_max: f32,
    height: f32,
}

/// Reconstructs reading-order headings and paragraphs from raw OCR bounding boxes.
#[must_use]
pub fn reconstruct_page_layout(
    page_number: usize,
    raw_boxes: &[TextBox],
    page_width: f32,
) -> PageLayout {
    let boxes: Vec<&TextBox> = raw_boxes
        .iter()
        .filter(|b| !b.text.trim().is_empty())
        .collect();

    if boxes.is_empty() {
        return PageLayout {
            page_number,
            blocks: Vec::new(),
            plain_text: String::new(),
            elements: None,
        };
    }

    let effective_width = if page_width > 0.0 {
        page_width
    } else {
        boxes
            .iter()
            .map(|b| b.bbox.x_max)
            .fold(0.0_f32, f32::max)
            .max(1.0)
    };

    // Compute baseline line height from individual boxes before splitting columns so heading
    // thresholds remain consistent across all zones on the page.
    let all_lines = group_into_lines(&boxes);
    let median_height = median_line_height(&all_lines);

    let ordered_zones = partition_reading_zones(&boxes, effective_width);
    let mut blocks = Vec::new();

    for zone in ordered_zones {
        let lines = group_into_lines(&zone);
        append_blocks_from_lines(&lines, median_height, &mut blocks);
    }

    let plain_text = blocks
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");

    PageLayout {
        page_number,
        blocks,
        plain_text,
        elements: None,
    }
}

/// Splits boxes into full-width top header zone, left column, right column, and full-width footer
/// when a clean two-column vertical gutter is present.
fn partition_reading_zones<'a>(boxes: &[&'a TextBox], page_width: f32) -> Vec<Vec<&'a TextBox>> {
    let Some((split_x, col_y_min, col_y_max)) = detect_two_column_gutter(boxes, page_width) else {
        return vec![boxes.to_vec()];
    };

    let mut top_spanning = Vec::new();
    let mut left_col = Vec::new();
    let mut right_col = Vec::new();
    let mut bottom_spanning = Vec::new();

    for &b in boxes {
        let crosses_split = b.bbox.x_min < split_x && b.bbox.x_max > split_x;
        if crosses_split {
            if b.bbox.center_y() <= col_y_min {
                top_spanning.push(b);
            } else if b.bbox.center_y() >= col_y_max {
                bottom_spanning.push(b);
            } else if b.bbox.center_x() < split_x {
                left_col.push(b);
            } else {
                right_col.push(b);
            }
        } else if b.bbox.center_x() < split_x {
            left_col.push(b);
        } else {
            right_col.push(b);
        }
    }

    let mut zones = Vec::with_capacity(4);
    if !top_spanning.is_empty() {
        zones.push(top_spanning);
    }
    if !left_col.is_empty() {
        zones.push(left_col);
    }
    if !right_col.is_empty() {
        zones.push(right_col);
    }
    if !bottom_spanning.is_empty() {
        zones.push(bottom_spanning);
    }
    zones
}

/// Searches the central horizontal band `[0.30 * W, 0.70 * W]` for a two-column vertical gutter.
/// Returns `(split_x, col_y_min, col_y_max)` when left and right columns are both well-populated
/// and vertically overlap.
fn detect_two_column_gutter(boxes: &[&TextBox], page_width: f32) -> Option<(f32, f32, f32)> {
    if boxes.len() < 6 || page_width <= 0.0 {
        return None;
    }

    // Ignore wide spanning elements (e.g., full-width titles) when probing for column gutters.
    let narrow: Vec<&TextBox> = boxes
        .iter()
        .copied()
        .filter(|b| b.bbox.width() < page_width * 0.52)
        .collect();

    if narrow.len() < 6 {
        return None;
    }

    let min_gutter = (page_width * 0.025).max(12.0);
    let mut best: Option<(f32, usize, f32, f32)> = None;

    for step in 30..=70 {
        let candidate_x = page_width * (step as f32 / 100.0);
        let half_gutter = min_gutter * 0.5;

        let mut left_boxes = Vec::new();
        let mut right_boxes = Vec::new();
        let mut crossing = 0_usize;

        for &b in &narrow {
            if b.bbox.x_max <= candidate_x - half_gutter {
                left_boxes.push(b);
            } else if b.bbox.x_min >= candidate_x + half_gutter {
                right_boxes.push(b);
            } else {
                crossing += 1;
            }
        }

        if crossing > 0 || left_boxes.len() < 2 || right_boxes.len() < 2 {
            continue;
        }

        let left_y_min = left_boxes
            .iter()
            .map(|b| b.bbox.y_min)
            .fold(f32::INFINITY, f32::min);
        let left_y_max = left_boxes
            .iter()
            .map(|b| b.bbox.y_max)
            .fold(f32::NEG_INFINITY, f32::max);
        let right_y_min = right_boxes
            .iter()
            .map(|b| b.bbox.y_min)
            .fold(f32::INFINITY, f32::min);
        let right_y_max = right_boxes
            .iter()
            .map(|b| b.bbox.y_max)
            .fold(f32::NEG_INFINITY, f32::max);

        let overlap = (left_y_max.min(right_y_max) - left_y_min.max(right_y_min)).max(0.0);
        let min_col_span = (left_y_max - left_y_min).min(right_y_max - right_y_min);
        if min_col_span <= 0.0 || overlap / min_col_span < 0.35 {
            continue;
        }

        let balance = left_boxes.len().min(right_boxes.len());
        let col_y_min = left_y_min.min(right_y_min);
        let col_y_max = left_y_max.max(right_y_max);

        let replace = match best {
            None => true,
            Some((prev_x, prev_balance, _, _)) => {
                balance > prev_balance
                    || (balance == prev_balance
                        && (candidate_x - page_width * 0.5).abs()
                            < (prev_x - page_width * 0.5).abs())
            }
        };

        if replace {
            best = Some((candidate_x, balance, col_y_min, col_y_max));
        }
    }

    best.map(|(x, _, y_min, y_max)| (x, y_min, y_max))
}

fn group_into_lines(boxes: &[&TextBox]) -> Vec<ReconstructedLine> {
    if boxes.is_empty() {
        return Vec::new();
    }

    let mut sorted = boxes.to_vec();
    sorted.sort_by(|a, b| {
        a.bbox
            .y_min
            .partial_cmp(&b.bbox.y_min)
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                a.bbox
                    .x_min
                    .partial_cmp(&b.bbox.x_min)
                    .unwrap_or(Ordering::Equal)
            })
    });

    let mut clusters: Vec<(f32, f32, Vec<&TextBox>)> = Vec::new();

    for b in sorted {
        let b_height = b.bbox.height().max(1.0);
        let mut matched_idx = None;

        for (idx, (line_y_min, line_y_max, _)) in clusters.iter().enumerate().rev() {
            let line_height = (*line_y_max - *line_y_min).max(1.0);
            let min_h = line_height.min(b_height);
            let overlap = (line_y_max.min(b.bbox.y_max) - line_y_min.max(b.bbox.y_min)).max(0.0);
            let line_center = (*line_y_min + *line_y_max) * 0.5;
            let center_diff = (line_center - b.bbox.center_y()).abs();

            if (overlap / min_h) >= 0.45 || center_diff <= min_h * 0.45 {
                matched_idx = Some(idx);
                break;
            }
        }

        if let Some(idx) = matched_idx {
            let (ref mut y_min, ref mut y_max, ref mut items) = clusters[idx];
            *y_min = y_min.min(b.bbox.y_min);
            *y_max = y_max.max(b.bbox.y_max);
            items.push(b);
        } else {
            clusters.push((b.bbox.y_min, b.bbox.y_max, vec![b]));
        }
    }

    // Sort clusters top-to-bottom after full bounding refinement.
    clusters.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));

    clusters
        .into_iter()
        .filter_map(|(y_min, y_max, mut items)| {
            items.sort_by(|a, b| {
                a.bbox
                    .x_min
                    .partial_cmp(&b.bbox.x_min)
                    .unwrap_or(Ordering::Equal)
            });

            let joined = join_line_items(&items);
            if joined.is_empty() {
                None
            } else {
                Some(ReconstructedLine {
                    text: joined,
                    y_min,
                    y_max,
                    height: (y_max - y_min).max(1.0),
                })
            }
        })
        .collect()
}

fn join_line_items(items: &[&TextBox]) -> String {
    let mut line = String::new();
    let mut prev_x_max: Option<f32> = None;

    for item in items {
        let part = item.text.trim();
        if part.is_empty() {
            continue;
        }

        if !line.is_empty() {
            let need_space = if let Some(prev_right) = prev_x_max {
                let gap = item.bbox.x_min - prev_right;
                let starts_punct = part.starts_with([',', '.', ';', ':', '!', '?', ')', ']']);
                let both_cjk =
                    ends_with_cjk(&line) && starts_with_cjk(part) && gap < item.bbox.height() * 0.5;
                !starts_punct && !both_cjk
            } else {
                true
            };

            if need_space && !line.ends_with(char::is_whitespace) {
                line.push(' ');
            }
        }

        line.push_str(part);
        prev_x_max = Some(item.bbox.x_max);
    }

    line
}

fn ends_with_cjk(s: &str) -> bool {
    s.chars().next_back().is_some_and(is_cjk)
}

fn starts_with_cjk(s: &str) -> bool {
    s.chars().next().is_some_and(is_cjk)
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

fn median_line_height(lines: &[ReconstructedLine]) -> f32 {
    if lines.is_empty() {
        return 16.0;
    }

    let mut heights: Vec<f32> = lines.iter().map(|l| l.height).collect();
    heights.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));

    let mid = heights.len() / 2;
    if heights.len() % 2 == 1 {
        heights[mid]
    } else {
        (heights[mid - 1] + heights[mid]) * 0.5
    }
}

fn classify_line(line: &ReconstructedLine, median_height: f32) -> BlockKind {
    let len = line.text.chars().count();
    let ends_sentence_punct = line.text.ends_with(['.', ';', ',', '!', '?']);

    if line.height >= median_height * 1.55 && len <= 120 {
        BlockKind::Heading1
    } else if line.height >= median_height * 1.30 && len <= 120 && !ends_sentence_punct {
        BlockKind::Heading2
    } else if line.height >= median_height * 1.15 && len <= 80 && !ends_sentence_punct {
        BlockKind::Heading3
    } else {
        BlockKind::Paragraph
    }
}

fn append_blocks_from_lines(
    lines: &[ReconstructedLine],
    median_height: f32,
    blocks: &mut Vec<TextBlock>,
) {
    if lines.is_empty() {
        return;
    }

    let paragraph_gap_threshold = median_height * 1.35;

    let mut current_kind: Option<BlockKind> = None;
    let mut current_text = String::new();
    let mut prev_y_max = 0.0_f32;
    let mut prev_height = median_height;

    for line in lines {
        let kind = classify_line(line, median_height);

        let should_flush = match current_kind {
            None => false,
            Some(prev_kind) => {
                let gap = (line.y_min - prev_y_max).max(0.0);
                if prev_kind != kind {
                    true
                } else if prev_kind == BlockKind::Paragraph {
                    gap > paragraph_gap_threshold
                } else {
                    // Merge adjacent heading lines of the same tier only if tightly wrapped.
                    gap > prev_height * 0.55
                }
            }
        };

        if should_flush {
            if let Some(k) = current_kind.take() {
                let trimmed = current_text.trim();
                if !trimmed.is_empty() {
                    blocks.push(TextBlock {
                        kind: k,
                        text: trimmed.to_string(),
                    });
                }
            }
            current_text.clear();
        }

        if current_kind.is_none() {
            current_kind = Some(kind);
            current_text.push_str(line.text.trim());
        } else {
            if !current_text.ends_with(char::is_whitespace) {
                current_text.push(' ');
            }
            current_text.push_str(line.text.trim());
        }

        prev_y_max = line.y_max;
        prev_height = line.height;
    }

    if let Some(kind) = current_kind {
        let trimmed = current_text.trim();
        if !trimmed.is_empty() {
            blocks.push(TextBlock {
                kind,
                text: trimmed.to_string(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{reconstruct_page_layout, BlockKind};
    use crate::ocr::{BoundingBox, TextBox};

    fn tbox(x_min: f32, y_min: f32, x_max: f32, y_max: f32, text: &str) -> TextBox {
        TextBox {
            bbox: BoundingBox::new(x_min, y_min, x_max, y_max),
            text: text.to_string(),
            confidence: 0.99,
        }
    }

    #[test]
    fn sorts_boxes_on_same_line_left_to_right() {
        let boxes = vec![
            tbox(200.0, 50.0, 320.0, 70.0, "world."),
            tbox(50.0, 52.0, 180.0, 72.0, "Hello"),
        ];
        let layout = reconstruct_page_layout(1, &boxes, 600.0);
        assert_eq!(layout.blocks.len(), 1);
        assert_eq!(layout.blocks[0].text, "Hello world.");
    }

    #[test]
    fn infers_headings_and_paragraph_breaks_from_heights_and_gaps() {
        let boxes = vec![
            tbox(50.0, 40.0, 420.0, 76.0, "Document Title"), // h=36 (~1.8x) -> Heading1
            tbox(50.0, 100.0, 260.0, 128.0, "Section One"),  // h=28 (~1.4x) -> Heading2
            tbox(50.0, 145.0, 500.0, 165.0, "First line of paragraph one"), // h=20
            tbox(50.0, 173.0, 480.0, 193.0, "continues right below."), // gap=8 <= 27
            tbox(50.0, 235.0, 470.0, 255.0, "Second paragraph after gap."), // gap=42 > 27
            tbox(50.0, 263.0, 460.0, 283.0, "More body text here."),
        ];

        let layout = reconstruct_page_layout(1, &boxes, 600.0);
        assert_eq!(layout.blocks.len(), 4);
        assert_eq!(layout.blocks[0].kind, BlockKind::Heading1);
        assert_eq!(layout.blocks[0].text, "Document Title");
        assert_eq!(layout.blocks[1].kind, BlockKind::Heading2);
        assert_eq!(layout.blocks[1].text, "Section One");
        assert_eq!(layout.blocks[2].kind, BlockKind::Paragraph);
        assert_eq!(
            layout.blocks[2].text,
            "First line of paragraph one continues right below."
        );
        assert_eq!(layout.blocks[3].kind, BlockKind::Paragraph);
        assert_eq!(
            layout.blocks[3].text,
            "Second paragraph after gap. More body text here."
        );
    }

    #[test]
    fn preserves_two_column_reading_order_under_spanning_title() {
        let boxes = vec![
            // Full-width title above both columns
            tbox(80.0, 30.0, 920.0, 66.0, "Annual Report"),
            // Right column placed earlier in input array to test reordering
            tbox(540.0, 120.0, 900.0, 140.0, "Right col line 1"),
            tbox(540.0, 148.0, 900.0, 168.0, "Right col line 2"),
            tbox(540.0, 176.0, 900.0, 196.0, "Right col line 3"),
            // Left column
            tbox(80.0, 120.0, 440.0, 140.0, "Left col line 1"),
            tbox(80.0, 148.0, 440.0, 168.0, "Left col line 2"),
            tbox(80.0, 176.0, 440.0, 196.0, "Left col line 3"),
        ];

        let layout = reconstruct_page_layout(1, &boxes, 1000.0);
        assert_eq!(layout.blocks.len(), 3);
        assert_eq!(layout.blocks[0].kind, BlockKind::Heading1);
        assert_eq!(layout.blocks[0].text, "Annual Report");
        assert_eq!(
            layout.blocks[1].text,
            "Left col line 1 Left col line 2 Left col line 3"
        );
        assert_eq!(
            layout.blocks[2].text,
            "Right col line 1 Right col line 2 Right col line 3"
        );
    }
}
