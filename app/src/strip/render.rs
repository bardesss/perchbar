//! Draws a [`StripLayout`] into a premultiplied BGRA bitmap with Direct2D.
//!
//! The target is a 32-bit top-down DIB section bound to a software
//! `ID2D1DCRenderTarget` with premultiplied alpha, which is what
//! `UpdateLayeredWindow` wants. Text uses grayscale antialiasing because
//! ClearType needs an opaque background. Everything is drawn in DIPs; the
//! target's DPI is set to `96 * scale`.

use std::sync::Arc;

use windows::core::{w, HSTRING};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1RenderTarget,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_BRUSH_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat,
    IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::display::{Block, Color, Frame, Output, TextSize};
use crate::strip::covers::Covers;
use crate::strip::icons;
use crate::strip::layout::{
    block_width, button_areas, content_inset, lines, lines_top, px, FrameRef, Measure, Metrics,
    PlacedSlot, Pointer, StripLayout, BAR_HEIGHT_DIP, BLOCK_GAP_DIP, COLUMN_PAD_DIP,
    FLYOUT_ROW_DIP, HOVER_INSET_DIP, ICON_DIP, IMAGE_DIP, LINE_GAP_DIP, NORMAL_TEXT_DIP, RING_DIP,
    SLOT_PAD_DIP, SMALL_TEXT_DIP, SPARK_HEIGHT_DIP, SPARK_WIDTH_DIP,
};
use crate::strip::model::{SlotKind, SlotState, StripModel};
use crate::strip::motion::{overflow, Moment, TEXT_SLACK_DIP};
use crate::strip::theme::{resolve, Palette};

pub use crate::strip::image::ImageCache;

/// Premultiplied BGRA pixels, top-down rows, `width * 4` bytes per row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

/// Room above and below a cover.
const COVER_MARGIN_DIP: f32 = 4.0;
const COVER_RADIUS_DIP: f32 = 4.0;
/// Opacity of stale output and of the last output behind an error.
const STALE_OPACITY: f32 = 0.6;
/// The faintest color there is: nobody sees it, but it catches the mouse.
const NEARLY_CLEAR: [u8; 4] = [0, 0, 0, 1];
/// Opacity of a button that cannot be used now.
const DISABLED_OPACITY: f32 = 0.4;
/// Stack line centers as fractions of the strip height.
const STACK_TOP: f32 = 0.30;
const STACK_BOTTOM: f32 = 0.72;
const HOVER_RADIUS_DIP: f32 = 4.0;
const DOT_DIP: f32 = 4.0;
const ROTATE_DOT_DIP: f32 = 2.0;
const ROTATE_DOT_STEP_DIP: f32 = 5.0;
/// Center of the rotation dots, measured up from the bottom edge.
const ROTATE_DOTS_FROM_BOTTOM_DIP: f32 = 5.0;
const RING_STROKE_DIP: f32 = 2.0;
const SPARK_STROKE_DIP: f32 = 1.5;
/// Glyph size for built-in icons (the box is `ICON_DIP` square).
const ICON_GLYPH_DIP: f32 = 16.0;
/// The player icons fill their whole box, so they are drawn smaller.
const PLAYER_GLYPH_DIP: f32 = 12.0;
/// Size of the warning badge over a slot that has an error and old output.
const BADGE_DIP: f32 = 10.0;
/// Corner radius of the "+N" flyout.
const FLYOUT_RADIUS_DIP: f32 = 8.0;

/// Unbounded box for measuring.
const MEASURE_BOX_DIP: f32 = 100_000.0;

const TEXT_FONTS: &[&str] = &["Segoe UI Variable Text", "Segoe UI"];

/// The output to show for an instance, and whether it is out of date
/// (`Stale`, or an error's leftover output).
pub fn output_for<'a>(model: &'a StripModel, instance_id: &str) -> Option<(&'a Output, bool)> {
    let state = model.slots.iter().find_map(|s| match &s.kind {
        SlotKind::Single {
            instance_id: id,
            state,
            ..
        } if id == instance_id => Some(state),
        SlotKind::Group { members, .. } => members
            .iter()
            .find(|m| m.instance_id == instance_id)
            .map(|m| &m.state),
        SlotKind::Single { .. } => None,
    })?;
    match state {
        SlotState::Loading => None,
        SlotState::Ok(o) => Some((o, false)),
        SlotState::Stale(o) => Some((o, true)),
        SlotState::Error { last, .. } => last.as_ref().map(|o| (o, true)),
    }
}

/// (dot count, active index) for a slot with dots.
fn rotation_dots(model: &StripModel, slot: &PlacedSlot) -> Option<(usize, usize)> {
    let frame = slot.frame.as_ref();
    if let Some((out, _)) = frame.and_then(|f| output_for(model, &f.instance_id)) {
        if out.frames.len() > 1 {
            return Some((out.frames.len(), frame?.frame_index));
        }
    }
    let members = model.slots.iter().find_map(|s| match &s.kind {
        SlotKind::Group { members, .. } if s.id == slot.slot_id => Some(members),
        _ => None,
    })?;
    let active = frame
        .and_then(|f| members.iter().position(|m| m.instance_id == f.instance_id))
        .unwrap_or(0);
    (members.len() > 1).then_some((members.len(), active))
}

/// A memory DC with a 32-bit top-down DIB section selected into it.
struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    len: usize,
}

impl Dib {
    fn new(w: i32, h: i32) -> windows::core::Result<Self> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: plain GDI calls; every handle is released in Drop, and
        // the DC is deleted here if the section cannot be created.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            let mut bits = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if !bits.is_null() => b,
                Ok(b) => {
                    let _ = DeleteObject(b.into());
                    let _ = DeleteDC(dc);
                    return Err(windows::core::Error::from_thread());
                }
                Err(e) => {
                    let _ = DeleteDC(dc);
                    return Err(e);
                }
            };
            let old = SelectObject(dc, bmp.into());
            Ok(Dib {
                dc,
                bmp,
                old,
                bits: bits.cast(),
                len: (w as usize) * (h as usize) * 4,
            })
        }
    }

    fn pixels(&self) -> Vec<u8> {
        // SAFETY: the section is `len` bytes, alive while `self` is, and GDI
        // has flushed (GdiFlush) before this is called.
        unsafe { std::slice::from_raw_parts(self.bits, self.len).to_vec() }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: handles were created in `new` and are released once.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

fn color_f(c: [u8; 4], opacity: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(c[0]) / 255.0,
        g: f32::from(c[1]) / 255.0,
        b: f32::from(c[2]) / 255.0,
        a: f32::from(c[3]) / 255.0 * opacity,
    }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub struct Renderer {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    normal: IDWriteTextFormat,
    small: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    round: ID2D1StrokeStyle,
    target: Option<ID2D1DCRenderTarget>,
    images: ImageCache,
    covers: Arc<Covers>,
}

/// What a whole bitmap is drawn with: palette, row (strip) height in DIPs,
/// scale and the moment it shows.
struct Paint<'a> {
    pal: &'a Palette,
    height: f32,
    scale: f32,
    moment: &'a Moment<'a>,
}

/// Per-draw state: target, palette, strip height and current opacity.
struct Ctx<'a> {
    rt: &'a ID2D1RenderTarget,
    pal: &'a Palette,
    height: f32,
    scale: f32,
    opacity: f32,
    moment: &'a Moment<'a>,
}

impl Ctx<'_> {
    fn brush(&self, c: [u8; 4]) -> windows::core::Result<ID2D1SolidColorBrush> {
        // SAFETY: valid render target inside BeginDraw/EndDraw.
        unsafe {
            self.rt
                .CreateSolidColorBrush(&color_f(c, self.opacity), None)
        }
    }

    /// Makes all of `area` catch the mouse. Windows gives a click on a fully
    /// transparent pixel to what is behind the strip.
    fn catch_mouse(&self, area: D2D_RECT_F) -> windows::core::Result<()> {
        let b = self.brush(NEARLY_CLEAR)?;
        // SAFETY: inside BeginDraw, with a brush of this target.
        unsafe { self.rt.FillRectangle(&area, &b) };
        Ok(())
    }

    /// Fills `area` with round corners, for what the pointer is on.
    fn highlight(&self, area: D2D_RECT_F, color: [u8; 4]) -> windows::core::Result<()> {
        let b = self.brush(color)?;
        let rr = D2D1_ROUNDED_RECT {
            rect: area,
            radiusX: HOVER_RADIUS_DIP,
            radiusY: HOVER_RADIUS_DIP,
        };
        // SAFETY: as above.
        unsafe { self.rt.FillRoundedRectangle(&rr, &b) };
        Ok(())
    }

    fn dot(&self, cx: f32, cy: f32, d: f32, c: [u8; 4]) -> windows::core::Result<()> {
        let b = self.brush(c)?;
        let e = D2D1_ELLIPSE {
            point: v2(cx, cy),
            radiusX: d / 2.0,
            radiusY: d / 2.0,
        };
        // SAFETY: as above.
        unsafe { self.rt.FillEllipse(&e, &b) };
        Ok(())
    }
}

