//! Runtime-dispatched SIMD cosine distance kernels attached to USearch indexes
//! via `Index::change_metric`.
//!
//! `usearch` is built with `default-features = false` (without `numkong`,
//! whose 7.8.7 crate fails to compile under Windows MSVC 14.44). Without a
//! SIMD metric, USearch falls back to per-element branching software `f16`
//! unpacking, making 10k×384d F16 builds ~7.5× slower than F32. Installing
//! architecture-native AVX2 (x86/x86_64) and NEON (aarch64) metrics in-memory
//! eliminates that regression with zero extra dependencies, zero `Cargo.lock`
//! changes, and standard `.usearch` files.
use usearch::{Index, MetricKind};
#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon")
))]
use usearch::{ScalarKind, f16 as Uf16};

/// Attach the fastest supported cosine distance kernel for `index`'s scalar
/// kind. Call at most once on a freshly created or loaded `Index`.
pub(super) fn attach_cosine_metric(index: &mut Index) {
    if index.metric_kind() != MetricKind::Cos {
        return;
    }
    let dims = index.dimensions();
    if dims == 0 {
        return;
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    attach_x86(index, dims);
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    attach_aarch64(index, dims);
    #[cfg(not(any(
        target_arch = "x86",
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon")
    )))]
    let _ = (index, dims);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn attach_x86(index: &mut Index, dims: usize) {
    let avx2 = std::is_x86_feature_detected!("avx2");
    let fma = std::is_x86_feature_detected!("fma");
    let f16c = std::is_x86_feature_detected!("f16c");
    match index.scalar_kind() {
        ScalarKind::F16 if avx2 && fma && f16c => {
            index.change_metric::<Uf16>(Box::new(move |a, b| unsafe {
                cos_f16_avx2(a as *const u16, b as *const u16, dims)
            }));
        }
        ScalarKind::I8 if avx2 => {
            index.change_metric::<i8>(Box::new(move |a, b| unsafe { cos_i8_avx2(a, b, dims) }));
        }
        ScalarKind::F32 if avx2 && fma => {
            index.change_metric::<f32>(Box::new(move |a, b| unsafe { cos_f32_avx2(a, b, dims) }));
        }
        _ => {}
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
fn attach_aarch64(index: &mut Index, dims: usize) {
    match index.scalar_kind() {
        ScalarKind::F16 => {
            index.change_metric::<Uf16>(Box::new(move |a, b| unsafe {
                cos_f16_neon(a as *const u16, b as *const u16, dims)
            }));
        }
        ScalarKind::I8 => {
            index.change_metric::<i8>(Box::new(move |a, b| unsafe { cos_i8_neon(a, b, dims) }));
        }
        ScalarKind::F32 => {
            index.change_metric::<f32>(Box::new(move |a, b| unsafe { cos_f32_neon(a, b, dims) }));
        }
        _ => {}
    }
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon"),
    test
))]
#[inline(always)]
fn finalize_cos(ab: f32, a2: f32, b2: f32) -> f32 {
    if a2 == 0.0 && b2 == 0.0 {
        0.0
    } else if a2 == 0.0 || b2 == 0.0 {
        1.0
    } else {
        1.0 - ab / (a2.sqrt() * b2.sqrt())
    }
}

/// Exact IEEE-754 binary16 to f32 conversion for short tails (< 8 / < 4 elements).
#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon"),
    test
))]
#[inline]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);
    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out)
}

#[cfg(target_arch = "x86")]
use std::arch::x86::{__m256, __m256i};
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::{__m256, __m256i};

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn hsum256_ps(v: __m256) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let hi = _mm256_extractf128_ps(v, 1);
    let lo = _mm256_castps256_ps128(v);
    let sum128 = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(sum128);
    let sums = _mm_add_ps(sum128, shuf);
    let shuf2 = _mm_movehl_ps(shuf, sums);
    _mm_cvtss_f32(_mm_add_ss(sums, shuf2))
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn hsum256_epi32(v: __m256i) -> i64 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let mut lanes = [0i32; 8];
    unsafe { _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, v) };
    lanes.iter().map(|&x| i64::from(x)).sum()
}

