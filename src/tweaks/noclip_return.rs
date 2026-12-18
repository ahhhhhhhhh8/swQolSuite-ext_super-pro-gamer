use anyhow::Context;
use memory_rs::generate_aob_pattern;

use super::{Defaults, InjectAt, Tweak, TweakConfig};

// Off by default (opt-in). Vanilla is "off".
const ENABLED_DEFAULTS: Defaults<bool> = Defaults::new(false, false);

pub struct FreecamTweak;

impl TweakConfig for FreecamTweak {
    const CONFIG_ID: &'static str = "freecam_tweak";
}

// How the game handles toggling noclip ("debug_toggle_flying"):
//
// The handler stores the new on/off state, then branches on it. Both branches finish by
// sending the server a "request_teleport" message:
//   * turning noclip ON  : teleport to the character's current position,
//   * turning noclip OFF : teleport to the free camera's position (where you flew to).
//
// That second teleport is what drops you wherever you landed, and a teleport request also
// resets the character (it gets taken out of its seat and stood up).
//
// Freecam combines both patches: bypass the OFF-path teleport and suppress the teleport
// request entirely. The character therefore remains at the starting position (and stays
// seated) while the camera moves independently.
impl Tweak for FreecamTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Fun Stuff"));

        #[rustfmt::skip]
        let return_inject = builder.injection(
            generate_aob_pattern![
                0x41, 0x0F, 0xB6, 0x44, 0x24, 0x08,             // MOVZX  EAX,byte ptr [R12 + 8]   (new state)
                0x41, 0x88, 0x87, _, _, _, _,                   // MOV    byte ptr [R15 + ..],AL   (store state)
                0x84, 0xC0,                                     // TEST   AL,AL
                0x74, _,                                        // JZ     <noclip OFF path>
                0x49, 0x8B, 0x07,                               // MOV    RAX,[R15]                (noclip ON path)
                0x48, 0x8B, 0x88, _, _, _, _,                   // MOV    RCX,[RAX + ..]
                0x48, 0x85, 0xC9,                               // TEST   RCX,RCX
                0x0F, 0x84, _, _, _, _,                         // JZ     <done>
                0x83, 0x39, 0x04,                               // CMP    dword ptr [RCX],4        (is a character)
                0x0F, 0x85, _, _, _, _                          // JNZ    <done>
            ],
            // never take the OFF path: replace the JZ with two NOPs
            vec![0x90, 0x90],
            InjectAt::StartOffset(15),
        ).context("Error finding noclip toggle addr")?;

        #[rustfmt::skip]
        let no_teleport_inject = builder.injection(
            generate_aob_pattern![
                0xF2, 0x0F, 0x11, 0x70, 0x10,                   // MOVSD  [RAX + 0x10],XMM6        (x)
                0x66, 0x0F, 0x15, 0xF6,                         // UNPCKHPD XMM6,XMM6
                0xF2, 0x0F, 0x11, 0x70, 0x18,                   // MOVSD  [RAX + 0x18],XMM6        (y)
                0xF2, 0x0F, 0x11, 0x78, 0x20,                   // MOVSD  [RAX + 0x20],XMM7        (z)
                0x48, 0x8B, 0xD0,                               // MOV    RDX,RAX                  (the message)
                0x48, 0x8D, 0x8E, 0x40, 0x03, 0x00, 0x00,       // LEA    RCX,[RSI + 0x340]        (the queue)
                0xE8, _, _, _, _,                               // CALL   enqueue                  (send it)
                0xE9, _, _, _, _                                // JMP    <done>
            ],
            // skip sending: replace the CALL with a 5-byte NOP
            vec![0x0F, 0x1F, 0x44, 0x00, 0x00],
            InjectAt::StartOffset(29),
        ).context("Error finding noclip teleport request addr")?;

        builder
            .toggle("Freecam", ENABLED_DEFAULTS)
            .tooltip(
                "Fly the camera without moving or resetting your character. Turning noclip off\n\
                 returns you to your starting position; your character stays seated.\n\
                 Experimental.",
            )
            .config_key("freecam")
            .injection(return_inject, false)
            .injection(no_teleport_inject, false)
            .build()?;

        Ok(Self)
    }
}