fn first_family(fonts: &IDWriteFontCollection, names: &[&str]) -> HSTRING {
    for name in names {
        let h = HSTRING::from(*name);
        let mut index = 0;
        let mut exists = windows::core::BOOL::default();
        // SAFETY: out pointers are valid locals.
        let ok = unsafe { fonts.FindFamilyName(&h, &mut index, &mut exists) };
        if ok.is_ok() && exists.as_bool() {
            return h;
        }
    }
    // DirectWrite falls back on its own if even the last name is missing.
    HSTRING::from(*names.last().unwrap_or(&"Segoe UI"))
}

fn text_format(
    dw: &IDWriteFactory,
    family: &HSTRING,
    size: f32,
) -> windows::core::Result<IDWriteTextFormat> {
    // SAFETY: plain DirectWrite factory calls with valid arguments.
    unsafe {
        let f = dw.CreateTextFormat(
            family,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("en-us"),
        )?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let sign = dw.CreateEllipsisTrimmingSign(&f)?;
        let trim = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        f.SetTrimming(&trim, &sign)?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        Ok(f)
    }
}

impl Renderer {
    /// A renderer whose custom icons are rasterized without notification
    /// (offline renders and tests call `settle_icons`).
    pub fn new() -> windows::core::Result<Self> {
        Self::with_icon_notify(Arc::new(|| {}), Covers::new(Arc::new(|| {})))
    }

