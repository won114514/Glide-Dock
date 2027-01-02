//! The material owns the active effect graph. Geometry follows the Dock on
//! each resize. The host brush stays attached to the same composition target
//! across preference, theme and DPI changes.

use super::GlassSpec;
use super::effects::{blur, composite, contrast, saturation, vibrancy};
use dock_core::liquid_glass::effective_bezel_px;
use dock_core::models::BackgroundStyle;
use windows::Graphics::Effects::{IGraphicsEffect, IGraphicsEffectSource};
use windows::UI::Color;
use windows::UI::Composition::{
    CompositionBackdropBrush, CompositionBrush, CompositionColorBrush,
    CompositionEffectFactoryLoadStatus, CompositionEffectSourceParameter,
    CompositionRoundedRectangleGeometry, CompositionVisualSurface, Compositor, ShapeVisual,
    SpriteVisual,
};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COMPOSITE_MODE_SOURCE_IN, D2D1_COMPOSITE_MODE_SOURCE_OUT, D2D1_COMPOSITE_MODE_SOURCE_OVER,
};
use windows::core::{HSTRING, Interface, Result};
use windows_numerics::{Vector2, Vector3};

const HOST: &str = "Backdrop";
const MASK: &str = "LensMask";
const INNER: &str = "InnerLight";
const SURROUND: &str = "Blur.StandardDeviation";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refraction {
    Soft,
    Standard,
    Precise,
}

