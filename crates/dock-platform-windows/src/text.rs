//! Zero-retained-heap Windows DirectWrite text measurement and grayscale alpha
//! rasterization, defaulting to the shared OS font cache with optional scoped
//! loading of a custom font file.

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use dock_core::{FontLanguage, LockRecover};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_GLYPH_RUN,
    DWRITE_GLYPH_RUN_DESCRIPTION, DWRITE_LINE_METRICS, DWRITE_MATRIX, DWRITE_MEASURING_MODE,
    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC, DWRITE_STRIKETHROUGH, DWRITE_TEXT_METRICS,
    DWRITE_TEXT_RANGE, DWRITE_TEXTURE_CLEARTYPE_3x1, DWRITE_UNDERLINE,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteFactory3,
    IDWriteFactory5, IDWriteFont, IDWriteFontCollection, IDWriteInlineObject,
    IDWriteLocalizedStrings, IDWritePixelSnapping_Impl, IDWriteTextFormat, IDWriteTextLayout,
    IDWriteTextRenderer, IDWriteTextRenderer_Impl,
};
use windows::core::{BOOL, HSTRING, IUnknown, Interface, PCWSTR, Ref, implement, w};

/// Font weight used for DirectWrite text layout and rasterization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextWeight {
    /// Regular weight (400).
    Regular,
    /// Semibold weight (600).
    Semibold,
}

impl TextWeight {
    fn dwrite(self) -> windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT {
        match self {
            Self::Regular => DWRITE_FONT_WEIGHT_NORMAL,
            Self::Semibold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        }
    }
}

/// Grayscale coverage bitmap produced by DirectWrite without retaining fonts.
#[derive(Debug, Clone)]
pub struct TextBitmap {
    /// Bitmap width in pixels.
    pub width: u32,
    /// Bitmap height in pixels.
    pub height: u32,
    /// Horizontal offset from left edge of the text origin inside `alpha`.
    pub origin_x: i32,
    /// Vertical offset from top edge to typographic baseline inside `alpha`.
    pub baseline_y: i32,
    /// Row-major `width * height` grayscale coverage bytes (`0..=255`).
    pub alpha: Vec<u8>,
}

struct SharedFactory(IDWriteFactory);

// SAFETY: `DWRITE_FACTORY_TYPE_SHARED` returns a thread-safe COM singleton
// documented by DirectWrite for concurrent read/layout usage across threads.
unsafe impl Send for SharedFactory {}
unsafe impl Sync for SharedFactory {}

#[derive(Clone)]
struct CustomFont {
    collection: IDWriteFontCollection,
    family: Vec<u16>,
}

// SAFETY: `IDWriteFontCollection` built from an immutable font set under the
// shared DirectWrite factory is thread-safe for concurrent format/layout reads,
// and dropping it releases the private collection reference cleanly.
unsafe impl Send for CustomFont {}
unsafe impl Sync for CustomFont {}

#[derive(Clone)]
struct CachedTextFormat(IDWriteTextFormat);

// SAFETY: `IDWriteTextFormat` is configured as immutable (`NO_WRAP`) under the
// shared DirectWrite factory before insertion into the cache and read-only on reuse.
unsafe impl Send for CachedTextFormat {}
unsafe impl Sync for CachedTextFormat {}

/// DirectWrite text measurer and rasterizer for either the OS system font stack
/// or scoped custom Chinese / English font collections.
pub struct TextRenderer {
    zh: Option<CustomFont>,
    en: Option<CustomFont>,
    formats: Mutex<Vec<(u32, TextWeight, CachedTextFormat)>>,
}

impl Default for TextRenderer {
    fn default() -> Self {
        Self::system()
    }
}

impl TextRenderer {
    /// Creates a renderer using Windows `Segoe UI` and system font fallback.
    #[must_use]
    pub fn system() -> Self {
        Self {
            zh: None,
            en: None,
            formats: Mutex::new(Vec::new()),
        }
    }

