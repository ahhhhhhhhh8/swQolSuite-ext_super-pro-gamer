use std::sync::OnceLock;

use anyhow::Context;
use hudhook::tracing::error;
use memory_rs::{generate_aob_pattern, internal::memory_region::MemoryRegion};

use super::{settings::button::ButtonBuilder, pause_simulation, MemoryRegionExt, Tweak, TweakConfig};

// How to trigger these: the game already has internal "spawn X" actions (game-to-logic
// events) that each compute a point ~1000m in front of the player's camera and forward a
// spawn request there with the default size/magnitude. We don't know of a key or menu that
// triggers them normally, but the handling code for each is intact, so we can send the
// events ourselves exactly the way the game's own UI code would.
//
// Each event is a tiny `{ vtable_ptr }` object, built with the game's own allocator and
// pushed onto the game's own UI->logic queue, using the same mechanism as the pause toggle.
// For the UI manager pointer (the owner of that queue) we reuse pause_simulation's own hook
// via `pause_simulation::ui_manager()`, instead of installing a second detour on the same
// function: retour overwrites a hooked function's prologue bytes once enabled, so a second,
// independent AOB scan for that same function (after pause_simulation's tweak has already
// loaded) finds nothing. Because of that, this tweak only works while the Pause Scene tweak
// is also present in the build (it doesn't need to be turned on, just loaded).
//
// Unlike the pause events, nothing in the game currently *sends* any of these 5, so there's
// no existing code we can scan to learn their vtable addresses at runtime (the way we do for
// `new`/`enqueue`/the queue offset below). Instead they are recovered from the game's own
// RTTI at load time and verified against each event's "get type id" stub. That keeps them
// working when a game update moves the vtable region (as 1.15.27 and 1.15.28 did) and makes
// a future layout change fail with a panel error instead of dereferencing a stale pointer.
struct SpawnEvent {
    name: &'static str,
    /// RTTI class name (without the `.?AU`/`@@` decoration).
    class_name: &'static str,
    expected_type_id: u32,
}

const SPAWN_EVENTS: [SpawnEvent; 5] = [
    SpawnEvent { name: "Tornado", class_name: "c_event_game_to_logic_spawn_tornado", expected_type_id: 18 },
    SpawnEvent { name: "Meteor", class_name: "c_event_game_to_logic_spawn_meteor", expected_type_id: 19 },
    SpawnEvent { name: "Whirlpool", class_name: "c_event_game_to_logic_spawn_whirlpool", expected_type_id: 17 },
    SpawnEvent { name: "Megalodon", class_name: "c_event_game_to_logic_spawn_megalodon", expected_type_id: 21 },
    SpawnEvent { name: "Kraken", class_name: "c_event_game_to_logic_spawn_kraken", expected_type_id: 22 },
];

struct EventApi {
    new_fn: usize,
    enqueue_fn: usize,
    queue_ofs: usize,
}
static EVENT_API: OnceLock<EventApi> = OnceLock::new();

unsafe fn read_i32(addr: usize) -> i32 {
    unsafe { (addr as *const i32).read_unaligned() }
}
unsafe fn rel_target(rel_at: usize, end: usize) -> usize {
    unsafe { end.wrapping_add_signed(read_i32(rel_at) as isize) }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Read a little-endian `u64` out of the module image without ever dereferencing
/// a value from the image as a pointer (a stale vtable slot can contain garbage).
fn image_u64(image: &[u8], offset: usize) -> Option<u64> {
    let bytes = image.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// Locate a class's vtable at runtime through MSVC RTTI instead of hardcoding its
/// RVA. Game updates move the vtable region (1.15.27 and 1.15.28 both did), which
/// previously made the old hardcoded addresses point into arbitrary code/data;
/// the old check then dereferenced that garbage and crashed the game.
///
/// Layout used (x64):
///   type descriptor: [pVFTable, spare, name ".?AU<class>@@"]
///   complete object locator: [sig=1, offset, cdOffset, pTD (RVA), pCD (RVA)]
///   vtable[-1] points at the COL, vtable[+8] is the "get type id" stub
///     (`B8 <id> C3`).
fn find_rtti_vtable(
    region: &MemoryRegion,
    class_name: &str,
    expected_type_id: u32,
) -> anyhow::Result<usize> {
    let base = region.start_address;
    // SAFETY: GetModuleInformation gave us this exact image range, and the game
    // image is fully committed (memory-rs scans it the same way).
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, region.size) };

    let decorated = format!(".?AU{class_name}@@");
    let name_offset = find_subslice(image, decorated.as_bytes())
        .with_context(|| format!("RTTI name for {class_name} not found"))?;
    anyhow::ensure!(name_offset >= 16, "RTTI name for {class_name} is too close to image start");
    let td_rva = name_offset - 16;
    anyhow::ensure!(
        image.get(td_rva..td_rva + 16).is_some_and(|td| td[8..16] == [0; 8]),
        "RTTI type descriptor for {class_name} isn't what was expected"
    );

    // Find every COL whose pTypeDescriptor points at our type descriptor.
    let mut col_rvas = Vec::new();
    if image.len() >= 20 {
        for offset in (0..=image.len() - 20).step_by(4) {
            if image[offset] != 1 || image[offset + 1..offset + 4] != [0, 0, 0] {
                continue;
            }
            let ptd = u32::from_le_bytes(image[offset + 12..offset + 16].try_into().unwrap()) as usize;
            if ptd == td_rva {
                col_rvas.push(offset);
            }
        }
    }
    anyhow::ensure!(!col_rvas.is_empty(), "RTTI locator for {class_name} not found");

    for col_rva in col_rvas {
        let col_pointer = (base + col_rva) as u64;
        let needle = col_pointer.to_le_bytes();
        let mut search_from = 0usize;
        while let Some(pos) = find_subslice(&image[search_from..], &needle) {
            let pointer_offset = search_from + pos;
            search_from = pointer_offset + 1;
            if pointer_offset + 16 > image.len() {
                break;
            }
            let vtable_rva = pointer_offset + 8;
            let Some(getter) = image_u64(image, vtable_rva + 8) else { continue };
            let Some(getter_rva) = (getter as usize).checked_sub(base) else { continue };
            let Some(stub) = image.get(getter_rva..getter_rva + 6) else { continue };
            let id = u32::from_le_bytes(stub[1..5].try_into().unwrap());
            if stub[0] == 0xB8 && id == expected_type_id && stub[5] == 0xC3 {
                return Ok(base + vtable_rva);
            }
        }
    }

    anyhow::bail!("{} spawn event's vtable isn't what was expected (game update?)", class_name)
}