impl Refraction {
    pub(super) fn select(enabled: bool, precise: bool) -> Self {
        match (enabled, precise) {
            (false, _) => Self::Soft,
            (true, false) => Self::Standard,
            (true, true) => Self::Precise,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct GraphKey {
    style: BackgroundStyle,
    scale: f32,
    precise: bool,
}

impl GraphKey {
    fn for_spec(spec: GlassSpec, mode: Refraction) -> Self {
        Self {
            style: spec.style,
            scale: spec.dpi_scale.clamp(0.5, 4.),
            precise: spec.style == BackgroundStyle::LiquidGlass && mode == Refraction::Precise,
        }
    }

    fn sigma(self) -> f32 {
        blur_sigma_for_style(self.style, self.scale)
    }
}

pub(super) fn blur_sigma_for_style(style: BackgroundStyle, dpi_scale: f32) -> f32 {
    let scale = dpi_scale.clamp(0.5, 4.0);
    let base = if style.uses_native_backdrop() {
        style.blur_radius_dip()
    } else {
        BackgroundStyle::Frosted.blur_radius_dip()
    };
    let (min_r, max_r) = match style {
        BackgroundStyle::Crystal => (2.0, 24.0),
        _ => (4.0, 48.0),
    };
    let r = (base * scale).round().clamp(min_r, max_r);
    (r * (r + 1.0)).sqrt()
}

// The off-tree surface stores only the shape of the lens. The background
// itself is sampled exclusively by the compositor.

struct LensMask {
    fill: CompositionColorBrush,
    shape: ShapeVisual,
    rect: CompositionRoundedRectangleGeometry,
    surface: CompositionVisualSurface,
    brush: CompositionBrush,
}

impl LensMask {
    fn new(compositor: &Compositor) -> Result<Self> {
        let shape = compositor.CreateShapeVisual()?;
        let rect = compositor.CreateRoundedRectangleGeometry()?;
        let sprite = compositor.CreateSpriteShapeWithGeometry(&rect)?;
        let fill = compositor.CreateColorBrushWithColor(Color {
            A: 255,
            R: 255,
            G: 255,
            B: 255,
        })?;
        sprite.SetFillBrush(&fill)?;
        shape.Shapes()?.Append(&sprite)?;
        let surface = compositor.CreateVisualSurface()?;
        surface.SetSourceVisual(&shape)?;
        let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?.cast()?;
        Ok(Self {
            fill,
            shape,
            rect,
            surface,
            brush,
        })
    }

    fn resize_inset(&self, spec: GlassSpec, inset: f32) -> Result<()> {
        let w = spec.width.max(1) as f32;
        let h = spec.height.max(1) as f32;
        let r = (spec.radius.min(w.min(h) * 0.5) - inset).max(0.);
        let size = Vector2::new(w, h);
        self.shape.SetSize(size)?;
        self.surface.SetSourceSize(size)?;
        self.rect.SetOffset(Vector2::new(inset, inset))?;
        self.rect
            .SetSize(Vector2::new(w - 2. * inset, h - 2. * inset))?;
        self.rect.SetCornerRadius(Vector2::new(r, r))
    }
}

fn input(name: &str) -> Result<IGraphicsEffectSource> {
    CompositionEffectSourceParameter::Create(&HSTRING::from(name))?.cast()
}

// Bind all sources before the brush is eligible for display. Each pass fits
// within Composition's effect graph limits.
fn compile(
    compositor: &Compositor,
    effect: &IGraphicsEffect,
    sources: &[(&str, &CompositionBrush)],
    adjustable: bool,
) -> Result<CompositionBrush> {
    let factory = if adjustable {
        let properties =
            windows_collections::IIterable::<HSTRING>::from(vec![HSTRING::from(SURROUND)]);
        compositor.CreateEffectFactoryWithProperties(effect, &properties)?
    } else {
        compositor.CreateEffectFactory(effect)?
    };
    match factory.LoadStatus()? {
        CompositionEffectFactoryLoadStatus::Success
        | CompositionEffectFactoryLoadStatus::Pending => {}
        status => {
            tracing::debug!(?status, reason = ?factory.ExtendedError().ok(), "glass effect rejected");
            return Err(E_INVALIDARG.into());
        }
    }
    let brush = factory.CreateBrush()?;
    for &(name, source) in sources {
        brush.SetSourceParameter(&HSTRING::from(name), source)?;
    }
    brush.cast()
}

enum Filter {
    Plain,
    Uniform { dark: bool },
    Single(LensMask),
    Split { field: LensMask, lip: LensMask },
}

impl Filter {
    fn resize(&self, spec: GlassSpec) -> Result<()> {
        let w = spec.width.max(1) as f32;
        let h = spec.height.max(1) as f32;
        match self {
            Self::Single(mask) => {
                let inset = (4.5 * spec.dpi_scale.clamp(0.5, 4.)).min(w.min(h) * 0.22);
                mask.resize_inset(spec, inset)
            }
            Self::Split { field, lip } => {
                let bezel = effective_bezel_px(w, h, spec.dpi_scale);
                field.resize_inset(spec, bezel * (7.5 / 18.))?;
                lip.resize_inset(spec, bezel * (3.5 / 18.))
            }
            _ => Ok(()),
        }
    }
}

struct Graph<'a> {
    compositor: &'a Compositor,
    host: CompositionBrush,
    key: GraphKey,
}

impl Graph<'_> {
    fn build(&self, dark: bool) -> Result<(CompositionBrush, Filter)> {
        let key = self.key;
        if key.style == BackgroundStyle::LiquidGlass {
            if key.precise {
                match self.lens(true) {
                    Ok(graph) => return Ok(graph),
                    Err(error) => {
                        tracing::warn!(%error, "precise lens unavailable, trying shared mask")
                    }
                }
            }
            if let Ok(graph) = self.lens(false) {
                return Ok(graph);
            }
            // Older desktops may not support an off-tree visual surface.
            if let Ok(brush) = self.uniform(dark) {
                return Ok((brush, Filter::Uniform { dark }));
            }
        }
        let base = blur("Blur", key.sigma(), input(HOST)?);
        let color = saturation(key.style.saturation(), base.cast()?);
        let sources = [(HOST, &self.host)];
        let brush = compile(self.compositor, &color, &sources, false)
            .or_else(|_| compile(self.compositor, &base, &sources, false))?;
        Ok((brush, Filter::Plain))
    }

    fn uniform(&self, dark: bool) -> Result<CompositionBrush> {
        let near = blur("Blur", self.key.sigma(), input(HOST)?);
        let wide = blur("Surround", 24. * self.key.scale, input(HOST)?);
        let local = contrast(0.90, near.cast()?, wide.cast()?);
        let color = saturation(self.key.style.saturation(), local.cast()?);
        let effect = vibrancy(dark, color.cast()?);
        compile(self.compositor, &effect, &[(HOST, &self.host)], true)
    }

    fn lens(&self, precise: bool) -> Result<(CompositionBrush, Filter)> {
        let scale = self.key.scale;
        let sigma = self.key.sigma();
        let (body, depth, feather, surround, gain) = if precise {
            (4. * scale, 15. * scale, 4.1 * scale, 14. * scale, 5.6)
        } else {
            (sigma, 16. * scale, 2.5 * scale, 2.8 * sigma, 4.2)
        };
        let compositor = self.compositor;
        let field = LensMask::new(compositor)?;
        let lip = precise.then(|| LensMask::new(compositor)).transpose()?;

        // The body is the input to both optical paths. A single contrast
        // correction at the end avoids amplifying 8-bit banding.
        let smooth = blur("Body", body, input(HOST)?);
        let color = saturation(self.key.style.saturation(), smooth.cast()?);
        let base = compile(compositor, &color, &[(HOST, &self.host)], false)?;

        // Clip first, then blur. At the edge, the interior contributes more
        // color. A separate shoulder mask makes the precise rim narrower.
        let inset = composite(
            "InnerField",
            D2D1_COMPOSITE_MODE_SOURCE_IN,
            input(MASK)?,
            input(HOST)?,
        );
        let bent = blur("Lip", depth, inset.cast()?);
        let inner = compile(
            compositor,
            &bent,
            &[(HOST, &base), (MASK, &field.brush)],
            false,
        )?;

        let fade = blur("Feather", feather, input(MASK)?);
        let rim = composite(
            "Rim",
            D2D1_COMPOSITE_MODE_SOURCE_OUT,
            fade.cast()?,
            input(INNER)?,
        );
        let near = composite(
            "Bend",
            D2D1_COMPOSITE_MODE_SOURCE_OVER,
            input(HOST)?,
            rim.cast()?,
        );
        let wide = blur("Blur", surround, input(HOST)?);
        let local = contrast(gain, near.cast()?, wide.cast()?);
        let mask = lip.as_ref().unwrap_or(&field);
        let brush = compile(
            compositor,
            &local,
            &[(HOST, &base), (MASK, &mask.brush), (INNER, &inner)],
            !precise,
        )?;
        let filter = match lip {
            Some(lip) => Filter::Split { field, lip },
            None => Filter::Single(field),
        };
        Ok((brush, filter))
    }
}

pub(super) struct Material {
    key: GraphKey,
    requested: Refraction,
    brush: CompositionBrush,
    filter: Filter,
}

impl Material {
    pub(super) fn new(
        compositor: &Compositor,
        host: &CompositionBackdropBrush,
        spec: GlassSpec,
        requested: Refraction,
    ) -> Result<Self> {
        let key = GraphKey::for_spec(spec, requested);
        let graph = Graph {
            compositor,
            host: host.cast()?,
            key,
        };
        let (brush, filter) = graph.build(spec.dark)?;
        filter.resize(spec)?;
        Ok(Self {
            key,
            requested,
            brush,
            filter,
        })
    }

