use std::ptr::{copy_nonoverlapping, write_volatile};

use anyhow::Context;
use memory_rs::{generate_aob_pattern, internal::injections::Injection};
use winapi::{
    ctypes::c_void,
    um::{
        memoryapi::VirtualAlloc,
        processthreadsapi::{FlushInstructionCache, GetCurrentProcess},
        winnt::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE},
    },
};

use super::{Defaults, MemoryRegionExt, Tweak, TweakConfig};

// Off by default (opt-in). Vanilla is "off".
const ENABLED_DEFAULTS: Defaults<bool> = Defaults::new(false, false);
// Default factor matches the original trainer (x10). Vanilla is x1.
const FACTOR_DEFAULTS: Defaults<f32> = Defaults::new(10.0, 1.0);
const FACTOR_MIN: f32 = 1.0;
const FACTOR_MAX: f32 = 1000.0;

// Layout of the small executable block we allocate near the game's code.
const BLOCK_SIZE: usize = 0x1000;
const FACTOR_OFS: usize = 0x00; // f32 multiplier, written live from the UI
const STUB_A_OFS: usize = 0x10;
const STUB_B_OFS: usize = 0x30;

// Slider objects store `min @ +0x68`, `max @ +0x6C`, `position (0..1) @ +0x74` (all f32).
// The game reads the max in two places. Both are a plain `movss <xmm>,[<obj>+6C]`
// (5 bytes), which is exactly the size of a `call rel32`, so we replace each with a
// call to a tiny stub that does the same load and then scales the value:
//
//   site A (slider clamp):  movss xmm0,[rbx+6C]   F3 0F 10 43 6C
//   site B (slider lerp):   movss xmm7,[rcx+6C]   F3 0F 10 79 6C
//
// The stubs touch only the destination register (no flags, no other registers), so
// the surrounding code (which e.g. does `ja` on flags from an earlier `comiss`) is
// unaffected.
const ORIG_A: [u8; 5] = [0xF3, 0x0F, 0x10, 0x43, 0x6C];
const ORIG_B: [u8; 5] = [0xF3, 0x0F, 0x10, 0x79, 0x6C];
// ModRM bytes for `mulss xmm0,[rip+disp32]` / `mulss xmm7,[rip+disp32]`
const MODRM_XMM0_RIP: u8 = 0x05;
const MODRM_XMM7_RIP: u8 = 0x3D;

pub struct SliderMultiplierTweak;

impl TweakConfig for SliderMultiplierTweak {
    const CONFIG_ID: &'static str = "slider_multiplier_tweak";
}

/// Allocate one RWX page within `rel32` reach (+-2GB) of `hint`.
///
/// # Safety
/// Calls `VirtualAlloc`; the returned memory is never freed (see note in `new`).
unsafe fn alloc_near(hint: usize) -> anyhow::Result<usize> {
    const GRANULARITY: usize = 0x1_0000; // allocation granularity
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
                PAGE_EXECUTE_READWRITE,
            );
            if !p.is_null() {
                return Ok(p as usize);
            }
        }
    }
    anyhow::bail!("couldn't allocate executable memory near the game's code")
}

/// `movss <reg>,[<obj>+6C]` (original instruction) ; `mulss <reg>,[rip+factor]` ; `ret`
fn build_stub(orig: [u8; 5], mulss_modrm: u8, stub_addr: usize, factor_addr: usize) -> [u8; 14] {
    let mut code = [0u8; 14];
    code[..5].copy_from_slice(&orig);
    code[5..9].copy_from_slice(&[0xF3, 0x0F, 0x59, mulss_modrm]);
    // rip-relative displacement is measured from the end of the mulss (offset 5 + 8 = 13)
    let next = stub_addr + 13;
    let disp = i32::try_from(factor_addr as isize - next as isize).unwrap_or(0);
    code[9..13].copy_from_slice(&disp.to_le_bytes());
    code[13] = 0xC3; // ret
    code
}

