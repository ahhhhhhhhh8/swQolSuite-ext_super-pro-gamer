#![warn(clippy::pedantic)]
#![allow(clippy::missing_errors_doc)]
#![allow(clippy::unreadable_literal)]

#[allow(clippy::module_name_repetitions)]
pub mod tweaks;
pub mod types;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use figment::providers::{Format, Toml};
use figment::Figment;
use hooks::opengl3::ImguiOpenGl3Hooks;
use hudhook::imgui::TreeNodeFlags;
use hudhook::tracing::{error, trace};
use hudhook::{eject, hooks, imgui, windows, Hudhook, ImguiRenderLoop, MessageFilter};
use imgui::{Condition, Io, Key, StyleColor, StyleVar, Ui};
use itertools::Itertools;
use memory_rs::internal::memory_region::MemoryRegion;
use memory_rs::internal::process_info::ProcessInfo;
use tweaks::creature_zone_bypass::CreatureZoneBypassTweak;
use tweaks::debug_physics_cycle::DebugPhysicsCycleTweak;
use tweaks::dev_mode::DevModeTweak;
use tweaks::editor_camera_speed::EditorCameraSpeedTweak;
use tweaks::editor_placement::EditorPlacementTweak;
use tweaks::editor_show_hidden::ShowHiddenComponents;
use tweaks::fast_loading_animations::FastLoadingAnimationsTweak;
use tweaks::free_mouse::FreeMouseTweak;
use tweaks::fullscreen::FullscreenTweak;
use tweaks::logic_tick::LogicTickTweak;
use tweaks::map_lag::MapLagTweak;
use tweaks::microcontroller_size::MicrocontrollerSizeTweak;
use tweaks::multithreaded_loading::MultithreadedLoadingTweak;
use tweaks::noclip_return::FreecamTweak;
use tweaks::pause_simulation::PauseSimulationTweak;
use tweaks::physics_tick::PhysicsTickTweak;
use tweaks::property_editor::PropertyEditorTweak;
use tweaks::slider_multiplier::SliderMultiplierTweak;
use tweaks::transform_edit::TransformEditTweak;
use tweaks::tsunami_magnitude::TsunamiMagnitudeTweak;
use tweaks::weather_events::WeatherEventsTweak;
use tweaks::{Tweak, TweakConfig, TweakWrapper};
use windows::Win32::Foundation::{BOOL, HINSTANCE, TRUE};
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use image::EncodableLayout;

// Prevent re-entrant eject requests while cleanup and hook draining are in progress.
static EJECTING: AtomicBool = AtomicBool::new(false);

#[allow(clippy::missing_safety_doc)]
#[allow(non_snake_case)]
#[no_mangle]
pub unsafe extern "stdcall" fn DllMain(
    hmodule: HINSTANCE,
    reason: u32,
    _: *mut std::ffi::c_void,
) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        trace!("DllMain()");
        std::thread::spawn(move || {
            // alloc_console().unwrap();

            println!("Spawned thread");

            std::panic::set_hook(Box::new(|panic_info| {
                if let Some(str) = panic_info.payload().downcast_ref::<&str>() {
                    println!("panic occurred: {str:?}");
                } else {
                    println!("panic occurred");
                }
            }));

            if let Err(e) = Hudhook::builder()
                .with::<ImguiOpenGl3Hooks>(MainHud::new())
                .with_hmodule(hmodule)
                .build()
                .apply()
            {
                error!("Couldn't apply hooks: {e:?}");
                eject();
            }
        });
    }

    // DllMain must return TRUE explicitly. Without a return type the loader reads whatever is
    // left in RAX, and if its low byte is 0 the load is treated as failed: the DLL gets unloaded
    // right away and the thread spawned above starts in unmapped memory and crashes the game.
    TRUE
}

