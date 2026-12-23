//! Pure PDF link model: safe link-target classification, rect hit-testing and
//! per-tab jump history over normalized page-relative link rectangles.
//! GPUI-free and pdfium-free; the links are produced by the omni-pane pdfium
//! worker (same split as [`crate::pdf_selection`]).

use crate::pdf_selection::SelectionRect;

/// Where a safe link annotation leads. Unsafe PDF actions (embedded
/// JavaScript, launch/file-execution triggers, non-web URIs) never classify —
/// the worker maps them to `None` and they are dropped at extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfLinkTarget {
    /// Jump to a zero-based page index within the same document.
    Internal(u32),
    /// Open an http/https URL in the in-app browser.
    External(String),
}

impl PdfLinkTarget {
    /// Classify a link annotation's raw parts. An internal destination that
    /// resolves inside the document wins; otherwise an external http/https URI
    /// is accepted. Everything else — JavaScript, launch, file, and non-web
    /// URI actions, plus destinations past the end of the document — yields
    /// `None`.
    pub fn classify(dest_page: Option<u32>, uri: Option<&str>, page_count: u32) -> Option<Self> {
        if let Some(page) = dest_page
            && page < page_count
        {
            return Some(Self::Internal(page));
        }
        let uri = uri?;
        let scheme_ok = {
            let lower = uri.to_ascii_lowercase();
            lower.starts_with("http://") || lower.starts_with("https://")
        };
        scheme_ok.then(|| Self::External(uri.to_owned()))
    }
}

/// One safe link annotation: its normalized page-relative rectangle (origin
/// top-left, matching [`crate::pdf_selection`]'s layout space) and its
/// classified target.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfLink {
    pub rect: SelectionRect,
    pub target: PdfLinkTarget,
}

/// Hover hint for a link target: internal jumps name the 1-based destination
/// page; external links show the URL.
pub fn link_hint(target: &PdfLinkTarget) -> String {
    match target {
        PdfLinkTarget::Internal(page) => format!("Go to page {}", page + 1),
        PdfLinkTarget::External(url) => url.clone(),
    }
}

/// Hit-test a page-relative point against a page's links: the first link
/// whose rect contains the point wins (annotations arrive in page order, so
/// earlier annotations behave as if drawn beneath later ones). Empty or
/// non-matching link sets yield `None`, which the viewer treats as "click
/// falls through to text selection".
pub fn hit_test_link(links: &[PdfLink], x: f32, y: f32) -> Option<usize> {
    links.iter().position(|link| {
        x >= link.rect.x
            && x <= link.rect.x + link.rect.w
            && y >= link.rect.y
            && y <= link.rect.y + link.rect.h
    })
}

/// Maximum entries kept per stack; pushing past the cap drops the oldest
/// (same policy as [`crate::dir_history::HISTORY_CAP`]).
pub const JUMP_HISTORY_CAP: usize = 50;

/// Per-tab internal jump history (Go Back / Go Forward) over zero-based page
/// indices. Every link or bookmark jump records the prior page; back and
/// forward moves swap pages across the stacks without recording themselves.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct JumpHistory {
    current: Option<u32>,
    /// Most-recent-first: the last element is the single-step back target.
    back: Vec<u32>,
    /// Next-first: the last element is the single-step forward target.
    forward: Vec<u32>,
}

impl JumpHistory {
    pub fn new(current: u32) -> Self {
        Self {
            current: Some(current),
            back: Vec::new(),
            forward: Vec::new(),
        }
    }

