//! Native Rust PaddleOCR ONNX inference adapter backed by `oar-ocr`.

use image::RgbImage;
use oar_ocr::oarocr::{OAROCRBuilder, OAROCR};

use crate::error::{CoreError, CoreResult};
use crate::models::ModelPaths;
use crate::ocr::{BoundingBox, OcrEngine, TextBox};

/// Native PaddleOCR engine running ONNX Runtime inference via `oar-ocr`.
pub struct PaddleOcrEngine {
    inner: OAROCR,
}

impl PaddleOcrEngine {
    /// Initializes detection, optional line orientation classification, and recognition models.
    pub fn from_model_paths(paths: &ModelPaths) -> CoreResult<Self> {
        let mut builder = OAROCRBuilder::new(&paths.det, &paths.rec, &paths.dict)
            .image_batch_size(1)
            .region_batch_size(8);

        if let Some(cls_path) = &paths.cls {
            builder = builder.with_text_line_orientation_classification(cls_path);
        }

        let inner = builder
            .build()
            .map_err(|err| CoreError::OcrInitFailed(err.to_string()))?;

        Ok(Self { inner })
    }
}

impl OcrEngine for PaddleOcrEngine {
    fn recognize(&self, image: &RgbImage) -> CoreResult<Vec<TextBox>> {
        let results = self.inner.predict(vec![image.clone()]).map_err(|err| {
            CoreError::OcrInferenceFailed {
                page: 0,
                message: err.to_string(),
            }
        })?;

        let Some(page_result) = results.into_iter().next() else {
            return Ok(Vec::new());
        };

        let mut boxes = Vec::with_capacity(page_result.text_regions.len());
        for region in page_result.text_regions {
            let Some(text) = region.text else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }

            let points: Vec<(f32, f32)> = region
                .bounding_box
                .points
                .iter()
                .map(|p| (p.x, p.y))
                .collect();
            let Some(bbox) = BoundingBox::from_points(&points) else {
                continue;
            };

            boxes.push(TextBox {
                bbox,
                text: trimmed.to_string(),
                confidence: region.confidence.unwrap_or(1.0),
            });
        }

        Ok(boxes)
    }
}
