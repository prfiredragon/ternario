#![no_std]
//! `ternario-core`: Codificaciones y aritmética ternaria balanceada `{-1, 0, +1}`
//! diseñadas en `#![no_std]` para ejecutarse tanto en User-Space (benchmarks SIMD/BMI2)
//! como dentro del Kernel de Linux (`ternram.ko`).

#[cfg(feature = "alloc")]
extern crate alloc;

<<<<<<< HEAD
#[cfg(test)]
=======
#[cfg(feature = "std")]
extern crate std;

#[cfg(all(test, not(feature = "std")))]
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
extern crate std;

#[cfg(feature = "alloc")]
use alloc::vec::Vec;

// ============================================================================
<<<<<<< HEAD
=======
// Detección dinámica de instrucciones CPU (runtime con `std`, compile-time en `no_std`)
// ============================================================================

#[inline(always)]
pub fn has_avx2() -> bool {
    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    {
        std::is_x86_feature_detected!("avx2")
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "std")))]
    {
        cfg!(target_feature = "avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[inline(always)]
pub fn has_bmi2() -> bool {
    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    {
        std::is_x86_feature_detected!("bmi2")
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "std")))]
    {
        cfg!(target_feature = "bmi2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[inline(always)]
pub fn has_popcnt() -> bool {
    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    {
        std::is_x86_feature_detected!("popcnt")
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "std")))]
    {
        cfg!(target_feature = "popcnt")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[inline(always)]
pub fn has_fma() -> bool {
    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    {
        std::is_x86_feature_detected!("fma")
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "std")))]
    {
        cfg!(target_feature = "fma")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

// ============================================================================
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
// Tablas constantes en tiempo de compilación para Packed5Trit (5 trits / byte)
// ============================================================================

/// Decodifica un byte `0..243` en sus 5 trits `{-1, 0, +1}`.
pub const DECODE_5TRIT: [[i8; 5]; 256] = {
    let mut table = [[0i8; 5]; 256];
    let mut b = 0usize;
    while b < 243 {
        let mut rem = b;
        let mut k = 0;
        while k < 5 {
            table[b][k] = (rem % 3) as i8 - 1;
            rem /= 3;
            k += 1;
        }
        b += 1;
    }
    table
};

/// Suma precalculada de los 5 trits contenidos en un byte `0..243` (256 bytes en L1d).
pub const SUM_5TRIT: [i8; 256] = {
    let mut table = [0i8; 256];
    let mut b = 0usize;
    while b < 243 {
        let t = DECODE_5TRIT[b];
        table[b] = t[0] + t[1] + t[2] + t[3] + t[4];
        b += 1;
    }
    table
};

/// Planos `(pos_mask, neg_mask)` de 5 bits por cada byte `0..243` (512 bytes en L1d).
pub const BITPLANE_5TRIT: [[u8; 2]; 256] = {
    let mut table = [[0u8; 2]; 256];
    let mut b = 0usize;
    while b < 243 {
        let t = DECODE_5TRIT[b];
        let mut pos = 0u8;
        let mut neg = 0u8;
        let mut k = 0;
        while k < 5 {
            if t[k] > 0 {
                pos |= 1 << k;
            } else if t[k] < 0 {
                neg |= 1 << k;
            }
            k += 1;
        }
        table[b] = [pos, neg];
        b += 1;
    }
    table
};

/// Codifica 5 trits `{-1, 0, +1}` en un solo byte `0..243`.
#[inline(always)]
pub const fn encode_5trits(t: [i8; 5]) -> u8 {
    let u0 = (t[0] + 1) as u8;
    let u1 = (t[1] + 1) as u8;
    let u2 = (t[2] + 1) as u8;
    let u3 = (t[3] + 1) as u8;
    let u4 = (t[4] + 1) as u8;
    u0 + 3 * u1 + 9 * u2 + 27 * u3 + 81 * u4
}

// ============================================================================
// Lógica booleana algebraica para el esquema 3-bit -> 2-trit
// ============================================================================
//
// Tabla de verdad elegida para decodificar 32 pares (64 trits) en 5 operaciones bitwise:
//   c2 c1 c0 | (t0, t1)
//   ---------+----------
//    0  0  0 | ( 0,  0)
//    0  0  1 | ( 0, +1)
//    0  1  0 | ( 0, -1)
//    0  1  1 | (+1,  0)   <-- En modo Lossless también representa (+1, +1) con 1 bit extra
//    1  0  0 | (-1,  0)
//    1  0  1 | (-1, +1)
//    1  1  0 | (-1, -1)
//    1  1  1 | (+1, -1)

/// Codifica un par `(t0, t1)` en un código de 3 bits `0..=7` y devuelve `(code, is_escaped_pos_pos)`.
/// Si `(t0, t1) == (+1, +1)`, devuelve `(0b011, true)` (en modo restringido equivale a saturar a `(+1, 0)`).
#[inline(always)]
pub const fn encode_pair_3bit(t0: i8, t1: i8) -> (u8, bool) {
    match (t0, t1) {
        (0, 0) => (0b000, false),
        (0, 1) => (0b001, false),
        (0, -1) => (0b010, false),
        (1, 0) => (0b011, false),
        (1, 1) => (0b011, true),
        (-1, 0) => (0b100, false),
        (-1, 1) => (0b101, false),
        (-1, -1) => (0b110, false),
        (1, -1) => (0b111, false),
        _ => (0b000, false),
    }
}

/// Decodifica un código individual de 3 bits `0..=7` en su par `(t0, t1)`.
#[inline(always)]
pub const fn decode_pair_3bit_single(code: u8) -> (i8, i8) {
    const LUT: [(i8, i8); 8] = [
        (0, 0),
        (0, 1),
        (0, -1),
        (1, 0),
        (-1, 0),
        (-1, 1),
        (-1, -1),
        (1, -1),
    ];
    LUT[(code & 0b111) as usize]
}

/// Bloque de 32 pares = 64 trits almacenados exactamente en 12 bytes (`[u32; 3]` = 1.50 bits/trit).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pair3BitBlock64 {
    pub c0: u32,
    pub c1: u32,
    pub c2: u32,
}

impl Pair3BitBlock64 {
    /// Decodifica los 64 trits en 4 máscaras de 32 bits `(t0_pos, t0_neg, t1_pos, t1_neg)`
    /// usando únicamente 5 instrucciones lógicas de CPU (0 ramas, 0 tablas en memoria).
    #[inline(always)]
    pub const fn decode_bitplanes(self) -> (u32, u32, u32, u32) {
        let t0_pos = self.c1 & self.c0;
        let t0_neg = self.c2 & !t0_pos;
        let t1_pos = !self.c1 & self.c0;
        let t1_neg = self.c1 & (!self.c0 | self.c2);
        (t0_pos, t0_neg, t1_pos, t1_neg)
    }

    /// Máscara de los pares con código `011` (`(+1, 0)` o `(+1, +1)` en modo Lossless).
    #[inline(always)]
    pub const fn escape_candidates(self) -> u32 {
        !self.c2 & self.c1 & self.c0
    }
}

/// Bloque de 64 pares = 128 trits almacenados exactamente en 24 bytes (`[u64; 3]` = 1.50 bits/trit).
/// Aprovecha registros y `POPCNT`/`PEXT`/`PDEP` nativos de 64 bits en Zen 3 (2x rendimiento por ciclo).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pair3BitBlock128 {
    pub c0: u64,
    pub c1: u64,
    pub c2: u64,
}

impl Pair3BitBlock128 {
    /// Codifica 128 trits (64 pares) desde planos `(t0_pos, t0_neg, t1_pos, t1_neg)` en solo 4 ops bitwise.
    #[inline(always)]
    pub const fn encode_from_bitplanes(t0_pos: u64, t0_neg: u64, t1_pos: u64, t1_neg: u64) -> Self {
        Self {
            c0: t0_pos | t1_pos,
            c1: t0_pos | t1_neg,
            c2: t0_neg | (t0_pos & t1_neg),
        }
    }

    /// Decodifica los 128 trits en 4 máscaras de 64 bits `(t0_pos, t0_neg, t1_pos, t1_neg)`
    /// usando únicamente 5 instrucciones lógicas de CPU (0 ramas, 0 tablas en memoria).
    #[inline(always)]
    pub const fn decode_bitplanes(self) -> (u64, u64, u64, u64) {
        let t0_pos = self.c1 & self.c0;
        let t0_neg = self.c2 & !t0_pos;
        let t1_pos = !self.c1 & self.c0;
        let t1_neg = self.c1 & (!self.c0 | self.c2);
        (t0_pos, t0_neg, t1_pos, t1_neg)
    }

    /// Máscara de los pares con código `011` (`(+1, 0)` o `(+1, +1)` en modo Lossless).
    #[inline(always)]
    pub const fn escape_candidates(self) -> u64 {
        !self.c2 & self.c1 & self.c0
    }
}

/// Dispersión de bits 64-bit estilo BMI2 `PDEP` portable en `#![no_std]`.
#[inline(always)]
pub const fn pdep_u64_portable(mut src: u64, mut mask: u64) -> u64 {
    let mut res = 0u64;
    while mask != 0 {
        let lowest = mask & mask.wrapping_neg();
        if (src & 1) != 0 {
            res |= lowest;
        }
        src >>= 1;
        mask ^= lowest;
    }
    res
}

