use crate::Message;
use crate::state::{
    DocumentLayout, PAGE_GAP, SidebarTab, THUMB_GAP, THUMB_SLOT_HEIGHT, THUMB_STRIDE,
    VIEWPORT_PAD_X, ViewerState,
};
use crate::theme::{
    self, PaletteTokens, canvas_style, card_style, ghost_button_style, paper_frame_style,
    primary_button_style, sidebar_style, thumb_button_style, toolbar_style,
};
use iced::widget::{Id, Space, button, column, container, image, row, scrollable, text};
use iced::{Alignment, ContentFit, Element, Length, Padding};
use quire_engine::{PageDiagnostics, PdfDocument};
use std::collections::HashMap;
use std::sync::Arc;

pub const SIDEBAR_WIDTH: f32 = 260.0;

pub fn viewport_scroll_id() -> Id {
    Id::new("quire-pdf-viewport")
}

pub fn sidebar_scroll_id() -> Id {
    Id::new("quire-sidebar-pages")
}

#[derive(Clone, Debug)]
pub struct CachedPageHandle {
    pub dpi_tenths: u32,
    pub handle: image::Handle,
}

#[derive(Clone, Debug)]
pub struct PageInspectorData {
    pub width: u32,
    pub height: u32,
    pub diagnostics: PageDiagnostics,
}

#[allow(clippy::too_many_arguments)]
pub fn build_view<'a>(
    state: &'a ViewerState,
    doc: Option<&'a Arc<PdfDocument>>,
    layout: &'a DocumentLayout,
    viewport_scroll_y: f32,
    viewport_size: (f32, f32),
    sidebar_scroll_y: f32,
    sidebar_height: f32,
    page_handles: &'a HashMap<usize, CachedPageHandle>,
    current_inspector: Option<&'a PageInspectorData>,
    thumbnails: &'a HashMap<usize, image::Handle>,
) -> Element<'a, Message> {
    let t = theme::tokens(state.theme);

    let toolbar = build_toolbar(state, t);
    let body: Element<'a, Message> = if state.has_document() {
        let viewport = build_viewport(
            state,
            layout,
            viewport_scroll_y,
            viewport_size,
            page_handles,
            t,
        );
        if state.sidebar_open {
            let sidebar = build_sidebar(
                state,
                doc,
                current_inspector,
                thumbnails,
                sidebar_scroll_y,
                sidebar_height,
                t,
            );
            row![sidebar, viewport].height(Length::Fill).into()
        } else {
            viewport
        }
    } else {
        build_welcome(state, t)
    };

    column![toolbar, body]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn build_toolbar<'a>(state: &'a ViewerState, t: PaletteTokens) -> Element<'a, Message> {
    let open_btn = button(text("Open PDF").size(13))
        .padding([6, 12])
        .style(primary_button_style(t))
        .on_press(Message::OpenFileDialog);

    let title_str = state
        .doc_title
        .as_deref()
        .unwrap_or("Quire");
    let title = text(title_str).size(13).color(t.text_muted);

    let prev_btn = if state.current_page > 0 && state.has_document() {
        button(text("<").size(13))
            .padding([5, 10])
            .style(ghost_button_style(t, false))
            .on_press(Message::PrevPage)
    } else {
        button(text("<").size(13))
            .padding([5, 10])
            .style(ghost_button_style(t, false))
    };

    let page_label = if state.has_document() {
        format!("{} / {}", state.current_page + 1, state.page_count)
    } else {
        "0 / 0".to_string()
    };
    let page_text = text(page_label).size(13).color(t.text_primary);

    let next_btn = if state.has_document() && state.current_page + 1 < state.page_count {
        button(text(">").size(13))
            .padding([5, 10])
            .style(ghost_button_style(t, false))
            .on_press(Message::NextPage)
    } else {
        button(text(">").size(13))
            .padding([5, 10])
            .style(ghost_button_style(t, false))
    };

    let zoom_out_btn = button(text("-").size(13))
        .padding([5, 10])
        .style(ghost_button_style(t, false))
        .on_press(Message::ZoomOut);
    let zoom_pct = text(format!("{}%", (state.zoom * 100.0).round() as i32))
        .size(13)
        .color(t.text_primary);
    let zoom_in_btn = button(text("+").size(13))
        .padding([5, 10])
        .style(ghost_button_style(t, false))
        .on_press(Message::ZoomIn);
    let reset_zoom_btn = button(text("100%").size(12))
        .padding([5, 8])
        .style(ghost_button_style(t, false))
        .on_press(Message::ResetZoom);

    let sidebar_btn = button(text("Sidebar").size(13))
        .padding([6, 10])
        .style(ghost_button_style(t, state.sidebar_open))
        .on_press(Message::ToggleSidebar);

    let theme_btn = button(text(state.theme.label()).size(13))
        .padding([6, 10])
        .style(ghost_button_style(t, false))
        .on_press(Message::ToggleTheme);

    let content = row![
        open_btn,
        Space::new().width(10),
        title,
        Space::new().width(Length::Fill),
        prev_btn,
        page_text,
        next_btn,
        Space::new().width(16),
        zoom_out_btn,
        zoom_pct,
        zoom_in_btn,
        reset_zoom_btn,
        Space::new().width(Length::Fill),
        sidebar_btn,
        theme_btn,
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    container(content)
        .width(Length::Fill)
        .padding(Padding {
            top: 8.0,
            right: 12.0,
            bottom: 8.0,
            left: 12.0,
        })
        .style(toolbar_style(t))
        .into()
}

