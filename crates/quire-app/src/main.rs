#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod state;
mod theme;
mod view;

use iced::keyboard::{self, Key, Modifiers};
use iced::widget::image;
use iced::{Element, Event, Subscription, Task, Theme, event, window};
use quire_engine::{PdfDocument, RenderOptions, RenderWorker, RenderedPage, build_sample_pdf};
use state::{AppTheme, SidebarTab, ViewerState};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

const THUMB_DPI: f32 = 32.0;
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

#[derive(Default)]
struct App {
    state: ViewerState,
    doc: Option<Arc<PdfDocument>>,
    worker: Option<Arc<RenderWorker>>,
    current_page: Option<Arc<RenderedPage>>,
    current_handle: Option<image::Handle>,
    thumbnails: HashMap<usize, image::Handle>,
    thumbnails_pending: HashSet<usize>,
    doc_id: u64,
    render_seq: u64,
    is_loading: bool,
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
    PageRendered {
        seq: u64,
        result: Result<Arc<RenderedPage>, String>,
    },
    ThumbnailRendered {
        doc_id: u64,
        page_index: usize,
        result: Result<Arc<RenderedPage>, String>,
    },
    EventOccurred(Event),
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
        event::listen().map(Message::EventOccurred)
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
            Message::LoadSample => {
                match PdfDocument::from_bytes(build_sample_pdf()) {
                    Ok(doc) => self.install_document("sample.pdf".to_string(), doc),
                    Err(e) => {
                        self.state.status_message = Some(format!("Failed to load sample: {e}"));
                        Task::none()
                    }
                }
            }
            Message::PrevPage => {
                if self.state.prev_page() {
                    self.schedule_renders()
                } else {
                    Task::none()
                }
            }
            Message::NextPage => {
                if self.state.next_page() {
                    self.schedule_renders()
                } else {
                    Task::none()
                }
            }
            Message::GotoPage(idx) => {
                if self.state.goto_page(idx) {
                    self.schedule_renders()
                } else {
                    Task::none()
                }
            }
            Message::ZoomIn => {
                if self.state.zoom_in() {
                    self.schedule_current_page()
                } else {
                    Task::none()
                }
            }
            Message::ZoomOut => {
                if self.state.zoom_out() {
                    self.schedule_current_page()
                } else {
                    Task::none()
                }
            }
            Message::ResetZoom => {
                if self.state.reset_zoom() {
                    self.schedule_current_page()
                } else {
                    Task::none()
                }
            }
            Message::ToggleSidebar => {
                self.state.toggle_sidebar();
                Task::none()
            }
            Message::SetSidebarTab(tab) => {
                self.state.sidebar_tab = tab;
                self.schedule_nearby_thumbnails()
            }
            Message::ToggleTheme => {
                self.state.toggle_theme();
                Task::none()
            }
            Message::PageRendered { seq, result } => {
                if seq != self.render_seq {
                    return Task::none();
                }
                self.is_loading = false;
                match result {
                    Ok(page) => {
                        let handle = image::Handle::from_rgba(
                            page.width,
                            page.height,
                            page.rgba_unpremultiplied(),
                        );
                        self.current_page = Some(page);
                        self.current_handle = Some(handle);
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
                if let Ok(page) = result {
                    let handle = image::Handle::from_rgba(
                        page.width,
                        page.height,
                        page.rgba_unpremultiplied(),
                    );
                    self.thumbnails.insert(page_index, handle);
                }
                Task::none()
            }
            Message::EventOccurred(ev) => self.handle_event(ev),
        }
    }

    fn view(&self) -> Element<'_, Message> {
        view::build_view(
            &self.state,
            self.doc.as_ref(),
            self.current_page.as_ref(),
            self.current_handle.as_ref(),
            &self.thumbnails,
            self.is_loading,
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
        let doc_arc = Arc::new(doc);
        let worker = Arc::new(RenderWorker::spawn(Arc::clone(&doc_arc), 24));
        self.doc_id += 1;
        self.doc = Some(doc_arc);
        self.worker = Some(worker);
        self.current_page = None;
        self.current_handle = None;
        self.thumbnails.clear();
        self.thumbnails_pending.clear();
        self.state.open_metadata(title, page_count);
        if page_count == 0 {
            self.state.status_message = Some("This PDF contains 0 pages.".to_string());
            return Task::none();
        }
        self.schedule_renders()
    }

    fn schedule_renders(&mut self) -> Task<Message> {
        let page_task = self.schedule_current_page();
        let thumb_task = self.schedule_nearby_thumbnails();
        Task::batch([page_task, thumb_task])
    }

    fn schedule_current_page(&mut self) -> Task<Message> {
        let Some(worker) = self.worker.clone() else {
            return Task::none();
        };
        if !self.state.has_document() {
            return Task::none();
        }
        self.render_seq += 1;
        let seq = self.render_seq;
        let page_index = self.state.current_page;
        let dpi = self.state.effective_dpi();
        self.is_loading = true;

        Task::perform(
            async move {
                let res = tokio_blocking(move || {
                    worker
                        .request_render(
                            page_index,
                            RenderOptions {
                                dpi,
                                ..RenderOptions::default()
                            },
                        )
                        .map_err(|e| e.to_string())
                })
                .await;
                (seq, res)
            },
            |(seq, result)| Message::PageRendered { seq, result },
        )
    }

    fn schedule_nearby_thumbnails(&mut self) -> Task<Message> {
        let Some(worker) = self.worker.clone() else {
            return Task::none();
        };
        if !self.state.has_document() {
            return Task::none();
        }

        let start = self.state.current_page.saturating_sub(4);
        let end = (self.state.current_page + 8).min(self.state.page_count - 1);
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
                        w.request_render(
                            idx,
                            RenderOptions {
                                dpi: THUMB_DPI,
                                ..RenderOptions::default()
                            },
                        )
                        .map_err(|e| e.to_string())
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

    fn handle_event(&mut self, ev: Event) -> Task<Message> {
        match ev {
            Event::Window(window::Event::FileDropped(path)) => {
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                {
                    return self.load_file(path);
                }
                Task::none()
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key, modifiers, ..
            }) => self.handle_key(key, modifiers),
            _ => Task::none(),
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
