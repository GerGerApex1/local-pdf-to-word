//! `.docx` document writer powered by `docx-rs`.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use docx_rs::{BreakType, Docx, Paragraph, Run, RunFonts};

use crate::error::{CoreError, CoreResult};
use crate::layout::{BlockKind, PageLayout};

/// Writes reconstructed page layouts to an editable Word `.docx` document,
/// preserving explicit page breaks between source PDF pages.
pub fn write_docx(pages: &[PageLayout], output_path: &Path) -> CoreResult<()> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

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
