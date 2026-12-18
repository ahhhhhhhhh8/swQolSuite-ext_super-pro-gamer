use std::sync::{
    OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use anyhow::Context;
use hudhook::tracing::error;
use memory_rs::generate_aob_pattern;
use retour::GenericDetour;

use super::{Defaults, MemoryRegionExt, Tweak, TweakConfig};

// Off by default; "vanilla" is also off.
const SCENE_DEFAULTS: Defaults<bool> = Defaults::new(false, false);

// How the game talks to its simulation ("logic") side:
//
// The UI manager object owns a thread-safe event queue at `ui_manager + QUEUE_OFS`.
// To send an event, the game allocates a 0x10-byte object with its own `operator new`,
// stores the event type's vtable pointer at +0 and the payload (a bool for the pause
// events) at +8, then calls `enqueue(queue, event)`. The logic side later deletes the
// event with the game's own allocator, so the event MUST come from the game's `new`.
//
// We replicate exactly that. The addresses of `new`, `enqueue`, the two event vtables
// and the queue offset are all decoded at load time from the game's own code that sends
// these events, so they follow the game across updates as long as the code shape holds.
//
// The UI manager pointer is captured from its per-frame update function (`this` in RCX).
type UiUpdateFn = extern "fastcall" fn(*mut u8, usize, usize) -> usize;
static mut UI_UPDATE_FN: Option<UiUpdateFn> = None;

// Most recently seen UI manager (the owner of the event queue). 0 = not seen yet.
static UI_MANAGER: AtomicUsize = AtomicUsize::new(0);

/// The UI manager pointer this tweak's hook has learned, or 0 if it hasn't seen one yet.
/// Other tweaks that need it (weather_events.rs) should call this instead of installing
/// their own hook on the same function: retour overwrites that function's prologue bytes
/// once enabled, so a second AOB scan for the same pattern finds nothing after this tweak
/// has loaded.
pub fn ui_manager() -> usize {
    UI_MANAGER.load(Ordering::Relaxed)
}

// What we last asked the game for, so we only send on real changes and can undo on eject.
static SCENE_PAUSED: AtomicBool = AtomicBool::new(false);

struct EventApi {
    new_fn: usize,     // void* new(size_t)
    enqueue_fn: usize, // void enqueue(queue*, event*)
    queue_ofs: usize,  // offset of the queue inside the UI manager
    vtable_scene: usize, // c_event_game_to_logic_debug_set_is_scene_paused
}
static EVENT_API: OnceLock<EventApi> = OnceLock::new();

pub struct PauseSimulationTweak {
    _detour: GenericDetour<UiUpdateFn>,
}

impl TweakConfig for PauseSimulationTweak {
    const CONFIG_ID: &'static str = "pause_simulation_tweak";
}

extern "fastcall" fn ui_update_hook(this: *mut u8, a: usize, b: usize) -> usize {
    UI_MANAGER.store(this as usize, Ordering::Relaxed);
    unsafe {
        let orig = UI_UPDATE_FN.unwrap_unchecked();
        orig(this, a, b)
    }
}

unsafe fn read_i32(addr: usize) -> i32 {
    unsafe { (addr as *const i32).read_unaligned() }
}

/// Absolute target of a rel32 whose 4 bytes live at `rel_at` (instruction ends at `end`).
unsafe fn rel_target(rel_at: usize, end: usize) -> usize {
    unsafe { end.wrapping_add_signed(read_i32(rel_at) as isize) }
}

/// Build and send one `{ vtable, bool }` event through the game's own queue.
fn send_bool_event(vtable: usize, value: bool) -> anyhow::Result<()> {
    let api = EVENT_API.get().context("pause events aren't initialised")?;
    let ui = UI_MANAGER.load(Ordering::Relaxed);
    anyhow::ensure!(
        ui != 0,
        "the game's UI manager hasn't been seen yet (try again in a moment)"
    );
    unsafe {
        let new_fn: extern "C" fn(usize) -> *mut u8 = std::mem::transmute(api.new_fn);
        let enqueue: extern "C" fn(usize, *mut u8) -> usize = std::mem::transmute(api.enqueue_fn);

        let event = new_fn(0x10);
        anyhow::ensure!(!event.is_null(), "game allocator returned null");
        (event as *mut usize).write(vtable);
        (event.add(8) as *mut u64).write(value as u64);
        enqueue(ui + api.queue_ofs, event);
    }
    Ok(())
}

/// Send the event only when the requested state differs from what we last sent.
fn set_paused(flag: &AtomicBool, vtable_of: fn(&EventApi) -> usize, what: &str, want: bool) {
    if flag.load(Ordering::Relaxed) == want {
        return;
    }
    let Some(api) = EVENT_API.get() else { return };
    match send_bool_event(vtable_of(api), want) {
        Ok(()) => flag.store(want, Ordering::Relaxed),
        Err(e) => error!("Couldn't {} {what}: {e:?}", if want { "pause" } else { "resume" }),
    }
}

impl Tweak for PauseSimulationTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Fun Stuff"));

        // --- 1) UI manager per-frame update function (hooked just to learn `this`)
        #[rustfmt::skip]
        let update_pattern = generate_aob_pattern![
            0x48, 0x8B, 0xC4,                         // MOV  RAX,RSP
            0x48, 0x89, 0x58, 0x18,                   // MOV  [RAX+0x18],RBX
            0x55, 0x56, 0x57,                         // PUSH RBP,RSI,RDI
            0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, // PUSH R12..R15
            0x48, 0x8D, 0x68, _,                      // LEA  RBP,[RAX-?]
            0x48, 0x81, 0xEC, _, _, _, _,             // SUB  RSP,<frame size>
            0x0F, 0x29, 0x70, _,                      // MOVAPS [RAX-?],XMM6
            0x0F, 0x29, 0x78, _,                      // MOVAPS [RAX-?],XMM7
            0x44, 0x0F, 0x29, 0x40, _,                // MOVAPS [RAX-?],XMM8
            0x44, 0x0F, 0x29, 0x48, _,                // MOVAPS [RAX-?],XMM9
            0x44, 0x0F, 0x29, 0x90, _, _, _, _,       // MOVAPS [RAX-?],XMM10
            0x44, 0x0F, 0x29, 0x98, _, _, _, _,       // MOVAPS [RAX-?],XMM11
            0x4D, 0x8B, 0xE8,                         // MOV  R13,R8
            0x48, 0x8B, 0xFA,                         // MOV  RDI,RDX
            0x4C, 0x8B, 0xF1,                         // MOV  R14,RCX     (this = UI manager)
            0x45, 0x33, 0xE4                          // XOR  R12D,R12D
        ];
        let update_addr = builder
            .region
            .scan_aob_single(&update_pattern)
            .context("Error finding UI manager update function")?;

        // --- 2) the game's own code that sends a bool event from the UI manager (it happens
        // to be `set_is_simulation_paused(false)`; we only use it as an anchor). From it we
        // read: operator new, the queue offset inside the UI manager, and the enqueue
        // function.
        #[rustfmt::skip]
        let sim_pattern = generate_aob_pattern![
            0xB9, 0x10, 0x00, 0x00, 0x00,             // MOV  ECX,0x10
            0xE8, _, _, _, _,                         // CALL operator new
            0x48, 0x89, 0x45, _,                      // MOV  [RBP-?],RAX
            0x4C, 0x8D, 0x25, _, _, _, _,             // LEA  R12,[base vtable]
            0x4C, 0x89, 0x20,                         // MOV  [RAX],R12
            0x48, 0x8D, 0x0D, _, _, _, _,             // LEA  RCX,[event vtable]
            0x48, 0x89, 0x08,                         // MOV  [RAX],RCX
            0xC6, 0x40, 0x08, 0x00,                   // MOV  byte [RAX+8],0   (paused = false)
            0x48, 0x8B, 0xD0,                         // MOV  RDX,RAX
            0x49, 0x8D, 0x8E, _, _, _, _,             // LEA  RCX,[R14+queue offset]
            0xE8, _, _, _, _                          // CALL enqueue
        ];
        // The game sends this from several places; every match is equivalent.
        let sim_site = *builder
            .region
            .scan_aob_all_matches_safe(&sim_pattern)
.context("Error scanning for the UI event sender")?
            .first()
.context("Error finding the UI event sender")?;

        // --- 3) the game's debug code that sends `debug_set_is_scene_paused(bool)`.
        // The leading SETE disambiguates it from a sibling event that shares the shape.
        #[rustfmt::skip]
        let scene_pattern = generate_aob_pattern![
            0x45, 0x85, 0xFF,                         // TEST R15D,R15D
            0x0F, 0x94, 0xC3,                         // SETE BL
            0xB9, 0x10, 0x00, 0x00, 0x00,             // MOV  ECX,0x10
            0xE8, _, _, _, _,                         // CALL operator new
            0x48, 0x89, 0x45, _,                      // MOV  [RBP-?],RAX
            0x48, 0x8D, 0x3D, _, _, _, _,             // LEA  RDI,[base vtable]
            0x48, 0x89, 0x38,                         // MOV  [RAX],RDI
            0x48, 0x8D, 0x0D, _, _, _, _,             // LEA  RCX,[event vtable]
            0x48, 0x89, 0x08,                         // MOV  [RAX],RCX
            0x88, 0x58, 0x08,                         // MOV  [RAX+8],BL
            0x48, 0x8B, 0xD0,                         // MOV  RDX,RAX
            0x48, 0x8B, 0x8D, _, _, _, _,             // MOV  RCX,[RBP+?]
            0xE8, _, _, _, _                          // CALL enqueue
        ];
        let scene_site = builder
            .region
            .scan_aob_single(&scene_pattern)
            .context("Error finding the scene pause sender")?;

        let api = unsafe {
            let new_fn = rel_target(sim_site + 6, sim_site + 10);
            let queue_ofs = (sim_site + 44) as *const u32;
            let queue_ofs = queue_ofs.read_unaligned() as usize;
            let enqueue_fn = rel_target(sim_site + 49, sim_site + 53);

            // the scene-pause sender must use the very same allocator and enqueue function
            let new_fn2 = rel_target(scene_site + 12, scene_site + 16);
            let vtable_scene = rel_target(scene_site + 33, scene_site + 37);
            let enqueue_fn2 = rel_target(scene_site + 54, scene_site + 58);
            anyhow::ensure!(
                new_fn == new_fn2 && enqueue_fn == enqueue_fn2,
                "pause event senders don't agree on new/enqueue; refusing to continue"
            );

            EventApi {
                new_fn,
                enqueue_fn,
                queue_ofs,
                vtable_scene,
            }
        };
        // (ignore "already set": a re-load in the same process finds the same addresses)
        let _ = EVENT_API.set(api);

        let detour = unsafe {
            let det = GenericDetour::new(
                std::mem::transmute::<usize, UiUpdateFn>(update_addr),
                ui_update_hook,
            )?;
            UI_UPDATE_FN = Some(std::mem::transmute::<&(), UiUpdateFn>(det.trampoline()));
            det.enable()?;
            det
        };

        builder
            .toggle("Pause Scene", SCENE_DEFAULTS)
            .tooltip(
                "Freezes the whole scene using the game's own debug \"scene paused\"\n\
                 event. Noclip keeps working while it's on.\n\
                 Single-player only.",
            )
            .config_key("pause_scene")
            .on_value_changed(|paused| {
                set_paused(&SCENE_PAUSED, |api| api.vtable_scene, "the scene", paused)
            })
            .build()?;

        Ok(Self { _detour: detour })
    }

    fn uninit(&mut self) -> anyhow::Result<()> {
        // Don't leave the game paused when the mod is ejected.
        set_paused(&SCENE_PAUSED, |api| api.vtable_scene, "the scene", false);
        Ok(())
    }
}