struct MainHud {
    version_string: String,
    simple_version_string: String,
    show: bool,
    menu_anim_progress: f32,
    menu_anim_started: Option<Instant>,
    menu_anim_from_pos: [f32; 2],
    menu_anim_from_size: [f32; 2],
    menu_anim_to_pos: [f32; 2],
    menu_anim_to_size: [f32; 2],
    menu_anim_pos: [f32; 2],
    menu_anim_size: [f32; 2],
    last_menu_pos: [f32; 2],
    last_menu_size: [f32; 2],
    tweaks: Vec<(TweakWrapper, &'static str)>,
    errors: HashMap<String, Vec<anyhow::Error>>,
    bg_texture: Option<imgui::TextureId>,
    menu_bg_texture: Option<imgui::TextureId>,
}

impl MainHud {
    fn new() -> Self {
        let simple_version_string = format!(
            "{}{}",
            env!("CARGO_PKG_VERSION"),
            option_env!("SHA").map_or_else(String::new, |sha| format!(" ({sha})"))
        );
        let mut this = Self {
            version_string: format!("stormworks fixer"),
            simple_version_string,
            show: false,
            menu_anim_progress: 1.0,
            menu_anim_started: None,
            menu_anim_from_pos: [20.0, 600.0],
            menu_anim_from_size: [8.0, 8.0],
            menu_anim_to_pos: [250.0, 50.0],
            menu_anim_to_size: [320.0, 420.0],
            menu_anim_pos: [20.0, 600.0],
            menu_anim_size: [8.0, 8.0],
            last_menu_pos: [250.0, 50.0],
            last_menu_size: [320.0, 420.0],
            tweaks: vec![],
            errors: HashMap::new(),
            bg_texture: None,
            menu_bg_texture: None,
        };

        match ProcessInfo::new(Some("stormworks64.exe")) {
            Ok(process) => {
                this.add_tweak::<EditorCameraSpeedTweak>(&process.region);
                this.add_tweak::<EditorPlacementTweak>(&process.region);
                this.add_tweak::<MicrocontrollerSizeTweak>(&process.region);
                this.add_tweak::<SliderMultiplierTweak>(&process.region);
                this.add_tweak::<PauseSimulationTweak>(&process.region);
                this.add_tweak::<FreecamTweak>(&process.region);
                this.add_tweak::<FreeMouseTweak>(&process.region);
                this.add_tweak::<LogicTickTweak>(&process.region);
                this.add_tweak::<PhysicsTickTweak>(&process.region);
                this.add_tweak::<DebugPhysicsCycleTweak>(&process.region);
                this.add_tweak::<WeatherEventsTweak>(&process.region);
                this.add_tweak::<CreatureZoneBypassTweak>(&process.region);
                this.add_tweak::<TsunamiMagnitudeTweak>(&process.region);
                this.add_tweak::<PropertyEditorTweak>(&process.region);
                this.add_tweak::<ShowHiddenComponents>(&process.region);
                this.add_tweak::<MapLagTweak>(&process.region);
                this.add_tweak::<FastLoadingAnimationsTweak>(&process.region);
                this.add_tweak::<MultithreadedLoadingTweak>(&process.region);
                this.add_tweak::<FullscreenTweak>(&process.region);
                this.add_tweak::<DevModeTweak>(&process.region);
                this.add_tweak::<TransformEditTweak>(&process.region);
            },
            Err(err) => this.errors.entry("Process".to_owned()).or_default().push(err),
        }

        if let Err(e) = this.load_config() {
            this.errors.entry("Config".to_owned()).or_default().push(e);
        }

        this
    }

    fn add_tweak<T: Tweak + TweakConfig + Send + Sync + 'static>(&mut self, region: &MemoryRegion) {
        let tw = TweakWrapper::new::<T>(region);
        match tw {
            Ok(tw) => {
                self.tweaks.push((tw, T::CONFIG_ID));
            },
            Err(e) => self.errors.entry(T::CONFIG_ID.to_owned()).or_default().push(e),
        }
    }

    fn load_config(&mut self) -> anyhow::Result<()> {
        let figment = Figment::new().merge(Toml::file("swQolSuite.toml"));

        for (tw, id) in &mut self.tweaks {
            let config = figment.find_value(id).ok();
            if let Some(config) = config {
                let config = config.deserialize()?;
                tw.load_config(&config)?;
            }
        }

        Ok(())
    }

    fn save_config(&mut self) -> anyhow::Result<()> {
        let mut map = BTreeMap::new();

        map.insert(
            "swQolSuite",
            std::iter::once((
                "version".to_owned(),
                toml::Value::try_from(self.simple_version_string.clone())?,
            ))
            .collect(),
        );

        for (tw, id) in &mut self.tweaks {
            let saved = tw.save_config()?;
            if !saved.is_empty() {
                map.insert(id, saved);
            }
        }

        let toml_string = toml::to_string_pretty(&map)?;
        std::fs::write("swQolSuite.toml", &toml_string)?;

        Ok(())
    }

