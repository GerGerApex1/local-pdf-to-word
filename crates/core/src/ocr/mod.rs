//! Swappable OCR engine abstraction and PaddleOCR adapter.

pub mod paddle;

use image::RgbImage;
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;

pub use paddle::PaddleOcrEngine;

/// Axis-aligned bounding box in pixel coordinates of the rendered page image.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundingBox {
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
}

impl BoundingBox {
    /// Creates an axis-aligned bounding box, normalizing reversed min/max coordinates.
    #[must_use]
    pub fn new(x_min: f32, y_min: f32, x_max: f32, y_max: f32) -> Self {
        Self {
            x_min: x_min.min(x_max),
            y_min: y_min.min(y_max),
            x_max: x_min.max(x_max),
            y_max: y_min.max(y_max),
        }
    }

    /// Computes an axis-aligned bounding box enclosing a polygon's vertices.
    #[must_use]
    pub fn from_points(points: &[(f32, f32)]) -> Option<Self> {
        let mut iter = points.iter().copied();
        let (first_x, first_y) = iter.next()?;
        let mut x_min = first_x;
        let mut y_min = first_y;
        let mut x_max = first_x;
        let mut y_max = first_y;

        for (x, y) in iter {
            x_min = x_min.min(x);
            y_min = y_min.min(y);
            x_max = x_max.max(x);
            y_max = y_max.max(y);
        }

        Some(Self {
            x_min,
            y_min,
            x_max,
            y_max,
        })
    }

    /// Bounding-box width in pixels.
    #[must_use]
    pub fn width(&self) -> f32 {
        (self.x_max - self.x_min).max(0.0)
    }

    /// Bounding-box height in pixels.
    #[must_use]
    pub fn height(&self) -> f32 {
        (self.y_max - self.y_min).max(0.0)
    }

    /// Horizontal midpoint in pixels.
    #[must_use]
    pub fn center_x(&self) -> f32 {
        (self.x_min + self.x_max) * 0.5
    }

    /// Vertical midpoint in pixels.
    #[must_use]
    pub fn center_y(&self) -> f32 {
        (self.y_min + self.y_max) * 0.5
    }
}

/// Recognized text fragment paired with its bounding box and confidence score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextBox {
    pub bbox: BoundingBox,
    pub text: String,
    pub confidence: f32,
}

/// Pluggable OCR backend trait so inference engines can be swapped or mocked in tests.
pub trait OcrEngine: Send + Sync {
    /// Runs text detection and recognition on a single RGB page image.
    fn recognize(&self, image: &RgbImage) -> CoreResult<Vec<TextBox>>;
}
