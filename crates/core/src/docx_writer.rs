//! `.docx` document writer supporting both flowing text documents (`docx-rs`) and
//! full-fidelity editable OOXML documents containing native Word vector shapes, lines,
//! embedded pictures, and positioned formatted text boxes.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::Path;

use docx_rs::{BreakType, Docx, Paragraph, Run, RunFonts};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::elements::{
    DashStyle, ImageElement, LineCap, LineJoin, PageContent, PageElement, PathCommand,
    PositionedTextBox, RgbaColor, ShapeGeometryKind, VectorShape,
};
use crate::error::{CoreError, CoreResult};
use crate::layout::{BlockKind, PageLayout};

/// 1 PDF point = 12,700 EMUs (English Metric Units).
const EMU_PER_PT: f64 = 12_700.0;
/// 1 PDF point = 20 twips (1/1440 inch).
const TWIPS_PER_PT: f64 = 20.0;
/// Default US Letter page width in PDF points (8.5 in).
const DEFAULT_PAGE_WIDTH_PT: f32 = 612.0;
/// Default US Letter page height in PDF points (11.0 in).
const DEFAULT_PAGE_HEIGHT_PT: f32 = 792.0;
/// Base z-order height for DrawingML anchors in Word.
const BASE_RELATIVE_HEIGHT: u64 = 251_658_240;

/// Writes reconstructed page layouts to an editable Word `.docx` document,
/// preserving explicit page breaks between source PDF pages.
///
/// When any page includes rich [`PageContent`] (vector shapes, lines, images, or positioned
/// text boxes), this writes a full OOXML package with native editable DrawingML shapes,
/// embedded pictures, and positioned text boxes matching the original PDF page dimensions.
/// Otherwise, it writes a clean flowing Word document via `docx-rs`.
pub fn write_docx(pages: &[PageLayout], output_path: &Path) -> CoreResult<()> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let has_rich_elements = pages.iter().any(|p| p.elements.is_some());
    if has_rich_elements {
        write_rich_docx(pages, output_path)
    } else {
        write_flowing_docx(pages, output_path)
    }
}

fn write_flowing_docx(pages: &[PageLayout], output_path: &Path) -> CoreResult<()> {
    let mut docx = Docx::new().default_fonts(RunFonts::new().ascii("Calibri").hi_ansi("Calibri"));

    for (page_idx, page) in pages.iter().enumerate() {
        if page_idx > 0 {
            docx =
                docx.add_paragraph(Paragraph::new().add_run(Run::new().add_break(BreakType::Page)));
        }

        if page.blocks.is_empty() {
            docx = docx.add_paragraph(Paragraph::new());
            continue;
        }

        for block in &page.blocks {
            let paragraph = match block.kind {
                BlockKind::Heading1 => Paragraph::new()
                    .style("Heading1")
                    .add_run(Run::new().add_text(&block.text).bold().size(36)),
                BlockKind::Heading2 => Paragraph::new()
                    .style("Heading2")
                    .add_run(Run::new().add_text(&block.text).bold().size(28)),
                BlockKind::Heading3 => Paragraph::new()
                    .style("Heading3")
                    .add_run(Run::new().add_text(&block.text).bold().size(24)),
                BlockKind::Paragraph => {
                    Paragraph::new().add_run(Run::new().add_text(&block.text).size(22))
                }
            };
            docx = docx.add_paragraph(paragraph);
        }
    }

    let file = File::create(output_path)?;
    let writer = BufWriter::new(file);
    docx.pack(writer)
        .map_err(|err| CoreError::DocxWriteFailed(err.to_string()))?;

    Ok(())
}

struct MediaEntry {
    rel_id: String,
    zip_path: String,
    target_in_word: String,
    bytes: Vec<u8>,
}

