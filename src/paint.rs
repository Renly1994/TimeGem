use crate::skin::Batch;
use std::{cell::RefCell, io::Cursor, ptr::{null, null_mut}};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, POINT, SIZE},
        Graphics::{Gdi::*, GdiPlus as gp},
        UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA},
    },
};

const PARGB: i32 = 0x000e200b;

pub struct Engine(usize);
impl Engine {
    pub fn new() -> Option<Self> {
        let mut id = 0;
        let config =
            gp::GdiplusStartupInput { GdiplusVersion: 1, SuppressExternalCodecs: 1, ..Default::default() };
        unsafe { (gp::GdiplusStartup(&mut id, &config, null_mut()) == 0).then(|| Self(id)) }
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { gp::GdiplusShutdown(self.0) }
    }
}

#[derive(Default)]
pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    data: *mut u8,
    pub w: i32,
    pub h: i32,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                SelectObject(self.dc, self.previous);
                DeleteObject(self.bitmap);
                DeleteDC(self.dc);
            }
        }
    }
}

impl Canvas {
    fn create(w: i32, h: i32) -> Option<Self> {
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as _,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut data = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut data, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bitmap);
            Some(Self { dc, bitmap, previous, data: data.cast(), w, h })
        }
    }
    fn resize(&mut self, w: i32, h: i32) -> bool {
        if (self.w, self.h) != (w, h) {
            match Self::create(w, h) {
                Some(c) => *self = c,
                None => return false,
            }
        }
        !self.data.is_null()
    }
    pub fn paint(&mut self, w: i32, h: i32, origin: (f32, f32), scale: f32, draw: impl FnOnce(&Painter)) {
        if !self.resize(w, h) {
            return;
        }
        unsafe {
            std::ptr::write_bytes(self.data, 0, w as usize * h as usize * 4);
        }
        self.over(origin, scale, draw);
    }
    pub fn over(&mut self, origin: (f32, f32), scale: f32, draw: impl FnOnce(&Painter)) {
        let (w, h) = (self.w, self.h);
        if self.data.is_null() {
            return;
        }
        unsafe {
            let mut surface = null_mut();
            if gp::GdipCreateBitmapFromScan0(w, h, w * 4, PARGB, self.data, &mut surface) != 0 {
                return;
            }
            let mut ctx = null_mut();
            if gp::GdipGetImageGraphicsContext(surface.cast(), &mut ctx) == 0 {
                gp::GdipSetSmoothingMode(ctx, gp::SmoothingModeAntiAlias);
                gp::GdipSetPixelOffsetMode(ctx, gp::PixelOffsetModeHighQuality);
                gp::GdipSetTextRenderingHint(ctx, gp::TextRenderingHintAntiAliasGridFit);
                gp::GdipSetInterpolationMode(ctx, gp::InterpolationModeHighQualityBicubic);
                gp::GdipSetCompositingQuality(ctx, gp::CompositingQualityHighSpeed);
                gp::GdipTranslateWorldTransform(ctx, origin.0, origin.1, gp::MatrixOrderPrepend);
                gp::GdipScaleWorldTransform(ctx, scale, scale, gp::MatrixOrderPrepend);
                draw(&Painter(ctx, null()));
                gp::GdipDeleteGraphics(ctx);
            }
            gp::GdipDisposeImage(surface.cast());
        }
    }
    pub fn pixels(&self) -> &[u8] {
        if self.data.is_null() {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(self.data, (self.w * self.h * 4) as usize) }
    }
    #[cfg(test)]
    pub fn bmp(&self, path: &str) {
        let data = unsafe { std::slice::from_raw_parts(self.data, (self.w * self.h * 4) as usize) };
        std::fs::write(path, bmp(self.w, self.h, data)).unwrap();
    }
    pub fn show(&self, hwnd: HWND, x: i32, y: i32, alpha: u8) {
        if self.dc.is_null() {
            return;
        }
        let size = SIZE { cx: self.w, cy: self.h };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as _,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as _,
        };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                null_mut(),
                &POINT { x, y },
                &size,
                self.dc,
                &POINT::default(),
                0,
                &blend,
                ULW_ALPHA,
            );
        }
    }
}

