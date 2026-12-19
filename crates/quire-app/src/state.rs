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
}
