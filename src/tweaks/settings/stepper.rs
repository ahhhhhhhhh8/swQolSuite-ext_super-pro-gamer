use crate::tweaks::{Defaults, TweakBuilder};

use super::{Setting, SettingImpl};

pub struct StepperBuilder<'b, 'r> {
    tweak_builder: &'r mut TweakBuilder<'b>,
    defaults: Defaults<u8>,
    config_key: Option<String>,
    stepper: Stepper,
}

impl<'b, 'r> StepperBuilder<'b, 'r> {
    pub fn new(
        tweak_builder: &'r mut TweakBuilder<'b>,
        label: impl Into<String>,
        defaults: impl Into<Defaults<u8>>,
        min: u8,
        max: u8,
    ) -> Self {
        Self {
            tweak_builder,
            defaults: defaults.into(),
            config_key: None,
            stepper: Stepper {
                label: label.into(),
                tooltip: String::new(),
                min,
                max,
                value_changed_listeners: vec![],
                disabled_predicate: None,
            },
        }
    }

    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.stepper.tooltip = tooltip.into();
        self
    }

    pub fn config_key(mut self, key: impl Into<String>) -> Self {
        self.config_key = Some(key.into());
        self
    }

    pub fn on_value_changed(mut self, callback: impl FnMut(u8) + Send + Sync + 'static) -> Self {
        self.stepper.value_changed_listeners.push(Box::new(callback));
        self
    }

    pub fn disabled_when(mut self, predicate: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.stepper.disabled_predicate = Some(Box::new(predicate));
        self
    }

    pub fn build(self) -> anyhow::Result<()> {
        self.tweak_builder.add_setting(Setting::new(
            self.stepper,
            self.defaults,
            self.config_key,
        ))
    }
}

pub struct Stepper {
    label: String,
    tooltip: String,
    min: u8,
    max: u8,
    value_changed_listeners: Vec<Box<dyn FnMut(u8) + Send + Sync>>,
    disabled_predicate: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

impl SettingImpl<u8> for Stepper {
    fn set(&mut self, value: u8) -> anyhow::Result<()> {
        for listener in &mut self.value_changed_listeners {
            listener(value);
        }
        Ok(())
    }

    fn render(
        &mut self,
        value: &mut u8,
        defaults: &Defaults<u8>,
        ui: &hudhook::imgui::Ui,
    ) -> anyhow::Result<()> {
        let disabled = self.disabled_predicate.as_ref().is_some_and(|predicate| predicate());
        let mut next = i32::from(*value);
        ui.disabled(disabled, || {
            ui.set_next_item_width(100.0);
            if ui.input_int(&self.label, &mut next).build() {
                next = next.clamp(i32::from(self.min), i32::from(self.max));
            }
        });
        if ui.is_item_hovered() {
            ui.tooltip_text(format!("{} (default: {}, vanilla: {})", self.tooltip, defaults.default, defaults.vanilla));
        }
        let next = next.clamp(i32::from(self.min), i32::from(self.max)) as u8;
        if next != *value {
            *value = next;
            self.set(next)?;
        }
        Ok(())
    }
}
