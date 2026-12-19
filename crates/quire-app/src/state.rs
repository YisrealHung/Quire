#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AppTheme {
    Light,
    Dark,
}

impl AppTheme {
    pub fn toggle(self) -> Self {
        match self {
            AppTheme::Light => AppTheme::Dark,
            AppTheme::Dark => AppTheme::Light,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AppTheme::Light => "Dark",
            AppTheme::Dark => "Light",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SidebarTab {
    Pages,
    Inspector,
}

const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 4.0;
const BASE_DPI: f32 = 110.0;
const ZOOM_STEP: f32 = 0.25;

pub const VIEWPORT_PAD_Y: f32 = 24.0;
pub const VIEWPORT_PAD_X: f32 = 24.0;
pub const PAGE_GAP: f32 = 16.0;
pub const THUMB_SLOT_HEIGHT: f32 = 152.0;
pub const THUMB_GAP: f32 = 10.0;
pub const THUMB_STRIDE: f32 = THUMB_SLOT_HEIGHT + THUMB_GAP;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct PageLayout {
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug, Default)]
pub struct DocumentLayout {
    pub pages: Vec<PageLayout>,
    pub total_height: f32,
    pub max_width: f32,
}

impl DocumentLayout {
    pub fn from_page_points(page_sizes_pt: &[(f32, f32)], dpi: f32) -> Self {
        if page_sizes_pt.is_empty() {
            return Self::default();
        }
        let scale = (dpi / 72.0).max(0.05);
        let mut pages = Vec::with_capacity(page_sizes_pt.len());
        let mut y = VIEWPORT_PAD_Y;
        let mut max_width = 0.0f32;

        for (idx, &(w_pt, h_pt)) in page_sizes_pt.iter().enumerate() {
            let width = (w_pt * scale).round().max(1.0);
            let height = (h_pt * scale).round().max(1.0);
            pages.push(PageLayout { y, width, height });
            max_width = max_width.max(width);
            y += height;
            if idx + 1 < page_sizes_pt.len() {
                y += PAGE_GAP;
            }
        }

        let total_height = y + VIEWPORT_PAD_Y;
        Self {
            pages,
            total_height,
            max_width,
        }
    }

    pub fn visible_range(&self, scroll_y: f32, viewport_h: f32) -> Option<(usize, usize)> {
        if self.pages.is_empty() {
            return None;
        }
        let top = scroll_y.max(0.0);
        let bottom = top + viewport_h.max(1.0);

        let first = self
            .pages
            .partition_point(|p| p.y + p.height < top)
            .min(self.pages.len() - 1);
        let last_exclusive = self.pages.partition_point(|p| p.y <= bottom);
        let last = last_exclusive.saturating_sub(1).max(first).min(self.pages.len() - 1);
        Some((first, last))
    }

    pub fn current_page_for_scroll(&self, scroll_y: f32, viewport_h: f32) -> usize {
        if self.pages.is_empty() {
            return 0;
        }
        let mid_y = scroll_y.max(0.0) + viewport_h.max(1.0) * 0.4;
        self.pages
            .partition_point(|p| p.y + p.height < mid_y)
            .min(self.pages.len() - 1)
    }

    pub fn page_scroll_y(&self, page_index: usize) -> f32 {
        self.pages
            .get(page_index)
            .map(|p| (p.y - VIEWPORT_PAD_Y).max(0.0))
            .unwrap_or(0.0)
    }

    pub fn sidebar_visible_range(
        page_count: usize,
        scroll_y: f32,
        viewport_h: f32,
    ) -> Option<(usize, usize)> {
        if page_count == 0 {
            return None;
        }
        let top = scroll_y.max(0.0);
        let bottom = top + viewport_h.max(1.0);
        let first = (top / THUMB_STRIDE).floor() as usize;
        let last = (bottom / THUMB_STRIDE).ceil() as usize;
        let start = first.saturating_sub(3).min(page_count - 1);
        let end = (last + 3).min(page_count - 1);
        Some((start, end))
    }
}

#[derive(Clone, Debug)]
pub struct ViewerState {
    pub doc_title: Option<String>,
    pub page_count: usize,
    pub current_page: usize,
    pub zoom: f32,
    pub sidebar_open: bool,
    pub sidebar_tab: SidebarTab,
    pub theme: AppTheme,
    pub status_message: Option<String>,
}

impl Default for ViewerState {
    fn default() -> Self {
        Self {
            doc_title: None,
            page_count: 0,
            current_page: 0,
            zoom: 1.0,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Pages,
            theme: AppTheme::Dark,
            status_message: None,
        }
    }
}

impl ViewerState {
    pub fn open_metadata(&mut self, title: String, page_count: usize) {
        self.doc_title = Some(title);
        self.page_count = page_count;
        self.current_page = 0;
        self.zoom = 1.0;
        self.status_message = None;
    }

    pub fn has_document(&self) -> bool {
        self.page_count > 0 && self.doc_title.is_some()
    }

    pub fn prev_page(&mut self) -> bool {
        if self.current_page > 0 {
            self.current_page -= 1;
            true
        } else {
            false
        }
    }

    pub fn next_page(&mut self) -> bool {
        if self.page_count > 0 && self.current_page + 1 < self.page_count {
            self.current_page += 1;
            true
        } else {
            false
        }
    }

    pub fn goto_page(&mut self, idx: usize) -> bool {
        if self.page_count == 0 {
            return false;
        }
        let clamped = idx.min(self.page_count - 1);
        if clamped != self.current_page {
            self.current_page = clamped;
            true
        } else {
            false
        }
    }

    pub fn zoom_in(&mut self) -> bool {
        let next = (self.zoom + ZOOM_STEP).min(MAX_ZOOM);
        if (next - self.zoom).abs() > f32::EPSILON {
            self.zoom = (next * 100.0).round() / 100.0;
            true
        } else {
            false
        }
    }

    pub fn zoom_out(&mut self) -> bool {
        let next = (self.zoom - ZOOM_STEP).max(MIN_ZOOM);
        if (next - self.zoom).abs() > f32::EPSILON {
            self.zoom = (next * 100.0).round() / 100.0;
            true
        } else {
            false
        }
    }

    pub fn reset_zoom(&mut self) -> bool {
        if (self.zoom - 1.0).abs() > f32::EPSILON {
            self.zoom = 1.0;
            true
        } else {
            false
        }
    }

    pub fn effective_dpi(&self) -> f32 {
        (BASE_DPI * self.zoom).clamp(BASE_DPI * MIN_ZOOM, BASE_DPI * MAX_ZOOM)
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_open = !self.sidebar_open;
    }

    pub fn toggle_theme(&mut self) {
        self.theme = self.theme.toggle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_navigation_bounds() {
        let mut s = ViewerState::default();
        assert!(!s.prev_page());
        assert!(!s.next_page());
        assert!(!s.goto_page(2));

        s.open_metadata("test.pdf".into(), 3);
        assert!(s.has_document());
        assert_eq!(s.current_page, 0);
        assert!(!s.prev_page());
        assert!(s.next_page());
        assert_eq!(s.current_page, 1);
        assert!(s.goto_page(99));
        assert_eq!(s.current_page, 2);
        assert!(!s.next_page());
        assert!(!s.goto_page(2));
    }

    #[test]
    fn zoom_clamping_and_dpi() {
        let mut s = ViewerState::default();
        assert_eq!(s.effective_dpi(), 110.0);
        for _ in 0..30 {
            s.zoom_in();
        }
        assert_eq!(s.zoom, MAX_ZOOM);
        assert_eq!(s.effective_dpi(), 440.0);
        for _ in 0..30 {
            s.zoom_out();
        }
        assert_eq!(s.zoom, MIN_ZOOM);
        assert_eq!(s.effective_dpi(), 27.5);
        assert!(s.reset_zoom());
        assert_eq!(s.zoom, 1.0);
        assert!(!s.reset_zoom());
    }

    #[test]
    fn sidebar_and_theme_toggles() {
        let mut s = ViewerState::default();
        assert!(s.sidebar_open);
        s.toggle_sidebar();
        assert!(!s.sidebar_open);
        assert_eq!(s.theme, AppTheme::Dark);
        s.toggle_theme();
        assert_eq!(s.theme, AppTheme::Light);
    }

    #[test]
    fn document_layout_positions_and_virtualization() {
        let sizes = vec![(72.0, 144.0), (144.0, 216.0), (72.0, 72.0)];
        let layout = DocumentLayout::from_page_points(&sizes, 72.0);
        assert_eq!(layout.pages.len(), 3);
        assert_eq!(layout.pages[0], PageLayout { y: VIEWPORT_PAD_Y, width: 72.0, height: 144.0 });
        assert_eq!(
            layout.pages[1],
            PageLayout {
                y: VIEWPORT_PAD_Y + 144.0 + PAGE_GAP,
                width: 144.0,
                height: 216.0
            }
        );
        assert_eq!(
            layout.pages[2],
            PageLayout {
                y: VIEWPORT_PAD_Y + 144.0 + PAGE_GAP + 216.0 + PAGE_GAP,
                width: 72.0,
                height: 72.0
            }
        );
        assert_eq!(layout.max_width, 144.0);
        assert_eq!(
            layout.total_height,
            VIEWPORT_PAD_Y * 2.0 + 144.0 + 216.0 + 72.0 + PAGE_GAP * 2.0
        );

        assert_eq!(layout.visible_range(0.0, 100.0), Some((0, 0)));
        assert_eq!(layout.visible_range(0.0, 250.0), Some((0, 1)));
        assert_eq!(layout.visible_range(400.0, 200.0), Some((1, 2)));
        assert_eq!(layout.current_page_for_scroll(0.0, 100.0), 0);
        assert_eq!(layout.current_page_for_scroll(200.0, 100.0), 1);
        assert_eq!(layout.current_page_for_scroll(380.0, 200.0), 2);
        assert_eq!(layout.page_scroll_y(0), 0.0);
        assert_eq!(layout.page_scroll_y(1), 144.0 + PAGE_GAP);

        // Verify spacer height invariance across every (start, end) window
        for start in 0..layout.pages.len() {
            for end in start..layout.pages.len() {
                let top_spacer = layout.pages[start].y;
                let mid_sum: f32 = (start..=end).map(|i| layout.pages[i].height).sum();
                let gaps = (end - start) as f32 * PAGE_GAP;
                let bottom_spacer =
                    (layout.total_height - (layout.pages[end].y + layout.pages[end].height)).max(0.0);
                assert!((top_spacer + mid_sum + gaps + bottom_spacer - layout.total_height).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn sidebar_visible_range_bounds() {
        assert_eq!(DocumentLayout::sidebar_visible_range(0, 0.0, 500.0), None);
        assert_eq!(DocumentLayout::sidebar_visible_range(500, 0.0, 400.0), Some((0, 6)));
        let r = DocumentLayout::sidebar_visible_range(500, THUMB_STRIDE * 100.0, 400.0).unwrap();
        assert_eq!(r.0, 97);
        assert_eq!(r.1, 106);
        let tail = DocumentLayout::sidebar_visible_range(10, THUMB_STRIDE * 20.0, 400.0).unwrap();
        assert_eq!(tail, (9, 9));
    }
}