pub fn faded(rgb: u32, a: f32) -> u32 {
    (rgb & 0xffffff) | ((a.clamp(0., 1.) * 255.) as u32) << 24
}

// 默认画到 GDI+ 画布；指定了图形列表时，改为收集起来交给显卡。
pub struct Painter(*mut gp::GpGraphics, *const RefCell<Batch>);
impl Painter {
    pub fn on(batch: &RefCell<Batch>) -> Self {
        Self(null_mut(), batch)
    }
    // 只在绘制闭包内使用，图形列表的寿命总是更长。
    fn batch(&self) -> Option<std::cell::RefMut<'_, Batch>> {
        unsafe { self.1.as_ref() }.map(|b| b.borrow_mut())
    }
    // 只有显卡版本使用；GDI+ 版本由 Sigil 直接写像素。
    pub fn sigil(&self, r: f32, spin: [f32; 3], gain: f32) {
        if let Some(mut b) = self.batch() {
            b.sigil(r, spin, gain);
        }
    }
    fn pen(&self, col: u32, width: f32, draw: impl FnOnce(*mut gp::GpPen)) {
        unsafe {
            let mut pen = null_mut();
            if gp::GdipCreatePen1(col, width, gp::UnitPixel, &mut pen) != 0 {
                return;
            }
            gp::GdipSetPenStartCap(pen, gp::LineCapRound);
            gp::GdipSetPenEndCap(pen, gp::LineCapRound);
            draw(pen);
            gp::GdipDeletePen(pen);
        }
    }
    fn solid(&self, col: u32, draw: impl FnOnce(*mut gp::GpBrush)) {
        unsafe {
            let mut b = null_mut();
            if gp::GdipCreateSolidFill(col, &mut b) != 0 {
                return;
            }
            draw(b.cast());
            gp::GdipDeleteBrush(b.cast());
        }
    }
    pub fn line(&self, x: f32, y: f32, u: f32, v: f32, width: f32, col: u32) {
        if let Some(mut b) = self.batch() {
            return b.line(x, y, u, v, width, col);
        }
        self.pen(col, width, |p| unsafe {
            gp::GdipDrawLine(self.0, p, x, y, u, v);
        });
    }
    pub fn ring(&self, x: f32, y: f32, r: f32, width: f32, col: u32) {
        if let Some(mut b) = self.batch() {
            return b.round(x - r, y - r, 2. * r, 2. * r, r, width, col);
        }
        self.pen(col, width, |p| unsafe {
            gp::GdipDrawEllipse(self.0, p, x - r, y - r, 2. * r, 2. * r);
        });
    }
    pub fn dot(&self, x: f32, y: f32, r: f32, col: u32) {
        if let Some(mut b) = self.batch() {
            return b.round(x - r, y - r, 2. * r, 2. * r, r, 0., col);
        }
        self.solid(col, |b| unsafe {
            gp::GdipFillEllipse(self.0, b, x - r, y - r, 2. * r, 2. * r);
        });
    }
    pub fn glow(&self, x: f32, y: f32, r: f32, col: u32) {
        if r < 0.1 || col >> 24 == 0 {
            return;
        }
        if let Some(mut b) = self.batch() {
            return b.glow(x, y, r, col);
        }
        unsafe {
            let mut path = null_mut();
            gp::GdipCreatePath(gp::FillModeAlternate, &mut path);
            gp::GdipAddPathEllipse(path, x - r, y - r, 2. * r, 2. * r);
            let mut brush = null_mut();
            if gp::GdipCreatePathGradientFromPath(path, &mut brush) == 0 {
                gp::GdipSetPathGradientCenterPoint(brush, &gp::PointF { X: x, Y: y });
                gp::GdipSetPathGradientCenterColor(brush, col);
                gp::GdipSetPathGradientSurroundColorsWithCount(brush, &(col & 0xffffff), &mut 1);
                gp::GdipFillPath(self.0, brush.cast(), path);
                gp::GdipDeleteBrush(brush.cast());
            }
            gp::GdipDeletePath(path);
        }
    }
    unsafe fn round_path(path: *mut gp::GpPath, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let d = (r * 2.).min(w).min(h).max(0.1);
        gp::GdipStartPathFigure(path);
        for (x, y, start) in [(x, y, 180.), (x + w - d, y, 270.), (x + w - d, y + h - d, 0.), (x, y + h - d, 90.)] {
            gp::GdipAddPathArc(path, x, y, d, d, start, 90.);
        }
        gp::GdipClosePathFigure(path);
    }
    pub fn round_rect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, col: u32) {
        if let Some(mut b) = self.batch() {
            return b.round(x, y, w, h, r, width, col);
        }
        unsafe {
            let mut path = null_mut();
            gp::GdipCreatePath(gp::FillModeAlternate, &mut path);
            Self::round_path(path, x, y, w, h, r);
            self.pen(col, width, |pen| {
                gp::GdipDrawPath(self.0, pen, path);
            });
            gp::GdipDeletePath(path);
        }
    }
    // 以 (x, y) 为原点旋转并缩放后绘制。
    pub fn turned(&self, x: f32, y: f32, degrees: f32, sx: f32, sy: f32, draw: impl FnOnce(&Painter)) {
        if !self.1.is_null() {
            let old = self.batch().map(|mut b| b.turn(x, y, degrees, sx, sy));
            draw(self);
            if let (Some(mut b), Some(old)) = (self.batch(), old) {
                b.restore(old);
            }
            return;
        }
        unsafe {
            let mut state = 0;
            gp::GdipSaveGraphics(self.0, &mut state);
            gp::GdipTranslateWorldTransform(self.0, x, y, gp::MatrixOrderPrepend);
            gp::GdipRotateWorldTransform(self.0, degrees, gp::MatrixOrderPrepend);
            gp::GdipScaleWorldTransform(self.0, sx.max(0.01), sy.max(0.01), gp::MatrixOrderPrepend);
            draw(self);
            gp::GdipRestoreGraphics(self.0, state);
        }
    }
    pub fn fill_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, col: u32) {
        if let Some(mut b) = self.batch() {
            return b.round(x, y, w, h, r, 0., col);
        }
        unsafe {
            let mut path = null_mut();
            gp::GdipCreatePath(gp::FillModeAlternate, &mut path);
            Self::round_path(path, x, y, w, h, r);
            self.solid(col, |b| {
                gp::GdipFillPath(self.0, b, path);
            });
            gp::GdipDeletePath(path);
        }
    }
    // 面板底：柔和投影、近黑的底色和一道发丝边。
    pub fn plate(&self, x: f32, y: f32, w: f32, h: f32, r: f32, a: f32) {
        for k in (1..=14).rev() {
            let g = k as f32 * 1.15;
            self.fill_round(x - g, y - g + 3., w + 2. * g, h + 2. * g, r + g, faded(0, a * 0.004 * (16 - k) as f32 * 0.5));
        }
        self.fill_round(x, y, w, h, r, faded(0x0b0f0d, a * 0.985));
        self.round_rect(x + 0.5, y + 0.5, w - 1., h - 1., r, 1., faded(0xd8ffe4, a * 0.11));
    }
    // 不透明的 BGRA 图片，缩放到指定矩形。
    pub fn picture(&self, data: &[u8], w: u32, h: u32, x: f32, y: f32, tw: f32, th: f32) {
        if data.len() < (w * h * 4) as usize {
            return;
        }
        unsafe {
            let mut image = null_mut();
            if gp::GdipCreateBitmapFromScan0(w as i32, h as i32, w as i32 * 4, PARGB, data.as_ptr(), &mut image) == 0 {
                gp::GdipDrawImageRect(self.0, image.cast(), x, y, tw, th);
                gp::GdipDisposeImage(image.cast());
            }
        }
    }
    pub fn polygon(&self, points: &[(f32, f32)], col: u32) {
        let pts: Vec<_> = points.iter().map(|&(x, y)| gp::PointF { X: x, Y: y }).collect();
        self.solid(col, |b| unsafe {
            gp::GdipFillPolygon(self.0, b, pts.as_ptr(), pts.len() as _, gp::FillModeAlternate);
        });
    }
    pub fn text(&self, s: &str, x: f32, y: f32, px: f32, color: u32, bold: bool) {
        if let Some(mut b) = self.batch() {
            return b.text(s, x, y, px, color, bold);
        }
        self.write(s, (x - 240., y, 480.), px, color, bold, 1);
    }
    pub fn left(&self, s: &str, x: f32, y: f32, w: f32, px: f32, color: u32, bold: bool) {
        self.write(s, (x, y, w), px, color, bold, 0);
    }
    pub fn right(&self, s: &str, x: f32, y: f32, w: f32, px: f32, color: u32) {
        self.write(s, (x - w, y, w), px, color, false, 2);
    }
    // area 为 (左, 竖直中心, 宽)，放不下时中间省略，便于显示路径。
    fn write(&self, s: &str, area: (f32, f32, f32), px: f32, color: u32, bold: bool, align: i32) {
        let name = if s.is_ascii() { w!("Segoe UI") } else { w!("Microsoft YaHei UI") };
        if color >> 24 == 0 || px < 1. {
            return;
        }
        unsafe {
            let mut fam = null_mut();
            if gp::GdipCreateFontFamilyFromName(name, null_mut(), &mut fam) != 0
                && gp::GdipGetGenericFontFamilySansSerif(&mut fam) != 0
            {
                return;
            }
            let mut font = null_mut();
            let style = if bold { gp::FontStyleBold } else { gp::FontStyleRegular };
            gp::GdipCreateFont(fam, px, style, gp::UnitPixel, &mut font);
            let mut fmt = null_mut();
            gp::GdipCreateStringFormat(gp::StringFormatFlagsNoWrap | gp::StringFormatFlagsNoClip, 0, &mut fmt);
            gp::GdipSetStringFormatAlign(fmt, align);
            gp::GdipSetStringFormatTrimming(fmt, gp::StringTrimmingEllipsisPath);
            gp::GdipSetStringFormatLineAlign(fmt, gp::StringAlignmentCenter);
            let rect = gp::RectF { X: area.0, Y: area.1 - 40., Width: area.2, Height: 80. };
            let chars: Vec<_> = s.encode_utf16().collect();
            self.solid(color, |b| {
                gp::GdipDrawString(self.0, chars.as_ptr(), chars.len() as _, font, &rect, fmt, b);
            });
            gp::GdipDeleteStringFormat(fmt);
            gp::GdipDeleteFont(font);
            gp::GdipDeleteFontFamily(fam);
        }
    }
}