/// AVX2 + FMA + F16C cosine distance on `dims` IEEE-754 binary16 values.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma,f16c")]
unsafe fn cos_f16_avx2(a: *const u16, b: *const u16, dims: usize) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let mut ab0 = _mm256_setzero_ps();
    let mut a20 = _mm256_setzero_ps();
    let mut b20 = _mm256_setzero_ps();
    let mut ab1 = _mm256_setzero_ps();
    let mut a21 = _mm256_setzero_ps();
    let mut b21 = _mm256_setzero_ps();

    let mut i = 0;
    while i + 16 <= dims {
        let va0 = _mm256_cvtph_ps(unsafe { _mm_loadu_si128(a.add(i) as *const __m128i) });
        let vb0 = _mm256_cvtph_ps(unsafe { _mm_loadu_si128(b.add(i) as *const __m128i) });
        let va1 = _mm256_cvtph_ps(unsafe { _mm_loadu_si128(a.add(i + 8) as *const __m128i) });
        let vb1 = _mm256_cvtph_ps(unsafe { _mm_loadu_si128(b.add(i + 8) as *const __m128i) });
        ab0 = _mm256_fmadd_ps(va0, vb0, ab0);
        a20 = _mm256_fmadd_ps(va0, va0, a20);
        b20 = _mm256_fmadd_ps(vb0, vb0, b20);
        ab1 = _mm256_fmadd_ps(va1, vb1, ab1);
        a21 = _mm256_fmadd_ps(va1, va1, a21);
        b21 = _mm256_fmadd_ps(vb1, vb1, b21);
        i += 16;
    }
    while i + 8 <= dims {
        let va = _mm256_cvtph_ps(unsafe { _mm_loadu_si128(a.add(i) as *const __m128i) });
        let vb = _mm256_cvtph_ps(unsafe { _mm_loadu_si128(b.add(i) as *const __m128i) });
        ab0 = _mm256_fmadd_ps(va, vb, ab0);
        a20 = _mm256_fmadd_ps(va, va, a20);
        b20 = _mm256_fmadd_ps(vb, vb, b20);
        i += 8;
    }
    let mut ab = unsafe { hsum256_ps(_mm256_add_ps(ab0, ab1)) };
    let mut a2 = unsafe { hsum256_ps(_mm256_add_ps(a20, a21)) };
    let mut b2 = unsafe { hsum256_ps(_mm256_add_ps(b20, b21)) };
    while i < dims {
        let x = f16_bits_to_f32(unsafe { *a.add(i) });
        let y = f16_bits_to_f32(unsafe { *b.add(i) });
        ab += x * y;
        a2 += x * x;
        b2 += y * y;
        i += 1;
    }
    finalize_cos(ab, a2, b2)
}

/// AVX2 integer cosine distance on `dims` signed `i8` values.
/// Each 16-element block accumulates `i16 * i16 -> i32` via `vpmaddwd`,
/// which cannot overflow for `dims <= 131_072` (MAX_DIMS is 8_192).
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn cos_i8_avx2(a: *const i8, b: *const i8, dims: usize) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let mut ab_v = _mm256_setzero_si256();
    let mut a2_v = _mm256_setzero_si256();
    let mut b2_v = _mm256_setzero_si256();

    let mut i = 0;
    while i + 16 <= dims {
        let va = _mm256_cvtepi8_epi16(unsafe { _mm_loadu_si128(a.add(i) as *const __m128i) });
        let vb = _mm256_cvtepi8_epi16(unsafe { _mm_loadu_si128(b.add(i) as *const __m128i) });
        ab_v = _mm256_add_epi32(ab_v, _mm256_madd_epi16(va, vb));
        a2_v = _mm256_add_epi32(a2_v, _mm256_madd_epi16(va, va));
        b2_v = _mm256_add_epi32(b2_v, _mm256_madd_epi16(vb, vb));
        i += 16;
    }
    let mut ab = unsafe { hsum256_epi32(ab_v) };
    let mut a2 = unsafe { hsum256_epi32(a2_v) };
    let mut b2 = unsafe { hsum256_epi32(b2_v) };
    while i < dims {
        let x = i64::from(unsafe { *a.add(i) });
        let y = i64::from(unsafe { *b.add(i) });
        ab += x * y;
        a2 += x * x;
        b2 += y * y;
        i += 1;
    }
    finalize_cos(ab as f32, a2 as f32, b2 as f32)
}

