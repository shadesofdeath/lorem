//! Direct2D / DirectWrite rendering behind a safe [`Canvas`] API.
//!
//! Render targets always use 96 DPI so that one DIP equals one physical pixel; the UI
//! scales its own measurements (`geom::px`) and rounds to whole pixels.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use windows::core::{w, Interface};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetDC, ReleaseDC, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC,
};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use super::fonts::FontRole;
use super::window::WindowId;
use super::{SysError, SysResult};
use crate::geom::{Color, Rect};

const D2DERR_RECREATE_TARGET: i32 = 0x8899000Cu32 as i32;

/// Device-independent factories, shared by all render targets of a thread.
pub struct Gfx {
    pub(crate) d2d: ID2D1Factory,
    pub(crate) dwrite: IDWriteFactory,
    /// Created on first use (images, PNG files): an empty window decodes nothing.
    wic: OnceCell<IWICImagingFactory>,
    fonts: RefCell<HashMap<FontKey, FontEntry>>,
    /// `sys::fonts::generation()` the cached formats were made for.
    font_gen: Cell<u64>,
    tnum: IDWriteTypography,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
struct FontKey {
    size_centi: u32,
    weight: u16,
    role: FontRole,
}

struct FontEntry {
    format: IDWriteTextFormat,
}

/// Font request: size in physical pixels (already scaled), weight (400/600)
/// and what the text is (its family comes from `sys::fonts`, Faz 42).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Font {
    pub size: f32,
    pub weight: u16,
    pub role: FontRole,
}

impl Font {
    pub const fn new(size: f32, weight: u16) -> Font {
        Font {
            size,
            weight,
            role: FontRole::Ui,
        }
    }

    /// The same size and weight in the family of `role`.
    pub const fn with_role(self, role: FontRole) -> Font {
        Font { role, ..self }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// How a text run is drawn.
#[derive(Copy, Clone, Debug)]
pub struct TextStyle {
    pub font: Font,
    pub color: Color,
    pub align: Align,
    /// Tabular figures (`tnum`).
    pub tnum: bool,
    /// Underline the character at this UTF-16 index (menu mnemonics).
    pub underline_at: Option<u32>,
}

impl TextStyle {
    pub fn new(font: Font, color: Color) -> TextStyle {
        TextStyle {
            font,
            color,
            align: Align::Left,
            tnum: false,
            underline_at: None,
        }
    }

    pub fn align(mut self, a: Align) -> TextStyle {
        self.align = a;
        self
    }

    pub fn tnum(mut self, on: bool) -> TextStyle {
        self.tnum = on;
        self
    }

    pub fn underline(mut self, at: Option<u32>) -> TextStyle {
        self.underline_at = at;
        self
    }
}

impl Gfx {
    pub fn new() -> SysResult<Gfx> {
        // SAFETY: factory creation.
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let tnum = dwrite.CreateTypography()?;
            tnum.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                parameter: 1,
            })?;
            Ok(Gfx {
                d2d,
                dwrite,
                wic: OnceCell::new(),
                fonts: RefCell::new(HashMap::new()),
                font_gen: Cell::new(super::fonts::generation()),
                tnum,
            })
        }
    }

    /// The WIC factory, created on first use (COM must be initialised on this
    /// thread, as for every `Gfx` user).
    pub(crate) fn wic(&self) -> SysResult<&IWICImagingFactory> {
        if let Some(f) = self.wic.get() {
            return Ok(f);
        }
        // SAFETY: plain COM object creation.
        let f: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        Ok(self.wic.get_or_init(|| f))
    }

    fn format(&self, font: Font) -> SysResult<IDWriteTextFormat> {
        // Other fonts were chosen (Faz 42): the formats are made again.
        let gen = super::fonts::generation();
        if self.font_gen.get() != gen {
            self.fonts.borrow_mut().clear();
            self.font_gen.set(gen);
        }
        let key = FontKey {
            size_centi: (font.size * 100.0).round() as u32,
            weight: font.weight,
            role: font.role,
        };
        if let Some(e) = self.fonts.borrow().get(&key) {
            return Ok(e.format.clone());
        }
        let family = super::wide(&super::fonts::family(font.role));
        // SAFETY: plain DirectWrite object creation; `family` is a
        // NUL-terminated UTF-16 string that outlives the call.
        let format = unsafe {
            let f = self.dwrite.CreateTextFormat(
                windows::core::PCWSTR(family.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT(font.weight as i32),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font.size,
                w!("en-us"),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let sign = self.dwrite.CreateEllipsisTrimmingSign(&f)?;
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            f.SetTrimming(&trimming, &sign)?;
            f
        };
        self.fonts.borrow_mut().insert(
            key,
            FontEntry {
                format: format.clone(),
            },
        );
        Ok(format)
    }

    /// Drops cached text formats (after a DPI change).
    pub fn clear_fonts(&self) {
        self.fonts.borrow_mut().clear();
    }

    fn layout(
        &self,
        text: &str,
        style: &TextStyle,
        w: f32,
        h: f32,
    ) -> SysResult<IDWriteTextLayout> {
        let fmt = self.format(style.font)?;
        let utf16: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: valid UTF-16 slice and text format.
        unsafe {
            let layout = self
                .dwrite
                .CreateTextLayout(&utf16, &fmt, w.max(0.0), h.max(0.0))?;
            match style.align {
                Align::Left => {}
                Align::Center => layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?,
                Align::Right => layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?,
            }
            let all = DWRITE_TEXT_RANGE {
                startPosition: 0,
                length: utf16.len() as u32,
            };
            if style.tnum {
                layout.SetTypography(&self.tnum, all)?;
            }
            if let Some(at) = style.underline_at {
                if (at as usize) < utf16.len() {
                    layout.SetUnderline(
                        true,
                        DWRITE_TEXT_RANGE {
                            startPosition: at,
                            length: 1,
                        },
                    )?;
                }
            }
            Ok(layout)
        }
    }

    /// Width of the text in pixels (including trailing whitespace).
    pub fn measure(&self, text: &str, font: Font) -> f32 {
        self.measure_style(text, &TextStyle::new(font, Color::BLACK))
    }

    pub fn measure_style(&self, text: &str, style: &TextStyle) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let Ok(layout) = self.layout(text, style, 100_000.0, 1000.0) else {
            return 0.0;
        };
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: valid out-pointer.
        unsafe {
            if layout.GetMetrics(&mut m).is_ok() {
                return m.widthIncludingTrailingWhitespace;
            }
        }
        0.0
    }

    /// Creates a target that renders into a CPU bitmap (snapshots, icons, tests).
    pub fn bitmap_target(&self, w: u32, h: u32) -> SysResult<BitmapTarget> {
        // SAFETY: plain WIC/D2D object creation.
        unsafe {
            let bmp = self.wic()?.CreateBitmap(
                w.max(1),
                h.max(1),
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnDemand,
            )?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = self.d2d.CreateWicBitmapRenderTarget(&bmp, &props)?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt.CreateSolidColorBrush(&color_f(Color::BLACK), None)?;
            Ok(BitmapTarget {
                bmp,
                rt,
                brush,
                w,
                h,
            })
        }
    }

    /// Creates a render target bound to a window: an `ID2D1DCRenderTarget` that
    /// draws each paint's update region in bands into the paint's device context
    /// (memory for one band instead of window-sized buffers), on the CPU or the GPU.
    pub fn hwnd_target(&self, win: WindowId, software: bool) -> SysResult<HwndTarget> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: if software {
                D2D1_RENDER_TARGET_TYPE_SOFTWARE
            } else {
                D2D1_RENDER_TARGET_TYPE_DEFAULT
            },
            // Opaque BGRA: what GDI blits, and ClearType text stays on.
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: valid property struct.
        unsafe {
            let dc = self.d2d.CreateDCRenderTarget(&props)?;
            let rt: ID2D1RenderTarget = dc.cast()?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            let brush = rt.CreateSolidColorBrush(&color_f(Color::BLACK), None)?;
            Ok(HwndTarget {
                dc,
                rt,
                brush,
                win,
                size: Cell::new(win.client_size()),
                images: RefCell::new(HashMap::new()),
                opaque: RefCell::new(Vec::new()),
                off: RefCell::new(None),
            })
        }
    }
}

