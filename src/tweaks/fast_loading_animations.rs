use std::{
    arch::asm,
    sync::atomic::{AtomicU32, Ordering},
};

use anyhow::Context;
use memory_rs::generate_aob_pattern;

use super::{Defaults, InjectAt, MemoryRegionExt, Tweak, TweakConfig};

const FAST_MENU_FADE_DEFAULTS: Defaults<bool> = Defaults::new(true, false);
const SKIP_LOAD_FINISH_DEFAULTS: Defaults<bool> = Defaults::new(true, false);

/// Displacement of `menu_state.fade_cur` inside the object pointed to by R13.
/// 0xbdcf0 through 1.15.27; 0xbdeb0 on 1.15.28. Filled in from the game's own
/// code at load time so the injected stub always uses the right field.
static FADE_OFFSET: AtomicU32 = AtomicU32::new(0xBDCF0);

pub struct FastLoadingAnimationsTweak;

impl TweakConfig for FastLoadingAnimationsTweak {
    const CONFIG_ID: &'static str = "fast_loading_animations_tweak";
}

impl Tweak for FastLoadingAnimationsTweak {
    #[allow(clippy::too_many_lines)]
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Performance"));

        // --- main menu fading

        // ```
        // ... // some junk because I need more space to inject
        // menu_state.fade_cur++;
        // ```
        #[rustfmt::skip]
        let memory_pattern = generate_aob_pattern![
            0x49, 0x8B, 0xD7,                        // MOV    RDX,R15 (unimportant) on 1.13.1+
            0xff, 0x90, 0xf0, 0x00, 0x00, 0x00,      // CALL   qword ptr [RAX + 0xf0] (unimportant)
            0x41, 0xff, 0x85, _, _, _, _             // INC    dword ptr [R13 + fade_cur] (moved in 1.15.28)
        ];

        let fade_site = builder
            .region
            .scan_aob_single(&memory_pattern)
            .context("Error finding menu fade addr")?;
        let fade_disp = unsafe { std::slice::from_raw_parts((fade_site + 12) as *const u8, 4) };
        FADE_OFFSET.store(
            u32::from_le_bytes(fade_disp.try_into().unwrap()),
            Ordering::Relaxed,
        );

        let menu_fade_injection = builder
            .injection(
                &memory_pattern,
                {
                    // CALL custom_fade
                    let mut inject = vec![0xff, 0x15, 0x02, 0x00, 0x00, 0x00, 0xeb, 0x08];
                    inject.extend_from_slice(&(custom_fade as usize).to_le_bytes());
                    // pad with NOP
                    inject.resize(memory_pattern.size, 0x90);
                    inject
                },
                InjectAt::Start,
            )
            .context("Error finding menu fade addr")?;

        builder
            .toggle("Fast Main Menu Fade", FAST_MENU_FADE_DEFAULTS)
            .tooltip("Speeds up the main menu loading fade")
            .config_key("fast_main_menu_fade")
            .injection(menu_fade_injection, false)
            .build()?;

        // --- skip loading wheel finish animation

        #[rustfmt::skip]
        let skip_load_finish_injection = builder.injection(
            // `&& (visual_progress == 1.0)`
            generate_aob_pattern![
                0x0f, 0x2e, 0xc6, // UCOMISS    XMM0,XMM6
                0x7a, 0x41,       // JP         +41
                0x75, 0x3f        // JNZ        +3f
            ],
            // NOP the JNZ
            vec![0x90, 0x90],
            InjectAt::End,
        ).context("Error finding skip load finish addr")?;

        builder
            .toggle("Skip Loading Finish Animation", SKIP_LOAD_FINISH_DEFAULTS)
            .tooltip("Skips the animation of the progress bar going to 100%")
            .config_key("skip_loading_finish_animation")
            .injection(skip_load_finish_injection, false)
            .build()?;

        Ok(Self)
    }
}

#[no_mangle]
extern "stdcall" fn custom_fade() {
    unsafe {
        asm!(
            // Save a scratch register and keep the stack depth at the original
            // call site identical (one `sub rsp, 8` before the game's call).
            "push r10",
            "sub rsp, 8",
            "lea r10, [rip + {offset}]",
            "mov r10d, dword ptr [r10]",
            "mov qword ptr [rsp], r10",
            "mov rdx,r15",                         // original code
            "call [rax + 0xf0]",                   // original code
            "mov r10d, dword ptr [rsp]",
            "add dword ptr [r13 + r10],15",        // inc by 15 instead of 1
            "add rsp, 8",
            "pop r10",
            offset = sym FADE_OFFSET,
        );
    }
}