/// AVX2 + FMA cosine distance on `dims` `f32` values.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn cos_f32_avx2(a: *const f32, b: *const f32, dims: usize) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let mut ab0 = _mm256_setzero_ps();
    let mut a20 = _mm256_setzero_ps();
    let mut b20 = _mm256_setzero_ps();
    let mut ab1 = _mm256_setzero_ps();
    let mut a21 = _mm256_setzero_ps();
    let mut b21 = _mm256_setzero_ps();

    let mut i = 0;
    while i + 16 <= dims {
        let va0 = unsafe { _mm256_loadu_ps(a.add(i)) };
        let vb0 = unsafe { _mm256_loadu_ps(b.add(i)) };
        let va1 = unsafe { _mm256_loadu_ps(a.add(i + 8)) };
        let vb1 = unsafe { _mm256_loadu_ps(b.add(i + 8)) };
        ab0 = _mm256_fmadd_ps(va0, vb0, ab0);
        a20 = _mm256_fmadd_ps(va0, va0, a20);
        b20 = _mm256_fmadd_ps(vb0, vb0, b20);
        ab1 = _mm256_fmadd_ps(va1, vb1, ab1);
        a21 = _mm256_fmadd_ps(va1, va1, a21);
        b21 = _mm256_fmadd_ps(vb1, vb1, b21);
        i += 16;
    }
    while i + 8 <= dims {
        let va = unsafe { _mm256_loadu_ps(a.add(i)) };
        let vb = unsafe { _mm256_loadu_ps(b.add(i)) };
        ab0 = _mm256_fmadd_ps(va, vb, ab0);
        a20 = _mm256_fmadd_ps(va, va, a20);
        b20 = _mm256_fmadd_ps(vb, vb, b20);
        i += 8;
    }
    let mut ab = unsafe { hsum256_ps(_mm256_add_ps(ab0, ab1)) };
    let mut a2 = unsafe { hsum256_ps(_mm256_add_ps(a20, a21)) };
    let mut b2 = unsafe { hsum256_ps(_mm256_add_ps(b20, b21)) };
    while i < dims {
        let x = unsafe { *a.add(i) };
        let y = unsafe { *b.add(i) };
        ab += x * y;
        a2 += x * x;
        b2 += y * y;
        i += 1;
    }
    finalize_cos(ab, a2, b2)
}

/// Branchless IEEE-754 binary16 -> binary32 conversion for 4 lanes using only
/// baseline stable `aarch64` NEON intrinsics (no unstable `f16` target feature).
/// Matches `f16_bits_to_f32` bit-for-bit across all 65,536 `u16` inputs,
/// including signed zero, subnormals (`2^-14 + mant*2^-24 - 2^-14`), inf and NaN.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline(always)]
fn f16x4_to_f32x4_neon(bits: std::arch::aarch64::uint16x4_t) -> std::arch::aarch64::float32x4_t {
    use std::arch::aarch64::*;

    let h = vmovl_u16(bits);
    let sign = vshlq_u32(vandq_u32(h, vdupq_n_u32(0x8000)), vdupq_n_s32(16));
    let exp_mant = vandq_u32(h, vdupq_n_u32(0x7fff));
    let shifted = vshlq_u32(exp_mant, vdupq_n_s32(13));
    let norm = vaddq_u32(shifted, vdupq_n_u32(0x3800_0000));
    let sub_bias = vdupq_n_u32(0x3880_0000);
    let sub_f = vsubq_f32(
        vreinterpretq_f32_u32(vorrq_u32(shifted, sub_bias)),
        vdupq_n_f32(f32::from_bits(0x3880_0000)),
    );
    let is_sub = vcltq_u32(exp_mant, vdupq_n_u32(0x0400));
    let is_inf = vcgeq_u32(exp_mant, vdupq_n_u32(0x7c00));
    let mag = vbslq_u32(is_sub, vreinterpretq_u32_f32(sub_f), norm);
    let mag = vbslq_u32(is_inf, vorrq_u32(shifted, vdupq_n_u32(0x7f80_0000)), mag);
    vreinterpretq_f32_u32(vorrq_u32(sign, mag))
}