fn color_f(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
}

fn rect_f(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// Decoded 32-bit premultiplied BGRA image kept in CPU memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelImage {
    pub w: u32,
    pub h: u32,
    /// Premultiplied BGRA, stride = w * 4.
    pub data: Vec<u8>,
    /// Identity used to cache the device bitmap.
    pub id: u64,
}

/// Path commands for vector icons (absolute coordinates).
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum PathCmd {
    Move(f32, f32),
    Line(f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

/// A vector shape in a 16×16 (or other) design grid.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Shape {
    /// Filled axis-aligned rectangle.
    Rect { x: f32, y: f32, w: f32, h: f32 },
    /// Path, filled (`stroke == 0`) or stroked with the given width.
    Path {
        cmds: &'static [PathCmd],
        stroke: f32,
    },
    /// Circle, filled (`stroke == 0`) or stroked.
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        stroke: f32,
    },
    /// Stroked rectangle outline centred on the given rectangle edges.
    RectOutline {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        stroke: f32,
    },
    /// Line art (the menu icons, Faz 49): the path stroked `stroke` wide with
    /// round caps and joins; figures ended by `Close` stay closed, the others
    /// open.
    Line {
        cmds: &'static [PathCmd],
        stroke: f32,
    },
}

/// A drawing call recorded by a banded window target (window pixels), replayed once
/// per band with the same Direct2D calls as direct drawing.
enum Cmd {
    Clear(Color),
    Fill(Rect, Color),
    Dotted(Rect, Color),
    Text {
        layout: IDWriteTextLayout,
        r: Rect,
        color: Color,
    },
    Shapes {
        shapes: Vec<Shape>,
        x: f32,
        y: f32,
        scale: f32,
        color: Color,
        bounds: Rect,
    },
    Image {
        bmp: ID2D1Bitmap,
        dst: Rect,
    },
    Polyline {
        pts: Vec<(f32, f32)>,
        stroke: f32,
        color: Color,
        bounds: Rect,
    },
    PushClip(Rect),
    PopClip,
}

const IDENTITY: Matrix3x2 = Matrix3x2 {
    M11: 1.0,
    M12: 0.0,
    M21: 0.0,
    M22: 1.0,
    M31: 0.0,
    M32: 0.0,
};

/// Translation by whole pixels.
fn translation(dx: i32, dy: i32) -> Matrix3x2 {
    Matrix3x2 {
        M31: dx as f32,
        M32: dy as f32,
        ..IDENTITY
    }
}

/// Drawing surface handed to UI paint code.
pub struct Canvas<'a> {
    gfx: &'a Gfx,
    rt: ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    images: Option<&'a RefCell<HashMap<u64, ID2D1Bitmap>>>,
    /// Transform from window pixels to target pixels (a whole-pixel translation when
    /// the target covers only a part of the window, else the identity).
    base: Matrix3x2,
    /// Records the drawing calls instead of executing them.
    rec: Option<&'a RefCell<Vec<Cmd>>>,
    /// The parts of the window that reach the screen in this paint (`None`: all).
    region: Option<&'a [Rect]>,
}

impl<'a> Canvas<'a> {
    pub fn gfx(&self) -> &Gfx {
        self.gfx
    }

    /// Whether `r` (window pixels) is part of what this paint shows: a window's
    /// `WM_PAINT` only reaches its update region; elsewhere everything counts.
    pub fn painting(&self, r: Rect) -> bool {
        self.region
            .is_none_or(|rects| rects.iter().any(|x| x.intersects(&r)))
    }

    /// Whether this paint reaches only the inside of `areas`: a window's update
    /// region that lies within them (the visualization panels' ticks, Faz 32).
    pub fn only_within(&self, areas: &[Rect]) -> bool {
        self.region
            .is_some_and(|rects| crate::geom::all_within(rects, areas))
    }

