#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod state;
mod theme;
mod view;

use iced::keyboard::{self, Key, Modifiers};
use iced::widget::image;
use iced::widget::operation::{self, AbsoluteOffset};
use iced::widget::scrollable;
use iced::{Element, Event, Size, Subscription, Task, Theme, event, window};
use quire_engine::{PdfDocument, RenderOptions, RenderWorker, build_sample_pdf};
use state::{AppTheme, DocumentLayout, SidebarTab, VIEWPORT_PAD_Y, ViewerState};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use view::{CachedPageHandle, PageInspectorData};

const THUMB_DPI: f32 = 32.0;
const PAGE_CACHE_LIMIT: usize = 24;
const THUMB_CACHE_LIMIT: usize = 80;
const DEFAULT_VIEWPORT_W: f32 = 1020.0;
const DEFAULT_VIEWPORT_H: f32 = 800.0;
const DEFAULT_SIDEBAR_H: f32 = 760.0;
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/quire-64.png");

fn load_window_icon() -> Option<window::Icon> {
    let img =
        ::image::load_from_memory_with_format(APP_ICON_PNG, ::image::ImageFormat::Png).ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    window::icon::from_rgba(rgba.into_raw(), width, height).ok()
}

pub fn main() -> iced::Result {
    iced::application(boot, App::update, App::view)
        .title(App::title)
        .theme(App::theme)
        .subscription(App::subscription)
        .window(window::Settings {
            size: iced::Size::new(1280.0, 860.0),
            icon: load_window_icon(),
            ..window::Settings::default()
        })
        .run()
}

fn boot() -> (App, Task<Message>) {
    let mut app = App::default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first() {
        if first == "--sample" {
            return (app, Task::done(Message::LoadSample));
        }
        let path = PathBuf::from(first);
        if path.exists() {
            return (app, Task::done(Message::OpenPath(path)));
        }
        app.state.status_message = Some(format!("File not found: {}", path.display()));
    }
    (app, Task::none())
}

struct App {
    state: ViewerState,
    doc: Option<Arc<PdfDocument>>,
    page_worker: Option<Arc<RenderWorker>>,
    thumb_worker: Option<Arc<RenderWorker>>,
    page_sizes_pt: Vec<(f32, f32)>,
    layout: DocumentLayout,
    viewport_scroll_y: f32,
    viewport_width: f32,
    viewport_height: f32,
    sidebar_scroll_y: f32,
    sidebar_height: f32,
    page_handles: HashMap<usize, CachedPageHandle>,
    pages_pending: HashSet<(usize, u32)>,
    page_inspectors: HashMap<usize, PageInspectorData>,
    thumbnails: HashMap<usize, image::Handle>,
    thumbnails_pending: HashSet<usize>,
    doc_id: u64,
}

impl Default for App {
    fn default() -> Self {
        Self {
            state: ViewerState::default(),
            doc: None,
            page_worker: None,
            thumb_worker: None,
            page_sizes_pt: Vec::new(),
            layout: DocumentLayout::default(),
            viewport_scroll_y: 0.0,
            viewport_width: DEFAULT_VIEWPORT_W,
            viewport_height: DEFAULT_VIEWPORT_H,
            sidebar_scroll_y: 0.0,
            sidebar_height: DEFAULT_SIDEBAR_H,
            page_handles: HashMap::new(),
            pages_pending: HashSet::new(),
            page_inspectors: HashMap::new(),
            thumbnails: HashMap::new(),
            thumbnails_pending: HashSet::new(),
            doc_id: 0,
        }
    }
}

#[derive(Debug, Clone)]
enum Message {
    OpenFileDialog,
    FilePicked(Option<PathBuf>),
    OpenPath(PathBuf),
    LoadSample,
    PrevPage,
    NextPage,
    GotoPage(usize),
    ZoomIn,
    ZoomOut,
    ResetZoom,
    ToggleSidebar,
    SetSidebarTab(SidebarTab),
    ToggleTheme,
    ViewportScrolled(scrollable::Viewport),
    SidebarScrolled(scrollable::Viewport),
    WindowResized(Size),
    KeyPressed(Key, Modifiers),
    PageRendered {
        doc_id: u64,
        page_index: usize,
        dpi_tenths: u32,
        result: Result<(image::Handle, PageInspectorData), String>,
    },
    ThumbnailRendered {
        doc_id: u64,
        page_index: usize,
        result: Result<image::Handle, String>,
    },
}

