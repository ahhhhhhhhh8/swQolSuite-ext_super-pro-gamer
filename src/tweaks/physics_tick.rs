use std::{
    ptr::write_volatile,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};

use anyhow::Context;
use memory_rs::{
    generate_aob_pattern,
    internal::injections::{Inject, Injection},
};
use winapi::{
    ctypes::c_void,
    um::{
        memoryapi::VirtualAlloc,
        winnt::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE},
    },
};

use super::{settings::stepper::StepperBuilder, Defaults, MemoryRegionExt, Tweak, TweakConfig};

// How the game steps its physics (Bullet, double precision), once per logic tick, in
// `c_scene::update_thread_task`:
//
//     time_step        = (float)ticks / 60.0f;          // simulated time to advance
//     fixed_time_step  = 1.0f / 60.0f;                  // size of one physics step
//     world->stepSimulation(time_step, 1000, fixed_time_step);
//
// Bullet runs `floor(accumulated_time / fixed_time_step)` steps of `fixed_time_step` each.
// Both numbers are loaded from constants in the game's read-only data, through RIP-relative
// operands. We re-point those two operands at a small block of our own memory holding two
// floats we can change at any time:
//
//   * "Physics Speed": scales `time_step`. 100% is vanilla; 200% advances physics twice as
//     much per logic tick (physics runs faster than the logic/scripts), 50% half as much.
//   * "Physics Step Rate": sets `fixed_time_step = 1 / Hz`. Higher is more accurate (and
//     costs more CPU); lower is chunkier and can make vehicles jitter or blow up.
//
// The game only uses the 1/60 constant on one side of a branch: the other side computes the
// step as `1 / [task + 0xb8]`, a rate field that follows the game's own "Physics Detail"
// setting (and can be lowered by the game itself, e.g. when the host has the map open in
// multiplayer). A third, 2-byte patch removes that branch (JNZ -> NOP NOP), so the step size
// always comes from our value no matter what the game wants.
//
// With both at vanilla (100% / 60 Hz) and the branch left alone, the values are bit-for-bit
// what the game uses by default.
const BASE_TICKS_PER_SECOND: f32 = 60.0;
const VANILLA_SPEED_PCT: u8 = 100;
const VANILLA_RATE_HZ: u8 = 60;

// Off by default (opt-in); both steppers start at vanilla, so enabling changes nothing until
// you adjust one.
const ENABLED_DEFAULTS: Defaults<bool> = Defaults::new(false, false);
const SPEED_DEFAULTS: Defaults<u8> = Defaults::new(VANILLA_SPEED_PCT, VANILLA_SPEED_PCT);
const RATE_DEFAULTS: Defaults<u8> = Defaults::new(VANILLA_RATE_HZ, VANILLA_RATE_HZ);

// Our data block: two f32s.
const BLOCK_SIZE: usize = 0x1000;
const DIVISOR_OFS: usize = 0; // time_step = ticks / DIVISOR
const FIXED_STEP_OFS: usize = 4; // fixed_time_step

/// Allocate one page within `rel32` reach (+-2GB) of `hint` (RIP-relative operands can only
/// reach that far).
///
/// # Safety
/// Calls `VirtualAlloc`. The block is intentionally never freed: the game's code may still be
/// reading it at the moment the original operands are restored on eject.
unsafe fn alloc_near(hint: usize) -> anyhow::Result<usize> {
    const GRANULARITY: usize = 0x1_0000;
    const REACH: usize = 0x7000_0000; // stay comfortably inside +-2GB

    let base = hint & !(GRANULARITY - 1);
    for i in 1..=(REACH / GRANULARITY) {
        let delta = i * GRANULARITY;
        // nearest-first: alternate above / below
        for cand in [base.wrapping_add(delta), base.wrapping_sub(delta)] {
            if cand < GRANULARITY {
                continue;
            }
            let p = VirtualAlloc(
                cand as *mut c_void,
                BLOCK_SIZE,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            );
            if !p.is_null() {
                return Ok(p as usize);
            }
        }
    }
    anyhow::bail!("couldn't allocate memory near the game's code")
}