    fn set_color(&self, c: Color) {
        // SAFETY: brush belongs to this render target.
        unsafe { self.brush.SetColor(&color_f(c)) }
    }

    /// Queues `cmd` when recording; false when drawing directly.
    fn record(&self, cmd: impl FnOnce() -> Cmd) -> bool {
        match self.rec {
            Some(r) => {
                r.borrow_mut().push(cmd());
                true
            }
            None => false,
        }
    }

    pub fn clear(&self, c: Color) {
        if self.record(|| Cmd::Clear(c)) {
            return;
        }
        // SAFETY: inside BeginDraw/EndDraw.
        unsafe { self.rt.Clear(Some(&color_f(c))) }
    }

    /// Fills an integer pixel rectangle (aliased, crisp).
    pub fn fill(&self, r: Rect, c: Color) {
        if r.is_empty() || c.is_transparent() {
            return;
        }
        if self.record(|| Cmd::Fill(r, c)) {
            return;
        }
        self.set_color(c);
        // SAFETY: inside BeginDraw/EndDraw.
        unsafe {
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            self.rt.FillRectangle(
                &rect_f(r.x as f32, r.y as f32, r.w as f32, r.h as f32),
                self.brush,
            );
        }
    }

    /// 1 px (or `t` px) frame drawn inside `r`.
    pub fn frame(&self, r: Rect, c: Color, t: i32) {
        if r.is_empty() || c.is_transparent() {
            return;
        }
        let t = t.max(1);
        self.fill(Rect::new(r.x, r.y, r.w, t), c);
        self.fill(Rect::new(r.x, r.bottom() - t, r.w, t), c);
        self.fill(Rect::new(r.x, r.y + t, t, r.h - 2 * t), c);
        self.fill(Rect::new(r.right() - t, r.y + t, t, r.h - 2 * t), c);
    }

    pub fn hline(&self, x: i32, y: i32, w: i32, c: Color) {
        self.fill(Rect::new(x, y, w, 1), c);
    }

    pub fn vline(&self, x: i32, y: i32, h: i32, c: Color) {
        self.fill(Rect::new(x, y, 1, h), c);
    }

    /// Dotted 1 px focus rectangle drawn inside `r` (every other pixel).
    pub fn dotted_frame(&self, r: Rect, c: Color) {
        if r.w < 2 || r.h < 2 {
            return;
        }
        if self.record(|| Cmd::Dotted(r, c)) {
            return;
        }
        self.set_color(c);
        // SAFETY: inside BeginDraw/EndDraw.
        unsafe {
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            let dot = |x: i32, y: i32| {
                self.rt
                    .FillRectangle(&rect_f(x as f32, y as f32, 1.0, 1.0), self.brush);
            };
            let mut x = r.x;
            while x < r.right() {
                dot(x, r.y);
                dot(x, r.bottom() - 1);
                x += 2;
            }
            let mut y = r.y + 2;
            while y < r.bottom() - 1 {
                dot(r.x, y);
                dot(r.right() - 1, y);
                y += 2;
            }
        }
    }

    /// Draws single-line text inside `r`, vertically centred, trimmed with an ellipsis.
    pub fn text(&self, s: &str, r: Rect, style: &TextStyle) {
        if s.is_empty() || r.w <= 0 || r.h <= 0 {
            return;
        }
        if trim_log::enabled() {
            let w = self.gfx.measure_style(s, style);
            if w > r.w as f32 + 0.5 {
                trim_log::push(s, w, r.w);
            }
        }
        let Ok(layout) = self.gfx.layout(s, style, r.w as f32, r.h as f32) else {
            return;
        };
        self.draw_layout(layout, r, style.color);
    }

