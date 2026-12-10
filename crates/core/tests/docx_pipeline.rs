//! Integration tests verifying multi-page OCR layout reconstruction, cancellation,
//! sample PDF generation/handling, and valid `.docx` OOXML output.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use image::{ImageFormat, Rgb, RgbImage};
use pdf2word_core::{
    convert_pdf_with_engine, convert_rendered_pages_with_engine, discover_pdfium_library,
    docx_writer, BoundingBox, ConversionConfig, CoreError, CoreResult, DashStyle, ImageElement,
    LineCap, LineJoin, OcrEngine, OcrLanguage, PageContent, PageElement, PageLayout, PathCommand,
    PositionedTextBox, RectPt, RgbaColor, TextBox, TextLine, TextSpan, VectorShape,
};
use tokio_util::sync::CancellationToken;
use zip::ZipArchive;

struct MockMultiPageOcr;

impl OcrEngine for MockMultiPageOcr {
    fn recognize(&self, image: &RgbImage) -> CoreResult<Vec<TextBox>> {
        // Distinguish page 1 vs page 2 using the top-left marker pixel.
        let marker = image.get_pixel(0, 0)[0];
        if marker < 128 {
            // Page 1: Title + 2 paragraphs
            Ok(vec![
                TextBox {
                    bbox: BoundingBox::new(80.0, 40.0, 620.0, 80.0),
                    text: "Quarterly Engineering Report".to_string(),
                    confidence: 0.99,
                },
                TextBox {
                    bbox: BoundingBox::new(80.0, 120.0, 740.0, 142.0),
                    text: "Latency dropped by thirty percent".to_string(),
                    confidence: 0.98,
                },
                TextBox {
                    bbox: BoundingBox::new(80.0, 150.0, 720.0, 172.0),
                    text: "after streaming page rasterization.".to_string(),
                    confidence: 0.98,
                },
                TextBox {
                    bbox: BoundingBox::new(80.0, 220.0, 740.0, 242.0),
                    text: "Memory remains bounded on large PDFs.".to_string(),
                    confidence: 0.97,
                },
            ])
        } else {
            // Page 2: Two-column section (boxes supplied out of order)
            Ok(vec![
                TextBox {
                    bbox: BoundingBox::new(540.0, 120.0, 920.0, 142.0),
                    text: "Right column line one".to_string(),
                    confidence: 0.96,
                },
                TextBox {
                    bbox: BoundingBox::new(540.0, 150.0, 920.0, 172.0),
                    text: "Right column line two".to_string(),
                    confidence: 0.96,
                },
                TextBox {
                    bbox: BoundingBox::new(540.0, 180.0, 920.0, 202.0),
                    text: "Right column line three".to_string(),
                    confidence: 0.96,
                },
                TextBox {
                    bbox: BoundingBox::new(80.0, 40.0, 640.0, 74.0),
                    text: "Regional Breakdown".to_string(),
                    confidence: 0.99,
                },
                TextBox {
                    bbox: BoundingBox::new(80.0, 120.0, 450.0, 142.0),
                    text: "Left column line one".to_string(),
                    confidence: 0.97,
                },
                TextBox {
                    bbox: BoundingBox::new(80.0, 150.0, 450.0, 172.0),
                    text: "Left column line two".to_string(),
                    confidence: 0.97,
                },
                TextBox {
                    bbox: BoundingBox::new(80.0, 180.0, 450.0, 202.0),
                    text: "Left column line three".to_string(),
                    confidence: 0.97,
                },
            ])
        }
    }
}

fn synthetic_page(marker: u8) -> RgbImage {
    let mut img = RgbImage::from_pixel(1000, 1200, Rgb([255, 255, 255]));
    img.put_pixel(0, 0, Rgb([marker, 255, 255]));
    img
}

fn temp_test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pdf2word-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

/// Builds a minimal valid 2-page PDF document with accurate byte offsets in its xref table.
fn build_sample_two_page_pdf() -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");

    let mut offsets = Vec::new();
    let objects = [
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>\nendobj\n",
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >> /Contents 4 0 R >>\nendobj\n",
        "4 0 obj\n<< /Length 58 >>\nstream\nBT /F1 18 Tf 72 720 Td (Sample PDF Page One) Tj ET\nendstream\nendobj\n",
        "5 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>\nendobj\n",
        "6 0 obj\n<< /Length 58 >>\nstream\nBT /F1 18 Tf 72 720 Td (Sample PDF Page Two) Tj ET\nendstream\nendobj\n",
        "7 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    ];

    for obj in objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }

    let xref_offset = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for off in &offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
    );

    pdf
}