// 光线追踪渲染的碎片，一圈 96 帧，按需解码。
static SHARD: &[u8] = include_bytes!("../assets/shard.bin");
pub const TURN: usize = 96;
fn word(i: usize) -> usize {
    u32::from_le_bytes(SHARD[i * 4..i * 4 + 4].try_into().unwrap()) as usize
}
fn shard(index: usize) -> &'static [u8] {
    let start = (TURN + 1) * 4 + (0..index).map(|i| word(i + 1)).sum::<usize>();
    &SHARD[start..start + word(index + 1)]
}

#[derive(Default)]
pub struct Jewel {
    key: Option<(usize, bool)>,
    pixels: Vec<u8>,
    edge: i32,
}

impl Jewel {
    // 某一角度点亮时的预乘 BGRA 图片，交给显卡保存。
    pub fn pixels(index: usize) -> Option<(u32, Vec<u8>)> {
        let mut j = Self::default();
        j.load(index % TURN, true)?;
        Some((j.edge as u32, j.pixels))
    }
    pub fn edge() -> u32 {
        Self::pixels(0).map_or(1, |p| p.0)
    }
    fn load(&mut self, index: usize, lit: bool) -> Option<()> {
        let mut d = image_webp::WebPDecoder::new(Cursor::new(shard(index))).ok()?;
        let (w, h) = d.dimensions();
        if !d.has_alpha() || w != h {
            return None;
        }
        self.pixels.resize(d.output_buffer_size()?, 0);
        d.read_image(&mut self.pixels).ok()?;
        // GDI+ 的图层窗口使用预乘透明度的 BGRA 数据。未录制时宝石熄灭，只剩冷灰的晶体。
        for p in self.pixels.chunks_exact_mut(4) {
            let a = p[3] as u16;
            if !lit {
                let l = (p[0] as u16 * 2 + p[1] as u16 * 5 + p[2] as u16) / 8;
                p[0] = (l * 50 / 100) as u8;
                p[1] = (l * 66 / 100) as u8;
                p[2] = (l * 60 / 100) as u8;
            }
            p.swap(0, 2);
            for v in &mut p[..3] {
                *v = ((*v as u16 * a + 127) / 255) as u8;
            }
        }
        self.key = Some((index, lit));
        self.edge = w as i32;
        Some(())
    }
    // 以 (x, y) 为中心，半径 r 为整张图的一半。
    pub fn draw(&mut self, p: &Painter, index: usize, lit: bool, x: f32, y: f32, r: f32) {
        let index = index % TURN;
        if let Some(mut b) = p.batch() {
            return b.gem(index, lit, x, y, r);
        }
        if self.key != Some((index, lit)) && self.load(index, lit).is_none() {
            return;
        }
        unsafe {
            let mut image = null_mut();
            let e = self.edge;
            if gp::GdipCreateBitmapFromScan0(e, e, e * 4, PARGB, self.pixels.as_ptr(), &mut image) == 0 {
                gp::GdipDrawImageRect(p.0, image.cast(), x - r, y - r, r * 2., r * 2.);
                gp::GdipDisposeImage(image.cast());
            }
        }
    }
}

