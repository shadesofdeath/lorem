//! Direct2D / DirectWrite rendering behind a safe [`Canvas`] API.
//!
//! Render targets always use 96 DPI so that one DIP equals one physical pixel; the UI
//! scales its own measurements (`geom::px`) and rounds to whole pixels.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{w, Interface};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use super::window::WindowId;
use super::{SysError, SysResult};
use crate::geom::{Color, Rect};

const D2DERR_RECREATE_TARGET: i32 = 0x8899000Cu32 as i32;

/// Device-independent factories, shared by all render targets of a thread.
pub struct Gfx {
    pub(crate) d2d: ID2D1Factory,
    pub(crate) dwrite: IDWriteFactory,
    pub(crate) wic: IWICImagingFactory,
    fonts: RefCell<HashMap<FontKey, FontEntry>>,
    tnum: IDWriteTypography,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
struct FontKey {
    size_centi: u32,
    weight: u16,
}

struct FontEntry {
    format: IDWriteTextFormat,
}

/// Font request: size in physical pixels (already scaled) and weight (400/600).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Font {
    pub size: f32,
    pub weight: u16,
}

impl Font {
    pub const fn new(size: f32, weight: u16) -> Font {
        Font { size, weight }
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
        // SAFETY: factory creation; COM must be initialised for WIC (done by callers).
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let tnum = dwrite.CreateTypography()?;
            tnum.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                parameter: 1,
            })?;
            Ok(Gfx {
                d2d,
                dwrite,
                wic,
                fonts: RefCell::new(HashMap::new()),
                tnum,
            })
        }
    }

    fn format(&self, font: Font) -> SysResult<IDWriteTextFormat> {
        let key = FontKey {
            size_centi: (font.size * 100.0).round() as u32,
            weight: font.weight,
        };
        if let Some(e) = self.fonts.borrow().get(&key) {
            return Ok(e.format.clone());
        }
        // SAFETY: plain DirectWrite object creation with static strings.
        let format = unsafe {
            let f = self.dwrite.CreateTextFormat(
                w!("Segoe UI"),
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
            let bmp = self.wic.CreateBitmap(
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

    /// Creates a render target bound to a window.
    pub fn hwnd_target(&self, win: WindowId, software: bool) -> SysResult<HwndTarget> {
        let (w, h) = win.client_size();
        // SAFETY: valid window handle and property structs.
        unsafe {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: if software {
                    D2D1_RENDER_TARGET_TYPE_SOFTWARE
                } else {
                    D2D1_RENDER_TARGET_TYPE_DEFAULT
                },
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_UNKNOWN,
                    alphaMode: D2D1_ALPHA_MODE_UNKNOWN,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: win.hwnd(),
                pixelSize: D2D_SIZE_U {
                    width: w.max(1) as u32,
                    height: h.max(1) as u32,
                },
                // Contents are retained so a WM_PAINT can redraw only its update rect.
                presentOptions: D2D1_PRESENT_OPTIONS(
                    D2D1_PRESENT_OPTIONS_IMMEDIATELY.0 | D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS.0,
                ),
            };
            let rt = self.d2d.CreateHwndRenderTarget(&props, &hprops)?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            let brush = rt.CreateSolidColorBrush(&color_f(Color::BLACK), None)?;
            Ok(HwndTarget {
                rt,
                brush,
                hwnd: win.hwnd(),
                images: RefCell::new(HashMap::new()),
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
}

/// Drawing surface handed to UI paint code.
pub struct Canvas<'a> {
    gfx: &'a Gfx,
    rt: ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    images: Option<&'a RefCell<HashMap<u64, ID2D1Bitmap>>>,
}

impl<'a> Canvas<'a> {
    pub fn gfx(&self) -> &Gfx {
        self.gfx
    }

    fn set_color(&self, c: Color) {
        // SAFETY: brush belongs to this render target.
        unsafe { self.brush.SetColor(&color_f(c)) }
    }

    pub fn clear(&self, c: Color) {
        // SAFETY: inside BeginDraw/EndDraw.
        unsafe { self.rt.Clear(Some(&color_f(c))) }
    }

    /// Fills an integer pixel rectangle (aliased, crisp).
    pub fn fill(&self, r: Rect, c: Color) {
        if r.is_empty() || c.is_transparent() {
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
        let Ok(layout) = self.gfx.layout(s, style, r.w as f32, r.h as f32) else {
            return;
        };
        self.set_color(style.color);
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
        // SAFETY: inside BeginDraw/EndDraw; brushes created on this target.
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
            self.set_color(style.color);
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

    pub fn measure(&self, s: &str, font: Font) -> f32 {
        self.gfx.measure(s, font)
    }

    /// Draws vector shapes defined in a design grid at (`x`, `y`) with `scale`.
    pub fn shapes(&self, shapes: &[Shape], x: f32, y: f32, scale: f32, c: Color) {
        if c.is_transparent() {
            return;
        }
        self.set_color(c);
        let m = Matrix3x2 {
            M11: scale,
            M12: 0.0,
            M21: 0.0,
            M22: scale,
            M31: x,
            M32: y,
        };
        let identity = Matrix3x2 {
            M11: 1.0,
            M12: 0.0,
            M21: 0.0,
            M22: 1.0,
            M31: 0.0,
            M32: 0.0,
        };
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
                }
            }
            self.rt.SetTransform(&identity);
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }

    /// Draws an image scaled into `dst` (high quality when supported).
    pub fn image(&self, img: &PixelImage, dst: Rect) {
        if img.w == 0 || img.h == 0 || dst.is_empty() {
            return;
        }
        let bmp = match self.images.and_then(|c| c.borrow().get(&img.id).cloned()) {
            Some(b) => Some(b),
            None => {
                let b = self.create_bitmap(img);
                if let (Some(cache), Some(b)) = (self.images, b.as_ref()) {
                    let mut cache = cache.borrow_mut();
                    if cache.len() > 80 {
                        cache.clear();
                    }
                    cache.insert(img.id, b.clone());
                }
                b
            }
        };
        if let Some(bmp) = bmp {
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
        // SAFETY: inside BeginDraw/EndDraw; must be balanced by pop_clip.
        unsafe {
            self.rt.PushAxisAlignedClip(
                &rect_f(r.x as f32, r.y as f32, r.w as f32, r.h as f32),
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
        }
    }

    pub fn pop_clip(&self) {
        // SAFETY: balanced with push_clip.
        unsafe { self.rt.PopAxisAlignedClip() }
    }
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

/// Render target bound to a window.
pub struct HwndTarget {
    rt: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    hwnd: HWND,
    images: RefCell<HashMap<u64, ID2D1Bitmap>>,
}

impl HwndTarget {
    pub fn resize(&self, w: i32, h: i32) {
        // SAFETY: valid size struct.
        unsafe {
            let _ = self.rt.Resize(&D2D_SIZE_U {
                width: w.max(1) as u32,
                height: h.max(1) as u32,
            });
        }
    }

    /// Size of the target in pixels.
    pub fn size(&self) -> (i32, i32) {
        // SAFETY: simple getter.
        let s = unsafe { self.rt.GetPixelSize() };
        (s.width as i32, s.height as i32)
    }

    pub fn draw(&self, gfx: &Gfx, f: impl FnOnce(&Canvas)) -> DrawOutcome {
        let _ = self.hwnd;
        let rt: ID2D1RenderTarget = match self.rt.cast() {
            Ok(r) => r,
            Err(_) => return DrawOutcome::Recreate,
        };
        // SAFETY: BeginDraw/EndDraw bracket all drawing calls.
        unsafe {
            rt.BeginDraw();
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            let canvas = Canvas {
                gfx,
                rt: rt.clone(),
                brush: &self.brush,
                images: Some(&self.images),
            };
            f(&canvas);
            match rt.EndDraw(None, None) {
                Ok(()) => DrawOutcome::Ok,
                Err(e) if e.code().0 == D2DERR_RECREATE_TARGET => DrawOutcome::Recreate,
                Err(_) => DrawOutcome::Ok,
            }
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