/// Extracción de bits 64-bit estilo BMI2 `PEXT` portable en `#![no_std]`.
#[inline(always)]
pub const fn pext_u64_portable(src: u64, mut mask: u64) -> u64 {
    let mut res = 0u64;
    let mut out_bit = 1u64;
    while mask != 0 {
        let lowest = mask & mask.wrapping_neg();
        if (src & lowest) != 0 {
            res |= out_bit;
        }
        out_bit <<= 1;
        mask ^= lowest;
    }
    res
}

/// `PDEP` 64-bit acelerado por hardware (`BMI2` en Zen 3 / x86_64).
#[inline(always)]
pub fn pdep_u64_fast(src: u64, mask: u64) -> u64 {
    #[cfg(all(target_arch = "x86_64", target_feature = "bmi2"))]
    unsafe {
        core::arch::x86_64::_pdep_u64(src, mask)
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "bmi2")))]
    {
        pdep_u64_portable(src, mask)
    }
}

/// `PEXT` 64-bit acelerado por hardware (`BMI2` en Zen 3 / x86_64).
#[inline(always)]
pub fn pext_u64_fast(src: u64, mask: u64) -> u64 {
    #[cfg(all(target_arch = "x86_64", target_feature = "bmi2"))]
    unsafe {
        core::arch::x86_64::_pext_u64(src, mask)
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "bmi2")))]
    {
        pext_u64_portable(src, mask)
    }
}

/// Extrae máscaras `(pos, neg)` de 64 trits `i8` usando AVX2 `_mm256_cmpgt_epi8` + `_mm256_movemask_epi8`.
<<<<<<< HEAD
#[cfg(all(feature = "alloc", target_arch = "x86_64", target_feature = "avx2"))]
#[inline(always)]
=======
#[cfg(all(feature = "alloc", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
unsafe fn extract_bitplane64_avx2(ptr: *const i8) -> (u64, u64) {
    use core::arch::x86_64::*;
    let zero = _mm256_setzero_si256();
    let v0 = _mm256_loadu_si256(ptr as *const __m256i);
    let v1 = _mm256_loadu_si256(ptr.add(32) as *const __m256i);

    let p0 = _mm256_movemask_epi8(_mm256_cmpgt_epi8(v0, zero)) as u32 as u64;
    let p1 = _mm256_movemask_epi8(_mm256_cmpgt_epi8(v1, zero)) as u32 as u64;
    let n0 = _mm256_movemask_epi8(_mm256_cmpgt_epi8(zero, v0)) as u32 as u64;
    let n1 = _mm256_movemask_epi8(_mm256_cmpgt_epi8(zero, v1)) as u32 as u64;

    (p0 | (p1 << 32), n0 | (n1 << 32))
}

// ============================================================================
// Interfaz común y estructuras en memoria (con feature `alloc`)
// ============================================================================

#[cfg(feature = "alloc")]
pub trait TernaryStorage {
    fn name(&self) -> &'static str;
    fn len_trits(&self) -> usize;
    fn ram_bytes(&self) -> usize;
    fn bits_per_trit(&self) -> f64 {
        (self.ram_bytes() as f64 * 8.0) / (self.len_trits() as f64)
    }
    fn get_trit(&self, idx: usize) -> i8;
    fn sum_all(&self) -> i64;
}

// ----------------------------------------------------------------------------
// 1. BinaryI8Buffer: 1 trit por byte (`i8`, 8.00 bits/trit) - Baseline Binario
// ----------------------------------------------------------------------------

#[cfg(feature = "alloc")]
pub struct BinaryI8Buffer {
    pub data: Vec<i8>,
}

#[cfg(feature = "alloc")]
impl BinaryI8Buffer {
    pub fn encode(src: &[i8]) -> Self {
        Self {
            data: src.to_vec(),
        }
    }

    pub fn encode_into(&mut self, src: &[i8]) {
        self.data.clear();
        self.data.extend_from_slice(src);
    }

    pub fn dot(&self, other: &Self) -> i64 {
        assert_eq!(self.data.len(), other.data.len());
        #[cfg(target_arch = "x86_64")]
        {
            if is_avx2_compile_or_runtime() {
                return unsafe { dot_i8_avx2(&self.data, &other.data) };
            }
        }
        self.data
            .iter()
            .zip(other.data.iter())
            .map(|(&a, &b)| (a * b) as i64)
            .sum()
    }
}

#[cfg(feature = "alloc")]
impl TernaryStorage for BinaryI8Buffer {
    fn name(&self) -> &'static str {
        "1. Binario Nativo (i8, 8.00 b/trit)"
    }

    fn len_trits(&self) -> usize {
        self.data.len()
    }

    fn ram_bytes(&self) -> usize {
        self.data.len() * core::mem::size_of::<i8>()
    }

    #[inline(always)]
    fn get_trit(&self, idx: usize) -> i8 {
        self.data[idx]
    }

    fn sum_all(&self) -> i64 {
        #[cfg(target_arch = "x86_64")]
        {
            if is_avx2_compile_or_runtime() {
                return unsafe { sum_i8_avx2(&self.data) };
            }
        }
        self.data.iter().map(|&x| x as i64).sum()
    }
}

#[cfg(all(feature = "alloc", target_arch = "x86_64"))]
#[inline(always)]
fn is_avx2_compile_or_runtime() -> bool {
<<<<<<< HEAD
    cfg!(target_feature = "avx2")
=======
    has_avx2()
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
}

#[cfg(all(feature = "alloc", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn sum_i8_avx2(slice: &[i8]) -> i64 {
    use core::arch::x86_64::*;
    let n = slice.len();
    let ptr = slice.as_ptr() as *const __m256i;
    let chunks = n / 32;
    let ones = _mm256_set1_epi8(1);
    let zero = _mm256_setzero_si256();
    let mut acc = _mm256_setzero_si256();

    let mut i = 0usize;
    while i + 4 <= chunks {
        let v0 = _mm256_add_epi8(_mm256_loadu_si256(ptr.add(i)), ones);
        let v1 = _mm256_add_epi8(_mm256_loadu_si256(ptr.add(i + 1)), ones);
        let v2 = _mm256_add_epi8(_mm256_loadu_si256(ptr.add(i + 2)), ones);
        let v3 = _mm256_add_epi8(_mm256_loadu_si256(ptr.add(i + 3)), ones);

        let s01 = _mm256_add_epi64(_mm256_sad_epu8(v0, zero), _mm256_sad_epu8(v1, zero));
        let s23 = _mm256_add_epi64(_mm256_sad_epu8(v2, zero), _mm256_sad_epu8(v3, zero));
        acc = _mm256_add_epi64(acc, _mm256_add_epi64(s01, s23));
        i += 4;
    }
    while i < chunks {
        let v = _mm256_add_epi8(_mm256_loadu_si256(ptr.add(i)), ones);
        acc = _mm256_add_epi64(acc, _mm256_sad_epu8(v, zero));
        i += 1;
    }

    let mut lanes = [0i64; 4];
    _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc);
    let biased_sum = lanes[0] + lanes[1] + lanes[2] + lanes[3];
    let processed = (chunks * 32) as i64;
    let mut total = biased_sum - processed;

    let mut tail = chunks * 32;
    while tail < n {
        total += *slice.get_unchecked(tail) as i64;
        tail += 1;
    }
    total
}

#[cfg(all(feature = "alloc", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn dot_i8_avx2(a: &[i8], b: &[i8]) -> i64 {
    use core::arch::x86_64::*;
    let n = a.len();
    let pa = a.as_ptr() as *const __m256i;
    let pb = b.as_ptr() as *const __m256i;
    let chunks = n / 32;
    let ones = _mm256_set1_epi8(1);
    let zero = _mm256_setzero_si256();
    let mut acc = _mm256_setzero_si256();

    let mut i = 0usize;
    while i + 2 <= chunks {
        // VPSIGNB calcula a[k] * b[k] exactamente cuando b[k] está en {-1, 0, +1}
        let p0 = _mm256_sign_epi8(_mm256_loadu_si256(pa.add(i)), _mm256_loadu_si256(pb.add(i)));
        let p1 = _mm256_sign_epi8(
            _mm256_loadu_si256(pa.add(i + 1)),
            _mm256_loadu_si256(pb.add(i + 1)),
        );
        let s0 = _mm256_sad_epu8(_mm256_add_epi8(p0, ones), zero);
        let s1 = _mm256_sad_epu8(_mm256_add_epi8(p1, ones), zero);
        acc = _mm256_add_epi64(acc, _mm256_add_epi64(s0, s1));
        i += 2;
    }
    while i < chunks {
        let p = _mm256_sign_epi8(_mm256_loadu_si256(pa.add(i)), _mm256_loadu_si256(pb.add(i)));
        acc = _mm256_add_epi64(acc, _mm256_sad_epu8(_mm256_add_epi8(p, ones), zero));
        i += 1;
    }

    let mut lanes = [0i64; 4];
    _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc);
    let biased_sum = lanes[0] + lanes[1] + lanes[2] + lanes[3];
    let processed = (chunks * 32) as i64;
    let mut total = biased_sum - processed;

    let mut tail = chunks * 32;
    while tail < n {
        total += (*a.get_unchecked(tail) * *b.get_unchecked(tail)) as i64;
        tail += 1;
    }
    total
}

// ----------------------------------------------------------------------------
// 2. Bitplane2BitBuffer: 2 bits por trit (`[u64; 2]` por 64 trits, 2.00 b/trit)
// ----------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct BitplaneBlock64 {
    pub pos: u64,
    pub neg: u64,
}

#[cfg(feature = "alloc")]
pub struct Bitplane2BitBuffer {
    pub blocks: Vec<BitplaneBlock64>,
    pub n_trits: usize,
}

