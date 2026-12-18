//! Hand-rolled FFT core for the CELT and Vorbis
//! IMDCTs (WebM audio slice 17), in-tree, no crates,
//! `no_std` + alloc.
//!
//! Why: slices 15-16 left both IMDCTs as direct
//! cosine sums (bit-exact, interleaved). Profiling
//! then still showed them dominating decode CPU
//! (CELT stereo 188 ms per audio second, Vorbis q5
//! stereo 135 ms/s on the slice-15 fixtures), and
//! Jeff's call for this slice was speed over
//! bit-exactness. An FFT IMDCT reorders the
//! summation, so sample values move by FFT rounding
//! (~1e-6 relative in f32) instead of matching the
//! direct form bit-for-bit; the host tests now check
//! tolerance/correlation against the direct form and
//! the libopus/libvorbis fixtures rather than PCM
//! hashes.
//!
//! What is here: a mixed-radix (2/3/5) complex FFT
//! with the + sign convention
//! `X[k] = sum_t x[t] * exp(+2 pi i k t / m)`, which
//! is what both IMDCT derivations below want, plus
//! the DCT-IV wrapper Vorbis needs. CELT block sizes
//! 120/240/480/960 need DFT sizes 240/480/960/1920
//! (= 2^a * 3 * 5, hence mixed radix, not just
//! radix-2); Vorbis block sizes are powers of two.
//! Sizes with a prime factor above 5 are not
//! supported here (`fft_smooth` says so) and the
//! callers keep their direct transforms for those
//! and for tiny sizes where the FFT overhead loses
//! (measured crossovers are stated at the call
//! sites).
//!
//! Twiddles are tabulated once per plan as
//! `tw[j] = exp(i pi j / (2m))` for j in 0..4m, a
//! quarter-step finer than the DFT roots so the
//! IMDCT pre/post rotations (half-step angles) are
//! table lookups too. Plans are cached by the
//! decoders; building one costs 4m sin/cos
//! evaluations and must not happen per block on a
//! hot path.

use alloc::vec::Vec;

/// Complex sample as (re, im).
pub type C32 = (f32, f32);