// 只接受共用感谢墙生成器输出的静态、不透明 WebP。
pub struct WallImage {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}
impl WallImage {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut d = image_webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
        let (width, height) = d.dimensions();
        if width != 1400 || !(606..=8000000 / width).contains(&height) || d.has_alpha() || d.is_animated() {
            return None;
        }
        d.set_memory_limit(32 << 20);
        let mut rgb = vec![0; d.output_buffer_size()?];
        d.read_image(&mut rgb).ok()?;
        let pixels = rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        Some(Self { width, height, pixels })
    }
    pub fn height(&self, width: f32) -> f32 {
        self.height as f32 * width / self.width as f32
    }
    pub fn draw(&self, p: &Painter, x: f32, y: f32, w: f32, h: f32, scroll: f32) {
        let scale = w / self.width as f32;
        let rows = ((h / scale).round() as u32).min(self.height);
        let top = ((scroll / scale).round() as u32).min(self.height - rows);
        let stride = self.width * 4;
        let pixels = &self.pixels[(top * stride) as usize..];
        unsafe {
            let mut image = null_mut();
            if gp::GdipCreateBitmapFromScan0(self.width as i32, rows as i32, stride as i32, PARGB, pixels.as_ptr(), &mut image) == 0 {
                gp::GdipDrawImageRect(p.0, image.cast(), x, y, w, rows as f32 * scale);
                gp::GdipDisposeImage(image.cast());
            }
        }
    }
}

