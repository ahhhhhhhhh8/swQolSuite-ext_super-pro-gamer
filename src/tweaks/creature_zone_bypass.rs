use std::ptr::copy_nonoverlapping;

use anyhow::Context;
use memory_rs::{generate_aob_pattern, internal::injections::Injection};
use winapi::{
    ctypes::c_void,
    um::{
        memoryapi::VirtualAlloc,
        winnt::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE},
    },
};

use super::{Defaults, MemoryRegionExt, Tweak, TweakConfig};

// Off by default (opt-in). Vanilla is "off".
const ENABLED_DEFAULTS: Defaults<bool> = Defaults::new(false, false);

// Megalodon and kraken spawns pick a map tile from a small, fixed registry of pre-tagged
// "encounter zones" (round-robin through whichever tiles the map happened to register), then
// spatially search outward from there for a tile that passes the registry check before
// spawning. On a map with few or no such tiles registered nearby, every attempt can silently
// fail no matter where you stand — it isn't a water-presence check, it's "was a tile within
// the search found to be pre-tagged for this?" (confirmed by reading the search function
// itself: it's a nested grid search, not a simple yes/no test).
//
// This patch does two things, for each of the two spawn handlers:
//   1. Skips acting on a "no valid tile found" result (`test al,al ; je <fail>` -> NOP'd), so
//      the handler always continues to building and sending the spawn.
//   2. Right before that send, replaces the position it computed (tile center plus a small
//      random scatter, with height hardcoded to a constant 0.0) with your own position
//      instead, read from the same camera-position fields tornado/meteor/whirlpool use. This
//      also fixes height: vanilla always spawns these at sea level regardless of where you
//      are, so on an elevated structure or underwater the creature could appear far above or
//      below you.
//
// Megalodon and kraken are separate functions with slightly different code (different
// register allocation even though the logic is identical), so each needs its own small code
// cave and its own position-write pattern; the "no valid tile" check is identical between the
// two, so that one pattern is shared and checked to match exactly twice.
//
// Known limitation seen in testing: a second kraken spawn after the first doesn't appear to do
// anything. The function this patch bypasses (the registry search) is a spatial search, not a
// population-limit check, so that 1-at-a-time behaviour is unlikely to be coming from here —
// more likely enforced elsewhere (e.g. logic/server-side after the spawn request is received),
// which hasn't been traced yet.

const BLOCK_SIZE: usize = 0x1000;

