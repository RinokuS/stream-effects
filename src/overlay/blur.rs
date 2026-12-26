use super::{Content, Outcome, Size, windows::Surface};
use windows::UI::{Composition::SpriteVisual, ViewManagement::UISettings};
use windows::core::Interface;
use windows_numerics::Vector2;

const UNAVAILABLE: &str = "Отказ: недоступно системное размытие, проверьте прозрачность Windows";

#[derive(Default)]
pub(super) struct Blur {
    mounted: Option<(UISettings, SpriteVisual)>,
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
        let brush = surface
            .compositor
            .CreateHostBackdropBrush()
            .map_err(|_| UNAVAILABLE)?;
        sprite.SetBrush(&brush).map_err(|_| UNAVAILABLE)?;
        sprite.SetSize(dimensions(size)).map_err(|_| UNAVAILABLE)?;
        surface.target.SetRoot(&sprite).map_err(|_| UNAVAILABLE)?;
        let root = surface
            .target
            .Root()
            .and_then(|v| v.cast::<SpriteVisual>())
            .map_err(|_| UNAVAILABLE)?;
        if root != sprite || sprite.Brush().is_err() || !sprite.IsVisible().unwrap_or(false) {
            return Err(UNAVAILABLE);
        }
        self.mounted = Some((settings, sprite));
        Ok(())
    }

    fn update(&mut self, size: Size, _: std::time::Duration) -> Outcome {
        let (settings, sprite) = self.mounted.as_ref().ok_or(UNAVAILABLE)?;
        if !settings.AdvancedEffectsEnabled().unwrap_or(false) {
            return Err("Прервано: недоступна прозрачность Windows");
        }
        let size = dimensions(size);
        if sprite.Size().map_err(|_| UNAVAILABLE)? != size {
            sprite.SetSize(size).map_err(|_| UNAVAILABLE)?;
        }
        Ok(())
    }
}