/// NEON cosine distance on `dims` IEEE-754 binary16 values.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
unsafe fn cos_f16_neon(a: *const u16, b: *const u16, dims: usize) -> f32 {
    use std::arch::aarch64::*;

    let mut ab0 = vdupq_n_f32(0.0);
    let mut a20 = vdupq_n_f32(0.0);
    let mut b20 = vdupq_n_f32(0.0);
    let mut ab1 = vdupq_n_f32(0.0);
    let mut a21 = vdupq_n_f32(0.0);
    let mut b21 = vdupq_n_f32(0.0);

    let mut i = 0;
    while i + 8 <= dims {
        let va0 = f16x4_to_f32x4_neon(unsafe { vld1_u16(a.add(i)) });
        let vb0 = f16x4_to_f32x4_neon(unsafe { vld1_u16(b.add(i)) });
        let va1 = f16x4_to_f32x4_neon(unsafe { vld1_u16(a.add(i + 4)) });
        let vb1 = f16x4_to_f32x4_neon(unsafe { vld1_u16(b.add(i + 4)) });
        ab0 = vfmaq_f32(ab0, va0, vb0);
        a20 = vfmaq_f32(a20, va0, va0);
        b20 = vfmaq_f32(b20, vb0, vb0);
        ab1 = vfmaq_f32(ab1, va1, vb1);
        a21 = vfmaq_f32(a21, va1, va1);
        b21 = vfmaq_f32(b21, vb1, vb1);
        i += 8;
    }
    while i + 4 <= dims {
        let va = f16x4_to_f32x4_neon(unsafe { vld1_u16(a.add(i)) });
        let vb = f16x4_to_f32x4_neon(unsafe { vld1_u16(b.add(i)) });
        ab0 = vfmaq_f32(ab0, va, vb);
        a20 = vfmaq_f32(a20, va, va);
        b20 = vfmaq_f32(b20, vb, vb);
        i += 4;
    }
    let mut ab = vaddvq_f32(vaddq_f32(ab0, ab1));
    let mut a2 = vaddvq_f32(vaddq_f32(a20, a21));
    let mut b2 = vaddvq_f32(vaddq_f32(b20, b21));
    while i < dims {
        let x = f16_bits_to_f32(unsafe { *a.add(i) });
        let y = f16_bits_to_f32(unsafe { *b.add(i) });
        ab += x * y;
        a2 += x * x;
        b2 += y * y;
        i += 1;
    }
    finalize_cos(ab, a2, b2)
}