    /// A renderer that calls `notify` from the icon worker thread whenever
    /// a custom icon finished rasterizing; the strip then redraws. `covers`
    /// holds the images that widgets name by id.
    pub fn with_icon_notify(
        notify: crate::strip::image::Notify,
        covers: Arc<Covers>,
    ) -> windows::core::Result<Self> {
        // SAFETY: factory creation and font lookups with valid arguments.
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut fonts = None;
            dwrite.GetSystemFontCollection(&mut fonts, false)?;
            let fonts = fonts.ok_or_else(windows::core::Error::empty)?;
            let text = first_family(&fonts, TEXT_FONTS);
            let icon = first_family(&fonts, &[icons::ICON_FONT, icons::ICON_FONT_FALLBACK]);
            let round = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    ..Default::default()
                },
                None,
            )?;
            Ok(Renderer {
                normal: text_format(&dwrite, &text, NORMAL_TEXT_DIP)?,
                small: text_format(&dwrite, &text, SMALL_TEXT_DIP)?,
                icon: text_format(&dwrite, &icon, ICON_GLYPH_DIP)?,
                d2d,
                dwrite,
                round,
                target: None,
                images: ImageCache::with_notify(notify),
                covers,
            })
        }
    }

    /// Takes finished icons and covers; true when a redraw would show
    /// something new.
    pub fn poll_icons(&mut self) -> bool {
        // Both, so that neither is left for the next message.
        let icons = self.images.poll();
        self.covers.poll() || icons
    }

    /// Re-resolves every icon on its next draw, off the strip thread.
    pub fn invalidate_icons(&mut self) {
        self.images.invalidate();
    }

    /// Waits for pending icons. Never call this on the strip thread.
    pub fn settle_icons(&mut self, timeout: std::time::Duration) -> bool {
        self.images.settle(timeout)
    }

    fn format(&self, size: TextSize) -> &IDWriteTextFormat {
        match size {
            TextSize::Normal => &self.normal,
            TextSize::Small => &self.small,
        }
    }

    fn text_layout(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        max_w: f32,
        max_h: f32,
    ) -> windows::core::Result<IDWriteTextLayout> {
        // SAFETY: valid factory and format.
        unsafe {
            self.dwrite
                .CreateTextLayout(&wide(text), format, max_w.max(0.0), max_h.max(0.0))
        }
    }

    fn dc_target(&mut self) -> windows::core::Result<ID2D1DCRenderTarget> {
        if let Some(t) = &self.target {
            return Ok(t.clone());
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 0.0,
            dpiY: 0.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: valid factory and properties.
        let t = unsafe { self.d2d.CreateDCRenderTarget(&props)? };
        self.target = Some(t.clone());
        Ok(t)
    }

    pub fn render(
        &mut self,
        layout: &StripLayout,
        model: &StripModel,
        metrics: &Metrics,
        palette: &Palette,
        pointer: Pointer,
        moment: &Moment,
    ) -> windows::core::Result<Bitmap> {
        let length = px(layout.width_dip, metrics.scale);
        let thick = px(metrics.height_dip, metrics.scale);
        let (w, h) = match metrics.column() {
            Some(_) => (thick, length),
            None => (length, thick),
        };
        let paint = Paint {
            pal: palette,
            height: metrics.height_dip,
            scale: metrics.scale,
            moment,
        };
        self.draw_bitmap_with(w, h, &paint, |r, ctx| match metrics.column() {
            Some(width) => r.draw_column(ctx, layout, model, pointer, width),
            None => r.draw_strip(ctx, layout, model, pointer),
        })
    }

    /// Draws the "+N" flyout, `size` pixels: a rounded panel with a 1 px
    /// border, and each row (a slot placed in DIPs, the top of its row in
    /// DIPs) drawn like a strip slot [`FLYOUT_ROW_DIP`] tall.
    #[allow(clippy::too_many_arguments)]
    pub fn render_flyout(
        &mut self,
        size: (i32, i32),
        scale: f32,
        rows: &[(PlacedSlot, f32)],
        model: &StripModel,
        palette: &Palette,
        pointer: Pointer,
        moment: &Moment,
    ) -> windows::core::Result<Bitmap> {
        let paint = Paint {
            pal: palette,
            height: FLYOUT_ROW_DIP,
            scale,
            moment,
        };
        self.draw_bitmap_with(size.0, size.1, &paint, |r, ctx| {
            let (w, h) = (size.0 as f32 / scale, size.1 as f32 / scale);
            r.draw_panel(ctx, w, h)?;
            for (slot, top) in rows {
                // SAFETY: inside BeginDraw; reset below on every path.
                unsafe { ctx.rt.SetTransform(&Matrix3x2::translation(0.0, *top)) };
                let clip = rect(slot.x_dip, 0.0, slot.x_dip + slot.width_dip, ctx.height);
                // SAFETY: inside BeginDraw; popped below on every path.
                unsafe {
                    ctx.rt
                        .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED)
                };
                let drawn = r.draw_slot(ctx, slot, model, pointer, false);
                // SAFETY: matches the push and the transform above.
                unsafe {
                    ctx.rt.PopAxisAlignedClip();
                    ctx.rt.SetTransform(&Matrix3x2::identity());
                }
                drawn?;
            }
            Ok(())
        })
    }

    /// The flyout's background: rounded, filled, with a 1 px border inside
    /// the `w` x `h` DIP bitmap.
    fn draw_panel(&self, ctx: &Ctx, w: f32, h: f32) -> windows::core::Result<()> {
        let stroke = 1.0 / ctx.scale;
        let inset = stroke / 2.0;
        let rr = D2D1_ROUNDED_RECT {
            rect: rect(inset, inset, w - inset, h - inset),
            radiusX: FLYOUT_RADIUS_DIP,
            radiusY: FLYOUT_RADIUS_DIP,
        };
        let bg = ctx.brush(ctx.pal.flyout_bg)?;
        let border = ctx.brush(ctx.pal.flyout_border)?;
        // SAFETY: inside BeginDraw.
        unsafe {
            ctx.rt.FillRoundedRectangle(&rr, &bg);
            ctx.rt.DrawRoundedRectangle(&rr, &border, stroke, None);
        }
        Ok(())
    }

    /// Draws `w` x `h` pixels with `draw` into a cleared, premultiplied
    /// bitmap at the paint's scale. An empty size gives an empty bitmap.
    fn draw_bitmap_with(
        &mut self,
        w: i32,
        h: i32,
        paint: &Paint,
        draw: impl FnOnce(&mut Self, &Ctx) -> windows::core::Result<()>,
    ) -> windows::core::Result<Bitmap> {
        if w <= 0 || h <= 0 {
            return Ok(Bitmap {
                width: w.max(0),
                height: h.max(0),
                pixels: Vec::new(),
            });
        }
        let dib = Dib::new(w, h)?;
        let target = self.dc_target()?;
        let dpi = 96.0 * paint.scale;
        // SAFETY: the DIB outlives the draw; BeginDraw is always paired with
        // EndDraw below.
        let drawn = unsafe {
            target.BindDC(
                dib.dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                },
            )?;
            target.SetDpi(dpi, dpi);
            target.BeginDraw();
            target.SetTransform(&Matrix3x2::identity());
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.Clear(Some(&color_f([0, 0, 0, 0], 1.0)));
            let ctx = Ctx {
                rt: &target,
                pal: paint.pal,
                height: paint.height,
                scale: paint.scale,
                opacity: 1.0,
                moment: paint.moment,
            };
            let drawn = draw(self, &ctx);
            let ended = target.EndDraw(None, None);
            if ended.is_err() {
                // Recreate the target next time (D2DERR_RECREATE_TARGET).
                self.target = None;
            }
            drawn.and(ended)
        };
        drawn?;
        // SAFETY: flushes pending GDI work on this thread.
        unsafe {
            let _ = GdiFlush();
        }
        Ok(Bitmap {
            width: w,
            height: h,
            pixels: dib.pixels(),
        })
    }

    fn draw_strip(
        &mut self,
        ctx: &Ctx,
        layout: &StripLayout,
        model: &StripModel,
        pointer: Pointer,
    ) -> windows::core::Result<()> {
        for slot in &layout.items {
            let clip = rect(slot.x_dip, 0.0, slot.x_dip + slot.width_dip, ctx.height);
            // SAFETY: inside BeginDraw; popped below on every path.
            unsafe {
                ctx.rt
                    .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED)
            };
            let r = ctx
                .catch_mouse(clip)
                .and_then(|()| self.draw_slot(ctx, slot, model, pointer, false));
            // SAFETY: matches the push above.
            unsafe { ctx.rt.PopAxisAlignedClip() };
            r?;
        }
        if let Some(plus) = &layout.overflow_item {
            let size = (plus.width_dip, ctx.height);
            self.draw_plus(ctx, &plus.text, (plus.x_dip, 0.0), size)?;
        }
        Ok(())
    }

    /// The strip on a vertical taskbar `width` DIPs wide: the slots below
    /// each other.
    fn draw_column(
        &mut self,
        ctx: &Ctx,
        layout: &StripLayout,
        model: &StripModel,
        pointer: Pointer,
        width: f32,
    ) -> windows::core::Result<()> {
        for slot in &layout.items {
            // The slot in its own coordinates, moved into place.
            let c = Ctx {
                height: slot.width_dip,
                ..*ctx
            };
            let area = PlacedSlot {
                x_dip: 0.0,
                width_dip: width,
                ..slot.clone()
            };
            let moved = Matrix3x2::translation(0.0, slot.x_dip);
            let clip = rect(0.0, 0.0, width, c.height);
            // SAFETY: inside BeginDraw; undone below on every path.
            unsafe {
                ctx.rt.SetTransform(&moved);
                ctx.rt
                    .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            }
            let drawn = c
                .catch_mouse(clip)
                .and_then(|()| self.draw_slot(&c, &area, model, pointer, true));
            // SAFETY: matches the push and the transform above.
            unsafe {
                ctx.rt.PopAxisAlignedClip();
                ctx.rt.SetTransform(&Matrix3x2::identity());
            }
            drawn?;
        }
        if let Some(plus) = &layout.overflow_item {
            let size = (width, plus.width_dip);
            self.draw_plus(ctx, &plus.text, (0.0, plus.x_dip), size)?;
        }
        Ok(())
    }

    /// The "+N" item, centered in its `size` at `at`.
    fn draw_plus(
        &self,
        ctx: &Ctx,
        text: &str,
        at: (f32, f32),
        size: (f32, f32),
    ) -> windows::core::Result<()> {
        ctx.catch_mouse(rect(at.0, at.1, at.0 + size.0, at.1 + size.1))?;
        let lay = self.text_layout(text, &self.normal, size.0, size.1)?;
        // SAFETY: valid layout.
        unsafe { lay.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)? };
        let b = ctx.brush(ctx.pal.muted)?;
        // SAFETY: inside BeginDraw.
        unsafe {
            ctx.rt.DrawTextLayout(
                v2(at.0, at.1),
                &lay,
                &b,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            )
        };
        Ok(())
    }

    /// Draws a slot `ctx.height` tall. In a `column` its blocks are lines
    /// below each other, otherwise they are next to each other.
    fn draw_slot(
        &mut self,
        ctx: &Ctx,
        slot: &PlacedSlot,
        model: &StripModel,
        pointer: Pointer,
        column: bool,
    ) -> windows::core::Result<()> {
        let left = slot.x_dip;
        let right = slot.x_dip + slot.width_dip;
        let cy = ctx.height / 2.0;
        let shown = slot.frame.as_ref().and_then(|f| {
            let (out, stale) = output_for(model, &f.instance_id)?;
            Some((out.frames.get(f.frame_index)?, stale, f))
        });
        let hovered = pointer.slot == Some(slot.slot_id.as_str());
        if hovered {
            let i = HOVER_INSET_DIP;
            let area = if column {
                rect(left + i, 0.0, right - i, ctx.height)
            } else {
                rect(left, i, right, ctx.height - i)
            };
            ctx.highlight(area, ctx.pal.hover_bg)?;
        }
        match shown {
            Some((frame, stale, fr)) => {
                if let Some(mark) = pointer.button.filter(|_| hovered) {
                    let (w, h) = (slot.width_dip, ctx.height);
                    let areas = button_areas(frame, w, h, slot.dots, column, self);
                    if let Some(a) = areas.iter().find(|a| a.index == mark.index) {
                        let a = a.drawn;
                        let color = match mark.pressed {
                            true => ctx.pal.button_press,
                            false => ctx.pal.button_hover,
                        };
                        let area = rect(left + a.left, a.top, left + a.right, a.bottom);
                        ctx.highlight(area, color)?;
                    }
                }
                let dim = stale || slot.stale || slot.error.is_some();
                let c = Ctx {
                    opacity: if dim { STALE_OPACITY } else { 1.0 },
                    ..*ctx
                };
                if column {
                    self.draw_lines(&c, slot, frame, fr)?;
                } else {
                    let mut x = left + SLOT_PAD_DIP;
                    let max_right = right - SLOT_PAD_DIP;
                    for block in &frame.blocks {
                        if x >= max_right {
                            break;
                        }
                        let width = block_width(block, self);
                        let inset = content_inset(block, width, self);
                        self.draw_block(&c, block, x + inset, cy, max_right, fr)?;
                        x += width + BLOCK_GAP_DIP;
                    }
                }
                if slot.error.is_some() {
                    let half = BADGE_DIP / 2.0;
                    let at = (right - half, HOVER_INSET_DIP + half);
                    self.draw_warning(ctx, BADGE_DIP, at)?;
                }
            }
            None if slot.error.is_some() => {
                self.draw_warning(ctx, ICON_GLYPH_DIP, ((left + right) / 2.0, cy))?;
            }
            None => ctx.dot((left + right) / 2.0, cy, DOT_DIP, ctx.pal.muted)?,
        }
        if slot.dots {
            if let Some((n, active)) = rotation_dots(model, slot) {
                let span = (n - 1) as f32 * ROTATE_DOT_STEP_DIP;
                let x0 = (left + right) / 2.0 - span / 2.0;
                let y = ctx.height - ROTATE_DOTS_FROM_BOTTOM_DIP;
                for i in 0..n {
                    let c = Ctx {
                        opacity: if i == active { 1.0 } else { 0.5 },
                        ..*ctx
                    };
                    let x = x0 + i as f32 * ROTATE_DOT_STEP_DIP;
                    c.dot(x, y, ROTATE_DOT_DIP, ctx.pal.muted)?;
                }
            }
        }
        Ok(())
    }

    /// A frame's lines, centered in the slot above its dots, if it has them.
    fn draw_lines(
        &mut self,
        ctx: &Ctx,
        slot: &PlacedSlot,
        frame: &Frame,
        fr: &FrameRef,
    ) -> windows::core::Result<()> {
        let lines = lines(frame, slot.width_dip, self);
        let max_right = slot.x_dip + slot.width_dip - COLUMN_PAD_DIP;
        let mut y = lines_top(&lines, ctx.height, slot.dots);
        for line in &lines {
            let inset = content_inset(&line.block, line.width, self);
            let x = slot.x_dip + (slot.width_dip - line.width) / 2.0 + inset;
            let cy = y + line.height / 2.0;
            self.draw_block(ctx, &line.block, x, cy, max_right, fr)?;
            y += line.height + LINE_GAP_DIP;
        }
        Ok(())
    }

    fn draw_warning(&self, ctx: &Ctx, size: f32, at: (f32, f32)) -> windows::core::Result<()> {
        let g = icons::codepoint("warning").map_or_else(|| "!".to_string(), String::from);
        self.draw_centered(ctx, &g, &self.icon, size, at, ctx.pal.warn)
    }

    /// A short string (an icon glyph) at `size` DIPs, centered on `at`.
    fn draw_centered(
        &self,
        ctx: &Ctx,
        s: &str,
        format: &IDWriteTextFormat,
        size: f32,
        (cx, cy): (f32, f32),
        color: [u8; 4],
    ) -> windows::core::Result<()> {
        let lay = self.text_layout(s, format, size * 2.0, size * 2.0)?;
        let b = ctx.brush(color)?;
        // SAFETY: valid layout; inside BeginDraw.
        unsafe {
            lay.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            lay.SetFontSize(
                size,
                DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: s.encode_utf16().count() as u32,
                },
            )?;
            ctx.rt.DrawTextLayout(
                v2(cx - size, cy - size),
                &lay,
                &b,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
        Ok(())
    }

    fn draw_text(
        &self,
        ctx: &Ctx,
        text: &str,
        size: TextSize,
        (x, cy): (f32, f32),
        max_w: f32,
        color: [u8; 4],
    ) -> windows::core::Result<()> {
        let format = self.format(size);
        let lay = self.text_layout(text, format, max_w + TEXT_SLACK_DIP, ctx.height)?;
        let b = ctx.brush(color)?;
        // SAFETY: valid layout; inside BeginDraw.
        unsafe {
            ctx.rt.DrawTextLayout(
                v2(x, cy - ctx.height / 2.0),
                &lay,
                &b,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
        Ok(())
    }

    fn draw_block(
        &mut self,
        ctx: &Ctx,
        block: &Block,
        x: f32,
        cy: f32,
        max_right: f32,
        fr: &FrameRef,
    ) -> windows::core::Result<()> {
        let muted = block.button().is_some_and(|b| b.disabled);
        let ctx = &Ctx {
            opacity: ctx.opacity * if muted { DISABLED_OPACITY } else { 1.0 },
            ..*ctx
        };
        let pal = ctx.pal;
        match block {
            Block::Text {
                value,
                color,
                size,
                width,
                scroll,
                ..
            } => {
                let left = max_right - x;
                let room = width.map_or(left, |w| left.min(w as f32));
                let color = resolve(color, pal);
                if *scroll {
                    let over = overflow(self.text_width(value, *size), room);
                    if let Some(p) = ctx.moment.slide(&fr.instance_id, over) {
                        let clip = rect(x, 0.0, x + room, ctx.height);
                        // SAFETY: inside BeginDraw; popped below.
                        unsafe {
                            ctx.rt
                                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED)
                        };
                        let at = (x - p * over, cy);
                        let drawn = self.draw_text(ctx, value, *size, at, room + over, color);
                        // SAFETY: matches the push above.
                        unsafe { ctx.rt.PopAxisAlignedClip() };
                        return drawn;
                    }
                }
                self.draw_text(ctx, value, *size, (x, cy), room, color)
            }
            Block::Icon {
                name,
                src,
                tint,
                color,
                ..
            } => {
                let c = resolve(color, pal);
                let cx = x + ICON_DIP / 2.0;
                if let Some(n) = name {
                    let at = (cx, cy);
                    if let Some(g) = icons::codepoint(n) {
                        let g = String::from(g);
                        let size = match n.as_str() {
                            "play" | "pause" | "next" | "previous" => PLAYER_GLYPH_DIP,
                            _ => ICON_GLYPH_DIP,
                        };
                        return self.draw_centered(ctx, &g, &self.icon, size, at, c);
                    }
                    if let Some(t) = icons::text_fallback(n) {
                        return self.draw_centered(ctx, t, &self.normal, ICON_GLYPH_DIP, at, c);
                    }
                } else if let Some(src) = src {
                    let size = px(ICON_DIP, ctx.scale).max(1) as u32;
                    let tint = tint.then_some(c);
                    if let Some(bmp) = self.images.get(&fr.widget_dir, src, size, tint) {
                        return draw_bitmap(
                            ctx,
                            &bmp,
                            rect(x, cy - ICON_DIP / 2.0, x + ICON_DIP, cy + ICON_DIP / 2.0),
                        );
                    }
                }
                ctx.dot(cx, cy, DOT_DIP, pal.muted)
            }
            Block::Bar {
                value,
                color,
                width,
                per_second,
            } => {
                let value = ctx.moment.bar(&fr.instance_id, *value, *per_second);
                let w = width.map_or(crate::strip::layout::DEFAULT_BAR_WIDTH_DIP, |w| w as f32);
                let fill = bar_color(color, pal);
                let r = BAR_HEIGHT_DIP / 2.0;
                let track = D2D1_ROUNDED_RECT {
                    rect: rect(x, cy - r, x + w, cy + r),
                    radiusX: r,
                    radiusY: r,
                };
                let tb = ctx.brush(pal.bar_track)?;
                // SAFETY: inside BeginDraw.
                unsafe { ctx.rt.FillRoundedRectangle(&track, &tb) };
                let fw = w * (value as f32).clamp(0.0, 1.0);
                if fw > 0.0 {
                    let fr = D2D1_ROUNDED_RECT {
                        rect: rect(x, cy - r, x + fw.max(BAR_HEIGHT_DIP), cy + r),
                        radiusX: r,
                        radiusY: r,
                    };
                    let fb = ctx.brush(fill)?;
                    // SAFETY: inside BeginDraw.
                    unsafe { ctx.rt.FillRoundedRectangle(&fr, &fb) };
                }
                Ok(())
            }
            Block::Image { src, .. } => {
                let room = IMAGE_DIP.min(max_right - x);
                let side = room.min(ctx.height - 2.0 * COVER_MARGIN_DIP);
                let size = px(side, ctx.scale).max(1) as u32;
                let cover = src.as_ref().and_then(|id| self.covers.get(id, size));
                if let Some(bmp) = cover {
                    let left = x + (room - side) / 2.0;
                    let top = cy - side / 2.0;
                    return draw_cover(ctx, &bmp, rect(left, top, left + side, top + side));
                }
                let g = icons::codepoint("music").map_or_else(String::new, String::from);
                let at = (x + room / 2.0, cy);
                self.draw_centered(ctx, &g, &self.icon, ICON_GLYPH_DIP, at, pal.text)
            }
            Block::Ring { value, color } => self.draw_ring(
                ctx,
                *value as f32,
                x + RING_DIP / 2.0,
                cy,
                bar_color(color, pal),
            ),
            Block::Spark {
                values,
                color,
                width,
                min,
                max,
                points,
            } => {
                let width = width.map_or(SPARK_WIDTH_DIP, |w| w as f32);
                // Keep the stroke inside the box.
                let inset = SPARK_STROKE_DIP / 2.0;
                let size = (width - 2.0 * inset, SPARK_HEIGHT_DIP - 2.0 * inset);
                let at = (x + inset, cy - SPARK_HEIGHT_DIP / 2.0 + inset);
                let line = spark_line(values, (*min, *max), *points, size);
                self.draw_spark(ctx, &line, at, resolve(color, pal))
            }
            Block::Stack { top, bottom } => {
                self.draw_block(ctx, top, x, ctx.height * STACK_TOP, max_right, fr)?;
                self.draw_block(ctx, bottom, x, ctx.height * STACK_BOTTOM, max_right, fr)
            }
        }
    }

    fn draw_ring(
        &self,
        ctx: &Ctx,
        value: f32,
        cx: f32,
        cy: f32,
        color: [u8; 4],
    ) -> windows::core::Result<()> {
        let r = (RING_DIP - RING_STROKE_DIP) / 2.0;
        let track = ctx.brush(ctx.pal.bar_track)?;
        let e = D2D1_ELLIPSE {
            point: v2(cx, cy),
            radiusX: r,
            radiusY: r,
        };
        // SAFETY: inside BeginDraw.
        unsafe { ctx.rt.DrawEllipse(&e, &track, RING_STROKE_DIP, None) };
        let value = value.clamp(0.0, 1.0);
        if value <= 0.0 {
            return Ok(());
        }
        let fill = ctx.brush(color)?;
        if value >= 0.999 {
            // SAFETY: inside BeginDraw.
            unsafe { ctx.rt.DrawEllipse(&e, &fill, RING_STROKE_DIP, None) };
            return Ok(());
        }
        // Clockwise from 12 o'clock.
        let angle = value * std::f32::consts::TAU;
        let end = v2(cx + r * angle.sin(), cy - r * angle.cos());
        // SAFETY: geometry built and closed before drawing.
        unsafe {
            let geo = self.d2d.CreatePathGeometry()?;
            let sink = geo.Open()?;
            sink.BeginFigure(v2(cx, cy - r), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: end,
                size: D2D_SIZE_F {
                    width: r,
                    height: r,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if value > 0.5 {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            ctx.rt
                .DrawGeometry(&geo, &fill, RING_STROKE_DIP, &self.round);
        }
        Ok(())
    }

    /// Draws a line through `points`, counted from `at`.
    fn draw_spark(
        &self,
        ctx: &Ctx,
        points: &[(f32, f32)],
        at: (f32, f32),
        color: [u8; 4],
    ) -> windows::core::Result<()> {
        let Some((&first, rest)) = points.split_first() else {
            return Ok(());
        };
        let point = |(x, y): (f32, f32)| v2(at.0 + x, at.1 + y);
        let b = ctx.brush(color)?;
        // SAFETY: geometry built and closed before drawing.
        unsafe {
            let geo = self.d2d.CreatePathGeometry()?;
            let sink = geo.Open()?;
            sink.BeginFigure(point(first), D2D1_FIGURE_BEGIN_HOLLOW);
            for &p in rest {
                sink.AddLine(point(p));
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            ctx.rt.DrawGeometry(&geo, &b, SPARK_STROKE_DIP, &self.round);
        }
        Ok(())
    }
}

/// Where the points of a `spark` are in a box of `size`, from its top left.
/// With a fixed bottom or top a low value stays low; without, the line goes
/// from its lowest to its highest value. The last one is always at the right.
fn spark_line(
    values: &[f64],
    (min, max): (Option<f64>, Option<f64>),
    points: Option<usize>,
    size: (f32, f32),
) -> Vec<(f32, f32)> {
    let lo = min.unwrap_or_else(|| values.iter().copied().fold(f64::INFINITY, f64::min));
    let hi = max.unwrap_or_else(|| values.iter().copied().fold(f64::NEG_INFINITY, f64::max));
    let flat = match (min, max) {
        (Some(_), _) => 0.0,
        (None, Some(_)) => 1.0,
        (None, None) => 0.5,
    };
    let room = points.unwrap_or(values.len()).max(values.len()).max(2);
    let step = size.0 / (room - 1) as f32;
    let place = |(i, v): (usize, &f64)| {
        let part = match hi > lo {
            true => ((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f32,
            false => flat,
        };
        let x = (room - values.len() + i) as f32 * step;
        (x, size.1 * (1.0 - part))
    };
    values.iter().enumerate().map(place).collect()
}

/// Bars and rings use the accent color unless the widget picks one.
fn bar_color(color: &Color, pal: &Palette) -> [u8; 4] {
    match color {
        Color::Default => pal.accent,
        c => resolve(c, pal),
    }
}

fn draw_bitmap(ctx: &Ctx, bmp: &Bitmap, dest: D2D_RECT_F) -> windows::core::Result<()> {
    let b = d2d_bitmap(ctx, bmp)?;
    // SAFETY: inside BeginDraw.
    unsafe {
        ctx.rt.DrawBitmap(
            &b,
            Some(&dest),
            ctx.opacity,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
    Ok(())
}

/// Draws `bmp` over `dest` with round corners.
fn draw_cover(ctx: &Ctx, bmp: &Bitmap, dest: D2D_RECT_F) -> windows::core::Result<()> {
    let b = d2d_bitmap(ctx, bmp)?;
    let looks = D2D1_BRUSH_PROPERTIES {
        opacity: ctx.opacity,
        transform: Matrix3x2 {
            M11: (dest.right - dest.left) / bmp.width as f32,
            M12: 0.0,
            M21: 0.0,
            M22: (dest.bottom - dest.top) / bmp.height as f32,
            M31: dest.left,
            M32: dest.top,
        },
    };
    let shape = D2D1_ROUNDED_RECT {
        rect: dest,
        radiusX: COVER_RADIUS_DIP,
        radiusY: COVER_RADIUS_DIP,
    };
    // SAFETY: inside BeginDraw.
    unsafe {
        let brush = ctx.rt.CreateBitmapBrush(&b, None, Some(&looks))?;
        ctx.rt.FillRoundedRectangle(&shape, &brush);
    }
    Ok(())
}

fn d2d_bitmap(ctx: &Ctx, bmp: &Bitmap) -> windows::core::Result<ID2D1Bitmap> {
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    // SAFETY: `pixels` holds width * height * 4 bytes with the given pitch.
    unsafe {
        ctx.rt.CreateBitmap(
            D2D_SIZE_U {
                width: bmp.width as u32,
                height: bmp.height as u32,
            },
            Some(bmp.pixels.as_ptr().cast()),
            (bmp.width * 4) as u32,
            &props,
        )
    }
}

impl Measure for Renderer {
    fn text_width(&self, text: &str, size: TextSize) -> f32 {
        let measure = || -> windows::core::Result<f32> {
            let lay =
                self.text_layout(text, self.format(size), MEASURE_BOX_DIP, MEASURE_BOX_DIP)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            // SAFETY: valid layout and out pointer.
            unsafe { lay.GetMetrics(&mut m)? };
            Ok(m.widthIncludingTrailingWhitespace)
        };
        measure().unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::{Block, Color, Frame, Output};
    use crate::strip::layout::{
        flyout_rows, layout, Area, ButtonMark, RotationState, SLOT_GAP_DIP,
    };
    use crate::strip::model::{Member, Slot, SlotKind, SlotState};
    use crate::strip::motion::{slide_total, Motion};
    use crate::strip::theme;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn text(s: &str, width: Option<u32>, scroll: bool) -> Block {
        Block::Text {
            value: s.into(),
            color: Color::Default,
            size: TextSize::Normal,
            width,
            scroll,
            action: None,
            label: None,
            disabled: false,
        }
    }

    fn text_model(s: &str) -> StripModel {
        blocks_model(vec![text(s, None, false)])
    }

    fn blocks_model(blocks: Vec<Block>) -> StripModel {
        let out = Output {
            frames: vec![Frame {
                blocks,
                tooltip: None,
                key: None,
            }],
            rotate: None,
            key: None,
            hide: None,
        };
        StripModel {
            slots: vec![Slot {
                id: "s1".into(),
                kind: SlotKind::Single {
                    instance_id: "s1".into(),
                    widget_dir: Arc::new(PathBuf::from("w")),
                    state: SlotState::Ok(out),
                    max_width: None,
                },
            }],
            generation: 1,
            ran_at: Default::default(),
        }
    }

    /// Now, for models in which nothing moves.
    fn still(model: &StripModel) -> Moment<'_> {
        static STILL: std::sync::LazyLock<Motion> = std::sync::LazyLock::new(Motion::default);
        Moment::new(model, &STILL, Instant::now())
    }

    fn metrics(height_dip: f32, scale: f32) -> Metrics {
        Metrics {
            vertical: false,
            height_dip,
            scale,
            available_dip: 500.0,
            dots: true,
        }
    }

    /// The pointer on a slot, beside its buttons.
    fn over(slot: &str) -> Pointer<'_> {
        Pointer {
            slot: Some(slot),
            button: None,
        }
    }

    /// `b` as a button.
    fn button(mut b: Block, off: bool) -> Block {
        if let Block::Text {
            action,
            label,
            disabled,
            ..
        }
        | Block::Icon {
            action,
            label,
            disabled,
            ..
        }
        | Block::Image {
            action,
            label,
            disabled,
            ..
        } = &mut b
        {
            (*action, *label) = (Some("a".into()), Some("Do it".into()));
            *disabled = off;
        }
        b
    }

    fn icon(name: &str) -> Block {
        Block::Icon {
            name: Some(name.into()),
            src: None,
            tint: false,
            color: Color::Default,
            action: None,
            label: None,
            disabled: false,
        }
    }

    /// Whether `a` and `b` differ, and only in `area` moved by `dx`, `dy`.
    fn differ_only_in(a: &Bitmap, b: &Bitmap, area: Area, (dx, dy): (f32, f32), scale: f32) {
        assert_eq!((a.width, a.height), (b.width, b.height));
        assert_ne!(a, b);
        let (left, right) = (px(area.left + dx, scale), px(area.right + dx, scale));
        let (top, bottom) = (px(area.top + dy, scale), px(area.bottom + dy, scale));
        let pixels = a.pixels.chunks(4).zip(b.pixels.chunks(4));
        for (i, (p, q)) in pixels.enumerate() {
            let (x, y) = (i as i32 % a.width, i as i32 / a.width);
            let inside = x >= left && x < right && y >= top && y < bottom;
            assert!(p == q || inside, "{x},{y} at scale {scale}");
        }
    }

    /// Windows gives a click on a fully transparent pixel to what is behind
    /// the strip.
    #[test]
    fn slots_and_plus_n_have_no_fully_transparent_pixel() {
        let mut r = Renderer::new().expect("renderer");
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let mut model = blocks_model(vec![text("12:34", None, false), icon("next")]);
        let first = model.slots[0].clone();
        for id in ["s2", "s3"] {
            model.slots.push(Slot {
                id: id.into(),
                ..first.clone()
            });
        }
        let mut loading = first.clone();
        if let SlotKind::Single { state, .. } = &mut loading.kind {
            *state = SlotState::Loading;
        }
        model.slots.insert(1, loading);
        let rot = RotationState::default();
        for (vertical, scale) in [(false, 1.0_f32), (false, 1.5), (true, 1.0), (true, 1.5)] {
            let mut m = Metrics {
                vertical,
                ..metrics(48.0, scale)
            };
            // Too little room for the last one.
            m.available_dip = layout(&model, &rot, &m, &r).width_dip - 1.0;
            let l = layout(&model, &rot, &m, &r);
            let plus = l.overflow_item.as_ref().expect("a +N");
            assert_eq!(l.items.len(), 3);
            let b = r
                .render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
                .expect("render");
            let clear = |along: i32, across: i32| {
                let (x, y) = if vertical {
                    (across, along)
                } else {
                    (along, across)
                };
                b.pixels[((y * b.width + x) * 4 + 3) as usize] == 0
            };
            let thick = px(48.0, scale);
            let items = l.items.iter().map(|p| (p.x_dip, p.width_dip));
            for (at, length) in items.chain([(plus.x_dip, plus.width_dip)]) {
                // It starts and ends between two pixels.
                let start = (at * scale).ceil() as i32;
                let end = ((at + length) * scale).floor() as i32;
                for along in start..end {
                    let lost = (0..thick).filter(|&across| clear(along, across)).count();
                    assert_eq!(lost, 0, "at {along}, {vertical} {scale}");
                }
            }
            // The space between two slots stays free.
            let gap = l.items[0].width_dip + SLOT_GAP_DIP / 2.0;
            assert!((0..thick).all(|across| clear(px(gap, scale), across)));
        }
    }

    #[test]
    fn a_button_is_highlighted_under_the_pointer() {
        let mut r = Renderer::new().expect("renderer");
        let model = blocks_model(vec![
            button(icon("previous"), false),
            button(icon("next"), false),
        ]);
        let frame = match &model.slots[0].kind {
            SlotKind::Single {
                state: SlotState::Ok(o),
                ..
            } => o.frames[0].clone(),
            _ => unreachable!(),
        };
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let marks = [None, Some(false), Some(true)].map(|p| Pointer {
            slot: Some("s1"),
            button: p.map(|pressed| ButtonMark { index: 1, pressed }),
        });
        for scale in [1.0_f32, 2.0] {
            for vertical in [false, true] {
                let m = Metrics {
                    vertical,
                    ..metrics(48.0, scale)
                };
                let l = layout(&model, &RotationState::default(), &m, &r);
                let length = l.items[0].width_dip;
                let (w, h) = if vertical {
                    (48.0, length)
                } else {
                    (length, 48.0)
                };
                let area = button_areas(&frame, w, h, false, vertical, &r)[1].drawn;
                let [plain, hover, press] = marks.map(|pointer| {
                    r.render(&l, &model, &m, &pal, pointer, &still(&model))
                        .expect("render")
                });
                differ_only_in(&plain, &hover, area, (0.0, 0.0), scale);
                differ_only_in(&hover, &press, area, (0.0, 0.0), scale);
            }
            let ids = ["s1".to_string()];
            let mut row = flyout_rows(&model, &RotationState::default(), &ids, true, &r).remove(0);
            (row.x_dip, row.width_dip) = (8.0, 144.0);
            let area = button_areas(&frame, 144.0, FLYOUT_ROW_DIP, false, false, &r)[1].drawn;
            let size = (px(160.0, scale), px(56.0, scale));
            let rows = [(row, 8.0)];
            let [plain, hover, press] = marks.map(|pointer| {
                r.render_flyout(size, scale, &rows, &model, &pal, pointer, &still(&model))
                    .expect("render")
            });
            differ_only_in(&plain, &hover, area, (8.0, 8.0), scale);
            differ_only_in(&hover, &press, area, (8.0, 8.0), scale);
        }
    }

    /// Between two other buttons and at the end of its slot the highlight of a
    /// text stays inside the slot, and is not cut off at the end of it.
    #[test]
    fn the_highlight_of_a_text_button_stays_in_its_slot() {
        let mut r = Renderer::new().expect("renderer");
        let name = || button(text("Follow", None, false), false);
        let model = blocks_model(vec![button(icon("play"), false), name(), name()]);
        let SlotKind::Single {
            state: SlotState::Ok(out),
            ..
        } = &model.slots[0].kind
        else {
            unreachable!()
        };
        let frame = out.frames[0].clone();
        let pal = theme::palette(true, [0, 120, 212, 255]);
        for (scale, vertical) in [(1.0_f32, false), (2.0, false), (1.0, true), (2.0, true)] {
            let m = Metrics {
                vertical,
                ..metrics(48.0, scale)
            };
            let l = layout(&model, &RotationState::default(), &m, &r);
            let length = l.items[0].width_dip;
            let (w, h) = if vertical {
                (48.0, length)
            } else {
                (length, 48.0)
            };
            let areas = button_areas(&frame, w, h, false, vertical, &r);
            for (i, a) in areas.iter().enumerate().skip(1) {
                let d = a.drawn;
                assert!(d.left >= 0.0 && d.right <= w && d.top >= 0.0 && d.bottom <= h);
                let before = &areas[i - 1].drawn;
                assert!(vertical || i > 1 || d.left > before.right);
                let [hover, press] = [false, true].map(|pressed| {
                    let button = Some(ButtonMark { index: i, pressed });
                    let pointer = Pointer {
                        slot: Some("s1"),
                        button,
                    };
                    r.render(&l, &model, &m, &pal, pointer, &still(&model))
                        .expect("render")
                });
                // The width of a text is no whole number of pixels.
                let whole = Area {
                    left: (d.left * scale).floor() / scale,
                    right: (d.right * scale).ceil() / scale,
                    ..d
                };
                differ_only_in(&hover, &press, whole, (0.0, 0.0), scale);
            }
        }
    }

    #[test]
    fn the_icon_is_in_the_middle_of_its_button() {
        let mut r = Renderer::new().expect("renderer");
        let pal = theme::palette(true, [0, 120, 212, 255]);
        for scale in [1.0_f32, 2.0] {
            let model = blocks_model(vec![button(icon("play"), false)]);
            let m = metrics(48.0, scale);
            let l = layout(&model, &RotationState::default(), &m, &r);
            let b = r
                .render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
                .expect("render");
            assert_eq!(b.width, px(32.0, scale));
            let columns: Vec<i32> = (0..b.width).filter(|&x| drawn(&b, x, x + 1)).collect();
            let (first, last) = (columns[0], columns[columns.len() - 1]);
            let off = (first + last + 1 - b.width).abs();
            assert!(off <= 2, "scale {scale}: {first} to {last}");
        }
    }

    #[test]
    fn a_disabled_button_is_muted_and_keeps_its_space() {
        let (tx, done) = std::sync::mpsc::channel();
        let covers = Covers::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        let mut r = Renderer::with_icon_notify(Arc::new(|| {}), covers.clone()).expect("renderer");
        covers.put("c", orange_png());
        let image = Block::Image {
            src: Some("c".into()),
            action: None,
            label: None,
            disabled: false,
        };
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let m = metrics(48.0, 1.0);
        let draw = |r: &mut Renderer, b: Block| {
            let model = blocks_model(vec![b]);
            let l = layout(&model, &RotationState::default(), &m, r);
            r.render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
                .expect("render")
        };
        draw(&mut r, image.clone());
        done.recv_timeout(Duration::from_secs(10)).expect("a cover");
        assert!(r.poll_icons());
        let highest = |b: &Bitmap| b.pixels.chunks(4).map(|p| p[3]).max().unwrap();
        for block in [text("Skip", None, false), icon("next"), image] {
            let on = draw(&mut r, button(block.clone(), false));
            let off = draw(&mut r, button(block.clone(), true));
            assert_eq!((on.width, on.height), (off.width, off.height));
            let (on, off) = (highest(&on), highest(&off));
            assert!(off > 0 && off < on / 2, "{block:?}: {off} and {on}");
        }
    }

    /// Whether any pixel in the columns `from..to` is drawn.
    fn drawn(b: &Bitmap, from: i32, to: i32) -> bool {
        (0..b.height).any(|y| {
            (from..to).any(|x| b.pixels[((y * b.width + x) * 4 + 3) as usize] > NEARLY_CLEAR[3])
        })
    }

    #[test]
    fn long_text_stays_in_its_width() {
        let mut r = Renderer::new().expect("renderer");
        let bar = Block::Bar {
            value: 1.0,
            color: Color::Up,
            width: None,
            per_second: 0.0,
        };
        let model = blocks_model(vec![text(&"Wm".repeat(30), Some(90), false), bar]);
        let pal = theme::palette(true, [0, 120, 212, 255]);
        for scale in [1.0_f32, 2.0] {
            let m = metrics(48.0, scale);
            let l = layout(&model, &RotationState::default(), &m, &r);
            let b = r
                .render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
                .expect("render");
            assert!(drawn(&b, px(74.0, scale), px(94.0, scale)), "scale {scale}");
            assert!(
                !drawn(&b, px(94.0, scale), px(98.0, scale)),
                "scale {scale}"
            );
            assert!(
                drawn(&b, px(98.0, scale), px(130.0, scale)),
                "scale {scale}"
            );
        }
    }

    #[test]
    fn a_line_goes_from_its_lowest_to_its_highest_value() {
        let line = |v: &[f64]| spark_line(v, (None, None), None, (30.0, 10.0));
        assert_eq!(
            line(&[1.0, 3.0, 2.0]),
            [(0.0, 10.0), (15.0, 0.0), (30.0, 5.0)]
        );
        assert_eq!(line(&[2.0, 2.0]), [(0.0, 5.0), (30.0, 5.0)]);
    }

    #[test]
    fn a_line_with_a_fixed_scale_shows_a_low_value_low() {
        let unit = (Some(0.0), Some(1.0));
        let line = |v: &[f64]| spark_line(v, unit, None, (30.0, 10.0));
        let ys = |v: &[f64]| line(v).into_iter().map(|p| p.1).collect::<Vec<_>>();
        assert_eq!(ys(&[0.0, 0.25, 1.0]), [10.0, 7.5, 0.0]);
        // Nothing to do all the time is at the bottom, and outside the scale
        // is at its edge.
        assert_eq!(ys(&[0.0, 0.0]), [10.0, 10.0]);
        assert_eq!(ys(&[-1.0, 2.0]), [10.0, 0.0]);
        let from = |min, max| spark_line(&[4.0, 4.0], (min, max), None, (30.0, 10.0))[0].1;
        assert_eq!(from(Some(4.0), None), 10.0);
        assert_eq!(from(None, Some(4.0)), 0.0);
    }

    #[test]
    fn a_line_that_is_not_full_yet_starts_further_to_the_right() {
        let line = spark_line(&[0.0, 1.0], (None, None), Some(4), (30.0, 10.0));
        assert_eq!(line, [(20.0, 10.0), (30.0, 0.0)]);
    }

    #[test]
    fn a_wide_line_is_drawn_over_its_width() {
        let mut r = Renderer::new().expect("renderer");
        let model = blocks_model(vec![Block::Spark {
            values: vec![0.0, 1.0],
            color: Color::Up,
            width: Some(60),
            min: Some(0.0),
            max: Some(1.0),
            points: None,
        }]);
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let m = metrics(48.0, 2.0);
        let l = layout(&model, &RotationState::default(), &m, &r);
        let b = r
            .render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
            .expect("render");
        assert_eq!(b.width, px(68.0, 2.0));
        assert!(drawn(&b, px(4.0, 2.0), px(8.0, 2.0)));
        assert!(drawn(&b, px(60.0, 2.0), px(64.0, 2.0)));
        assert!(!drawn(&b, px(65.0, 2.0), px(68.0, 2.0)));
    }

    #[test]
    fn player_icons_keep_space_around_them() {
        let mut r = Renderer::new().expect("renderer");
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let m = metrics(48.0, 2.0);
        for name in ["play", "pause", "next", "previous"] {
            let model = blocks_model(vec![Block::Icon {
                name: Some(name.into()),
                src: None,
                tint: false,
                color: Color::Default,
                action: None,
                label: None,
                disabled: false,
            }]);
            let l = layout(&model, &RotationState::default(), &m, &r);
            let b = r
                .render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
                .expect("render");
            // As wide as any other icon: its box is from 8 to 40 pixels.
            assert_eq!(b.width, 48, "{name}");
            assert!(drawn(&b, 20, 28), "{name}");
            assert!(!drawn(&b, 8, 11), "{name}");
            assert!(!drawn(&b, 37, 40), "{name}");
        }
    }

    /// Renders a strip `height` DIPs high with one image block.
    fn image_strip(r: &mut Renderer, src: Option<&str>, height: f32) -> Bitmap {
        let model = blocks_model(vec![Block::Image {
            src: src.map(String::from),
            action: None,
            label: None,
            disabled: false,
        }]);
        let m = metrics(height, 1.0);
        let l = layout(&model, &RotationState::default(), &m, r);
        let pal = theme::palette(true, [0, 120, 212, 255]);
        r.render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
            .expect("render")
    }

    #[test]
    fn an_image_without_a_cover_is_the_music_icon() {
        let mut r = Renderer::new().expect("renderer");
        let none = image_strip(&mut r, None, 48.0);
        assert_eq!(none.width, 40);
        assert!(drawn(&none, 12, 28));
        assert_eq!(none, image_strip(&mut r, Some("unknown"), 48.0));
    }

    fn orange_png() -> Vec<u8> {
        let mut png = Vec::new();
        let mut enc = png::Encoder::new(&mut png, 100, 100);
        enc.set_color(png::ColorType::Rgb);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[200, 40, 10].repeat(100 * 100))
            .unwrap();
        w.finish().unwrap();
        png
    }

    #[test]
    fn a_cover_has_rounded_corners() {
        let (tx, done) = std::sync::mpsc::channel();
        let covers = Covers::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        let mut r = Renderer::with_icon_notify(Arc::new(|| {}), covers.clone()).expect("renderer");
        covers.put("c", orange_png());
        for (height, top, side) in [(48.0, 8, 32), (32.0, 4, 24)] {
            image_strip(&mut r, Some("c"), height);
            done.recv_timeout(Duration::from_secs(10)).expect("a cover");
            assert!(r.poll_icons());
            let b = image_strip(&mut r, Some("c"), height);
            let at = |x: i32, y: i32| &b.pixels[((y * b.width + x) * 4) as usize..][..4];
            let left = 4 + (32 - side) / 2;
            let (right, bottom) = (left + side - 1, top + side - 1);
            for (x, y) in [(left, top), (right, top), (left, bottom), (right, bottom)] {
                assert_eq!(at(x, y)[3], NEARLY_CLEAR[3], "{height}: {x},{y}");
            }
            assert_eq!(at(20, height as i32 / 2), [10, 40, 200, 255]);
            // As high as it should be, and no higher.
            for y in [top, bottom] {
                assert_eq!(at(20, y), [10, 40, 200, 255], "{height}: {y}");
            }
            for y in [top - 1, bottom + 1] {
                assert_eq!(at(20, y)[3], NEARLY_CLEAR[3], "{height}: {y}");
            }
        }
    }

    /// Thin letters, then wide ones, so its start and end look different.
    fn thin_then_wide() -> String {
        "i".repeat(40) + &"W".repeat(10)
    }

    /// `model` at rest, and at the end of the slide of `thin_then_wide` in
    /// `room` DIPs.
    fn at_rest_and_slid(r: &mut Renderer, model: &StripModel, room: f32) -> (Bitmap, Bitmap) {
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let (m, rot) = (metrics(48.0, 1.0), RotationState::default());
        let l = layout(model, &rot, &m, r);
        let mut motion = Motion::new(true);
        let t = Instant::now();
        motion.observe(model, &rot, t);
        let over = r.text_width(&thin_then_wide(), TextSize::Normal) - room;
        let end = t + slide_total(over) - Duration::from_millis(500);
        let mut at = |now| {
            let moment = Moment::new(model, &motion, now);
            assert_eq!(moment.slide("s1", over), (now != t).then_some(1.0));
            r.render(&l, model, &m, &pal, Pointer::default(), &moment)
                .expect("render")
        };
        (at(t), at(end))
    }

    #[test]
    fn a_slid_text_shows_its_end() {
        let mut r = Renderer::new().expect("renderer");
        let model = blocks_model(vec![text(&thin_then_wide(), Some(60), true)]);
        let (rest, slid) = at_rest_and_slid(&mut r, &model, 60.0);
        assert_eq!((rest.width, slid.width), (68, 68));
        assert_ne!(rest, slid);
        assert!(drawn(&slid, 4, 64));
        assert!(!drawn(&slid, 0, 4) && !drawn(&slid, 64, 68));
    }

    #[test]
    fn a_capped_slot_still_slides_to_the_end() {
        let mut r = Renderer::new().expect("renderer");
        let mut model = blocks_model(vec![text(&thin_then_wide(), Some(90), true)]);
        if let SlotKind::Single { max_width, .. } = &mut model.slots[0].kind {
            *max_width = Some(48);
        }
        let (_, slid) = at_rest_and_slid(&mut r, &model, 40.0);
        assert_eq!(slid.width, 48);
        assert!(drawn(&slid, 41, 44));
        assert!(!drawn(&slid, 44, 48));
    }

    #[test]
    fn render_smoke_nonempty_pixels() {
        let mut r = Renderer::new().expect("renderer");
        let model = text_model("BTC $67,120");
        let pal = theme::palette(true, [0, 120, 212, 255]);
        for scale in [1.0_f32, 1.5] {
            let m = Metrics {
                vertical: false,
                height_dip: 48.0,
                scale,
                available_dip: 500.0,
                dots: true,
            };
            let l = layout(&model, &RotationState::default(), &m, &r);
            let b = r
                .render(&l, &model, &m, &pal, over("s1"), &still(&model))
                .expect("render");
            assert_eq!(b.height, px(48.0, scale));
            assert_eq!(b.width, px(l.width_dip, scale));
            assert_eq!(b.pixels.len(), (b.width * b.height * 4) as usize);
            assert!(b.pixels.chunks(4).any(|p| p[3] > 0), "scale {scale}");
            // Premultiplied: no channel exceeds alpha.
            assert!(b
                .pixels
                .chunks(4)
                .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
        }
    }

    #[test]
    fn a_vertical_strip_is_as_wide_as_the_taskbar() {
        let mut r = Renderer::new().expect("renderer");
        let model = text_model("BTC $67,120");
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let m = Metrics {
            vertical: true,
            height_dip: 48.0,
            scale: 1.5,
            available_dip: 500.0,
            dots: true,
        };
        let l = layout(&model, &RotationState::default(), &m, &r);
        let b = r
            .render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
            .expect("render");
        assert_eq!((b.width, b.height), (72, px(l.width_dip, 1.5)));
        // The text is drawn, and stays inside the column's padding.
        let alpha = |x: i32, y: i32| b.pixels[((y * 72 + x) * 4 + 3) as usize];
        let drawn = |x: i32| (0..b.height).any(|y| alpha(x, y) > NEARLY_CLEAR[3]);
        assert!((10..60).any(drawn));
        assert!(!drawn(0) && !drawn(71));
    }

    #[test]
    fn a_vertical_strip_draws_every_slot_and_plus_n_in_its_own_place() {
        let mut r = Renderer::new().expect("renderer");
        let mut model = text_model("12:34");
        for id in ["s2", "s3", "s4"] {
            let mut slot = model.slots[0].clone();
            slot.id = id.into();
            model.slots.push(slot);
        }
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let m = Metrics {
            vertical: true,
            height_dip: 48.0,
            scale: 1.0,
            available_dip: 96.0,
            dots: true,
        };
        // Two slots of 24 and "+2" of 24, with gaps of 12.
        let l = layout(&model, &RotationState::default(), &m, &r);
        assert_eq!((l.items.len(), l.width_dip), (2, 96.0));
        let b = r
            .render(&l, &model, &m, &pal, Pointer::default(), &still(&model))
            .expect("render");
        let row = |y: usize| &b.pixels[y * 48 * 4..(y + 1) * 48 * 4];
        let drawn = |from: usize, to: usize| {
            (from..to).any(|y| row(y).iter().any(|&p| p > NEARLY_CLEAR[3]))
        };
        assert!(drawn(0, 24) && drawn(36, 60) && drawn(72, 96));
        assert!(!drawn(24, 36) && !drawn(60, 72));
    }

    /// `text` in two frames, and a group of two such widgets with one frame.
    fn rotating_models() -> [StripModel; 2] {
        let mut frames = text_model("12:34");
        let SlotKind::Single {
            state,
            widget_dir,
            instance_id,
            ..
        } = &mut frames.slots[0].kind
        else {
            unreachable!()
        };
        let member = Member {
            instance_id: instance_id.clone(),
            widget_dir: Arc::clone(widget_dir),
            state: state.clone(),
        };
        let SlotState::Ok(o) = state else {
            unreachable!()
        };
        o.frames.push(o.frames[0].clone());
        let mut group = frames.clone();
        let other = Member {
            instance_id: "s2".into(),
            ..member.clone()
        };
        group.slots[0].kind = SlotKind::Group {
            interval: 5,
            members: vec![member, other],
        };
        [frames, group]
    }

    /// The first and last of `0..n` with something drawn.
    fn extent(n: i32, drawn: impl Fn(i32) -> bool) -> (i32, i32) {
        let mut on = (0..n).filter(|&i| drawn(i));
        let first = on.next().expect("something drawn");
        (first, on.last().unwrap_or(first))
    }

    #[test]
    fn dots_are_drawn_only_when_they_are_on() {
        let mut r = Renderer::new().expect("renderer");
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let once = text_model("12:34");
        for model in rotating_models() {
            for (vertical, scale) in [(false, 1.0_f32), (false, 1.5), (true, 1.0), (true, 1.5)] {
                let mut draw = |model: &StripModel, dots| {
                    let m = Metrics {
                        vertical,
                        dots,
                        ..metrics(48.0, scale)
                    };
                    let l = layout(model, &RotationState::default(), &m, &r);
                    r.render(&l, model, &m, &pal, Pointer::default(), &still(model))
                        .expect("render")
                };
                let (with, without) = (draw(&model, true), draw(&model, false));
                let rows = |b: &Bitmap| {
                    extent(b.height, |y| {
                        let row = (y * b.width * 4) as usize..((y + 1) * b.width * 4) as usize;
                        b.pixels[row].iter().any(|&p| p > NEARLY_CLEAR[3])
                    })
                };
                // Without dots it is drawn as a widget that does not rotate:
                // the text in the same place, the middle.
                assert!(without == draw(&once, false), "{vertical} {scale}");
                let (top, bottom) = rows(&without);
                assert_eq!(rows(&with).0, top, "{vertical} {scale}");
                assert!(rows(&with).1 > bottom, "{vertical} {scale}");
                let room = if vertical { px(6.0, scale) } else { 0 };
                assert_eq!(with.height - without.height, room, "{vertical} {scale}");
            }
        }
    }

    #[test]
    fn the_flyout_draws_dots_only_when_they_are_on() {
        let mut r = Renderer::new().expect("renderer");
        let pal = theme::palette(true, [0, 120, 212, 255]);
        let once = text_model("12:34");
        for model in rotating_models() {
            let mut draw = |model: &StripModel, dots| {
                let ids = ["s1".to_string()];
                let mut row =
                    flyout_rows(model, &RotationState::default(), &ids, dots, &r).remove(0);
                (row.x_dip, row.width_dip) = (8.0, 144.0);
                r.render_flyout(
                    (160, 56),
                    1.0,
                    &[(row, 8.0)],
                    model,
                    &pal,
                    Pointer::default(),
                    &still(model),
                )
                .expect("render")
            };
            let without = draw(&model, false);
            assert!(draw(&model, true) != without);
            assert!(without == draw(&once, false));
        }
    }

    #[test]
    fn flyout_renders_rounded_panel_and_rows() {
        let mut r = Renderer::new().expect("renderer");
        let model = text_model("BTC $67,120");
        let mut row = crate::strip::layout::flyout_rows(
            &model,
            &RotationState::default(),
            &["s1".into()],
            true,
            &r,
        )
        .remove(0);
        row.x_dip = 8.0;
        row.width_dip = 144.0;
        for dark in [true, false] {
            let pal = theme::palette(dark, [0, 120, 212, 255]);
            let size = (px(160.0, 1.5), px(56.0, 1.5));
            let b = r
                .render_flyout(
                    size,
                    1.5,
                    &[(row.clone(), 8.0)],
                    &model,
                    &pal,
                    over("s1"),
                    &still(&model),
                )
                .expect("render");
            assert_eq!((b.width, b.height), size);
            let at = |x: i32, y: i32| &b.pixels[((y * b.width + x) * 4) as usize..][..4];
            // Opaque inside, see-through in the rounded corner.
            assert_eq!(at(b.width / 2, 2)[3], 255);
            assert_eq!(at(0, 0)[3], 0);
            // The row's text differs from the plain background.
            let bg = at(b.width - 3, b.height / 2).to_vec();
            assert!(b
                .pixels
                .chunks(4)
                .any(|p| p != bg.as_slice() && p[3] == 255));
        }
    }

    #[test]
    fn a_bar_keeps_the_color_that_the_widget_picks() {
        let pal = theme::palette(true, [0x4C, 0xC2, 0xFF, 0xFF]);
        assert_eq!(bar_color(&Color::Default, &pal), pal.accent);
        assert_eq!(bar_color(&Color::Accent, &pal), pal.accent);
        assert_eq!(bar_color(&Color::Down, &pal), pal.down);
        assert_eq!(
            bar_color(&Color::Rgb(0, 0x78, 0xD4), &pal),
            [0, 0x78, 0xD4, 0xFF]
        );
    }

    #[test]
    fn empty_layout_renders_empty_bitmap() {
        let mut r = Renderer::new().expect("renderer");
        let m = Metrics {
            vertical: false,
            height_dip: 48.0,
            scale: 1.0,
            available_dip: 500.0,
            dots: true,
        };
        let pal = theme::palette(false, [0, 120, 212, 255]);
        let b = r
            .render(
                &StripLayout::default(),
                &StripModel::default(),
                &m,
                &pal,
                Pointer::default(),
                &still(&StripModel::default()),
            )
            .expect("render");
        assert_eq!(b.width, 0);
        assert!(b.pixels.is_empty());
    }

    #[test]
    fn measure_is_monotonic() {
        let r = Renderer::new().expect("renderer");
        let w1 = r.text_width("W", TextSize::Normal);
        let w2 = r.text_width("WW", TextSize::Normal);
        assert!(w1 > 0.0);
        assert!(w2 > w1);
        assert!(r.text_width("WW", TextSize::Small) < w2);
    }

    #[test]
    fn output_for_finds_members_and_staleness() {
        let mut model = text_model("x");
        assert!(matches!(output_for(&model, "s1"), Some((_, false))));
        assert!(output_for(&model, "nope").is_none());
        if let SlotKind::Single { state, .. } = &mut model.slots[0].kind {
            let o = match state {
                SlotState::Ok(o) => o.clone(),
                _ => unreachable!(),
            };
            *state = SlotState::Stale(o);
        }
        assert!(matches!(output_for(&model, "s1"), Some((_, true))));
    }
}
