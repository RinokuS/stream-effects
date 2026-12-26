use super::{Commit, Content, Outcome, Size, windows::Surface};
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl,
};
use windows::UI::Color;
use windows::UI::Composition::{
    CompositionEffectBrush, CompositionEffectFactory,
    CompositionEffectFactoryLoadStatus as LoadStatus, CompositionEffectSourceParameter, Compositor,
    SpriteVisual,
};
use windows::UI::ViewManagement::UISettings;
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, E_UNEXPECTED};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, Common::D2D1_BORDER_MODE_HARD, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
};
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    GRAPHICS_EFFECT_PROPERTY_MAPPING, IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl,
};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Result, implement};
use windows_future::{AsyncStatus, IAsyncAction};
use windows_numerics::Vector2;

const UNAVAILABLE: &str = "Отказ: недоступно системное размытие, проверьте прозрачность Windows";
const SOURCE: &str = "Backdrop";
const FILTER_ERROR: &str = "Отказ: не удалось подготовить фильтр GaussianBlur для фона окна";

// Windows Composition запрашивает описание фильтра Direct2D, не сами пиксели.
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Gaussian {
    source: CompositionEffectSourceParameter,
}

impl IGraphicsEffectSource_Impl for Gaussian_Impl {}

impl IGraphicsEffect_Impl for Gaussian_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok("Blur".into())
    }

    fn SetName(&self, _: &HSTRING) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for Gaussian_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1GaussianBlur)
    }

    fn GetNamedPropertyMapping(
        &self,
        _: &PCWSTR,
        _: *mut u32,
        _: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        // Нет анимируемых свойств, все параметры заданы по индексу.
        Err(E_INVALIDARG.into())
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(3)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        match index {
            0 => PropertyValue::CreateSingle(18.0),
            1 => PropertyValue::CreateUInt32(D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32),
            2 => PropertyValue::CreateUInt32(D2D1_BORDER_MODE_HARD.0 as u32),
            _ => return Err(E_INVALIDARG.into()),
        }?
        .cast()
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index != 0 {
            return Err(E_INVALIDARG.into());
        }
        self.source.cast()
    }
}

fn gaussian() -> Result<IGraphicsEffect> {
    Ok(Gaussian {
        source: CompositionEffectSourceParameter::Create(&SOURCE.into())?,
    }
    .into())
}

fn checked<T>(surface: &Surface, step: &str, result: Result<T>) -> Outcome<T> {
    result.map_err(|error| {
        surface.diagnostics.report(format_args!(
            "GaussianBlur: {step}, HRESULT=0x{:08X}",
            error.code().0
        ));
        FILTER_ERROR
    })
}

fn blur_brush(surface: &Surface) -> Outcome<(CompositionEffectFactory, CompositionEffectBrush)> {
    let compositor = &surface.compositor;
    let effect = checked(
        surface,
        "CompositionEffectSourceParameter.Create",
        gaussian(),
    )?;
    let factory = checked(
        surface,
        "CreateEffectFactory",
        compositor.CreateEffectFactory(&effect),
    )?;
    let brush = checked(surface, "CreateBrush", factory.CreateBrush())?;
    let backdrop = checked(
        surface,
        "CreateHostBackdropBrush",
        compositor.CreateHostBackdropBrush(),
    )?;
    checked(
        surface,
        "SetSourceParameter",
        brush.SetSourceParameter(&SOURCE.into(), &backdrop),
    )?;
    Ok((factory, brush))
}

fn add_marker(compositor: &Compositor, sprite: &SpriteVisual) -> Result<()> {
    let marker = compositor.CreateSpriteVisual()?;
    let brush = compositor.CreateColorBrushWithColor(Color {
        A: 255,
        R: 255,
        G: 0,
        B: 102,
    })?;
    marker.SetBrush(&brush)?;
    marker.SetSize(dimensions((32, 32)))?;
    sprite.Children()?.InsertAtTop(&marker)
}

fn commit_finished(action: &IAsyncAction) -> Result<bool> {
    let status = action.Status()?;
    if status == AsyncStatus::Started {
        return Ok(false);
    }
    action.GetResults()?;
    if status != AsyncStatus::Completed {
        action.ErrorCode()?.ok()?;
        return Err(E_UNEXPECTED.into());
    }
    Ok(true)
}

pub(super) struct Blur {
    commit: Commit<IAsyncAction>,
    mounted: Option<(UISettings, SpriteVisual, CompositionEffectFactory)>,
}

