//! Eight f32 at a time. No fused multiply-add: every target rounds the same way, so results are identical.

pub trait Lane: Copy {
    fn splat(v: f32) -> Self;
    fn load(v: &[f32; 8]) -> Self;
    fn store(self, out: &mut [f32; 8]);
    fn add(self, o: Self) -> Self;
    fn mul(self, o: Self) -> Self;
}

#[derive(Clone, Copy)]
pub struct Plain([f32; 8]);

impl Lane for Plain {
    #[inline(always)]
    fn splat(v: f32) -> Self { Plain([v; 8]) }
    #[inline(always)]
    fn load(v: &[f32; 8]) -> Self { Plain(*v) }
    #[inline(always)]
    fn store(self, out: &mut [f32; 8]) { *out = self.0 }
    #[inline(always)]
    fn add(self, o: Self) -> Self { Plain(std::array::from_fn(|i| self.0[i] + o.0[i])) }
    #[inline(always)]
    fn mul(self, o: Self) -> Self { Plain(std::array::from_fn(|i| self.0[i] * o.0[i])) }
}

#[cfg(target_arch = "x86_64")]
pub mod avx {
    use std::arch::x86_64::*;

    /// Only built after `is_x86_feature_detected!("avx")`.
    #[derive(Clone, Copy)]
    pub struct Avx(__m256);

    // SAFETY: see above; loads and stores are unaligned and take whole arrays
    impl super::Lane for Avx {
        #[inline(always)]
        fn splat(v: f32) -> Self { unsafe { Avx(_mm256_set1_ps(v)) } }
        #[inline(always)]
        fn load(v: &[f32; 8]) -> Self { unsafe { Avx(_mm256_loadu_ps(v.as_ptr())) } }
        #[inline(always)]
        fn store(self, out: &mut [f32; 8]) { unsafe { _mm256_storeu_ps(out.as_mut_ptr(), self.0) } }
        #[inline(always)]
        fn add(self, o: Self) -> Self { unsafe { Avx(_mm256_add_ps(self.0, o.0)) } }
        #[inline(always)]
        fn mul(self, o: Self) -> Self { unsafe { Avx(_mm256_mul_ps(self.0, o.0)) } }
    }
}

#[cfg(target_arch = "wasm32")]
pub mod simd {
    use std::arch::wasm32::*;

    #[derive(Clone, Copy)]
    pub struct Simd(v128, v128);

    impl super::Lane for Simd {
        #[inline(always)]
        fn splat(v: f32) -> Self { Simd(f32x4_splat(v), f32x4_splat(v)) }
        #[inline(always)]
        fn load(v: &[f32; 8]) -> Self {
            // SAFETY: both halves lie inside the array
            unsafe { Simd(v128_load(v.as_ptr() as *const v128), v128_load(v.as_ptr().add(4) as *const v128)) }
        }
        #[inline(always)]
        fn store(self, out: &mut [f32; 8]) {
            // SAFETY: as in `load`
            unsafe {
                v128_store(out.as_mut_ptr() as *mut v128, self.0);
                v128_store(out.as_mut_ptr().add(4) as *mut v128, self.1);
            }
        }
        #[inline(always)]
        fn add(self, o: Self) -> Self { Simd(f32x4_add(self.0, o.0), f32x4_add(self.1, o.1)) }
        #[inline(always)]
        fn mul(self, o: Self) -> Self { Simd(f32x4_mul(self.0, o.0), f32x4_mul(self.1, o.1)) }
    }
}