    /// Draws a text layout at `r`'s origin, clipped to `r`.
    fn draw_layout(&self, layout: IDWriteTextLayout, r: Rect, color: Color) {
        if let Some(rec) = self.rec {
            rec.borrow_mut().push(Cmd::Text { layout, r, color });
            return;
        }
        self.set_color(color);
        // SAFETY: inside BeginDraw/EndDraw; layout and brush are valid.
        unsafe {
            self.rt.DrawTextLayout(
                D2D_POINT_2F {
                    x: r.x as f32,
                    y: r.y as f32,
                },
                &layout,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    /// Draws text whose UTF-16 ranges use different colours (`(start, len, color)`).
    pub fn text_runs(&self, s: &str, r: Rect, style: &TextStyle, runs: &[(u32, u32, Color)]) {
        if s.is_empty() || r.w <= 0 || r.h <= 0 {
            return;
        }
        let Ok(layout) = self.gfx.layout(s, style, r.w as f32, r.h as f32) else {
            return;
        };
        // SAFETY: brushes are created on this target (the one a recording is
        // replayed on); the layout keeps them alive.
        unsafe {
            for &(start, len, c) in runs {
                if let Ok(b) = self.rt.CreateSolidColorBrush(&color_f(c), None) {
                    let _ = layout.SetDrawingEffect(
                        &b,
                        DWRITE_TEXT_RANGE {
                            startPosition: start,
                            length: len,
                        },
                    );
                }
            }
        }
        self.draw_layout(layout, r, style.color);
    }

    pub fn measure(&self, s: &str, font: Font) -> f32 {
        self.gfx.measure(s, font)
    }

    /// Draws vector shapes defined in a design grid at (`x`, `y`) with `scale`.
    pub fn shapes(&self, shapes: &[Shape], x: f32, y: f32, scale: f32, c: Color) {
        if c.is_transparent() {
            return;
        }
        if self.record(|| Cmd::Shapes {
            shapes: shapes.to_vec(),
            x,
            y,
            scale,
            color: c,
            bounds: shapes_bounds(shapes, x, y, scale),
        }) {
            return;
        }
        self.set_color(c);
        // The base transform is a whole-pixel translation (identity on bitmap
        // targets, so the matrix is exactly the design-grid one there).
        let m = Matrix3x2 {
            M11: scale,
            M12: 0.0,
            M21: 0.0,
            M22: scale,
            M31: x + self.base.M31,
            M32: y + self.base.M32,
        };
        let identity = self.base;
        // SAFETY: inside BeginDraw/EndDraw; geometries are created from the same factory.
        unsafe {
            self.rt.SetTransform(&m);
            for s in shapes {
                // Rectangle-only parts stay pixel-sharp; slanted parts are antialiased.
                self.rt
                    .SetAntialiasMode(if matches!(s, Shape::Rect { .. }) {
                        D2D1_ANTIALIAS_MODE_ALIASED
                    } else {
                        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE
                    });
                match *s {
                    Shape::Rect { x, y, w, h } => {
                        self.rt.FillRectangle(&rect_f(x, y, w, h), self.brush);
                    }
                    Shape::RectOutline { x, y, w, h, stroke } => {
                        self.rt
                            .DrawRectangle(&rect_f(x, y, w, h), self.brush, stroke, None);
                    }
                    Shape::Circle { cx, cy, r, stroke } => {
                        let e = D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: r,
                            radiusY: r,
                        };
                        if stroke > 0.0 {
                            self.rt.DrawEllipse(&e, self.brush, stroke, None);
                        } else {
                            self.rt.FillEllipse(&e, self.brush);
                        }
                    }
                    Shape::Path { cmds, stroke } => {
                        if let Ok(geo) = build_path(&self.gfx.d2d, cmds, stroke == 0.0) {
                            if stroke > 0.0 {
                                let style = round_stroke(&self.gfx.d2d);
                                self.rt
                                    .DrawGeometry(&geo, self.brush, stroke, style.as_ref());
                            } else {
                                self.rt.FillGeometry(&geo, self.brush, None);
                            }
                        }
                    }
                    Shape::Line { cmds, stroke } => {
                        if let Ok(geo) = build_path(&self.gfx.d2d, cmds, false) {
                            let style = round_line(&self.gfx.d2d);
                            self.rt
                                .DrawGeometry(&geo, self.brush, stroke, style.as_ref());
                        }
                    }
                }
            }
            self.rt.SetTransform(&identity);
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }

    /// Strokes an open line through `pts` (window pixels), antialiased, `stroke`
    /// pixels wide with round joins: curves sampled point by point, such as a
    /// frequency response.
    pub fn polyline(&self, pts: &[(f32, f32)], stroke: f32, c: Color) {
        if pts.len() < 2 || stroke <= 0.0 || c.is_transparent() {
            return;
        }
        if self.record(|| Cmd::Polyline {
            pts: pts.to_vec(),
            stroke,
            color: c,
            bounds: polyline_bounds(pts, stroke),
        }) {
            return;
        }
        self.set_color(c);
        let mut cmds = Vec::with_capacity(pts.len());
        cmds.push(PathCmd::Move(pts[0].0, pts[0].1));
        cmds.extend(pts[1..].iter().map(|&(x, y)| PathCmd::Line(x, y)));
        let Ok(geo) = build_path(&self.gfx.d2d, &cmds, false) else {
            return;
        };
        let props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_FLAT,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        // SAFETY: inside BeginDraw/EndDraw; the geometry and the stroke style come
        // from this target's factory, and the transform stays the base one.
        unsafe {
            let style = self.gfx.d2d.CreateStrokeStyle(&props, None).ok();
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.rt
                .DrawGeometry(&geo, self.brush, stroke, style.as_ref());
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }

    /// Draws an image scaled into `dst` (high quality when supported).
    pub fn image(&self, img: &PixelImage, dst: Rect) {
        // The album grid (Faz 35) shows many covers at once; the window drops
        // the bitmaps of covers it let go (`retain_images`).
        const MAX_IMAGES: usize = 1024;
        if img.w == 0 || img.h == 0 || dst.is_empty() {
            return;
        }
        let bmp = match self.images.and_then(|c| c.borrow().get(&img.id).cloned()) {
            Some(b) => Some(b),
            None => {
                let b = self.create_bitmap(img);
                if let (Some(cache), Some(b)) = (self.images, b.as_ref()) {
                    let mut cache = cache.borrow_mut();
                    if cache.len() > MAX_IMAGES {
                        cache.clear();
                    }
                    cache.insert(img.id, b.clone());
                }
                b
            }
        };
        if let Some(bmp) = bmp {
            self.draw_bitmap(bmp, dst);
        }
    }

    /// Draws an image whose pixels change from paint to paint under one id (the
    /// spectrogram): its device bitmap is refreshed in place while the size stays,
    /// instead of a new cached bitmap every time.
    pub fn image_fresh(&self, img: &PixelImage, dst: Rect) {
        if img.w == 0 || img.h == 0 || dst.is_empty() {
            return;
        }
        if img.data.len() < (img.w * img.h * 4) as usize {
            return;
        }
        let cached = self.images.and_then(|c| c.borrow().get(&img.id).cloned());
        let refreshed = cached.filter(|b| {
            // SAFETY: the bitmap belongs to this target; the data holds w*h*4 bytes
            // (checked above) with a stride of w*4 and outlives the call.
            unsafe {
                let size = b.GetPixelSize();
                (size.width, size.height) == (img.w, img.h)
                    && b.CopyFromMemory(
                        None,
                        img.data.as_ptr() as *const core::ffi::c_void,
                        img.w * 4,
                    )
                    .is_ok()
            }
        });
        let bmp = match refreshed {
            Some(b) => Some(b),
            None => {
                let b = self.create_bitmap(img);
                if let (Some(cache), Some(b)) = (self.images, b.as_ref()) {
                    cache.borrow_mut().insert(img.id, b.clone());
                }
                b
            }
        };
        if let Some(bmp) = bmp {
            self.draw_bitmap(bmp, dst);
        }
    }

    fn draw_bitmap(&self, bmp: ID2D1Bitmap, dst: Rect) {
        if let Some(rec) = self.rec {
            rec.borrow_mut().push(Cmd::Image { bmp, dst });
            return;
        }
        // SAFETY: bitmap was created on this render target.
        unsafe {
            self.rt.DrawBitmap(
                &bmp,
                Some(&rect_f(
                    dst.x as f32,
                    dst.y as f32,
                    dst.w as f32,
                    dst.h as f32,
                )),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
    }

    fn create_bitmap(&self, img: &PixelImage) -> Option<ID2D1Bitmap> {
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        // SAFETY: data length equals w*h*4 (checked) and outlives the call.
        unsafe {
            if img.data.len() < (img.w * img.h * 4) as usize {
                return None;
            }
            self.rt
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: img.w,
                        height: img.h,
                    },
                    Some(img.data.as_ptr() as *const core::ffi::c_void),
                    img.w * 4,
                    &props,
                )
                .ok()
        }
    }

    pub fn push_clip(&self, r: Rect) {
        if self.record(|| Cmd::PushClip(r)) {
            return;
        }
        // SAFETY: inside BeginDraw/EndDraw; must be balanced by pop_clip.
        unsafe {
            self.rt.PushAxisAlignedClip(
                &rect_f(r.x as f32, r.y as f32, r.w as f32, r.h as f32),
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
        }
    }

    pub fn pop_clip(&self) {
        if self.record(|| Cmd::PopClip) {
            return;
        }
        // SAFETY: balanced with push_clip.
        unsafe { self.rt.PopAxisAlignedClip() }
    }

    /// Executes recorded calls; those whose area misses `area` (window pixels) are
    /// skipped (clips are always kept balanced).
    fn replay(&self, cmds: &[Cmd], area: Rect) {
        for cmd in cmds {
            match cmd {
                Cmd::Clear(c) => self.clear(*c),
                Cmd::Fill(r, c) => {
                    if r.intersects(&area) {
                        self.fill(*r, *c);
                    }
                }
                Cmd::Dotted(r, c) => {
                    if r.intersects(&area) {
                        self.dotted_frame(*r, *c);
                    }
                }
                Cmd::Text { layout, r, color } => {
                    if r.intersects(&area) {
                        self.draw_layout(layout.clone(), *r, *color);
                    }
                }
                Cmd::Shapes {
                    shapes,
                    x,
                    y,
                    scale,
                    color,
                    bounds,
                } => {
                    if bounds.intersects(&area) {
                        self.shapes(shapes, *x, *y, *scale, *color);
                    }
                }
                Cmd::Image { bmp, dst } => {
                    if dst.intersects(&area) {
                        self.draw_bitmap(bmp.clone(), *dst);
                    }
                }
                Cmd::Polyline {
                    pts,
                    stroke,
                    color,
                    bounds,
                } => {
                    if bounds.intersects(&area) {
                        self.polyline(pts, *stroke, *color);
                    }
                }
                Cmd::PushClip(r) => self.push_clip(*r),
                Cmd::PopClip => self.pop_clip(),
            }
        }
    }
}

/// Window-pixel bounds of `shapes` drawn at (`x`, `y`) with `scale`, with room for
/// antialiasing and stroke joins (a miter reaches 5 stroke widths at limit 10).
fn shapes_bounds(shapes: &[Shape], x: f32, y: f32, scale: f32) -> Rect {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut add = |x0: f32, y0: f32, x1: f32, y1: f32, pad: f32| {
        b[0] = b[0].min(x0 - pad);
        b[1] = b[1].min(y0 - pad);
        b[2] = b[2].max(x1 + pad);
        b[3] = b[3].max(y1 + pad);
    };
    for s in shapes {
        match *s {
            Shape::Rect { x, y, w, h } => add(x, y, x + w, y + h, 0.0),
            Shape::RectOutline { x, y, w, h, stroke } => add(x, y, x + w, y + h, stroke),
            Shape::Circle { cx, cy, r, stroke } => add(cx - r, cy - r, cx + r, cy + r, stroke),
            Shape::Path { cmds, stroke } | Shape::Line { cmds, stroke } => {
                // A cubic segment stays inside its control points' box.
                let pad = 5.0 * stroke;
                for c in cmds {
                    match *c {
                        PathCmd::Move(px, py) | PathCmd::Line(px, py) => add(px, py, px, py, pad),
                        PathCmd::Cubic(ax, ay, bx, by, px, py) => {
                            add(ax, ay, ax, ay, pad);
                            add(bx, by, bx, by, pad);
                            add(px, py, px, py, pad);
                        }
                        PathCmd::Close => {}
                    }
                }
            }
        }
    }
    if b[0] > b[2] || b[1] > b[3] {
        return Rect::ZERO;
    }
    let left = (x + b[0] * scale).floor() as i32 - 2;
    let top = (y + b[1] * scale).floor() as i32 - 2;
    let right = (x + b[2] * scale).ceil() as i32 + 2;
    let bottom = (y + b[3] * scale).ceil() as i32 + 2;
    Rect::new(left, top, right - left, bottom - top)
}

/// Window-pixel bounds of a polyline through `pts`, with room for the stroke and
/// antialiasing.
fn polyline_bounds(pts: &[(f32, f32)], stroke: f32) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in pts {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    if x0 > x1 || y0 > y1 {
        return Rect::ZERO;
    }
    let pad = stroke + 2.0;
    let left = (x0 - pad).floor() as i32;
    let top = (y0 - pad).floor() as i32;
    let right = (x1 + pad).ceil() as i32;
    let bottom = (y1 + pad).ceil() as i32;
    Rect::new(left, top, right - left, bottom - top)
}

fn round_stroke(f: &ID2D1Factory) -> Option<ID2D1StrokeStyle> {
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_FLAT,
        endCap: D2D1_CAP_STYLE_FLAT,
        dashCap: D2D1_CAP_STYLE_FLAT,
        lineJoin: D2D1_LINE_JOIN_MITER,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    // SAFETY: valid property struct.
    unsafe { f.CreateStrokeStyle(&props, None).ok() }
}

/// Round caps and joins ([`Shape::Line`]).
fn round_line(f: &ID2D1Factory) -> Option<ID2D1StrokeStyle> {
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    // SAFETY: valid property struct.
    unsafe { f.CreateStrokeStyle(&props, None).ok() }
}

fn build_path(f: &ID2D1Factory, cmds: &[PathCmd], filled: bool) -> SysResult<ID2D1PathGeometry> {
    // SAFETY: geometry sink protocol (Open → figures → Close) is followed.
    unsafe {
        let geo = f.CreatePathGeometry()?;
        let sink = geo.Open()?;
        sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        let mut open = false;
        let begin = if filled {
            D2D1_FIGURE_BEGIN_FILLED
        } else {
            D2D1_FIGURE_BEGIN_HOLLOW
        };
        for c in cmds {
            match *c {
                PathCmd::Move(x, y) => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    sink.BeginFigure(D2D_POINT_2F { x, y }, begin);
                    open = true;
                }
                PathCmd::Line(x, y) => sink.AddLine(D2D_POINT_2F { x, y }),
                PathCmd::Cubic(x1, y1, x2, y2, x, y) => sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: D2D_POINT_2F { x: x1, y: y1 },
                    point2: D2D_POINT_2F { x: x2, y: y2 },
                    point3: D2D_POINT_2F { x, y },
                }),
                PathCmd::Close => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        open = false;
                    }
                }
            }
        }
        if open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        Ok(geo)
    }
}