    /// Loads a single font file into a scoped DirectWrite font collection for both scripts.
    ///
    /// Dropping the returned renderer releases the custom font collection reference.
    #[cfg(test)]
    #[must_use]
    pub fn from_font_file(path: &Path, preferred_family: &str) -> Option<Self> {
        Self::from_font_files(&[path.to_path_buf()], preferred_family)
    }

    /// Loads multiple weight/style files of one font family into a scoped DirectWrite collection.
    #[cfg(test)]
    #[must_use]
    pub fn from_font_files(paths: &[PathBuf], preferred_family: &str) -> Option<Self> {
        let custom = load_custom_font(paths, preferred_family)?;
        Some(Self {
            zh: Some(custom.clone()),
            en: Some(custom),
            formats: Mutex::new(Vec::new()),
        })
    }

    /// Builds a script-paired DirectWrite renderer for independent Chinese and English fonts.
    ///
    /// Pass `None` for either script to keep Windows' shared system font (`Segoe UI` /
    /// OS CJK fallback) for that script, or set `follow_zh_for_en` so Latin runs inherit
    /// the loaded Chinese font collection directly.
    #[must_use]
    pub fn from_paired_fonts(
        zh: Option<(&[PathBuf], &str)>,
        en: Option<(&[PathBuf], &str)>,
        follow_zh_for_en: bool,
    ) -> Self {
        let zh_custom = zh.and_then(|(paths, family)| load_custom_font(paths, family));
        let en_custom = if follow_zh_for_en {
            zh_custom.clone()
        } else {
            en.and_then(|(paths, family)| load_custom_font(paths, family))
        };
        Self {
            zh: zh_custom,
            en: en_custom,
            formats: Mutex::new(Vec::new()),
        }
    }

    /// Returns `true` when rendering against at least one explicitly loaded font collection.
    #[must_use]
    pub fn is_custom(&self) -> bool {
        self.zh.is_some() || self.en.is_some()
    }

    /// Measures single-line advance width using Windows DirectWrite.
    #[must_use]
    pub fn measure(&self, text: &str, px_size: f32, weight: TextWeight) -> f32 {
        let Some((_, layout)) = create_layout(self, text, px_size, weight) else {
            return 0.0;
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        if unsafe { layout.GetMetrics(&mut metrics) }.is_ok() {
            metrics.widthIncludingTrailingWhitespace.max(0.0)
        } else {
            0.0
        }
    }

    /// Rasterizes `text` into a transient grayscale alpha mask with baseline metrics.
    #[must_use]
    pub fn rasterize(&self, text: &str, px_size: f32, weight: TextWeight) -> Option<TextBitmap> {
        let (factory, layout) = create_layout(self, text, px_size, weight)?;

        let mut line = [DWRITE_LINE_METRICS::default()];
        let mut count = 0u32;
        let baseline =
            if unsafe { layout.GetLineMetrics(Some(&mut line), &mut count) }.is_ok() && count > 0 {
                line[0].baseline
            } else {
                px_size * 0.85
            };

        let runs = Rc::new(RefCell::new(Vec::new()));
        let collector = GlyphCollector {
            factory,
            runs: Rc::clone(&runs),
        };
        let renderer: IDWriteTextRenderer = collector.into();
        if unsafe { layout.Draw(None, &renderer, 0.0, 0.0) }.is_err() {
            return None;
        }

        let runs = runs.borrow();
        if runs.is_empty() {
            return None;
        }

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        for run in runs.iter() {
            min_x = min_x.min(run.left);
            min_y = min_y.min(run.top);
            max_x = max_x.max(run.left + run.width as i32);
            max_y = max_y.max(run.top + run.height as i32);
        }
        let width = (max_x - min_x).max(0) as u32;
        let height = (max_y - min_y).max(0) as u32;
        if width == 0 || height == 0 {
            return None;
        }

        let mut alpha = vec![0u8; (width as usize) * (height as usize)];
        for run in runs.iter() {
            let ox = (run.left - min_x) as usize;
            let oy = (run.top - min_y) as usize;
            for sy in 0..run.height as usize {
                let dst_row = (oy + sy) * (width as usize);
                let src_row = sy * (run.width as usize);
                for sx in 0..run.width as usize {
                    let s = run.alpha[src_row + sx];
                    if s == 0 {
                        continue;
                    }
                    let idx = dst_row + ox + sx;
                    let d = alpha[idx];
                    alpha[idx] =
                        s.saturating_add(((u16::from(d) * u16::from(255 - s) + 127) / 255) as u8);
                }
            }
        }

        Some(TextBitmap {
            width,
            height,
            origin_x: -min_x,
            baseline_y: baseline.round() as i32 - min_y,
            alpha,
        })
    }
}

/// Metadata inspected from a local `.ttf` / `.otf` font file via DirectWrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFontMetadata {
    /// Exact OpenType/DirectWrite typographic family name used for font lookup.
    pub family: String,
    /// Preferred human-readable display name (localized Chinese name when present).
    pub display_name: String,
    /// Detected script coverage (`Zh`, `En`, or `Both`).
    pub language: FontLanguage,
}

