use memory_rs::internal::injections::Inject;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

use anyhow::Context;
use memory_rs::{generate_aob_pattern, internal::injections::Injection};

use super::{
    settings::stepper::StepperBuilder, Defaults, InjectAt, Tweak, TweakConfig,
};

// The game's logic ("update") thread runs one tick at a time and, after each tick, busy-waits
// until a minimum number of milliseconds has passed since the tick started:
//
//     start = get_time_ms();
//     ... run one logic tick ...
//     while (get_time_ms() - start < 16) {}          // <- the 16 is what we change
//
// Vanilla is 16 ms (about 62.5 ticks per second). A smaller number lets ticks run closer
// together (faster game), a larger one stretches them out (slow motion).
const VANILLA_MS: u8 = 16;

// Off by default (opt-in); the slider starts at vanilla so enabling it changes nothing until
// you move it.
const ENABLED_DEFAULTS: Defaults<bool> = Defaults::new(false, false);
const INTERVAL_DEFAULTS: Defaults<u8> = Defaults::new(VANILLA_MS, VANILLA_MS);

struct TickState {
    injection: Mutex<Injection>,
    enabled: AtomicBool,
    interval_ms: AtomicU8,
}

impl TickState {
    /// Write the chosen interval into the game's code when enabled, restore it otherwise.
    fn apply(&self) {
        let Ok(mut injection) = self.injection.lock() else { return };
        if self.enabled.load(Ordering::Relaxed) {
            injection.f_new = vec![self.interval_ms.load(Ordering::Relaxed).max(1)];
            injection.inject();
        } else {
            injection.remove_injection();
        }
    }
}

pub struct LogicTickTweak {
    state: Arc<TickState>,
}

impl TweakConfig for LogicTickTweak {
    const CONFIG_ID: &'static str = "logic_tick_tweak";
}

impl Tweak for LogicTickTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Fun Stuff"));

        #[rustfmt::skip]
        let injection = builder.injection(
            generate_aob_pattern![
                0xE8, _, _, _, _,                           // CALL  get_time_ms
                0x2B, 0xC6,                                 // SUB   EAX,ESI        (elapsed ms)
                0x83, 0xF8, 0x10,                           // CMP   EAX,0x10       (minimum tick period)
                0x72, 0xF4,                                 // JB    <wait again>
                0x48, 0x8B, 0x5C, 0x24, 0x58,               // MOV   RBX,[RSP + 0x58]
                0x48, 0x8B, 0x6C, 0x24, 0x60,               // MOV   RBP,[RSP + 0x60]
                0x48, 0x83, 0xC4, 0x30,                     // ADD   RSP,0x30
                0x41, 0x5E, 0x5F, 0x5E, 0xC3                // POP   R14,RDI,RSI ; RET
            ],
            vec![VANILLA_MS],
            InjectAt::StartOffset(9),                       // the 0x10 immediate
        ).context("Error finding the logic tick interval")?;

        let state = Arc::new(TickState {
            injection: Mutex::new(injection),
            enabled: AtomicBool::new(false),
            interval_ms: AtomicU8::new(INTERVAL_DEFAULTS.default),
        });

        builder
            .toggle("Custom Logic Tick Rate", ENABLED_DEFAULTS)
            .tooltip(
                "Lets you change how fast the game's logic ticks.\n\
                 Experimental. Single-player only.",
            )
            .config_key("logic_tick_enabled")
            .on_value_changed({
                let state = Arc::clone(&state);
                move |enabled| {
                    state.enabled.store(enabled, Ordering::Relaxed);
                    state.apply();
                }
            })
            .build()?;

        StepperBuilder::new(builder, "Logic Tick Interval (ms)", INTERVAL_DEFAULTS, 1u8, 127u8)
            .tooltip(
                "Minimum time between logic ticks. Vanilla is 16 ms (~62 ticks/s).\n\
                 Lower = faster game, higher = slow motion. How far it can speed up\n\
                 depends on your frame rate and CPU.",
            )
            .config_key("logic_tick_interval_ms")
            .on_value_changed({
                let state = Arc::clone(&state);
                move |interval| {
                    state.interval_ms.store(interval, Ordering::Relaxed);
                    state.apply();
                }
            })
            .disabled_when({
                let state = Arc::clone(&state);
                move || !state.enabled.load(Ordering::Relaxed)
            })
            .build()?;

        Ok(Self { state })
    }

    fn uninit(&mut self) -> anyhow::Result<()> {
        // Put the vanilla interval back before ejecting.
        self.state.enabled.store(false, Ordering::Relaxed);
        self.state.apply();
        Ok(())
    }
}