/// Outcome of drawing into a window target.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DrawOutcome {
    Ok,
    /// The device was lost; drop the target and create a new one.
    Recreate,
}

/// Rows per band of a window target: the whole client width times this many rows
/// is all it allocates for drawing (DECISIONS.md: 64, 128 and 256 measured alike).
const BAND_ROWS: i32 = 128;

/// The bands that cover `update` in a client area `cw` pixels wide: each spans
/// `update`'s columns only, all of one height that fits in [`BAND_ROWS`] whole
/// client rows (the last may reach a few rows below `update`). Faz 32: a narrow
/// update, such as a visualization panel, is drawn in a few bands of its own
/// width instead of many of the window's, and every band binds the target at
/// the same size (a new size makes the target allocate again).
fn bands(update: Rect, cw: i32) -> impl Iterator<Item = Rect> {
    let w = update.w.max(1);
    let max_rows = (BAND_ROWS * cw.max(w) / w).max(BAND_ROWS);
    let n = (update.h.max(0) + max_rows - 1) / max_rows;
    let rows = (update.h + n - 1) / n.max(1);
    (0..n).map(move |i| Rect::new(update.x, update.y + i * rows, update.w, rows))
}

/// Software target drawing into memory: the paints that stay inside a window
/// target's opaque areas (Faz 32).
struct Offscreen {
    bmp: IWICBitmap,
    rt: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    images: RefCell<HashMap<u64, ID2D1Bitmap>>,
    w: i32,
    h: i32,
}