/// NEON integer cosine distance on `dims` signed `i8` values.
/// Each 16-element block widens `i8 * i8 -> i16` via `vmull_s8` and accumulates
/// pairwise into `i32` via `vpadalq_s16`, which cannot overflow for `dims <= 131_072`.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
unsafe fn cos_i8_neon(a: *const i8, b: *const i8, dims: usize) -> f32 {
    use std::arch::aarch64::*;

    let mut ab_v = vdupq_n_s32(0);
    let mut a2_v = vdupq_n_s32(0);
    let mut b2_v = vdupq_n_s32(0);

    let mut i = 0;
    while i + 16 <= dims {
        let va = unsafe { vld1q_s8(a.add(i)) };
        let vb = unsafe { vld1q_s8(b.add(i)) };
        let va_lo = vget_low_s8(va);
        let va_hi = vget_high_s8(va);
        let vb_lo = vget_low_s8(vb);
        let vb_hi = vget_high_s8(vb);
        ab_v = vpadalq_s16(ab_v, vmull_s8(va_lo, vb_lo));
        ab_v = vpadalq_s16(ab_v, vmull_s8(va_hi, vb_hi));
        a2_v = vpadalq_s16(a2_v, vmull_s8(va_lo, va_lo));
        a2_v = vpadalq_s16(a2_v, vmull_s8(va_hi, va_hi));
        b2_v = vpadalq_s16(b2_v, vmull_s8(vb_lo, vb_lo));
        b2_v = vpadalq_s16(b2_v, vmull_s8(vb_hi, vb_hi));
        i += 16;
    }
    let mut ab = vaddlvq_s32(ab_v);
    let mut a2 = vaddlvq_s32(a2_v);
    let mut b2 = vaddlvq_s32(b2_v);
    while i < dims {
        let x = i64::from(unsafe { *a.add(i) });
        let y = i64::from(unsafe { *b.add(i) });
        ab += x * y;
        a2 += x * x;
        b2 += y * y;
        i += 1;
    }
    finalize_cos(ab as f32, a2 as f32, b2 as f32)
}

