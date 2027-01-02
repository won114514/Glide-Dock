//! Direct2D nodes exposed to Windows.UI.Composition. All nodes share one
//! interop implementation, with their properties in native Direct2D order.

use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl,
};
use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BORDER_MODE_HARD, D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED, D2D1_COMPOSITE_MODE,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1ArithmeticComposite, CLSID_D2D1ColorMatrix, CLSID_D2D1Composite,
    CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
};
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    GRAPHICS_EFFECT_PROPERTY_MAPPING, GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT,
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl,
};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Result, implement};

enum Operation {
    Blur(f32),
    Saturation(f32),
    Composite(D2D1_COMPOSITE_MODE),
    Contrast(f32),
    Vibrancy([f32; 20]),
}

impl Operation {
    fn properties(&self) -> &'static [&'static str] {
        match self {
            Self::Blur(_) => &["StandardDeviation", "Optimization", "BorderMode"],
            Self::Saturation(_) => &["Saturation"],
            Self::Composite(_) => &["Mode"],
            Self::Contrast(_) => &["Coefficients", "ClampOutput"],
            Self::Vibrancy(_) => &["ColorMatrix", "AlphaMode", "ClampOutput"],
        }
    }

    fn node(
        self,
        name: &str,
        first: IGraphicsEffectSource,
        second: Option<IGraphicsEffectSource>,
    ) -> IGraphicsEffect {
        Node {
            name: HSTRING::from(name),
            operation: self,
            first,
            second,
        }
        .into()
    }
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Node {
    name: HSTRING,
    operation: Operation,
    first: IGraphicsEffectSource,
    second: Option<IGraphicsEffectSource>,
}

impl IGraphicsEffectSource_Impl for Node_Impl {}

impl IGraphicsEffect_Impl for Node_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.clone())
    }

    fn SetName(&self, _: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for Node_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(match &self.operation {
            Operation::Blur(_) => CLSID_D2D1GaussianBlur,
            Operation::Saturation(_) => CLSID_D2D1Saturation,
            Operation::Composite(_) => CLSID_D2D1Composite,
            Operation::Contrast(_) => CLSID_D2D1ArithmeticComposite,
            Operation::Vibrancy(_) => CLSID_D2D1ColorMatrix,
        })
    }

    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        if name.is_null() || index.is_null() || mapping.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: The incoming name is a WinRT null-terminated string.
        let prop = String::from_utf16_lossy(unsafe { name.as_wide() });
        let prop = if prop == "BlurAmount" {
            "StandardDeviation"
        } else {
            &prop
        };
        let offset = self
            .operation
            .properties()
            .iter()
            .position(|&name| name == prop)
            .ok_or(E_INVALIDARG)?;
        // SAFETY: Direct2D supplied both non-null out parameters above.
        unsafe {
            *index = offset as u32;
            *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
        }
        Ok(())
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(self.operation.properties().len() as u32)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        use Operation::*;
        let value = match (&self.operation, index) {
            (Blur(sigma), 0) => PropertyValue::CreateSingle(*sigma)?,
            (Blur(_), 1) => {
                PropertyValue::CreateUInt32(D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32)?
            }
            (Blur(_), 2) => PropertyValue::CreateUInt32(D2D1_BORDER_MODE_HARD.0 as u32)?,
            (Saturation(amount), 0) => PropertyValue::CreateSingle(*amount)?,
            (Composite(mode), 0) => PropertyValue::CreateUInt32(mode.0 as u32)?,
            // The coefficients sum to one to preserve uniform backgrounds.
            (Contrast(gain), 0) => PropertyValue::CreateSingleArray(&[0., 1. + *gain, -*gain, 0.])?,
            (Vibrancy(matrix), 0) => PropertyValue::CreateSingleArray(matrix)?,
            (Vibrancy(_), 1) => {
                PropertyValue::CreateUInt32(D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED.0 as u32)?
            }
            (Contrast(_), 1) | (Vibrancy(_), 2) => PropertyValue::CreateBoolean(true)?,
            _ => return Err(E_INVALIDARG.into()),
        };
        value.cast()
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        match index {
            0 => Ok(self.first.clone()),
            1 => self.second.clone().ok_or_else(|| E_INVALIDARG.into()),
            _ => Err(E_INVALIDARG.into()),
        }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(if self.second.is_some() { 2 } else { 1 })
    }
}

pub(super) fn blur(name: &str, sigma: f32, source: IGraphicsEffectSource) -> IGraphicsEffect {
    Operation::Blur(sigma).node(name, source, None)
}

pub(super) fn saturation(amount: f32, source: IGraphicsEffectSource) -> IGraphicsEffect {
    Operation::Saturation(amount).node("Saturation", source, None)
}

pub(super) fn composite(
    name: &str,
    mode: D2D1_COMPOSITE_MODE,
    destination: IGraphicsEffectSource,
    source: IGraphicsEffectSource,
) -> IGraphicsEffect {
    Operation::Composite(mode).node(name, destination, Some(source))
}

pub(super) fn contrast(
    gain: f32,
    near: IGraphicsEffectSource,
    wide: IGraphicsEffectSource,
) -> IGraphicsEffect {
    Operation::Contrast(gain).node("LocalContrast", near, Some(wide))
}

