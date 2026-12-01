//! The DSP's convolution, computed on the CPU. Ported from
//! trustno1-coder/VIctory-NVIDIA PR #77 (Omnicrash; commit eca45ac2fd,
//! merge be2e203c), with the scratch spectra kept in the stream instead of
//! on the stack of the title's thread that submits.
//!
//! The title hands over each impulse response already in the coprocessor's
//! layout. As read from the responses the retail title passes to
//! `XDspActivate` (every block checked against its neighbours, PR #77):
//! blocks of 2048 floats, each the unscaled 2048-point FFT of a 2048-sample
//! window of the response that starts one block (1024 samples) before that
//! block's own 1024 samples (window k covers samples (k-1)*1024 ..
//! (k+1)*1024, zeros before 0). The bins are interleaved re/im, 0 to 1023 in
//! natural order; bin 0's imaginary slot is 0 (the Nyquist bin is not kept).
//! A last block that starts with the word 0xFFFFACE1 holds the hardware's
//! schedule and is not response data.
//!
//! With windows like that, an input block zero-padded to 2048 samples and
//! multiplied with window k gives, in the second half of the inverse FFT,
//! that block's part of the output k blocks later: each output block is the
//! second half of IFFT(sum over k of X[t-k] * H[k]) / 2048. How the hardware
//! scales its result is not known; `dsp::gain` makes up for it.

const N: usize = 2048;
const B: usize = 1024;
const TRAILER: u32 = 0xFFFF_ACE1;

/// A complex radix-2 FFT of 2048 points (no crate for it in the lock file).
struct Fft {
    cos: Vec<f32>,
    sin: Vec<f32>,
    rev: Vec<u16>,
}

fn fft() -> &'static Fft {
    static FFT: std::sync::OnceLock<Fft> = std::sync::OnceLock::new();
    FFT.get_or_init(|| {
        let bits = N.trailing_zeros();
        let rev = (0..N)
            .map(|i| (i.reverse_bits() >> (usize::BITS - bits)) as u16)
            .collect();
        let (cos, sin) = (0..N / 2)
            .map(|k| {
                let a = -2.0 * std::f64::consts::PI * k as f64 / N as f64;
                (a.cos() as f32, a.sin() as f32)
            })
            .unzip();
        Fft { cos, sin, rev }
    })
}