#[cfg(feature = "alloc")]
impl Bitplane2BitBuffer {
    pub fn encode(src: &[i8]) -> Self {
        let mut out = Self {
            blocks: Vec::with_capacity(src.len().div_ceil(64)),
            n_trits: 0,
        };
        out.encode_into(src);
        out
    }

    pub fn encode_into(&mut self, src: &[i8]) {
        self.n_trits = src.len();
        let n_blocks = src.len().div_ceil(64);
        self.blocks.clear();
        self.blocks.reserve(n_blocks);

<<<<<<< HEAD
        let full_blocks = src.len() / 64;
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        {
            let ptr = src.as_ptr();
            for b in 0..full_blocks {
                let (pos, neg) = unsafe { extract_bitplane64_avx2(ptr.add(b * 64)) };
                self.blocks.push(BitplaneBlock64 { pos, neg });
            }
            let tail = &src[full_blocks * 64..];
            if !tail.is_empty() {
                let mut pos = 0u64;
                let mut neg = 0u64;
                for (bit, &v) in tail.iter().enumerate() {
                    let m = 1u64 << bit;
                    if v > 0 {
                        pos |= m;
                    } else if v < 0 {
                        neg |= m;
                    }
                }
                self.blocks.push(BitplaneBlock64 { pos, neg });
            }
            return;
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            let _ = full_blocks;
            for chunk in src.chunks(64) {
                let mut pos = 0u64;
                let mut neg = 0u64;
                for (bit, &v) in chunk.iter().enumerate() {
                    let m = 1u64 << bit;
                    if v > 0 {
                        pos |= m;
                    } else if v < 0 {
                        neg |= m;
                    }
                }
                self.blocks.push(BitplaneBlock64 { pos, neg });
            }
=======
        #[cfg(target_arch = "x86_64")]
        if has_avx2() {
            unsafe { encode_bitplane_avx2(src, &mut self.blocks) };
            return;
        }

        for chunk in src.chunks(64) {
            let mut pos = 0u64;
            let mut neg = 0u64;
            for (bit, &v) in chunk.iter().enumerate() {
                let m = 1u64 << bit;
                if v > 0 {
                    pos |= m;
                } else if v < 0 {
                    neg |= m;
                }
            }
            self.blocks.push(BitplaneBlock64 { pos, neg });
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
        }
    }

    pub fn dot(&self, other: &Self) -> i64 {
        assert_eq!(self.n_trits, other.n_trits);
<<<<<<< HEAD
        let mut acc0 = 0i64;
        let mut acc1 = 0i64;
        let mut i = 0usize;
        let n = self.blocks.len();
        while i + 2 <= n {
            let (a0, b0) = unsafe { (*self.blocks.get_unchecked(i), *other.blocks.get_unchecked(i)) };
            let (a1, b1) = unsafe {
                (
                    *self.blocks.get_unchecked(i + 1),
                    *other.blocks.get_unchecked(i + 1),
                )
            };
            let p0 = (a0.pos & b0.pos) | (a0.neg & b0.neg);
            let n0 = (a0.pos & b0.neg) | (a0.neg & b0.pos);
            let p1 = (a1.pos & b1.pos) | (a1.neg & b1.neg);
            let n1 = (a1.pos & b1.neg) | (a1.neg & b1.pos);
            acc0 += (p0.count_ones() as i64) - (n0.count_ones() as i64);
            acc1 += (p1.count_ones() as i64) - (n1.count_ones() as i64);
            i += 2;
        }
        while i < n {
            let (a, b) = (self.blocks[i], other.blocks[i]);
            let p = (a.pos & b.pos) | (a.neg & b.neg);
            let neg = (a.pos & b.neg) | (a.neg & b.pos);
            acc0 += (p.count_ones() as i64) - (neg.count_ones() as i64);
            i += 1;
        }
        acc0 + acc1
=======
        dot_bitplane_blocks(&self.blocks, &other.blocks)
    }
}

#[cfg(all(feature = "alloc", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn encode_bitplane_avx2(src: &[i8], blocks: &mut Vec<BitplaneBlock64>) {
    let full_blocks = src.len() / 64;
    let ptr = src.as_ptr();
    for b in 0..full_blocks {
        let (pos, neg) = extract_bitplane64_avx2(ptr.add(b * 64));
        blocks.push(BitplaneBlock64 { pos, neg });
    }
    let tail = &src[full_blocks * 64..];
    if !tail.is_empty() {
        let mut pos = 0u64;
        let mut neg = 0u64;
        for (bit, &v) in tail.iter().enumerate() {
            let m = 1u64 << bit;
            if v > 0 {
                pos |= m;
            } else if v < 0 {
                neg |= m;
            }
        }
        blocks.push(BitplaneBlock64 { pos, neg });
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    }
}

#[cfg(feature = "alloc")]
impl TernaryStorage for Bitplane2BitBuffer {
    fn name(&self) -> &'static str {
        "2. Ternario 2-bit Bitplane (2.00 b/trit)"
    }

    fn len_trits(&self) -> usize {
        self.n_trits
    }

    fn ram_bytes(&self) -> usize {
        self.blocks.len() * core::mem::size_of::<BitplaneBlock64>()
    }

    #[inline(always)]
    fn get_trit(&self, idx: usize) -> i8 {
        let blk = unsafe { *self.blocks.get_unchecked(idx >> 6) };
        let shift = idx & 63;
        let p = ((blk.pos >> shift) & 1) as i8;
        let n = ((blk.neg >> shift) & 1) as i8;
        p - n
    }

    fn sum_all(&self) -> i64 {
<<<<<<< HEAD
        let mut acc0 = 0i64;
        let mut acc1 = 0i64;
        let chunks = self.blocks.chunks_exact(2);
        let rem = chunks.remainder();
        for c in chunks {
            acc0 += (c[0].pos.count_ones() as i64) - (c[0].neg.count_ones() as i64);
            acc1 += (c[1].pos.count_ones() as i64) - (c[1].neg.count_ones() as i64);
        }
        for blk in rem {
            acc0 += (blk.pos.count_ones() as i64) - (blk.neg.count_ones() as i64);
        }
        acc0 + acc1
=======
        sum_bitplane_blocks(&self.blocks)
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    }
}

// ----------------------------------------------------------------------------
// 3. Pair3BitRestrictedBuffer: 3 bits -> 2 trits puro (1.50 bits/trit exactos)
//    Bloques de 128 trits (`Pair3BitBlock128` = `[u64; 3]` = 24 bytes) con
//    codificador algebraico AVX2+BMI2 y decodificación de 5 ops + POPCNT 64-bit.
// ----------------------------------------------------------------------------

#[cfg(feature = "alloc")]
pub struct Pair3BitRestrictedBuffer {
    pub blocks: Vec<Pair3BitBlock128>,
    pub n_trits: usize,
}

#[cfg(feature = "alloc")]
impl Pair3BitRestrictedBuffer {
    pub fn encode(src: &[i8]) -> Self {
        let mut out = Self {
            blocks: Vec::with_capacity(src.len().div_ceil(128)),
            n_trits: 0,
        };
        out.encode_into(src);
        out
    }