fn write_rich_docx(pages: &[PageLayout], output_path: &Path) -> CoreResult<()> {
    let mut doc_xml = String::with_capacity(64 * 1024);
    let mut media: Vec<MediaEntry> = Vec::new();
    let mut next_doc_pr_id: u64 = 1;
    let mut next_rel_num: u64 = 2; // rId1 is reserved for styles.xml

    doc_xml.push_str(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:wpc="http://schemas.microsoft.com/office/word/2010/wordprocessingCanvas" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:o="urn:schemas-microsoft-com:office:office" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:v="urn:schemas-microsoft-com:vml" xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:w10="urn:schemas-microsoft-com:office:word" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:wpg="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup" xmlns:wpi="http://schemas.microsoft.com/office/word/2010/wordprocessingInk" xmlns:wne="http://schemas.microsoft.com/office/word/2006/wordml" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" mc:Ignorable="w14 wp14"><w:body>"#,
    );

    let page_dims: Vec<(f32, f32)> = pages
        .iter()
        .map(|p| match &p.elements {
            Some(c) => (c.width_pt.max(72.0), c.height_pt.max(72.0)),
            None => (DEFAULT_PAGE_WIDTH_PT, DEFAULT_PAGE_HEIGHT_PT),
        })
        .collect();

    for (idx, page) in pages.iter().enumerate() {
        let (cur_w, cur_h) = page_dims[idx];
        let next_dims = page_dims.get(idx + 1).copied();
        let next_differs = next_dims.is_some_and(|(nw, nh)| {
            (nw - cur_w).abs() > 1.0 || (nh - cur_h).abs() > 1.0
        });

        if idx > 0 {
            let (prev_w, prev_h) = page_dims[idx - 1];
            let prev_differed = (prev_w - cur_w).abs() > 1.0 || (prev_h - cur_h).abs() > 1.0;
            if !prev_differed {
                // Explicit page break between same-sized pages
                doc_xml.push_str(
                    r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0"/></w:pPr><w:r><w:br w:type="page"/></w:r></w:p>"#,
                );
            }
        }

        if let Some(content) = &page.elements {
            emit_rich_page(
                &mut doc_xml,
                content,
                &mut media,
                &mut next_doc_pr_id,
                &mut next_rel_num,
            );
        } else {
            emit_flowing_page_xml(&mut doc_xml, page);
        }

        // If the next page has different dimensions/orientation, close this section with its own sectPr
        if next_differs {
            doc_xml.push_str("<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"0\"/>");
            emit_sect_pr(&mut doc_xml, cur_w, cur_h, page.elements.is_some());
            doc_xml.push_str("</w:pPr></w:p>");
        }
    }

    // Final document-level section properties matching the last page
    let (last_w, last_h) = page_dims
        .last()
        .copied()
        .unwrap_or((DEFAULT_PAGE_WIDTH_PT, DEFAULT_PAGE_HEIGHT_PT));
    let last_is_rich = pages.last().is_some_and(|p| p.elements.is_some());
    emit_sect_pr(&mut doc_xml, last_w, last_h, last_is_rich);

    doc_xml.push_str("</w:body></w:document>");

    let file = File::create(output_path)?;
    let writer = BufWriter::new(file);
    let mut zip = ZipWriter::new(writer);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let write_entry = |zip: &mut ZipWriter<BufWriter<File>>,
                       name: &str,
                       bytes: &[u8]|
     -> CoreResult<()> {
        zip.start_file(name, options)
            .map_err(|e| CoreError::DocxWriteFailed(e.to_string()))?;
        zip.write_all(bytes)
            .map_err(|e| CoreError::DocxWriteFailed(e.to_string()))?;
        Ok(())
    };

    write_entry(&mut zip, "[Content_Types].xml", content_types_xml().as_bytes())?;
    write_entry(&mut zip, "_rels/.rels", root_rels_xml().as_bytes())?;
    write_entry(
        &mut zip,
        "word/_rels/document.xml.rels",
        document_rels_xml(&media).as_bytes(),
    )?;
    write_entry(&mut zip, "word/styles.xml", styles_xml().as_bytes())?;
    write_entry(&mut zip, "word/document.xml", doc_xml.as_bytes())?;

    for item in &media {
        write_entry(&mut zip, &item.zip_path, &item.bytes)?;
    }

    zip.finish()
        .map_err(|e| CoreError::DocxWriteFailed(e.to_string()))?;

    Ok(())
}