/// Build and send one bare `{ vtable }` event through the game's own queue.
fn spawn(vtable: usize, name: &str) {
    let Some(api) = EVENT_API.get() else { return };
    let ui = pause_simulation::ui_manager();
    if ui == 0 {
        error!("Couldn't spawn {name}: the game's UI manager hasn't been seen yet");
        return;
    }
    unsafe {
        let new_fn: extern "C" fn(usize) -> *mut u8 = std::mem::transmute(api.new_fn);
        let enqueue: extern "C" fn(usize, *mut u8) -> usize = std::mem::transmute(api.enqueue_fn);

        let event = new_fn(0x10);
        if event.is_null() {
            error!("Couldn't spawn {name}: game allocator returned null");
            return;
        }
        (event as *mut usize).write(vtable);
        (event.add(8) as *mut u64).write(0);
        enqueue(ui + api.queue_ofs, event);
    }
}

pub struct WeatherEventsTweak;

impl TweakConfig for WeatherEventsTweak {
    const CONFIG_ID: &'static str = "weather_events_tweak";
}

impl Tweak for WeatherEventsTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Fun Stuff"));

        // Learn `new`, `enqueue` and the queue offset from the game's own code that sends
        // the (unrelated) simulation-paused event — every game-to-logic event is sent the
        // same way, so this works as an anchor for these three regardless of event type.
        #[rustfmt::skip]
        let sim_pattern = generate_aob_pattern![
            0xB9, 0x10, 0x00, 0x00, 0x00,
            0xE8, _, _, _, _,
            0x48, 0x89, 0x45, _,
            0x4C, 0x8D, 0x25, _, _, _, _,
            0x4C, 0x89, 0x20,
            0x48, 0x8D, 0x0D, _, _, _, _,
            0x48, 0x89, 0x08,
            0xC6, 0x40, 0x08, 0x00,
            0x48, 0x8B, 0xD0,
            0x49, 0x8D, 0x8E, _, _, _, _,
            0xE8, _, _, _, _
        ];
        let sim_site = *builder
            .region
            .scan_aob_all_matches_safe(&sim_pattern)
            .context("Error scanning for a UI event sender")?
            .first()
            .context("Error finding a UI event sender")?;

        let api = unsafe {
            let new_fn = rel_target(sim_site + 6, sim_site + 10);
            let queue_ofs = (sim_site + 44) as *const u32;
            let queue_ofs = queue_ofs.read_unaligned() as usize;
            let enqueue_fn = rel_target(sim_site + 49, sim_site + 53);
            EventApi { new_fn, enqueue_fn, queue_ofs }
        };
        let _ = EVENT_API.set(api);

        // Find each vtable from the game's own RTTI data. No hardcoded RVAs: the
        // vtable region moved in 1.15.27 and again in 1.15.28.
        for ev in &SPAWN_EVENTS {
            let vtable_addr = find_rtti_vtable(
                builder.region,
                ev.class_name,
                ev.expected_type_id,
            )
            .with_context(|| format!("{} spawn event", ev.name))?;

            ButtonBuilder::new(builder, format!("Spawn {}", ev.name))
                .tooltip(format!(
                    "Spawns a {} about 1km ahead of you, the same way the game's own\n\
                     (currently unused) debug action would. Single-player only.",
                    ev.name
                ))
                .on_click(move || spawn(vtable_addr, ev.name))
                .build()?;
        }

        Ok(Self)
    }
}
