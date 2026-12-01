//! `VICTORY_BLOCK_DRAIN=1` (off by default; also by `VICTORY_AB`): the idle
//! sweep's half of draining sparse texture blocks (`crate::pool::drain`
//! marks them and keeps new pieces out of them).
//!
//! Each sweep ([`super::let_go_idle`]) lets go of the host copies of
//! textures the title fills that lie in a marked block, by the idle sweep's
//! own tests: idle for `VICTORY_BLOCK_DRAIN_IDLE_MS` (5,000) and four
//! frames, held by no list not yet reset and no descriptor slot (only the
//! title texture holds the copy), never copied into by the host. The copy
//! is let go as the sweep lets one go: made again from title memory at its
//! next use, in a block that is not marked. Once a marked block's last
//! piece has rested it is empty, and it goes back as any empty block.

use std::sync::atomic::Ordering::Relaxed;

/// One pass over the textures in marked blocks, `all` being the table of
/// title textures, locked by the caller: lets go of the idle copies among
/// them. The bytes let go.
pub(crate) fn sweep(all: &std::collections::BTreeSet<usize>) -> u64 {
    // The idle sweep's frames.
    const IDLE_FRAMES: u64 = 4;
    if !crate::pool::drain::on() {
        return 0;
    }
    let owners = crate::pool::drain::owners();
    if owners.is_empty() {
        return 0;
    }
    let ms = crate::pool::drain::idle_ms();
    let (mut went, mut bytes) = (0u64, 0u64);
    for (texture, at) in owners {
        // Alive: a texture leaves the table before it is freed, under the
        // lock the caller holds.
        if !all.contains(&at) {
            continue;
        }
        // SAFETY: as in `let_go_idle`, under the same lock.
        let r = unsafe { &*(at as *const super::Resource) };
        // (Cheap tests first, without the texture's lock.)
        let used = r.host.used.load(Relaxed);
        if used == 0
            || !super::fills(&r.desc)
            || !crate::host::long_ago(used, ms, IDLE_FRAMES)
            || crate::texture::host_wrote(at)
        {
            continue;
        }
        let gone = {
            let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
            let idle = made.as_ref().is_some_and(|(host, _)| {
                // The copy in the marked block, not one made since.
                windows::core::Interface::as_raw(&host.texture) as usize == texture
                    && crate::host::long_ago(r.host.used.load(Relaxed), ms, IDLE_FRAMES)
                    && std::sync::Arc::strong_count(host) == 1
                    && crate::host::references(&host.texture) == 1
            });
            if idle {
                // As the idle sweep: under the lock the next use must not
                // find the staging state of the copy let go, and the looks
                // pass it by until a use makes its copy again.
                crate::texture::unstage(at as crate::object::This);
                r.host.wanted.store(u32::MAX, Relaxed);
                r.host.used.store(0, Relaxed);
                made.take()
            } else {
                None
            }
        };
        if let Some((host, _)) = gone {
            r.host.gone.store(true, Relaxed);
            super::KINDS[2].fetch_add(1, Relaxed);
            super::KINDS[3].fetch_add(host.bytes, Relaxed);
            went += 1;
            bytes += host.bytes;
            crate::host::retire(host);
        }
    }
    crate::pool::drain::DRAINED[3].fetch_add(went, Relaxed);
    crate::pool::drain::DRAINED[4].fetch_add(bytes, Relaxed);
    if went > 0 {
        crate::host::trail(|| {
            format!(
                "sweep: {went} host copies in drained texture blocks let go (VICTORY_BLOCK_DRAIN: idle {ms} ms, held by no list and no slot; {} KiB)",
                bytes >> 10
            )
        });
    }
    bytes
}