/// NEON cosine distance on `dims` `f32` values.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
unsafe fn cos_f32_neon(a: *const f32, b: *const f32, dims: usize) -> f32 {
    use std::arch::aarch64::*;

    let mut ab0 = vdupq_n_f32(0.0);
    let mut a20 = vdupq_n_f32(0.0);
    let mut b20 = vdupq_n_f32(0.0);
    let mut ab1 = vdupq_n_f32(0.0);
    let mut a21 = vdupq_n_f32(0.0);
    let mut b21 = vdupq_n_f32(0.0);

    let mut i = 0;
    while i + 8 <= dims {
        let va0 = unsafe { vld1q_f32(a.add(i)) };
        let vb0 = unsafe { vld1q_f32(b.add(i)) };
        let va1 = unsafe { vld1q_f32(a.add(i + 4)) };
        let vb1 = unsafe { vld1q_f32(b.add(i + 4)) };
        ab0 = vfmaq_f32(ab0, va0, vb0);
        a20 = vfmaq_f32(a20, va0, va0);
        b20 = vfmaq_f32(b20, vb0, vb0);
        ab1 = vfmaq_f32(ab1, va1, vb1);
        a21 = vfmaq_f32(a21, va1, va1);
        b21 = vfmaq_f32(b21, vb1, vb1);
        i += 8;
    }
    while i + 4 <= dims {
        let va = unsafe { vld1q_f32(a.add(i)) };
        let vb = unsafe { vld1q_f32(b.add(i)) };
        ab0 = vfmaq_f32(ab0, va, vb);
        a20 = vfmaq_f32(a20, va, va);
        b20 = vfmaq_f32(b20, vb, vb);
        i += 4;
    }
    let mut ab = vaddvq_f32(vaddq_f32(ab0, ab1));
    let mut a2 = vaddvq_f32(vaddq_f32(a20, a21));
    let mut b2 = vaddvq_f32(vaddq_f32(b20, b21));
    while i < dims {
        let x = unsafe { *a.add(i) };
        let y = unsafe { *b.add(i) };
        ab += x * y;
        a2 += x * x;
        b2 += y * y;
        i += 1;
    }
    finalize_cos(ab, a2, b2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar_cos_f32(a: &[f32], b: &[f32]) -> f32 {
        let (mut ab, mut a2, mut b2) = (0.0f64, 0.0f64, 0.0f64);
        for (&x, &y) in a.iter().zip(b) {
            ab += f64::from(x) * f64::from(y);
            a2 += f64::from(x) * f64::from(x);
            b2 += f64::from(y) * f64::from(y);
        }
        finalize_cos(ab as f32, a2 as f32, b2 as f32)
    }

    #[test]
    fn f16_bit_decoder_handles_normal_subnormal_and_zero() {
        assert_eq!(f16_bits_to_f32(0x0000), 0.0);
        assert_eq!(f16_bits_to_f32(0x8000), -0.0);
        assert_eq!(f16_bits_to_f32(0x3c00), 1.0);
        assert_eq!(f16_bits_to_f32(0xbc00), -1.0);
        assert_eq!(f16_bits_to_f32(0x3800), 0.5);
        // Smallest positive subnormal: 2^-24
        assert!((f16_bits_to_f32(0x0001) - 2.0f32.powi(-24)).abs() < 1e-12);
    }

    #[test]
    fn branchless_f16_unpack_matches_reference_across_all_65536_values() {
        // Mirrors `f16x4_to_f32x4_neon` lane arithmetic on every target architecture.
        for bits in 0u16..=u16::MAX {
            let h = u32::from(bits);
            let sign = (h & 0x8000) << 16;
            let exp_mant = h & 0x7fff;
            let shifted = exp_mant << 13;
            let norm = shifted.wrapping_add(0x3800_0000);
            let sub =
                (f32::from_bits(shifted | 0x3880_0000) - f32::from_bits(0x3880_0000)).to_bits();
            let mag = if exp_mant < 0x0400 {
                sub
            } else if exp_mant >= 0x7c00 {
                shifted | 0x7f80_0000
            } else {
                norm
            };
            let got = sign | mag;
            let want = f16_bits_to_f32(bits).to_bits();
            assert_eq!(got, want, "mismatch for f16 bits 0x{bits:04x}");
        }
    }

    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    #[test]
    fn neon_kernels_match_scalar_across_lengths_and_edge_cases() {
        for dims in [1, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 384, 1536] {
            let mut state = (dims as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut next = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 11) as f32 / (1u64 << 53) as f32 * 2.0 - 1.0
            };
            let a_f32: Vec<f32> = (0..dims).map(|_| next()).collect();
            let b_f32: Vec<f32> = (0..dims).map(|_| next()).collect();
            let got_f32 = unsafe { cos_f32_neon(a_f32.as_ptr(), b_f32.as_ptr(), dims) };
            let want_f32 = scalar_cos_f32(&a_f32, &b_f32);
            assert!(
                (got_f32 - want_f32).abs() < 1e-5,
                "neon f32 dims={dims}: {got_f32} vs {want_f32}"
            );

            let a_i8: Vec<i8> = a_f32.iter().map(|&x| (x * 127.0) as i8).collect();
            let b_i8: Vec<i8> = b_f32.iter().map(|&x| (x * 127.0) as i8).collect();
            let got_i8 = unsafe { cos_i8_neon(a_i8.as_ptr(), b_i8.as_ptr(), dims) };
            let a_f: Vec<f32> = a_i8.iter().map(|&x| f32::from(x)).collect();
            let b_f: Vec<f32> = b_i8.iter().map(|&x| f32::from(x)).collect();
            let want_i8 = scalar_cos_f32(&a_f, &b_f);
            assert!(
                (got_i8 - want_i8).abs() < 1e-5,
                "neon i8 dims={dims}: {got_i8} vs {want_i8}"
            );

            let a_u16: Vec<u16> = (0..dims)
                .map(|k| match k % 5 {
                    0 => 0x3c00,
                    1 => 0xb800,
                    2 => 0x3400,
                    3 => 0x0001,
                    _ => 0x0000,
                })
                .collect();
            let b_u16: Vec<u16> = (0..dims)
                .map(|k| match (k + 2) % 5 {
                    0 => 0x3c00,
                    1 => 0x3800,
                    2 => 0xb400,
                    3 => 0x0002,
                    _ => 0x3000,
                })
                .collect();
            let got_f16 = unsafe { cos_f16_neon(a_u16.as_ptr(), b_u16.as_ptr(), dims) };
            let a_hf: Vec<f32> = a_u16.iter().map(|&u| f16_bits_to_f32(u)).collect();
            let b_hf: Vec<f32> = b_u16.iter().map(|&u| f16_bits_to_f32(u)).collect();
            let want_f16 = scalar_cos_f32(&a_hf, &b_hf);
            assert!(
                (got_f16 - want_f16).abs() < 1e-5,
                "neon f16 dims={dims}: {got_f16} vs {want_f16}"
            );
        }
        let z = [0u16; 16];
        let one = [0x3c00u16; 16];
        assert_eq!(unsafe { cos_f16_neon(z.as_ptr(), z.as_ptr(), 16) }, 0.0);
        assert_eq!(unsafe { cos_f16_neon(z.as_ptr(), one.as_ptr(), 16) }, 1.0);
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_kernels_match_scalar_across_lengths_and_edge_cases() {
        let avx2 = std::is_x86_feature_detected!("avx2");
        let fma = std::is_x86_feature_detected!("fma");
        let f16c = std::is_x86_feature_detected!("f16c");
        for dims in [1, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 384, 1536] {
            let mut state = (dims as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut next = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 11) as f32 / (1u64 << 53) as f32 * 2.0 - 1.0
            };
            let a_f32: Vec<f32> = (0..dims).map(|_| next()).collect();
            let b_f32: Vec<f32> = (0..dims).map(|_| next()).collect();
            if avx2 && fma {
                let got = unsafe { cos_f32_avx2(a_f32.as_ptr(), b_f32.as_ptr(), dims) };
                let want = scalar_cos_f32(&a_f32, &b_f32);
                assert!(
                    (got - want).abs() < 1e-5,
                    "f32 dims={dims}: {got} vs {want}"
                );
            }
            if avx2 {
                let a_i8: Vec<i8> = a_f32.iter().map(|&x| (x * 127.0) as i8).collect();
                let b_i8: Vec<i8> = b_f32.iter().map(|&x| (x * 127.0) as i8).collect();
                let got = unsafe { cos_i8_avx2(a_i8.as_ptr(), b_i8.as_ptr(), dims) };
                let a_f: Vec<f32> = a_i8.iter().map(|&x| f32::from(x)).collect();
                let b_f: Vec<f32> = b_i8.iter().map(|&x| f32::from(x)).collect();
                let want = scalar_cos_f32(&a_f, &b_f);
                assert!((got - want).abs() < 1e-5, "i8 dims={dims}: {got} vs {want}");
            }
            if avx2 && fma && f16c {
                // Encode sample normal/subnormal f16 patterns directly.
                let a_u16: Vec<u16> = (0..dims)
                    .map(|k| match k % 5 {
                        0 => 0x3c00, // 1.0
                        1 => 0xb800, // -0.5
                        2 => 0x3400, // 0.25
                        3 => 0x0001, // subnormal
                        _ => 0x0000, // zero
                    })
                    .collect();
                let b_u16: Vec<u16> = (0..dims)
                    .map(|k| match (k + 2) % 5 {
                        0 => 0x3c00,
                        1 => 0x3800,
                        2 => 0xb400,
                        3 => 0x0002,
                        _ => 0x3000,
                    })
                    .collect();
                let got = unsafe { cos_f16_avx2(a_u16.as_ptr(), b_u16.as_ptr(), dims) };
                let a_f: Vec<f32> = a_u16.iter().map(|&u| f16_bits_to_f32(u)).collect();
                let b_f: Vec<f32> = b_u16.iter().map(|&u| f16_bits_to_f32(u)).collect();
                let want = scalar_cos_f32(&a_f, &b_f);
                assert!(
                    (got - want).abs() < 1e-5,
                    "f16 dims={dims}: {got} vs {want}"
                );
            }
        }
        // Zero vector edge cases match USearch's metric_cos_gt.
        if avx2 && fma && f16c {
            let z = [0u16; 16];
            let one = [0x3c00u16; 16];
            assert_eq!(unsafe { cos_f16_avx2(z.as_ptr(), z.as_ptr(), 16) }, 0.0);
            assert_eq!(unsafe { cos_f16_avx2(z.as_ptr(), one.as_ptr(), 16) }, 1.0);
        }
    }
}