impl Fft {
    /// In place on `N` points; `inverse` flips the sign of the exponent and
    /// does not scale.
    fn run(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        assert!(re.len() == N && im.len() == N);
        for i in 0..N {
            let j = self.rev[i] as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let sign = if inverse { -1.0 } else { 1.0 };
        let mut len = 2;
        while len <= N {
            let half = len / 2;
            let step = N / len;
            for start in (0..N).step_by(len) {
                for k in 0..half {
                    let (wr, wi) = (self.cos[k * step], sign * self.sin[k * step]);
                    let (a, b) = (start + k, start + k + half);
                    let (br, bi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                    re[b] = re[a] - br;
                    im[b] = im[a] - bi;
                    re[a] += br;
                    im[a] += bi;
                }
            }
            len *= 2;
        }
    }
}

/// One mono convolution stream's state.
pub(super) struct Convolver {
    /// The response's windows: `parts` blocks of 1024 bins, split re/im.
    h_re: Vec<f32>,
    h_im: Vec<f32>,
    parts: usize,
    /// The last `parts` input spectra, a ring; `head` is the newest.
    x_re: Vec<f32>,
    x_im: Vec<f32>,
    head: usize,
    /// Input blocks in a row that were silent: once the ring holds only
    /// silence, the output is silence without any arithmetic.
    quiet: usize,
    /// Scratch spectra of `N` points, here rather than 16 KiB of arrays on
    /// the stack of the title's thread that submits.
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Convolver {
    /// `None` when the response is not in the layout described above.
    pub(super) fn new(ir: &[f32]) -> Option<Self> {
        if ir.is_empty() || !ir.len().is_multiple_of(N) {
            return None;
        }
        let mut blocks = ir.len() / N;
        if ir[(blocks - 1) * N].to_bits() == TRAILER {
            blocks -= 1;
        }
        // Trailing windows of zeros add nothing.
        while blocks > 0 && ir[(blocks - 1) * N..blocks * N].iter().all(|&v| v == 0.0) {
            blocks -= 1;
        }
        let parts = blocks.max(1);
        let mut h_re = vec![0f32; parts * B];
        let mut h_im = vec![0f32; parts * B];
        for k in 0..blocks {
            let block = &ir[k * N..(k + 1) * N];
            for bin in 0..B {
                let (r, i) = (block[2 * bin], block[2 * bin + 1]);
                // A non-finite value is not response data; leave it out.
                h_re[k * B + bin] = if r.is_finite() { r } else { 0.0 };
                h_im[k * B + bin] = if i.is_finite() { i } else { 0.0 };
            }
        }
        Some(Self {
            h_re,
            h_im,
            parts,
            x_re: vec![0f32; parts * B],
            x_im: vec![0f32; parts * B],
            head: 0,
            quiet: usize::MAX,
            re: vec![0f32; N],
            im: vec![0f32; N],
        })
    }

    /// One block: 1024 input samples in, 1024 output samples out, times `gain`.
    pub(super) fn process(&mut self, input: &[f32], output: &mut [f32], gain: f32) {
        let silent = input.iter().all(|&v| v == 0.0 || !v.is_finite());
        self.quiet = if silent { self.quiet.saturating_add(1) } else { 0 };
        self.head = (self.head + 1) % self.parts;
        let slot = self.head * B;
        let (re, im) = (&mut self.re[..], &mut self.im[..]);
        if silent {
            self.x_re[slot..slot + B].fill(0.0);
            self.x_im[slot..slot + B].fill(0.0);
            if self.quiet >= self.parts {
                output.fill(0.0);
                return;
            }
        } else {
            re.fill(0.0);
            im.fill(0.0);
            for (r, &v) in re.iter_mut().zip(input.iter().take(B)) {
                *r = if v.is_finite() { v } else { 0.0 };
            }
            fft().run(re, im, false);
            self.x_re[slot..slot + B].copy_from_slice(&re[..B]);
            self.x_im[slot..slot + B].copy_from_slice(&im[..B]);
        }
        // The sum over k of X[t-k] * H[k].
        re.fill(0.0);
        im.fill(0.0);
        for k in 0..self.parts {
            let x = ((self.head + self.parts - k) % self.parts) * B;
            let h = k * B;
            let (xr, xi) = (&self.x_re[x..x + B], &self.x_im[x..x + B]);
            let (hr, hi) = (&self.h_re[h..h + B], &self.h_im[h..h + B]);
            for bin in 0..B {
                re[bin] += xr[bin] * hr[bin] - xi[bin] * hi[bin];
                im[bin] += xr[bin] * hi[bin] + xi[bin] * hr[bin];
            }
        }
        // The spectrum of a real signal: the upper half mirrors the lower
        // (the Nyquist bin, not kept, stays 0).
        for bin in 1..B {
            re[N - bin] = re[bin];
            im[N - bin] = -im[bin];
        }
        im[0] = 0.0;
        fft().run(re, im, true);
        let scale = gain / N as f32;
        for (o, &v) in output.iter_mut().zip(&re[B..]) {
            *o = v * scale;
        }
    }
}

/// Builds a response in the hardware layout from time-domain samples, as
/// the title's responses were found to be laid out (PR #77).
#[cfg(test)]
pub(super) fn layout(ir: &[f32]) -> Vec<f32> {
    // One window more than the response has blocks: its first half holds
    // the last block.
    let blocks = ir.len().div_ceil(B) + 1;
    let mut out = vec![0f32; (blocks + 1) * N];
    for k in 0..blocks {
        let mut re = vec![0f32; N];
        let mut im = vec![0f32; N];
        for (i, r) in re.iter_mut().enumerate() {
            let t = (k * B + i) as isize - B as isize;
            if t >= 0 && (t as usize) < ir.len() {
                *r = ir[t as usize];
            }
        }
        fft().run(&mut re, &mut im, false);
        for bin in 0..B {
            out[k * N + 2 * bin] = re[bin];
            out[k * N + 2 * bin + 1] = if bin == 0 { 0.0 } else { im[bin] };
        }
    }
    out[blocks * N] = f32::from_bits(TRAILER);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `input` convolved with `ir` directly, the first `len` samples.
    fn direct(input: &[f32], ir: &[f32], len: usize) -> Vec<f32> {
        (0..len)
            .map(|n| {
                (0..=n.min(input.len().saturating_sub(1)))
                    .filter(|&m| n - m < ir.len())
                    .map(|m| f64::from(input[m]) * f64::from(ir[n - m]))
                    .sum::<f64>() as f32
            })
            .collect()
    }

    /// A small pseudo-random sequence in [-0.5, 0.5).
    fn noise(len: usize, mut seed: u32) -> Vec<f32> {
        (0..len)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect()
    }

    fn run(c: &mut Convolver, input: &[f32]) -> Vec<f32> {
        let mut got = vec![0f32; input.len()];
        for (i, o) in input.chunks(B).zip(got.chunks_mut(B)) {
            c.process(i, o, 1.0);
        }
        got
    }

    #[test]
    fn the_fft_round_trips() {
        let mut re = noise(N, 7);
        let want = re.clone();
        let mut im = vec![0f32; N];
        fft().run(&mut re, &mut im, false);
        fft().run(&mut re, &mut im, true);
        for (g, w) in re.iter().zip(&want) {
            assert!((g / N as f32 - w).abs() < 1e-5);
        }
    }

    #[test]
    fn an_impulse_gives_the_response_back() {
        // A smooth response over three blocks: its windows carry next to
        // nothing at the Nyquist frequency, which the layout does not keep.
        let ir: Vec<f32> = (0..2500)
            .map(|i| 0.2 * (-(i as f32) / 600.0).exp() * (i as f32 * 0.03).sin())
            .collect();
        let mut c = Convolver::new(&layout(&ir)).unwrap();
        let mut input = vec![0f32; B * 4];
        input[5] = 1.0;
        let got = run(&mut c, &input);
        let want = direct(&input, &ir, input.len());
        for n in 0..input.len() {
            assert!((got[n] - want[n]).abs() < 1e-3, "sample {n}: {} vs {}", got[n], want[n]);
        }
    }

    #[test]
    fn matches_a_direct_convolution_across_blocks() {
        let ir: Vec<f32> = (0..2300)
            .map(|i| 0.01 * (-(i as f32) / 400.0).exp() * (i as f32 * 0.05).cos())
            .collect();
        let mut c = Convolver::new(&layout(&ir)).unwrap();
        // More blocks than the response has windows, so the ring wraps.
        let input = noise(B * 6, 1);
        let got = run(&mut c, &input);
        let want = direct(&input, &ir, input.len());
        for n in 0..input.len() {
            assert!((got[n] - want[n]).abs() < 1e-3, "sample {n}: {} vs {}", got[n], want[n]);
        }
    }

    #[test]
    fn a_short_delay_across_a_block_boundary() {
        // As PR #77's test: 0.5, two samples late (a flat spectrum).
        let mut c = Convolver::new(&layout(&[0.0, 0.0, 0.5])).unwrap();
        let input: Vec<f32> = (0..B * 2).map(|i| (i % 7) as f32 / 7.0).collect();
        let got = run(&mut c, &input);
        for n in 2..input.len() {
            let want = input[n - 2] * 0.5;
            assert!((got[n] - want).abs() < 1e-3, "sample {n}: {} vs {want}", got[n]);
        }
    }

    #[test]
    fn a_silent_ring_gives_silence() {
        let mut c = Convolver::new(&layout(&[1.0, 0.5])).unwrap();
        let mut out = vec![1f32; B];
        for _ in 0..4 {
            c.process(&[0.0; B], &mut out, 1.0);
        }
        assert!(out.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn other_layouts_are_refused() {
        assert!(Convolver::new(&[]).is_none());
        assert!(Convolver::new(&[0.0; N + 1]).is_none());
        // The schedule block alone: one window of nothing.
        let mut only = vec![0f32; N];
        only[0] = f32::from_bits(TRAILER);
        assert_eq!(Convolver::new(&only).unwrap().parts, 1);
    }
}
