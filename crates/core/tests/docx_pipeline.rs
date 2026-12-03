//! Integration tests verifying multi-page OCR layout reconstruction, cancellation,
//! sample PDF generation/handling, and valid `.docx` OOXML output.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use image::{Rgb, RgbImage};
use pdf2word_core::{
    convert_pdf_with_engine, convert_rendered_pages_with_engine, discover_pdfium_library,
    BoundingBox, ConversionConfig, CoreError, CoreResult, OcrEngine, OcrLanguage, TextBox,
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
    for off in offsets {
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
