use crate::content::{ContentOp, parse_content_stream};
use crate::diagnostics::{DiagnosticCategory, PageDiagnostics};
use crate::document::{PdfDocument, Rect};
use crate::error::{PdfError, Result};
use crate::filters::{decode_stream, stream_filters};
use crate::font::{ResolvedFont, Type3Font};
use crate::object::{PdfDict, PdfObject, PdfStream};
use crate::shading::render_shading;
use image::ImageFormat;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, LineCap, LineJoin, Mask, Paint, Path, PathBuilder,
    Pixmap, PixmapPaint, PremultipliedColorU8, Stroke, StrokeDash, Transform,
};

const MAX_FORM_DEPTH: usize = 16;

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub dpi: f32,
    pub background: [u8; 4],
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            dpi: 150.0,
            background: [255, 255, 255, 255],
        }
    }
}

#[derive(Clone, Debug)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8 pixel buffer matching `tiny-skia::Pixmap`.
    pixmap: Pixmap,
    pub diagnostics: PageDiagnostics,
}

impl RenderedPage {
    pub fn encode_png(&self) -> Result<Vec<u8>> {
        self.pixmap
            .encode_png()
            .map_err(|e| PdfError::Render(format!("PNG encode failed: {e}")))
    }

    /// Returns straight (un-premultiplied) RGBA8 pixel at `(x, y)`.
    pub fn pixel_rgba(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        let p = self.pixmap.pixel(x, y)?.demultiply();
        Some([p.red(), p.green(), p.blue(), p.alpha()])
    }

    /// Returns a straight (un-premultiplied) RGBA8 buffer of length `width * height * 4`.
    pub fn rgba_unpremultiplied(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.width as usize) * (self.height as usize) * 4);
        for px in self.pixmap.pixels() {
            let d = px.demultiply();
            out.extend_from_slice(&[d.red(), d.green(), d.blue(), d.alpha()]);
        }
        out
    }

    pub fn raw_premultiplied_rgba(&self) -> &[u8] {
        self.pixmap.data()
    }
}

#[derive(Clone, Debug)]
struct TextState {
    char_spacing: f32,
    word_spacing: f32,
    horiz_scale: f32,
    leading: f32,
    font_key: Option<String>,
    font_size: f32,
    render_mode: i64,
    rise: f32,
}

impl Default for TextState {
    fn default() -> Self {
        Self {
            char_spacing: 0.0,
            word_spacing: 0.0,
            horiz_scale: 1.0,
            leading: 0.0,
            font_key: None,
            font_size: 12.0,
            render_mode: 0,
            rise: 0.0,
        }
    }
}

#[derive(Clone, Debug)]
struct GraphicsState {
    ctm: Transform,
    fill_color: Color,
    stroke_color: Color,
    fill_alpha: f32,
    stroke_alpha: f32,
    blend_mode: BlendMode,
    fill_cs: String,
    stroke_cs: String,
    fill_pattern: Option<String>,
    stroke_pattern: Option<String>,
    line_width: f32,
    line_cap: LineCap,
    line_join: LineJoin,
    miter_limit: f32,
    dash_array: Vec<f32>,
    dash_phase: f32,
    text: TextState,
    clip_mask: Option<Arc<Mask>>,
}

impl GraphicsState {
    fn new(ctm: Transform) -> Self {
        Self {
            ctm,
            fill_color: Color::BLACK,
            stroke_color: Color::BLACK,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            blend_mode: BlendMode::SourceOver,
            fill_cs: "DeviceGray".to_string(),
            stroke_cs: "DeviceGray".to_string(),
            fill_pattern: None,
            stroke_pattern: None,
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            dash_array: Vec::new(),
            dash_phase: 0.0,
            text: TextState::default(),
            clip_mask: None,
        }
    }

    fn build_stroke(&self) -> Stroke {
        let approx_scale = (self.ctm.sx.hypot(self.ctm.ky))
            .max(self.ctm.kx.hypot(self.ctm.sy))
            .max(1e-4);
        let width = if self.line_width <= 0.0 {
            1.0 / approx_scale
        } else {
            self.line_width
        };
        let dash = if !self.dash_array.is_empty()
            && self.dash_array.iter().any(|&v| v > 0.0)
            && self.dash_array.iter().all(|&v| v >= 0.0)
        {
            let mut intervals = self.dash_array.clone();
            if intervals.len() % 2 == 1 {
                intervals.extend_from_within(..);
            }
            StrokeDash::new(intervals, self.dash_phase.max(0.0))
        } else {
            None
        };
        Stroke {
            width,
            miter_limit: self.miter_limit,
            line_cap: self.line_cap,
            line_join: self.line_join,
            dash,
        }
    }

    fn fill_paint(&self) -> Paint<'static> {
        let mut paint = Paint::default();
        let c = self.fill_color;
        paint.set_color(
            Color::from_rgba(
                c.red(),
                c.green(),
                c.blue(),
                clamp01(c.alpha() * self.fill_alpha),
            )
            .unwrap_or(Color::BLACK),
        );
        paint.blend_mode = self.blend_mode;
        paint.anti_alias = true;
        paint
    }

    fn stroke_paint(&self) -> Paint<'static> {
        let mut paint = Paint::default();
        let c = self.stroke_color;
        paint.set_color(
            Color::from_rgba(
                c.red(),
                c.green(),
                c.blue(),
                clamp01(c.alpha() * self.stroke_alpha),
            )
            .unwrap_or(Color::BLACK),
        );
        paint.blend_mode = self.blend_mode;
        paint.anti_alias = true;
        paint
    }
}

struct RenderContext<'a> {
    doc: &'a PdfDocument,
    pixmap: &'a mut Pixmap,
    page_base_ctm: Transform,
    state_stack: Vec<GraphicsState>,
    state: GraphicsState,
    text_matrix: Transform,
    text_line_matrix: Transform,
    pb: PathBuilder,
    current_point: Option<(f32, f32)>,
    subpath_start: Option<(f32, f32)>,
    pending_clip: Option<FillRule>,
    ignore_color_ops: bool,
    diag: &'a mut PageDiagnostics,
}

pub fn render_page(
    doc: &PdfDocument,
    page_index: usize,
    opts: &RenderOptions,
) -> Result<RenderedPage> {
    let page = doc.page(page_index)?;
    let box_rect = page.crop_box.unwrap_or(page.media_box);
    let scale = (opts.dpi / 72.0).max(0.05);

    let rotate = page.rotate.rem_euclid(360);
    let (page_w_pt, page_h_pt) = match rotate {
        90 | 270 => (box_rect.height(), box_rect.width()),
        _ => (box_rect.width(), box_rect.height()),
    };

    let width = (page_w_pt * scale).round().max(1.0) as u32;
    let height = (page_h_pt * scale).round().max(1.0) as u32;

    let mut pixmap = Pixmap::new(width, height)
        .ok_or_else(|| PdfError::Render(format!("failed to allocate {width}x{height} pixmap")))?;
    let [r, g, b, a] = opts.background;
    pixmap.fill(Color::from_rgba8(r, g, b, a));

    let base_ctm = match rotate {
        90 => Transform::from_row(
            0.0,
            scale,
            scale,
            0.0,
            -box_rect.y0 * scale,
            -box_rect.x0 * scale,
        ),
        180 => Transform::from_row(
            -scale,
            0.0,
            0.0,
            scale,
            box_rect.x1 * scale,
            -box_rect.y0 * scale,
        ),
        270 => Transform::from_row(
            0.0,
            -scale,
            -scale,
            0.0,
            box_rect.y1 * scale,
            box_rect.x1 * scale,
        ),
        _ => Transform::from_row(
            scale,
            0.0,
            0.0,
            -scale,
            -box_rect.x0 * scale,
            box_rect.y1 * scale,
        ),
    };

    let mut diag = PageDiagnostics::new();
    doc.inspect_page_resources(page_index, &mut diag);

    let content_bytes = doc.page_content_bytes(page_index, &mut diag)?;
    let ops = parse_content_stream(&content_bytes, &mut diag);
    diag.total_ops = ops.len();

    let mut ctx = RenderContext {
        doc,
        pixmap: &mut pixmap,
        page_base_ctm: base_ctm,
        state_stack: Vec::new(),
        state: GraphicsState::new(base_ctm),
        text_matrix: Transform::identity(),
        text_line_matrix: Transform::identity(),
        pb: PathBuilder::new(),
        current_point: None,
        subpath_start: None,
        pending_clip: None,
        ignore_color_ops: false,
        diag: &mut diag,
    };

    execute_ops(&mut ctx, &page.resources, &ops, 0);

    // Phase 6 (P1): Render page annotations (/Annots) on top of page content.
    if !page.annots.is_empty() {
        ctx.state_stack.clear();
        ctx.state = GraphicsState::new(base_ctm);
        ctx.pb = PathBuilder::new();
        ctx.pending_clip = None;
        render_annotations(&mut ctx, &page.resources, &page.annots);
    }

    Ok(RenderedPage {
        width,
        height,
        pixmap,
        diagnostics: diag,
    })
}