    pub fn encode_into(&mut self, src: &[i8]) {
        self.n_trits = src.len();
        let n_blocks = src.len().div_ceil(128);
        self.blocks.clear();
        self.blocks.reserve(n_blocks);

<<<<<<< HEAD
        let full_blocks = src.len() / 128;
        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        {
            const EVEN: u64 = 0x5555_5555_5555_5555;
            const ODD: u64 = 0xAAAA_AAAA_AAAA_AAAA;
            let ptr = src.as_ptr();
            for b in 0..full_blocks {
                let base = unsafe { ptr.add(b * 128) };
                let (pos_lo, neg_lo) = unsafe { extract_bitplane64_avx2(base) };
                let (pos_hi, neg_hi) = unsafe { extract_bitplane64_avx2(base.add(64)) };

                let t0_pos = pext_u64_fast(pos_lo, EVEN) | (pext_u64_fast(pos_hi, EVEN) << 32);
                let t1_pos = pext_u64_fast(pos_lo, ODD) | (pext_u64_fast(pos_hi, ODD) << 32);
                let t0_neg = pext_u64_fast(neg_lo, EVEN) | (pext_u64_fast(neg_hi, EVEN) << 32);
                let t1_neg = pext_u64_fast(neg_lo, ODD) | (pext_u64_fast(neg_hi, ODD) << 32);

                self.blocks
                    .push(Pair3BitBlock128::encode_from_bitplanes(t0_pos, t0_neg, t1_pos, t1_neg));
            }
            let tail = &src[full_blocks * 128..];
            if !tail.is_empty() {
                self.blocks.push(encode_pair3bit128_scalar(tail));
            }
            return;
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            let _ = full_blocks;
            for chunk in src.chunks(128) {
                self.blocks.push(encode_pair3bit128_scalar(chunk));
            }
=======
        #[cfg(target_arch = "x86_64")]
        if has_avx2() && has_bmi2() {
            unsafe { encode_pair3bit_restricted_avx2_bmi2(src, &mut self.blocks) };
            return;
        }

        for chunk in src.chunks(128) {
            self.blocks.push(encode_pair3bit128_scalar(chunk));
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
        }
    }

    pub fn dot(&self, other: &Self) -> i64 {
        assert_eq!(self.n_trits, other.n_trits);
<<<<<<< HEAD
        let mut acc0 = 0i64;
        let mut acc1 = 0i64;
        let n = self.blocks.len();
        let mut i = 0usize;
        while i + 2 <= n {
            let (a0, b0) = unsafe { (*self.blocks.get_unchecked(i), *other.blocks.get_unchecked(i)) };
            let (a1, b1) = unsafe {
                (
                    *self.blocks.get_unchecked(i + 1),
                    *other.blocks.get_unchecked(i + 1),
                )
            };

            let (a0p0, a0n0, a0p1, a0n1) = a0.decode_bitplanes();
            let (b0p0, b0n0, b0p1, b0n1) = b0.decode_bitplanes();
            let pos0 = ((a0p0 & b0p0) | (a0n0 & b0n0)).count_ones()
                + ((a0p1 & b0p1) | (a0n1 & b0n1)).count_ones();
            let neg0 = ((a0p0 & b0n0) | (a0n0 & b0p0)).count_ones()
                + ((a0p1 & b0n1) | (a0n1 & b0p1)).count_ones();
            acc0 += (pos0 as i64) - (neg0 as i64);

            let (a1p0, a1n0, a1p1, a1n1) = a1.decode_bitplanes();
            let (b1p0, b1n0, b1p1, b1n1) = b1.decode_bitplanes();
            let pos1 = ((a1p0 & b1p0) | (a1n0 & b1n0)).count_ones()
                + ((a1p1 & b1p1) | (a1n1 & b1n1)).count_ones();
            let neg1 = ((a1p0 & b1n0) | (a1n0 & b1p0)).count_ones()
                + ((a1p1 & b1n1) | (a1n1 & b1p1)).count_ones();
            acc1 += (pos1 as i64) - (neg1 as i64);

            i += 2;
        }
        while i < n {
            let (a, b) = (self.blocks[i], other.blocks[i]);
            let (ap0, an0, ap1, an1) = a.decode_bitplanes();
            let (bp0, bn0, bp1, bn1) = b.decode_bitplanes();
            let pos = ((ap0 & bp0) | (an0 & bn0)).count_ones()
                + ((ap1 & bp1) | (an1 & bn1)).count_ones();
            let neg = ((ap0 & bn0) | (an0 & bp0)).count_ones()
                + ((ap1 & bn1) | (an1 & bp1)).count_ones();
            acc0 += (pos as i64) - (neg as i64);
            i += 1;
        }
        acc0 + acc1
=======
        dot_pair3bit128_blocks(&self.blocks, &other.blocks)
    }
}

#[cfg(all(feature = "alloc", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,bmi2")]
unsafe fn encode_pair3bit_restricted_avx2_bmi2(src: &[i8], blocks: &mut Vec<Pair3BitBlock128>) {
    use core::arch::x86_64::_pext_u64;
    const EVEN: u64 = 0x5555_5555_5555_5555;
    const ODD: u64 = 0xAAAA_AAAA_AAAA_AAAA;
    let full_blocks = src.len() / 128;
    let ptr = src.as_ptr();
    for b in 0..full_blocks {
        let base = ptr.add(b * 128);
        let (pos_lo, neg_lo) = extract_bitplane64_avx2(base);
        let (pos_hi, neg_hi) = extract_bitplane64_avx2(base.add(64));

        let t0_pos = _pext_u64(pos_lo, EVEN) | (_pext_u64(pos_hi, EVEN) << 32);
        let t1_pos = _pext_u64(pos_lo, ODD) | (_pext_u64(pos_hi, ODD) << 32);
        let t0_neg = _pext_u64(neg_lo, EVEN) | (_pext_u64(neg_hi, EVEN) << 32);
        let t1_neg = _pext_u64(neg_lo, ODD) | (_pext_u64(neg_hi, ODD) << 32);

        blocks.push(Pair3BitBlock128::encode_from_bitplanes(
            t0_pos, t0_neg, t1_pos, t1_neg,
        ));
    }
    let tail = &src[full_blocks * 128..];
    if !tail.is_empty() {
        blocks.push(encode_pair3bit128_scalar(tail));
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    }
}

#[cfg(feature = "alloc")]
#[inline]
fn encode_pair3bit128_scalar(chunk: &[i8]) -> Pair3BitBlock128 {
    let mut c0 = 0u64;
    let mut c1 = 0u64;
    let mut c2 = 0u64;
    let pairs = chunk.len().div_ceil(2);
    for p in 0..pairs {
        let t0 = chunk[p * 2];
        let t1 = if p * 2 + 1 < chunk.len() {
            chunk[p * 2 + 1]
        } else {
            0
        };
        let (code, _) = encode_pair_3bit(t0, t1);
        c0 |= ((code & 1) as u64) << p;
        c1 |= (((code >> 1) & 1) as u64) << p;
        c2 |= (((code >> 2) & 1) as u64) << p;
    }
    Pair3BitBlock128 { c0, c1, c2 }
}

#[cfg(feature = "alloc")]
impl TernaryStorage for Pair3BitRestrictedBuffer {
    fn name(&self) -> &'static str {
        "3a. Tu idea 3-bit->2-trit Pura u64 (1.50 b/trit)"
    }

    fn len_trits(&self) -> usize {
        self.n_trits
    }

    fn ram_bytes(&self) -> usize {
        self.blocks.len() * core::mem::size_of::<Pair3BitBlock128>()
    }

    #[inline(always)]
    fn get_trit(&self, idx: usize) -> i8 {
        let blk = unsafe { *self.blocks.get_unchecked(idx >> 7) };
        let pair_in_blk = (idx >> 1) & 63;
        let code = (((blk.c0 >> pair_in_blk) & 1)
            | (((blk.c1 >> pair_in_blk) & 1) << 1)
            | (((blk.c2 >> pair_in_blk) & 1) << 2)) as u8;
        let (t0, t1) = decode_pair_3bit_single(code);
        if (idx & 1) == 0 {
            t0
        } else {
            t1
        }
    }

    fn sum_all(&self) -> i64 {
<<<<<<< HEAD
        let mut acc0 = 0i64;
        let mut acc1 = 0i64;
        let chunks = self.blocks.chunks_exact(2);
        let rem = chunks.remainder();
        for c in chunks {
            let (p0a, n0a, p1a, n1a) = c[0].decode_bitplanes();
            let (p0b, n0b, p1b, n1b) = c[1].decode_bitplanes();
            acc0 += (p0a.count_ones() + p1a.count_ones()) as i64
                - (n0a.count_ones() + n1a.count_ones()) as i64;
            acc1 += (p0b.count_ones() + p1b.count_ones()) as i64
                - (n0b.count_ones() + n1b.count_ones()) as i64;
        }
        for &blk in rem {
            let (t0_pos, t0_neg, t1_pos, t1_neg) = blk.decode_bitplanes();
            acc0 += (t0_pos.count_ones() + t1_pos.count_ones()) as i64
                - (t0_neg.count_ones() + t1_neg.count_ones()) as i64;
        }
        acc0 + acc1
=======
        sum_pair3bit128_blocks(&self.blocks)
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    }
}

// ----------------------------------------------------------------------------
// 4. Pair3BitLosslessBuffer: 3 bits -> 2 trits EXACTO (100% sin pérdida)
//    Bloques de 128 trits (`Pair3BitBlock128`) + bitstream de escape para el 9.º estado (+1, +1)
//    + índice de rango O(1) cada 4 bloques (512 trits) -> ~1.67 bits/trit totales.
// ----------------------------------------------------------------------------

#[cfg(feature = "alloc")]
pub struct Pair3BitLosslessBuffer {
    pub blocks: Vec<Pair3BitBlock128>,
    pub escape_words: Vec<u64>,
    /// Bit-offset acumulado en `escape_words` al inicio de cada superbloque de 4 bloques (512 trits).
    pub superblock_offsets: Vec<u32>,
    pub total_escape_bits: usize,
    pub n_trits: usize,
}

#[cfg(feature = "alloc")]
impl Pair3BitLosslessBuffer {
    pub fn encode(src: &[i8]) -> Self {
        let mut out = Self {
            blocks: Vec::new(),
            escape_words: Vec::new(),
            superblock_offsets: Vec::new(),
            total_escape_bits: 0,
            n_trits: 0,
        };
        out.encode_into(src);
        out
    }

    #[inline(always)]
    fn push_escape_bits(
        escape_words: &mut Vec<u64>,
        cur_word: &mut u64,
        bit_pos: &mut usize,
        bits: u64,
        count: u32,
    ) {
        if count == 0 {
            return;
        }
        let in_word = (*bit_pos & 63) as u32;
        *cur_word |= bits << in_word;
        *bit_pos += count as usize;
        if in_word + count >= 64 {
            escape_words.push(*cur_word);
            let spill = in_word + count - 64;
            *cur_word = if spill == 0 {
                0
            } else {
                bits >> (64 - in_word)
            };
        }
    }