#[inline]
fn cmul(a: C32, b: C32) -> C32 {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

/// sin/cos in f64 by range reduction + Taylor (same
/// helper shape as the codec files; angles here are
/// in [0, 2 pi)).
fn sin_cos_f64(x: f64) -> (f64, f64) {
    const PI: f64 = core::f64::consts::PI;
    let mut r = x;
    let turns = (r / (2.0 * PI)) as i64;
    r -= turns as f64 * 2.0 * PI;
    if r > PI {
        r -= 2.0 * PI;
    } else if r < -PI {
        r += 2.0 * PI;
    }
    let r2 = r * r;
    let mut s = r;
    let mut term = r;
    for n in 1..12 {
        term *= -r2 / ((2 * n) * (2 * n + 1)) as f64;
        s += term;
    }
    let mut c = 1.0f64;
    let mut term = 1.0f64;
    for n in 1..12 {
        term *= -r2 / ((2 * n - 1) * (2 * n)) as f64;
        c += term;
    }
    (s, c)
}

/// True when `m` factors into 2s, 3s and 5s only,
/// i.e. this FFT can do it.
pub fn fft_smooth(mut m: usize) -> bool {
    if m == 0 {
        return false;
    }
    for p in [2usize, 3, 5] {
        while m % p == 0 {
            m /= p;
        }
    }
    m == 1
}

/// Cached twiddle table for one DFT size.
#[derive(Debug, Clone)]
pub struct FftPlan {
    m: usize,
    /// tw[j] = exp(i pi j / (2m)), j in 0..4m.
    tw: Vec<C32>,
}

impl FftPlan {
    pub fn new(m: usize) -> FftPlan {
        debug_assert!(fft_smooth(m));
        let mut tw = Vec::with_capacity(4 * m);
        for j in 0..4 * m {
            let (s, c) = sin_cos_f64(core::f64::consts::PI * j as f64 / (2.0 * m as f64));
            tw.push((c as f32, s as f32));
        }
        FftPlan { m, tw }
    }

    pub fn size(&self) -> usize {
        self.m
    }

    /// exp(i pi idx / (2m)); idx wraps modulo 4m.
    #[inline]
    pub fn twiddle(&self, idx: usize) -> C32 {
        self.tw[idx % (4 * self.m)]
    }
}

/// In-place DFT with the + sign convention:
/// `data[k] <- sum_t data[t] * exp(+2 pi i k t / m)`.
/// `data.len()` must be the plan size; `scratch`
/// must hold at least m samples and is overwritten.
/// `m` must be `fft_smooth`.
pub fn fft_plus(plan: &FftPlan, data: &mut [C32], scratch: &mut [C32]) {
    debug_assert_eq!(data.len(), plan.m);
    debug_assert!(scratch.len() >= plan.m);
    fft_rec(plan, data, 1, plan.m, scratch);
}

/// Recursive decimation-in-time step over the strided
/// view `data[t * stride]`, t in 0..n (n divides the
/// plan size). Sub-DFTs land back in the same strided
/// positions; the combine writes through `scratch`
/// (contiguous, first n entries) because output
/// positions alias sub-DFT positions other k0 values
/// still need. Children reuse the same scratch
/// before the parent combine runs, so one m-sized
/// scratch serves the whole recursion.
fn fft_rec(plan: &FftPlan, data: &mut [C32], stride: usize, n: usize, scratch: &mut [C32]) {
    if n <= 1 {
        return;
    }
    let r = if n % 2 == 0 {
        2
    } else if n % 3 == 0 {
        3
    } else if n % 5 == 0 {
        5
    } else {
        // Prime factor above 5: callers gate on
        // fft_smooth, so this is unreachable in
        // practice; do the direct DFT rather than
        // returning wrong values if it ever happens.
        // (4m/n is an integer only when n divides m,
        // which holds for every recursive call.)
        let step = 4 * plan.m / n;
        for k in 0..n {
            let mut acc: C32 = (0.0, 0.0);
            for t in 0..n {
                let w = plan.tw[(k * t * step) % (4 * plan.m)];
                let p = cmul(data[t * stride], w);
                acc.0 += p.0;
                acc.1 += p.1;
            }
            scratch[k] = acc;
        }
        for k in 0..n {
            data[k * stride] = scratch[k];
        }
        return;
    };
    let sub = n / r;
    for v in 0..r {
        fft_rec(plan, &mut data[v * stride..], stride * r, sub, scratch);
    }
    // Combine: X[q*sub + k0] =
    //   sum_v exp(2 pi i q v / r) * exp(2 pi i k0 v / n)
    //         * X_v[k0],
    // with X_v[k0] stored at position v + r*k0.
    // exp(2 pi i t / n) is tw[t * 4m / n].
    let step = 4 * plan.m / n;
    if r == 2 {
        for k0 in 0..sub {
            let a0 = data[2 * k0 * stride];
            let a1 = cmul(data[(2 * k0 + 1) * stride], plan.tw[k0 * step]);
            scratch[k0] = (a0.0 + a1.0, a0.1 + a1.1);
            scratch[k0 + sub] = (a0.0 - a1.0, a0.1 - a1.1);
        }
    } else {
        let root_step = 4 * plan.m / r;
        for k0 in 0..sub {
            let mut a = [(0.0f32, 0.0f32); 5];
            for v in 0..r {
                a[v] = cmul(data[(v + r * k0) * stride], plan.tw[k0 * v * step]);
            }
            for q in 0..r {
                let mut acc: C32 = (0.0, 0.0);
                for v in 0..r {
                    let p = cmul(a[v], plan.tw[(q * v * root_step) % (4 * plan.m)]);
                    acc.0 += p.0;
                    acc.1 += p.1;
                }
                scratch[q * sub + k0] = acc;
            }
        }
    }
    for k in 0..n {
        data[k * stride] = scratch[k];
    }
}

/// DCT-IV of size N = plan.size()/2:
/// `out[m] = sum_k x[k] * cos(pi/N * (m+0.5) * (k+0.5))`
/// for m in 0..N. Derivation: the cosine angle is
/// pi*m*k/N + pi*m/(2N) + pi*k/(2N) + pi/(4N), so
/// with pre-twiddle exp(i pi k/(2N)) on x (zero-padded
/// to the 2N DFT) and post-twiddle exp(i pi (2m+1)/(4N)),
/// the real part of the product is the DCT-IV.
/// `data`/`scratch` are caller-owned work buffers of
/// at least plan.size() samples, reused across calls.
pub fn dct4_via_fft(
    plan: &FftPlan,
    x: &[f32],
    data: &mut [C32],
    scratch: &mut [C32],
    out: &mut [f32],
) {
    let m = plan.m;
    let n = m / 2;
    debug_assert_eq!(x.len(), n);
    debug_assert!(out.len() >= n);
    for k in 0..n {
        // exp(i pi k / (2N)) = exp(i pi k / m) = tw[2k].
        let w = plan.tw[2 * k];
        data[k] = (x[k] * w.0, x[k] * w.1);
    }
    for d in data[n..m].iter_mut() {
        *d = (0.0, 0.0);
    }
    fft_plus(plan, &mut data[..m], scratch);
    for (mm, o) in out[..n].iter_mut().enumerate() {
        // exp(i pi (2m+1) / (4N)) = tw[2m+1].
        let w = plan.tw[2 * mm + 1];
        *o = data[mm].0 * w.0 - data[mm].1 * w.1;
    }
}