impl Offscreen {
    /// Opaque BGRA like the window's target, so ClearType text stays on.
    fn new(gfx: &Gfx, w: i32, h: i32) -> SysResult<Offscreen> {
        // SAFETY: plain WIC/D2D object creation.
        unsafe {
            let bmp = gfx.wic()?.CreateBitmap(
                w.max(1) as u32,
                h.max(1) as u32,
                &GUID_WICPixelFormat32bppBGR,
                WICBitmapCacheOnDemand,
            )?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = gfx.d2d.CreateWicBitmapRenderTarget(&bmp, &props)?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            let brush = rt.CreateSolidColorBrush(&color_f(Color::BLACK), None)?;
            Ok(Offscreen {
                bmp,
                rt,
                brush,
                images: RefCell::new(HashMap::new()),
                w,
                h,
            })
        }
    }

    /// Draws `band` (client pixels) and copies its part `area` to `hdc`.
    fn draw(
        &self,
        gfx: &Gfx,
        hdc: HDC,
        cmds: &[Cmd],
        band: Rect,
        area: Rect,
    ) -> SysResult<DrawOutcome> {
        let rt = &self.rt;
        // SAFETY: BeginDraw/EndDraw bracket the drawing; the bitmap is locked for
        // reading while GDI copies the locked rows (`stride` bytes apart) to `hdc`,
        // and the header describes exactly those rows.
        unsafe {
            rt.BeginDraw();
            let m = translation(-band.x, -band.y);
            rt.SetTransform(&m);
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            let canvas = Canvas {
                gfx,
                rt: rt.clone(),
                brush: &self.brush,
                images: Some(&self.images),
                base: m,
                rec: None,
                region: None,
            };
            canvas.replay(cmds, area);
            let out = end_draw(rt);
            if out != DrawOutcome::Ok {
                return Ok(out);
            }
            let rc = WICRect {
                X: area.x - band.x,
                Y: area.y - band.y,
                Width: area.w,
                Height: area.h,
            };
            let lock = self.bmp.Lock(&rc, WICBitmapLockRead.0 as u32)?;
            let stride = lock.GetStride()?;
            let mut size = 0u32;
            let mut ptr = std::ptr::null_mut();
            lock.GetDataPointer(&mut size, &mut ptr)?;
            if ptr.is_null()
                || (size as u64) < stride as u64 * (area.h as u64 - 1) + area.w as u64 * 4
            {
                return Ok(DrawOutcome::Ok);
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: (stride / 4) as i32,
                    biHeight: -area.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            SetDIBitsToDevice(
                hdc,
                area.x,
                area.y,
                area.w as u32,
                area.h as u32,
                0,
                0,
                0,
                area.h as u32,
                ptr as *const core::ffi::c_void,
                &bi,
                DIB_RGB_COLORS,
            );
            Ok(DrawOutcome::Ok)
        }
    }
}

/// Render target bound to a window (see [`Gfx::hwnd_target`]).
pub struct HwndTarget {
    dc: ID2D1DCRenderTarget,
    /// The same target as `dc`.
    rt: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    win: WindowId,
    size: Cell<(i32, i32)>,
    images: RefCell<HashMap<u64, ID2D1Bitmap>>,
    /// Areas every drawing covers completely ([`HwndTarget::set_opaque`]).
    opaque: RefCell<Vec<Rect>>,
    /// The target of paints inside `opaque`.
    off: RefCell<Option<Rc<Offscreen>>>,
}

impl HwndTarget {
    /// The window's new client size (drawing reads the current size itself).
    pub fn resize(&self, w: i32, h: i32) {
        self.size.set((w, h));
    }