    pub fn encode_into(&mut self, src: &[i8]) {
        self.n_trits = src.len();
        let n_blocks = src.len().div_ceil(128);
        self.blocks.clear();
        self.blocks.reserve(n_blocks);
        self.escape_words.clear();
        self.escape_words.reserve(src.len() / 256 + 4);
        self.superblock_offsets.clear();
        self.superblock_offsets.reserve(n_blocks.div_ceil(4));

        let mut esc_bit_pos = 0usize;
        let mut cur_esc_word = 0u64;
<<<<<<< HEAD
        let full_blocks = src.len() / 128;

        #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
        {
            const EVEN: u64 = 0x5555_5555_5555_5555;
            const ODD: u64 = 0xAAAA_AAAA_AAAA_AAAA;
            let ptr = src.as_ptr();
            for blk_idx in 0..full_blocks {
                if (blk_idx & 3) == 0 {
                    self.superblock_offsets.push(esc_bit_pos as u32);
                }
                let base = unsafe { ptr.add(blk_idx * 128) };
                let (pos_lo, neg_lo) = unsafe { extract_bitplane64_avx2(base) };
                let (pos_hi, neg_hi) = unsafe { extract_bitplane64_avx2(base.add(64)) };

                let t0_pos = pext_u64_fast(pos_lo, EVEN) | (pext_u64_fast(pos_hi, EVEN) << 32);
                let t1_pos = pext_u64_fast(pos_lo, ODD) | (pext_u64_fast(pos_hi, ODD) << 32);
                let t0_neg = pext_u64_fast(neg_lo, EVEN) | (pext_u64_fast(neg_hi, EVEN) << 32);
                let t1_neg = pext_u64_fast(neg_lo, ODD) | (pext_u64_fast(neg_hi, ODD) << 32);

                let blk = Pair3BitBlock128::encode_from_bitplanes(t0_pos, t0_neg, t1_pos, t1_neg);
                let cand = blk.escape_candidates();
                let escaped = t0_pos & t1_pos;
                let packed_esc = pext_u64_fast(escaped, cand);
                let cnt = cand.count_ones();
                Self::push_escape_bits(
                    &mut self.escape_words,
                    &mut cur_esc_word,
                    &mut esc_bit_pos,
                    packed_esc,
                    cnt,
                );
                self.blocks.push(blk);
            }

            let tail = &src[full_blocks * 128..];
            if !tail.is_empty() {
                if (full_blocks & 3) == 0 {
                    self.superblock_offsets.push(esc_bit_pos as u32);
                }
                let mut c0 = 0u64;
                let mut c1 = 0u64;
                let mut c2 = 0u64;
                let pairs = tail.len().div_ceil(2);
                for p in 0..pairs {
                    let t0 = tail[p * 2];
                    let t1 = if p * 2 + 1 < tail.len() {
                        tail[p * 2 + 1]
                    } else {
                        0
                    };
                    let (code, is_pos_pos) = encode_pair_3bit(t0, t1);
                    c0 |= ((code & 1) as u64) << p;
                    c1 |= (((code >> 1) & 1) as u64) << p;
                    c2 |= (((code >> 2) & 1) as u64) << p;
                    if code == 0b011 {
                        Self::push_escape_bits(
                            &mut self.escape_words,
                            &mut cur_esc_word,
                            &mut esc_bit_pos,
                            is_pos_pos as u64,
                            1,
                        );
                    }
                }
                self.blocks.push(Pair3BitBlock128 { c0, c1, c2 });
            }
        }

        #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
        {
            let _ = full_blocks;
=======

        #[cfg(target_arch = "x86_64")]
        let used_fast = if has_avx2() && has_bmi2() && has_popcnt() {
            unsafe {
                self.encode_into_avx2_bmi2(src, &mut cur_esc_word, &mut esc_bit_pos);
            }
            true
        } else {
            false
        };
        #[cfg(not(target_arch = "x86_64"))]
        let used_fast = false;

        if !used_fast {
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
            for (blk_idx, chunk) in src.chunks(128).enumerate() {
                if (blk_idx & 3) == 0 {
                    self.superblock_offsets.push(esc_bit_pos as u32);
                }
                let mut c0 = 0u64;
                let mut c1 = 0u64;
                let mut c2 = 0u64;
                let pairs = chunk.len().div_ceil(2);
                for p in 0..pairs {
                    let t0 = chunk[p * 2];
                    let t1 = if p * 2 + 1 < chunk.len() {
                        chunk[p * 2 + 1]
                    } else {
                        0
                    };
                    let (code, is_pos_pos) = encode_pair_3bit(t0, t1);
                    c0 |= ((code & 1) as u64) << p;
                    c1 |= (((code >> 1) & 1) as u64) << p;
                    c2 |= (((code >> 2) & 1) as u64) << p;
                    if code == 0b011 {
                        Self::push_escape_bits(
                            &mut self.escape_words,
                            &mut cur_esc_word,
                            &mut esc_bit_pos,
                            is_pos_pos as u64,
                            1,
                        );
                    }
                }
                self.blocks.push(Pair3BitBlock128 { c0, c1, c2 });
            }
        }

        if (esc_bit_pos & 63) != 0 || self.escape_words.is_empty() {
            self.escape_words.push(cur_esc_word);
        }
        // Palabra centinela extra para lecturas de 64 bits sin ramas en los bordes
        self.escape_words.push(0);
        self.total_escape_bits = esc_bit_pos;
    }

<<<<<<< HEAD
=======
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,bmi2,popcnt")]
    unsafe fn encode_into_avx2_bmi2(
        &mut self,
        src: &[i8],
        cur_esc_word: &mut u64,
        esc_bit_pos: &mut usize,
    ) {
        use core::arch::x86_64::_pext_u64;
        const EVEN: u64 = 0x5555_5555_5555_5555;
        const ODD: u64 = 0xAAAA_AAAA_AAAA_AAAA;
        let full_blocks = src.len() / 128;
        let ptr = src.as_ptr();
        for blk_idx in 0..full_blocks {
            if (blk_idx & 3) == 0 {
                self.superblock_offsets.push(*esc_bit_pos as u32);
            }
            let base = ptr.add(blk_idx * 128);
            let (pos_lo, neg_lo) = extract_bitplane64_avx2(base);
            let (pos_hi, neg_hi) = extract_bitplane64_avx2(base.add(64));

            let t0_pos = _pext_u64(pos_lo, EVEN) | (_pext_u64(pos_hi, EVEN) << 32);
            let t1_pos = _pext_u64(pos_lo, ODD) | (_pext_u64(pos_hi, ODD) << 32);
            let t0_neg = _pext_u64(neg_lo, EVEN) | (_pext_u64(neg_hi, EVEN) << 32);
            let t1_neg = _pext_u64(neg_lo, ODD) | (_pext_u64(neg_hi, ODD) << 32);

            let blk = Pair3BitBlock128::encode_from_bitplanes(t0_pos, t0_neg, t1_pos, t1_neg);
            let cand = blk.escape_candidates();
            let escaped = t0_pos & t1_pos;
            let packed_esc = _pext_u64(escaped, cand);
            let cnt = cand.count_ones();
            Self::push_escape_bits(
                &mut self.escape_words,
                cur_esc_word,
                esc_bit_pos,
                packed_esc,
                cnt,
            );
            self.blocks.push(blk);
        }

        let tail = &src[full_blocks * 128..];
        if !tail.is_empty() {
            if (full_blocks & 3) == 0 {
                self.superblock_offsets.push(*esc_bit_pos as u32);
            }
            let mut c0 = 0u64;
            let mut c1 = 0u64;
            let mut c2 = 0u64;
            let pairs = tail.len().div_ceil(2);
            for p in 0..pairs {
                let t0 = tail[p * 2];
                let t1 = if p * 2 + 1 < tail.len() {
                    tail[p * 2 + 1]
                } else {
                    0
                };
                let (code, is_pos_pos) = encode_pair_3bit(t0, t1);
                c0 |= ((code & 1) as u64) << p;
                c1 |= (((code >> 1) & 1) as u64) << p;
                c2 |= (((code >> 2) & 1) as u64) << p;
                if code == 0b011 {
                    Self::push_escape_bits(
                        &mut self.escape_words,
                        cur_esc_word,
                        esc_bit_pos,
                        is_pos_pos as u64,
                        1,
                    );
                }
            }
            self.blocks.push(Pair3BitBlock128 { c0, c1, c2 });
        }
    }

>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    /// Extrae `count` bits (`0..=64`) desde `escape_words` en la posición `bit_offset`.
    #[inline(always)]
    fn read_escape_bits(&self, bit_offset: usize, count: u32) -> u64 {
        if count == 0 {
            return 0;
        }
        let word_idx = bit_offset >> 6;
        let bit_in_word = (bit_offset & 63) as u32;
        let lo = unsafe { *self.escape_words.get_unchecked(word_idx) };
        let hi = unsafe { *self.escape_words.get_unchecked(word_idx + 1) };
        let combined = if bit_in_word == 0 {
            lo
        } else {
            (lo >> bit_in_word) | (hi << (64 - bit_in_word))
        };
        let mask = if count == 64 {
            u64::MAX
        } else {
            (1u64 << count) - 1
        };
        combined & mask
    }

    pub fn dot(&self, other: &Self) -> i64 {
        assert_eq!(self.n_trits, other.n_trits);
<<<<<<< HEAD
        let mut acc = 0i64;
        let mut esc_a = 0usize;
        let mut esc_b = 0usize;

        for (&a, &b) in self.blocks.iter().zip(other.blocks.iter()) {
            let (a0_pos, a0_neg, mut a1_pos, a1_neg) = a.decode_bitplanes();
            let cand_a = !a.c2 & a0_pos;
            let cnt_a = cand_a.count_ones();
            let bits_a = self.read_escape_bits(esc_a, cnt_a);
            esc_a += cnt_a as usize;
            a1_pos |= pdep_u64_fast(bits_a, cand_a);

            let (b0_pos, b0_neg, mut b1_pos, b1_neg) = b.decode_bitplanes();
            let cand_b = !b.c2 & b0_pos;
            let cnt_b = cand_b.count_ones();
            let bits_b = other.read_escape_bits(esc_b, cnt_b);
            esc_b += cnt_b as usize;
            b1_pos |= pdep_u64_fast(bits_b, cand_b);

            let p0 = (a0_pos & b0_pos) | (a0_neg & b0_neg);
            let n0 = (a0_pos & b0_neg) | (a0_neg & b0_pos);
            let p1 = (a1_pos & b1_pos) | (a1_neg & b1_neg);
            let n1 = (a1_pos & b1_neg) | (a1_neg & b1_pos);

            let pos_cnt = (p0.count_ones() + p1.count_ones()) as i64;
            let neg_cnt = (n0.count_ones() + n1.count_ones()) as i64;
            acc += pos_cnt - neg_cnt;
        }
        acc
=======
        self.dot_superblock_range(other, 0, self.superblock_offsets.len())
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    }
}

#[cfg(feature = "alloc")]
impl TernaryStorage for Pair3BitLosslessBuffer {
    fn name(&self) -> &'static str {
        "3b. Tu idea 3-bit->2-trit Exacta u64 (~1.67 b/trit)"
    }

