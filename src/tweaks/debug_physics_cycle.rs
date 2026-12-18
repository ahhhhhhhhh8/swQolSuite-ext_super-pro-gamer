use anyhow::Context;
use memory_rs::generate_aob_pattern;

use super::{Defaults, InjectAt, MemoryRegionExt, Tweak, TweakConfig};

// Off by default (opt-in). Vanilla is "off".
const ENABLED_DEFAULTS: Defaults<bool> = Defaults::new(false, false);

pub struct DebugPhysicsCycleTweak;

impl TweakConfig for DebugPhysicsCycleTweak {
    const CONFIG_ID: &'static str = "debug_physics_cycle_tweak";
}

// The F2 debug overlay has four states: off, "Debug Vehicle Physics", "Debug Buoyancy Mesh"
// and "Debug Buoyancy Volume". All four still exist in the game's code (the labels, the
// render-flag toggling, all of it), but the current F2 handler only ever toggles the state
// between 0 (off) and 1 (vehicle physics):
//
//     state = (state == 0) ? 1 : 0;
//
// This replaces that with the old, full cycle:
//
//     state = (state + 1) & 3;        // off -> vehicle physics -> buoyancy mesh
//                                      // -> buoyancy volume -> off -> ...
impl Tweak for DebugPhysicsCycleTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Fun Stuff"));

        // Jump distances and the overlay-state field offset changed in 1.15.28;
        // wildcard them and read the actual displacement from the matched site.
        #[rustfmt::skip]
        let pattern = generate_aob_pattern![
            0x83, 0xFE, 0x62,                               // CMP   ESI,0x62
            0x75, _,                                         // JNZ
            0x83, 0xFB, 0x01,                               // CMP   EBX,1
            0x0F, 0x94, 0xC0,                               // SETE  AL
            0x88, 0x87, _, _, _, _,                         // MOV   [RDI + state flag],AL
            0xE9, _, _, _, _,                               // JMP
            0x83, 0xFE, 0x31,                               // CMP   ESI,0x31          (F2)
            0x0F, 0x85, _, _, _, _,                         // JNZ
            0x83, 0xFB, 0x01,                               // CMP   EBX,1
            0x0F, 0x85, _, _, _, _,                         // JNZ
            0x45, 0x33, 0xE4,                                // XOR   R12D,R12D         (kept: used later as a zero constant)
            0x41, 0x8B, 0xDC,                                // MOV   EBX,R12D
            0x44, 0x39, 0xA7, _, _, _, _,                   // CMP   [RDI + state],R12D
            0x0F, 0x94, 0xC3,                               // SETE  BL
            0x89, 0x9F, _, _, _, _                          // MOV   [RDI + state],EBX   (state = state==0 ? 1 : 0)
        ];
        let site = builder
            .region
            .scan_aob_single(&pattern)
            .context("Error finding the F2 debug overlay cycle")?;
        // disp32 of the `cmp [rdi+disp32],r12d` instruction at pattern offset 46.
        let state_disp = unsafe { std::slice::from_raw_parts((site + 49) as *const u8, 4) };
        anyhow::ensure!(
            state_disp == [0x50, 0x3B, 0, 0] || state_disp == [0x60, 0x3B, 0, 0],
            "F2 debug overlay state offset isn't what was expected (game update?)"
        );

        let mut inject = vec![
            // state = (state + 1) & 3   (leaves R12D untouched)
            0x8B, 0x9F, // MOV EBX,[RDI + state]
        ];
        inject.extend_from_slice(state_disp);
        inject.extend_from_slice(&[
            0xFF, 0xC3, // INC EBX
            0x83, 0xE3, 0x03, // AND EBX,3
            0x89, 0x9F, // MOV [RDI + state],EBX
        ]);
        inject.extend_from_slice(state_disp);
        inject.extend_from_slice(&[0x90, 0x90]); // pad out to the 19 bytes being replaced

        let inject = builder
            .injection(&pattern, inject, InjectAt::StartOffset(43)) // right after the XOR R12D,R12D
            .context("Error preparing the F2 debug overlay cycle")?;

        builder
            .toggle("Full F2 Debug Overlay Cycle", ENABLED_DEFAULTS)
            .tooltip(
                "Restores F2 cycling through all 4 debug overlays (off, vehicle physics,\n\
                 buoyancy mesh, buoyancy volume) instead of just toggling vehicle physics.\n\
                 Visual only.",
            )
            .config_key("debug_physics_cycle")
            .injection(inject, false)
            .build()?;

        Ok(Self)
    }
}