    pub(super) fn style(&self) -> BackgroundStyle {
        self.key.style
    }

    pub(super) fn requested(&self) -> Refraction {
        self.requested
    }

    pub(super) fn attach(&self, visual: &SpriteVisual) -> Result<()> {
        // DWM may cull changes behind a fully opaque liquid sprite. This
        // difference is less than 0.026 of one 8-bit channel level.
        let liquid = self.key.style == BackgroundStyle::LiquidGlass;
        visual.SetOpacity(if liquid { 0.9999 } else { 1.0 })?;
        self.configure(visual, self.requested)?;
        visual.SetBrush(&self.brush)?;
        if matches!(self.filter, Filter::Split { .. }) {
            tracing::info!("compositor refraction active");
        }
        Ok(())
    }

    fn configure(&self, visual: &SpriteVisual, mode: Refraction) -> Result<()> {
        let live = mode != Refraction::Soft;
        let sigma = self.key.sigma();
        let amount = match &self.filter {
            Filter::Single(mask) => {
                // VisualSurface ignores opacity on its root. Use the fill
                // alpha so every pass observes the same coverage.
                mask.fill.SetColor(Color {
                    A: if live { 255 } else { 0 },
                    R: 255,
                    G: 255,
                    B: 255,
                })?;
                Some(sigma * if live { 2.8 } else { 1.8 })
            }
            Filter::Uniform { .. } => Some(if live { sigma } else { sigma * 1.5 }),
            _ => None,
        };
        if let Some(amount) = amount {
            self.brush
                .Properties()?
                .InsertScalar(&HSTRING::from(SURROUND), amount)?;
        }
        let (sx, sy) = if live && matches!(self.filter, Filter::Uniform { .. }) {
            (1.045, 1.14)
        } else {
            (1., 1.)
        };
        visual.SetScale(Vector3::new(sx, sy, 1.))?;
        visual.SetRelativeOffsetAdjustment(Vector3::new((1. - sx) * 0.5, (1. - sy) * 0.5, 0.))
    }