    fn len_trits(&self) -> usize {
        self.n_trits
    }

    fn ram_bytes(&self) -> usize {
        self.blocks.len() * core::mem::size_of::<Pair3BitBlock128>()
            + self.escape_words.len() * core::mem::size_of::<u64>()
            + self.superblock_offsets.len() * core::mem::size_of::<u32>()
    }

    #[inline(always)]
    fn get_trit(&self, idx: usize) -> i8 {
        let blk_idx = idx >> 7;
        let blk = unsafe { *self.blocks.get_unchecked(blk_idx) };
        let pair_in_blk = (idx >> 1) & 63;
        let code = (((blk.c0 >> pair_in_blk) & 1)
            | (((blk.c1 >> pair_in_blk) & 1) << 1)
            | (((blk.c2 >> pair_in_blk) & 1) << 2)) as u8;

        if (idx & 1) == 0 {
            return decode_pair_3bit_single(code).0;
        }

        if code != 0b011 {
            return decode_pair_3bit_single(code).1;
        }

        let sb_base_blk = blk_idx & !3;
        let mut bit_pos = unsafe { *self.superblock_offsets.get_unchecked(blk_idx >> 2) } as usize;
        let mut b = sb_base_blk;
        while b < blk_idx {
            let prev = unsafe { *self.blocks.get_unchecked(b) };
            bit_pos += prev.escape_candidates().count_ones() as usize;
            b += 1;
        }
        let prior_mask = (1u64 << pair_in_blk) - 1;
        bit_pos += (blk.escape_candidates() & prior_mask).count_ones() as usize;
        let esc_word = unsafe { *self.escape_words.get_unchecked(bit_pos >> 6) };
        ((esc_word >> (bit_pos & 63)) & 1) as i8
    }

    fn sum_all(&self) -> i64 {
<<<<<<< HEAD
        let mut acc0 = 0i64;
        let mut acc1 = 0i64;
        let chunks = self.blocks.chunks_exact(2);
        let rem = chunks.remainder();
        for c in chunks {
            let (p0a, n0a, p1a, n1a) = c[0].decode_bitplanes();
            let (p0b, n0b, p1b, n1b) = c[1].decode_bitplanes();
            acc0 += (p0a.count_ones() + p1a.count_ones()) as i64
                - (n0a.count_ones() + n1a.count_ones()) as i64;
            acc1 += (p0b.count_ones() + p1b.count_ones()) as i64
                - (n0b.count_ones() + n1b.count_ones()) as i64;
        }
        for &blk in rem {
            let (t0_pos, t0_neg, t1_pos, t1_neg) = blk.decode_bitplanes();
            acc0 += (t0_pos.count_ones() + t1_pos.count_ones()) as i64
                - (t0_neg.count_ones() + t1_neg.count_ones()) as i64;
        }
        let mut extra_ones = 0i64;
        for &w in &self.escape_words {
            extra_ones += w.count_ones() as i64;
        }
        acc0 + acc1 + extra_ones
=======
        sum_pair3bit128_blocks(&self.blocks) + count_ones_u64_slice(&self.escape_words)
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    }
}

// ----------------------------------------------------------------------------
// 5. Packed5TritBuffer: 5 trits por byte (`3^5 = 243 <= 256`, 1.60 bits/trit)
// ----------------------------------------------------------------------------

#[cfg(feature = "alloc")]
pub struct Packed5TritBuffer {
    pub bytes: Vec<u8>,
    pub n_trits: usize,
}

#[cfg(feature = "alloc")]
impl Packed5TritBuffer {
    pub fn encode(src: &[i8]) -> Self {
        let mut out = Self {
            bytes: Vec::with_capacity(src.len().div_ceil(5)),
            n_trits: 0,
        };
        out.encode_into(src);
        out
    }

    pub fn encode_into(&mut self, src: &[i8]) {
        self.n_trits = src.len();
        let n_bytes = src.len().div_ceil(5);
        self.bytes.clear();
        self.bytes.reserve(n_bytes);

        let full_chunks = src.len() / 5;
        let ptr = src.as_ptr();
        for i in 0..full_chunks {
            let base = i * 5;
            let t = unsafe {
                [
                    *ptr.add(base),
                    *ptr.add(base + 1),
                    *ptr.add(base + 2),
                    *ptr.add(base + 3),
                    *ptr.add(base + 4),
                ]
            };
            self.bytes.push(encode_5trits(t));
        }

        let rem_start = full_chunks * 5;
        if rem_start < src.len() {
            let mut t = [0i8; 5];
            for (k, &v) in src[rem_start..].iter().enumerate() {
                t[k] = v;
            }
            self.bytes.push(encode_5trits(t));
        }
    }

    pub fn dot(&self, other: &Self) -> i64 {
        assert_eq!(self.n_trits, other.n_trits);
        let mut acc = 0i64;
        for (&ba, &bb) in self.bytes.iter().zip(other.bytes.iter()) {
            let [ap, an] = BITPLANE_5TRIT[ba as usize];
            let [bp, bn] = BITPLANE_5TRIT[bb as usize];
            let pos = (ap & bp) | (an & bn);
            let neg = (ap & bn) | (an & bp);
            acc += (pos.count_ones() as i64) - (neg.count_ones() as i64);
        }
        acc
    }
}

#[cfg(feature = "alloc")]
impl TernaryStorage for Packed5TritBuffer {
    fn name(&self) -> &'static str {
        "4. Packed Tryte 5-trit/byte (1.60 b/trit)"
    }

    fn len_trits(&self) -> usize {
        self.n_trits
    }

    fn ram_bytes(&self) -> usize {
        self.bytes.len()
    }

    #[inline(always)]
    fn get_trit(&self, idx: usize) -> i8 {
        let b = unsafe { *self.bytes.get_unchecked(idx / 5) };
        DECODE_5TRIT[b as usize][idx % 5]
    }

    fn sum_all(&self) -> i64 {
        let mut acc = 0i64;
        // Desenrollado por 4 para aprovechar las múltiples unidades Load de Zen 3 en L1d
        let chunks = self.bytes.chunks_exact(4);
        let rem = chunks.remainder();
        for c in chunks {
            let s = (SUM_5TRIT[c[0] as usize] as i32)
                + (SUM_5TRIT[c[1] as usize] as i32)
                + (SUM_5TRIT[c[2] as usize] as i32)
                + (SUM_5TRIT[c[3] as usize] as i32);
            acc += s as i64;
        }
        for &b in rem {
            acc += SUM_5TRIT[b as usize] as i64;
        }
        acc
    }
}

// ============================================================================
// Funciones por rango / slice (`#![no_std]`) para paralelismo multihilo Lock-Free
// ============================================================================

#[cfg(feature = "alloc")]
pub fn sum_i8_slice(slice: &[i8]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    {
        if is_avx2_compile_or_runtime() {
            return unsafe { sum_i8_avx2(slice) };
        }
    }
    slice.iter().map(|&x| x as i64).sum()
}

#[cfg(feature = "alloc")]
pub fn dot_i8_slices(a: &[i8], b: &[i8]) -> i64 {
    debug_assert_eq!(a.len(), b.len());
    #[cfg(target_arch = "x86_64")]
    {
        if is_avx2_compile_or_runtime() {
            return unsafe { dot_i8_avx2(a, b) };
        }
    }
    a.iter().zip(b.iter()).map(|(&x, &y)| (x * y) as i64).sum()
}

<<<<<<< HEAD
pub fn sum_bitplane_blocks(blocks: &[BitplaneBlock64]) -> i64 {
=======
pub fn count_ones_u64_slice(words: &[u64]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    if has_popcnt() {
        return unsafe { count_ones_u64_slice_popcnt(words) };
    }
    count_ones_u64_slice_scalar(words)
}

#[inline(always)]
fn count_ones_u64_slice_scalar(words: &[u64]) -> i64 {
    let mut s = 0i64;
    for &w in words {
        s += w.count_ones() as i64;
    }
    s
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "popcnt")]
unsafe fn count_ones_u64_slice_popcnt(words: &[u64]) -> i64 {
    count_ones_u64_slice_scalar(words)
}

pub fn sum_bitplane_blocks(blocks: &[BitplaneBlock64]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    if has_popcnt() {
        return unsafe { sum_bitplane_blocks_popcnt(blocks) };
    }
    sum_bitplane_blocks_impl(blocks)
}

