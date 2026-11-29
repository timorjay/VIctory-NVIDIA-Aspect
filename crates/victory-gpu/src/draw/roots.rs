//! What a host list was last given of each root parameter, so that a draw
//! does not set again what the list already holds (`VICTORY_BIND_DIRTY`,
//! [`super::bind_dirty`]).
//!
//! `State::bind` set every root argument a draw's stages read at every draw:
//! the user data words, root views, one-view tables, the memory directory
//! and the heap's stride table, each through a call into the driver. Most of
//! them are the same from one draw to the next of a list (the same pipeline
//! drawn with other vertex buffers; indirect draws of one table and one set
//! of root views). DXVK keeps a dirty mask of descriptor sets and push
//! constants per bind point and sets only what changed
//! (`src/dxvk/dxvk_context.cpp`, `DxvkContextFlag::GpDirtyResources`,
//! `m_descriptorState`), and vkd3d-proton's `d3d12_command_list` keeps root
//! parameters dirty per bind point until the next draw
//! (`libs/vkd3d/command.c`, `dirty_flags`, `root_signature`).
//!
//! Why a value set again is the same command list state: in D3D12 root
//! arguments are command list state that stays from one draw to the next
//! until it is set again or the root signature changes (they become
//! undefined then); setting the same signature again keeps them. Here a
//! record is kept per root signature: any signature set on the list starts
//! a new one (`reset`), and so does a host root signature other than the
//! record's (the code that records passes of ours with root signatures of
//! their own clears `State::host_roots`, which sends the next bind through
//! `Set*RootSignature`). The root signatures of the translated pipelines
//! declare their tables `DESCRIPTORS_VOLATILE | DATA_VOLATILE` and their root
//! views `DATA_VOLATILE` (`crate::pipeline::host`): the card reads
//! descriptors and data when the list runs, so a table handle or a view
//! address left as it was reads what a handle set again would read. Our
//! indirect command signatures have no root arguments, so `ExecuteIndirect`
//! leaves the list's root arguments as they were. The one write of a root
//! argument outside `bind` under the same signature, the threads word of a
//! dispatch counted in threads, is forgotten here after it (`forget`); the
//! launch stage's three parameters (`crate::launch::record`) are not ones
//! `bind` sets.
//!
//! Pure: no host types, so its tests run anywhere.

/// The most root parameters a root signature has (64 words, one at least
/// each).
pub(crate) const PARAMS: usize = 64;

/// The root arguments set on a host list under one root signature, for one
/// of its two bind points (graphics or compute).
pub(crate) struct Roots {
    /// The host root signature they were set under (0: none yet).
    root: usize,
    /// A bit per root parameter: `views` holds what was set there.
    set: u64,
    /// A bit per root parameter: `words` holds what was set there.
    set_words: u64,
    /// Per root parameter: the GPU address of a root view, or the GPU
    /// handle of a table, as set last.
    views: [u64; PARAMS],
    /// The root constants set last: parameter, number of words, the words.
    /// (One parameter of user data a stage; kept from list to list, so no
    /// draw allocates.)
    words: Vec<(u32, u32, [u32; PARAMS])>,
}

impl Default for Roots {
    fn default() -> Self {
        Roots { root: 0, set: 0, set_words: 0, views: [0; PARAMS], words: Vec::new() }
    }
}

impl Roots {
    /// The root signature the record is for.
    pub(crate) fn root(&self) -> usize {
        self.root
    }

    /// `root` was set on the list (or the record is for another): nothing
    /// is known to be set.
    pub(crate) fn reset(&mut self, root: usize) {
        self.root = root;
        self.set = 0;
        self.set_words = 0;
        self.words.clear();
    }

    /// Whether root parameter `param` must be set to the view or table at
    /// `value` under `root`: false if it holds that already. Noted as set
    /// either way (the caller sets it when true).
    pub(crate) fn view(&mut self, root: usize, param: u32, value: u64) -> bool {
        if self.root != root {
            self.reset(root);
        }
        let Some(bit) = bit(param) else {
            return true;
        };
        let i = param as usize;
        if self.set & bit != 0 && self.views[i] == value {
            return false;
        }
        self.views[i] = value;
        self.set |= bit;
        true
    }

    /// Whether root parameter `param` must be set to the constants `values`
    /// under `root`: false if it holds those already. Noted as set either
    /// way.
    pub(crate) fn words(&mut self, root: usize, param: u32, values: &[u32]) -> bool {
        if self.root != root {
            self.reset(root);
        }
        let Some(bit) = bit(param) else {
            return true;
        };
        if values.len() > PARAMS {
            self.forget(param);
            return true;
        }
        let n = values.len() as u32;
        if let Some((_, len, held)) = self.words.iter_mut().find(|(p, ..)| *p == param) {
            if self.set_words & bit != 0 && *len == n && held[..values.len()] == *values {
                return false;
            }
            *len = n;
            held[..values.len()].copy_from_slice(values);
        } else {
            let mut held = [0; PARAMS];
            held[..values.len()].copy_from_slice(values);
            self.words.push((param, n, held));
        }
        self.set_words |= bit;
        true
    }