    pub(super) fn update(
        &mut self,
        compositor: &Compositor,
        host: &CompositionBackdropBrush,
        visual: &SpriteVisual,
        spec: GlassSpec,
        requested: Refraction,
        resized: bool,
    ) -> Result<()> {
        let key = GraphKey::for_spec(spec, requested);
        let matrix_changed = matches!(self.filter, Filter::Uniform { dark } if dark != spec.dark);
        if key != self.key || matrix_changed {
            let next = Self::new(compositor, host, spec, requested)?;
            if let Err(error) = next.attach(visual) {
                let _ = self.attach(visual);
                return Err(error);
            }
            *self = next;
            return Ok(());
        }
        if resized {
            self.filter.resize(spec)?;
        }
        if self.requested != requested {
            if self.key.style == BackgroundStyle::LiquidGlass
                && let Err(error) = self.configure(visual, requested)
            {
                let _ = self.configure(visual, self.requested);
                return Err(error);
            }
            self.requested = requested;
        }
        Ok(())
    }
}

#[cfg(test)]
impl Material {
    pub(super) fn verify_lens(&self, mode: Refraction, width: u32) {
        assert_eq!(self.requested, mode);
        match (&self.filter, mode) {
            (Filter::Single(mask), Refraction::Soft | Refraction::Standard) => {
                let mut sigma = 0.;
                self.brush
                    .Properties()
                    .unwrap()
                    .TryGetScalar(&HSTRING::from(SURROUND), &mut sigma)
                    .unwrap();
                let live = mode == Refraction::Standard;
                let expected = self.key.sigma() * if live { 2.8 } else { 1.8 };
                assert!((sigma - expected).abs() < 0.01);
                assert_eq!(mask.fill.Color().unwrap().A > 0, live);
                assert_eq!(mask.surface.SourceSize().unwrap().X, width as f32);
            }
            (Filter::Split { field, lip }, Refraction::Precise) => {
                assert_eq!(field.surface.SourceSize().unwrap().X, width as f32);
                assert_eq!(lip.surface.SourceSize().unwrap().X, width as f32);
                assert!(field.rect.Offset().unwrap().X > lip.rect.Offset().unwrap().X);
            }
            _ => panic!("requested lens {mode:?} was not attached"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn material_key_tracks_only_compiled_properties() {
        let mut spec = GlassSpec {
            x: 120,
            y: 510,
            width: 420,
            height: 84,
            radius: 26.,
            style: BackgroundStyle::LiquidGlass,
            dark: true,
            opacity: 0.2,
            dpi_scale: 1.25,
            clip_bottom_px: None,
        };
        assert_eq!(Refraction::select(false, true), Refraction::Soft);
        let basic = GraphKey::for_spec(spec, Refraction::Standard);
        let precise = GraphKey::for_spec(spec, Refraction::Precise);
        assert_ne!(basic, precise);
        spec.x += 20;
        spec.width += 72;
        spec.dark = false;
        spec.opacity = 0.7;
        spec.radius = 20.;
        spec.clip_bottom_px = Some(20);
        assert_eq!(GraphKey::for_spec(spec, Refraction::Soft), basic);
        assert_eq!(GraphKey::for_spec(spec, Refraction::Precise), precise);
        spec.dpi_scale = 1.26;
        assert_ne!(GraphKey::for_spec(spec, Refraction::Precise), precise);
        spec.style = BackgroundStyle::Crystal;
        assert_eq!(
            GraphKey::for_spec(spec, Refraction::Precise),
            GraphKey::for_spec(spec, Refraction::Soft)
        );
    }
}