// 收款码图片，第一次显示时才解码。
#[derive(Default)]
pub struct Code {
    edge: i32,
    pixels: Vec<u8>,
}
impl Code {
    pub fn draw(&mut self, p: &Painter, webp: &[u8], x: f32, y: f32, side: f32) {
        if self.edge == 0 {
            let (w, rgb) = crate::stage::decode_rgb(webp);
            self.pixels = rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
            self.edge = w as i32;
        }
        unsafe {
            let mut image = null_mut();
            let e = self.edge;
            if gp::GdipCreateBitmapFromScan0(e, e, e * 4, PARGB, self.pixels.as_ptr(), &mut image) == 0 {
                gp::GdipDrawImageRect(p.0, image.cast(), x, y, side, side);
                gp::GdipDisposeImage(image.cast());
            }
        }
    }
}

// 时间法阵的三层光线。素材只存强度，绘制时旋转、着色并叠加到画布上。
#[derive(Default)]
pub struct Sigil {
    layers: Vec<Vec<u8>>,
    edge: usize,
}
impl Sigil {
    // 三层光的强度图与边长。
    pub fn maps() -> (u32, Vec<Vec<u8>>) {
        let mut s = Self::default();
        s.load();
        (s.edge as u32, s.layers)
    }
    fn load(&mut self) {
        self.layers = crate::stage::LIGHTS
            .iter()
            .map(|l| {
                let (w, data) = crate::stage::decode_light(l);
                // 小尺寸绘制用不到原始精度，缩小一半可避免闪烁。
                let (w, n) = (w as usize, w as usize / 2);
                self.edge = n;
                (0..n * n)
                    .map(|i| {
                        let (x, y) = (i % n * 2, i / n * 2);
                        let at = |x: usize, y: usize| data[y * w + x] as u32;
                        ((at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1)) / 4) as u8
                    })
                    .collect()
            })
            .collect();
    }
    // 圆心与半径均为画布像素；clip 为允许绘制的矩形，corner 为其上方两角的圆角半径。
    pub fn draw(&mut self, c: &mut Canvas, at: (f32, f32), r: f32, spin: [f32; 3], gain: f32, clip: [i32; 4], corner: f32) {
        if c.data.is_null() || r < 2. || gain < 0.01 {
            return;
        }
        if self.layers.is_empty() {
            self.load();
        }
        let n = self.edge as f32;
        let k = n / (2. * r);
        let turn = spin.map(|a| (a.cos() * k, a.sin() * k));
        let x0 = ((at.0 - r) as i32).max(clip[0]).max(0);
        let x1 = ((at.0 + r) as i32 + 1).min(clip[2]).min(c.w);
        let y0 = ((at.1 - r) as i32).max(clip[1]).max(0);
        let y1 = ((at.1 + r) as i32 + 1).min(clip[3]).min(c.h);
        let pixels = unsafe { std::slice::from_raw_parts_mut(c.data, c.w as usize * c.h as usize * 4) };
        for y in y0..y1 {
            let dy = y as f32 + 0.5 - at.1;
            for x in x0..x1 {
                let dx = x as f32 + 0.5 - at.0;
                if dx * dx + dy * dy > r * r {
                    continue;
                }
                // 面板上方两角是圆的，光不能溢出去。
                let (ex, ey) = ((x - clip[0]).min(clip[2] - 1 - x) as f32, (y - clip[1]) as f32);
                if ex < corner && ey < corner && (corner - ex).hypot(corner - ey) > corner {
                    continue;
                }
                let mut v = 0.;
                for (layer, (co, si)) in self.layers.iter().zip(turn) {
                    let u = dx * co - dy * si + n * 0.5 - 0.5;
                    let w = dx * si + dy * co + n * 0.5 - 0.5;
                    if u < 0. || w < 0. || u >= n - 1. || w >= n - 1. {
                        continue;
                    }
                    let (iu, iw) = (u as usize, w as usize);
                    let (fu, fw) = (u - iu as f32, w - iw as f32);
                    let i = iw * self.edge + iu;
                    let top = layer[i] as f32 * (1. - fu) + layer[i + 1] as f32 * fu;
                    let low = layer[i + self.edge] as f32 * (1. - fu) + layer[i + self.edge + 1] as f32 * fu;
                    v += top * (1. - fw) + low * fw;
                }
                v = v / 255. * gain;
                if v < 0.004 {
                    continue;
                }
                let hot = (v - 0.42).max(0.);
                let rgb = [v * 0.26 + hot * 0.9, v * 0.95 + hot * 0.7, v * 0.09 + hot * 1.3];
                let px = &mut pixels[(y as usize * c.w as usize + x as usize) * 4..][..4];
                // 光以“滤色”方式叠加：越亮的地方越不透明。
                let mut a = px[3] as f32;
                for (p, e) in px.iter_mut().zip(rgb) {
                    let e = e.min(1.);
                    let s = *p as f32;
                    let n = s + (255. - s) * e;
                    *p = n as u8;
                    a = a.max(n);
                }
                px[3] = a as u8;
            }
        }
    }
}

#[cfg(test)]
pub fn bmp(w: i32, h: i32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    for v in [54 + data.len() as u32, 0, 54, 40, w as u32, (-h) as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    for v in [0u32, 0, 2835, 2835, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(data);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_shards_include_visible_and_transparent_pixels() {
        let mut jewel = super::Jewel::default();
        for index in 0..super::TURN {
            assert!(jewel.load(index, true).is_some());
            let solid = jewel.pixels.chunks_exact(4).filter(|p| p[3] == 255).count();
            assert!(solid > 7000, "第 {index} 帧残缺：{solid}");
            assert_eq!(jewel.pixels[3], 0);
        }
    }
}
