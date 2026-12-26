//! 候选窗绘制后端：Direct2D + DirectWrite 渲染到 32 位 DIB，失败回退 GDI。
//!
//! - **D2D 路径**：`ID2D1DCRenderTarget::BindDC` 绑定内存 DC（`CreateDIBSection` 32bpp 顶向下
//!   BGRA，预乘 alpha），DIP 与像素 1:1（`dpiX/dpiY=96`，缩放已在 `layout` 里按 `dpi/96`
//!   乘好）；背景纵向渐变 + 实色矩形 + 翻页三角路径 + DirectWrite 文本（ASCII 用
//!   `Theme::font_en`、非 ASCII 用 `Theme::font_zh`，同一布局共享基线）。
//! - **GDI 回退**：初始 D2D 创建失败、设备丢失重建失败或绘制失败时启用；`GdiGradientFill`
//!   背景 + 矩形/多边形/`TextOutW`，最后把 DIB alpha 统一置 255（默认皮肤为全不透明直角窗）。
//! - **设备丢失**：`EndDraw` 返回 `D2DERR_RECREATE_TARGET` 时重建一次渲染目标并重画当前帧；
//!   再次失败则永久切到 GDI（不空白、不崩）。
//! - 仅在有内容变化时由上层（`CandidateWindow`）调用 `render_frame`。

use crate::layout::{Frame, Measurer, TextDraw, Triangle};
use crate::theme::{colorref, rgb, Theme};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use windows::core::{Result as WinResult, PCWSTR};
use windows::Win32::Foundation::{COLORREF, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush as GdiCreateBrush,
    DeleteDC, DeleteObject, FillRect, GdiGradientFill, GetStockObject, GetTextExtentPoint32W,
    GetTextMetricsW, IntersectClipRect, Polygon, RestoreDC, SaveDC, SelectObject, SetBkMode,
    SetTextColor, TextOutW, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_QUALITY, DIB_RGB_COLORS, FW_NORMAL, GRADIENT_FILL_RECT_V,
    GRADIENT_RECT, HBRUSH, HDC, HFONT, HGDIOBJ, NULL_PEN, OUT_DEFAULT_PRECIS, TEXTMETRICW,
    TRANSPARENT, TRIVERTEX,
};
use windows_numerics::Vector2;

/// 错误码：`D2DERR_RECREATE_TARGET`（设备丢失，需要重建渲染目标）。
const D2DERR_RECREATE_TARGET_CODE: i32 = 0x8899_000C_u32 as i32;

/// 候选窗角标（32×32 预乘 BGRA，由项目品牌标识派生）。
const BRAND_MARK_PREMUL: &[u8] = include_bytes!("../../../assets/brand/mark32_premul.bgra");

/// 把品牌角标以 source-over 合成到已绘制的 DIB 上（GDI/D2D 后端共用；约 16×16 像素/帧）。
fn blit_brand_mark(surface: &mut Surface, mark: &crate::layout::BrandMark) {
    const S: i32 = 32;
    if mark.size <= 0 || BRAND_MARK_PREMUL.len() < (S * S * 4) as usize {
        return;
    }
    let dw = surface.width;
    let dh = surface.height;
    let px = surface.pixels_mut();
    for dy in 0..mark.size {
        let y = mark.y + dy;
        if y < 0 || y >= dh {
            continue;
        }
        let sy0 = (dy * S) / mark.size;
        let sy1 = ((((dy + 1) * S) / mark.size).max(sy0 + 1)).min(S);
        for dx in 0..mark.size {
            let x = mark.x + dx;
            if x < 0 || x >= dw {
                continue;
            }
            let sx0 = (dx * S) / mark.size;
            let sx1 = ((((dx + 1) * S) / mark.size).max(sx0 + 1)).min(S);
            let (mut sb, mut sg, mut sr, mut sa) = (0u32, 0u32, 0u32, 0u32);
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let o = ((sy * S + sx) * 4) as usize;
                    sb += u32::from(BRAND_MARK_PREMUL[o]);
                    sg += u32::from(BRAND_MARK_PREMUL[o + 1]);
                    sr += u32::from(BRAND_MARK_PREMUL[o + 2]);
                    sa += u32::from(BRAND_MARK_PREMUL[o + 3]);
                }
            }
            let n = ((sx1 - sx0) * (sy1 - sy0)) as u32;
            let (sb, sg, sr, sa) = (sb / n, sg / n, sr / n, sa / n);
            if sa == 0 {
                continue;
            }
            let d = ((y * dw + x) * 4) as usize;
            let inv = 255 - sa;
            px[d] = (sb + (u32::from(px[d]) * inv + 127) / 255).min(255) as u8;
            px[d + 1] = (sg + (u32::from(px[d + 1]) * inv + 127) / 255).min(255) as u8;
            px[d + 2] = (sr + (u32::from(px[d + 2]) * inv + 127) / 255).min(255) as u8;
            px[d + 3] = 255;
        }
    }
}

/// 当前生效的绘制后端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Direct2D + DirectWrite。
    Direct2D,
    /// GDI 回退。
    Gdi,
}

impl Backend {
    pub fn label(self) -> &'static str {
        match self {
            Backend::Direct2D => "direct2d",
            Backend::Gdi => "gdi",
        }
    }
}

/// 32 位顶向下 DIB + 内存 DC（`UpdateLayeredWindow` 的源表面）。
struct Surface {
    hdc: HDC,
    bitmap: HGDIOBJ,
    old_bitmap: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Surface {
    fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.0.is_null() {
                return None;
            }
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // 顶向下
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..std::mem::zeroed()
            };
            let mut bits: *mut c_void = null_mut();
            let bitmap = match CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(b) => b,
                Err(_) => {
                    let _ = DeleteDC(hdc);
                    return None;
                }
            };
            let old_bitmap = SelectObject(hdc, HGDIOBJ(bitmap.0));
            if old_bitmap.0.is_null() || bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(hdc);
                return None;
            }
            Some(Self {
                hdc,
                bitmap: HGDIOBJ(bitmap.0),
                old_bitmap,
                bits: bits as *mut u8,
                width,
                height,
            })
        }
    }

    fn pixels(&self) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(
                self.bits,
                (self.width as usize) * (self.height as usize) * 4,
            )
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe {
            std::slice::from_raw_parts_mut(
                self.bits,
                (self.width as usize) * (self.height as usize) * 4,
            )
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.hdc, self.old_bitmap);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.hdc);
        }
    }
}