    /// Size of the target in pixels.
    pub fn size(&self) -> (i32, i32) {
        self.size.get()
    }

    /// Areas (client pixels) whose every pixel the drawing paints, such as the
    /// visualization panels (Faz 32). A paint that stays inside them is drawn
    /// into a bitmap in memory and copied to the window: the DC target would
    /// first read the window's pixels back, which costs more than the drawing
    /// itself. No areas: the bitmap is released.
    pub fn set_opaque(&self, areas: &[Rect]) {
        let mut o = self.opaque.borrow_mut();
        if o.as_slice() != areas {
            o.clear();
            o.extend_from_slice(areas);
        }
        if areas.is_empty() {
            self.off.borrow_mut().take();
        }
    }

    /// Records the drawing calls once, then replays them into bands (see
    /// [`bands`]) that cover the update region; each band is drawn into the
    /// paint's device context, which is clipped to the region (outside `WM_PAINT`:
    /// the whole client area through the window's DC). Pixels are the same as
    /// drawing the window in one piece: every band uses a whole-pixel translation.
    pub fn draw(&self, gfx: &Gfx, f: impl FnOnce(&Canvas)) -> DrawOutcome {
        let (cw, ch) = self.win.client_size();
        if cw <= 0 || ch <= 0 {
            return DrawOutcome::Ok;
        }
        let client = Rect::new(0, 0, cw, ch);
        let hwnd = self.win.hwnd();
        let (hdc, rects, own) = match super::window::paint_dc(hwnd) {
            Some(p) => (p.hdc, p.rects, false),
            // SAFETY: released below.
            None => (unsafe { GetDC(hwnd) }, vec![client], true),
        };
        let rects: Vec<Rect> = rects
            .iter()
            .map(|r| r.intersect(&client))
            .filter(|r| !r.is_empty())
            .collect();
        let update = rects.iter().fold(Rect::ZERO, |a, r| a.union(r));
        let mut out = DrawOutcome::Ok;
        if !hdc.is_invalid() && !update.is_empty() {
            // Inside the opaque areas the memory target draws; the drawing is
            // recorded on it too, so that its bitmaps belong to it.
            let opaque = crate::geom::all_within(&rects, &self.opaque.borrow());
            let off = if opaque {
                self.offscreen(gfx, bands(update, cw).next().unwrap_or(update))
            } else {
                None
            };
            let (rt, brush, images) = match &off {
                Some(o) => (o.rt.clone(), &o.brush, &o.images),
                None => (self.rt.clone(), &self.brush, &self.images),
            };
            let rec = RefCell::new(Vec::new());
            let canvas = Canvas {
                gfx,
                rt,
                brush,
                images: Some(images),
                base: IDENTITY,
                rec: Some(&rec),
                region: Some(&rects),
            };
            f(&canvas);
            drop(canvas);
            let cmds = rec.into_inner();
            for band in bands(update, cw) {
                // Only the region's parts inside the band reach the screen.
                let area = rects
                    .iter()
                    .map(|r| r.intersect(&band))
                    .fold(Rect::ZERO, |a, r| a.union(&r));
                if area.is_empty() {
                    continue;
                }
                let drawn = match &off {
                    Some(o) => match o.draw(gfx, hdc, &cmds, band, area) {
                        Ok(d) => d,
                        // Drawn directly; a new memory target next time.
                        Err(_) => {
                            self.off.borrow_mut().take();
                            self.band(gfx, hdc, band, &cmds, area)
                        }
                    },
                    None => self.band(gfx, hdc, band, &cmds, area),
                };
                if drawn == DrawOutcome::Recreate {
                    if off.is_some() {
                        self.off.borrow_mut().take();
                    }
                    out = DrawOutcome::Recreate;
                    break;
                }
            }
        }
        if own {
            // SAFETY: the DC came from GetDC above.
            unsafe {
                ReleaseDC(hwnd, hdc);
            }
        }
        out
    }

    /// The memory target, at least `band`'s size (`None` if it cannot be made).
    fn offscreen(&self, gfx: &Gfx, band: Rect) -> Option<Rc<Offscreen>> {
        let mut off = self.off.borrow_mut();
        if off.as_ref().is_none_or(|o| o.w < band.w || o.h < band.h) {
            let (w, h) = off.as_ref().map_or((0, 0), |o| (o.w, o.h));
            off.take();
            *off = Offscreen::new(gfx, w.max(band.w), h.max(band.h))
                .ok()
                .map(Rc::new);
        }
        off.clone()
    }

    /// Binds the DC target to `band` (client pixels) of `hdc` and replays the
    /// `cmds` that touch `area`.
    fn band(&self, gfx: &Gfx, hdc: HDC, band: Rect, cmds: &[Cmd], area: Rect) -> DrawOutcome {
        let rc = RECT {
            left: band.x,
            top: band.y,
            right: band.right(),
            bottom: band.bottom(),
        };
        let rt = &self.rt;
        // SAFETY: valid DC and rectangle; BeginDraw/EndDraw bracket the drawing.
        unsafe {
            if self.dc.BindDC(hdc, &rc).is_err() {
                return DrawOutcome::Ok;
            }
            rt.BeginDraw();
            let m = translation(-band.x, -band.y);
            rt.SetTransform(&m);
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            let canvas = Canvas {
                gfx,
                rt: rt.clone(),
                brush: &self.brush,
                images: Some(&self.images),
                base: m,
                rec: None,
                region: None,
            };
            canvas.replay(cmds, area);
            end_draw(rt)
        }
    }

    /// Forgets cached device bitmaps (e.g. when the album art changes).
    pub fn forget_image(&self, id: u64) {
        self.images.borrow_mut().remove(&id);
    }