fn execute_ops(ctx: &mut RenderContext<'_>, resources: &PdfDict, ops: &[ContentOp], depth: usize) {
    if depth > MAX_FORM_DEPTH {
        ctx.diag.warn("maximum Form XObject nesting depth exceeded");
        return;
    }

    let mut font_cache: HashMap<String, Option<Arc<ResolvedFont>>> = HashMap::new();

    for op in ops {
        let name = op.operator.as_str();
        let args = &op.operands;

        match name {
            // Graphics state stack & CTM
            "q" => {
                ctx.state_stack.push(ctx.state.clone());
                ctx.diag.executed_ops += 1;
            }
            "Q" => {
                if let Some(prev) = ctx.state_stack.pop() {
                    ctx.state = prev;
                } else {
                    ctx.diag.warn("graphics state stack underflow on 'Q'");
                }
                ctx.diag.executed_ops += 1;
            }
            "cm" => {
                if args.len() >= 6 {
                    let m = Transform::from_row(
                        num(args, 0),
                        num(args, 1),
                        num(args, 2),
                        num(args, 3),
                        num(args, 4),
                        num(args, 5),
                    );
                    ctx.state.ctm = ctx.state.ctm.pre_concat(m);
                }
                ctx.diag.executed_ops += 1;
            }
            "w" => {
                if !args.is_empty() {
                    ctx.state.line_width = num(args, 0).max(0.0);
                }
                ctx.diag.executed_ops += 1;
            }
            "J" => {
                if !args.is_empty() {
                    ctx.state.line_cap = line_cap_from_int(args[0].as_i64().unwrap_or(0));
                }
                ctx.diag.executed_ops += 1;
            }
            "j" => {
                if !args.is_empty() {
                    ctx.state.line_join = line_join_from_int(args[0].as_i64().unwrap_or(0));
                }
                ctx.diag.executed_ops += 1;
            }
            "M" => {
                if !args.is_empty() {
                    ctx.state.miter_limit = num(args, 0).max(1.0);
                }
                ctx.diag.executed_ops += 1;
            }
            "d" => {
                if args.len() >= 2 {
                    ctx.state.dash_array = args[0]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(PdfObject::as_f64)
                                .map(|v| v as f32)
                                .collect()
                        })
                        .unwrap_or_default();
                    ctx.state.dash_phase = num(args, 1);
                }
                ctx.diag.executed_ops += 1;
            }
            "gs" => {
                if let Some(gs_name) = args.first().and_then(PdfObject::as_name) {
                    apply_ext_gstate(ctx, resources, gs_name);
                }
                ctx.diag.executed_ops += 1;
            }

            // Path construction
            "m" => {
                if args.len() >= 2 {
                    let (x, y) = (num(args, 0), num(args, 1));
                    ctx.pb.move_to(x, y);
                    ctx.current_point = Some((x, y));
                    ctx.subpath_start = Some((x, y));
                }
                ctx.diag.executed_ops += 1;
            }
            "l" => {
                if args.len() >= 2 {
                    let (x, y) = (num(args, 0), num(args, 1));
                    ctx.pb.line_to(x, y);
                    ctx.current_point = Some((x, y));
                }
                ctx.diag.executed_ops += 1;
            }
            "c" => {
                if args.len() >= 6 {
                    let (x1, y1) = (num(args, 0), num(args, 1));
                    let (x2, y2) = (num(args, 2), num(args, 3));
                    let (x3, y3) = (num(args, 4), num(args, 5));
                    ctx.pb.cubic_to(x1, y1, x2, y2, x3, y3);
                    ctx.current_point = Some((x3, y3));
                }
                ctx.diag.executed_ops += 1;
            }
            "v" => {
                if args.len() >= 4 {
                    let (x1, y1) = ctx.current_point.unwrap_or((num(args, 0), num(args, 1)));
                    let (x2, y2) = (num(args, 0), num(args, 1));
                    let (x3, y3) = (num(args, 2), num(args, 3));
                    ctx.pb.cubic_to(x1, y1, x2, y2, x3, y3);
                    ctx.current_point = Some((x3, y3));
                }
                ctx.diag.executed_ops += 1;
            }
            "y" => {
                if args.len() >= 4 {
                    let (x1, y1) = (num(args, 0), num(args, 1));
                    let (x3, y3) = (num(args, 2), num(args, 3));
                    ctx.pb.cubic_to(x1, y1, x3, y3, x3, y3);
                    ctx.current_point = Some((x3, y3));
                }
                ctx.diag.executed_ops += 1;
            }
            "h" => {
                ctx.pb.close();
                ctx.current_point = ctx.subpath_start;
                ctx.diag.executed_ops += 1;
            }
            "re" => {
                if args.len() >= 4 {
                    let x = num(args, 0);
                    let y = num(args, 1);
                    let w = num(args, 2);
                    let h = num(args, 3);
                    ctx.pb.move_to(x, y);
                    ctx.pb.line_to(x + w, y);
                    ctx.pb.line_to(x + w, y + h);
                    ctx.pb.line_to(x, y + h);
                    ctx.pb.close();
                    ctx.current_point = Some((x, y));
                    ctx.subpath_start = Some((x, y));
                }
                ctx.diag.executed_ops += 1;
            }

            // Clipping path modifiers (deferred until path-ending operator)
            "W" => {
                ctx.pending_clip = Some(FillRule::Winding);
                ctx.diag.executed_ops += 1;
            }
            "W*" => {
                ctx.pending_clip = Some(FillRule::EvenOdd);
                ctx.diag.executed_ops += 1;
            }

            // Path painting
            "S" => {
                finish_and_paint(ctx, resources, false, false, true, FillRule::Winding);
                ctx.diag.executed_ops += 1;
            }
            "s" => {
                finish_and_paint(ctx, resources, true, false, true, FillRule::Winding);
                ctx.diag.executed_ops += 1;
            }
            "f" | "F" => {
                finish_and_paint(ctx, resources, false, true, false, FillRule::Winding);
                ctx.diag.executed_ops += 1;
            }
            "f*" => {
                finish_and_paint(ctx, resources, false, true, false, FillRule::EvenOdd);
                ctx.diag.executed_ops += 1;
            }
            "B" => {
                finish_and_paint(ctx, resources, false, true, true, FillRule::Winding);
                ctx.diag.executed_ops += 1;
            }
            "B*" => {
                finish_and_paint(ctx, resources, false, true, true, FillRule::EvenOdd);
                ctx.diag.executed_ops += 1;
            }
            "b" => {
                finish_and_paint(ctx, resources, true, true, true, FillRule::Winding);
                ctx.diag.executed_ops += 1;
            }
            "b*" => {
                finish_and_paint(ctx, resources, true, true, true, FillRule::EvenOdd);
                ctx.diag.executed_ops += 1;
            }
            "n" => {
                finish_and_paint(ctx, resources, false, false, false, FillRule::Winding);
                ctx.diag.executed_ops += 1;
            }

            // Shading operator (Phase 6 P3)
            "sh" => {
                if let Some(sh_name) = args.first().and_then(PdfObject::as_name) {
                    apply_shading_op(ctx, resources, sh_name);
                }
                ctx.diag.executed_ops += 1;
            }

            // Color operators (ignored inside Type 3 CharProcs that begin with d1)
            "g" => {
                if !ctx.ignore_color_ops && !args.is_empty() {
                    let g = clamp01(num(args, 0));
                    ctx.state.fill_cs = "DeviceGray".to_string();
                    ctx.state.fill_pattern = None;
                    ctx.state.fill_color = Color::from_rgba(g, g, g, 1.0).unwrap_or(Color::BLACK);
                }
                ctx.diag.executed_ops += 1;
            }
            "G" => {
                if !ctx.ignore_color_ops && !args.is_empty() {
                    let g = clamp01(num(args, 0));
                    ctx.state.stroke_cs = "DeviceGray".to_string();
                    ctx.state.stroke_pattern = None;
                    ctx.state.stroke_color = Color::from_rgba(g, g, g, 1.0).unwrap_or(Color::BLACK);
                }
                ctx.diag.executed_ops += 1;
            }
            "rg" => {
                if !ctx.ignore_color_ops && args.len() >= 3 {
                    ctx.state.fill_cs = "DeviceRGB".to_string();
                    ctx.state.fill_pattern = None;
                    ctx.state.fill_color = Color::from_rgba(
                        clamp01(num(args, 0)),
                        clamp01(num(args, 1)),
                        clamp01(num(args, 2)),
                        1.0,
                    )
                    .unwrap_or(Color::BLACK);
                }
                ctx.diag.executed_ops += 1;
            }
            "RG" => {
                if !ctx.ignore_color_ops && args.len() >= 3 {
                    ctx.state.stroke_cs = "DeviceRGB".to_string();
                    ctx.state.stroke_pattern = None;
                    ctx.state.stroke_color = Color::from_rgba(
                        clamp01(num(args, 0)),
                        clamp01(num(args, 1)),
                        clamp01(num(args, 2)),
                        1.0,
                    )
                    .unwrap_or(Color::BLACK);
                }
                ctx.diag.executed_ops += 1;
            }
            "k" => {
                if !ctx.ignore_color_ops && args.len() >= 4 {
                    ctx.state.fill_cs = "DeviceCMYK".to_string();
                    ctx.state.fill_pattern = None;
                    ctx.state.fill_color = cmyk_to_color(
                        num(args, 0),
                        num(args, 1),
                        num(args, 2),
                        num(args, 3),
                    );
                }
                ctx.diag.executed_ops += 1;
            }
            "K" => {
                if !ctx.ignore_color_ops && args.len() >= 4 {
                    ctx.state.stroke_cs = "DeviceCMYK".to_string();
                    ctx.state.stroke_pattern = None;
                    ctx.state.stroke_color = cmyk_to_color(
                        num(args, 0),
                        num(args, 1),
                        num(args, 2),
                        num(args, 3),
                    );
                }
                ctx.diag.executed_ops += 1;
            }
            "cs" => {
                if !ctx.ignore_color_ops
                    && let Some(cs_name) = args.first().and_then(PdfObject::as_name)
                {
                    ctx.state.fill_cs = resolve_color_space_name(ctx.doc, resources, cs_name);
                    if ctx.state.fill_cs != "Pattern" {
                        ctx.state.fill_pattern = None;
                    }
                    if !matches!(
                        ctx.state.fill_cs.as_str(),
                        "DeviceGray" | "DeviceRGB" | "DeviceCMYK" | "Pattern"
                    ) {
                        ctx.diag
                            .record_unsupported(DiagnosticCategory::ColorSpace, cs_name);
                    }
                }
                ctx.diag.executed_ops += 1;
            }
            "CS" => {
                if !ctx.ignore_color_ops
                    && let Some(cs_name) = args.first().and_then(PdfObject::as_name)
                {
                    ctx.state.stroke_cs = resolve_color_space_name(ctx.doc, resources, cs_name);
                    if ctx.state.stroke_cs != "Pattern" {
                        ctx.state.stroke_pattern = None;
                    }
                    if !matches!(
                        ctx.state.stroke_cs.as_str(),
                        "DeviceGray" | "DeviceRGB" | "DeviceCMYK" | "Pattern"
                    ) {
                        ctx.diag
                            .record_unsupported(DiagnosticCategory::ColorSpace, cs_name);
                    }
                }
                ctx.diag.executed_ops += 1;
            }
            "sc" | "scn" => {
                if ctx.ignore_color_ops {
                    ctx.diag.executed_ops += 1;
                } else if ctx.state.fill_cs == "Pattern"
                    && let Some(pat_name) = args.last().and_then(PdfObject::as_name)
                {
                    ctx.state.fill_pattern = Some(pat_name.to_string());
                    ctx.diag.executed_ops += 1;
                } else if let Some(color) = color_from_cs(&ctx.state.fill_cs, args) {
                    ctx.state.fill_pattern = None;
                    ctx.state.fill_color = color;
                    ctx.diag.executed_ops += 1;
                } else {
                    ctx.diag
                        .record_unsupported(DiagnosticCategory::Operator, name);
                }
            }
            "SC" | "SCN" => {
                if ctx.ignore_color_ops {
                    ctx.diag.executed_ops += 1;
                } else if ctx.state.stroke_cs == "Pattern"
                    && let Some(pat_name) = args.last().and_then(PdfObject::as_name)
                {
                    ctx.state.stroke_pattern = Some(pat_name.to_string());
                    ctx.diag.executed_ops += 1;
                } else if let Some(color) = color_from_cs(&ctx.state.stroke_cs, args) {
                    ctx.state.stroke_pattern = None;
                    ctx.state.stroke_color = color;
                    ctx.diag.executed_ops += 1;
                } else {
                    ctx.diag
                        .record_unsupported(DiagnosticCategory::Operator, name);
                }
            }

            // Type 3 glyph metric operators
            "d0" => {
                ctx.ignore_color_ops = false;
                ctx.diag.executed_ops += 1;
            }
            "d1" => {
                ctx.ignore_color_ops = true;
                ctx.diag.executed_ops += 1;
            }

            // Phase 3: Text object & state operators
            "BT" => {
                ctx.text_matrix = Transform::identity();
                ctx.text_line_matrix = Transform::identity();
                ctx.diag.executed_ops += 1;
            }
            "ET" => {
                ctx.diag.executed_ops += 1;
            }
            "Tc" => {
                if !args.is_empty() {
                    ctx.state.text.char_spacing = num(args, 0);
                }
                ctx.diag.executed_ops += 1;
            }
            "Tw" => {
                if !args.is_empty() {
                    ctx.state.text.word_spacing = num(args, 0);
                }
                ctx.diag.executed_ops += 1;
            }
            "Tz" => {
                if !args.is_empty() {
                    ctx.state.text.horiz_scale = num(args, 0) / 100.0;
                }
                ctx.diag.executed_ops += 1;
            }
            "TL" => {
                if !args.is_empty() {
                    ctx.state.text.leading = num(args, 0);
                }
                ctx.diag.executed_ops += 1;
            }
            "Tf" => {
                if args.len() >= 2 {
                    if let Some(fk) = args[0].as_name() {
                        ctx.state.text.font_key = Some(fk.to_string());
                    }
                    ctx.state.text.font_size = num(args, 1);
                }
                ctx.diag.executed_ops += 1;
            }
            "Tr" => {
                if !args.is_empty() {
                    ctx.state.text.render_mode = args[0].as_i64().unwrap_or(0);
                }
                ctx.diag.executed_ops += 1;
            }
            "Ts" => {
                if !args.is_empty() {
                    ctx.state.text.rise = num(args, 0);
                }
                ctx.diag.executed_ops += 1;
            }
            "Td" => {
                if args.len() >= 2 {
                    let m = Transform::from_translate(num(args, 0), num(args, 1));
                    ctx.text_line_matrix = ctx.text_line_matrix.pre_concat(m);
                    ctx.text_matrix = ctx.text_line_matrix;
                }
                ctx.diag.executed_ops += 1;
            }
            "TD" => {
                if args.len() >= 2 {
                    let tx = num(args, 0);
                    let ty = num(args, 1);
                    ctx.state.text.leading = -ty;
                    let m = Transform::from_translate(tx, ty);
                    ctx.text_line_matrix = ctx.text_line_matrix.pre_concat(m);
                    ctx.text_matrix = ctx.text_line_matrix;
                }
                ctx.diag.executed_ops += 1;
            }
            "Tm" => {
                if args.len() >= 6 {
                    let m = Transform::from_row(
                        num(args, 0),
                        num(args, 1),
                        num(args, 2),
                        num(args, 3),
                        num(args, 4),
                        num(args, 5),
                    );
                    ctx.text_matrix = m;
                    ctx.text_line_matrix = m;
                }
                ctx.diag.executed_ops += 1;
            }
            "T*" => {
                let m = Transform::from_translate(0.0, -ctx.state.text.leading);
                ctx.text_line_matrix = ctx.text_line_matrix.pre_concat(m);
                ctx.text_matrix = ctx.text_line_matrix;
                ctx.diag.executed_ops += 1;
            }
            "Tj" => {
                if let Some(bytes) = args.first().and_then(PdfObject::as_bytes) {
                    show_text(ctx, resources, &mut font_cache, bytes, depth);
                }
                ctx.diag.executed_ops += 1;
            }
            "TJ" => {
                if let Some(arr) = args.first().and_then(PdfObject::as_array) {
                    for item in arr {
                        match item {
                            PdfObject::String(bytes) => {
                                show_text(ctx, resources, &mut font_cache, bytes, depth);
                            }
                            PdfObject::Integer(_) | PdfObject::Real(_) => {
                                let adj = item.as_f64().unwrap_or(0.0) as f32;
                                let tx = -(adj / 1000.0)
                                    * ctx.state.text.font_size
                                    * ctx.state.text.horiz_scale;
                                ctx.text_matrix =
                                    ctx.text_matrix.pre_concat(Transform::from_translate(tx, 0.0));
                            }
                            _ => {}
                        }
                    }
                }
                ctx.diag.executed_ops += 1;
            }
            "'" => {
                let m = Transform::from_translate(0.0, -ctx.state.text.leading);
                ctx.text_line_matrix = ctx.text_line_matrix.pre_concat(m);
                ctx.text_matrix = ctx.text_line_matrix;
                if let Some(bytes) = args.first().and_then(PdfObject::as_bytes) {
                    show_text(ctx, resources, &mut font_cache, bytes, depth);
                }
                ctx.diag.executed_ops += 1;
            }
            "\"" => {
                if args.len() >= 3 {
                    ctx.state.text.word_spacing = num(args, 0);
                    ctx.state.text.char_spacing = num(args, 1);
                    let m = Transform::from_translate(0.0, -ctx.state.text.leading);
                    ctx.text_line_matrix = ctx.text_line_matrix.pre_concat(m);
                    ctx.text_matrix = ctx.text_line_matrix;
                    if let Some(bytes) = args[2].as_bytes() {
                        show_text(ctx, resources, &mut font_cache, bytes, depth);
                    }
                }
                ctx.diag.executed_ops += 1;
            }

            // Phase 4: XObjects (Form & Image)
            "Do" => {
                if let Some(xobj_name) = args.first().and_then(PdfObject::as_name) {
                    render_xobject(ctx, resources, xobj_name, depth);
                }
                ctx.diag.executed_ops += 1;
            }

            // Structural / non-drawing operators treated as clean no-ops
            "BMC" | "BDC" | "EMC" | "MP" | "DP" | "BX" | "EX" | "ri" | "i" => {
                ctx.diag.executed_ops += 1;
            }

            // Unknown / not-yet-implemented operators: gracefully log & continue.
            other => {
                ctx.diag
                    .record_unsupported(DiagnosticCategory::Operator, other);
            }
        }
    }
}