    pub fn current(&self) -> Option<u32> {
        self.current
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Record a jump to `page`. Same-page jumps are a no-op returning `false`;
    /// otherwise the prior current page lands on the back stack and any
    /// forward history is cleared. Returns `true` when navigation happened.
    pub fn visit(&mut self, page: u32) -> bool {
        if self.current == Some(page) {
            return false;
        }
        Self::push_capped(&mut self.back, self.current.replace(page));
        self.forward.clear();
        true
    }

    /// Single-step back; `None` on an empty stack.
    pub fn go_back(&mut self) -> Option<u32> {
        let target = self.back.pop()?;
        Self::push_capped(&mut self.forward, self.current.replace(target));
        self.current
    }

    /// Single-step forward; `None` on an empty stack.
    pub fn go_forward(&mut self) -> Option<u32> {
        let target = self.forward.pop()?;
        Self::push_capped(&mut self.back, self.current.replace(target));
        self.current
    }

    fn push_capped(stack: &mut Vec<u32>, page: Option<u32>) {
        let Some(page) = page else { return };
        stack.push(page);
        if stack.len() > JUMP_HISTORY_CAP {
            stack.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> SelectionRect {
        SelectionRect::new(x, y, w, h)
    }

    #[test]
    fn classify_prefers_resolving_internal_destinations() {
        assert_eq!(
            PdfLinkTarget::classify(Some(1), None, 3),
            Some(PdfLinkTarget::Internal(1))
        );
        // A destination wins even when a URI is also present on the action.
        assert_eq!(
            PdfLinkTarget::classify(Some(0), Some("https://example.com"), 3),
            Some(PdfLinkTarget::Internal(0))
        );
        // Destinations past the end of the document do not resolve.
        assert_eq!(PdfLinkTarget::classify(Some(3), None, 3), None);
    }

    #[test]
    fn classify_accepts_only_web_uris() {
        assert_eq!(
            PdfLinkTarget::classify(None, Some("https://example.com/doc"), 3),
            Some(PdfLinkTarget::External("https://example.com/doc".into()))
        );
        assert_eq!(
            PdfLinkTarget::classify(None, Some("http://example.com"), 3),
            Some(PdfLinkTarget::External("http://example.com".into()))
        );
        // Case-insensitive scheme match, original casing preserved.
        assert_eq!(
            PdfLinkTarget::classify(None, Some("HTTPS://EXAMPLE.COM"), 3),
            Some(PdfLinkTarget::External("HTTPS://EXAMPLE.COM".into()))
        );
    }

    #[test]
    fn classify_ignores_unsafe_and_non_web_actions() {
        // JavaScript, launch/file-execution and unsupported actions surface as
        // no URI and no resolvable destination.
        assert_eq!(PdfLinkTarget::classify(None, None, 3), None);
        // Non-web URIs are ignored outright.
        assert_eq!(
            PdfLinkTarget::classify(None, Some("javascript:alert(1)"), 3),
            None
        );
        assert_eq!(
            PdfLinkTarget::classify(None, Some("file:///etc/passwd"), 3),
            None
        );
        assert_eq!(PdfLinkTarget::classify(None, Some("mailto:a@b.c"), 3), None);
        assert_eq!(PdfLinkTarget::classify(None, Some("ftp://host/x"), 3), None);
        // Relative-looking garbage is not a web URI.
        assert_eq!(PdfLinkTarget::classify(None, Some("notaurl"), 3), None);
        // A launch-style empty URI is ignored.
        assert_eq!(PdfLinkTarget::classify(None, Some(""), 3), None);
    }

    #[test]
    fn hit_test_link_returns_first_containing_rect() {
        let links = vec![
            PdfLink {
                rect: rect(0.1, 0.1, 0.2, 0.05),
                target: PdfLinkTarget::Internal(1),
            },
            PdfLink {
                rect: rect(0.5, 0.5, 0.2, 0.05),
                target: PdfLinkTarget::External("https://example.com".into()),
            },
        ];
        assert_eq!(hit_test_link(&links, 0.15, 0.12), Some(0));
        assert_eq!(hit_test_link(&links, 0.6, 0.52), Some(1));
        // Corners are inclusive.
        assert_eq!(hit_test_link(&links, 0.3, 0.15), Some(0));
        // Outside every rect falls through.
        assert_eq!(hit_test_link(&links, 0.45, 0.45), None);
        assert_eq!(hit_test_link(&links, -0.1, 0.1), None);
        assert_eq!(hit_test_link(&links, 0.15, 0.9), None);
        assert_eq!(hit_test_link(&[], 0.5, 0.5), None);
    }

    #[test]
    fn hit_test_link_is_zoom_stable_via_normalized_rects() {
        // Rects are normalized page-relative, so the same point hits at any
        // zoom scale the same way the selection hit-test does.
        let links = vec![PdfLink {
            rect: rect(0.2, 0.2, 0.3, 0.05),
            target: PdfLinkTarget::Internal(1),
        }];
        assert_eq!(hit_test_link(&links, 0.35, 0.22), Some(0));
    }

    #[test]
    fn link_hint_names_pages_one_based_and_urls_verbatim() {
        assert_eq!(link_hint(&PdfLinkTarget::Internal(0)), "Go to page 1");
        assert_eq!(link_hint(&PdfLinkTarget::Internal(11)), "Go to page 12");
        assert_eq!(
            link_hint(&PdfLinkTarget::External("https://example.com".into())),
            "https://example.com"
        );
    }

    #[test]
    fn visit_pushes_prior_page_and_clears_forward() {
        let mut h = JumpHistory::new(0);
        assert!(h.visit(3));
        assert_eq!(h.current(), Some(3));
        assert!(h.can_go_back());
        assert!(!h.can_go_forward());
        h.visit(7);
        h.go_back(); // current 3, forward [7]
        assert!(h.can_go_forward());
        assert!(h.visit(9), "visiting a new page clears forward history");
        assert!(!h.can_go_forward());
        assert_eq!(h.current(), Some(9));
    }

    #[test]
    fn same_page_visit_is_a_no_op() {
        let mut h = JumpHistory::new(2);
        assert!(!h.visit(2));
        assert!(!h.can_go_back());
    }

    #[test]
    fn back_and_forward_round_trip_swapping_stacks() {
        let mut h = JumpHistory::new(0);
        h.visit(1);
        h.visit(2);
        assert_eq!(h.go_back(), Some(1));
        assert_eq!(h.current(), Some(1));
        assert!(h.can_go_forward());
        assert_eq!(h.go_forward(), Some(2));
        assert_eq!(h.current(), Some(2));
        assert_eq!(h.back.len(), 2);
        assert!(!h.can_go_forward());
    }

    #[test]
    fn empty_history_back_and_forward_are_none() {
        let mut h = JumpHistory::new(0);
        assert_eq!(h.go_back(), None);
        assert_eq!(h.go_forward(), None);
        assert_eq!(h.current(), Some(0));
    }

    #[test]
    fn stacks_cap_at_fifty_entries_dropping_the_oldest() {
        let mut h = JumpHistory::new(0);
        for page in 1..=60u32 {
            h.visit(page);
        }
        assert_eq!(h.back.len(), JUMP_HISTORY_CAP);
        // Oldest (page 0..9) dropped; back top is the prior page.
        assert_eq!(h.back.first(), Some(&10));
        assert_eq!(h.back.last(), Some(&59));
        // Forward side keeps the newest 50 after rewinding past its cap:
        // the prior current (60) plus pages 59..11, oldest dropped.
        for _ in 0..55 {
            h.go_back();
        }
        assert_eq!(h.forward.len(), JUMP_HISTORY_CAP);
        assert_eq!(h.forward.first(), Some(&60));
        assert_eq!(h.forward.last(), Some(&11));
    }
}