#[test]
fn generates_valid_multipage_docx_with_headings_columns_and_page_breaks() {
    let dir = temp_test_dir("docx-valid");
    let output_docx = dir.join("output.docx");

    let pages = vec![
        (1_usize, synthetic_page(10)),
        (2_usize, synthetic_page(220)),
    ];
    let cancel = CancellationToken::new();

    let layouts =
        convert_rendered_pages_with_engine(&pages, &output_docx, &MockMultiPageOcr, &cancel)
            .expect("rendered pages conversion should succeed");

    assert_eq!(layouts.len(), 2);
    assert!(output_docx.is_file());

    let file = File::open(&output_docx).expect("open generated docx");
    let mut archive = ZipArchive::new(file).expect("docx must be a valid zip archive");

    assert!(
        archive.by_name("[Content_Types].xml").is_ok(),
        "[Content_Types].xml must exist in docx archive"
    );

    let mut document_xml = String::new();
    archive
        .by_name("word/document.xml")
        .expect("word/document.xml must exist in docx archive")
        .read_to_string(&mut document_xml)
        .expect("read word/document.xml");

    assert!(document_xml.contains("Quarterly Engineering Report"));
    assert!(document_xml.contains("Heading1"));
    assert!(document_xml
        .contains("Latency dropped by thirty percent after streaming page rasterization."));
    assert!(document_xml.contains("Memory remains bounded on large PDFs."));
    assert!(
        document_xml.contains("<w:br w:type=\"page\"") || document_xml.contains("w:type=\"page\""),
        "expected explicit page break in word/document.xml, got: {document_xml}"
    );

    // Verify column reading order on page 2: left column precedes right column.
    let left_pos = document_xml
        .find("Left column line one Left column line two Left column line three")
        .expect("left column text missing");
    let right_pos = document_xml
        .find("Right column line one Right column line two Right column line three")
        .expect("right column text missing");
    assert!(
        left_pos < right_pos,
        "left column must precede right column in document.xml"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancellation_stops_before_writing_docx() {
    let dir = temp_test_dir("docx-cancel");
    let output_docx = dir.join("cancelled.docx");

    let pages = vec![(1_usize, synthetic_page(10))];
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result =
        convert_rendered_pages_with_engine(&pages, &output_docx, &MockMultiPageOcr, &cancel);
    assert!(matches!(result, Err(CoreError::Cancelled)));
    assert!(!output_docx.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sample_two_page_pdf_pipeline_handles_pdfium_gracefully_or_converts_end_to_end() {
    let dir = temp_test_dir("sample-pdf");
    let input_pdf = dir.join("sample-2page.pdf");
    let output_docx = dir.join("sample-2page.docx");
    std::fs::write(&input_pdf, build_sample_two_page_pdf()).expect("write sample 2-page pdf");

    let config = ConversionConfig::new(input_pdf, output_docx.clone(), OcrLanguage::English);
    let cancel = CancellationToken::new();
    let pdfium_status = discover_pdfium_library(None);

    let result = convert_pdf_with_engine(&config, &MockMultiPageOcr, &cancel, |_| {});

    if pdfium_status.available {
        let summary = result.expect("conversion with available PDFium should succeed");
        assert_eq!(summary.total_pdf_pages, 2);
        assert_eq!(summary.pages_processed, 2);
        assert!(output_docx.is_file());

        let file = File::open(&output_docx).expect("open sample-2page.docx");
        let mut archive = ZipArchive::new(file).expect("valid zip");
        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .expect("word/document.xml present")
            .read_to_string(&mut doc_xml)
            .expect("read xml");
        assert!(doc_xml.contains("w:type=\"page\""));
    } else {
        assert!(
            matches!(result, Err(CoreError::PdfiumNotFound { .. })),
            "expected graceful PdfiumNotFound when PDFium is absent, got: {result:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn writes_editable_shapes_lines_pictures_and_textboxes_to_docx() {
    let dir = temp_test_dir("docx-rich-elements");
    let output_docx = dir.join("rich.docx");

    // Encode a tiny 4x4 PNG picture
    let sample_img = RgbImage::from_pixel(4, 4, Rgb([30, 144, 255]));
    let mut png_cursor = std::io::Cursor::new(Vec::new());
    sample_img
        .write_to(&mut png_cursor, ImageFormat::Png)
        .expect("encode png");
    let png_bytes = png_cursor.into_inner();

    let page1_content = PageContent {
        page_number: 1,
        width_pt: 612.0,
        height_pt: 792.0,
        used_ocr: false,
        elements: vec![
            // 1. Filled + stroked rectangle
            PageElement::Shape(VectorShape {
                bounds: RectPt::new(50.0, 50.0, 200.0, 80.0),
                commands: vec![
                    PathCommand::MoveTo { x: 50.0, y: 50.0 },
                    PathCommand::LineTo { x: 250.0, y: 50.0 },
                    PathCommand::LineTo { x: 250.0, y: 130.0 },
                    PathCommand::LineTo { x: 50.0, y: 130.0 },
                    PathCommand::Close,
                ],
                fill: Some(RgbaColor::new(230, 240, 255, 200)),
                stroke: Some(RgbaColor::new(0, 80, 180, 255)),
                stroke_width_pt: 2.0,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                dash: DashStyle::Solid,
                z_index: 0,
            }),
            // 2. Straight dashed line
            PageElement::Shape(VectorShape {
                bounds: RectPt::new(50.0, 150.0, 400.0, 0.0),
                commands: vec![
                    PathCommand::MoveTo { x: 50.0, y: 150.0 },
                    PathCommand::LineTo { x: 450.0, y: 150.0 },
                ],
                fill: None,
                stroke: Some(RgbaColor::new(200, 0, 0, 255)),
                stroke_width_pt: 1.5,
                line_cap: LineCap::Butt,
                line_join: LineJoin::Miter,
                dash: DashStyle::Dash,
                z_index: 1,
            }),
            // 3. Custom freeform triangle with curve
            PageElement::Shape(VectorShape {
                bounds: RectPt::new(300.0, 50.0, 100.0, 80.0),
                commands: vec![
                    PathCommand::MoveTo { x: 350.0, y: 50.0 },
                    PathCommand::LineTo { x: 400.0, y: 130.0 },
                    PathCommand::CubicTo {
                        cx1: 380.0,
                        cy1: 120.0,
                        cx2: 320.0,
                        cy2: 120.0,
                        x: 300.0,
                        y: 130.0,
                    },
                    PathCommand::Close,
                ],
                fill: Some(RgbaColor::new(40, 180, 99, 255)),
                stroke: None,
                stroke_width_pt: 0.0,
                line_cap: LineCap::Butt,
                line_join: LineJoin::Miter,
                dash: DashStyle::Solid,
                z_index: 2,
            }),
            // 4. Embedded picture
            PageElement::Image(ImageElement {
                bounds: RectPt::new(50.0, 200.0, 180.0, 120.0),
                png_bytes: png_bytes.clone(),
                pixel_width: 4,
                pixel_height: 4,
                z_index: 3,
            }),
            // 5. Formatted editable text box
            PageElement::TextBox(PositionedTextBox {
                bounds: RectPt::new(60.0, 70.0, 180.0, 24.0),
                lines: vec![TextLine {
                    bounds: RectPt::new(60.0, 70.0, 180.0, 24.0),
                    spans: vec![TextSpan {
                        text: "Editable Title & Diagram".to_string(),
                        font_family: "Arial".to_string(),
                        font_size_pt: 16.0,
                        bold: true,
                        italic: false,
                        color: RgbaColor::new(20, 30, 40, 255),
                    }],
                }],
                z_index: 4,
            }),
        ],
    };

    // Page 2: Landscape page to test per-section page dimensions
    let page2_content = PageContent {
        page_number: 2,
        width_pt: 792.0,
        height_pt: 612.0,
        used_ocr: false,
        elements: vec![PageElement::TextBox(PositionedTextBox {
            bounds: RectPt::new(72.0, 72.0, 200.0, 20.0),
            lines: vec![TextLine {
                bounds: RectPt::new(72.0, 72.0, 200.0, 20.0),
                spans: vec![TextSpan {
                    text: "Landscape Page Two".to_string(),
                    font_family: "Calibri".to_string(),
                    font_size_pt: 14.0,
                    bold: false,
                    italic: true,
                    color: RgbaColor::BLACK,
                }],
            }],
            z_index: 0,
        })],
    };

    let pages = vec![
        PageLayout {
            page_number: 1,
            blocks: Vec::new(),
            plain_text: "Editable Title & Diagram".to_string(),
            elements: Some(page1_content),
        },
        PageLayout {
            page_number: 2,
            blocks: Vec::new(),
            plain_text: "Landscape Page Two".to_string(),
            elements: Some(page2_content),
        },
    ];

    docx_writer::write_docx(&pages, &output_docx).expect("rich docx should write cleanly");

    let file = File::open(&output_docx).expect("open rich.docx");
    let mut archive = ZipArchive::new(file).expect("valid zip archive");

    // Verify embedded PNG media exists and matches original bytes
    let mut extracted_png = Vec::new();
    archive
        .by_name("word/media/image1.png")
        .expect("word/media/image1.png must exist")
        .read_to_end(&mut extracted_png)
        .expect("read image1.png");
    assert_eq!(extracted_png, png_bytes);

    // Verify relationship file links image1.png
    let mut rels_xml = String::new();
    archive
        .by_name("word/_rels/document.xml.rels")
        .expect("document.xml.rels must exist")
        .read_to_string(&mut rels_xml)
        .expect("read rels");
    assert!(rels_xml.contains("media/image1.png"));

    // Verify document.xml contains editable shapes, line, custom path, picture, textboxes, and landscape section
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .expect("word/document.xml must exist")
        .read_to_string(&mut doc_xml)
        .expect("read document.xml");

    assert!(
        doc_xml.contains(r#"prst="rect""#),
        "missing rectangle shape"
    );
    assert!(doc_xml.contains(r#"prst="line""#), "missing line shape");
    assert!(
        doc_xml.contains("<a:custGeom>"),
        "missing custom freeform geometry"
    );
    assert!(
        doc_xml.contains("<a:cubicBezTo>"),
        "missing cubic bezier curve"
    );
    assert!(
        doc_xml.contains(r#"<a:prstDash val="dash"/>"#),
        "missing dash style"
    );
    assert!(doc_xml.contains("<pic:pic>"), "missing embedded picture");
    assert!(doc_xml.contains(r#"txBox="1""#), "missing editable textbox");
    assert!(
        doc_xml.contains("Editable Title &amp; Diagram"),
        "missing XML-escaped text"
    );
    assert!(
        doc_xml.contains("Landscape Page Two"),
        "missing page 2 text"
    );
    assert!(
        doc_xml.contains(r#"w:orient="landscape""#),
        "missing landscape page orientation"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Builds a minimal valid 1-page PDF containing a filled vector rectangle, a stroked vector line,
/// and native text to verify end-to-end PDFium object extraction into editable DOCX elements.
fn build_vector_and_text_pdf() -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");

    let content_stream = concat!(
        "0.2 0.4 0.8 rg 72 600 200 60 re f\n",
        "0.8 0.1 0.1 RG 2 w 72 560 m 400 560 l S\n",
        "BT /F1 16 Tf 0 0 0 rg 72 700 Td (Vector Shapes Heading) Tj ET\n",
    );
    let obj4 = format!(
        "4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
        content_stream.len(),
        content_stream
    );

    let objects = [
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_string(),
        obj4,
        "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
    ];

    let mut offsets = Vec::new();
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }

    let xref_offset = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for off in &offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

#[test]
fn extracts_vector_shapes_lines_and_text_from_pdf_end_to_end() {
    let pdfium_status = discover_pdfium_library(None);
    if !pdfium_status.available {
        return;
    }

    let dir = temp_test_dir("vector-pdf-e2e");
    let input_pdf = dir.join("vector-sample.pdf");
    let output_docx = dir.join("vector-sample.docx");
    std::fs::write(&input_pdf, build_vector_and_text_pdf()).expect("write vector pdf");

    let config = ConversionConfig::new(input_pdf, output_docx.clone(), OcrLanguage::English);
    let cancel = CancellationToken::new();
    let summary = convert_pdf_with_engine(&config, &MockMultiPageOcr, &cancel, |_| {})
        .expect("vector pdf conversion should succeed");
    assert_eq!(summary.pages_processed, 1);

    let file = File::open(&output_docx).expect("open vector-sample.docx");
    let mut archive = ZipArchive::new(file).expect("valid zip");
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .expect("word/document.xml present")
        .read_to_string(&mut doc_xml)
        .expect("read xml");

    assert!(
        doc_xml.contains(r#"prst="rect""#),
        "expected extracted rectangle in DOCX"
    );
    assert!(
        doc_xml.contains(r#"prst="line""#),
        "expected extracted line in DOCX"
    );
    assert!(
        doc_xml.contains("Vector Shapes Heading"),
        "expected native PDF text in DOCX"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