/// Inspects a local `.ttf` or `.otf` file with DirectWrite and extracts family metadata.
pub fn inspect_font_file(path: &Path) -> Result<LocalFontMetadata, String> {
    const MAX_LOCAL_FONT_BYTES: u64 = 80 * 1024 * 1024;
    let ext_ok = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf"));
    if !ext_ok {
        return Err(format!(
            "不支持的字体文件格式：{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("未知文件")
        ));
    }
    let meta = std::fs::metadata(path).map_err(|error| format!("无法读取字体文件：{error}"))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err("字体文件不存在或为空".into());
    }
    if meta.len() > MAX_LOCAL_FONT_BYTES {
        return Err("单个字体文件体积超过 80 MB 上限".into());
    }

    let factory = dwrite_factory().ok_or_else(|| "无法初始化 DirectWrite 字体引擎".to_string())?;
    let factory5: IDWriteFactory5 = factory
        .cast()
        .map_err(|_| "当前系统 DirectWrite 版本不支持加载本地字体集".to_string())?;
    let factory3: IDWriteFactory3 = factory
        .cast()
        .map_err(|_| "当前系统 DirectWrite 版本不支持构建私有字体集".to_string())?;
    let builder = unsafe { factory5.CreateFontSetBuilder() }
        .map_err(|error| format!("创建字体集构造器失败：{error}"))?;
    let path_h = HSTRING::from(path.as_os_str());
    let font_file = unsafe { factory.CreateFontFileReference(&path_h, None) }
        .map_err(|_| "无法识别为有效的 TrueType / OpenType 字体文件".to_string())?;
    unsafe { builder.AddFontFile(&font_file) }
        .map_err(|_| "字体文件损坏或不受 DirectWrite 支持".to_string())?;
    let font_set = unsafe { builder.CreateFontSet() }
        .map_err(|_| "解析字体文件失败，请确认文件未损坏".to_string())?;
    let collection1 = unsafe { factory3.CreateFontCollectionFromFontSet(&font_set) }
        .map_err(|_| "加载字体家族集合失败".to_string())?;
    let collection: IDWriteFontCollection = collection1
        .cast()
        .map_err(|_| "读取字体家族集合失败".to_string())?;

    if unsafe { collection.GetFontFamilyCount() } == 0 {
        return Err("不是有效的 TrueType / OpenType 字体文件".into());
    }
    let font_family =
        unsafe { collection.GetFontFamily(0) }.map_err(|_| "无法读取字体家族名称".to_string())?;
    let names =
        unsafe { font_family.GetFamilyNames() }.map_err(|_| "字体缺少家族名称表".to_string())?;

    let family = read_localized_name(&names, "en-us")
        .or_else(|| read_localized_name_at(&names, 0))
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "字体缺少有效的家族名称".to_string())?;
    let display_name = read_localized_name(&names, "zh-cn")
        .or_else(|| read_localized_name(&names, "zh-hans"))
        .or_else(|| read_localized_name(&names, "zh-tw"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| family.clone());

    let language = detect_font_language(&font_family);
    Ok(LocalFontMetadata {
        family,
        display_name,
        language,
    })
}