fn finish_and_paint(
    ctx: &mut RenderContext<'_>,
    resources: &PdfDict,
    close_path: bool,
    do_fill: bool,
    do_stroke: bool,
    rule: FillRule,
) {
    if close_path {
        ctx.pb.close();
    }
    let builder = std::mem::take(&mut ctx.pb);
    ctx.current_point = None;
    ctx.subpath_start = None;
    let path = builder.finish();

    if let Some(ref p) = path {
        if do_fill {
            if let Some(pat_name) = ctx.state.fill_pattern.clone() {
                fill_with_pattern(ctx, resources, p, rule, &pat_name);
            } else {
                let paint = ctx.state.fill_paint();
                ctx.pixmap
                    .fill_path(p, &paint, rule, ctx.state.ctm, ctx.state.clip_mask.as_deref());
            }
        }
        if do_stroke {
            let paint = ctx.state.stroke_paint();
            let st = ctx.state.build_stroke();
            ctx.pixmap
                .stroke_path(p, &paint, &st, ctx.state.ctm, ctx.state.clip_mask.as_deref());
        }
        if let Some(clip_rule) = ctx.pending_clip.take() {
            apply_clip(ctx, p, clip_rule);
        }
    } else {
        ctx.pending_clip = None;
    }
}

fn apply_shading_op(ctx: &mut RenderContext<'_>, resources: &PdfDict, sh_name: &str) {
    let Some(sh_dict_obj) = resources.get("Shading") else {
        return;
    };
    let Ok(sh_table_val) = ctx.doc.resolve(sh_dict_obj) else {
        return;
    };
    let Some(sh_table) = sh_table_val.as_dict() else {
        return;
    };
    let Some(entry_obj) = sh_table.get(sh_name) else {
        return;
    };
    let Ok(entry_val) = ctx.doc.resolve(entry_obj) else {
        return;
    };
    let Some(shading_dict) = entry_val.as_dict() else {
        return;
    };

    render_shading(
        ctx.doc,
        shading_dict,
        ctx.state.ctm,
        ctx.pixmap,
        ctx.state.clip_mask.as_deref(),
        ctx.state.fill_alpha,
        ctx.state.blend_mode,
        ctx.diag,
    );
}