fn filter_event(event: Event, status: event::Status, _window: window::Id) -> Option<Message> {
    match event {
        Event::Window(window::Event::FileDropped(path)) => {
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
            {
                Some(Message::OpenPath(path))
            } else {
                None
            }
        }
        Event::Window(window::Event::Resized(size)) => Some(Message::WindowResized(size)),
        Event::Keyboard(keyboard::Event::KeyPressed {
            key, modifiers, ..
        }) if status == event::Status::Ignored => Some(Message::KeyPressed(key, modifiers)),
        _ => None,
    }
}

fn dpi_to_tenths(dpi: f32) -> u32 {
    (dpi.max(1.0) * 10.0).round() as u32
}

impl App {
    fn title(&self) -> String {
        match &self.state.doc_title {
            Some(t) => format!("{t} — Quire"),
            None => "Quire".to_string(),
        }
    }

    fn theme(&self) -> Theme {
        match self.state.theme {
            AppTheme::Light => Theme::Light,
            AppTheme::Dark => Theme::Dark,
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        event::listen_with(filter_event)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OpenFileDialog => Task::perform(
                async {
                    rfd::FileDialog::new()
                        .add_filter("PDF Documents", &["pdf"])
                        .pick_file()
                },
                Message::FilePicked,
            ),
            Message::FilePicked(Some(path)) => self.load_file(path),
            Message::FilePicked(None) => Task::none(),
            Message::OpenPath(path) => self.load_file(path),
            Message::LoadSample => match PdfDocument::from_bytes(build_sample_pdf()) {
                Ok(doc) => self.install_document("sample.pdf".to_string(), doc),
                Err(e) => {
                    self.state.status_message = Some(format!("Failed to load sample: {e}"));
                    Task::none()
                }
            },
            Message::PrevPage => {
                if self.state.prev_page() {
                    self.jump_to_current_page()
                } else {
                    Task::none()
                }
            }
            Message::NextPage => {
                if self.state.next_page() {
                    self.jump_to_current_page()
                } else {
                    Task::none()
                }
            }
            Message::GotoPage(idx) => {
                if self.state.goto_page(idx) {
                    self.jump_to_current_page()
                } else {
                    Task::none()
                }
            }
            Message::ZoomIn => self.apply_zoom_change(ViewerState::zoom_in),
            Message::ZoomOut => self.apply_zoom_change(ViewerState::zoom_out),
            Message::ResetZoom => self.apply_zoom_change(ViewerState::reset_zoom),
            Message::ToggleSidebar => {
                self.state.toggle_sidebar();
                if self.state.sidebar_open && self.state.sidebar_tab == SidebarTab::Pages {
                    self.schedule_visible_thumbnails()
                } else {
                    Task::none()
                }
            }
            Message::SetSidebarTab(tab) => {
                self.state.sidebar_tab = tab;
                if tab == SidebarTab::Pages {
                    self.schedule_visible_thumbnails()
                } else {
                    Task::none()
                }
            }
            Message::ToggleTheme => {
                self.state.toggle_theme();
                Task::none()
            }
            Message::ViewportScrolled(vp) => {
                let bounds = vp.bounds();
                self.viewport_scroll_y = vp.absolute_offset().y;
                self.viewport_width = bounds.width;
                self.viewport_height = bounds.height;
                self.state.current_page = self
                    .layout
                    .current_page_for_scroll(self.viewport_scroll_y, self.viewport_height);
                self.schedule_visible_pages()
            }
            Message::SidebarScrolled(vp) => {
                self.sidebar_scroll_y = vp.absolute_offset().y;
                self.sidebar_height = vp.bounds().height;
                self.schedule_visible_thumbnails()
            }
            Message::WindowResized(size) => {
                self.viewport_height = (size.height - 52.0).max(100.0);
                self.sidebar_height = (size.height - 100.0).max(100.0);
                let sidebar_w = if self.state.sidebar_open {
                    view::SIDEBAR_WIDTH
                } else {
                    0.0
                };
                self.viewport_width = (size.width - sidebar_w).max(100.0);
                Task::batch([
                    self.schedule_visible_pages(),
                    self.schedule_visible_thumbnails(),
                ])
            }
            Message::KeyPressed(key, modifiers) => self.handle_key(key, modifiers),
            Message::PageRendered {
                doc_id,
                page_index,
                dpi_tenths,
                result,
            } => {
                if doc_id != self.doc_id {
                    return Task::none();
                }
                self.pages_pending.remove(&(page_index, dpi_tenths));
                match result {
                    Ok((handle, inspector)) => {
                        let current_dpi = dpi_to_tenths(self.state.effective_dpi());
                        let should_store = dpi_tenths == current_dpi
                            || !self.page_handles.contains_key(&page_index);
                        if should_store {
                            self.page_handles.insert(
                                page_index,
                                CachedPageHandle { dpi_tenths, handle },
                            );
                        }
                        self.page_inspectors.insert(page_index, inspector);
                        self.evict_far_pages();
                        self.state.status_message = None;
                    }
                    Err(e) => {
                        self.state.status_message = Some(format!("Render error: {e}"));
                    }
                }
                Task::none()
            }
            Message::ThumbnailRendered {
                doc_id,
                page_index,
                result,
            } => {
                if doc_id != self.doc_id {
                    return Task::none();
                }
                self.thumbnails_pending.remove(&page_index);
                if let Ok(handle) = result {
                    self.thumbnails.insert(page_index, handle);
                    self.evict_far_thumbnails();
                }
                Task::none()
            }
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let current_inspector = self.page_inspectors.get(&self.state.current_page);
        view::build_view(
            &self.state,
            self.doc.as_ref(),
            &self.layout,
            self.viewport_scroll_y,
            (self.viewport_width, self.viewport_height),
            self.sidebar_scroll_y,
            self.sidebar_height,
            &self.page_handles,
            current_inspector,
            &self.thumbnails,
        )
    }

    fn load_file(&mut self, path: PathBuf) -> Task<Message> {
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        match PdfDocument::open(&path) {
            Ok(doc) => self.install_document(title, doc),
            Err(e) => {
                self.state.status_message = Some(format!("Failed to open PDF: {e}"));
                Task::none()
            }
        }
    }

    fn install_document(&mut self, title: String, doc: PdfDocument) -> Task<Message> {
        let page_count = doc.page_count();
        let page_sizes_pt: Vec<(f32, f32)> = doc
            .pages()
            .iter()
            .map(|p| {
                let b = p.crop_box.unwrap_or(p.media_box);
                match p.rotate.rem_euclid(360) {
                    90 | 270 => (b.height(), b.width()),
                    _ => (b.width(), b.height()),
                }
            })
            .collect();

        let doc_arc = Arc::new(doc);
        let page_worker = Arc::new(RenderWorker::spawn(Arc::clone(&doc_arc), 32));
        let thumb_worker = Arc::new(RenderWorker::spawn(Arc::clone(&doc_arc), 64));

        self.doc_id += 1;
        self.doc = Some(doc_arc);
        self.page_worker = Some(page_worker);
        self.thumb_worker = Some(thumb_worker);
        self.page_sizes_pt = page_sizes_pt;
        self.page_handles.clear();
        self.pages_pending.clear();
        self.page_inspectors.clear();
        self.thumbnails.clear();
        self.thumbnails_pending.clear();
        self.viewport_scroll_y = 0.0;
        self.sidebar_scroll_y = 0.0;
        self.state.open_metadata(title, page_count);
        self.layout =
            DocumentLayout::from_page_points(&self.page_sizes_pt, self.state.effective_dpi());

        if page_count == 0 {
            self.state.status_message = Some("This PDF contains 0 pages.".to_string());
            return Task::none();
        }

        Task::batch([
            operation::scroll_to(
                view::viewport_scroll_id(),
                AbsoluteOffset {
                    x: Some(0.0),
                    y: Some(0.0),
                },
            ),
            operation::scroll_to(
                view::sidebar_scroll_id(),
                AbsoluteOffset {
                    x: None,
                    y: Some(0.0),
                },
            ),
            self.schedule_visible_pages(),
            self.schedule_visible_thumbnails(),
        ])
    }

    fn jump_to_current_page(&mut self) -> Task<Message> {
        let target_y = self.layout.page_scroll_y(self.state.current_page);
        self.viewport_scroll_y = target_y;
        Task::batch([
            operation::scroll_to(
                view::viewport_scroll_id(),
                AbsoluteOffset {
                    x: None,
                    y: Some(target_y),
                },
            ),
            self.schedule_visible_pages(),
        ])
    }

    fn apply_zoom_change(&mut self, change: fn(&mut ViewerState) -> bool) -> Task<Message> {
        if !change(&mut self.state) {
            return Task::none();
        }
        if self.page_sizes_pt.is_empty() {
            return Task::none();
        }

        let anchor_page = self
            .layout
            .current_page_for_scroll(self.viewport_scroll_y, self.viewport_height);
        let rel_in_page = self
            .layout
            .pages
            .get(anchor_page)
            .map(|p| ((self.viewport_scroll_y - p.y) / p.height.max(1.0)).clamp(0.0, 1.0))
            .unwrap_or(0.0);

        self.layout =
            DocumentLayout::from_page_points(&self.page_sizes_pt, self.state.effective_dpi());
        let max_scroll = (self.layout.total_height - self.viewport_height).max(0.0);
        let new_y = self
            .layout
            .pages
            .get(anchor_page)
            .map(|p| (p.y + rel_in_page * p.height - VIEWPORT_PAD_Y).clamp(0.0, max_scroll))
            .unwrap_or(0.0);

        self.viewport_scroll_y = new_y;
        self.pages_pending.clear();

        Task::batch([
            operation::scroll_to(
                view::viewport_scroll_id(),
                AbsoluteOffset {
                    x: None,
                    y: Some(new_y),
                },
            ),
            self.schedule_visible_pages(),
        ])
    }

    fn schedule_visible_pages(&mut self) -> Task<Message> {
        let Some(worker) = self.page_worker.clone() else {
            return Task::none();
        };
        if !self.state.has_document() {
            return Task::none();
        }
        let Some((first, last)) = self
            .layout
            .visible_range(self.viewport_scroll_y, self.viewport_height)
        else {
            return Task::none();
        };

        let dpi = self.state.effective_dpi();
        let dpi_tenths = dpi_to_tenths(dpi);
        let page_count = self.state.page_count;
        let doc_id = self.doc_id;

        // Visible pages first, then prefetch next 2 and previous 1.
        let mut order: Vec<usize> = (first..=last).collect();
        for next in [last + 1, last + 2] {
            if next < page_count && !order.contains(&next) {
                order.push(next);
            }
        }
        if first > 0 && !order.contains(&(first - 1)) {
            order.push(first - 1);
        }

        let mut tasks = Vec::new();
        for page_index in order {
            let already_fresh = self
                .page_handles
                .get(&page_index)
                .is_some_and(|c| c.dpi_tenths == dpi_tenths);
            if already_fresh || self.pages_pending.contains(&(page_index, dpi_tenths)) {
                continue;
            }
            self.pages_pending.insert((page_index, dpi_tenths));
            let w = Arc::clone(&worker);
            tasks.push(Task::perform(
                async move {
                    let res = tokio_blocking(move || {
                        let page = w
                            .request_render(
                                page_index,
                                RenderOptions {
                                    dpi,
                                    ..RenderOptions::default()
                                },
                            )
                            .map_err(|e| e.to_string())?;
                        let handle = image::Handle::from_rgba(
                            page.width,
                            page.height,
                            page.rgba_unpremultiplied(),
                        );
                        let inspector = PageInspectorData {
                            width: page.width,
                            height: page.height,
                            diagnostics: page.diagnostics.clone(),
                        };
                        Ok((handle, inspector))
                    })
                    .await;
                    (doc_id, page_index, dpi_tenths, res)
                },
                |(doc_id, page_index, dpi_tenths, result)| Message::PageRendered {
                    doc_id,
                    page_index,
                    dpi_tenths,
                    result,
                },
            ));
        }

        Task::batch(tasks)
    }

    fn schedule_visible_thumbnails(&mut self) -> Task<Message> {
        let Some(worker) = self.thumb_worker.clone() else {
            return Task::none();
        };
        if !self.state.has_document()
            || !self.state.sidebar_open
            || self.state.sidebar_tab != SidebarTab::Pages
        {
            return Task::none();
        }
        let Some((start, end)) = DocumentLayout::sidebar_visible_range(
            self.state.page_count,
            self.sidebar_scroll_y,
            self.sidebar_height,
        ) else {
            return Task::none();
        };

        let doc_id = self.doc_id;
        let mut tasks = Vec::new();

        for idx in start..=end {
            if self.thumbnails.contains_key(&idx) || self.thumbnails_pending.contains(&idx) {
                continue;
            }
            self.thumbnails_pending.insert(idx);
            let w = Arc::clone(&worker);
            tasks.push(Task::perform(
                async move {
                    let res = tokio_blocking(move || {
                        let page = w
                            .request_render(
                                idx,
                                RenderOptions {
                                    dpi: THUMB_DPI,
                                    ..RenderOptions::default()
                                },
                            )
                            .map_err(|e| e.to_string())?;
                        Ok(image::Handle::from_rgba(
                            page.width,
                            page.height,
                            page.rgba_unpremultiplied(),
                        ))
                    })
                    .await;
                    (doc_id, idx, res)
                },
                |(doc_id, page_index, result)| Message::ThumbnailRendered {
                    doc_id,
                    page_index,
                    result,
                },
            ));
        }

        Task::batch(tasks)
    }

    fn evict_far_pages(&mut self) {
        if self.page_handles.len() <= PAGE_CACHE_LIMIT {
            return;
        }
        let center = self.state.current_page;
        let mut keys: Vec<usize> = self.page_handles.keys().copied().collect();
        keys.sort_by_key(|&idx| idx.abs_diff(center));
        for stale in keys.into_iter().skip(PAGE_CACHE_LIMIT) {
            self.page_handles.remove(&stale);
            self.page_inspectors.remove(&stale);
        }
    }

    fn evict_far_thumbnails(&mut self) {
        if self.thumbnails.len() <= THUMB_CACHE_LIMIT {
            return;
        }
        let center = DocumentLayout::sidebar_visible_range(
            self.state.page_count,
            self.sidebar_scroll_y,
            self.sidebar_height,
        )
        .map(|(a, b)| (a + b) / 2)
        .unwrap_or(self.state.current_page);

        let mut keys: Vec<usize> = self.thumbnails.keys().copied().collect();
        keys.sort_by_key(|&idx| idx.abs_diff(center));
        for stale in keys.into_iter().skip(THUMB_CACHE_LIMIT) {
            self.thumbnails.remove(&stale);
        }
    }

    fn handle_key(&mut self, key: Key, modifiers: Modifiers) -> Task<Message> {
        let ctrl = modifiers.command();
        match key {
            Key::Named(keyboard::key::Named::ArrowLeft)
            | Key::Named(keyboard::key::Named::PageUp) => self.update(Message::PrevPage),
            Key::Named(keyboard::key::Named::ArrowRight)
            | Key::Named(keyboard::key::Named::PageDown) => self.update(Message::NextPage),
            Key::Character(ref c) if ctrl && c.eq_ignore_ascii_case("o") => {
                self.update(Message::OpenFileDialog)
            }
            Key::Character(ref c) if ctrl && c.eq_ignore_ascii_case("b") => {
                self.update(Message::ToggleSidebar)
            }
            Key::Character(ref c) if ctrl && (c == "+" || c == "=") => {
                self.update(Message::ZoomIn)
            }
            Key::Character(ref c) if ctrl && c == "-" => self.update(Message::ZoomOut),
            Key::Character(ref c) if ctrl && c == "0" => self.update(Message::ResetZoom),
            _ => Task::none(),
        }
    }
}

async fn tokio_blocking<T, F>(f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .expect("render task thread panicked")
}