    /// Root parameter `param` was written by something else: what it holds
    /// is not known.
    pub(crate) fn forget(&mut self, param: u32) {
        if let Some(bit) = bit(param) {
            self.set &= !bit;
            self.set_words &= !bit;
        }
    }
}

fn bit(param: u32) -> Option<u64> {
    (param < PARAMS as u32).then(|| 1u64 << param)
}

#[cfg(test)]
mod tests {
    use super::Roots;

    #[test]
    fn a_view_set_again_is_not_set_twice() {
        let mut r = Roots::default();
        assert!(r.view(7, 2, 0x1000));
        assert!(!r.view(7, 2, 0x1000));
        assert!(r.view(7, 2, 0x2000));
        assert!(!r.view(7, 2, 0x2000));
        // Another parameter is another argument.
        assert!(r.view(7, 3, 0x2000));
    }

    #[test]
    fn another_root_signature_forgets_everything() {
        let mut r = Roots::default();
        assert!(r.view(7, 2, 0x1000));
        assert!(r.words(7, 0, &[1, 2, 3]));
        // The same values under another signature are set again.
        assert!(r.view(8, 2, 0x1000));
        assert!(r.words(8, 0, &[1, 2, 3]));
        // And a reset to the same one (the signature set again) as well.
        r.reset(8);
        assert!(r.view(8, 2, 0x1000));
        assert!(r.words(8, 0, &[1, 2, 3]));
        assert_eq!(r.root(), 8);
    }

    #[test]
    fn constants_are_compared_word_by_word() {
        let mut r = Roots::default();
        assert!(r.words(1, 0, &[1, 2, 3]));
        assert!(!r.words(1, 0, &[1, 2, 3]));
        assert!(r.words(1, 0, &[1, 2, 4]));
        assert!(!r.words(1, 0, &[1, 2, 4]));
        // Fewer words are another argument.
        assert!(r.words(1, 0, &[1, 2]));
        assert!(!r.words(1, 0, &[1, 2]));
        // Two parameters of user data are kept apart.
        assert!(r.words(1, 5, &[1, 2]));
        assert!(!r.words(1, 0, &[1, 2]));
        assert!(!r.words(1, 5, &[1, 2]));
        // An empty set of words: set once.
        assert!(r.words(1, 6, &[]));
        assert!(!r.words(1, 6, &[]));
    }

    #[test]
    fn a_forgotten_parameter_is_set_again() {
        let mut r = Roots::default();
        assert!(r.words(1, 0, &[9; 8]));
        r.forget(0);
        assert!(r.words(1, 0, &[9; 8]));
        assert!(!r.words(1, 0, &[9; 8]));
        assert!(r.view(1, 4, 5));
        r.forget(4);
        assert!(r.view(1, 4, 5));
        // A parameter past the record is always set.
        assert!(r.view(1, 64, 5));
        assert!(r.view(1, 64, 5));
        assert!(r.words(1, 99, &[1]));
        assert!(r.words(1, 99, &[1]));
    }

    #[test]
    fn a_view_and_constants_of_one_parameter_do_not_mix() {
        // (A parameter is a view or constants by its signature; this only
        // checks that one kind never stands for the other.)
        let mut r = Roots::default();
        assert!(r.words(1, 0, &[0]));
        assert!(r.view(1, 0, 0));
        assert!(!r.view(1, 0, 0));
        assert!(r.view(1, 1, 3));
        assert!(r.words(1, 1, &[3]));
        assert!(!r.words(1, 1, &[3]));
        r.forget(1);
        assert!(r.view(1, 1, 3));
        assert!(r.words(1, 1, &[3]));
    }

    #[test]
    fn more_words_than_a_signature_holds_are_always_set() {
        let mut r = Roots::default();
        let many = [0u32; 65];
        assert!(r.words(1, 0, &many));
        assert!(r.words(1, 0, &many));
    }

    #[test]
    fn the_words_kept_do_not_grow_past_the_parameters_used() {
        let mut r = Roots::default();
        for draw in 0..1000u32 {
            let _ = r.words(1, 0, &[draw]);
            let _ = r.words(1, 3, &[draw, draw]);
        }
        assert_eq!(r.words.len(), 2);
        r.reset(2);
        assert!(r.words.is_empty());
    }
}
