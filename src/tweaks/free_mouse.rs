use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use memory_rs::generate_aob_pattern;
use hudhook::imgui::{Key, Ui};
use retour::GenericDetour;

use super::{Defaults, MemoryRegionExt, Tweak, TweakConfig};

// Off by default (opt-in). Vanilla is "off".
const ENABLED_DEFAULTS: Defaults<bool> = Defaults::new(false, false);

// The game (GLFW) captures the mouse for camera control and releases it for menus. Every
// frame its UI tick calls this function with the *wanted* state:
//
//   set_cursor_captured(window, captured: 0 | 1)
//     0 -> GLFW_CURSOR_NORMAL   (0x34001): visible, free cursor
//     1 -> GLFW_CURSOR_DISABLED (0x34003): hidden, locked, raw mouse-look
//
// While F4 has toggled this tweak on and the swQolSuite menu is open, we ask for "free cursor"
// regardless of what the game wants. As soon as the menu closes the game's own request goes
// through again and it re-captures the mouse by itself.
//
// Mouse-look in the game is message-driven (it never polls the cursor position), so the
// overlay also swallows mouse and raw-input window messages while this is active (see
// `message_filter` in `lib.rs`), which keeps the camera from turning while you use the menu.
type SetCursorCapturedFn = extern "fastcall" fn(*mut u8, u8);
static mut SET_CURSOR_CAPTURED: Option<SetCursorCapturedFn> = None;

static ENABLED: AtomicBool = AtomicBool::new(false);
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// Called by the overlay every frame with whether the menu is currently shown.
pub fn set_menu_open(open: bool) {
    MENU_OPEN.store(open, Ordering::Relaxed);
}

/// True while the menu is open and the mouse should belong to it instead of the camera.
pub fn is_active() -> bool {
    ENABLED.load(Ordering::Relaxed) && MENU_OPEN.load(Ordering::Relaxed)
}

/// True when the cursor is currently released for the overlay instead of captured by the game.
pub fn is_unlocked() -> bool {
    is_active()
}

extern "fastcall" fn set_cursor_captured_hook(window: *mut u8, captured: u8) {
    let captured = if is_active() { 0 } else { captured };
    unsafe {
        let orig = SET_CURSOR_CAPTURED.unwrap_unchecked();
        orig(window, captured);
    }
}

pub struct FreeMouseTweak {
    _detour: GenericDetour<SetCursorCapturedFn>,
}

impl TweakConfig for FreeMouseTweak {
    const CONFIG_ID: &'static str = "free_mouse_tweak";
}

impl Tweak for FreeMouseTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Experimental"));

        #[rustfmt::skip]
        let pattern = generate_aob_pattern![
            0x48, 0x89, 0x5C, 0x24, 0x08,                   // MOV  [RSP + 8],RBX
            0x57,                                           // PUSH RDI
            0x48, 0x83, 0xEC, 0x20,                         // SUB  RSP,0x20
            0x83, 0x3D, _, _, _, _, 0x00,                   // CMP  dword ptr [glfw initialised],0
            0x48, 0x8B, 0x99, _, _, _, _,                   // MOV  RBX,[RCX + ..]    (GLFW window)
            0x0F, 0xB6, 0xC2,                               // MOVZX EAX,DL           (captured flag)
            0x8D, 0x3C, 0x45, 0x01, 0x40, 0x03, 0x00,       // LEA  EDI,[RAX*2 + 0x34001]  (cursor mode)
            0x75, 0x16,                                     // JNZ  ...
            0x33, 0xD2,                                     // XOR  EDX,EDX
            0xB9, 0x01, 0x00, 0x01, 0x00                    // MOV  ECX,0x10001       (GLFW_NOT_INITIALIZED)
        ];
        let addr = builder
            .region
            .scan_aob_single(&pattern)
            .context("Error finding the cursor capture function")?;

        let detour = unsafe {
            let det = GenericDetour::new(
                std::mem::transmute::<usize, SetCursorCapturedFn>(addr),
                set_cursor_captured_hook,
            )?;
            SET_CURSOR_CAPTURED = Some(std::mem::transmute::<&(), SetCursorCapturedFn>(det.trampoline()));
            det.enable()?;
            det
        };


        Ok(Self { _detour: detour })
    }

    fn constant_render(&mut self, ui: &Ui) -> anyhow::Result<()> {
        if ui.is_key_pressed_no_repeat(Key::F4) {
            ENABLED.store(!ENABLED.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        Ok(())
    }

    fn uninit(&mut self) -> anyhow::Result<()> {
        // Hand the mouse back to the game before the hook goes away.
        ENABLED.store(false, Ordering::Relaxed);
        MENU_OPEN.store(false, Ordering::Relaxed);
        Ok(())
    }
}