fn read_localized_name(names: &IDWriteLocalizedStrings, locale: &str) -> Option<String> {
    let locale_utf16: Vec<u16> = locale.encode_utf16().chain(std::iter::once(0)).collect();
    let mut index = 0u32;
    let mut exists = BOOL(0);
    if unsafe { names.FindLocaleName(PCWSTR(locale_utf16.as_ptr()), &mut index, &mut exists) }
        .is_ok()
        && exists.as_bool()
    {
        return read_localized_name_at(names, index);
    }
    None
}

fn read_localized_name_at(names: &IDWriteLocalizedStrings, index: u32) -> Option<String> {
    let len = unsafe { names.GetStringLength(index) }.ok()?;
    let mut buffer = vec![0u16; (len as usize) + 1];
    unsafe { names.GetString(index, &mut buffer) }.ok()?;
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

fn detect_font_language(
    font_family: &windows::Win32::Graphics::DirectWrite::IDWriteFontFamily,
) -> FontLanguage {
    let Ok(font): Result<IDWriteFont, _> = (unsafe { font_family.GetFont(0) }) else {
        return FontLanguage::Both;
    };
    let has_char = |ch: char| -> bool {
        unsafe { font.HasCharacter(ch as u32) }
            .map(|b| b.as_bool())
            .unwrap_or(false)
    };
    let zh_hits = ['中', '文', '的', '一']
        .into_iter()
        .filter(|&c| has_char(c))
        .count();
    let has_zh = zh_hits >= 2;
    let has_en = ['A', 'a', '0'].into_iter().all(has_char);
    match (has_zh, has_en) {
        (true, true) => FontLanguage::Both,
        (true, false) => FontLanguage::Zh,
        (false, true) => FontLanguage::En,
        (false, false) => FontLanguage::Both,
    }
}

fn resolve_family_utf16(collection: &IDWriteFontCollection, preferred: &str) -> Option<Vec<u16>> {
    let preferred_utf16: Vec<u16> = preferred.encode_utf16().chain(std::iter::once(0)).collect();
    let mut index = 0u32;
    let mut exists = BOOL(0);
    if unsafe {
        collection.FindFamilyName(PCWSTR(preferred_utf16.as_ptr()), &mut index, &mut exists)
    }
    .is_ok()
        && exists.as_bool()
    {
        return Some(preferred_utf16);
    }

    if unsafe { collection.GetFontFamilyCount() } == 0 {
        return None;
    }
    let family = unsafe { collection.GetFontFamily(0) }.ok()?;
    let names = unsafe { family.GetFamilyNames() }.ok()?;
    if unsafe { names.GetCount() } == 0 {
        return None;
    }
    let len = unsafe { names.GetStringLength(0) }.ok()?;
    let mut buffer = vec![0u16; (len as usize) + 1];
    unsafe { names.GetString(0, &mut buffer) }.ok()?;
    Some(buffer)
}

fn dwrite_factory() -> Option<&'static IDWriteFactory> {
    static FACTORY: OnceLock<Option<SharedFactory>> = OnceLock::new();
    FACTORY
        .get_or_init(|| {
            unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }
                .ok()
                .map(SharedFactory)
        })
        .as_ref()
        .map(|wrapper| &wrapper.0)
}

