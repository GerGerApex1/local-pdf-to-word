//! Page range parser supporting expressions like `"1-5, 8"`.

use std::collections::BTreeSet;

use crate::error::{CoreError, CoreResult};

/// Parses an optional 1-based page range specification (for example `"1-5, 8"`) into a sorted,
/// deduplicated list of 1-based page numbers.
///
/// When `spec` is `None` or whitespace-only, all pages `1..=total_pages` are returned.
pub fn parse_page_range(spec: Option<&str>, total_pages: usize) -> CoreResult<Vec<usize>> {
    if total_pages == 0 {
        return Err(CoreError::InvalidPageRange(
            "PDF contains zero pages".to_string(),
        ));
    }

    let Some(raw) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((1..=total_pages).collect());
    };

    let mut pages = BTreeSet::new();

    for token in raw.split(',') {
        let part = token.trim();
        if part.is_empty() {
            return Err(CoreError::InvalidPageRange(format!(
                "Empty segment in page range '{raw}'"
            )));
        }

        if let Some((start_str, end_str)) = part.split_once('-') {
            let start = parse_single_page(start_str.trim(), total_pages, raw)?;
            let end = parse_single_page(end_str.trim(), total_pages, raw)?;
            if start > end {
                return Err(CoreError::InvalidPageRange(format!(
                    "Reversed range '{part}' in '{raw}'"
                )));
            }
            for page in start..=end {
                pages.insert(page);
            }
        } else {
            let page = parse_single_page(part, total_pages, raw)?;
            pages.insert(page);
        }
    }

    if pages.is_empty() {
        return Err(CoreError::InvalidPageRange(
            "Page range selected zero pages".to_string(),
        ));
    }

    Ok(pages.into_iter().collect())
}

fn parse_single_page(token: &str, total_pages: usize, full_spec: &str) -> CoreResult<usize> {
    if token.is_empty() {
        return Err(CoreError::InvalidPageRange(format!(
            "Missing page number in '{full_spec}'"
        )));
    }

    let page: usize = token.parse().map_err(|_| {
        CoreError::InvalidPageRange(format!("Invalid page number '{token}' in '{full_spec}'"))
    })?;

    if page == 0 {
        return Err(CoreError::InvalidPageRange(
            "Page numbers are 1-based and cannot be 0".to_string(),
        ));
    }

    if page > total_pages {
        return Err(CoreError::InvalidPageRange(format!(
            "Page {page} exceeds document page count ({total_pages})"
        )));
    }

    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::parse_page_range;
    use crate::error::CoreError;

    #[test]
    fn defaults_to_all_pages_when_none_or_blank() {
        assert_eq!(parse_page_range(None, 4).ok(), Some(vec![1, 2, 3, 4]));
        assert_eq!(parse_page_range(Some("   "), 3).ok(), Some(vec![1, 2, 3]));
    }

    #[test]
    fn parses_ranges_and_deduplicates_in_sorted_order() {
        assert_eq!(
            parse_page_range(Some("8, 1-3, 2, 5-6"), 10).ok(),
            Some(vec![1, 2, 3, 5, 6, 8])
        );
    }

    #[test]
    fn rejects_invalid_or_out_of_bounds_ranges() {
        assert!(matches!(
            parse_page_range(Some("0-2"), 5),
            Err(CoreError::InvalidPageRange(_))
        ));
        assert!(matches!(
            parse_page_range(Some("4-2"), 5),
            Err(CoreError::InvalidPageRange(_))
        ));
        assert!(matches!(
            parse_page_range(Some("1-6"), 5),
            Err(CoreError::InvalidPageRange(_))
        ));
        assert!(matches!(
            parse_page_range(Some("1,,3"), 5),
            Err(CoreError::InvalidPageRange(_))
        ));
        assert!(matches!(
            parse_page_range(Some("1-"), 5),
            Err(CoreError::InvalidPageRange(_))
        ));
        assert!(matches!(
            parse_page_range(Some("abc"), 5),
            Err(CoreError::InvalidPageRange(_))
        ));
        assert!(matches!(
            parse_page_range(None, 0),
            Err(CoreError::InvalidPageRange(_))
        ));
    }
}