fn build_sidebar<'a>(
    state: &'a ViewerState,
    doc: Option<&'a Arc<PdfDocument>>,
    current_inspector: Option<&'a PageInspectorData>,
    thumbnails: &'a HashMap<usize, image::Handle>,
    sidebar_scroll_y: f32,
    sidebar_height: f32,
    t: PaletteTokens,
) -> Element<'a, Message> {
    let tabs = row![
        button(text("Pages").size(12))
            .width(Length::Fill)
            .padding([6, 8])
            .style(ghost_button_style(t, state.sidebar_tab == SidebarTab::Pages))
            .on_press(Message::SetSidebarTab(SidebarTab::Pages)),
        button(text("Inspector").size(12))
            .width(Length::Fill)
            .padding([6, 8])
            .style(ghost_button_style(
                t,
                state.sidebar_tab == SidebarTab::Inspector
            ))
            .on_press(Message::SetSidebarTab(SidebarTab::Inspector)),
    ]
    .spacing(6);

    let panel_body: Element<'a, Message> = match state.sidebar_tab {
        SidebarTab::Pages => {
            build_pages_panel(state, thumbnails, sidebar_scroll_y, sidebar_height, t)
        }
        SidebarTab::Inspector => build_inspector_panel(state, doc, current_inspector, t),
    };

    container(column![tabs, panel_body].spacing(10).padding(10))
        .width(SIDEBAR_WIDTH)
        .height(Length::Fill)
        .style(sidebar_style(t))
        .into()
}