/// Allocate one RWX page within `rel32` reach (+-2GB) of `hint`.
///
/// # Safety
/// Calls `VirtualAlloc`; the returned memory is never freed (a game thread could still be
/// inside a stub at the moment this tweak is ejected, so leaking one page per site is the
/// crash-proof choice, matching the other tweaks that allocate their own code caves).
unsafe fn alloc_near(hint: usize) -> anyhow::Result<usize> {
    const GRANULARITY: usize = 0x1_0000;
    const REACH: usize = 0x7000_0000;

    let base = hint & !(GRANULARITY - 1);
    for i in 1..=(REACH / GRANULARITY) {
        let delta = i * GRANULARITY;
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

/// Build a stub that writes your camera position (from `[r15+0xa70/+0xa78/+0xa80]`) into the
/// three fields at `[rbp+0x110]`/`[rbp+0x118]`/`[rbp+0x120]` the game was about to write its
/// own tile-plus-scatter position into, then jumps back to resume normal execution.
fn build_position_stub(stub_addr: usize, return_to: usize) -> Vec<u8> {
    let mut code = Vec::with_capacity(64);
    for (src_ofs, dst_ofs) in [(0xa70u32, 0x110u32), (0xa78, 0x118), (0xa80, 0x120)] {
        // movsd xmm0,[r15+src_ofs]   (REX.B to reach r15 as the base register)
        code.extend_from_slice(&[0xF2, 0x41, 0x0F, 0x10, 0x87]);
        code.extend_from_slice(&src_ofs.to_le_bytes());
        // movsd [rbp+dst_ofs],xmm0
        code.extend_from_slice(&[0xF2, 0x0F, 0x11, 0x85]);
        code.extend_from_slice(&dst_ofs.to_le_bytes());
    }
    // jmp <return_to>
    let jmp_end = stub_addr + code.len() + 5;
    let rel = i32::try_from(return_to as isize - jmp_end as isize)
        .expect("return address is out of rel32 range");
    code.push(0xE9);
    code.extend_from_slice(&rel.to_le_bytes());
    code
}

fn make_position_injection(z_write_at: usize, z_write_len: usize) -> anyhow::Result<Injection> {
    let block = unsafe { alloc_near(z_write_at)? };
    let return_to = z_write_at + z_write_len;
    let stub = build_position_stub(block, return_to);
    unsafe {
        copy_nonoverlapping(stub.as_ptr(), block as *mut u8, stub.len());
    }

    let jmp_end = z_write_at + 5;
    let rel = i32::try_from(block as isize - jmp_end as isize)
        .context("code cave is out of rel32 range of the patch site")?;
    let mut patch = vec![0xE9];
    patch.extend_from_slice(&rel.to_le_bytes());
    patch.resize(z_write_len, 0x90); // pad the rest of the replaced instruction with NOPs

    Ok(Injection::new(z_write_at, patch))
}

pub struct CreatureZoneBypassTweak;

impl TweakConfig for CreatureZoneBypassTweak {
    const CONFIG_ID: &'static str = "creature_zone_bypass_tweak";
}

impl Tweak for CreatureZoneBypassTweak {
    fn new(builder: &mut super::TweakBuilder) -> anyhow::Result<Self>
    where
        Self: Sized,
    {
        builder.set_category(Some("Fun Stuff"));

        #[rustfmt::skip]
        let check_pattern = generate_aob_pattern![
            0x0F, 0x57, 0xD2,                   // XORPS XMM2,XMM2
            0x48, 0x8D, 0x55, 0x50,             // LEA   RDX,[RBP + 0x50]
            0x48, 0x8B, 0xCB,                   // MOV   RCX,RBX
            0xE8, _, _, _, _,                   // CALL  <registry search>
            0x84, 0xC0,                         // TEST  AL,AL
            0x0F, 0x84, _, _, _, _              // JZ    <fail>
        ];
        let check_matches = builder
            .region
            .scan_aob_all_matches_safe(&check_pattern)
            .context("Error scanning for the megalodon/kraken spawn location checks")?;
        anyhow::ensure!(
            check_matches.len() == 2 && check_matches[0] < check_matches[1],
            "found {} megalodon/kraken spawn location checks in the expected order, expected 2 (game update?)",
            check_matches.len()
        );

        // Up to (and including) the Y write, both handlers are byte-for-byte identical.
        // The following Z write differs (XMM11 before 1.15.28, XMM9 on 1.15.28), but we
        // replace that whole instruction anyway, so it is deliberately left out of the
        // pattern. On 1.15.28 the two writes are otherwise identical, hence the shared
        // pattern must match exactly twice and be ordered megalodon-first.
        #[rustfmt::skip]
        let position_pattern = generate_aob_pattern![
            0xF2, 0x0F, 0x11, 0x8D, 0x10, 0x01, 0x00, 0x00,       // MOVSD [RBP+0x110],XMM1       (X)
            0xF2, 0x0F, 0x10, 0x05, _, _, _, _,                   // MOVSD XMM0,[rip -> 0.0]
            0xF2, 0x0F, 0x11, 0x85, 0x18, 0x01, 0x00, 0x00        // MOVSD [RBP+0x118],XMM0       (Y, always 0.0 vanilla)
        ];
        const Z_WRITE_LEN: usize = 9; // the trailing 9-byte MOVSD writing [RBP+0x120]

        let position_matches = builder
            .region
            .scan_aob_all_matches_safe(&position_pattern)
            .context("Error scanning for the creature spawn position writes")?;
        anyhow::ensure!(
            position_matches.len() == 2 && position_matches[0] < position_matches[1],
            "found {} creature spawn position writes, expected 2 in megalodon/kraken order (game update?)",
            position_matches.len()
        );

        let names = ["Megalodon", "Kraken"];

        let mut injections = Vec::with_capacity(4);
        for i in 0..2 {
            let match_addr = check_matches[i];
            let check_at = match_addr + check_pattern.size - 8; // the TEST AL,AL
            let bytes_at_check = unsafe { std::slice::from_raw_parts(check_at as *const u8, 2) };
            anyhow::ensure!(
                bytes_at_check == [0x84, 0xC0],
                "{} spawn check isn't what was expected (game update?)",
                names[i]
            );
            // Always continue past the check, regardless of its result.
            injections.push(Injection::new(check_at, vec![0x90; 8]));

            let z_write_at = position_matches[i] + position_pattern.size;
            injections.push(make_position_injection(z_write_at, Z_WRITE_LEN)?);
        }

        builder
            .toggle("Megalodon/Kraken Spawn At You", ENABLED_DEFAULTS)
            .tooltip(
                "Megalodon and kraken normally only spawn near a small set of map tiles the\n\
                 game pre-tagged for them (which a lot of maps have few or none of nearby), and\n\
                 always at sea level regardless of your height. With this on, both always spawn\n\
                 at your exact position instead. Works together with the Spawn Megalodon /\n\
                 Spawn Kraken buttons. Experimental. Single-player only.",
            )
            .config_key("creature_zone_bypass")
            .injection(injections.remove(0), false)
            .injection(injections.remove(0), false)
            .injection(injections.remove(0), false)
            .injection(injections.remove(0), false)
            .build()?;

        Ok(Self)
    }
}