fn fill_with_pattern(
    ctx: &mut RenderContext<'_>,
    resources: &PdfDict,
    path: &Path,
    rule: FillRule,
    pat_name: &str,
) {
    let Some(pat_dict_obj) = resources.get("Pattern") else {
        return;
    };
    let Ok(pat_table_val) = ctx.doc.resolve(pat_dict_obj) else {
        return;
    };
    let Some(pat_table) = pat_table_val.as_dict() else {
        return;
    };
    let Some(entry_obj) = pat_table.get(pat_name) else {
        return;
    };
    let Ok(entry_val) = ctx.doc.resolve(entry_obj) else {
        return;
    };
    let Some(pat_dict) = entry_val.as_dict() else {
        return;
    };

    let pat_type = pat_dict
        .get("PatternType")
        .and_then(PdfObject::as_i64)
        .unwrap_or(0);
    if pat_type != 2 {
        ctx.diag
            .record_unsupported(DiagnosticCategory::Other, format!("PatternType:{pat_type}"));
        return;
    }

    let Some(sh_obj) = pat_dict.get("Shading") else {
        return;
    };
    let Ok(sh_val) = ctx.doc.resolve(sh_obj) else {
        return;
    };
    let Some(shading_dict) = sh_val.as_dict() else {
        return;
    };

    let pat_matrix = pat_dict
        .get("Matrix")
        .and_then(|o| ctx.doc.resolve(o).ok())
        .and_then(|o| {
            let arr = o.as_array()?;
            if arr.len() >= 6 {
                Some(Transform::from_row(
                    num(arr, 0),
                    num(arr, 1),
                    num(arr, 2),
                    num(arr, 3),
                    num(arr, 4),
                    num(arr, 5),
                ))
            } else {
                None
            }
        })
        .unwrap_or_else(Transform::identity);

    let shading_to_device = ctx.page_base_ctm.pre_concat(pat_matrix);

    // Clip shading strictly to the filled path (and any active clip_mask).
    let w = ctx.pixmap.width();
    let h = ctx.pixmap.height();
    let mut mask = if let Some(existing) = ctx.state.clip_mask.clone() {
        (*existing).clone()
    } else if let Some(m) = Mask::new(w, h) {
        let mut m = m;
        m.fill_path(path, rule, true, ctx.state.ctm);
        render_shading(
            ctx.doc,
            shading_dict,
            shading_to_device,
            ctx.pixmap,
            Some(&m),
            ctx.state.fill_alpha,
            ctx.state.blend_mode,
            ctx.diag,
        );
        return;
    } else {
        return;
    };
    mask.intersect_path(path, rule, true, ctx.state.ctm);

    render_shading(
        ctx.doc,
        shading_dict,
        shading_to_device,
        ctx.pixmap,
        Some(&mask),
        ctx.state.fill_alpha,
        ctx.state.blend_mode,
        ctx.diag,
    );
}

fn render_annotations(
    ctx: &mut RenderContext<'_>,
    page_resources: &PdfDict,
    annots: &[PdfObject],
) {
    for annot_obj in annots {
        let Ok(resolved) = ctx.doc.resolve(annot_obj) else {
            continue;
        };
        let Some(annot) = resolved.as_dict() else {
            continue;
        };

        let flags = annot.get("F").and_then(PdfObject::as_i64).unwrap_or(0);
        // Bit 2 (2) = Hidden, Bit 6 (32) = NoView
        if (flags & 2) != 0 || (flags & 32) != 0 {
            continue;
        }

        let Some(rect_obj) = annot.get("Rect") else {
            continue;
        };
        let Ok(rect_val) = ctx.doc.resolve(rect_obj) else {
            continue;
        };
        let Some(rect) = rect_val.as_array().and_then(Rect::from_objects) else {
            continue;
        };
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            continue;
        }

        // Path A: Normal appearance stream (/AP -> /N)
        if let Some(ap_stream) = resolve_annot_appearance(ctx.doc, annot) {
            ctx.state_stack.push(ctx.state.clone());

            let bbox = ap_stream
                .dict
                .get("BBox")
                .and_then(|o| ctx.doc.resolve(o).ok())
                .and_then(|o| Rect::from_objects(o.as_array()?))
                .unwrap_or(Rect {
                    x0: 0.0,
                    y0: 0.0,
                    x1: rect.width(),
                    y1: rect.height(),
                });

            let matrix = ap_stream
                .dict
                .get("Matrix")
                .and_then(|o| ctx.doc.resolve(o).ok())
                .and_then(|o| {
                    let arr = o.as_array()?;
                    if arr.len() >= 6 {
                        Some(Transform::from_row(
                            num(arr, 0),
                            num(arr, 1),
                            num(arr, 2),
                            num(arr, 3),
                            num(arr, 4),
                            num(arr, 5),
                        ))
                    } else {
                        None
                    }
                })
                .unwrap_or_else(Transform::identity);

            // Transform bbox corner/scale mapped by matrix into annotation /Rect.
            let mut p0 = tiny_skia::Point::from_xy(bbox.x0, bbox.y0);
            let mut p1 = tiny_skia::Point::from_xy(bbox.x1, bbox.y1);
            matrix.map_point(&mut p0);
            matrix.map_point(&mut p1);
            let tx_w = (p1.x - p0.x).abs().max(1e-4);
            let tx_h = (p1.y - p0.y).abs().max(1e-4);
            let sx = rect.width() / tx_w;
            let sy = rect.height() / tx_h;
            let a_to_page = Transform::from_row(
                sx,
                0.0,
                0.0,
                sy,
                rect.x0 - p0.x.min(p1.x) * sx,
                rect.y0 - p0.y.min(p1.y) * sy,
            );
            ctx.state.ctm = ctx.page_base_ctm.pre_concat(a_to_page).pre_concat(matrix);

            let mut clip_pb = PathBuilder::new();
            clip_pb.move_to(rect.x0, rect.y0);
            clip_pb.line_to(rect.x1, rect.y0);
            clip_pb.line_to(rect.x1, rect.y1);
            clip_pb.line_to(rect.x0, rect.y1);
            clip_pb.close();
            if let Some(cp) = clip_pb.finish() {
                let saved = ctx.state.ctm;
                ctx.state.ctm = ctx.page_base_ctm;
                apply_clip(ctx, &cp, FillRule::Winding);
                ctx.state.ctm = saved;
            }

            if let Ok(bytes) = decode_stream(&ap_stream) {
                let ops = parse_content_stream(&bytes, ctx.diag);
                let ap_res = ap_stream
                    .dict
                    .get("Resources")
                    .and_then(|o| ctx.doc.resolve(o).ok())
                    .and_then(|o| o.as_dict().cloned())
                    .unwrap_or_else(|| page_resources.clone());
                execute_ops(ctx, &ap_res, &ops, 1);
            }

            if let Some(prev) = ctx.state_stack.pop() {
                ctx.state = prev;
            }
            continue;
        }

        // Path B: Border fallback from /BS or /Border + /C
        let (width, style, dash) = parse_annot_border(ctx.doc, annot);
        if width <= 0.0 {
            continue;
        }
        let Some(color) = parse_annot_color(ctx.doc, annot.get("C")) else {
            continue;
        };

        let mut pb = PathBuilder::new();
        if style == "U" {
            pb.move_to(rect.x0, rect.y0);
            pb.line_to(rect.x1, rect.y0);
        } else {
            let half = width * 0.5;
            let x0 = rect.x0 + half;
            let y0 = rect.y0 + half;
            let x1 = (rect.x1 - half).max(x0);
            let y1 = (rect.y1 - half).max(y0);
            pb.move_to(x0, y0);
            pb.line_to(x1, y0);
            pb.line_to(x1, y1);
            pb.line_to(x0, y1);
            pb.close();
        }

        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(color);
            paint.anti_alias = true;
            let st_dash = if style == "D" && !dash.is_empty() && dash.iter().any(|&v| v > 0.0) {
                let mut intervals = dash;
                if intervals.len() % 2 == 1 {
                    intervals.extend_from_within(..);
                }
                StrokeDash::new(intervals, 0.0)
            } else {
                None
            };
            let stroke = Stroke {
                width,
                dash: st_dash,
                ..Stroke::default()
            };
            ctx.pixmap
                .stroke_path(&path, &paint, &stroke, ctx.page_base_ctm, None);
        }
    }
}

fn resolve_annot_appearance(doc: &PdfDocument, annot: &PdfDict) -> Option<PdfStream> {
    let ap_val = doc.resolve(annot.get("AP")?).ok()?;
    let ap_dict = ap_val.as_dict()?;
    let n_val = doc.resolve(ap_dict.get("N")?).ok()?;
    match n_val {
        PdfObject::Stream(s) => Some(s),
        PdfObject::Dictionary(sub) => {
            let state_key = annot
                .get("AS")
                .and_then(|o| doc.resolve(o).ok())
                .and_then(|o| o.as_name().map(str::to_owned));
            let chosen = state_key
                .as_deref()
                .and_then(|k| sub.get(k))
                .or_else(|| sub.values().next())?;
            doc.resolve(chosen).ok()?.as_stream().cloned()
        }
        _ => None,
    }
}