fn build_pages_panel<'a>(
    state: &'a ViewerState,
    thumbnails: &'a HashMap<usize, image::Handle>,
    sidebar_scroll_y: f32,
    sidebar_height: f32,
    t: PaletteTokens,
) -> Element<'a, Message> {
    let mut list = column![].spacing(0).width(Length::Fill);

    if let Some((start, end)) =
        DocumentLayout::sidebar_visible_range(state.page_count, sidebar_scroll_y, sidebar_height)
    {
        if start > 0 {
            list = list.push(Space::new().height(start as f32 * THUMB_STRIDE));
        }

        for idx in start..=end {
            let selected = idx == state.current_page;
            let thumb_inner: Element<'a, Message> = if let Some(handle) = thumbnails.get(&idx) {
                column![
                    image(handle.clone())
                        .width(180)
                        .height(116)
                        .content_fit(ContentFit::Contain),
                    text(format!("Page {}", idx + 1))
                        .size(11)
                        .color(t.text_muted),
                ]
                .spacing(4)
                .align_x(Alignment::Center)
                .into()
            } else {
                container(text(format!("Page {}", idx + 1)).size(12).color(t.text_muted))
                    .width(180)
                    .height(136)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center)
                    .into()
            };

            let btn = button(thumb_inner)
                .padding(6)
                .height(THUMB_SLOT_HEIGHT)
                .style(thumb_button_style(t, selected))
                .on_press(Message::GotoPage(idx));

            list = list.push(container(btn).width(Length::Fill).align_x(Alignment::Center));
            if idx < end {
                list = list.push(Space::new().height(THUMB_GAP));
            }
        }

        let remaining = state.page_count.saturating_sub(end + 1);
        if remaining > 0 {
            list = list.push(Space::new().height(remaining as f32 * THUMB_STRIDE));
        }
    }

    scrollable(list)
        .id(sidebar_scroll_id())
        .on_scroll(Message::SidebarScrolled)
        .height(Length::Fill)
        .into()
}

fn build_inspector_panel<'a>(
    state: &'a ViewerState,
    doc: Option<&'a Arc<PdfDocument>>,
    current_inspector: Option<&'a PageInspectorData>,
    t: PaletteTokens,
) -> Element<'a, Message> {
    let mut info = column![].spacing(8).width(Length::Fill);

    if let Some(d) = doc {
        info = info
            .push(text("Document").size(13).color(t.text_primary))
            .push(text(format!("PDF version: {}", d.version)).size(12).color(t.text_muted))
            .push(text(format!("XRef kind: {}", d.xref_kind())).size(12).color(t.text_muted))
            .push(
                text(format!(
                    "Encrypted: {}",
                    if d.is_encrypted() { "yes" } else { "no" }
                ))
                .size(12)
                .color(if d.is_encrypted() { t.accent } else { t.text_muted }),
            )
            .push(text(format!("Pages: {}", d.page_count())).size(12).color(t.text_muted));

        if let Ok(page) = d.page(state.current_page) {
            info = info.push(
                text(format!(
                    "MediaBox: {:.1} x {:.1} pt",
                    page.media_box.width(),
                    page.media_box.height()
                ))
                .size(12)
                .color(t.text_muted),
            );
            info = info.push(
                text(format!("Rotate: {} deg", page.rotate))
                    .size(12)
                    .color(t.text_muted),
            );
        }

        let res = d.summarize_resources(state.current_page);
        info = info
            .push(Space::new().height(4))
            .push(text("Resources").size(13).color(t.text_primary))
            .push(text(format!("Fonts: {}", res.fonts.len())).size(12).color(t.text_muted));
        for (name, desc) in res.fonts {
            info = info.push(text(format!("  /{name}: {desc}")).size(11).color(t.text_muted));
        }
        info = info.push(
            text(format!("XObjects: {}", res.xobjects.len()))
                .size(12)
                .color(t.text_muted),
        );
        info = info.push(
            text(format!("ColorSpaces: {}", res.color_spaces.len()))
                .size(12)
                .color(t.text_muted),
        );
    }

    if let Some(rendered) = current_inspector {
        let diag = &rendered.diagnostics;
        info = info
            .push(Space::new().height(4))
            .push(text("Diagnostics").size(13).color(t.text_primary))
            .push(
                text(format!(
                    "Pixel size: {} x {}",
                    rendered.width, rendered.height
                ))
                .size(12)
                .color(t.text_muted),
            )
            .push(
                text(format!("Ops executed: {}/{}", diag.executed_ops, diag.total_ops))
                    .size(12)
                    .color(t.accent),
            );

        let unsupported = diag.sorted_unsupported();
        if unsupported.is_empty() {
            info = info.push(text("Unsupported: none").size(12).color(t.text_muted));
        } else {
            info = info.push(text("Unsupported:").size(12).color(t.text_primary));
            for ((cat, name), count) in unsupported {
                info = info.push(
                    text(format!("  [{cat}] {name}: {count}"))
                        .size(11)
                        .color(t.text_muted),
                );
            }
        }
    }

    scrollable(info).height(Length::Fill).into()
}