fn load_custom_font(paths: &[PathBuf], preferred_family: &str) -> Option<CustomFont> {
    let factory = dwrite_factory()?;
    let factory5: IDWriteFactory5 = factory.cast().ok()?;
    let factory3: IDWriteFactory3 = factory.cast().ok()?;
    let builder = unsafe { factory5.CreateFontSetBuilder() }.ok()?;
    let mut added = 0usize;
    for path in paths.iter().filter(|path| path.is_file()) {
        let path_h = HSTRING::from(path.as_os_str());
        if let Ok(font_file) = unsafe { factory.CreateFontFileReference(&path_h, None) }
            && unsafe { builder.AddFontFile(&font_file) }.is_ok()
        {
            added += 1;
        }
    }
    if added == 0 {
        return None;
    }
    let font_set = unsafe { builder.CreateFontSet() }.ok()?;
    let collection1 = unsafe { factory3.CreateFontCollectionFromFontSet(&font_set) }.ok()?;
    let collection: IDWriteFontCollection = collection1.cast().ok()?;
    let family = resolve_family_utf16(&collection, preferred_family)?;
    Some(CustomFont { collection, family })
}

/// Classify Han characters and full-width punctuation for the Dock and settings UI.
#[must_use]
pub fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{2E80}'..='\u{303F}'
            | '\u{31C0}'..='\u{31EF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE30}'..='\u{FE4F}'
            | '\u{FF00}'..='\u{FFEF}'
            | '\u{20000}'..='\u{2FA1F}'
            | '\u{2014}'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{201C}'
            | '\u{201D}'
            | '\u{2026}'
    )
}

fn apply_script_fonts(layout: &IDWriteTextLayout, renderer: &TextRenderer, text: &str) {
    if renderer.zh.is_none() && renderer.en.is_none() {
        return;
    }
    let mut run_start = 0u32;
    let mut run_len = 0u32;
    let mut run_cjk = false;

    for ch in text.chars() {
        let cjk = is_cjk_char(ch);
        let u16_len = ch.len_utf16() as u32;
        if run_len == 0 {
            run_cjk = cjk;
            run_len = u16_len;
        } else if cjk == run_cjk {
            run_len += u16_len;
        } else {
            apply_run_font(
                layout,
                if run_cjk {
                    renderer.zh.as_ref()
                } else {
                    renderer.en.as_ref()
                },
                run_start,
                run_len,
            );
            run_start += run_len;
            run_len = u16_len;
            run_cjk = cjk;
        }
    }
    if run_len > 0 {
        apply_run_font(
            layout,
            if run_cjk {
                renderer.zh.as_ref()
            } else {
                renderer.en.as_ref()
            },
            run_start,
            run_len,
        );
    }
}

fn apply_run_font(
    layout: &IDWriteTextLayout,
    custom: Option<&CustomFont>,
    start_position: u32,
    length: u32,
) {
    let Some(custom) = custom else {
        return;
    };
    let range = DWRITE_TEXT_RANGE {
        startPosition: start_position,
        length,
    };
    unsafe {
        let _ = layout.SetFontCollection(&custom.collection, range);
        let _ = layout.SetFontFamilyName(PCWSTR(custom.family.as_ptr()), range);
    }
}

fn create_layout(
    renderer: &TextRenderer,
    text: &str,
    px_size: f32,
    weight: TextWeight,
) -> Option<(IDWriteFactory, IDWriteTextLayout)> {
    if text.is_empty() || px_size <= 0.0 {
        return None;
    }
    let factory = dwrite_factory()?.clone();
    let format = get_or_create_text_format(&factory, &renderer.formats, px_size, weight)?;
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let layout = unsafe {
        factory
            .CreateTextLayout(&utf16, &format, 100_000.0, 100_000.0)
            .ok()?
    };
    apply_script_fonts(&layout, renderer, text);
    Some((factory, layout))
}

fn get_or_create_text_format(
    factory: &IDWriteFactory,
    cache: &Mutex<Vec<(u32, TextWeight, CachedTextFormat)>>,
    px_size: f32,
    weight: TextWeight,
) -> Option<IDWriteTextFormat> {
    let key = px_size.to_bits();
    {
        let guard = cache.lock_recover();
        if let Some((_, _, cached)) = guard
            .iter()
            .find(|(size_bits, cached_weight, _)| *size_bits == key && *cached_weight == weight)
        {
            return Some(cached.0.clone());
        }
    }
    let format = unsafe {
        factory
            .CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight.dwrite(),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                px_size,
                w!("zh-CN"),
            )
            .ok()?
    };
    unsafe {
        let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    }
    let mut guard = cache.lock_recover();
    if !guard
        .iter()
        .any(|(size_bits, cached_weight, _)| *size_bits == key && *cached_weight == weight)
    {
        if guard.len() >= 16 {
            guard.remove(0);
        }
        guard.push((key, weight, CachedTextFormat(format.clone())));
    }
    Some(format)
}