    /// Keeps only the device bitmaps of images `keep` accepts (the covers still
    /// shown); the others are released.
    pub fn retain_images(&self, keep: impl Fn(u64) -> bool) {
        self.images.borrow_mut().retain(|id, _| keep(*id));
    }
}

/// Ends a frame: a lost device asks for a new target.
///
/// # Safety
/// `rt` must be inside `BeginDraw`.
unsafe fn end_draw(rt: &ID2D1RenderTarget) -> DrawOutcome {
    // SAFETY: the caller is inside BeginDraw.
    match unsafe { rt.EndDraw(None, None) } {
        Ok(()) => DrawOutcome::Ok,
        Err(e) if e.code().0 == D2DERR_RECREATE_TARGET => DrawOutcome::Recreate,
        Err(_) => DrawOutcome::Ok,
    }
}

/// Render target backed by a CPU bitmap.
pub struct BitmapTarget {
    bmp: IWICBitmap,
    rt: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    pub w: u32,
    pub h: u32,
}

impl BitmapTarget {
    pub fn draw(&self, gfx: &Gfx, f: impl FnOnce(&Canvas)) -> SysResult<()> {
        // SAFETY: BeginDraw/EndDraw bracket all drawing calls.
        unsafe {
            self.rt.BeginDraw();
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            let canvas = Canvas {
                gfx,
                rt: self.rt.clone(),
                brush: &self.brush,
                images: None,
                base: IDENTITY,
                rec: None,
                region: None,
            };
            f(&canvas);
            self.rt.EndDraw(None, None)?;
        }
        Ok(())
    }

    /// Pixels as straight-alpha `0xAARRGGBB`, row-major.
    pub fn pixels(&self) -> SysResult<Vec<u32>> {
        let stride = self.w * 4;
        let mut buf = vec![0u8; (stride * self.h) as usize];
        // SAFETY: buffer size matches stride*height.
        unsafe {
            let rc = WICRect {
                X: 0,
                Y: 0,
                Width: self.w as i32,
                Height: self.h as i32,
            };
            self.bmp.CopyPixels(&rc, stride, &mut buf)?;
        }
        let mut out = Vec::with_capacity((self.w * self.h) as usize);
        for px in buf.chunks_exact(4) {
            let (b, g, r, a) = (px[0] as u32, px[1] as u32, px[2] as u32, px[3] as u32);
            let un = |c: u32| -> u32 { (c * 255 + a / 2).checked_div(a).map_or(0, |v| v.min(255)) };
            out.push((a << 24) | (un(r) << 16) | (un(g) << 8) | un(b));
        }
        Ok(out)
    }

    /// Raw premultiplied BGRA bytes.
    pub fn bgra(&self) -> SysResult<Vec<u8>> {
        let stride = self.w * 4;
        let mut buf = vec![0u8; (stride * self.h) as usize];
        // SAFETY: buffer size matches stride*height.
        unsafe {
            let rc = WICRect {
                X: 0,
                Y: 0,
                Width: self.w as i32,
                Height: self.h as i32,
            };
            self.bmp.CopyPixels(&rc, stride, &mut buf)?;
        }
        Ok(buf)
    }

    /// Encodes the bitmap as PNG bytes.
    pub fn png(&self, gfx: &Gfx) -> SysResult<Vec<u8>> {
        super::wic::encode_png_from_source(gfx, &self.bmp)
    }

    pub fn save_png(&self, gfx: &Gfx, path: &std::path::Path) -> SysResult<()> {
        let bytes = self.png(gfx)?;
        std::fs::write(path, bytes).map_err(|e| SysError::msg(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bands cover the update exactly, never hold more pixels than
    /// [`BAND_ROWS`] whole client rows, and a narrow update takes few bands.
    #[test]
    fn bands_cover_the_update_within_the_pixel_budget() {
        for (update, cw) in [
            (Rect::new(0, 0, 1280, 769), 1280),
            (Rect::new(0, 87, 420, 1221), 2240),
            (Rect::new(300, 10, 7, 3), 800),
            (Rect::new(5, 5, 1, 1000), 1000),
        ] {
            let all: Vec<Rect> = bands(update, cw).collect();
            assert!(all.iter().all(|b| b.x == update.x && b.w == update.w));
            assert_eq!(all[0].y, update.y);
            for w in all.windows(2) {
                assert_eq!(w[0].bottom(), w[1].y);
                assert_eq!(w[0].h, w[1].h, "one size");
            }
            let last = all.last().map_or(0, |b| b.bottom());
            assert!(last >= update.bottom() && last < update.bottom() + all.len() as i32);
            assert!(all
                .iter()
                .all(|b| b.w as i64 * b.h as i64 <= BAND_ROWS as i64 * cw as i64));
        }
        // The whole window: bands of BAND_ROWS rows, as before.
        assert_eq!(bands(Rect::new(0, 0, 1280, 769), 1280).count(), 7);
        // A visualization panel at 175 %: two bands instead of ten.
        assert_eq!(bands(Rect::new(0, 87, 420, 1221), 2240).count(), 2);
    }
}

/// Texts that [`Canvas::text`] had to trim, for the review tools (`cargo xtask
/// snapshots … --trimmed`, Faz 50): off unless switched on, then each trimmed
/// text with its width and the room it had.
pub mod trim_log {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    static ON: AtomicBool = AtomicBool::new(false);
    static LOG: Mutex<Vec<(String, f32, i32)>> = Mutex::new(Vec::new());

    pub fn set_enabled(on: bool) {
        ON.store(on, Ordering::Relaxed);
    }

    pub fn enabled() -> bool {
        ON.load(Ordering::Relaxed)
    }

    pub(super) fn push(text: &str, width: f32, room: i32) {
        if let Ok(mut l) = LOG.lock() {
            l.push((text.to_owned(), width, room));
        }
    }

    /// The texts trimmed since the last call: `(text, width, room)` in pixels.
    pub fn take() -> Vec<(String, f32, i32)> {
        LOG.lock()
            .map(|mut l| std::mem::take(&mut *l))
            .unwrap_or_default()
    }
}