    fn uninit(&mut self) {
        if EJECTING.swap(true, Ordering::AcqRel) {
            return;
        }

        let mut ok = true;

        // Restore custom tweak state first. Keep wrappers alive: their settings
        // own detours and trampolines until hudhook has completed its drain.
        for (tw, _) in &mut self.tweaks {
            if let Err(e) = tw.uninit() {
                self.errors.entry(tw.title().to_owned()).or_default().push(e);
                ok = false;
            }
        }

        // Disable setting-owned injections and detours without dropping them.
        for (tw, _) in &mut self.tweaks {
            if let Err(e) = tw.reset_to_vanilla() {
                self.errors.entry(tw.title().to_owned()).or_default().push(e);
                ok = false;
            }
        }

        if ok {
            // Drain calls into game-thread detours/injections before hudhook starts
            // disabling its render hook and performing its own trampoline drain.
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                eject();
            });
        } else {
            // Do not unload after a failed cleanup; surface the error and allow retry.
            EJECTING.store(false, Ordering::Release);
            self.show = true;
        }
    }
}

impl ImguiRenderLoop for MainHud {
    // fn before_render<'a>(
    //     &'a mut self,
    //     ctx: &mut Context,
    //     _render_context: &'a mut dyn RenderContext,
    // ) {
    //     ctx.io_mut().mouse_draw_cursor = self.show;
    // }

    #[allow(clippy::too_many_lines)]
    fn initialize<'a>(&'a mut self, _ctx: &mut imgui::Context, render_context: &'a mut dyn hudhook::RenderContext) {
        let mut img = image::load_from_memory(include_bytes!("../assets/background.png"))
            .unwrap()
            .into_rgba8();

        // Give the background texture transparent, rounded corners. ImGui's
        // WindowRounding does not clip custom draw-list images by itself.
        // The mask is elliptical in source space so it remains proportionate
        // when the texture is stretched to fit differently-sized windows.
        let (width, height) = img.dimensions();
        let radius_x = (width as f32 * 0.075).max(1.0);
        let radius_y = (height as f32 * 0.075).max(1.0);
        for y in 0..height {
            for x in 0..width {
                let cx = if (x as f32) < radius_x {
                    radius_x
                } else if (x as f32) >= width as f32 - radius_x {
                    width as f32 - radius_x - 1.0
                } else {
                    continue;
                };
                let cy = if (y as f32) < radius_y {
                    radius_y
                } else if (y as f32) >= height as f32 - radius_y {
                    height as f32 - radius_y - 1.0
                } else {
                    continue;
                };

                let dx = (x as f32 - cx) / radius_x;
                let dy = (y as f32 - cy) / radius_y;
                if dx * dx + dy * dy > 1.0 {
                    img.get_pixel_mut(x, y).0[3] = 0;
                }
            }
        }

        self.bg_texture = render_context
            .load_texture(img.as_bytes(), img.width(), img.height())
            .ok();

        // The compact "menu" window is smaller than the main panel, so use
        // a tighter corner mask to match its title-bar rounding.
        let mut menu_img = image::load_from_memory(include_bytes!("../assets/background.png"))
            .unwrap()
            .into_rgba8();
        let (menu_width, menu_height) = menu_img.dimensions();
        let menu_radius_x = (menu_width as f32 * 0.099).max(1.0);
        let menu_radius_y = (menu_height as f32 * 0.099).max(1.0);

        for y in 0..menu_height {
            for x in 0..menu_width {
                let cx = if (x as f32) < menu_radius_x {
                    menu_radius_x
                } else if (x as f32) >= menu_width as f32 - menu_radius_x {
                    menu_width as f32 - menu_radius_x - 1.0
                } else {
                    continue;
                };
                let cy = if (y as f32) < menu_radius_y {
                    menu_radius_y
                } else if (y as f32) >= menu_height as f32 - menu_radius_y {
                    menu_height as f32 - menu_radius_y - 1.0
                } else {
                    continue;
                };

                let dx = (x as f32 - cx) / menu_radius_x;
                let dy = (y as f32 - cy) / menu_radius_y;
                if dx * dx + dy * dy > 1.0 {
                    menu_img.get_pixel_mut(x, y).0[3] = 0;
                }
            }
        }