/// UTF-16 且以 NUL 结尾的字体族名。
fn wide_nul(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

/// DirectWrite 工厂 + 文本格式缓存（按像素字号惰性重建）。
struct DWriteCtx {
    factory: IDWriteFactory,
    zh_family: Vec<u16>,
    en_family: Vec<u16>,
    cache: Option<FormatCache>,
}

struct FormatCache {
    size_bits: u32,
    en: IDWriteTextFormat,
}

impl DWriteCtx {
    fn new(theme: &Theme) -> Option<Self> {
        let factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        Some(Self {
            factory,
            zh_family: wide_nul(&theme.font_zh),
            en_family: wide_nul(&theme.font_en),
            cache: None,
        })
    }

    /// 确保当前字号对应的文本格式（英文基格式 + 中文字体族名；非 ASCII 字符段运行时
    /// 通过 `SetFontFamilyName` 切到中文字体，混排共享同一基线）。
    fn ensure_formats(&mut self, font_px: f32) -> bool {
        let bits = font_px.to_bits();
        if let Some(c) = &self.cache {
            if c.size_bits == bits {
                return true;
            }
        }
        let en: IDWriteTextFormat = match unsafe {
            self.factory.CreateTextFormat(
                PCWSTR(self.en_family.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_px.max(1.0),
                windows::core::w!("zh-cn"),
            )
        } {
            Ok(f) => f,
            Err(_e) => {
                #[cfg(test)]
                eprintln!("CreateTextFormat failed: {_e:?}");
                return false;
            }
        };
        unsafe {
            let _ = en.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = en.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = en.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        }
        self.cache = Some(FormatCache {
            size_bits: bits,
            en,
        });
        true
    }

    /// 生成单行文本布局：基础为英文格式，非 ASCII 连续段切换中文字体族。
    fn layout(&self, text: &str, max_w: f32, max_h: f32) -> Option<IDWriteTextLayout> {
        let cache = self.cache.as_ref()?;
        let utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.is_empty() {
            return None;
        }
        let layout: IDWriteTextLayout = unsafe {
            self.factory
                .CreateTextLayout(&utf16, &cache.en, max_w.max(1.0), max_h.max(1.0))
        }
        .ok()?;
        let mut u16_pos = 0usize;
        for (run, is_zh) in split_runs(text) {
            let len = run.encode_utf16().count();
            if is_zh && len > 0 {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: u16_pos as u32,
                    length: len as u32,
                };
                unsafe {
                    let _ = layout.SetFontFamilyName(PCWSTR(self.zh_family.as_ptr()), range);
                }
            }
            u16_pos += len;
        }
        Some(layout)
    }

    fn measure(&mut self, text: &str, font_px: f32) -> Option<f32> {
        if text.is_empty() {
            return Some(0.0);
        }
        if !self.ensure_formats(font_px) {
            return None;
        }
        let layout = self.layout(text, 8192.0, 4096.0)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { layout.GetMetrics(&mut metrics).ok()? };
        Some(metrics.widthIncludingTrailingWhitespace.max(metrics.width))
    }
}

/// 按 ASCII / 非 ASCII 切分文本段：ASCII 段用英文字体，其余用中文字体。
fn split_runs(text: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut cur: Option<bool> = None;
    for (i, c) in text.char_indices() {
        let zh = !c.is_ascii();
        match cur {
            Some(k) if k != zh => {
                out.push((&text[start..i], k));
                start = i;
                cur = Some(zh);
            }
            None => cur = Some(zh),
            _ => {}
        }
    }
    if let Some(k) = cur {
        out.push((&text[start..], k));
    }
    out
}

/// 渲染统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderStats {
    /// `render_frame` 成功产出帧的次数。
    pub frames: u64,
    /// 设备丢失后重建渲染目标的次数。
    pub rebuilds: u64,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default)]
struct Fault {
    /// 下一次 D2D 绘制模拟设备丢失（仅一次）。
    lost_once: bool,
    /// 每次 D2D 绘制都模拟设备丢失。
    lost_always: bool,
    /// 设备丢失后重建目标也失败。
    rebuild_fails: bool,
}

/// 候选窗渲染器：管理 DIB 表面、DirectWrite 格式与 Direct2D 渲染目标。
pub struct Renderer {
    theme: Theme,
    dwrite: Option<DWriteCtx>,
    factory: Option<ID2D1Factory>,
    target: Option<ID2D1DCRenderTarget>,
    backend: Backend,
    surface: Option<Surface>,
    frames: u64,
    rebuilds: u64,
    // ---- T4.4：GDI 后端对象/度量缓存（按字号复用 HFONT、按颜色复用 HBRUSH、复用测量 DC；
    // 宽度度量按 (文本, 字号) 缓存并设上限，避免每帧 CreateFont/GetTextExtent 抖动）----
    gdi_fonts: HashMap<(bool, i32), HFONT>,
    gdi_brushes: HashMap<u32, HBRUSH>,
    gdi_measure_dc: Option<HDC>,
    gdi_widths: HashMap<(String, i32), f32>,
    #[cfg(test)]
    fault: Fault,
}

impl Renderer {
    pub fn new(theme: Theme) -> Self {
        Self::new_inner(theme, true)
    }

    /// 纯 GDI 后端（不创建 Direct2D/DirectWrite 对象；低资源/回退诊断用）。
    pub fn new_gdi(theme: Theme) -> Self {
        let mut r = Self::new_inner(theme, false);
        r.dwrite = None;
        r
    }

