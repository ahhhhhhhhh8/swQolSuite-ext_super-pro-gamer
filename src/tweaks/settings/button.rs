use crate::tweaks::{Defaults, TweakBuilder};

use super::{Setting, SettingImpl};

/// A one-shot action button. Unlike the other settings it has no meaningful persisted
/// state (`config_key` is never set, so nothing is saved or loaded) — clicking it just
/// fires `on_click` once.
pub struct ButtonBuilder<'b, 'r> {
    tweak_builder: &'r mut TweakBuilder<'b>,
    button: Button,
}

impl<'b, 'r> ButtonBuilder<'b, 'r> {
    #[must_use]
    pub fn new(tweak_builder: &'r mut TweakBuilder<'b>, label: impl Into<String>) -> Self {
        Self {
            tweak_builder,
            button: Button {
                label: label.into(),
                tooltip: String::new(),
                on_click: None,
                disabled_predicate: None,
            },
        }
    }

    #[must_use]
    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        let mut tooltip: String = tooltip.into();
        if !tooltip.ends_with('\n') {
            tooltip = format!("{tooltip}\n");
        }
        self.button.tooltip = tooltip;
        self
    }

    #[must_use]
    pub fn on_click(mut self, callback: impl FnMut() + Send + Sync + 'static) -> Self {
        self.button.on_click = Some(Box::new(callback));
        self
    }

    /// Grey out / disable the button when `predicate` returns `true`.
    #[must_use]
    pub fn disabled_when(mut self, predicate: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.button.disabled_predicate = Some(Box::new(predicate));
        self
    }

    pub fn build(self) -> anyhow::Result<()> {
        self.tweak_builder
            .add_setting(Setting::new(self.button, Defaults::new(false, false), None))
    }
}

pub struct Button {
    label: String,
    tooltip: String,
    on_click: Option<Box<dyn FnMut() + Send + Sync>>,
    disabled_predicate: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

impl SettingImpl<bool> for Button {
    // IMPORTANT: this must stay a no-op. The settings framework calls `Setting::set` (and
    // so this) on its own during setup — `add_setting` calls `reset_to_default` immediately
    // on every registration, and would-be config loading would too — which is not a click.
    // Firing `on_click` from here made every button's action run once, for every button, the
    // moment the mod loaded. The only real click lives in `render` below.
    fn set(&mut self, _value: bool) -> anyhow::Result<()> {
        Ok(())
    }

    fn render(
        &mut self,
        _value: &mut bool,
        _defaults: &Defaults<bool>,
        ui: &hudhook::imgui::Ui,
    ) -> anyhow::Result<()> {
        let disabled = self
            .disabled_predicate
            .as_ref()
            .is_some_and(|predicate| predicate());

        let mut clicked = false;
        ui.disabled(disabled, || {
            if ui.button(&self.label) {
                clicked = true;
            }
        });
        if ui.is_item_hovered() && !self.tooltip.is_empty() {
            ui.tooltip_text(&self.tooltip);
        }
        if clicked {
            if let Some(on_click) = &mut self.on_click {
                on_click();
            }
        }

        Ok(())
    }
}