struct GlyphRunMask {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    alpha: Vec<u8>,
}

#[implement(IDWriteTextRenderer)]
struct GlyphCollector {
    factory: IDWriteFactory,
    runs: Rc<RefCell<Vec<GlyphRunMask>>>,
}

impl IDWritePixelSnapping_Impl for GlyphCollector_Impl {
    fn IsPixelSnappingDisabled(&self, _context: *const c_void) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn GetCurrentTransform(
        &self,
        _context: *const c_void,
        transform: *mut DWRITE_MATRIX,
    ) -> windows::core::Result<()> {
        unsafe {
            *transform = DWRITE_MATRIX {
                m11: 1.0,
                m12: 0.0,
                m21: 0.0,
                m22: 1.0,
                dx: 0.0,
                dy: 0.0,
            };
        }
        Ok(())
    }

    fn GetPixelsPerDip(&self, _context: *const c_void) -> windows::core::Result<f32> {
        Ok(1.0)
    }
}

impl IDWriteTextRenderer_Impl for GlyphCollector_Impl {
    fn DrawGlyphRun(
        &self,
        _context: *const c_void,
        baseline_origin_x: f32,
        baseline_origin_y: f32,
        measuring_mode: DWRITE_MEASURING_MODE,
        glyph_run: *const DWRITE_GLYPH_RUN,
        _glyph_run_description: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _client_drawing_effect: Ref<'_, IUnknown>,
    ) -> windows::core::Result<()> {
        let analysis = unsafe {
            self.factory.CreateGlyphRunAnalysis(
                glyph_run,
                1.0,
                None,
                DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                measuring_mode,
                baseline_origin_x,
                baseline_origin_y,
            )?
        };
        let bounds = unsafe { analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_CLEARTYPE_3x1)? };
        let w = bounds.right - bounds.left;
        let h = bounds.bottom - bounds.top;
        if w <= 0 || h <= 0 {
            return Ok(());
        }
        let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
        unsafe {
            analysis.CreateAlphaTexture(DWRITE_TEXTURE_CLEARTYPE_3x1, &bounds, &mut rgb)?;
        }
        let mut alpha = Vec::with_capacity((w as usize) * (h as usize));
        for &[r, g, b] in rgb.as_chunks::<3>().0 {
            let cov = ((u16::from(r) * 77 + u16::from(g) * 150 + u16::from(b) * 29) >> 8) as u8;
            alpha.push(cov);
        }
        self.runs.borrow_mut().push(GlyphRunMask {
            left: bounds.left,
            top: bounds.top,
            width: w as u32,
            height: h as u32,
            alpha,
        });
        Ok(())
    }

    fn DrawUnderline(
        &self,
        _context: *const c_void,
        _baseline_origin_x: f32,
        _baseline_origin_y: f32,
        _underline: *const DWRITE_UNDERLINE,
        _client_drawing_effect: Ref<'_, IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn DrawStrikethrough(
        &self,
        _context: *const c_void,
        _baseline_origin_x: f32,
        _baseline_origin_y: f32,
        _strikethrough: *const DWRITE_STRIKETHROUGH,
        _client_drawing_effect: Ref<'_, IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn DrawInlineObject(
        &self,
        _context: *const c_void,
        _origin_x: f32,
        _origin_y: f32,
        _inline_object: Ref<'_, IDWriteInlineObject>,
        _is_sideways: BOOL,
        _is_right_to_left: BOOL,
        _client_drawing_effect: Ref<'_, IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Measures single-line advance width using Windows DirectWrite system font fallback.
#[cfg(test)]
#[must_use]
pub fn measure_text(text: &str, px_size: f32, weight: TextWeight) -> f32 {
    TextRenderer::system().measure(text, px_size, weight)
}

/// Computes a visually centered baseline coordinate around `center_y`.
#[must_use]
pub fn centered_baseline(center_y: f32, px_size: f32) -> f32 {
    center_y + px_size * 0.35
}

/// Rasterizes `text` into a transient grayscale alpha mask with baseline metrics.
#[cfg(test)]
#[must_use]
pub fn rasterize_text(text: &str, px_size: f32, weight: TextWeight) -> Option<TextBitmap> {
    TextRenderer::system().rasterize(text, px_size, weight)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_and_rasterizes_latin_and_cjk() {
        let width_ascii = measure_text("Glide-Dock", 14.0, TextWeight::Regular);
        let width_cjk = measure_text("打开文件位置", 14.0, TextWeight::Regular);
        assert!(width_ascii > 30.0);
        assert!(width_cjk > 40.0);

        let bmp = rasterize_text("退出 Glide-Dock", 14.0, TextWeight::Semibold).expect("raster");
        assert!(bmp.width > 20 && bmp.height > 10);
        assert!(bmp.alpha.iter().any(|&a| a > 180));
        assert!(bmp.alpha.contains(&0));
    }

    #[test]
    fn empty_text_returns_zero_or_none() {
        assert_eq!(measure_text("", 14.0, TextWeight::Regular), 0.0);
        assert!(rasterize_text("", 14.0, TextWeight::Regular).is_none());
    }

    #[test]
    fn loads_and_rasterizes_custom_ttf_font() {
        let win_fonts =
            PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()))
                .join("Fonts");
        let font_path = win_fonts.join("segoeui.ttf");
        assert!(font_path.is_file(), "Windows Segoe UI font should exist");

        let renderer =
            TextRenderer::from_font_file(&font_path, "Segoe UI").expect("custom font loads");
        assert!(renderer.is_custom());
        assert!(renderer.measure("退出 Glide-Dock", 14.0, TextWeight::Semibold) > 50.0);
        let bmp = renderer
            .rasterize("设置...", 14.0, TextWeight::Regular)
            .expect("custom font rasterizes");
        assert!(bmp.width > 20 && bmp.height > 10);
        assert!(bmp.alpha.iter().any(|&a| a > 180));

        assert!(
            TextRenderer::from_font_file(&font_path.with_file_name("missing.ttf"), "Segoe UI")
                .is_none()
        );
    }

    #[test]
    fn loads_multi_weight_ttf_and_otf_paired_fonts() {
        let win_fonts =
            PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()))
                .join("Fonts");
        let zh_paths = [win_fonts.join("msyh.ttc"), win_fonts.join("simsun.ttc")]
            .into_iter()
            .filter(|path| path.is_file())
            .take(1)
            .collect::<Vec<_>>();
        let en_paths = [
            win_fonts.join("segoeui.ttf"),
            win_fonts.join("segoeuib.ttf"),
        ]
        .into_iter()
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
        assert!(!zh_paths.is_empty(), "system CJK font should exist");
        assert!(!en_paths.is_empty(), "system Latin font should exist");

        let paired = TextRenderer::from_paired_fonts(
            Some((&zh_paths, "Microsoft YaHei")),
            Some((&en_paths, "Segoe UI")),
            false,
        );
        assert!(paired.is_custom());
        let bmp = paired
            .rasterize("退出 Glide-Dock", 14.0, TextWeight::Semibold)
            .expect("paired zh+en rasterizes");
        assert!(bmp.width > 40 && bmp.height > 10);

        let follow =
            TextRenderer::from_paired_fonts(Some((&zh_paths, "Microsoft YaHei")), None, true);
        assert!(follow.measure("打开 Glide-Dock 设置", 14.0, TextWeight::Regular) > 60.0);
    }
}