#[inline(always)]
fn sum_bitplane_blocks_impl(blocks: &[BitplaneBlock64]) -> i64 {
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    let mut acc0 = 0i64;
    let mut acc1 = 0i64;
    let chunks = blocks.chunks_exact(2);
    let rem = chunks.remainder();
    for c in chunks {
        acc0 += (c[0].pos.count_ones() as i64) - (c[0].neg.count_ones() as i64);
        acc1 += (c[1].pos.count_ones() as i64) - (c[1].neg.count_ones() as i64);
    }
    for blk in rem {
        acc0 += (blk.pos.count_ones() as i64) - (blk.neg.count_ones() as i64);
    }
    acc0 + acc1
}

<<<<<<< HEAD
pub fn dot_bitplane_blocks(a: &[BitplaneBlock64], b: &[BitplaneBlock64]) -> i64 {
=======
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "popcnt")]
unsafe fn sum_bitplane_blocks_popcnt(blocks: &[BitplaneBlock64]) -> i64 {
    sum_bitplane_blocks_impl(blocks)
}

pub fn dot_bitplane_blocks(a: &[BitplaneBlock64], b: &[BitplaneBlock64]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    if has_popcnt() {
        return unsafe { dot_bitplane_blocks_popcnt(a, b) };
    }
    dot_bitplane_blocks_impl(a, b)
}

#[inline(always)]
fn dot_bitplane_blocks_impl(a: &[BitplaneBlock64], b: &[BitplaneBlock64]) -> i64 {
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    debug_assert_eq!(a.len(), b.len());
    let mut acc0 = 0i64;
    let mut acc1 = 0i64;
    let n = a.len();
    let mut i = 0usize;
    while i + 2 <= n {
        let (a0, b0) = unsafe { (*a.get_unchecked(i), *b.get_unchecked(i)) };
        let (a1, b1) = unsafe { (*a.get_unchecked(i + 1), *b.get_unchecked(i + 1)) };
        let p0 = (a0.pos & b0.pos) | (a0.neg & b0.neg);
        let n0 = (a0.pos & b0.neg) | (a0.neg & b0.pos);
        let p1 = (a1.pos & b1.pos) | (a1.neg & b1.neg);
        let n1 = (a1.pos & b1.neg) | (a1.neg & b1.pos);
        acc0 += (p0.count_ones() as i64) - (n0.count_ones() as i64);
        acc1 += (p1.count_ones() as i64) - (n1.count_ones() as i64);
        i += 2;
    }
    while i < n {
        let (ax, bx) = (a[i], b[i]);
        let p = (ax.pos & bx.pos) | (ax.neg & bx.neg);
        let neg = (ax.pos & bx.neg) | (ax.neg & bx.pos);
        acc0 += (p.count_ones() as i64) - (neg.count_ones() as i64);
        i += 1;
    }
    acc0 + acc1
}

<<<<<<< HEAD
pub fn sum_pair3bit128_blocks(blocks: &[Pair3BitBlock128]) -> i64 {
=======
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "popcnt")]
unsafe fn dot_bitplane_blocks_popcnt(a: &[BitplaneBlock64], b: &[BitplaneBlock64]) -> i64 {
    dot_bitplane_blocks_impl(a, b)
}

pub fn sum_pair3bit128_blocks(blocks: &[Pair3BitBlock128]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    if has_popcnt() {
        return unsafe { sum_pair3bit128_blocks_popcnt(blocks) };
    }
    sum_pair3bit128_blocks_impl(blocks)
}

#[inline(always)]
fn sum_pair3bit128_blocks_impl(blocks: &[Pair3BitBlock128]) -> i64 {
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    let mut acc0 = 0i64;
    let mut acc1 = 0i64;
    let chunks = blocks.chunks_exact(2);
    let rem = chunks.remainder();
    for c in chunks {
        let (p0a, n0a, p1a, n1a) = c[0].decode_bitplanes();
        let (p0b, n0b, p1b, n1b) = c[1].decode_bitplanes();
        acc0 += (p0a.count_ones() + p1a.count_ones()) as i64
            - (n0a.count_ones() + n1a.count_ones()) as i64;
        acc1 += (p0b.count_ones() + p1b.count_ones()) as i64
            - (n0b.count_ones() + n1b.count_ones()) as i64;
    }
    for &blk in rem {
        let (t0_pos, t0_neg, t1_pos, t1_neg) = blk.decode_bitplanes();
        acc0 += (t0_pos.count_ones() + t1_pos.count_ones()) as i64
            - (t0_neg.count_ones() + t1_neg.count_ones()) as i64;
    }
    acc0 + acc1
}

<<<<<<< HEAD
pub fn dot_pair3bit128_blocks(a: &[Pair3BitBlock128], b: &[Pair3BitBlock128]) -> i64 {
=======
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "popcnt")]
unsafe fn sum_pair3bit128_blocks_popcnt(blocks: &[Pair3BitBlock128]) -> i64 {
    sum_pair3bit128_blocks_impl(blocks)
}

pub fn dot_pair3bit128_blocks(a: &[Pair3BitBlock128], b: &[Pair3BitBlock128]) -> i64 {
    #[cfg(target_arch = "x86_64")]
    if has_popcnt() {
        return unsafe { dot_pair3bit128_blocks_popcnt(a, b) };
    }
    dot_pair3bit128_blocks_impl(a, b)
}

#[inline(always)]
fn dot_pair3bit128_blocks_impl(a: &[Pair3BitBlock128], b: &[Pair3BitBlock128]) -> i64 {
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    debug_assert_eq!(a.len(), b.len());
    let mut acc0 = 0i64;
    let mut acc1 = 0i64;
    let n = a.len();
    let mut i = 0usize;
    while i + 2 <= n {
        let (a0, b0) = unsafe { (*a.get_unchecked(i), *b.get_unchecked(i)) };
        let (a1, b1) = unsafe { (*a.get_unchecked(i + 1), *b.get_unchecked(i + 1)) };

        let (a0p0, a0n0, a0p1, a0n1) = a0.decode_bitplanes();
        let (b0p0, b0n0, b0p1, b0n1) = b0.decode_bitplanes();
        let pos0 = ((a0p0 & b0p0) | (a0n0 & b0n0)).count_ones()
            + ((a0p1 & b0p1) | (a0n1 & b0n1)).count_ones();
        let neg0 = ((a0p0 & b0n0) | (a0n0 & b0p0)).count_ones()
            + ((a0p1 & b0n1) | (a0n1 & b0p1)).count_ones();
        acc0 += (pos0 as i64) - (neg0 as i64);

        let (a1p0, a1n0, a1p1, a1n1) = a1.decode_bitplanes();
        let (b1p0, b1n0, b1p1, b1n1) = b1.decode_bitplanes();
        let pos1 = ((a1p0 & b1p0) | (a1n0 & b1n0)).count_ones()
            + ((a1p1 & b1p1) | (a1n1 & b1n1)).count_ones();
        let neg1 = ((a1p0 & b1n0) | (a1n0 & b1p0)).count_ones()
            + ((a1p1 & b1n1) | (a1n1 & b1p1)).count_ones();
        acc1 += (pos1 as i64) - (neg1 as i64);
        i += 2;
    }
    while i < n {
        let (ax, bx) = (a[i], b[i]);
        let (ap0, an0, ap1, an1) = ax.decode_bitplanes();
        let (bp0, bn0, bp1, bn1) = bx.decode_bitplanes();
        let pos = ((ap0 & bp0) | (an0 & bn0)).count_ones()
            + ((ap1 & bp1) | (an1 & bn1)).count_ones();
        let neg = ((ap0 & bn0) | (an0 & bp0)).count_ones()
            + ((ap1 & bn1) | (an1 & bp1)).count_ones();
        acc0 += (pos as i64) - (neg as i64);
        i += 1;
    }
    acc0 + acc1
}

<<<<<<< HEAD
#[cfg(feature = "alloc")]
impl Pair3BitLosslessBuffer {
    /// Producto punto sobre un rango de superbloques `[sb_start..sb_end)` con salto `O(1)`
    /// al offset de escape de cada hilo (cero sincronización).
    pub fn dot_superblock_range(&self, other: &Self, sb_start: usize, sb_end: usize) -> i64 {
=======
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "popcnt")]
unsafe fn dot_pair3bit128_blocks_popcnt(a: &[Pair3BitBlock128], b: &[Pair3BitBlock128]) -> i64 {
    dot_pair3bit128_blocks_impl(a, b)
}

#[cfg(feature = "alloc")]
impl Pair3BitLosslessBuffer {
    /// Producto punto sobre un rango de superbloques `[sb_start..sb_end)` con salto `O(1)`
    /// al offset de escape de cada hilo (cero sincronización) y despacho dinámico `BMI2+POPCNT`.
    pub fn dot_superblock_range(&self, other: &Self, sb_start: usize, sb_end: usize) -> i64 {
        #[cfg(target_arch = "x86_64")]
        if has_bmi2() && has_popcnt() {
            return unsafe { self.dot_superblock_range_bmi2(other, sb_start, sb_end) };
        }
        self.dot_superblock_range_portable(other, sb_start, sb_end)
    }