fn emit_sect_pr(out: &mut String, width_pt: f32, height_pt: f32, zero_margins: bool) {
    let w_twips = ((width_pt as f64) * TWIPS_PER_PT).round().max(1440.0) as u64;
    let h_twips = ((height_pt as f64) * TWIPS_PER_PT).round().max(1440.0) as u64;
    let orient = if width_pt > height_pt {
        r#" w:orient="landscape""#
    } else {
        ""
    };
    let margin = if zero_margins { 0 } else { 1440 };
    let _ = write!(
        out,
        r#"<w:sectPr><w:pgSz w:w="{w_twips}" w:h="{h_twips}"{orient}/><w:pgMar w:top="{margin}" w:right="{margin}" w:bottom="{margin}" w:left="{margin}" w:header="0" w:footer="0" w:gutter="0"/></w:sectPr>"#
    );
}

fn emit_flowing_page_xml(out: &mut String, page: &PageLayout) {
    if page.blocks.is_empty() {
        out.push_str("<w:p/>");
        return;
    }

    for block in &page.blocks {
        let (style, bold, half_pt) = match block.kind {
            BlockKind::Heading1 => (Some("Heading1"), true, 36),
            BlockKind::Heading2 => (Some("Heading2"), true, 28),
            BlockKind::Heading3 => (Some("Heading3"), true, 24),
            BlockKind::Paragraph => (None, false, 22),
        };
        out.push_str("<w:p>");
        if let Some(st) = style {
            let _ = write!(out, r#"<w:pPr><w:pStyle w:val="{st}"/></w:pPr>"#);
        }
        out.push_str("<w:r><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\"/>");
        if bold {
            out.push_str("<w:b/>");
        }
        let _ = write!(
            out,
            r#"<w:sz w:val="{half_pt}"/><w:szCs w:val="{half_pt}"/></w:rPr><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#,
            escape_xml(&block.text)
        );
    }
}

fn emit_rich_page(
    out: &mut String,
    content: &PageContent,
    media: &mut Vec<MediaEntry>,
    next_doc_pr_id: &mut u64,
    next_rel_num: &mut u64,
) {
    // Anchor all positioned drawings for this page inside a single zero-spacing anchor paragraph.
    out.push_str(r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="20" w:lineRule="exact"/></w:pPr>"#);

    for (order_idx, element) in content.elements.iter().enumerate() {
        let rel_height = BASE_RELATIVE_HEIGHT + (order_idx as u64) * 16;
        let doc_pr_id = *next_doc_pr_id;
        *next_doc_pr_id += 1;

        match element {
            PageElement::Shape(shape) => {
                emit_shape_run(out, shape, doc_pr_id, rel_height);
            }
            PageElement::Image(img) => {
                let rel_num = *next_rel_num;
                *next_rel_num += 1;
                let rel_id = format!("rId{rel_num}");
                let img_idx = media.len() + 1;
                let target_in_word = format!("media/image{img_idx}.png");
                let zip_path = format!("word/{target_in_word}");
                media.push(MediaEntry {
                    rel_id: rel_id.clone(),
                    zip_path,
                    target_in_word,
                    bytes: img.png_bytes.clone(),
                });
                emit_image_run(out, img, &rel_id, doc_pr_id, rel_height);
            }
            PageElement::TextBox(tb) => {
                emit_textbox_run(out, tb, doc_pr_id, rel_height);
            }
        }
    }

    out.push_str("</w:p>");
}

fn pt_to_emu_signed(pt: f32) -> i64 {
    ((pt as f64) * EMU_PER_PT).round() as i64
}

fn pt_to_emu_extent(pt: f32, min_emu: u64) -> u64 {
    (((pt as f64) * EMU_PER_PT).round().max(min_emu as f64)) as u64
}

fn emit_shape_run(out: &mut String, shape: &VectorShape, doc_pr_id: u64, rel_height: u64) {
    let geom = shape.classify_geometry();
    let x_emu = pt_to_emu_signed(shape.bounds.x);
    let y_emu = pt_to_emu_signed(shape.bounds.y);
    let (cx, cy) = match geom {
        ShapeGeometryKind::Line { .. } => (
            pt_to_emu_extent(shape.bounds.width, 0),
            pt_to_emu_extent(shape.bounds.height, 0),
        ),
        _ => (
            pt_to_emu_extent(shape.bounds.width, 1),
            pt_to_emu_extent(shape.bounds.height, 1),
        ),
    };

    let shape_name = match geom {
        ShapeGeometryKind::Line { .. } => format!("Line {doc_pr_id}"),
        ShapeGeometryKind::Rectangle => format!("Rectangle {doc_pr_id}"),
        ShapeGeometryKind::Ellipse => format!("Oval {doc_pr_id}"),
        ShapeGeometryKind::CustomPath => format!("Freeform {doc_pr_id}"),
    };

    let _ = write!(
        out,
        r#"<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="{rel_height}" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="page"><wp:posOffset>{x_emu}</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>{y_emu}</wp:posOffset></wp:positionV><wp:extent cx="{cx}" cy="{cy}"/><wp:effectExtent l="0" t="0" r="0" b="0"/><wp:wrapNone/><wp:docPr id="{doc_pr_id}" name="{shape_name}"/><wp:cNvGraphicFramePr/><a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><wps:wsp><wps:cNvSpPr/><wps:spPr>"#
    );

    // Transform
    match geom {
        ShapeGeometryKind::Line { flip_h, flip_v } => {
            let fh = if flip_h { r#" flipH="1""# } else { "" };
            let fv = if flip_v { r#" flipV="1""# } else { "" };
            let _ = write!(
                out,
                r#"<a:xfrm{fh}{fv}><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm>"#
            );
        }
        _ => {
            let _ = write!(
                out,
                r#"<a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm>"#
            );
        }
    }

    // Geometry
    match geom {
        ShapeGeometryKind::Line { .. } => {
            out.push_str(r#"<a:prstGeom prst="line"><a:avLst/></a:prstGeom>"#);
        }
        ShapeGeometryKind::Rectangle => {
            out.push_str(r#"<a:prstGeom prst="rect"><a:avLst/></a:prstGeom>"#);
        }
        ShapeGeometryKind::Ellipse => {
            out.push_str(r#"<a:prstGeom prst="ellipse"><a:avLst/></a:prstGeom>"#);
        }
        ShapeGeometryKind::CustomPath => {
            emit_custom_geometry(out, shape);
        }
    }

    // Fill
    if let Some(fill) = shape.fill {
        emit_solid_fill(out, fill);
    } else {
        out.push_str("<a:noFill/>");
    }

    // Stroke
    if let Some(stroke) = shape.stroke {
        let stroke_emu = pt_to_emu_extent(shape.stroke_width_pt.max(0.25), 3175);
        let cap = match shape.line_cap {
            LineCap::Butt => "flat",
            LineCap::Round => "rnd",
            LineCap::Square => "sq",
        };
        let _ = write!(out, r#"<a:ln w="{stroke_emu}" cap="{cap}">"#);
        emit_solid_fill(out, stroke);
        let dash = match shape.dash {
            DashStyle::Solid => "solid",
            DashStyle::Dash => "dash",
            DashStyle::Dot => "sysDot",
            DashStyle::DashDot => "dashDot",
        };
        let _ = write!(out, r#"<a:prstDash val="{dash}"/>"#);
        match shape.line_join {
            LineJoin::Miter => out.push_str("<a:miter/>"),
            LineJoin::Round => out.push_str("<a:round/>"),
            LineJoin::Bevel => out.push_str("<a:bevel/>"),
        }
        out.push_str("</a:ln>");
    } else {
        out.push_str("<a:ln><a:noFill/></a:ln>");
    }

    out.push_str(
        r#"</wps:spPr><wps:bodyPr/></wps:wsp></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#,
    );
}

fn emit_custom_geometry(out: &mut String, shape: &VectorShape) {
    // Scale local coordinates by 100 (hundredths of a PDF point) for smooth integer precision.
    const SCALE: f32 = 100.0;
    let w = (shape.bounds.width * SCALE).round().max(1.0) as i64;
    let h = (shape.bounds.height * SCALE).round().max(1.0) as i64;
    let ox = shape.bounds.x;
    let oy = shape.bounds.y;

    let to_local = |px: f32, py: f32| -> (i64, i64) {
        let lx = ((px - ox) * SCALE).round().clamp(0.0, w as f32) as i64;
        let ly = ((py - oy) * SCALE).round().clamp(0.0, h as f32) as i64;
        (lx, ly)
    };

    let _ = write!(
        out,
        r#"<a:custGeom><a:avLst/><a:gdLst/><a:ahLst/><a:cxnLst/><a:rect l="0" t="0" r="r" b="b"/><a:pathLst><a:path w="{w}" h="{h}">"#
    );

    for cmd in &shape.commands {
        match *cmd {
            PathCommand::MoveTo { x, y } => {
                let (lx, ly) = to_local(x, y);
                let _ = write!(out, r#"<a:moveTo><a:pt x="{lx}" y="{ly}"/></a:moveTo>"#);
            }
            PathCommand::LineTo { x, y } => {
                let (lx, ly) = to_local(x, y);
                let _ = write!(out, r#"<a:lnTo><a:pt x="{lx}" y="{ly}"/></a:lnTo>"#);
            }
            PathCommand::CubicTo {
                cx1,
                cy1,
                cx2,
                cy2,
                x,
                y,
            } => {
                let (l1x, l1y) = to_local(cx1, cy1);
                let (l2x, l2y) = to_local(cx2, cy2);
                let (lex, ley) = to_local(x, y);
                let _ = write!(
                    out,
                    r#"<a:cubicBezTo><a:pt x="{l1x}" y="{l1y}"/><a:pt x="{l2x}" y="{l2y}"/><a:pt x="{lex}" y="{ley}"/></a:cubicBezTo>"#
                );
            }
            PathCommand::Close => {
                out.push_str("<a:close/>");
            }
        }
    }

    out.push_str("</a:path></a:pathLst></a:custGeom>");
}

fn emit_solid_fill(out: &mut String, color: RgbaColor) {
    let hex = color.to_hex_rgb();
    if color.a < 255 {
        let alpha = color.to_ooxml_alpha();
        let _ = write!(
            out,
            r#"<a:solidFill><a:srgbClr val="{hex}"><a:alpha val="{alpha}"/></a:srgbClr></a:solidFill>"#
        );
    } else {
        let _ = write!(
            out,
            r#"<a:solidFill><a:srgbClr val="{hex}"/></a:solidFill>"#
        );
    }
}

fn emit_image_run(
    out: &mut String,
    img: &ImageElement,
    rel_id: &str,
    doc_pr_id: u64,
    rel_height: u64,
) {
    let x_emu = pt_to_emu_signed(img.bounds.x);
    let y_emu = pt_to_emu_signed(img.bounds.y);
    let cx = pt_to_emu_extent(img.bounds.width, 1);
    let cy = pt_to_emu_extent(img.bounds.height, 1);

    let _ = write!(
        out,
        r#"<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="{rel_height}" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="page"><wp:posOffset>{x_emu}</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>{y_emu}</wp:posOffset></wp:positionV><wp:extent cx="{cx}" cy="{cy}"/><wp:effectExtent l="0" t="0" r="0" b="0"/><wp:wrapNone/><wp:docPr id="{doc_pr_id}" name="Picture {doc_pr_id}"/><wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect="1"/></wp:cNvGraphicFramePr><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="{doc_pr_id}" name="Picture {doc_pr_id}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rel_id}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#
    );
}

fn emit_textbox_run(out: &mut String, tb: &PositionedTextBox, doc_pr_id: u64, rel_height: u64) {
    // Pad width slightly so font metric differences between PDF and Word don't cause awkward wrapping.
    let pad_w = (tb.bounds.width * 0.08).clamp(6.0, 24.0);
    let pad_h = 3.0_f32;
    let x_emu = pt_to_emu_signed(tb.bounds.x);
    let y_emu = pt_to_emu_signed((tb.bounds.y - 1.0).max(0.0));
    let cx = pt_to_emu_extent(tb.bounds.width + pad_w, 12_700);
    let cy = pt_to_emu_extent(tb.bounds.height + pad_h, 12_700);

    let _ = write!(
        out,
        r#"<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="{rel_height}" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="page"><wp:posOffset>{x_emu}</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>{y_emu}</wp:posOffset></wp:positionV><wp:extent cx="{cx}" cy="{cy}"/><wp:effectExtent l="0" t="0" r="0" b="0"/><wp:wrapNone/><wp:docPr id="{doc_pr_id}" name="TextBox {doc_pr_id}"/><wp:cNvGraphicFramePr/><a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><wps:wsp><wps:cNvSpPr txBox="1"/><wps:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/><a:ln><a:noFill/></a:ln></wps:spPr><wps:txbx><w:txbxContent>"#
    );

    for line in &tb.lines {
        out.push_str(
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>"#,
        );
        for span in &line.spans {
            let font_esc = escape_xml(&span.font_family);
            let color_hex = span.color.to_hex_rgb();
            let half_pt = (span.font_size_pt * 2.0).round().clamp(8.0, 400.0) as u32;
            let text_esc = escape_xml(&span.text);

            let _ = write!(
                out,
                r#"<w:r><w:rPr><w:rFonts w:ascii="{font_esc}" w:hAnsi="{font_esc}" w:cs="{font_esc}"/>"#
            );
            if span.bold {
                out.push_str("<w:b/>");
            }
            if span.italic {
                out.push_str("<w:i/>");
            }
            let _ = write!(
                out,
                r#"<w:color w:val="{color_hex}"/><w:sz w:val="{half_pt}"/><w:szCs w:val="{half_pt}"/></w:rPr><w:t xml:space="preserve">{text_esc}</w:t></w:r>"#
            );
        }
        out.push_str("</w:p>");
    }

    out.push_str(
        r#"</w:txbxContent></wps:txbx><wps:bodyPr lIns="0" tIns="0" rIns="0" bIns="0" wrap="square" anchor="t"><a:spAutoFit/></wps:bodyPr></wps:wsp></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#,
    );
}

/// Escapes XML special characters and strips invalid XML 1.0 control characters.
fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Valid XML 1.0 whitespace
            '\t' | '\n' | '\r' => out.push(ch),
            // Strip invalid XML 1.0 control chars
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

fn content_types_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
</Types>"#
}

fn root_rels_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#
}

fn document_rels_xml(media: &[MediaEntry]) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
"#,
    );
    for item in media {
        let _ = writeln!(
            xml,
            r#"  <Relationship Id="{}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="{}"/>"#,
            item.rel_id, item.target_in_word
        );
    }
    xml.push_str("</Relationships>");
    xml
}

fn styles_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault>
      <w:rPr>
        <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:cs="Calibri"/>
        <w:sz w:val="22"/>
        <w:szCs w:val="22"/>
      </w:rPr>
    </w:rPrDefault>
  </w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:name w:val="heading 1"/>
    <w:basedOn w:val="Normal"/>
    <w:rPr><w:b/><w:sz w:val="36"/><w:szCs w:val="36"/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading2">
    <w:name w:val="heading 2"/>
    <w:basedOn w:val="Normal"/>
    <w:rPr><w:b/><w:sz w:val="28"/><w:szCs w:val="28"/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading3">
    <w:name w:val="heading 3"/>
    <w:basedOn w:val="Normal"/>
    <w:rPr><w:b/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr>
  </w:style>
</w:styles>"#
}