impl Blur {
    pub(super) fn new(debug: bool) -> Self {
        Self {
            commit: Commit::new(debug),
            mounted: None,
        }
    }
}

fn dimensions((width, height): Size) -> Vector2 {
    Vector2 {
        X: width as f32,
        Y: height as f32,
    }
}

impl Content<Surface> for Blur {
    fn mount(&mut self, surface: &Surface, size: Size) -> Outcome {
        let settings = UISettings::new().map_err(|_| UNAVAILABLE)?;
        if !settings.AdvancedEffectsEnabled().unwrap_or(false) {
            return Err(UNAVAILABLE);
        }
        surface.enable_backdrop().map_err(|_| UNAVAILABLE)?;
        let sprite = surface
            .compositor
            .CreateSpriteVisual()
            .map_err(|_| UNAVAILABLE)?;
        let (factory, brush) = blur_brush(surface)?;
        checked(surface, "SetBrush", sprite.SetBrush(&brush))?;
        sprite.SetSize(dimensions(size)).map_err(|_| UNAVAILABLE)?;
        if matches!(self.commit, Commit::Request) {
            add_marker(&surface.compositor, &sprite)
                .map_err(|_| "Отказ: не удалось создать малиновую метку")?;
        }
        surface.target.SetRoot(&sprite).map_err(|_| UNAVAILABLE)?;
        let root = surface
            .target
            .Root()
            .and_then(|v| v.cast::<SpriteVisual>())
            .map_err(|_| UNAVAILABLE)?;
        let mounted = root
            .Brush()
            .and_then(|b| b.cast::<CompositionEffectBrush>())
            .map_err(|_| UNAVAILABLE)?;
        if root != sprite || mounted != brush || !sprite.IsVisible().unwrap_or(false) {
            return Err(UNAVAILABLE);
        }
        self.mounted = Some((settings, sprite, factory));
        Ok(())
    }

    fn ready(&mut self, surface: &Surface) -> Outcome<bool> {
        let (settings, _, factory) = self.mounted.as_ref().ok_or(UNAVAILABLE)?;
        match checked(surface, "LoadStatus", factory.LoadStatus())? {
            LoadStatus::Success if !settings.AdvancedEffectsEnabled().unwrap_or(false) => {
                Err(UNAVAILABLE)
            }
            LoadStatus::Success => Ok(true),
            LoadStatus::Pending => Ok(false),
            status => {
                let log = &surface.diagnostics;
                log.report(format_args!("GaussianBlur: LoadStatus={}", status.0));
                let code = checked(surface, "ExtendedError", factory.ExtendedError())?;
                log.report(format_args!(
                    "GaussianBlur: ExtendedError HRESULT=0x{:08X}",
                    code.0
                ));
                Err(FILTER_ERROR)
            }
        }
    }

    fn update(&mut self, surface: &Surface, size: Size, _: std::time::Duration) -> Outcome {
        let (settings, sprite, _) = self.mounted.as_ref().ok_or(UNAVAILABLE)?;
        if !settings.AdvancedEffectsEnabled().unwrap_or(false) {
            return Err("Прервано: недоступна прозрачность Windows");
        }
        let size = dimensions(size);
        if sprite.Size().map_err(|_| UNAVAILABLE)? != size {
            sprite.SetSize(size).map_err(|_| UNAVAILABLE)?;
        }
        self.commit.update(
            &surface.diagnostics,
            || {
                surface
                    .compositor
                    .RequestCommitAsync()
                    .map_err(|e| e.code().0)
            },
            |action| commit_finished(action).map_err(|e| e.code().0),
        )
    }
}

#[test]
fn compositor_receives_a_nonzero_gaussian_filter_with_the_host_input() {
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    // SAFETY: отдельный тестовый поток; COM-ссылки освобождаются до RoUninitialize.
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED).unwrap();
        {
            let effect = gaussian().unwrap();
            let graph: IGraphicsEffectD2D1Interop = effect.cast().unwrap();
            assert_eq!(graph.GetEffectId().unwrap(), CLSID_D2D1GaussianBlur);
            assert_eq!(graph.GetSourceCount().unwrap(), 1);
            let source: CompositionEffectSourceParameter =
                graph.GetSource(0).unwrap().cast().unwrap();
            assert_eq!(source.Name().unwrap(), "Backdrop");
            assert!(graph.GetProperty(0).unwrap().GetSingle().unwrap() > 0.0);
            assert_eq!(graph.GetProperty(2).unwrap().GetUInt32().unwrap(), 1);
            assert!(graph.GetSource(1).is_err());
        }
        RoUninitialize();
    }
}