pub(super) fn vibrancy(dark: bool, source: IGraphicsEffectSource) -> IGraphicsEffect {
    let (s, bias) = if dark { (1.04, -0.020) } else { (1.03, -0.008) };
    let matrix = [
        s, 0., 0., 0., 0., s, 0., 0., 0., 0., s, 0., 0., 0., 0., 1., bias, bias, bias, 0.,
    ];
    Operation::Vibrancy(matrix).node("Vibrancy", source, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::models::BackgroundStyle;
    use windows::Foundation::PropertyType;

    #[implement(IGraphicsEffectSource)]
    struct DummySource;

    impl IGraphicsEffectSource_Impl for DummySource_Impl {}

    #[test]
    fn interop_effects_expose_expected_d2d_ids_and_properties() {
        let dummy_source: IGraphicsEffectSource = DummySource.into();

        let blur_interop: IGraphicsEffectD2D1Interop =
            blur("Blur", 18.5, dummy_source).cast().unwrap();

        unsafe {
            assert_eq!(
                blur_interop.GetEffectId().expect("blur id"),
                CLSID_D2D1GaussianBlur
            );
            assert_eq!(blur_interop.GetPropertyCount().expect("prop count"), 3);
            assert_eq!(blur_interop.GetSourceCount().expect("src count"), 1);

            let p0 = blur_interop.GetProperty(0).expect("sigma");
            assert_eq!(p0.Type().expect("type"), PropertyType::Single);
            assert!((p0.GetSingle().expect("val") - 18.5).abs() < 1e-4);

            let p1 = blur_interop.GetProperty(1).expect("opt");
            assert_eq!(p1.Type().expect("type"), PropertyType::UInt32);
            assert_eq!(
                p1.GetUInt32().expect("val"),
                D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32
            );

            let p2 = blur_interop.GetProperty(2).expect("border");
            assert_eq!(p2.Type().expect("type"), PropertyType::UInt32);
            assert_eq!(p2.GetUInt32().expect("val"), D2D1_BORDER_MODE_HARD.0 as u32);
        }

        let blur_as_source: IGraphicsEffectSource = blur_interop.cast().expect("source");
        let sat_interop: IGraphicsEffectD2D1Interop =
            saturation(BackgroundStyle::Frosted.saturation(), blur_as_source)
                .cast()
                .unwrap();

        unsafe {
            assert_eq!(
                sat_interop.GetEffectId().expect("sat id"),
                CLSID_D2D1Saturation
            );
            assert_eq!(sat_interop.GetPropertyCount().expect("prop count"), 1);
            assert_eq!(sat_interop.GetSourceCount().expect("src count"), 1);
            let p0 = sat_interop.GetProperty(0).expect("sat");
            assert_eq!(p0.Type().expect("type"), PropertyType::Single);
            assert!(
                (p0.GetSingle().expect("val") - BackgroundStyle::Frosted.saturation()).abs() < 1e-4
            );
        }

        let local: IGraphicsEffectD2D1Interop =
            contrast(4.2, DummySource.into(), DummySource.into())
                .cast()
                .unwrap();
        unsafe {
            assert_eq!(local.GetEffectId().unwrap(), CLSID_D2D1ArithmeticComposite);
            assert_eq!(local.GetSourceCount().unwrap(), 2);
            assert_ne!(local.GetSource(0).unwrap(), local.GetSource(1).unwrap());
            assert!(local.GetSource(2).is_err());
            let mut values = windows::core::Array::new();
            local
                .GetProperty(0)
                .unwrap()
                .GetSingleArray(&mut values)
                .unwrap();
            assert_eq!(values.len(), 4);
            assert_eq!((values[0], values[3]), (0., 0.));
            assert!(values[1] > 1. && (values[1] + values[2] - 1.).abs() < 1e-5);
            assert!(local.GetProperty(1).unwrap().GetBoolean().unwrap());
        }

        let matrix_interop: IGraphicsEffectD2D1Interop =
            vibrancy(true, DummySource.into()).cast().unwrap();
        unsafe {
            assert_eq!(
                matrix_interop.GetEffectId().expect("matrix id"),
                CLSID_D2D1ColorMatrix
            );
            assert_eq!(matrix_interop.GetPropertyCount().expect("prop count"), 3);
            assert_eq!(matrix_interop.GetSourceCount().expect("src count"), 1);
            let p0 = matrix_interop.GetProperty(0).expect("matrix");
            assert_eq!(p0.Type().expect("type"), PropertyType::SingleArray);
            let mut arr = windows::core::Array::new();
            p0.GetSingleArray(&mut arr).expect("matrix values");
            assert_eq!(arr.len(), 20);
            assert!(arr[0] >= 1.0 && arr[16] <= 0.0);
            assert_eq!((arr[15], arr[19]), (1.0, 0.0));
            let p1 = matrix_interop.GetProperty(1).expect("alpha mode");
            assert_eq!(p1.Type().expect("type"), PropertyType::UInt32);
            let p2 = matrix_interop.GetProperty(2).expect("clamp");
            assert_eq!(p2.Type().expect("type"), PropertyType::Boolean);
            assert!(p2.GetBoolean().expect("clamp true"));
        }
    }
}