/// New 4-byte displacement for a RIP-relative operand whose displacement sits at `disp_at`
/// (the displacement is the last field of the instruction, so it ends there + 4).
fn rel32_to(disp_at: usize, target: usize) -> anyhow::Result<Vec<u8>> {
    let rel = i32::try_from(target as isize - (disp_at + 4) as isize)
        .context("data block is out of rel32 range of the physics code")?;
    Ok(rel.to_le_bytes().to_vec())
}

/// The float a RIP-relative operand currently points at (from its original displacement).
///
/// # Safety
/// `disp_at` must be the address of a RIP-relative displacement in the game's code.
unsafe fn original_constant(disp_at: usize, original_disp: &[u8]) -> f32 {
    let rel = i32::from_le_bytes(original_disp.try_into().unwrap_or([0; 4]));
    ((disp_at + 4).wrapping_add_signed(rel as isize) as *const f32).read_unaligned()
}

struct PhysicsState {
    injections: Mutex<[Injection; 3]>,
    data: usize,
    enabled: AtomicBool,
    speed_pct: AtomicU8,
    rate_hz: AtomicU8,
}

impl PhysicsState {
    /// Push the current numbers into our data block, and (un)hook the game's operands.
    fn apply(&self) {
        let speed = f32::from(self.speed_pct.load(Ordering::Relaxed).max(1));
        let hz = f32::from(self.rate_hz.load(Ordering::Relaxed).max(1));
        unsafe {
            write_volatile(
                (self.data + DIVISOR_OFS) as *mut f32,
                BASE_TICKS_PER_SECOND * 100.0 / speed,
            );
            write_volatile((self.data + FIXED_STEP_OFS) as *mut f32, 1.0 / hz);
        }

        let Ok(mut injections) = self.injections.lock() else { return };
        let enabled = self.enabled.load(Ordering::Relaxed);
        for injection in injections.iter_mut() {
            if enabled {
                injection.inject();
            } else {
                injection.remove_injection();
            }
        }
    }
}

pub struct PhysicsTickTweak {
    state: Arc<PhysicsState>,
}

impl TweakConfig for PhysicsTickTweak {
    const CONFIG_ID: &'static str = "physics_tick_tweak";
}