    /// `enable_d2d=false` 用于测试 GDI 回退路径（等价于 D2D 初始化失败）。
    fn new_inner(theme: Theme, enable_d2d: bool) -> Self {
        let dwrite = DWriteCtx::new(&theme);
        let (factory, target) = if enable_d2d {
            let factory = unsafe {
                D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            }
            .ok();
            let target = factory.as_ref().and_then(create_dc_target);
            (factory, target)
        } else {
            (None, None)
        };
        let backend = if target.is_some() {
            Backend::Direct2D
        } else {
            Backend::Gdi
        };
        Self {
            theme,
            dwrite,
            factory,
            target,
            backend,
            surface: None,
            frames: 0,
            rebuilds: 0,
            gdi_fonts: HashMap::new(),
            gdi_brushes: HashMap::new(),
            gdi_measure_dc: None,
            gdi_widths: HashMap::new(),
            #[cfg(test)]
            fault: Fault::default(),
        }
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    pub fn stats(&self) -> RenderStats {
        RenderStats {
            frames: self.frames,
            rebuilds: self.rebuilds,
        }
    }

    /// 当前 DIB 的内存 DC（供 `UpdateLayeredWindow` 提交）。
    pub fn hdc(&self) -> Option<HDC> {
        self.surface.as_ref().map(|s| s.hdc)
    }

    /// 当前 DIB 尺寸（宽, 高）。
    pub fn surface_size(&self) -> Option<(i32, i32)> {
        self.surface.as_ref().map(|s| (s.width, s.height))
    }

    /// 当前 DIB 像素（BGRA 预乘、顶向下、4 字节/像素）。
    pub(crate) fn pixels(&self) -> Option<&[u8]> {
        self.surface.as_ref().map(|s| s.pixels())
    }

    /// 将一帧绘制到 DIB。保证产出（D2D 失败则 GDI），不 panic、不空白。
    pub fn render_frame(&mut self, frame: &Frame) {
        let w = frame.width.max(1);
        let h = frame.height.max(1);
        let mut surface = match self.surface.take() {
            Some(s) if s.width == w && s.height == h => s,
            _ => match Surface::new(w, h) {
                Some(s) => s,
                None => return,
            },
        };
        if let Some(dw) = self.dwrite.as_mut() {
            let _ = dw.ensure_formats(frame.font_px);
        }
        let mut used_d2d = false;
        if self.backend == Backend::Direct2D {
            let mut retried = false;
            loop {
                match self.try_d2d(frame, &mut surface) {
                    Ok(()) => {
                        used_d2d = true;
                        break;
                    }
                    Err(D2dFail::Lost) if !retried => {
                        retried = true;
                        self.rebuilds += 1;
                        self.recreate_d2d();
                        if self.backend != Backend::Direct2D {
                            break;
                        }
                    }
                    Err(_) => {
                        self.fallback_to_gdi();
                        break;
                    }
                }
            }
        }
        if !used_d2d {
            self.draw_gdi(frame, &mut surface);
        }
        if let Some(mark) = frame.brand {
            blit_brand_mark(&mut surface, &mark);
        }
        self.surface = Some(surface);
        self.frames += 1;
    }

    fn recreate_d2d(&mut self) {
        self.target = None;
        #[cfg(test)]
        if self.fault.rebuild_fails {
            self.backend = Backend::Gdi;
            return;
        }
        match self.factory.as_ref().and_then(create_dc_target) {
            Some(t) => self.target = Some(t),
            None => self.backend = Backend::Gdi,
        }
    }

    fn fallback_to_gdi(&mut self) {
        self.backend = Backend::Gdi;
        self.target = None;
    }

    fn try_d2d(&mut self, frame: &Frame, surface: &mut Surface) -> Result<(), D2dFail> {
        #[cfg(test)]
        {
            if self.fault.lost_always {
                return Err(D2dFail::Lost);
            }
            if self.fault.lost_once {
                self.fault.lost_once = false;
                return Err(D2dFail::Lost);
            }
        }
        let target = self.target.as_ref().ok_or(D2dFail::Failed)?;
        let Some(dwrite) = self.dwrite.as_ref() else {
            return Err(D2dFail::Failed);
        };
        // DirectWrite 文本格式不可用（例如创建失败）时不走 D2D（否则会只有边框没有文字），
        // 直接回退 GDI 保证文本可读。
        if dwrite.cache.is_none() {
            return Err(D2dFail::Failed);
        }
        let Some(factory) = self.factory.as_ref() else {
            return Err(D2dFail::Failed);
        };
        let rect = RECT {
            left: 0,
            top: 0,
            right: frame.width,
            bottom: frame.height,
        };
        unsafe {
            if target.BindDC(surface.hdc, &rect).is_err() {
                return Err(D2dFail::Failed);
            }
            target.SetDpi(96.0, 96.0);
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            target.BeginDraw();
        }
        let draw = draw_d2d(frame, target, factory, dwrite);
        let end = unsafe { target.EndDraw(None, None) };
        match (draw, end) {
            (Ok(()), Ok(())) => Ok(()),
            (_, Err(e)) | (Err(e), _) if e.code().0 == D2DERR_RECREATE_TARGET_CODE => {
                Err(D2dFail::Lost)
            }
            _ => Err(D2dFail::Failed),
        }
    }

    fn draw_gdi(&mut self, frame: &Frame, surface: &mut Surface) {
        unsafe {
            surface.pixels_mut().fill(0);
            let hdc = surface.hdc;
            // 背景：顶→底线性渐变；GDI 渐变失败则退回底色纯色。
            if frame.bg_top == frame.bg_bottom {
                let bg = frame.bg_top;
                self.gdi_fill_cached(hdc, 0, 0, frame.width, frame.height, bg);
            } else {
                let (r1, g1, b1) = rgb(frame.bg_top);
                let (r2, g2, b2) = rgb(frame.bg_bottom);
                let verts = [
                    TRIVERTEX {
                        x: 0,
                        y: 0,
                        Red: u16::from(r1) << 8,
                        Green: u16::from(g1) << 8,
                        Blue: u16::from(b1) << 8,
                        Alpha: 0xFF00,
                    },
                    TRIVERTEX {
                        x: frame.width,
                        y: frame.height,
                        Red: u16::from(r2) << 8,
                        Green: u16::from(g2) << 8,
                        Blue: u16::from(b2) << 8,
                        Alpha: 0xFF00,
                    },
                ];
                let mesh = [GRADIENT_RECT {
                    UpperLeft: 0,
                    LowerRight: 1,
                }];
                let ok = GdiGradientFill(
                    hdc,
                    &verts,
                    mesh.as_ptr() as *const c_void,
                    1,
                    GRADIENT_FILL_RECT_V,
                );
                if !ok.as_bool() {
                    let bg = frame.bg_bottom;
                    self.gdi_fill_cached(hdc, 0, 0, frame.width, frame.height, bg);
                }
            }
            for r in &frame.rects {
                self.gdi_fill_cached(hdc, r.x, r.y, r.w, r.h, r.color);
            }
            for tri in &frame.tris {
                self.gdi_triangle_cached(hdc, tri);
            }
            let _ = SetBkMode(hdc, TRANSPARENT);
            for td in &frame.texts {
                self.gdi_text_cached(hdc, td, frame.font_px);
            }
            // GDI 不写 alpha：默认皮肤全不透明直角窗，整体 alpha 置 255。
            for px in surface.pixels_mut().as_chunks_mut::<4>().0 {
                px[3] = 0xFF;
            }
        }
    }

    /// 取/建 GDI 字体（按 `(中/英, 像素高)` 复用；上限 32 个字号）。
    fn gdi_font(&mut self, zh: bool, font_px: f32) -> Option<HFONT> {
        let px = (font_px.round() as i32).max(1);
        if let Some(f) = self.gdi_fonts.get(&(zh, px)) {
            return Some(*f);
        }
        if self.gdi_fonts.len() >= 32 {
            unsafe {
                for (_, f) in self.gdi_fonts.drain() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
        let name = if zh {
            &self.theme.font_zh
        } else {
            &self.theme.font_en
        };
        let wide = wide_nul(name);
        let font = unsafe {
            CreateFontW(
                -px,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                DEFAULT_QUALITY,
                0,
                PCWSTR(wide.as_ptr()),
            )
        };
        if font.0.is_null() {
            None
        } else {
            self.gdi_fonts.insert((zh, px), font);
            Some(font)
        }
    }

    /// 取/建 GDI 实色画刷（按颜色复用；上限 64 色）。
    fn gdi_brush(&mut self, color: u32) -> Option<HBRUSH> {
        if let Some(b) = self.gdi_brushes.get(&color) {
            return Some(*b);
        }
        if self.gdi_brushes.len() >= 64 {
            unsafe {
                for (_, b) in self.gdi_brushes.drain() {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                }
            }
        }
        let b = unsafe { GdiCreateBrush(COLORREF(colorref(color))) };
        if b.0.is_null() {
            None
        } else {
            self.gdi_brushes.insert(color, b);
            Some(b)
        }
    }

    fn gdi_fill_cached(&mut self, hdc: HDC, x: i32, y: i32, w: i32, h: i32, color: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let Some(brush) = self.gdi_brush(color) else {
            return;
        };
        let rc = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            FillRect(hdc, &rc, brush);
        }
    }

    fn gdi_triangle_cached(&mut self, hdc: HDC, tri: &Triangle) {
        let Some(brush) = self.gdi_brush(tri.color) else {
            return;
        };
        let pts: Vec<POINT> = tri.points().iter().map(|&(x, y)| POINT { x, y }).collect();
        unsafe {
            let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
            let null_pen = GetStockObject(NULL_PEN);
            let old_pen = SelectObject(hdc, null_pen);
            let _ = Polygon(hdc, &pts);
            let _ = SelectObject(hdc, old_pen);
            let _ = SelectObject(hdc, old_brush);
        }
    }

    fn gdi_text_cached(&mut self, hdc: HDC, td: &TextDraw, font_px: f32) {
        if td.text.is_empty() || td.w <= 0 || td.h <= 0 {
            return;
        }
        unsafe {
            let saved = SaveDC(hdc);
            let _ = IntersectClipRect(hdc, td.x, td.y, td.x + td.w, td.y + td.h);
            let _ = SetTextColor(hdc, COLORREF(colorref(td.color)));
            let _ = SetBkMode(hdc, TRANSPARENT);
            let mut x = td.x;
            for (run, is_zh) in split_runs(&td.text) {
                let Some(font) = self.gdi_font(is_zh, font_px) else {
                    continue;
                };
                let old = SelectObject(hdc, HGDIOBJ(font.0));
                let mut tm = TEXTMETRICW::default();
                if GetTextMetricsW(hdc, &mut tm).as_bool() {
                    let text_h = tm.tmAscent + tm.tmDescent;
                    let y = td.y + (td.h - text_h).max(0) / 2;
                    let wide: Vec<u16> = run.encode_utf16().collect();
                    if !wide.is_empty() {
                        let _ = TextOutW(hdc, x, y, &wide);
                        let mut sz = SIZE::default();
                        if GetTextExtentPoint32W(hdc, &wide, &mut sz).as_bool() {
                            x += sz.cx;
                        }
                    }
                }
                let _ = SelectObject(hdc, old);
            }
            let _ = RestoreDC(hdc, saved);
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            for (_, f) in self.gdi_fonts.drain() {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
            for (_, b) in self.gdi_brushes.drain() {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
            if let Some(h) = self.gdi_measure_dc.take() {
                let _ = DeleteDC(h);
            }
        }
    }
}

impl Measurer for Renderer {
    fn width(&mut self, text: &str, font_px: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        if let Some(dw) = self.dwrite.as_mut() {
            if let Some(w) = dw.measure(text, font_px) {
                return w;
            }
        }
        self.gdi_measure(text, font_px)
    }
}

impl Renderer {
    /// GDI 度量：按 ASCII/非 ASCII 分段用 `GetTextExtentPoint32W` 累计；复用测量 DC 与字体，
    /// 并按 `(文本, 字号)` 缓存结果（上限 512 条，超出清空重来）。
    fn gdi_measure(&mut self, text: &str, font_px: f32) -> f32 {
        let px = (font_px.round() as i32).max(1);
        let key = (text.to_string(), px);
        if let Some(&w) = self.gdi_widths.get(&key) {
            return w;
        }
        let w = unsafe {
            let hdc = match self.gdi_measure_dc {
                Some(h) => h,
                None => {
                    let h = CreateCompatibleDC(None);
                    if h.0.is_null() {
                        return text.chars().count() as f32 * font_px * 0.8;
                    }
                    self.gdi_measure_dc = Some(h);
                    h
                }
            };
            let mut total = 0i32;
            for (run, is_zh) in split_runs(text) {
                let Some(font) = self.gdi_font(is_zh, font_px) else {
                    continue;
                };
                let old = SelectObject(hdc, HGDIOBJ(font.0));
                let wide: Vec<u16> = run.encode_utf16().collect();
                let mut sz = SIZE::default();
                if GetTextExtentPoint32W(hdc, &wide, &mut sz).as_bool() {
                    total += sz.cx;
                }
                let _ = SelectObject(hdc, old);
            }
            total as f32
        };
        if self.gdi_widths.len() >= 512 {
            self.gdi_widths.clear();
        }
        self.gdi_widths.insert(key, w);
        w
    }
}

enum D2dFail {
    /// 设备丢失（`D2DERR_RECREATE_TARGET`），可重建一次。
    Lost,
    /// 其它失败：直接回退 GDI。
    Failed,
}

fn create_dc_target(factory: &ID2D1Factory) -> Option<ID2D1DCRenderTarget> {
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    unsafe { factory.CreateDCRenderTarget(&props) }.ok()
}

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn d2d_color(color: u32, alpha: f32) -> D2D1_COLOR_F {
    let (r, g, b) = rgb(color);
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: alpha,
    }
}

fn draw_d2d(
    frame: &Frame,
    rt: &ID2D1DCRenderTarget,
    factory: &ID2D1Factory,
    dwrite: &DWriteCtx,
) -> WinResult<()> {
    unsafe {
        let brush: ID2D1SolidColorBrush = rt.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            },
            None,
        )?;
        let full = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: frame.width as f32,
            bottom: frame.height as f32,
        };
        // ---- 背景（极浅纵向渐变）----
        if frame.bg_top == frame.bg_bottom {
            brush.SetColor(&d2d_color(frame.bg_top, 1.0));
            rt.FillRectangle(&full, &brush);
        } else {
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: d2d_color(frame.bg_top, 1.0),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: d2d_color(frame.bg_bottom, 1.0),
                },
            ];
            let stops =
                rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let grad = rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: v2(0.0, 0.0),
                    endPoint: v2(0.0, frame.height as f32),
                },
                None,
                &stops,
            )?;
            rt.FillRectangle(&full, &grad);
        }
        // ---- 边框/分隔线/光标 ----
        for r in &frame.rects {
            brush.SetColor(&d2d_color(r.color, 1.0));
            let rect = D2D_RECT_F {
                left: r.x as f32,
                top: r.y as f32,
                right: (r.x + r.w) as f32,
                bottom: (r.y + r.h) as f32,
            };
            rt.FillRectangle(&rect, &brush);
        }
        // ---- 翻页三角 ----
        for tri in &frame.tris {
            let geo = factory.CreatePathGeometry()?;
            let sink = geo.Open()?;
            let pts = tri.points();
            sink.BeginFigure(
                v2(pts[0].0 as f32, pts[0].1 as f32),
                D2D1_FIGURE_BEGIN_FILLED,
            );
            sink.AddLine(v2(pts[1].0 as f32, pts[1].1 as f32));
            sink.AddLine(v2(pts[2].0 as f32, pts[2].1 as f32));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            brush.SetColor(&d2d_color(tri.color, 1.0));
            rt.FillGeometry(&geo, &brush, None);
        }
        // ---- 文本 ----
        for td in &frame.texts {
            if td.text.is_empty() || td.w <= 0 || td.h <= 0 {
                continue;
            }
            let Some(layout) = dwrite.layout(&td.text, td.w as f32, td.h as f32) else {
                continue;
            };
            let clip = D2D_RECT_F {
                left: td.x as f32,
                top: td.y as f32,
                right: (td.x + td.w).min(frame.width) as f32,
                bottom: (td.y + td.h).min(frame.height) as f32,
            };
            if clip.right <= clip.left || clip.bottom <= clip.top {
                continue;
            }
            brush.SetColor(&d2d_color(td.color, 1.0));
            rt.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            rt.DrawTextLayout(
                v2(td.x as f32, td.y as f32),
                &layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            rt.PopAxisAlignedClip();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::build_frame;
    use crate::model::{CandidateBar, CandidateItem};
    use crate::theme::Theme;

    fn model(with_next: bool) -> CandidateBar {
        CandidateBar::new(
            "wqiy",
            vec![
                CandidateItem {
                    number: 1,
                    text: "你".to_string(),
                    hint: None,
                    pinyin: false,
                    first: true,
                },
                CandidateItem {
                    number: 2,
                    text: "仰泳".to_string(),
                    hint: Some("yy".to_string()),
                    pinyin: false,
                    first: false,
                },
                CandidateItem {
                    number: 3,
                    text: "你好".to_string(),
                    hint: Some("(wqvb)".to_string()),
                    pinyin: true,
                    first: false,
                },
            ],
            false,
            with_next,
        )
    }

    fn bgr(color: u32) -> [u8; 3] {
        let (r, g, b) = rgb(color);
        [b, g, r]
    }

    fn pixel(pixels: &[u8], width: i32, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    fn assert_pixel(pixels: &[u8], width: i32, x: i32, y: i32, color: u32, what: &str) {
        let got = pixel(pixels, width, x, y);
        assert_eq!(
            &got[..3],
            &bgr(color),
            "{what} @({x},{y}) got bgra={got:?} want {:?}",
            bgr(color)
        );
        assert_eq!(got[3], 255, "{what} @({x},{y}) alpha");
    }

    /// 统计矩形区域内满足谓词的像素数（BGR 顺序）。
    fn count_where(
        pixels: &[u8],
        width: i32,
        rect: (i32, i32, i32, i32),
        pred: impl Fn(u8, u8, u8) -> bool,
    ) -> usize {
        let (x0, y0, x1, y1) = rect;
        let mut n = 0;
        for y in y0.max(0)..y1 {
            for x in x0.max(0)..x1 {
                let p = pixel(pixels, width, x, y);
                if pred(p[0], p[1], p[2]) {
                    n += 1;
                }
            }
        }
        n
    }

    fn count_exact(pixels: &[u8], width: i32, rect: (i32, i32, i32, i32), color: u32) -> usize {
        let want = bgr(color);
        count_where(pixels, width, rect, |b, g, r| [b, g, r] == want)
    }

    fn count_redish(pixels: &[u8], width: i32, rect: (i32, i32, i32, i32)) -> usize {
        // 首候选纯红/斜体抗锯齿与 ClearType 子像素下的红系像素（蓝通道不被抬高）。
        count_where(pixels, width, rect, |b, g, r| {
            r > 180 && g < 140 && b < 140 && u32::from(r) > u32::from(b) + 60
        })
    }

    fn count_blueish(pixels: &[u8], width: i32, rect: (i32, i32, i32, i32)) -> usize {
        // 拼音色 #0562B9：红通道极低（<50）、蓝通道高（>150）。普通深蓝灰正文 #4A5061
        // （R=74）的 ClearType 子像素边缘 R 仍 ≥74，不会误计为拼音蓝。
        count_where(pixels, width, rect, |b, g, r| {
            r < 50 && b > 150 && (70..140).contains(&g)
        })
    }

    fn render_d2d_frame(dpi: u32) -> (Renderer, Frame) {
        let theme = Theme::default();
        let mut renderer = Renderer::new(theme.clone());
        assert_eq!(renderer.backend(), Backend::Direct2D, "D2D 初始化应成功");
        let frame = build_frame(&model(true), &theme, dpi, f32::INFINITY, &mut renderer);
        renderer.render_frame(&frame);
        assert!(renderer.pixels().is_some());
        (renderer, frame)
    }

    #[test]
    fn split_runs_mixes_scripts() {
        assert_eq!(
            split_runs("a你b好c"),
            vec![
                ("a", false),
                ("你", true),
                ("b", false),
                ("好", true),
                ("c", false)
            ]
        );
        assert_eq!(split_runs("wqvb"), vec![("wqvb", false)]);
        assert_eq!(split_runs("你好"), vec![("你好", true)]);
        assert!(split_runs("").is_empty());
    }

    #[test]
    fn dwrite_measures_expected_widths() {
        let theme = Theme::default();
        let mut r = Renderer::new(theme);
        // SimSun 16px：两个汉字约 32px。
        let cjk = r.width("你好", 16.0);
        assert!((30.0..=34.0).contains(&cjk), "cjk width={cjk}");
        let ascii = r.width("wqvb", 16.0);
        assert!((24.0..=40.0).contains(&ascii), "ascii width={ascii}");
        // 24px（150%）字号宽度近似 ×1.5。
        let cjk24 = r.width("你好", 24.0);
        assert!((45.0..=51.0).contains(&cjk24), "cjk24 width={cjk24}");
        assert_eq!(r.width("", 16.0), 0.0);
    }

    #[test]
    fn d2d_renders_baseline_pixels() {
        let (renderer, frame) = render_d2d_frame(96);
        let stats = renderer.stats();
        assert_eq!(stats.frames, 1);
        assert_eq!(stats.rebuilds, 0);
        let (w, h) = renderer.surface_size().unwrap();
        assert_eq!((w, h), (frame.width, frame.height));
        assert_eq!(h, 56);
        let px = renderer.pixels().unwrap();
        let theme = Theme::default();

        // 四角为 1px 边框色。
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_pixel(px, w, x, y, theme.border, "corner");
        }
        // 分隔线 y=26：上下不是分隔线色，本行是。
        let mid = w / 2;
        assert_pixel(px, w, mid, 26, theme.divider, "divider");
        assert_ne!(&pixel(px, w, mid, 25)[..3], &bgr(theme.divider));
        assert_ne!(&pixel(px, w, mid, 27)[..3], &bgr(theme.divider));
        // 背景渐变：内部空列（x=3，避开关闭区域的文字与光标）顶亮底略暗，符合线性插值 ±3。
        let top = pixel(px, w, 3, 4);
        let bottom = pixel(px, w, 3, h - 4);
        let (r_t, g_t, b_t) = (i32::from(top[2]), i32::from(top[1]), i32::from(top[0]));
        let (r_b, g_b, b_b) = (
            i32::from(bottom[2]),
            i32::from(bottom[1]),
            i32::from(bottom[0]),
        );
        assert!(
            (252..=255).contains(&r_t) && (253..=255).contains(&g_t) && (253..=255).contains(&b_t),
            "top bg {top:?}"
        );
        assert!(
            (248..=252).contains(&r_b) && (250..=253).contains(&g_b) && (251..=254).contains(&b_b),
            "bottom bg {bottom:?}"
        );
        assert!(r_t >= r_b && g_t >= g_b && b_t >= b_b);
        // 全帧 alpha 不透明（默认皮肤无透明区域）。
        assert!(px.as_chunks::<4>().0.iter().all(|c| c[3] == 255));

        // 光标矩形：内部为纯红。
        let caret = frame.rects[5];
        assert_eq!(caret.color, theme.caret);
        assert_pixel(
            px,
            w,
            caret.x + caret.w / 2,
            caret.y + caret.h / 2,
            theme.caret,
            "caret",
        );

        // 翻页箭头：三角内部像素 == 颜色（左禁用、右可用）。
        for tri in &frame.tris {
            let (tx, ty) = if tri.point_left {
                (tri.x + tri.w - 2, tri.y + tri.h / 2)
            } else {
                (tri.x + 2, tri.y + tri.h / 2)
            };
            assert_pixel(px, w, tx, ty, tri.color, "pager");
        }
        assert_eq!(frame.tris[0].color, theme.pager_off);
        assert_eq!(frame.tris[1].color, theme.pager_on);

        // 候选项文本区域：找到各 TextDraw，按其矩形统计。
        let find = |text: &str| -> TextDraw {
            frame
                .texts
                .iter()
                .find(|t| t.text == text)
                .cloned()
                .unwrap_or_else(|| panic!("缺少文本 {text}"))
        };
        let rect_of = |td: &TextDraw| (td.x, td.y, td.x + td.w, td.y + td.h);
        let first_word = find("你");
        assert_eq!(first_word.color, theme.first);
        let red = count_exact(px, w, rect_of(&first_word), theme.first);
        assert!(red >= 10, "首候选红色像素过少: {red}");
        // 序号 "1." 也应是红色。
        let num1 = frame
            .texts
            .iter()
            .find(|t| t.text == "1.")
            .cloned()
            .unwrap();
        assert_eq!(num1.color, theme.first);
        assert!(count_exact(px, w, rect_of(&num1), theme.first) >= 3);
        // 第二项（普通）：深蓝灰像素存在，无纯红。
        let second = find("仰泳");
        assert_eq!(second.color, theme.text);
        let dark = count_exact(px, w, rect_of(&second), theme.text);
        assert!(dark >= 10, "普通候选正文像素过少: {dark}");
        assert_eq!(count_exact(px, w, rect_of(&second), theme.first), 0);
        // 第三项（拼音来源）：出现蓝色像素且无纯红。
        let third = find("你好");
        assert_eq!(third.color, theme.pinyin);
        let blue = count_blueish(px, w, rect_of(&third));
        assert!(blue >= 10, "拼音候选蓝色像素过少: {blue}");
        assert_eq!(count_exact(px, w, rect_of(&third), theme.first), 0);
        // 提示 "(wqvb)" 同为拼音色。
        let hint = find("(wqvb)");
        assert_eq!(hint.color, theme.pinyin);
        assert!(count_blueish(px, w, rect_of(&hint)) >= 10);
        // 输入串颜色为正文色。
        let input = find("wqiy");
        assert_eq!(input.color, theme.text);
        assert!(count_exact(px, w, rect_of(&input), theme.text) >= 10);
    }

    #[test]
    fn d2d_150pct_renders_scaled_layout() {
        let (renderer, frame) = render_d2d_frame(144);
        let (w, h) = renderer.surface_size().unwrap();
        assert_eq!(h, 84);
        assert_eq!(w, frame.width);
        let px = renderer.pixels().unwrap();
        let theme = Theme::default();
        // 边框 2px：角点与内侧像素为边框色，第 3 像素为背景。
        assert_pixel(px, w, 0, 0, theme.border, "border150");
        assert_pixel(px, w, 1, 1, theme.border, "border150");
        assert_ne!(&pixel(px, w, 2, 2)[..3], &bgr(theme.border));
        // 分隔线。
        let div = frame.rects[4];
        assert_eq!(div.y, 40);
        assert_pixel(px, w, w / 2, div.y, theme.divider, "divider150");
        // 光标。
        let caret = frame.rects[5];
        assert_eq!(caret.h, 28);
        assert_pixel(
            px,
            w,
            caret.x + caret.w / 2,
            caret.y + caret.h / 2,
            theme.caret,
            "caret150",
        );
        // 首候选仍为红色、拼音项仍为蓝色（24px ClearType：核心纯色像素少、按色系判定）。
        let first = frame.texts.iter().find(|t| t.text == "你").unwrap();
        let red = count_redish(
            px,
            w,
            (first.x, first.y, first.x + first.w, first.y + first.h),
        );
        assert!(red >= 40, "150% 首候选红色像素过少: {red}");
        let py = frame.texts.iter().find(|t| t.text == "你好").unwrap();
        let blue = count_blueish(px, w, (py.x, py.y, py.x + py.w, py.y + py.h));
        assert!(blue >= 20, "150% 拼音蓝色像素过少: {blue}");
        assert!(px.as_chunks::<4>().0.iter().all(|c| c[3] == 255));
    }

    #[test]
    fn gdi_fallback_renders_all_elements() {
        let theme = Theme::default();
        let mut renderer = Renderer::new_inner(theme.clone(), false);
        assert_eq!(renderer.backend(), Backend::Gdi);
        let frame = build_frame(&model(true), &theme, 96, f32::INFINITY, &mut renderer);
        renderer.render_frame(&frame);
        assert_eq!(renderer.stats().frames, 1);
        let (w, h) = renderer.surface_size().unwrap();
        assert_eq!((w, h), (frame.width, frame.height));
        let px = renderer.pixels().unwrap();

        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_pixel(px, w, x, y, theme.border, "gdi corner");
        }
        assert_pixel(px, w, w / 2, 26, theme.divider, "gdi divider");
        let caret = frame.rects[5];
        assert_pixel(
            px,
            w,
            caret.x,
            caret.y + caret.h / 2,
            theme.caret,
            "gdi caret",
        );
        for tri in &frame.tris {
            let (tx, ty) = if tri.point_left {
                (tri.x + tri.w - 2, tri.y + tri.h / 2)
            } else {
                (tri.x + 2, tri.y + tri.h / 2)
            };
            assert_pixel(px, w, tx, ty, tri.color, "gdi pager");
            // 三角形外接矩形的外侧角点在三角形之外，必须保持背景色（防止 Polygon 用默认
            // 黑色画笔勾边；GDI 回退需显式选空画笔）。
            let (cx, cy) = if tri.point_left {
                (tri.x, tri.y)
            } else {
                (tri.x + tri.w - 1, tri.y)
            };
            let corner = pixel(px, w, cx, cy);
            assert!(
                corner[0] > 200 && corner[1] > 200 && corner[2] > 200,
                "gdi 三角外侧角点应为背景色 @({cx},{cy}) got={corner:?}"
            );
        }
        // 渐变（GdiGradientFill）：顶≈#FFFFFF、底≈#FAFCFD（±4）。
        let top = pixel(px, w, 3, 4);
        let bottom = pixel(px, w, 3, h - 4);
        assert!(
            top[2] >= 252 && top[1] >= 252 && top[0] >= 252,
            "gdi top {top:?}"
        );
        assert!(
            (246..=254).contains(&bottom[2])
                && (248..=254).contains(&bottom[1])
                && (249..=255).contains(&bottom[0]),
            "gdi bottom {bottom:?}"
        );
        assert!(top[2] >= bottom[2]);
        // 文本：首候选有红、第二项有深色、拼音项有蓝、输入串有深色。
        let rect_of = |text: &str| -> (i32, i32, i32, i32) {
            let t = frame.texts.iter().find(|t| t.text == text).unwrap();
            (t.x, t.y, t.x + t.w, t.y + t.h)
        };
        assert!(count_exact(px, w, rect_of("你"), theme.first) >= 5);
        assert!(count_exact(px, w, rect_of("仰泳"), theme.text) >= 5);
        assert!(count_blueish(px, w, rect_of("你好")) >= 5);
        assert!(count_exact(px, w, rect_of("wqiy"), theme.text) >= 5);
        // GDI 路径 alpha 全 255。
        assert!(px.as_chunks::<4>().0.iter().all(|c| c[3] == 255));
    }

    #[test]
    fn device_lost_once_rebuilds_and_redraws() {
        let theme = Theme::default();
        let mut renderer = Renderer::new(theme.clone());
        assert_eq!(renderer.backend(), Backend::Direct2D);
        renderer.fault.lost_once = true;
        let frame = build_frame(&model(true), &theme, 96, f32::INFINITY, &mut renderer);
        renderer.render_frame(&frame);
        assert_eq!(renderer.backend(), Backend::Direct2D, "重建一次后仍用 D2D");
        assert_eq!(renderer.stats().rebuilds, 1);
        assert_eq!(renderer.stats().frames, 1);
        let w = frame.width;
        let px = renderer.pixels().unwrap();
        assert_pixel(px, w, 0, 0, theme.border, "rebuilt border");
        let first = frame.texts.iter().find(|t| t.text == "你").unwrap();
        assert!(
            count_exact(
                px,
                w,
                (first.x, first.y, first.x + first.w, first.y + first.h),
                theme.first
            ) >= 10
        );
        // 后续渲染不再重建。
        renderer.render_frame(&frame);
        assert_eq!(renderer.stats().rebuilds, 1);
        assert_eq!(renderer.stats().frames, 2);
    }

    #[test]
    fn device_lost_always_falls_back_to_gdi() {
        let theme = Theme::default();
        let mut renderer = Renderer::new(theme.clone());
        renderer.fault.lost_always = true;
        let frame = build_frame(&model(true), &theme, 96, f32::INFINITY, &mut renderer);
        renderer.render_frame(&frame);
        assert_eq!(renderer.backend(), Backend::Gdi);
        assert_eq!(renderer.stats().rebuilds, 1);
        assert_eq!(renderer.stats().frames, 1);
        let w = frame.width;
        let px = renderer.pixels().unwrap();
        assert_pixel(px, w, 0, 0, theme.border, "gdi-after-lost border");
        assert_pixel(px, w, w / 2, 26, theme.divider, "gdi-after-lost divider");
        let first = frame.texts.iter().find(|t| t.text == "你").unwrap();
        assert!(
            count_exact(
                px,
                w,
                (first.x, first.y, first.x + first.w, first.y + first.h),
                theme.first
            ) >= 5
        );
        // 已切 GDI 后不再尝试 D2D/重建。
        renderer.render_frame(&frame);
        assert_eq!(renderer.stats().rebuilds, 1);
        assert_eq!(renderer.stats().frames, 2);
    }

    #[test]
    fn rebuild_failure_falls_back_to_gdi() {
        let theme = Theme::default();
        let mut renderer = Renderer::new(theme.clone());
        renderer.fault.lost_once = true;
        renderer.fault.rebuild_fails = true;
        let frame = build_frame(&model(false), &theme, 96, f32::INFINITY, &mut renderer);
        renderer.render_frame(&frame);
        assert_eq!(renderer.backend(), Backend::Gdi);
        assert_eq!(renderer.stats().rebuilds, 1);
        let px = renderer.pixels().unwrap();
        assert_pixel(
            px,
            frame.width,
            0,
            0,
            theme.border,
            "gdi rebuild-fail border",
        );
        // 单页：两箭头均禁用色。
        for tri in &frame.tris {
            assert_eq!(tri.color, theme.pager_off);
        }
    }

    #[test]
    fn surface_resized_between_frames() {
        let theme = Theme::default();
        let mut renderer = Renderer::new(theme.clone());
        let f1 = build_frame(&model(false), &theme, 96, f32::INFINITY, &mut renderer);
        renderer.render_frame(&f1);
        assert_eq!(renderer.surface_size(), Some((f1.width, f1.height)));
        let f2 = build_frame(&model(true), &theme, 144, f32::INFINITY, &mut renderer);
        renderer.render_frame(&f2);
        assert_eq!(renderer.surface_size(), Some((f2.width, f2.height)));
        assert_eq!(renderer.stats().frames, 2);
        let (w, _) = renderer.surface_size().unwrap();
        assert_pixel(
            renderer.pixels().unwrap(),
            w,
            0,
            0,
            theme.border,
            "resized border",
        );
    }

    #[test]
    fn brand_mark_is_composited_in_both_backends() {
        let theme = Theme::default();
        for gdi in [false, true] {
            let mut renderer = if gdi {
                Renderer::new_gdi(theme.clone())
            } else {
                Renderer::new(theme.clone())
            };
            let frame = build_frame(&model(true), &theme, 96, f32::INFINITY, &mut renderer);
            let mark = frame.brand.expect("候选窗应有品牌角标");
            renderer.render_frame(&frame);
            let px = renderer.pixels().unwrap();
            let w = frame.width;
            let mut strong = 0usize;
            for y in mark.y..mark.y + mark.size {
                for x in mark.x..mark.x + mark.size {
                    let p = pixel(px, w, x, y);
                    let sum = u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
                    if sum < 620 {
                        strong += 1;
                    }
                }
            }
            assert!(
                strong >= 30,
                "gdi={gdi} 角标强色像素过少: {strong} (backend={:?})",
                renderer.backend()
            );
            // 角标不破坏四角边框与分隔线。
            assert_pixel(px, w, 0, 0, theme.border, "brand corner");
            assert_pixel(px, w, w - 1, 0, theme.border, "brand corner");
            assert_pixel(px, w, w / 2, 26, theme.divider, "brand divider");
        }
    }
}