/// `call rel32` from `site` to `target`.
fn call_to(site: usize, target: usize) -> anyhow::Result<Vec<u8>> {
    let rel = i32::try_from(target as isize - (site + 5) as isize)
        .context("stub is out of rel32 range of the patch site")?;
    let mut bytes = vec![0xE8];
    bytes.extend_from_slice(&rel.to_le_bytes());
    Ok(bytes)
}

impl Tweak for SliderMultiplierTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Fun Stuff"));

        // --- find the two places the game reads a slider's max value

        #[rustfmt::skip]
        let pattern_a = generate_aob_pattern![
            0x0F, 0x2F, 0xD3,                   // COMISS     XMM2,XMM3
            0xF3, 0x0F, 0x10, 0x43, 0x6C,       // MOVSS      XMM0,dword ptr [RBX + 0x6c]   (slider max)
            0x77, 0x03                          // JA         +3
        ];
        let site_a = builder
            .region
            .scan_aob_single(&pattern_a)
            .context("Error finding slider max clamp addr")?
            + 3;

        #[rustfmt::skip]
        let pattern_b = generate_aob_pattern![
            0x0F, 0x29, 0x7C, 0x24, 0x30,       // MOVAPS     xmmword ptr [RSP + 0x30],XMM7
            0xF3, 0x0F, 0x10, 0x79, 0x6C,       // MOVSS      XMM7,dword ptr [RCX + 0x6c]   (slider max)
            0x0F, 0x28, 0xCF                    // MOVAPS     XMM1,XMM7
        ];
        let site_b = builder
            .region
            .scan_aob_single(&pattern_b)
            .context("Error finding slider max lerp addr")?
            + 5;

        // --- build the stubs in a block near the game's code
        //
        // NOTE: the block is intentionally never freed. The patched instructions are
        // restored when the injections are dropped (eject), but a game thread could still
        // be inside a stub at that moment, so leaking one page is the crash-proof choice.

        let block = unsafe { alloc_near(site_a)? };
        let factor_addr = block + FACTOR_OFS;
        let stub_a = block + STUB_A_OFS;
        let stub_b = block + STUB_B_OFS;

        unsafe {
            write_volatile(factor_addr as *mut f32, FACTOR_DEFAULTS.default);

            let code_a = build_stub(ORIG_A, MODRM_XMM0_RIP, stub_a, factor_addr);
            let code_b = build_stub(ORIG_B, MODRM_XMM7_RIP, stub_b, factor_addr);
            copy_nonoverlapping(code_a.as_ptr(), stub_a as *mut u8, code_a.len());
            copy_nonoverlapping(code_b.as_ptr(), stub_b as *mut u8, code_b.len());

            FlushInstructionCache(GetCurrentProcess(), block as *const c_void, BLOCK_SIZE);
        }

        let inject_a = Injection::new(site_a, call_to(site_a, stub_a)?);
        let inject_b = Injection::new(site_b, call_to(site_b, stub_b)?);

        // sanity check: what we are about to replace must be exactly what our stubs re-execute
        anyhow::ensure!(
            inject_a.f_orig == ORIG_A && inject_b.f_orig == ORIG_B,
            "slider max instructions don't match what was expected"
        );

        builder
            .toggle("Slider Max Multiplier", ENABLED_DEFAULTS)
            .tooltip(
                "Multiplies the maximum of in-game sliders by the factor below,\n\
                 so sliders can go past their normal limit.\n\
                 Applies to every slider that uses the standard slider code,\n\
                 and stacks with other slider-range tweaks.",
            )
            .config_key("slider_multiplier")
            .injection(inject_a, false)
            .injection(inject_b, false)
            .build()?;

        builder
            .slider("Slider Max Factor", FACTOR_DEFAULTS, FACTOR_MIN, FACTOR_MAX)
            .tooltip("How much to multiply slider maximums by (only used while the multiplier is on)")
            .config_key("slider_multiplier_factor")
            .on_value_changed(move |factor| unsafe {
                write_volatile(factor_addr as *mut f32, factor);
            })
            .build()?;

        Ok(Self)
    }
}