        self.menu_bg_texture = render_context
            .load_texture(menu_img.as_bytes(), menu_img.width(), menu_img.height())
            .ok();
    }
    fn render(&mut self, ui: &mut Ui) {
        if EJECTING.load(Ordering::Acquire) {
            return;
        }
        let mut do_eject = false;
        if ui.is_key_pressed_no_repeat(Key::F3) {
            let was_fully_closed = !self.show && self.menu_anim_started.is_none();
            self.show = !self.show;
            self.menu_anim_progress = 0.0;
            self.menu_anim_started = Some(Instant::now());

            // If opening from a fully closed state, begin at the screen corner.
            // If the key is pressed during an animation, continue from the
            // current interpolated geometry instead of jumping to an endpoint.
            if self.show && was_fully_closed {
                self.menu_anim_from_pos = [20.0, ui.io().display_size[1] - 20.0];
                self.menu_anim_from_size = [8.0, 8.0];
            } else {
                self.menu_anim_from_pos = self.menu_anim_pos;
                self.menu_anim_from_size = self.menu_anim_size;
            }

            if self.show {
                self.menu_anim_to_pos = self.last_menu_pos;
                self.menu_anim_to_size = self.last_menu_size;
            } else {
                self.menu_anim_to_pos = [20.0, ui.io().display_size[1] - 20.0];
                self.menu_anim_to_size = [8.0, 8.0];
            }
        }

        // Use wall-clock elapsed time rather than ImGui's delta_time. Some
        // injected render loops report a large delta on their first frame;
        // that can otherwise consume the entire animation in one update.
        const MENU_ANIMATION_DURATION: f32 = 0.10;
        if let Some(started) = self.menu_anim_started {
            self.menu_anim_progress = (started.elapsed().as_secs_f32()
                / MENU_ANIMATION_DURATION)
                .clamp(0.0, 1.0);
            let t = self.menu_anim_progress;
            let eased = if self.show { 1.0 - (1.0 - t).powi(3) } else { t.powi(3) };
            for axis in 0..2 {
                self.menu_anim_pos[axis] = self.menu_anim_from_pos[axis]
                    + (self.menu_anim_to_pos[axis] - self.menu_anim_from_pos[axis]) * eased;
                self.menu_anim_size[axis] = self.menu_anim_from_size[axis]
                    + (self.menu_anim_to_size[axis] - self.menu_anim_from_size[axis]) * eased;
            }
            if self.menu_anim_progress >= 1.0 {
                self.menu_anim_started = None;
            }
        }
        let animating = self.menu_anim_started.is_some();
        let menu_visible = self.show || self.menu_anim_progress < 1.0;
        if !self.show && self.menu_anim_progress >= 1.0 {
            self.menu_anim_pos = [20.0, ui.io().display_size[1] - 20.0];
            self.menu_anim_size = [8.0, 8.0];
        }
        let style_padding = ui.push_style_var(StyleVar::WindowPadding([2., 2.]));
        ui.window("##version")
            .no_decoration()
            .no_inputs()
            .draw_background(false)
            .save_settings(false)
            .always_use_window_padding(true)
            .always_auto_resize(true)
            .size_constraints([-1., 18.], [-1., 18.])
            .position_pivot([1., 1.])
            .position(ui.io().display_size, Condition::Always)
            .build(|| {
                let text_color = ui.push_style_color(
                    StyleColor::Text,
                    [0.8, 0.8, 0.8, if self.show { 0.9 } else { 0.4 }],
                );
                if tweaks::free_mouse::is_unlocked() {
                    ui.text("mouse unlocked");
                } else {
                    ui.text("mouse locked");
                }
                ui.same_line();
                if self.show {
                    ui.text("HAXX ACTIVATED");
                } else {
                    ui.text("  ACTIVATE HAXX");
                }
                text_color.end();
            });
        style_padding.end();

        for (tw, _) in &mut self.tweaks {
            if let Err(e) = tw.constant_render(ui) {
                self.errors.entry(tw.title().to_owned()).or_default().push(e);
                self.show = true;
            }
        }

        tweaks::free_mouse::set_menu_open(menu_visible);

        if !menu_visible {
            return;
        }

        // Apply rounded corners consistently to windows and their controls.
        let window_rounding = ui.push_style_var(StyleVar::WindowRounding(10.0));
        let child_rounding = ui.push_style_var(StyleVar::ChildRounding(8.0));
        let frame_rounding = ui.push_style_var(StyleVar::FrameRounding(5.0));
        let popup_rounding = ui.push_style_var(StyleVar::PopupRounding(8.0));
        let scrollbar_rounding = ui.push_style_var(StyleVar::ScrollbarRounding(8.0));
        let grab_rounding = ui.push_style_var(StyleVar::GrabRounding(5.0));
        let tab_rounding = ui.push_style_var(StyleVar::TabRounding(5.0));

        // let bg_color = ui.push_style_color(StyleColor::WindowBg, [0.1, 0.1, 0.1, 0.25]);
        // ui.window("##background")
        //     .focus_on_appearing(false)
        //     .bring_to_front_on_focus(false)
        //     .focused(false)
        //     .title_bar(false)
        //     .resizable(false)
        //     .position_pivot([0., 0.])
        //     .position([0., 0.], Condition::Always)
        //     .size(ui.io().display_size, Condition::Always)
        //     .build(|| {});
        // bg_color.end();
        let theme  = ui.push_style_color(StyleColor::Header,        [0.10, 0.35, 0.05, 0.75]);
        let theme2 = ui.push_style_color(StyleColor::HeaderHovered, [0.20, 0.55, 0.05, 0.9]);
        let theme3 = ui.push_style_color(StyleColor::HeaderActive,  [0.30, 0.75, 0.05, 1.0]);
        let theme4 = ui.push_style_color(StyleColor::TitleBg,       [0.02, 0.02, 0.02, 1.0]);
        let theme5 = ui.push_style_color(StyleColor::TitleBgActive, [0.05, 0.05, 0.05, 1.0]);
        let theme6 = ui.push_style_color(StyleColor::WindowBg,      [0.03, 0.03, 0.03, 0.95]);
        let theme7 = ui.push_style_color(StyleColor::Button,        [0.10, 0.35, 0.05, 0.75]);
        let theme8 = ui.push_style_color(StyleColor::ButtonHovered, [0.20, 0.55, 0.05, 0.9]);
        let theme9 = ui.push_style_color(StyleColor::ButtonActive,  [0.30, 0.75, 0.05, 1.0]);
        let theme10 = ui.push_style_color(StyleColor::CheckMark,    [0.60, 1.00, 0.10, 1.0]);
        let theme11 = ui.push_style_color(StyleColor::Text,         [0.75, 1.00, 0.50, 1.0]);
        let theme12 = ui.push_style_color(StyleColor::Border,       [0.30, 0.75, 0.05, 0.6]);
        let theme13 = ui.push_style_color(StyleColor::FrameBg,      [0.08, 0.08, 0.08, 1.0]);
        let theme14 = ui.push_style_color(StyleColor::FrameBgHovered, [0.15, 0.30, 0.05, 1.0]);
        let theme15 = ui.push_style_color(StyleColor::SliderGrab,       [0.40, 0.85, 0.10, 1.0]);
        let theme16 = ui.push_style_color(StyleColor::SliderGrabActive, [0.60, 1.00, 0.20, 1.0]);
        ui.window("menu")
        .draw_background(false)
            .no_nav()
            .always_auto_resize(true)
            .resizable(false)
            .position([50., 50.], Condition::FirstUseEver)
            .build(|| {
                // Use the original window position and size for the background image,
                // while drawing it before the controls so it stays behind them.
                if let Some(tex) = self.menu_bg_texture {
                    let pos = ui.window_pos();
                    let size = ui.window_size();
                    ui.get_background_draw_list()
                        .add_image(tex, pos, [pos[0] + size[0], pos[1] + size[1]])
                        .build();
                }

                ui.text(&self.version_string);
                ui.text("[F3] show up  |  [F4] free mouse");
                if ui.button("remove") {
                    do_eject = true;
                }
            });

        let mut main_menu_window = ui.window("HAXX MENU")
            .draw_background(false)
            .no_nav()
            .resizable(false)
            .size_constraints([0.0, 0.0], [-1.0, ui.io().display_size[1] * 0.8]);
        if animating {
            main_menu_window = main_menu_window
                .position(self.menu_anim_pos, Condition::Always)
                .size(self.menu_anim_size, Condition::Always);
        } else {
            main_menu_window = main_menu_window
                .always_auto_resize(true)
                .position([250., 50.], Condition::FirstUseEver);
        }
        main_menu_window.build(|| {
                // Use the original window position and size for the background image,
                // while drawing it before the controls so it stays behind them.
                if let Some(tex) = self.bg_texture {
                    let pos = ui.window_pos();
                    let size = ui.window_size();
                    ui.get_background_draw_list()
                        .add_image(tex, pos, [pos[0] + size[0], pos[1] + size[1]])
                        .build();
                }

                if ui.button("reset to default") {
                    for (tw, _) in &mut self.tweaks {
                        if let Err(e) = tw.reset_to_default() {
                            self.errors.entry(tw.title().to_owned()).or_default().push(e);
                            self.show = true;
                        }
                    }
                };
                ui.same_line();
                if ui.button("reset to vanilla") {
                    for (tw, _) in &mut self.tweaks {
                        if let Err(e) = tw.reset_to_vanilla() {
                            self.errors.entry(tw.title().to_owned()).or_default().push(e);
                            self.show = true;
                        }
                    }
                };

                if ui.button("load config") {
                    if let Err(e) = self.load_config() {
                        self.errors.entry("Config".to_owned()).or_default().push(e);
                        self.show = true;
                    }
                };
                ui.same_line();
                let config_hovered = ui.is_item_hovered();
                if ui.button("save config") {
                    if let Err(e) = self.save_config() {
                        self.errors.entry("Config".to_owned()).or_default().push(e);
                        self.show = true;
                    }
                };
                if config_hovered || ui.is_item_hovered() {
                    ui.tooltip_text("swQolSuite.toml, next to game's exe");
                }

                ui.separator();

                let categories = self
                    .tweaks
                    .iter_mut()
                    .enumerate()
                    .map(|(i, (tw, _))| (tw.category().clone(), i))
                    .into_group_map();

                for (category, mut tweak_indices) in categories.into_iter().sorted_by(|a, b| {
                    if a.0.is_none() || b.0.is_none() {
                        b.0.cmp(&a.0)
                    } else {
                        a.0.cmp(&b.0)
                    }
                }) {
                    let mut render = || {
                        for i in &mut tweak_indices {
                            if let Err(e) = self.tweaks[*i].0.render(ui) {
                                self.errors.entry(self.tweaks[*i].0.title().to_owned()).or_default().push(e);
                                self.show = true;
                            }
                        }

                        for (tw, _) in &mut self.tweaks {
                            if let Err(e) = tw.render_category(ui, category.as_deref()) {
                                self.errors.entry(tw.title().to_owned()).or_default().push(e);
                                self.show = true;
                            }
                        }
                    };

                    if let Some(category) = &category {
                        if ui.collapsing_header(category, TreeNodeFlags::empty()) {
                            ui.indent_by(8.0);
                            render();
                            ui.unindent_by(8.0);
                        }
                    } else {
                        render();
                    }
                }

                // Capture the real auto-sized geometry while the window is fully open.
                if self.show && !animating {
                    self.last_menu_pos = ui.window_pos();
                    self.last_menu_size = ui.window_size();
                    self.menu_anim_pos = self.last_menu_pos;
                    self.menu_anim_size = self.last_menu_size;
                }
            });
            theme.end();
            theme2.end();
            theme3.end();
            theme4.end();
            theme5.end();
            theme6.end();
            theme7.end();
            theme8.end();
            theme9.end();
            theme10.end();
            theme11.end();
            theme12.end();
            theme13.end();
            theme14.end();
            theme15.end();
            theme16.end();
        if !self.errors.is_empty() {
            ui.window("errors")
                .no_nav()
                .size([300., 200.], Condition::FirstUseEver)
                .position([50., 250.], Condition::FirstUseEver)
                .build(|| {
                    if let Some(tex) = self.bg_texture {
                        let pos = ui.window_pos();
                        let size = ui.window_size();
                        ui.get_background_draw_list()
                            .add_image(tex, pos, [pos[0] + size[0], pos[1] + size[1]])
                            .build();
                    }

                    for (title, errs) in &self.errors {
                        ui.text(format!("{title}:"));
                        for err in errs {
                            ui.text(format!("{err:?}"));
                            ui.separator();
                        }
                        ui.separator();
                    }
                });
        }

        // Pop style overrides in reverse order.
        tab_rounding.end();
        grab_rounding.end();
        scrollbar_rounding.end();
        popup_rounding.end();
        frame_rounding.end();
        child_rounding.end();
        window_rounding.end();

        if do_eject {
            self.uninit();
        }
    }

    fn message_filter(&self, io: &Io) -> MessageFilter {
        if EJECTING.load(Ordering::Acquire) {
            return MessageFilter::empty();
        }

        if tweaks::free_mouse::is_active() {
            // The menu owns the mouse: keep mouse input (including raw input, which drives
            // mouse-look) away from the game, but let the keyboard through unless a text
            // field in the menu wants it.
            let mut filter = MessageFilter::InputMouse | MessageFilter::InputRaw;
            if io.want_capture_keyboard {
                filter |= MessageFilter::InputKeyboard;
            }
            return filter;
        }

        if self.show && (io.want_capture_keyboard || io.want_capture_mouse) {
            return MessageFilter::InputKeyboard | MessageFilter::InputMouse;
        }

        MessageFilter::empty()
    }
}