fn parse_annot_border(doc: &PdfDocument, annot: &PdfDict) -> (f32, String, Vec<f32>) {
    if let Some(bs_obj) = annot.get("BS")
        && let Ok(bs_val) = doc.resolve(bs_obj)
        && let Some(bs) = bs_val.as_dict()
    {
        let width = bs.get("W").and_then(PdfObject::as_f64).unwrap_or(1.0) as f32;
        let style = bs
            .get("S")
            .and_then(PdfObject::as_name)
            .unwrap_or("S")
            .to_string();
        let dash = bs
            .get("D")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(|o| {
                Some(
                    o.as_array()?
                        .iter()
                        .filter_map(PdfObject::as_f64)
                        .map(|v| v as f32)
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_else(|| {
                if style == "D" {
                    vec![3.0]
                } else {
                    Vec::new()
                }
            });
        return (width, style, dash);
    }

    if let Some(border_obj) = annot.get("Border")
        && let Ok(border_val) = doc.resolve(border_obj)
        && let Some(arr) = border_val.as_array()
    {
        let width = arr.get(2).and_then(PdfObject::as_f64).unwrap_or(1.0) as f32;
        let dash = arr
            .get(3)
            .and_then(PdfObject::as_array)
            .map(|d| {
                d.iter()
                    .filter_map(PdfObject::as_f64)
                    .map(|v| v as f32)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let style = if dash.is_empty() { "S" } else { "D" }.to_string();
        return (width, style, dash);
    }

    (0.0, "S".to_string(), Vec::new())
}

fn parse_annot_color(doc: &PdfDocument, c_obj: Option<&PdfObject>) -> Option<Color> {
    let Some(raw) = c_obj else {
        return Some(Color::BLACK);
    };
    let resolved = doc.resolve(raw).ok()?;
    let arr = resolved.as_array()?;
    match arr.len() {
        0 => None, // explicit transparent
        1 => {
            let g = clamp01(num(arr, 0));
            Color::from_rgba(g, g, g, 1.0)
        }
        3 => Color::from_rgba(
            clamp01(num(arr, 0)),
            clamp01(num(arr, 1)),
            clamp01(num(arr, 2)),
            1.0,
        ),
        4 => Some(cmyk_to_color(
            num(arr, 0),
            num(arr, 1),
            num(arr, 2),
            num(arr, 3),
        )),
        _ => Some(Color::BLACK),
    }
}

fn apply_clip(ctx: &mut RenderContext<'_>, path: &Path, rule: FillRule) {
    let w = ctx.pixmap.width();
    let h = ctx.pixmap.height();
    if let Some(ref mut mask_arc) = ctx.state.clip_mask {
        Arc::make_mut(mask_arc).intersect_path(path, rule, true, ctx.state.ctm);
    } else if let Some(mut mask) = Mask::new(w, h) {
        mask.fill_path(path, rule, true, ctx.state.ctm);
        ctx.state.clip_mask = Some(Arc::new(mask));
    }
}

fn apply_ext_gstate(ctx: &mut RenderContext<'_>, resources: &PdfDict, gs_name: &str) {
    let Some(gs_dict_obj) = resources.get("ExtGState") else {
        return;
    };
    let Ok(gs_table_val) = ctx.doc.resolve(gs_dict_obj) else {
        return;
    };
    let Some(gs_table) = gs_table_val.as_dict() else {
        return;
    };
    let Some(entry_obj) = gs_table.get(gs_name) else {
        return;
    };
    let Ok(entry_val) = ctx.doc.resolve(entry_obj) else {
        return;
    };
    let Some(entry) = entry_val.as_dict() else {
        return;
    };

    if let Some(ca) = entry.get("ca").and_then(PdfObject::as_f64) {
        ctx.state.fill_alpha = clamp01(ca as f32);
    }
    if let Some(ca_stroke) = entry.get("CA").and_then(PdfObject::as_f64) {
        ctx.state.stroke_alpha = clamp01(ca_stroke as f32);
    }
    if let Some(lw) = entry.get("LW").and_then(PdfObject::as_f64) {
        ctx.state.line_width = (lw as f32).max(0.0);
    }
    if let Some(lc) = entry.get("LC").and_then(PdfObject::as_i64) {
        ctx.state.line_cap = line_cap_from_int(lc);
    }
    if let Some(lj) = entry.get("LJ").and_then(PdfObject::as_i64) {
        ctx.state.line_join = line_join_from_int(lj);
    }
    if let Some(ml) = entry.get("ML").and_then(PdfObject::as_f64) {
        ctx.state.miter_limit = (ml as f32).max(1.0);
    }
    if let Some(bm_obj) = entry.get("BM") {
        let bm_name = bm_obj
            .as_name()
            .or_else(|| bm_obj.as_array().and_then(|a| a.first()?.as_name()));
        if let Some(name) = bm_name {
            ctx.state.blend_mode = map_blend_mode(name);
        }
    }
}

fn map_blend_mode(name: &str) -> BlendMode {
    match name {
        "Multiply" => BlendMode::Multiply,
        "Screen" => BlendMode::Screen,
        "Overlay" => BlendMode::Overlay,
        "Darken" => BlendMode::Darken,
        "Lighten" => BlendMode::Lighten,
        "ColorDodge" => BlendMode::ColorDodge,
        "ColorBurn" => BlendMode::ColorBurn,
        "HardLight" => BlendMode::HardLight,
        "SoftLight" => BlendMode::SoftLight,
        "Difference" => BlendMode::Difference,
        "Exclusion" => BlendMode::Exclusion,
        "Hue" => BlendMode::Hue,
        "Saturation" => BlendMode::Saturation,
        "Color" => BlendMode::Color,
        "Luminosity" => BlendMode::Luminosity,
        _ => BlendMode::SourceOver,
    }
}

fn show_text(
    ctx: &mut RenderContext<'_>,
    resources: &PdfDict,
    font_cache: &mut HashMap<String, Option<Arc<ResolvedFont>>>,
    bytes: &[u8],
    depth: usize,
) {
    let Some(font_key) = ctx.state.text.font_key.clone() else {
        return;
    };

    let font_opt = font_cache
        .entry(font_key.clone())
        .or_insert_with(|| lookup_font(ctx.doc, resources, &font_key))
        .clone();

    let Some(font) = font_opt else {
        ctx.diag.record_unsupported(
            DiagnosticCategory::FontSubtype,
            format!("unresolved:{font_key}"),
        );
        return;
    };

    if let Some(type3) = font.type3() {
        show_type3_text(ctx, resources, &font, type3, bytes, depth);
        return;
    }

    let glyphs = font.decode_text(bytes);
    let font_size = ctx.state.text.font_size;
    let h_scale = ctx.state.text.horiz_scale;
    let rise = ctx.state.text.rise;
    let upem = font.units_per_em.max(1.0);
    let mode = ctx.state.text.render_mode;

    for g in glyphs {
        if let Some(gid) = g.glyph_id {
            if mode != 3
                && mode != 7
                && let Some(path) = font.outline_glyph(gid)
            {
                let glyph_scale = Transform::from_row(
                    font_size * h_scale / upem,
                    0.0,
                    0.0,
                    font_size / upem,
                    0.0,
                    rise,
                );
                let tf = ctx
                    .state
                    .ctm
                    .pre_concat(ctx.text_matrix)
                    .pre_concat(glyph_scale);
                let do_fill = matches!(mode, 0 | 2 | 4 | 6);
                let do_stroke = matches!(mode, 1 | 2 | 5 | 6);

                if do_fill {
                    let paint = ctx.state.fill_paint();
                    ctx.pixmap.fill_path(
                        &path,
                        &paint,
                        FillRule::Winding,
                        tf,
                        ctx.state.clip_mask.as_deref(),
                    );
                }
                if do_stroke {
                    let paint = ctx.state.stroke_paint();
                    let mut st = ctx.state.build_stroke();
                    st.width *= upem / font_size.abs().max(1.0);
                    ctx.pixmap
                        .stroke_path(&path, &paint, &st, tf, ctx.state.clip_mask.as_deref());
                }
            }
        } else if !g.is_space {
            ctx.diag.record_unsupported(
                DiagnosticCategory::Other,
                format!("missing_glyph:{}", font.base_font),
            );
        }

        let extra_space = if g.is_space {
            ctx.state.text.word_spacing
        } else {
            0.0
        };
        let tx = ((g.width_1000 / 1000.0) * font_size + ctx.state.text.char_spacing + extra_space)
            * h_scale;
        ctx.text_matrix = ctx.text_matrix.pre_concat(Transform::from_translate(tx, 0.0));
    }
}

fn show_type3_text(
    ctx: &mut RenderContext<'_>,
    resources: &PdfDict,
    font: &ResolvedFont,
    type3: &Type3Font,
    bytes: &[u8],
    depth: usize,
) {
    let font_size = ctx.state.text.font_size;
    let h_scale = ctx.state.text.horiz_scale;
    let rise = ctx.state.text.rise;
    let mode = ctx.state.text.render_mode;
    let text_scale_rise = Transform::from_row(font_size * h_scale, 0.0, 0.0, font_size, 0.0, rise);
    let t3_res = type3.resources.as_ref().unwrap_or(resources);

    for &b in bytes {
        let glyph_name = font.type3_glyph_name(b);
        let ops_opt = glyph_name
            .as_deref()
            .and_then(|name| type3.char_proc_ops(ctx.doc, name));

        let w_glyph = font
            .raw_width_for_code(b as u32)
            .or_else(|| {
                ops_opt.as_ref().and_then(|ops| {
                    ops.iter()
                        .find(|op| op.operator == "d0" || op.operator == "d1")
                        .and_then(|op| op.operands.first()?.as_f64().map(|v| v as f32))
                })
            })
            .unwrap_or(0.0);

        if mode != 3
            && mode != 7
            && let Some(ops) = ops_opt
        {
            let char_ctm = ctx
                .state
                .ctm
                .pre_concat(ctx.text_matrix)
                .pre_concat(text_scale_rise)
                .pre_concat(type3.font_matrix);

            let saved_state_depth = ctx.state_stack.len();
            ctx.state_stack.push(ctx.state.clone());
            let saved_tm = ctx.text_matrix;
            let saved_tlm = ctx.text_line_matrix;
            let saved_pb = std::mem::take(&mut ctx.pb);
            let saved_cp = ctx.current_point.take();
            let saved_ss = ctx.subpath_start.take();
            let saved_clip = ctx.pending_clip.take();
            let saved_ignore_color = ctx.ignore_color_ops;

            ctx.state.ctm = char_ctm;
            ctx.ignore_color_ops = false;
            ctx.diag.total_ops += ops.len();
            execute_ops(ctx, t3_res, &ops, depth + 1);

            ctx.state_stack.truncate(saved_state_depth + 1);
            if let Some(prev) = ctx.state_stack.pop() {
                ctx.state = prev;
            }
            ctx.text_matrix = saved_tm;
            ctx.text_line_matrix = saved_tlm;
            ctx.pb = saved_pb;
            ctx.current_point = saved_cp;
            ctx.subpath_start = saved_ss;
            ctx.pending_clip = saved_clip;
            ctx.ignore_color_ops = saved_ignore_color;
        }

        let extra_space = if b == 0x20 {
            ctx.state.text.word_spacing
        } else {
            0.0
        };
        let w_text = w_glyph * type3.font_matrix.sx;
        let tx = (w_text * font_size + ctx.state.text.char_spacing + extra_space) * h_scale;
        ctx.text_matrix = ctx.text_matrix.pre_concat(Transform::from_translate(tx, 0.0));
    }
}

fn lookup_font(doc: &PdfDocument, resources: &PdfDict, key: &str) -> Option<Arc<ResolvedFont>> {
    let fonts_obj = resources.get("Font")?;
    let fonts_val = doc.resolve(fonts_obj).ok()?;
    let fonts_dict = fonts_val.as_dict()?;
    let entry = fonts_dict.get(key)?;
    doc.resolve_font(entry)
}

fn render_xobject(
    ctx: &mut RenderContext<'_>,
    resources: &PdfDict,
    xobj_name: &str,
    depth: usize,
) {
    let Some(xo_dict_obj) = resources.get("XObject") else {
        return;
    };
    let Ok(xo_table_val) = ctx.doc.resolve(xo_dict_obj) else {
        return;
    };
    let Some(xo_table) = xo_table_val.as_dict() else {
        return;
    };
    let Some(entry_obj) = xo_table.get(xobj_name) else {
        return;
    };
    let Ok(entry_val) = ctx.doc.resolve(entry_obj) else {
        return;
    };
    let Some(stream) = entry_val.as_stream() else {
        return;
    };

    let subtype = stream
        .dict
        .get("Subtype")
        .and_then(PdfObject::as_name)
        .unwrap_or("Unknown");

    match subtype {
        "Form" => {
            ctx.state_stack.push(ctx.state.clone());

            if let Some(m_obj) = stream.dict.get("Matrix")
                && let Ok(m_val) = ctx.doc.resolve(m_obj)
                && let Some(arr) = m_val.as_array()
                && arr.len() >= 6
            {
                let m = Transform::from_row(
                    num(arr, 0),
                    num(arr, 1),
                    num(arr, 2),
                    num(arr, 3),
                    num(arr, 4),
                    num(arr, 5),
                );
                ctx.state.ctm = ctx.state.ctm.pre_concat(m);
            }

            if let Some(bb_obj) = stream.dict.get("BBox")
                && let Ok(bb_val) = ctx.doc.resolve(bb_obj)
                && let Some(arr) = bb_val.as_array()
                && let Some(rect) = Rect::from_objects(arr)
            {
                let mut pb = PathBuilder::new();
                pb.move_to(rect.x0, rect.y0);
                pb.line_to(rect.x1, rect.y0);
                pb.line_to(rect.x1, rect.y1);
                pb.line_to(rect.x0, rect.y1);
                pb.close();
                if let Some(clip_path) = pb.finish() {
                    apply_clip(ctx, &clip_path, FillRule::Winding);
                }
            }

            match decode_stream(stream) {
                Ok(bytes) => {
                    let ops = parse_content_stream(&bytes, ctx.diag);
                    ctx.diag.total_ops += ops.len();
                    let form_res = stream
                        .dict
                        .get("Resources")
                        .and_then(|o| ctx.doc.resolve(o).ok())
                        .and_then(|o| o.as_dict().cloned())
                        .unwrap_or_else(|| resources.clone());
                    execute_ops(ctx, &form_res, &ops, depth + 1);
                }
                Err(PdfError::UnsupportedFeature { category, name }) if category == "Filter" => {
                    ctx.diag.record_unsupported(DiagnosticCategory::Filter, name);
                }
                Err(e) => {
                    ctx.diag
                        .warn(format!("failed to decode Form XObject /{xobj_name}: {e}"));
                }
            }

            if let Some(prev) = ctx.state_stack.pop() {
                ctx.state = prev;
            }
        }
        "Image" => {
            if let Some(img) = decode_image_xobject(ctx.doc, stream, ctx.state.fill_color, ctx.diag)
            {
                let img_w = img.width() as f32;
                let img_h = img.height() as f32;
                let img_to_pdf =
                    Transform::from_row(1.0 / img_w, 0.0, 0.0, -1.0 / img_h, 0.0, 1.0);
                let draw_tf = ctx.state.ctm.pre_concat(img_to_pdf);
                let paint = PixmapPaint {
                    opacity: ctx.state.fill_alpha,
                    blend_mode: ctx.state.blend_mode,
                    quality: FilterQuality::Bilinear,
                };
                ctx.pixmap.draw_pixmap(
                    0,
                    0,
                    img.as_ref(),
                    &paint,
                    draw_tf,
                    ctx.state.clip_mask.as_deref(),
                );
            }
        }
        other => {
            ctx.diag
                .record_unsupported(DiagnosticCategory::XObjectSubtype, other);
        }
    }
}

fn decode_image_xobject(
    doc: &PdfDocument,
    stream: &PdfStream,
    stencil_color: Color,
    diag: &mut PageDiagnostics,
) -> Option<Pixmap> {
    let w = stream.dict.get("Width").and_then(PdfObject::as_i64)? as u32;
    let h = stream.dict.get("Height").and_then(PdfObject::as_i64)? as u32;
    if w == 0 || h == 0 {
        return None;
    }

    let filters = stream_filters(stream).unwrap_or_default();
    let is_image_mask = stream
        .dict
        .get("ImageMask")
        .and_then(|o| match o {
            PdfObject::Bool(b) => Some(*b),
            _ => None,
        })
        .unwrap_or(false);

    let mut rgba: Vec<u8> = if let Some(last) = filters.last()
        && matches!(last.as_str(), "DCTDecode" | "DCT")
    {
        let jpeg_bytes = strip_last_filter_and_decode(stream, &filters, "DCTDecode", diag)?;
        let decode_inverts = stream
            .dict
            .get("Decode")
            .and_then(PdfObject::as_array)
            .and_then(|a| a.first().and_then(PdfObject::as_f64))
            .map(|v| v > 0.5)
            .unwrap_or(false);
        let pdf_is_cmyk = stream
            .dict
            .get("ColorSpace")
            .and_then(|o| doc.resolve(o).ok())
            .is_some_and(|cs| matches!(resolve_image_cs_kind(doc, Some(&cs)), ImageCs::Cmyk));

        decode_jpeg_to_rgba(&jpeg_bytes, w, h, pdf_is_cmyk, decode_inverts, diag)?
    } else if let Some(last) = filters.last()
        && matches!(last.as_str(), "JPXDecode" | "JPX")
    {
        let jpx_bytes = strip_last_filter_and_decode(stream, &filters, "JPXDecode", diag)?;
        decode_jpx_to_rgba(&jpx_bytes, w, h, diag)?
    } else if filters.iter().any(|f| f == "JBIG2Decode") {
        diag.record_unsupported(DiagnosticCategory::Filter, "JBIG2Decode");
        return None;
    } else {
        let decoded = match decode_stream(stream) {
            Ok(b) => b,
            Err(PdfError::UnsupportedFeature { category, name }) if category == "Filter" => {
                diag.record_unsupported(DiagnosticCategory::Filter, name);
                return None;
            }
            Err(e) => {
                diag.warn(format!("image stream decode failed: {e}"));
                return None;
            }
        };

        let bpc = stream
            .dict
            .get("BitsPerComponent")
            .and_then(PdfObject::as_i64)
            .unwrap_or(if is_image_mask { 1 } else { 8 })
            .max(1) as usize;

        if is_image_mask {
            let invert = stream
                .dict
                .get("Decode")
                .and_then(PdfObject::as_array)
                .and_then(|a| a.first().and_then(PdfObject::as_f64))
                .map(|v| v > 0.5)
                .unwrap_or(false);
            let sr = (clamp01(stencil_color.red()) * 255.0).round() as u8;
            let sg = (clamp01(stencil_color.green()) * 255.0).round() as u8;
            let sb = (clamp01(stencil_color.blue()) * 255.0).round() as u8;
            let row_bytes = (w as usize).div_ceil(8);
            let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let byte = decoded.get(y * row_bytes + x / 8).copied().unwrap_or(0);
                    let bit = (byte >> (7 - (x % 8))) & 1;
                    let paint_it = if invert { bit == 1 } else { bit == 0 };
                    if paint_it {
                        let idx = (y * w as usize + x) * 4;
                        out[idx] = sr;
                        out[idx + 1] = sg;
                        out[idx + 2] = sb;
                        out[idx + 3] = 255;
                    }
                }
            }
            out
        } else {
            decode_raw_image_pixels(doc, stream, &decoded, w, h, bpc, diag)?
        }
    };

    // Apply optional /SMask soft mask alpha stream.
    if let Some(smask_obj) = stream.dict.get("SMask")
        && let Ok(smask_val) = doc.resolve(smask_obj)
        && let Some(smask_stream) = smask_val.as_stream()
        && let (Some(mw), Some(mh)) = (
            smask_stream.dict.get("Width").and_then(PdfObject::as_i64),
            smask_stream.dict.get("Height").and_then(PdfObject::as_i64),
        )
        && mw > 0
        && mh > 0
        && let Ok(mask_bytes) = decode_stream(smask_stream)
    {
        let mw = mw as usize;
        let mh = mh as usize;
        let bpc = smask_stream
            .dict
            .get("BitsPerComponent")
            .and_then(PdfObject::as_i64)
            .unwrap_or(8) as usize;
        for y in 0..h as usize {
            let my = y * mh / h as usize;
            for x in 0..w as usize {
                let mx = x * mw / w as usize;
                let alpha = if bpc == 8 {
                    mask_bytes.get(my * mw + mx).copied().unwrap_or(255)
                } else {
                    255
                };
                rgba[(y * w as usize + x) * 4 + 3] = alpha;
            }
        }
    }

    // Convert straight RGBA -> premultiplied RGBA for tiny-skia.
    let mut pixmap = Pixmap::new(w, h)?;
    let dst = pixmap.pixels_mut();
    for (px_dst, chunk) in dst.iter_mut().zip(rgba.chunks_exact(4)) {
        if let Some(pm) = PremultipliedColorU8::from_rgba(chunk[0], chunk[1], chunk[2], chunk[3]) {
            *px_dst = pm;
        }
    }
    Some(pixmap)
}

fn strip_last_filter_and_decode(
    stream: &PdfStream,
    filters: &[String],
    label: &str,
    diag: &mut PageDiagnostics,
) -> Option<Vec<u8>> {
    if filters.len() == 1 {
        return Some(stream.data.clone());
    }
    let mut tmp = stream.clone();
    let pre_filters: Vec<PdfObject> = filters[..filters.len() - 1]
        .iter()
        .map(|s| PdfObject::Name(s.clone()))
        .collect();
    tmp.dict
        .insert("Filter".to_string(), PdfObject::Array(pre_filters));
    match decode_stream(&tmp) {
        Ok(b) => Some(b),
        Err(e) => {
            diag.warn(format!("image pre-{label} filter failed: {e}"));
            None
        }
    }
}

/// Converts CMYK pixel buffer to straight RGBA8, accounting for Adobe APP14 inversion
/// and PDF `/Decode` array inversion.
pub fn cmyk_pixels_to_rgba(raw_cmyk: &[u8], adobe_app14: bool, decode_inverts: bool) -> Vec<u8> {
    let invert_flag = adobe_app14 ^ decode_inverts;
    let mut rgba = Vec::with_capacity(raw_cmyk.len());
    for chunk in raw_cmyk.chunks_exact(4) {
        let (c, m, y, k) = (
            chunk[0] as u32,
            chunk[1] as u32,
            chunk[2] as u32,
            chunk[3] as u32,
        );
        let (r, g, b) = if invert_flag {
            // Adobe-inverted: 255 = no ink (white), 0 = full ink
            ((c * k) / 255, (m * k) / 255, (y * k) / 255)
        } else {
            // Standard: 0 = no ink (white), 255 = full ink
            (
                ((255 - c) * (255 - k)) / 255,
                ((255 - m) * (255 - k)) / 255,
                ((255 - y) * (255 - k)) / 255,
            )
        };
        rgba.extend_from_slice(&[r as u8, g as u8, b as u8, 255]);
    }
    rgba
}

fn decode_jpeg_to_rgba(
    jpeg_bytes: &[u8],
    target_w: u32,
    target_h: u32,
    pdf_is_cmyk: bool,
    decode_inverts: bool,
    diag: &mut PageDiagnostics,
) -> Option<Vec<u8>> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::colorspace::ColorSpace as JpegCs;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let mut hdr_decoder = JpegDecoder::new(Cursor::new(jpeg_bytes));
    let _ = hdr_decoder.decode_headers();
    let input_cs = hdr_decoder.input_colorspace();
    let is_cmyk = pdf_is_cmyk || matches!(input_cs, Some(JpegCs::CMYK | JpegCs::YCCK));

    if is_cmyk {
        // zune-jpeg 0.5 already normalizes Adobe APP14 CMYK/YCCK streams into standard
        // ink values (0 = no ink / white, 255 = full ink), so only invert when PDF /Decode asks.
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(JpegCs::CMYK);
        let mut dec = JpegDecoder::new_with_options(Cursor::new(jpeg_bytes), opts);
        match dec.decode() {
            Ok(raw_cmyk) => {
                let (jw, jh) = dec
                    .dimensions()
                    .map(|(a, b)| (a as u32, b as u32))
                    .unwrap_or((target_w, target_h));
                let rgba = cmyk_pixels_to_rgba(&raw_cmyk, false, decode_inverts);
                return resize_rgba_if_needed(rgba, jw, jh, target_w, target_h);
            }
            Err(e) => {
                diag.warn(format!("CMYK DCTDecode failed: {e:?}"));
                return None;
            }
        }
    }

    match image::load_from_memory_with_format(jpeg_bytes, ImageFormat::Jpeg) {
        Ok(img) => {
            let mut rgb = img.to_rgba8();
            if rgb.width() != target_w || rgb.height() != target_h {
                rgb = image::imageops::resize(
                    &rgb,
                    target_w,
                    target_h,
                    image::imageops::FilterType::Triangle,
                );
            }
            Some(rgb.into_raw())
        }
        Err(e) => {
            diag.warn(format!("DCTDecode JPEG failed: {e}"));
            None
        }
    }
}

fn decode_jpx_to_rgba(
    jpx_bytes: &[u8],
    target_w: u32,
    target_h: u32,
    diag: &mut PageDiagnostics,
) -> Option<Vec<u8>> {
    use hayro_jpeg2000::{ColorSpace as JpxCs, DecodeSettings, DecoderContext, Image as JpxImage};

    let jpx = match JpxImage::new(jpx_bytes, &DecodeSettings::default()) {
        Ok(img) => img,
        Err(e) => {
            diag.warn(format!("JPXDecode header failed: {e:?}"));
            return None;
        }
    };
    let jw = jpx.width();
    let jh = jpx.height();
    let has_alpha = jpx.has_alpha();
    let cs = jpx.color_space().clone();

    let mut ctx = DecoderContext::default();
    let decoded = match jpx.decode(&mut ctx) {
        Ok(d) => d,
        Err(e) => {
            diag.warn(format!("JPXDecode failed: {e:?}"));
            return None;
        }
    };
    let data = match decoded.data_u8() {
        Ok(d) => d,
        Err(e) => {
            diag.warn(format!("JPXDecode data_u8 failed: {e:?}"));
            return None;
        }
    };

    let n_base = match cs {
        JpxCs::Gray => 1,
        JpxCs::RGB => 3,
        JpxCs::CMYK => 4,
        JpxCs::Unknown { num_channels } => num_channels as usize,
        JpxCs::Icc { num_channels, .. } => num_channels as usize,
    };
    let stride = n_base + usize::from(has_alpha);
    let px_count = (jw as usize) * (jh as usize);
    let mut rgba = vec![255u8; px_count * 4];

    for i in 0..px_count {
        let base = i * stride;
        let dst = i * 4;
        match n_base {
            1 => {
                let g = data.get(base).copied().unwrap_or(0);
                rgba[dst] = g;
                rgba[dst + 1] = g;
                rgba[dst + 2] = g;
            }
            4 => {
                let c = data.get(base).copied().unwrap_or(0) as f32 / 255.0;
                let m = data.get(base + 1).copied().unwrap_or(0) as f32 / 255.0;
                let y = data.get(base + 2).copied().unwrap_or(0) as f32 / 255.0;
                let k = data.get(base + 3).copied().unwrap_or(0) as f32 / 255.0;
                rgba[dst] = ((1.0 - c) * (1.0 - k) * 255.0).round() as u8;
                rgba[dst + 1] = ((1.0 - m) * (1.0 - k) * 255.0).round() as u8;
                rgba[dst + 2] = ((1.0 - y) * (1.0 - k) * 255.0).round() as u8;
            }
            _ => {
                rgba[dst] = data.get(base).copied().unwrap_or(0);
                rgba[dst + 1] = data.get(base + 1).copied().unwrap_or(0);
                rgba[dst + 2] = data.get(base + 2).copied().unwrap_or(0);
            }
        }
        rgba[dst + 3] = if has_alpha {
            data.get(base + n_base).copied().unwrap_or(255)
        } else {
            255
        };
    }

    resize_rgba_if_needed(rgba, jw, jh, target_w, target_h)
}

fn resize_rgba_if_needed(
    rgba: Vec<u8>,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    if src_w == dst_w && src_h == dst_h {
        return Some(rgba);
    }
    let buf = image::RgbaImage::from_raw(src_w, src_h, rgba)?;
    let resized = image::imageops::resize(&buf, dst_w, dst_h, image::imageops::FilterType::Triangle);
    Some(resized.into_raw())
}

fn decode_raw_image_pixels(
    doc: &PdfDocument,
    stream: &PdfStream,
    decoded: &[u8],
    w: u32,
    h: u32,
    bpc: usize,
    diag: &mut PageDiagnostics,
) -> Option<Vec<u8>> {
    let cs_resolved = stream
        .dict
        .get("ColorSpace")
        .and_then(|o| doc.resolve(o).ok());

    let cs_kind = resolve_image_cs_kind(doc, cs_resolved.as_ref());
    let w_usize = w as usize;
    let h_usize = h as usize;
    let mut rgba = vec![0u8; w_usize * h_usize * 4];

    match cs_kind {
        ImageCs::Gray => match bpc {
            8 => {
                for i in 0..w_usize * h_usize {
                    let g = decoded.get(i).copied().unwrap_or(0);
                    let idx = i * 4;
                    rgba[idx] = g;
                    rgba[idx + 1] = g;
                    rgba[idx + 2] = g;
                    rgba[idx + 3] = 255;
                }
            }
            4 => {
                let row_bytes = w_usize.div_ceil(2);
                for y in 0..h_usize {
                    for x in 0..w_usize {
                        let byte = decoded.get(y * row_bytes + x / 2).copied().unwrap_or(0);
                        let nibble = if x % 2 == 0 { byte >> 4 } else { byte & 0x0F };
                        let g = nibble * 17;
                        let idx = (y * w_usize + x) * 4;
                        rgba[idx] = g;
                        rgba[idx + 1] = g;
                        rgba[idx + 2] = g;
                        rgba[idx + 3] = 255;
                    }
                }
            }
            1 => {
                let row_bytes = w_usize.div_ceil(8);
                for y in 0..h_usize {
                    for x in 0..w_usize {
                        let byte = decoded.get(y * row_bytes + x / 8).copied().unwrap_or(0);
                        let bit = (byte >> (7 - (x % 8))) & 1;
                        let g = if bit == 1 { 255 } else { 0 };
                        let idx = (y * w_usize + x) * 4;
                        rgba[idx] = g;
                        rgba[idx + 1] = g;
                        rgba[idx + 2] = g;
                        rgba[idx + 3] = 255;
                    }
                }
            }
            _ => {
                diag.record_unsupported(
                    DiagnosticCategory::ColorSpace,
                    format!("DeviceGray:{bpc}bpc"),
                );
                return None;
            }
        },
        ImageCs::Rgb => {
            for i in 0..w_usize * h_usize {
                let si = i * 3;
                let di = i * 4;
                rgba[di] = decoded.get(si).copied().unwrap_or(0);
                rgba[di + 1] = decoded.get(si + 1).copied().unwrap_or(0);
                rgba[di + 2] = decoded.get(si + 2).copied().unwrap_or(0);
                rgba[di + 3] = 255;
            }
        }
        ImageCs::Cmyk => {
            for i in 0..w_usize * h_usize {
                let si = i * 4;
                let di = i * 4;
                let c = decoded.get(si).copied().unwrap_or(0) as f32 / 255.0;
                let m = decoded.get(si + 1).copied().unwrap_or(0) as f32 / 255.0;
                let y = decoded.get(si + 2).copied().unwrap_or(0) as f32 / 255.0;
                let k = decoded.get(si + 3).copied().unwrap_or(0) as f32 / 255.0;
                rgba[di] = ((1.0 - c) * (1.0 - k) * 255.0).round() as u8;
                rgba[di + 1] = ((1.0 - m) * (1.0 - k) * 255.0).round() as u8;
                rgba[di + 2] = ((1.0 - y) * (1.0 - k) * 255.0).round() as u8;
                rgba[di + 3] = 255;
            }
        }
        ImageCs::Indexed {
            base_channels,
            palette,
        } => {
            for y in 0..h_usize {
                for x in 0..w_usize {
                    let color_idx = match bpc {
                        8 => decoded.get(y * w_usize + x).copied().unwrap_or(0) as usize,
                        4 => {
                            let row_bytes = w_usize.div_ceil(2);
                            let byte = decoded.get(y * row_bytes + x / 2).copied().unwrap_or(0);
                            (if x % 2 == 0 { byte >> 4 } else { byte & 0x0F }) as usize
                        }
                        1 => {
                            let row_bytes = w_usize.div_ceil(8);
                            let byte = decoded.get(y * row_bytes + x / 8).copied().unwrap_or(0);
                            ((byte >> (7 - (x % 8))) & 1) as usize
                        }
                        _ => 0,
                    };
                    let pi = color_idx * base_channels;
                    let di = (y * w_usize + x) * 4;
                    if base_channels == 1 {
                        let g = palette.get(pi).copied().unwrap_or(0);
                        rgba[di] = g;
                        rgba[di + 1] = g;
                        rgba[di + 2] = g;
                    } else if base_channels == 4 {
                        let c = palette.get(pi).copied().unwrap_or(0) as f32 / 255.0;
                        let m = palette.get(pi + 1).copied().unwrap_or(0) as f32 / 255.0;
                        let yv = palette.get(pi + 2).copied().unwrap_or(0) as f32 / 255.0;
                        let k = palette.get(pi + 3).copied().unwrap_or(0) as f32 / 255.0;
                        rgba[di] = ((1.0 - c) * (1.0 - k) * 255.0).round() as u8;
                        rgba[di + 1] = ((1.0 - m) * (1.0 - k) * 255.0).round() as u8;
                        rgba[di + 2] = ((1.0 - yv) * (1.0 - k) * 255.0).round() as u8;
                    } else {
                        rgba[di] = palette.get(pi).copied().unwrap_or(0);
                        rgba[di + 1] = palette.get(pi + 1).copied().unwrap_or(0);
                        rgba[di + 2] = palette.get(pi + 2).copied().unwrap_or(0);
                    }
                    rgba[di + 3] = 255;
                }
            }
        }
        ImageCs::Unsupported(name) => {
            diag.record_unsupported(DiagnosticCategory::ColorSpace, name);
            return None;
        }
    }

    Some(rgba)
}

enum ImageCs {
    Gray,
    Rgb,
    Cmyk,
    Indexed {
        base_channels: usize,
        palette: Vec<u8>,
    },
    Unsupported(String),
}

fn resolve_image_cs_kind(doc: &PdfDocument, cs: Option<&PdfObject>) -> ImageCs {
    match cs {
        None | Some(PdfObject::Name(_)) => match cs.and_then(PdfObject::as_name) {
            Some("DeviceGray") | Some("CalGray") => ImageCs::Gray,
            Some("DeviceCMYK") => ImageCs::Cmyk,
            Some("DeviceRGB") | Some("CalRGB") | None => ImageCs::Rgb,
            Some(other) => ImageCs::Unsupported(other.to_string()),
        },
        Some(PdfObject::Array(arr)) => {
            let tag = arr.first().and_then(PdfObject::as_name).unwrap_or("Unknown");
            match tag {
                "ICCBased" => {
                    let n = arr
                        .get(1)
                        .and_then(|o| doc.resolve(o).ok())
                        .and_then(|o| o.as_stream()?.dict.get("N").and_then(PdfObject::as_i64))
                        .unwrap_or(3);
                    match n {
                        1 => ImageCs::Gray,
                        4 => ImageCs::Cmyk,
                        _ => ImageCs::Rgb,
                    }
                }
                "Indexed" if arr.len() >= 4 => {
                    let base = arr
                        .get(1)
                        .and_then(|o| doc.resolve(o).ok())
                        .map(|o| resolve_image_cs_kind(doc, Some(&o)));
                    let base_channels = match base {
                        Some(ImageCs::Gray) => 1,
                        Some(ImageCs::Cmyk) => 4,
                        _ => 3,
                    };
                    let palette = arr
                        .get(3)
                        .and_then(|o| doc.resolve(o).ok())
                        .and_then(|o| match o {
                            PdfObject::String(b) => Some(b),
                            PdfObject::Stream(s) => decode_stream(&s).ok(),
                            _ => None,
                        })
                        .unwrap_or_default();
                    ImageCs::Indexed {
                        base_channels,
                        palette,
                    }
                }
                "CalGray" => ImageCs::Gray,
                "CalRGB" => ImageCs::Rgb,
                other => ImageCs::Unsupported(other.to_string()),
            }
        }
        Some(other) => ImageCs::Unsupported(other.to_string()),
    }
}

fn resolve_color_space_name(doc: &PdfDocument, resources: &PdfDict, name: &str) -> String {
    if matches!(name, "DeviceGray" | "DeviceRGB" | "DeviceCMYK" | "Pattern") {
        return name.to_string();
    }
    if let Some(cs_dict_obj) = resources.get("ColorSpace")
        && let Ok(cs_table_val) = doc.resolve(cs_dict_obj)
        && let Some(cs_table) = cs_table_val.as_dict()
        && let Some(entry_obj) = cs_table.get(name)
        && let Ok(entry) = doc.resolve(entry_obj)
    {
        match entry {
            PdfObject::Name(n) => return n,
            PdfObject::Array(arr) => {
                if arr.first().and_then(PdfObject::as_name) == Some("ICCBased")
                    && let Some(n) = arr
                        .get(1)
                        .and_then(|o| doc.resolve(o).ok())
                        .and_then(|o| o.as_stream()?.dict.get("N").and_then(PdfObject::as_i64))
                {
                    return match n {
                        1 => "DeviceGray".to_string(),
                        4 => "DeviceCMYK".to_string(),
                        _ => "DeviceRGB".to_string(),
                    };
                }
            }
            _ => {}
        }
    }
    name.to_string()
}

fn line_cap_from_int(v: i64) -> LineCap {
    match v {
        1 => LineCap::Round,
        2 => LineCap::Square,
        _ => LineCap::Butt,
    }
}

fn line_join_from_int(v: i64) -> LineJoin {
    match v {
        1 => LineJoin::Round,
        2 => LineJoin::Bevel,
        _ => LineJoin::Miter,
    }
}

#[inline]
fn num(args: &[PdfObject], idx: usize) -> f32 {
    args.get(idx).and_then(PdfObject::as_f64).unwrap_or(0.0) as f32
}

#[inline]
fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
fn cmyk_to_color(c: f32, m: f32, y: f32, k: f32) -> Color {
    let (c, m, y, k) = (clamp01(c), clamp01(m), clamp01(y), clamp01(k));
    let r = (1.0 - c) * (1.0 - k);
    let g = (1.0 - m) * (1.0 - k);
    let b = (1.0 - y) * (1.0 - k);
    Color::from_rgba(r, g, b, 1.0).unwrap_or(Color::BLACK)
}

fn color_from_cs(cs: &str, args: &[PdfObject]) -> Option<Color> {
    match cs {
        "DeviceGray" if !args.is_empty() => {
            let g = clamp01(num(args, 0));
            Color::from_rgba(g, g, g, 1.0)
        }
        "DeviceRGB" if args.len() >= 3 => Color::from_rgba(
            clamp01(num(args, 0)),
            clamp01(num(args, 1)),
            clamp01(num(args, 2)),
            1.0,
        ),
        "DeviceCMYK" if args.len() >= 4 => Some(cmyk_to_color(
            num(args, 0),
            num(args, 1),
            num(args, 2),
            num(args, 3),
        )),
        _ => None,
    }
}