impl Tweak for PhysicsTickTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Fun Stuff"));

        #[rustfmt::skip]
        let pattern = generate_aob_pattern![
            0x8B, 0x83, 0xD0, 0x00, 0x00, 0x00,             // MOV     EAX,[RBX + 0xd0]        (ticks to simulate)
            0xF3, 0x0F, 0x5E, 0x83, 0xB8, 0x00, 0x00, 0x00, // DIVSS   XMM0,[RBX + 0xb8]
            0xF3, 0x48, 0x0F, 0x2A, 0xC8,                   // CVTSI2SS XMM1,RAX
            0xF3, 0x0F, 0x5E, 0x0D, _, _, _, _,             // DIVSS   XMM1,[60.0f]            (time_step = ticks / 60)
            0x75, 0x08,                                     // JNZ     +8
            0xF3, 0x0F, 0x10, 0x05, _, _, _, _,             // MOVSS   XMM0,[1/60f]            (fixed_time_step)
            0x48, 0x8B, 0x83, 0xC0, 0x00, 0x00, 0x00,       // MOV     RAX,[RBX + 0xc0]
            0x41, 0xB8, 0xE8, 0x03, 0x00, 0x00,             // MOV     R8D,1000                (max sub steps)
            0x0F, 0x5A, 0xD8                                // CVTPS2PD XMM3,XMM0
        ];
        let site = builder
            .region
            .scan_aob_single(&pattern)
            .context("Error finding the physics step")?;

        let divisor_disp_at = site + 23;
        let branch_at = site + 27; // JNZ +8 (skips loading the 1/60 constant)
        let fixed_step_disp_at = site + 33;

        let block = unsafe { alloc_near(site)? };
        unsafe {
            write_volatile((block + DIVISOR_OFS) as *mut f32, BASE_TICKS_PER_SECOND);
            write_volatile((block + FIXED_STEP_OFS) as *mut f32, 1.0 / f32::from(VANILLA_RATE_HZ));
        }

        let divisor_injection = Injection::new(
            divisor_disp_at,
            rel32_to(divisor_disp_at, block + DIVISOR_OFS)?,
        );
        let fixed_step_injection = Injection::new(
            fixed_step_disp_at,
            rel32_to(fixed_step_disp_at, block + FIXED_STEP_OFS)?,
        );

        // never skip loading our fixed step: always take the "constant" side of the branch
        let branch_injection = Injection::new(branch_at, vec![0x90, 0x90]);

        // sanity check: the operands we re-point must really be the 60.0 and 1/60 constants
        let (divisor, fixed_step) = unsafe {
            (
                original_constant(divisor_disp_at, &divisor_injection.f_orig),
                original_constant(fixed_step_disp_at, &fixed_step_injection.f_orig),
            )
        };
        anyhow::ensure!(
            divisor == BASE_TICKS_PER_SECOND && fixed_step == 1.0 / BASE_TICKS_PER_SECOND,
            "physics step constants aren't what was expected ({divisor}, {fixed_step})"
        );
        anyhow::ensure!(
            branch_injection.f_orig == [0x75, 0x08],
            "physics step branch isn't what was expected"
        );

        let state = Arc::new(PhysicsState {
            injections: Mutex::new([divisor_injection, branch_injection, fixed_step_injection]),
            data: block,
            enabled: AtomicBool::new(false),
            speed_pct: AtomicU8::new(SPEED_DEFAULTS.default),
            rate_hz: AtomicU8::new(RATE_DEFAULTS.default),
        });

        builder
            .toggle("Custom Physics Rate", ENABLED_DEFAULTS)
            .tooltip(
                "Lets you change how fast the physics runs and how finely it is simulated.\n\
                 Experimental. Single-player only.",
            )
            .config_key("physics_tick_enabled")
            .on_value_changed({
                let state = Arc::clone(&state);
                move |enabled| {
                    state.enabled.store(enabled, Ordering::Relaxed);
                    state.apply();
                }
            })
            .build()?;

        StepperBuilder::new(builder, "Physics Speed (%)", SPEED_DEFAULTS, 1u8, 255u8)
            .tooltip(
                "How fast physics (vehicles, objects, characters) runs compared to the game's\n\
                 logic. 100 is normal; higher = physics runs faster than scripts, lower = slow\n\
                 motion physics.",
            )
            .config_key("physics_speed_pct")
            .on_value_changed({
                let state = Arc::clone(&state);
                move |speed| {
                    state.speed_pct.store(speed, Ordering::Relaxed);
                    state.apply();
                }
            })
            .disabled_when({
                let state = Arc::clone(&state);
                move || !state.enabled.load(Ordering::Relaxed)
            })
            .build()?;

        StepperBuilder::new(builder, "Physics Step Rate (Hz)", RATE_DEFAULTS, 1u8, 255u8)
            .tooltip(
                "Physics steps per second. Vanilla is 60. Higher = more accurate but costs\n\
                 more CPU; lower = chunkier, and vehicles may jitter or blow up.\n\
                 Overrides the game's own Physics Detail setting while enabled.",
            )
            .config_key("physics_step_rate_hz")
            .on_value_changed({
                let state = Arc::clone(&state);
                move |rate| {
                    state.rate_hz.store(rate, Ordering::Relaxed);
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
        // Put the game's own constants back before ejecting.
        self.state.enabled.store(false, Ordering::Relaxed);
        self.state.apply();
        Ok(())
    }
}