    fn dot_superblock_range_portable(&self, other: &Self, sb_start: usize, sb_end: usize) -> i64 {
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
        let blk_start = sb_start * 4;
        let blk_end = (sb_end * 4).min(self.blocks.len());
        if blk_start >= blk_end {
            return 0;
        }
        let mut esc_a = self.superblock_offsets[sb_start] as usize;
        let mut esc_b = other.superblock_offsets[sb_start] as usize;
        let mut acc = 0i64;

        for blk_idx in blk_start..blk_end {
            let a = unsafe { *self.blocks.get_unchecked(blk_idx) };
            let b = unsafe { *other.blocks.get_unchecked(blk_idx) };

            let (a0_pos, a0_neg, mut a1_pos, a1_neg) = a.decode_bitplanes();
            let cand_a = !a.c2 & a0_pos;
            let cnt_a = cand_a.count_ones();
            let bits_a = self.read_escape_bits(esc_a, cnt_a);
            esc_a += cnt_a as usize;
<<<<<<< HEAD
            a1_pos |= pdep_u64_fast(bits_a, cand_a);
=======
            a1_pos |= pdep_u64_portable(bits_a, cand_a);
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897

            let (b0_pos, b0_neg, mut b1_pos, b1_neg) = b.decode_bitplanes();
            let cand_b = !b.c2 & b0_pos;
            let cnt_b = cand_b.count_ones();
            let bits_b = other.read_escape_bits(esc_b, cnt_b);
            esc_b += cnt_b as usize;
<<<<<<< HEAD
            b1_pos |= pdep_u64_fast(bits_b, cand_b);
=======
            b1_pos |= pdep_u64_portable(bits_b, cand_b);

            let p0 = (a0_pos & b0_pos) | (a0_neg & b0_neg);
            let n0 = (a0_pos & b0_neg) | (a0_neg & b0_pos);
            let p1 = (a1_pos & b1_pos) | (a1_neg & b1_neg);
            let n1 = (a1_pos & b1_neg) | (a1_neg & b1_pos);

            acc += (p0.count_ones() + p1.count_ones()) as i64
                - (n0.count_ones() + n1.count_ones()) as i64;
        }
        acc
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "bmi2,popcnt")]
    unsafe fn dot_superblock_range_bmi2(&self, other: &Self, sb_start: usize, sb_end: usize) -> i64 {
        use core::arch::x86_64::_pdep_u64;
        let blk_start = sb_start * 4;
        let blk_end = (sb_end * 4).min(self.blocks.len());
        if blk_start >= blk_end {
            return 0;
        }
        let mut esc_a = self.superblock_offsets[sb_start] as usize;
        let mut esc_b = other.superblock_offsets[sb_start] as usize;
        let mut acc = 0i64;

        for blk_idx in blk_start..blk_end {
            let a = *self.blocks.get_unchecked(blk_idx);
            let b = *other.blocks.get_unchecked(blk_idx);

            let (a0_pos, a0_neg, mut a1_pos, a1_neg) = a.decode_bitplanes();
            let cand_a = !a.c2 & a0_pos;
            let cnt_a = cand_a.count_ones();
            let bits_a = self.read_escape_bits(esc_a, cnt_a);
            esc_a += cnt_a as usize;
            a1_pos |= _pdep_u64(bits_a, cand_a);

            let (b0_pos, b0_neg, mut b1_pos, b1_neg) = b.decode_bitplanes();
            let cand_b = !b.c2 & b0_pos;
            let cnt_b = cand_b.count_ones();
            let bits_b = other.read_escape_bits(esc_b, cnt_b);
            esc_b += cnt_b as usize;
            b1_pos |= _pdep_u64(bits_b, cand_b);
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897

            let p0 = (a0_pos & b0_pos) | (a0_neg & b0_neg);
            let n0 = (a0_pos & b0_neg) | (a0_neg & b0_pos);
            let p1 = (a1_pos & b1_pos) | (a1_neg & b1_neg);
            let n1 = (a1_pos & b1_neg) | (a1_neg & b1_pos);

            acc += (p0.count_ones() + p1.count_ones()) as i64
                - (n0.count_ones() + n1.count_ones()) as i64;
        }
        acc
    }
}

pub fn sum_packed5_bytes(bytes: &[u8]) -> i64 {
    let mut acc = 0i64;
    let chunks = bytes.chunks_exact(4);
    let rem = chunks.remainder();
    for c in chunks {
        let s = (SUM_5TRIT[c[0] as usize] as i32)
            + (SUM_5TRIT[c[1] as usize] as i32)
            + (SUM_5TRIT[c[2] as usize] as i32)
            + (SUM_5TRIT[c[3] as usize] as i32);
        acc += s as i64;
    }
    for &b in rem {
        acc += SUM_5TRIT[b as usize] as i64;
    }
    acc
}

pub fn dot_packed5_bytes(a: &[u8], b: &[u8]) -> i64 {
    debug_assert_eq!(a.len(), b.len());
    let mut acc = 0i64;
    for (&ba, &bb) in a.iter().zip(b.iter()) {
        let [ap, an] = BITPLANE_5TRIT[ba as usize];
        let [bp, bn] = BITPLANE_5TRIT[bb as usize];
        let pos = (ap & bp) | (an & bn);
        let neg = (ap & bn) | (an & bp);
        acc += (pos.count_ones() as i64) - (neg.count_ones() as i64);
    }
    acc
}

// ============================================================================
// Generador determinista Xoshiro256** (#![no_std]) para datos de prueba
// ============================================================================

pub struct Rng64 {
    state: u64,
}

impl Rng64 {
    pub const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    #[inline(always)]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[inline(always)]
    pub fn next_trit(&mut self) -> i8 {
        ((self.next_u64() % 3) as i8) - 1
    }
}

// ============================================================================
// Tests exhaustivos de exactitud matemática
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn sample_trits(n: usize, seed: u64) -> Vec<i8> {
        let mut rng = Rng64::new(seed);
        (0..n).map(|_| rng.next_trit()).collect()
    }

    #[test]
    fn verify_3bit_boolean_algebra_truth_table() {
        let pairs = [
            (0, 0),
            (0, 1),
            (0, -1),
            (1, 0),
            (-1, 0),
            (-1, 1),
            (-1, -1),
            (1, -1),
        ];
        let mut c0 = 0u32;
        let mut c1 = 0u32;
        let mut c2 = 0u32;
        for (p, &(t0, t1)) in pairs.iter().enumerate() {
            let (code, esc) = encode_pair_3bit(t0, t1);
            assert!(!esc);
            assert_eq!(decode_pair_3bit_single(code), (t0, t1));
            c0 |= ((code & 1) as u32) << p;
            c1 |= (((code >> 1) & 1) as u32) << p;
            c2 |= (((code >> 2) & 1) as u32) << p;
        }
        let blk = Pair3BitBlock64 { c0, c1, c2 };
        let (t0p, t0n, t1p, t1n) = blk.decode_bitplanes();
        for (p, &(exp0, exp1)) in pairs.iter().enumerate() {
            let got0 = (((t0p >> p) & 1) as i8) - (((t0n >> p) & 1) as i8);
            let got1 = (((t1p >> p) & 1) as i8) - (((t1n >> p) & 1) as i8);
            assert_eq!((got0, got1), (exp0, exp1), "Fallo en par {}", p);
        }
    }

    #[test]
    fn verify_all_lossless_encodings_match_exact() {
        for &len in &[1usize, 2, 5, 63, 64, 65, 255, 256, 257, 4099] {
            let a = sample_trits(len, 0xCAFE_BABE + len as u64);
            let b = sample_trits(len, 0xDEAD_BEEF + len as u64);

            let ref_sum: i64 = a.iter().map(|&x| x as i64).sum();
            let ref_dot: i64 = a.iter().zip(b.iter()).map(|(&x, &y)| (x * y) as i64).sum();

            let bin_a = BinaryI8Buffer::encode(&a);
            let bin_b = BinaryI8Buffer::encode(&b);

            let bp_a = Bitplane2BitBuffer::encode(&a);
            let bp_b = Bitplane2BitBuffer::encode(&b);

            let p3_a = Pair3BitLosslessBuffer::encode(&a);
            let p3_b = Pair3BitLosslessBuffer::encode(&b);

            let p5_a = Packed5TritBuffer::encode(&a);
            let p5_b = Packed5TritBuffer::encode(&b);

            assert_eq!(bin_a.sum_all(), ref_sum);
            assert_eq!(bp_a.sum_all(), ref_sum);
            assert_eq!(p3_a.sum_all(), ref_sum);
            assert_eq!(p5_a.sum_all(), ref_sum);

            assert_eq!(bin_a.dot(&bin_b), ref_dot);
            assert_eq!(bp_a.dot(&bp_b), ref_dot);
            assert_eq!(p3_a.dot(&p3_b), ref_dot);
            assert_eq!(p5_a.dot(&p5_b), ref_dot);

            for i in 0..len {
                assert_eq!(bin_a.get_trit(i), a[i]);
                assert_eq!(bp_a.get_trit(i), a[i]);
                assert_eq!(p3_a.get_trit(i), a[i], "Pair3BitLossless idx={} len={}", i, len);
                assert_eq!(p5_a.get_trit(i), a[i], "Packed5Trit idx={} len={}", i, len);
            }
        }
    }

    #[test]
    fn verify_restricted_3bit_matches_saturated_semantics() {
        let raw = sample_trits(1024, 12345);
        // Si pre-saturamos cada par (+1, +1) -> (+1, 0), Pair3BitRestricted debe ser 100% idéntico:
        let mut saturated = raw.clone();
        for pair in saturated.chunks_exact_mut(2) {
            if pair[0] == 1 && pair[1] == 1 {
                pair[1] = 0;
            }
        }
        let r_buf = Pair3BitRestrictedBuffer::encode(&raw);
        let ref_buf = BinaryI8Buffer::encode(&saturated);

        assert_eq!(r_buf.sum_all(), ref_buf.sum_all());
        for i in 0..saturated.len() {
            assert_eq!(r_buf.get_trit(i), saturated[i]);
        }
        assert_eq!(r_buf.dot(&r_buf), ref_buf.dot(&ref_buf));
    }
}