fn build_viewport<'a>(
    state: &'a ViewerState,
    layout: &'a DocumentLayout,
    viewport_scroll_y: f32,
    viewport_size: (f32, f32),
    page_handles: &'a HashMap<usize, CachedPageHandle>,
    t: PaletteTokens,
) -> Element<'a, Message> {
    let (viewport_w, viewport_h) = viewport_size;
    let Some((first, last)) = layout.visible_range(viewport_scroll_y, viewport_h) else {
        let msg = state
            .status_message
            .as_deref()
            .unwrap_or("No pages to display.");
        return container(text(msg).size(14).color(t.text_muted))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(canvas_style(t))
            .into();
    };

    let start = first.saturating_sub(1);
    let end = (last + 1).min(layout.pages.len() - 1);

    let mut stack = column![].spacing(0).align_x(Alignment::Center);

    let top_spacer = layout.pages[start].y;
    if top_spacer > 0.0 {
        stack = stack.push(Space::new().height(top_spacer));
    }

    for i in start..=end {
        let p = layout.pages[i];
        let page_frame: Element<'a, Message> = if let Some(cached) = page_handles.get(&i) {
            container(
                image(cached.handle.clone())
                    .width(p.width)
                    .height(p.height)
                    .content_fit(ContentFit::Fill),
            )
            .width(p.width)
            .height(p.height)
            .style(paper_frame_style(t))
            .into()
        } else {
            container(text(format!("Page {}", i + 1)).size(13).color(t.text_muted))
                .width(p.width)
                .height(p.height)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(paper_frame_style(t))
                .into()
        };

        stack = stack.push(page_frame);
        if i < end {
            stack = stack.push(Space::new().height(PAGE_GAP));
        }
    }

    let bottom_spacer = (layout.total_height - (layout.pages[end].y + layout.pages[end].height)).max(0.0);
    if bottom_spacer > 0.0 {
        stack = stack.push(Space::new().height(bottom_spacer));
    }

    let min_content_w = layout.max_width + VIEWPORT_PAD_X * 2.0;
    let content_width = if min_content_w > viewport_w {
        Length::Fixed(min_content_w)
    } else {
        Length::Fill
    };

    let centered = container(stack)
        .width(content_width)
        .align_x(Alignment::Center);

    container(
        scrollable(centered)
            .id(viewport_scroll_id())
            .direction(scrollable::Direction::Both {
                vertical: scrollable::Scrollbar::default(),
                horizontal: scrollable::Scrollbar::default(),
            })
            .on_scroll(Message::ViewportScrolled)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(canvas_style(t))
    .into()
}

fn build_welcome<'a>(state: &'a ViewerState, t: PaletteTokens) -> Element<'a, Message> {
    let mut card_col = column![
        text("Quire").size(28).color(t.text_primary),
        text("Pure-Rust, zero-C-FFI PDF reader & diagnostic inspector")
            .size(14)
            .color(t.text_muted),
        Space::new().height(12),
        button(text("Open PDF File").size(14))
            .padding([10, 18])
            .style(primary_button_style(t))
            .on_press(Message::OpenFileDialog),
        Space::new().height(8),
        text("Tip: Drag & drop a PDF file into this window, or press Ctrl+O.")
            .size(12)
            .color(t.text_muted),
    ]
    .spacing(10)
    .align_x(Alignment::Center);

    if let Some(msg) = &state.status_message {
        card_col = card_col.push(text(msg).size(12).color(t.accent));
    }

    let card = container(card_col).padding(36).style(card_style(t));

    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(canvas_style(t))
        .into()
}
