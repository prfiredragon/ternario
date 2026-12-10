//! `ternario-ffi`: Puente C-ABI (`staticlib`) para acelerar cuantizaciones ternarias
//! en `llama.cpp` (`ggml-cpu`) usando `ternario-core` y despacho dinámico `AVX2`.

use core::ffi::c_int;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use ternram_client::{TernPool, FLAG_AUTO_FREE};

static POOL_COUNTER: AtomicU64 = AtomicU64::new(0);
static ACTIVE_POOLS: Mutex<Option<HashMap<usize, TernPool>>> = Mutex::new(None);

/// Reserva un buffer de `size` bytes en `/dev/ternram-ctl` (`mmap` Zero-Copy con `FLAG_AUTO_FREE`).
/// Si `/dev/ternram-ctl` no está disponible, devuelve `null` para que `llama.cpp` haga fallback a RAM normal.
#[no_mangle]
pub extern "C" fn ternario_pool_alloc(size: usize) -> *mut u8 {
    if size == 0 {
        return core::ptr::null_mut();
    }
    let page_aligned = (size + 4095) & !4095;
    let id = POOL_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = format!("llama_{}_{}", pid, id);

    let Ok(pool) = TernPool::create(&name, page_aligned as u64, FLAG_AUTO_FREE) else {
        return core::ptr::null_mut();
    };
    let ptr = pool.as_mut_ptr();
    let mut guard = ACTIVE_POOLS.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    map.insert(ptr as usize, pool);
    ptr
}

/// Libera un buffer previamente asignado con `ternario_pool_alloc`.
/// Devuelve `1` si pertenecía a `/dev/ternram-ctl`, `0` en caso contrario.
#[no_mangle]
pub extern "C" fn ternario_pool_free(ptr: *mut u8) -> c_int {
    if ptr.is_null() {
        return 0;
    }
    let mut guard = ACTIVE_POOLS.lock().unwrap();
    if let Some(map) = guard.as_mut() {
        if let Some(pool) = map.remove(&(ptr as usize)) {
            let _ = pool.destroy();
            return 1;
        }
    }
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BlockTq2_0 {
    pub qs: [u8; 64], // QK_K / 4 = 256 / 4 = 64
    pub d: u16,       // ggml_half (IEEE 754 binary16)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BlockQ8K {
    pub d: f32,
    pub qs: [i8; 256],   // QK_K = 256
    pub bsums: [i16; 16], // QK_K / 16 = 16
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BlockQ8Kx4 {
    pub d: [f32; 4],
    pub qs: [i8; 256 * 4],
    pub bsums: [i16; 64],
}

/// Bloque comprimido `3-bit → 2-trit` intercalado de 8 filas × 256 pesos (`400 bytes` vs `528 bytes` en `TQ2_0` = 1.5625 bpw).
/// Layout: `d[8]` (`fp16`) + 16 grupos de 16 pesos (`8` pares × `3` bits/par = `3` bytes/fila × `8` filas = `24` bytes/grupo).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BlockTq2_3Bitx8 {
    pub d: [u16; 8],
    pub qs: [[u8; 24]; 16],
}

/// Bloque comprimido `3-bit → 2-trit` intercalado de 32 filas × 256 pesos (`1600 bytes` vs `2112 bytes` en `TQ2_0` = 1.5625 bpw).
/// Usa el 100% de los 32 carriles `AVX2` en cada `VPSHUFB`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BlockTq2_3Bitx32 {
    pub d: [u16; 32],
    pub qs: [[u8; 96]; 16],
}

/// Bloque `TQ2_0` 100% sin pérdida (*lossless*) intercalado de 32 filas × 256 pesos (`2112 bytes`).
/// Cada byte ya codifica 4 trits como `t + 1 ∈ {0, 1, 2}`, listo para `VPMADDUBSW` sin LUTs.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BlockTq2_0x32 {
    pub d: [u16; 32],
    pub qs: [[u8; 32]; 64],
}

/// Conversión portable IEEE-754 `binary16` (`ggml_half`) a `f32`.
#[inline(always)]
fn fp16_to_fp32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = (h & 0x7C00) >> 10;
    let mant = (h & 0x03FF) as u32;

    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | ((e as u32) << 23) | (m << 13)
        }
    } else if exp == 0x1F {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        sign | (((exp as u32) + (127 - 15)) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

#[no_mangle]
pub extern "C" fn ternario_has_avx2() -> c_int {
    if ternario_core::has_avx2() { 1 } else { 0 }
}

#[no_mangle]
pub extern "C" fn ternario_has_bmi2() -> c_int {
    if ternario_core::has_bmi2() { 1 } else { 0 }
}

/// Producto punto `TQ2_0 x Q8_K` compatible bit-a-bit con `ggml_vec_dot_tq2_0_q8_K_generic`.
///
/// # Safety
/// `s`, `vx` y `vy` deben ser punteros válidos alineados para `nb = n / 256` bloques.
#[no_mangle]
pub unsafe extern "C" fn ternario_vec_dot_tq2_0_q8_K(
    n: c_int,
    s: *mut f32,
    vx: *const u8,
    vy: *const u8,
) {
    let nb = (n as usize) / 256;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_0, nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8K, nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() {
        *s = vec_dot_tq2_0_q8_k_avx2(x, y);
        return;
    }

    *s = vec_dot_tq2_0_q8_k_scalar(x, y);
}

fn vec_dot_tq2_0_q8_k_scalar(x: &[BlockTq2_0], y: &[BlockQ8K]) -> f32 {
    let mut sumf = 0.0f32;
    for (bx, by) in x.iter().zip(y.iter()) {
        let mut sumi = 0i32;
        for j in (0..64).step_by(32) {
            for l in 0..4 {
                for k in 0..32 {
                    let q = (((bx.qs[j + k] >> (l * 2)) & 3) as i32) - 1;
                    sumi += (by.qs[j * 4 + l * 32 + k] as i32) * q;
                }
            }
        }
        let d = by.d * fp16_to_fp32(bx.d);
        sumf += (sumi as f32) * d;
    }
    sumf
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn vec_dot_tq2_0_q8_k_avx2(x: &[BlockTq2_0], y: &[BlockQ8K]) -> f32 {
    use core::arch::x86_64::*;

    let m03 = _mm256_set1_epi8(0x03);
    let ones_u8 = _mm256_set1_epi8(1);
    let ones_i16 = _mm256_set1_epi16(1);
    let mut sumf = 0.0f32;

    for (bx, by) in x.iter().zip(y.iter()) {
        let mut acc32 = _mm256_setzero_si256();
        let x_ptr = bx.qs.as_ptr();
        let y_ptr = by.qs.as_ptr();

        for j in (0..64).step_by(32) {
            let qx = _mm256_loadu_si256(x_ptr.add(j) as *const __m256i);

            let q0 = _mm256_sub_epi8(_mm256_and_si256(qx, m03), ones_u8);
            let q1 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx, 2), m03), ones_u8);
            let q2 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx, 4), m03), ones_u8);
            let q3 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx, 6), m03), ones_u8);

            let y0 = _mm256_loadu_si256(y_ptr.add(j * 4) as *const __m256i);
            let y1 = _mm256_loadu_si256(y_ptr.add(j * 4 + 32) as *const __m256i);
            let y2 = _mm256_loadu_si256(y_ptr.add(j * 4 + 64) as *const __m256i);
            let y3 = _mm256_loadu_si256(y_ptr.add(j * 4 + 96) as *const __m256i);

            // VPSIGNB: y_k * q_k cuando q_k ∈ {-1, 0, +1}
            let p0 = _mm256_sign_epi8(y0, q0);
            let p1 = _mm256_sign_epi8(y1, q1);
            let p2 = _mm256_sign_epi8(y2, q2);
            let p3 = _mm256_sign_epi8(y3, q3);

            // Sumar pares de i8 -> i16 con VPMADDUBSW(ones_u8, p_k) y luego i16 -> i32 con VPMADDWD
            let s0 = _mm256_maddubs_epi16(ones_u8, p0);
            let s1 = _mm256_maddubs_epi16(ones_u8, p1);
            let s2 = _mm256_maddubs_epi16(ones_u8, p2);
            let s3 = _mm256_maddubs_epi16(ones_u8, p3);

            let s01 = _mm256_add_epi16(s0, s1);
            let s23 = _mm256_add_epi16(s2, s3);
            let s0123 = _mm256_add_epi16(s01, s23);

            acc32 = _mm256_add_epi32(acc32, _mm256_madd_epi16(s0123, ones_i16));
        }

        let mut lanes = [0i32; 8];
        _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc32);
        let sumi: i32 = lanes.iter().sum();
        let d = by.d * fp16_to_fp32(bx.d);
        sumf += (sumi as f32) * d;
    }
    sumf
}

/// Reorganiza `nrows` filas de `block_tq2_0` (`nb = ncols / 256` bloques por fila) en tiles
/// intercalados de 8 filas (`[r0[b], r1[b], ..., r7[b]]` por cada bloque `b`) para `AVX2`.
///
/// # Safety
/// `dst` y `src` deben tener al menos `nrows * nb * size_of::<BlockTq2_0>()` bytes válidos.
#[no_mangle]
pub unsafe extern "C" fn ternario_repack_tq2_0_8x8(
    nrows: c_int,
    nb: c_int,
    dst: *mut u8,
    src: *const u8,
) {
    let nrows = nrows as usize;
    let nb = nb as usize;
    let src_b = core::slice::from_raw_parts(src as *const BlockTq2_0, nrows * nb);
    let dst_b = core::slice::from_raw_parts_mut(dst as *mut BlockTq2_0, nrows * nb);

    for r_tile in (0..nrows).step_by(8) {
        for b in 0..nb {
            let dst_base = r_tile * nb + b * 8;
            for r in 0..8 {
                dst_b[dst_base + r] = src_b[(r_tile + r) * nb + b];
            }
        }
    }
}

/// GEMV `1 x nc` sobre tiles intercalados de 8 filas `BlockTq2_0` (`vx`, `nc % 8 == 0`) × 1 token `BlockQ8K` (`vy`).
///
/// # Safety
/// `s`, `vx` y `vy` deben apuntar a buffers válidos según `n`, `nc` (múltiplo de 8) y `nr == 1`.
#[no_mangle]
pub unsafe extern "C" fn ternario_gemv_tq2_0_8x8_q8_K(
    n: c_int,
    s: *mut f32,
    _bs: usize,
    vx: *const u8,
    vy: *const u8,
    _nr: c_int,
    nc: c_int,
) {
    let nb = (n as usize) / 256;
    let nc = nc as usize;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_0, nc * nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8K, nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() {
        gemv_tq2_0_8x8_q8_k_avx2(nb, s, x, y, nc);
        return;
    }

    for r_tile in (0..nc).step_by(8) {
        let mut sumf = [0.0f32; 8];
        for b in 0..nb {
            let by = &y[b];
            let x_tile = &x[r_tile * nb + b * 8..r_tile * nb + b * 8 + 8];
            for r in 0..8 {
                let bx = &x_tile[r];
                let mut sumi = 0i32;
                for j in (0..64).step_by(32) {
                    for l in 0..4 {
                        for k in 0..32 {
                            let q = (((bx.qs[j + k] >> (l * 2)) & 3) as i32) - 1;
                            sumi += (by.qs[j * 4 + l * 32 + k] as i32) * q;
                        }
                    }
                }
                sumf[r] += (sumi as f32) * (by.d * fp16_to_fp32(bx.d));
            }
        }
        let out_ptr = s.add(r_tile);
        for r in 0..8 {
            *out_ptr.add(r) = sumf[r];
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn gemv_tq2_0_8x8_q8_k_avx2(
    nb: usize,
    s: *mut f32,
    x: &[BlockTq2_0],
    y: &[BlockQ8K],
    nc: usize,
) {
    use core::arch::x86_64::*;

    let m03 = _mm256_set1_epi8(0x03);
    let ones_u8 = _mm256_set1_epi8(1);
    let ones_i16 = _mm256_set1_epi16(1);

    for r_tile in (0..nc).step_by(8) {
        let mut sumf = [0.0f32; 8];
        for b in 0..nb {
            let by = &y[b];
            let yp = by.qs.as_ptr();
            let x_ptr = x.as_ptr().add(r_tile * nb + b * 8);

            let y00 = _mm256_loadu_si256(yp as *const __m256i);
            let y01 = _mm256_loadu_si256(yp.add(32) as *const __m256i);
            let y02 = _mm256_loadu_si256(yp.add(64) as *const __m256i);
            let y03 = _mm256_loadu_si256(yp.add(96) as *const __m256i);
            let y10 = _mm256_loadu_si256(yp.add(128) as *const __m256i);
            let y11 = _mm256_loadu_si256(yp.add(160) as *const __m256i);
            let y12 = _mm256_loadu_si256(yp.add(192) as *const __m256i);
            let y13 = _mm256_loadu_si256(yp.add(224) as *const __m256i);

            for r in 0..8 {
                let bx = &*x_ptr.add(r);
                let qx0 = _mm256_loadu_si256(bx.qs.as_ptr() as *const __m256i);
                let qx1 = _mm256_loadu_si256(bx.qs.as_ptr().add(32) as *const __m256i);

                let q00 = _mm256_sub_epi8(_mm256_and_si256(qx0, m03), ones_u8);
                let q01 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx0, 2), m03), ones_u8);
                let q02 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx0, 4), m03), ones_u8);
                let q03 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx0, 6), m03), ones_u8);

                let q10 = _mm256_sub_epi8(_mm256_and_si256(qx1, m03), ones_u8);
                let q11 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx1, 2), m03), ones_u8);
                let q12 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx1, 4), m03), ones_u8);
                let q13 = _mm256_sub_epi8(_mm256_and_si256(_mm256_srli_epi16(qx1, 6), m03), ones_u8);

                let s0 = _mm256_add_epi16(
                    _mm256_maddubs_epi16(ones_u8, _mm256_sign_epi8(y00, q00)),
                    _mm256_maddubs_epi16(ones_u8, _mm256_sign_epi8(y01, q01)),
                );
                let s1 = _mm256_add_epi16(
                    _mm256_maddubs_epi16(ones_u8, _mm256_sign_epi8(y02, q02)),
                    _mm256_maddubs_epi16(ones_u8, _mm256_sign_epi8(y03, q03)),
                );
                let s2 = _mm256_add_epi16(
                    _mm256_maddubs_epi16(ones_u8, _mm256_sign_epi8(y10, q10)),
                    _mm256_maddubs_epi16(ones_u8, _mm256_sign_epi8(y11, q11)),
                );
                let s3 = _mm256_add_epi16(
                    _mm256_maddubs_epi16(ones_u8, _mm256_sign_epi8(y12, q12)),
                    _mm256_maddubs_epi16(ones_u8, _mm256_sign_epi8(y13, q13)),
                );

                let s0123 = _mm256_add_epi16(_mm256_add_epi16(s0, s1), _mm256_add_epi16(s2, s3));
                let acc32 = _mm256_madd_epi16(s0123, ones_i16);
                let mut lanes = [0i32; 8];
                _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc32);
                let sumi: i32 = lanes.iter().sum();
                sumf[r] += (sumi as f32) * (by.d * fp16_to_fp32(bx.d));
            }
        }
        let out_ptr = s.add(r_tile);
        for r in 0..8 {
            *out_ptr.add(r) = sumf[r];
        }
    }
}

/// GEMM `nr x nc` sobre tiles intercalados de 8 filas `BlockTq2_0` (`vx`, `nc % 8 == 0`) ×
/// `nr` tokens en `BlockQ8Kx4` (`vy`, `nr % 4 == 0`, `INTER_SIZE = 8`).
///
/// # Safety
/// `s`, `vx` y `vy` deben apuntar a buffers válidos según `n`, `bs` (en floats), `nr` y `nc`.
#[no_mangle]
pub unsafe extern "C" fn ternario_gemm_tq2_0_8x8_q8_K(
    n: c_int,
    s: *mut f32,
    bs: usize,
    vx: *const u8,
    vy: *const u8,
    nr: c_int,
    nc: c_int,
) {
    let nb = (n as usize) / 256;
    let nr = nr as usize;
    let nc = nc as usize;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_0, nc * nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8Kx4, (nr / 4) * nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() {
        gemm_tq2_0_8x8_q8_k_avx2(nb, s, bs, x, y, nr, nc);
        return;
    }

    for tg in 0..(nr / 4) {
        let y_grp = &y[tg * nb..(tg + 1) * nb];
        for r_tile in (0..nc).step_by(8) {
            let mut sumf = [[0.0f32; 8]; 4];
            for b in 0..nb {
                let by = &y_grp[b];
                let x_ptr = x.as_ptr().add(r_tile * nb + b * 8);
                for r in 0..8 {
                    let bx = &*x_ptr.add(r);
                    let xd = fp16_to_fp32(bx.d);
                    let mut sumi = [0i32; 4];

                    for k in 0..32usize {
                        let elem_base = k * 8;
                        let j = if elem_base < 128 { 0 } else { 32 };
                        let local_e = elem_base & 127;
                        let l = local_e >> 5;
                        let q_off = j + (local_e & 31);

                        for i in 0..8usize {
                            let q = (((bx.qs[q_off + i] >> (l * 2)) & 3) as i32) - 1;
                            let y_base = k * 32 + i;
                            sumi[0] += (by.qs[y_base] as i32) * q;
                            sumi[1] += (by.qs[y_base + 8] as i32) * q;
                            sumi[2] += (by.qs[y_base + 16] as i32) * q;
                            sumi[3] += (by.qs[y_base + 24] as i32) * q;
                        }
                    }

                    for tok in 0..4 {
                        sumf[tok][r] += (sumi[tok] as f32) * (by.d[tok] * xd);
                    }
                }
            }
            for tok in 0..4 {
                let out_ptr = s.add((tg * 4 + tok) * bs + r_tile);
                for r in 0..8 {
                    *out_ptr.add(r) = sumf[tok][r];
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn gemm_tq2_0_8x8_q8_k_avx2(
    nb: usize,
    s: *mut f32,
    bs: usize,
    x: &[BlockTq2_0],
    y: &[BlockQ8Kx4],
    nr: usize,
    nc: usize,
) {
    use core::arch::x86_64::*;

    let m03 = _mm256_set1_epi8(0x03);
    let ones_u8 = _mm256_set1_epi8(1);
    let ones_i16 = _mm256_set1_epi16(1);

    // Máscara para extraer 8 bytes de cada token dentro de 32 bytes (4 tokens × 8 bytes)
    let shuf_deinterleave = _mm256_setr_epi8(
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, // lane 0: tok0[0..8], tok1[0..8]
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, // lane 1: tok2[0..8], tok3[0..8]
    );
    let _ = shuf_deinterleave;

    for tg in 0..(nr / 4) {
        let y_grp = &y[tg * nb..(tg + 1) * nb];
        for r_tile in (0..nc).step_by(8) {
            let mut sumf = [[0.0f32; 8]; 4];
            for b in 0..nb {
                let by = &y_grp[b];
                let yp = by.qs.as_ptr();
                let x_ptr = x.as_ptr().add(r_tile * nb + b * 8);

                // Desintercalamos los 4 tokens de 256 bytes en 4 buffers alineados de 256 bytes en stack (1 KiB en L1)
                let mut yt0 = [0i8; 256];
                let mut yt1 = [0i8; 256];
                let mut yt2 = [0i8; 256];
                let mut yt3 = [0i8; 256];

                for k in 0..32usize {
                    let src = yp.add(k * 32);
                    let off = k * 8;
                    core::ptr::copy_nonoverlapping(src, yt0.as_mut_ptr().add(off), 8);
                    core::ptr::copy_nonoverlapping(src.add(8), yt1.as_mut_ptr().add(off), 8);
                    core::ptr::copy_nonoverlapping(src.add(16), yt2.as_mut_ptr().add(off), 8);
                    core::ptr::copy_nonoverlapping(src.add(24), yt3.as_mut_ptr().add(off), 8);
                }

                for r in 0..8 {
                    let bx = &*x_ptr.add(r);
                    let xd = fp16_to_fp32(bx.d);
                    let mut acc0 = _mm256_setzero_si256();
                    let mut acc1 = _mm256_setzero_si256();
                    let mut acc2 = _mm256_setzero_si256();
                    let mut acc3 = _mm256_setzero_si256();

                    for j in (0..64).step_by(32) {
                        let qx = _mm256_loadu_si256(bx.qs.as_ptr().add(j) as *const __m256i);
                        let q0 = _mm256_sub_epi8(_mm256_and_si256(qx, m03), ones_u8);
                        let q1 = _mm256_sub_epi8(
                            _mm256_and_si256(_mm256_srli_epi16(qx, 2), m03),
                            ones_u8,
                        );
                        let q2 = _mm256_sub_epi8(
                            _mm256_and_si256(_mm256_srli_epi16(qx, 4), m03),
                            ones_u8,
                        );
                        let q3 = _mm256_sub_epi8(
                            _mm256_and_si256(_mm256_srli_epi16(qx, 6), m03),
                            ones_u8,
                        );

                        macro_rules! accum_tok {
                            ($yt:expr, $acc:expr) => {{
                                let p = $yt.as_ptr().add(j * 4);
                                let s0 = _mm256_maddubs_epi16(
                                    ones_u8,
                                    _mm256_sign_epi8(_mm256_loadu_si256(p as *const __m256i), q0),
                                );
                                let s1 = _mm256_maddubs_epi16(
                                    ones_u8,
                                    _mm256_sign_epi8(_mm256_loadu_si256(p.add(32) as *const __m256i), q1),
                                );
                                let s2 = _mm256_maddubs_epi16(
                                    ones_u8,
                                    _mm256_sign_epi8(_mm256_loadu_si256(p.add(64) as *const __m256i), q2),
                                );
                                let s3 = _mm256_maddubs_epi16(
                                    ones_u8,
                                    _mm256_sign_epi8(_mm256_loadu_si256(p.add(96) as *const __m256i), q3),
                                );
                                let s0123 = _mm256_add_epi16(
                                    _mm256_add_epi16(s0, s1),
                                    _mm256_add_epi16(s2, s3),
                                );
                                $acc = _mm256_add_epi32($acc, _mm256_madd_epi16(s0123, ones_i16));
                            }};
                        }

                        accum_tok!(yt0, acc0);
                        accum_tok!(yt1, acc1);
                        accum_tok!(yt2, acc2);
                        accum_tok!(yt3, acc3);
                    }

                    let mut l0 = [0i32; 8];
                    let mut l1 = [0i32; 8];
                    let mut l2 = [0i32; 8];
                    let mut l3 = [0i32; 8];
                    _mm256_storeu_si256(l0.as_mut_ptr() as *mut __m256i, acc0);
                    _mm256_storeu_si256(l1.as_mut_ptr() as *mut __m256i, acc1);
                    _mm256_storeu_si256(l2.as_mut_ptr() as *mut __m256i, acc2);
                    _mm256_storeu_si256(l3.as_mut_ptr() as *mut __m256i, acc3);

                    sumf[0][r] += (l0.iter().sum::<i32>() as f32) * (by.d[0] * xd);
                    sumf[1][r] += (l1.iter().sum::<i32>() as f32) * (by.d[1] * xd);
                    sumf[2][r] += (l2.iter().sum::<i32>() as f32) * (by.d[2] * xd);
                    sumf[3][r] += (l3.iter().sum::<i32>() as f32) * (by.d[3] * xd);
                }
            }
            for tok in 0..4 {
                let out_ptr = s.add((tg * 4 + tok) * bs + r_tile);
                for r in 0..8 {
                    *out_ptr.add(r) = sumf[tok][r];
                }
            }
        }
    }
}

/// Reorganiza y comprime `nrows` filas de `block_tq2_0` (`2.06 bpw`) a `BlockTq2_3Bitx8` (`1.56 bpw`, `400 bytes` por 8×256 pesos).
///
/// # Safety
/// `dst` debe tener espacio para `(nrows / 8) * nb * 400` bytes y `src` para `nrows * nb * 66` bytes.
#[no_mangle]
pub unsafe extern "C" fn ternario_repack_tq2_3bit_8x8(
    nrows: c_int,
    nb: c_int,
    dst: *mut u8,
    src: *const u8,
) {
    let nrows = nrows as usize;
    let nb = nb as usize;
    let src_b = core::slice::from_raw_parts(src as *const BlockTq2_0, nrows * nb);
    let dst_b = core::slice::from_raw_parts_mut(dst as *mut BlockTq2_3Bitx8, (nrows / 8) * nb);

    for (tile_idx, r_tile) in (0..nrows).step_by(8).enumerate() {
        for b in 0..nb {
            let out = &mut dst_b[tile_idx * nb + b];
            for r in 0..8 {
                let bx = &src_b[(r_tile + r) * nb + b];
                out.d[r] = bx.d;

                // Cada `block_tq2_0` tiene 256 pesos = 16 grupos de 16 pesos (8 pares por grupo)
                for g in 0..16usize {
                    let elem_base = g * 16;
                    let j = if elem_base < 128 { 0 } else { 32 };
                    let local_e = elem_base & 127;
                    let l = local_e >> 5;
                    let q_off = j + (local_e & 31);

                    let mut packed24 = 0u32;
                    for p in 0..8usize {
                        let t0 = (((bx.qs[q_off + p * 2] >> (l * 2)) & 3) as i8) - 1;
                        let t1 = (((bx.qs[q_off + p * 2 + 1] >> (l * 2)) & 3) as i8) - 1;
                        let (code, _) = ternario_core::encode_pair_3bit(t0, t1);
                        packed24 |= (code as u32) << (p * 3);
                    }
                    out.qs[g][r] = (packed24 & 0xFF) as u8;
                    out.qs[g][8 + r] = ((packed24 >> 8) & 0xFF) as u8;
                    out.qs[g][16 + r] = ((packed24 >> 16) & 0xFF) as u8;
                }
            }
        }
    }
}

/// GEMV `1 x nc` sobre bloques comprimidos `BlockTq2_3Bitx8` (`1.56 bpw`) × 1 token `BlockQ8K`.
///
/// # Safety
/// `s`, `vx` y `vy` deben apuntar a buffers válidos según `n`, `nc` (múltiplo de 8) y `nr == 1`.
#[no_mangle]
pub unsafe extern "C" fn ternario_gemv_tq2_3bit_8x8_q8_K(
    n: c_int,
    s: *mut f32,
    _bs: usize,
    vx: *const u8,
    vy: *const u8,
    _nr: c_int,
    nc: c_int,
) {
    let nb = (n as usize) / 256;
    let nc = nc as usize;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_3Bitx8, (nc / 8) * nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8K, nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() && std::is_x86_feature_detected!("f16c") && ternario_core::has_fma()
    {
        gemv_tq2_3bit_8x8_q8_k_avx2(nb, s, x, y, nc);
        return;
    }

    for (tile_idx, r_tile) in (0..nc).step_by(8).enumerate() {
        let mut sumf = [0.0f32; 8];
        for b in 0..nb {
            let by = &y[b];
            let bx = &x[tile_idx * nb + b];
            for r in 0..8 {
                let mut sumi = 0i32;
                for g in 0..16usize {
                    let p24 = (bx.qs[g][r] as u32)
                        | ((bx.qs[g][8 + r] as u32) << 8)
                        | ((bx.qs[g][16 + r] as u32) << 16);
                    for p in 0..8usize {
                        let code = ((p24 >> (p * 3)) & 0x07) as u8;
                        let (t0, t1) = ternario_core::decode_pair_3bit_single(code);
                        let x0 = by.qs[g * 16 + p * 2] as i32;
                        let x1 = by.qs[g * 16 + p * 2 + 1] as i32;
                        sumi += (t0 as i32) * x0 + (t1 as i32) * x1;
                    }
                }
                sumf[r] += (sumi as f32) * (by.d * fp16_to_fp32(bx.d[r]));
            }
        }
        let out_ptr = s.add(r_tile);
        for r in 0..8 {
            *out_ptr.add(r) = sumf[r];
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,f16c,fma")]
unsafe fn gemv_tq2_3bit_8x8_q8_k_avx2(
    nb: usize,
    s: *mut f32,
    x: &[BlockTq2_3Bitx8],
    y: &[BlockQ8K],
    nc: usize,
) {
    use core::arch::x86_64::*;

    let m07 = _mm256_set1_epi8(0x07);
    let m03 = _mm256_set1_epi8(0x03);
    let m04 = _mm256_set1_epi8(0x04);
    let m01 = _mm256_set1_epi8(0x01);
    let m06 = _mm256_set1_epi8(0x06);

    // Precalculamos las LUTs de `y` en stack (0 malloc/free) si `nb <= 32` (`K <= 8192`)
    let mut stack_luts0 = [[0i8; 16]; 32 * 128];
    let mut stack_luts1 = [[0i8; 16]; 32 * 128];
    let mut heap_luts0;
    let mut heap_luts1;
    let (luts0, luts1): (&mut [[i8; 16]], &mut [[i8; 16]]) = if nb <= 32 {
        (&mut stack_luts0[..nb * 128], &mut stack_luts1[..nb * 128])
    } else {
        heap_luts0 = vec![[0i8; 16]; nb * 128];
        heap_luts1 = vec![[0i8; 16]; nb * 128];
        (&mut heap_luts0, &mut heap_luts1)
    };
    for (b, by) in y.iter().enumerate() {
        let base = b * 128;
        for p in 0..128usize {
            let x0 = by.qs[p * 2];
            let x1 = by.qs[p * 2 + 1];
            luts0[base + p] = [0, 0, 0, x0, -x0, -x0, -x0, x0, 0, 0, 0, 0, 0, 0, 0, 0];
            luts1[base + p] = [0, x1, -x1, 0, 0, x1, -x1, -x1, 0, 0, 0, 0, 0, 0, 0, 0];
        }
    }

    for (tile_idx, r_tile) in (0..nc).step_by(8).enumerate() {
        let mut sumf = _mm256_setzero_ps();
        for b in 0..nb {
            let by = &y[b];
            let bx = &x[tile_idx * nb + b];
            let mut acc_b = _mm256_setzero_si256(); // 8 filas × i32
            let lut_b_base = b * 128;

            for g in 0..16usize {
                // Cargamos 8 filas (8 bytes) de v0, v1, v2 en los primeros 8 bytes de un registro XMM
                let v0 = _mm_loadl_epi64(bx.qs[g].as_ptr() as *const __m128i);
                let v1 = _mm_loadl_epi64(bx.qs[g].as_ptr().add(8) as *const __m128i);
                let v2 = _mm_loadl_epi64(bx.qs[g].as_ptr().add(16) as *const __m128i);

                let v0_256 = _mm256_set_m128i(v0, v0);
                let v1_256 = _mm256_set_m128i(v1, v1);
                let v2_256 = _mm256_set_m128i(v2, v2);

                let c0 = _mm256_and_si256(v0_256, m07);
                let c1 = _mm256_and_si256(_mm256_srli_epi16(v0_256, 3), m07);
                let c2 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16(v0_256, 6), m03),
                    _mm256_and_si256(_mm256_slli_epi16(v1_256, 2), m04),
                );
                let c3 = _mm256_and_si256(_mm256_srli_epi16(v1_256, 1), m07);
                let c4 = _mm256_and_si256(_mm256_srli_epi16(v1_256, 4), m07);
                let c5 = _mm256_or_si256(
                    _mm256_and_si256(_mm256_srli_epi16(v1_256, 7), m01),
                    _mm256_and_si256(_mm256_slli_epi16(v2_256, 1), m06),
                );
                let c6 = _mm256_and_si256(_mm256_srli_epi16(v2_256, 2), m07);
                let c7 = _mm256_and_si256(_mm256_srli_epi16(v2_256, 5), m07);

                let codes = [c0, c1, c2, c3, c4, c5, c6, c7];
                let mut acc_g = _mm256_setzero_si256();
                let lut_g_base = lut_b_base + g * 8;

                for p in 0..8usize {
                    let lut0 = _mm256_broadcastsi128_si256(_mm_loadu_si128(
                        luts0.get_unchecked(lut_g_base + p).as_ptr() as *const __m128i,
                    ));
                    let lut1 = _mm256_broadcastsi128_si256(_mm_loadu_si128(
                        luts1.get_unchecked(lut_g_base + p).as_ptr() as *const __m128i,
                    ));

                    let val0 = _mm256_shuffle_epi8(lut0, codes[p]);
                    let val1 = _mm256_shuffle_epi8(lut1, codes[p]);
                    let sum16 = _mm256_add_epi16(
                        _mm256_cvtepi8_epi16(_mm256_castsi256_si128(val0)),
                        _mm256_cvtepi8_epi16(_mm256_castsi256_si128(val1)),
                    );
                    acc_g = _mm256_add_epi16(acc_g, sum16);
                }

                // `acc_g` tiene 8×i16 en los carriles bajos de 128 bits -> convertimos a 8×i32
                acc_b = _mm256_add_epi32(
                    acc_b,
                    _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc_g)),
                );
            }

            let d_f16 = _mm_loadu_si128(bx.d.as_ptr() as *const __m128i);
            let d_f32 = _mm256_cvtph_ps(d_f16);
            let scale = _mm256_mul_ps(d_f32, _mm256_set1_ps(by.d));
            let sum_f32 = _mm256_cvtepi32_ps(acc_b);
            sumf = _mm256_fmadd_ps(sum_f32, scale, sumf);
        }

        _mm256_storeu_ps(s.add(r_tile), sumf);
    }
}

/// GEMM `nr x nc` sobre bloques comprimidos `BlockTq2_3Bitx8` (`1.56 bpw`) × `nr` tokens en `BlockQ8Kx4`.
///
/// # Safety
/// `s`, `vx` y `vy` deben apuntar a buffers válidos según `n`, `bs` (en floats), `nr` y `nc`.
#[no_mangle]
pub unsafe extern "C" fn ternario_gemm_tq2_3bit_8x8_q8_K(
    n: c_int,
    s: *mut f32,
    bs: usize,
    vx: *const u8,
    vy: *const u8,
    nr: c_int,
    nc: c_int,
) {
    let nb = (n as usize) / 256;
    let nr = nr as usize;
    let nc = nc as usize;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_3Bitx8, (nc / 8) * nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8Kx4, (nr / 4) * nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() && std::is_x86_feature_detected!("f16c") && ternario_core::has_fma()
    {
        gemm_tq2_3bit_8x8_q8_k_avx2(nb, s, bs, x, y, nr, nc);
        return;
    }

    for tg in 0..(nr / 4) {
        let y_grp = &y[tg * nb..(tg + 1) * nb];
        for (tile_idx, r_tile) in (0..nc).step_by(8).enumerate() {
            let mut sumf = [[0.0f32; 8]; 4];
            for b in 0..nb {
                let by = &y_grp[b];
                let bx = &x[tile_idx * nb + b];
                let mut yt = [[0i8; 256]; 4];
                for k in 0..32usize {
                    let src = by.qs.as_ptr().add(k * 32);
                    let off = k * 8;
                    for tok in 0..4 {
                        core::ptr::copy_nonoverlapping(
                            src.add(tok * 8),
                            yt[tok].as_mut_ptr().add(off),
                            8,
                        );
                    }
                }
                for r in 0..8 {
                    let xd = fp16_to_fp32(bx.d[r]);
                    let mut sumi = [0i32; 4];
                    for g in 0..16usize {
                        let p24 = (bx.qs[g][r] as u32)
                            | ((bx.qs[g][8 + r] as u32) << 8)
                            | ((bx.qs[g][16 + r] as u32) << 16);
                        for p in 0..8usize {
                            let code = ((p24 >> (p * 3)) & 0x07) as u8;
                            let (t0, t1) = ternario_core::decode_pair_3bit_single(code);
                            for tok in 0..4 {
                                sumi[tok] += (t0 as i32) * (yt[tok][g * 16 + p * 2] as i32)
                                    + (t1 as i32) * (yt[tok][g * 16 + p * 2 + 1] as i32);
                            }
                        }
                    }
                    for tok in 0..4 {
                        sumf[tok][r] += (sumi[tok] as f32) * (by.d[tok] * xd);
                    }
                }
            }
            for tok in 0..4 {
                let out_ptr = s.add((tg * 4 + tok) * bs + r_tile);
                for r in 0..8 {
                    *out_ptr.add(r) = sumf[tok][r];
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,f16c,fma")]
unsafe fn gemm_tq2_3bit_8x8_q8_k_avx2(
    nb: usize,
    s: *mut f32,
    bs: usize,
    x: &[BlockTq2_3Bitx8],
    y: &[BlockQ8Kx4],
    nr: usize,
    nc: usize,
) {
    use core::arch::x86_64::*;

    let m07 = _mm256_set1_epi8(0x07);
    let m03 = _mm256_set1_epi8(0x03);
    let m04 = _mm256_set1_epi8(0x04);
    let m01 = _mm256_set1_epi8(0x01);
    let m06 = _mm256_set1_epi8(0x06);

    for tg in 0..(nr / 4) {
        let y_grp = &y[tg * nb..(tg + 1) * nb];
        for (tile_idx, r_tile) in (0..nc).step_by(8).enumerate() {
            let mut sumf0 = _mm256_setzero_ps();
            let mut sumf1 = _mm256_setzero_ps();
            let mut sumf2 = _mm256_setzero_ps();
            let mut sumf3 = _mm256_setzero_ps();

            for b in 0..nb {
                let by = &y_grp[b];
                let yp = by.qs.as_ptr();
                let bx = &x[tile_idx * nb + b];

                let mut yt0 = [0i8; 256];
                let mut yt1 = [0i8; 256];
                let mut yt2 = [0i8; 256];
                let mut yt3 = [0i8; 256];
                for k in 0..32usize {
                    let src = yp.add(k * 32);
                    let off = k * 8;
                    core::ptr::copy_nonoverlapping(src, yt0.as_mut_ptr().add(off), 8);
                    core::ptr::copy_nonoverlapping(src.add(8), yt1.as_mut_ptr().add(off), 8);
                    core::ptr::copy_nonoverlapping(src.add(16), yt2.as_mut_ptr().add(off), 8);
                    core::ptr::copy_nonoverlapping(src.add(24), yt3.as_mut_ptr().add(off), 8);
                }

                let mut acc_b0 = _mm256_setzero_si256();
                let mut acc_b1 = _mm256_setzero_si256();
                let mut acc_b2 = _mm256_setzero_si256();
                let mut acc_b3 = _mm256_setzero_si256();

                for g in 0..16usize {
                    let v0 = _mm_loadl_epi64(bx.qs[g].as_ptr() as *const __m128i);
                    let v1 = _mm_loadl_epi64(bx.qs[g].as_ptr().add(8) as *const __m128i);
                    let v2 = _mm_loadl_epi64(bx.qs[g].as_ptr().add(16) as *const __m128i);

                    let v0_256 = _mm256_set_m128i(v0, v0);
                    let v1_256 = _mm256_set_m128i(v1, v1);
                    let v2_256 = _mm256_set_m128i(v2, v2);

                    let codes = [
                        _mm256_and_si256(v0_256, m07),
                        _mm256_and_si256(_mm256_srli_epi16(v0_256, 3), m07),
                        _mm256_or_si256(
                            _mm256_and_si256(_mm256_srli_epi16(v0_256, 6), m03),
                            _mm256_and_si256(_mm256_slli_epi16(v1_256, 2), m04),
                        ),
                        _mm256_and_si256(_mm256_srli_epi16(v1_256, 1), m07),
                        _mm256_and_si256(_mm256_srli_epi16(v1_256, 4), m07),
                        _mm256_or_si256(
                            _mm256_and_si256(_mm256_srli_epi16(v1_256, 7), m01),
                            _mm256_and_si256(_mm256_slli_epi16(v2_256, 1), m06),
                        ),
                        _mm256_and_si256(_mm256_srli_epi16(v2_256, 2), m07),
                        _mm256_and_si256(_mm256_srli_epi16(v2_256, 5), m07),
                    ];

                    let mut acc_g0 = _mm256_setzero_si256();
                    let mut acc_g1 = _mm256_setzero_si256();
                    let mut acc_g2 = _mm256_setzero_si256();
                    let mut acc_g3 = _mm256_setzero_si256();

                    for p in 0..8usize {
                        let idx0 = g * 16 + p * 2;
                        let idx1 = idx0 + 1;
                        let code = codes[p];

                        macro_rules! shuf_tok {
                            ($yt:expr, $acc_g:expr) => {{
                                let x0 = $yt[idx0];
                                let x1 = $yt[idx1];
                                let l0: [i8; 16] = [0, 0, 0, x0, -x0, -x0, -x0, x0, 0, 0, 0, 0, 0, 0, 0, 0];
                                let l1: [i8; 16] = [0, x1, -x1, 0, 0, x1, -x1, -x1, 0, 0, 0, 0, 0, 0, 0, 0];
                                let v_a = _mm256_shuffle_epi8(
                                    _mm256_broadcastsi128_si256(_mm_loadu_si128(l0.as_ptr() as *const __m128i)),
                                    code,
                                );
                                let v_b = _mm256_shuffle_epi8(
                                    _mm256_broadcastsi128_si256(_mm_loadu_si128(l1.as_ptr() as *const __m128i)),
                                    code,
                                );
                                $acc_g = _mm256_add_epi16(
                                    $acc_g,
                                    _mm256_add_epi16(
                                        _mm256_cvtepi8_epi16(_mm256_castsi256_si128(v_a)),
                                        _mm256_cvtepi8_epi16(_mm256_castsi256_si128(v_b)),
                                    ),
                                );
                            }};
                        }

                        shuf_tok!(yt0, acc_g0);
                        shuf_tok!(yt1, acc_g1);
                        shuf_tok!(yt2, acc_g2);
                        shuf_tok!(yt3, acc_g3);
                    }

                    acc_b0 = _mm256_add_epi32(acc_b0, _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc_g0)));
                    acc_b1 = _mm256_add_epi32(acc_b1, _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc_g1)));
                    acc_b2 = _mm256_add_epi32(acc_b2, _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc_g2)));
                    acc_b3 = _mm256_add_epi32(acc_b3, _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc_g3)));
                }

                let d_f32 = _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr() as *const __m128i));
                sumf0 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(acc_b0), _mm256_mul_ps(d_f32, _mm256_set1_ps(by.d[0])), sumf0);
                sumf1 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(acc_b1), _mm256_mul_ps(d_f32, _mm256_set1_ps(by.d[1])), sumf1);
                sumf2 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(acc_b2), _mm256_mul_ps(d_f32, _mm256_set1_ps(by.d[2])), sumf2);
                sumf3 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(acc_b3), _mm256_mul_ps(d_f32, _mm256_set1_ps(by.d[3])), sumf3);
            }

            _mm256_storeu_ps(s.add((tg * 4) * bs + r_tile), sumf0);
            _mm256_storeu_ps(s.add((tg * 4 + 1) * bs + r_tile), sumf1);
            _mm256_storeu_ps(s.add((tg * 4 + 2) * bs + r_tile), sumf2);
            _mm256_storeu_ps(s.add((tg * 4 + 3) * bs + r_tile), sumf3);
        }
    }
}

/// Reorganiza y comprime `nrows` filas (`nrows % 32 == 0`) de `block_tq2_0` (`2.06 bpw`) a `BlockTq2_3Bitx32` (`1.56 bpw`).
///
/// # Safety
/// `dst` debe tener espacio para `(nrows / 32) * nb * 1600` bytes y `src` para `nrows * nb * 66` bytes.
#[no_mangle]
pub unsafe extern "C" fn ternario_repack_tq2_3bit_32x8(
    nrows: c_int,
    nb: c_int,
    dst: *mut u8,
    src: *const u8,
) {
    let nrows = nrows as usize;
    let nb = nb as usize;
    let src_b = core::slice::from_raw_parts(src as *const BlockTq2_0, nrows * nb);
    let dst_b = core::slice::from_raw_parts_mut(dst as *mut BlockTq2_3Bitx32, (nrows / 32) * nb);

    for (tile_idx, r_tile) in (0..nrows).step_by(32).enumerate() {
        for b in 0..nb {
            let out = &mut dst_b[tile_idx * nb + b];
            for r in 0..32 {
                let bx = &src_b[(r_tile + r) * nb + b];
                out.d[r] = bx.d;

                for g in 0..16usize {
                    let elem_base = g * 16;
                    let j = if elem_base < 128 { 0 } else { 32 };
                    let local_e = elem_base & 127;
                    let l = local_e >> 5;
                    let q_off = j + (local_e & 31);

                    let mut packed24 = 0u32;
                    for p in 0..8usize {
                        let t0 = (((bx.qs[q_off + p * 2] >> (l * 2)) & 3) as i8) - 1;
                        let t1 = (((bx.qs[q_off + p * 2 + 1] >> (l * 2)) & 3) as i8) - 1;
                        let (code, _) = ternario_core::encode_pair_3bit(t0, t1);
                        packed24 |= (code as u32) << (p * 3);
                    }
                    out.qs[g][r] = (packed24 & 0xFF) as u8;
                    out.qs[g][32 + r] = ((packed24 >> 8) & 0xFF) as u8;
                    out.qs[g][64 + r] = ((packed24 >> 16) & 0xFF) as u8;
                }
            }
        }
    }
}

/// GEMV `1 x nc` sobre bloques comprimidos `BlockTq2_3Bitx32` (`32 filas`, `1.56 bpw`) × 1 token `BlockQ8K`.
///
/// # Safety
/// `s`, `vx` y `vy` deben apuntar a buffers válidos según `n`, `nc` (múltiplo de 32) y `nr == 1`.
#[no_mangle]
pub unsafe extern "C" fn ternario_gemv_tq2_3bit_32x8_q8_K(
    n: c_int,
    s: *mut f32,
    _bs: usize,
    vx: *const u8,
    vy: *const u8,
    _nr: c_int,
    nc: c_int,
) {
    let nb = (n as usize) / 256;
    let nc = nc as usize;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_3Bitx32, (nc / 32) * nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8K, nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() && std::is_x86_feature_detected!("f16c") && ternario_core::has_fma()
    {
        gemv_tq2_3bit_32x8_q8_k_avx2(nb, s, x, y, nc);
        return;
    }

    for (tile_idx, r_tile) in (0..nc).step_by(32).enumerate() {
        let mut sumf = [0.0f32; 32];
        for b in 0..nb {
            let by = &y[b];
            let bx = &x[tile_idx * nb + b];
            for r in 0..32 {
                let mut sumi = 0i32;
                for g in 0..16usize {
                    let p24 = (bx.qs[g][r] as u32)
                        | ((bx.qs[g][32 + r] as u32) << 8)
                        | ((bx.qs[g][64 + r] as u32) << 16);
                    for p in 0..8usize {
                        let code = ((p24 >> (p * 3)) & 0x07) as u8;
                        let (t0, t1) = ternario_core::decode_pair_3bit_single(code);
                        sumi += (t0 as i32) * (by.qs[g * 16 + p * 2] as i32)
                            + (t1 as i32) * (by.qs[g * 16 + p * 2 + 1] as i32);
                    }
                }
                sumf[r] += (sumi as f32) * (by.d * fp16_to_fp32(bx.d[r]));
            }
        }
        let out_ptr = s.add(r_tile);
        for r in 0..32 {
            *out_ptr.add(r) = sumf[r];
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,f16c,fma")]
unsafe fn gemv_tq2_3bit_32x8_q8_k_avx2(
    nb: usize,
    s: *mut f32,
    x: &[BlockTq2_3Bitx32],
    y: &[BlockQ8K],
    nc: usize,
) {
    use core::arch::x86_64::*;

    let m07 = _mm256_set1_epi8(0x07);
    let m03 = _mm256_set1_epi8(0x03);
    let m04 = _mm256_set1_epi8(0x04);
    let m01 = _mm256_set1_epi8(0x01);
    let m06 = _mm256_set1_epi8(0x06);

    std::thread_local! {
        static TL_LUTS: core::cell::RefCell<(Vec<[i8; 16]>, Vec<[i8; 16]>)> =
            const { core::cell::RefCell::new((Vec::new(), Vec::new())) };
    }

    TL_LUTS.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (ref mut luts0, ref mut luts1) = *guard;
        let needed = nb * 128;
        if luts0.len() < needed {
            luts0.resize(needed, [0i8; 16]);
            luts1.resize(needed, [0i8; 16]);
        }

        for (b, by) in y.iter().enumerate() {
            let base = b * 128;
            for p in 0..128usize {
                let x0 = by.qs[p * 2];
                let x1 = by.qs[p * 2 + 1];
                luts0[base + p] = [0, 0, 0, x0, -x0, -x0, -x0, x0, 0, 0, 0, 0, 0, 0, 0, 0];
                luts1[base + p] = [0, x1, -x1, 0, 0, x1, -x1, -x1, 0, 0, 0, 0, 0, 0, 0, 0];
            }
        }

        for (tile_idx, r_tile) in (0..nc).step_by(32).enumerate() {
            let mut sumf0 = _mm256_setzero_ps();
            let mut sumf1 = _mm256_setzero_ps();
            let mut sumf2 = _mm256_setzero_ps();
            let mut sumf3 = _mm256_setzero_ps();

            for b in 0..nb {
                let by = &y[b];
                let bx = &x[tile_idx * nb + b];
                let lut_b_base = b * 128;

                let mut acc_b0 = _mm256_setzero_si256();
                let mut acc_b1 = _mm256_setzero_si256();
                let mut acc_b2 = _mm256_setzero_si256();
                let mut acc_b3 = _mm256_setzero_si256();

                for g in 0..16usize {
                    let v0 = _mm256_loadu_si256(bx.qs[g].as_ptr() as *const __m256i);
                    let v1 = _mm256_loadu_si256(bx.qs[g].as_ptr().add(32) as *const __m256i);
                    let v2 = _mm256_loadu_si256(bx.qs[g].as_ptr().add(64) as *const __m256i);

                    let codes = [
                        _mm256_and_si256(v0, m07),
                        _mm256_and_si256(_mm256_srli_epi16(v0, 3), m07),
                        _mm256_or_si256(
                            _mm256_and_si256(_mm256_srli_epi16(v0, 6), m03),
                            _mm256_and_si256(_mm256_slli_epi16(v1, 2), m04),
                        ),
                        _mm256_and_si256(_mm256_srli_epi16(v1, 1), m07),
                        _mm256_and_si256(_mm256_srli_epi16(v1, 4), m07),
                        _mm256_or_si256(
                            _mm256_and_si256(_mm256_srli_epi16(v1, 7), m01),
                            _mm256_and_si256(_mm256_slli_epi16(v2, 1), m06),
                        ),
                        _mm256_and_si256(_mm256_srli_epi16(v2, 2), m07),
                        _mm256_and_si256(_mm256_srli_epi16(v2, 5), m07),
                    ];

                    let mut acc16_lo = _mm256_setzero_si256();
                    let mut acc16_hi = _mm256_setzero_si256();
                    let lut_g_base = lut_b_base + g * 8;

                    for p in 0..8usize {
                        let lut0 = _mm256_broadcastsi128_si256(_mm_loadu_si128(
                            luts0.get_unchecked(lut_g_base + p).as_ptr() as *const __m128i,
                        ));
                        let lut1 = _mm256_broadcastsi128_si256(_mm_loadu_si128(
                            luts1.get_unchecked(lut_g_base + p).as_ptr() as *const __m128i,
                        ));
                        let c = codes[p];
                        let val0 = _mm256_shuffle_epi8(lut0, c);
                        let val1 = _mm256_shuffle_epi8(lut1, c);

                        acc16_lo = _mm256_add_epi16(
                            acc16_lo,
                            _mm256_cvtepi8_epi16(_mm256_castsi256_si128(val0)),
                        );
                        acc16_hi = _mm256_add_epi16(
                            acc16_hi,
                            _mm256_cvtepi8_epi16(_mm256_extracti128_si256(val0, 1)),
                        );
                        acc16_lo = _mm256_add_epi16(
                            acc16_lo,
                            _mm256_cvtepi8_epi16(_mm256_castsi256_si128(val1)),
                        );
                        acc16_hi = _mm256_add_epi16(
                            acc16_hi,
                            _mm256_cvtepi8_epi16(_mm256_extracti128_si256(val1, 1)),
                        );
                    }

                    acc_b0 = _mm256_add_epi32(
                        acc_b0,
                        _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_lo)),
                    );
                    acc_b1 = _mm256_add_epi32(
                        acc_b1,
                        _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_lo, 1)),
                    );
                    acc_b2 = _mm256_add_epi32(
                        acc_b2,
                        _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_hi)),
                    );
                    acc_b3 = _mm256_add_epi32(
                        acc_b3,
                        _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_hi, 1)),
                    );
                }

                let yd = _mm256_set1_ps(by.d);
                let d0 = _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr() as *const __m128i)), yd);
                let d1 = _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(8) as *const __m128i)), yd);
                let d2 = _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(16) as *const __m128i)), yd);
                let d3 = _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(24) as *const __m128i)), yd);

                sumf0 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(acc_b0), d0, sumf0);
                sumf1 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(acc_b1), d1, sumf1);
                sumf2 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(acc_b2), d2, sumf2);
                sumf3 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(acc_b3), d3, sumf3);
            }

            let out_ptr = s.add(r_tile);
            _mm256_storeu_ps(out_ptr, sumf0);
            _mm256_storeu_ps(out_ptr.add(8), sumf1);
            _mm256_storeu_ps(out_ptr.add(16), sumf2);
            _mm256_storeu_ps(out_ptr.add(24), sumf3);
        }
    });
}

/// GEMM `nr x nc` sobre bloques `BlockTq2_3Bitx32` (`32 filas`, `1.56 bpw`) × `nr` tokens en `BlockQ8Kx4`.
///
/// # Safety
/// `s`, `vx` y `vy` deben apuntar a buffers válidos según `n`, `bs` (en floats), `nr` y `nc`.
#[no_mangle]
pub unsafe extern "C" fn ternario_gemm_tq2_3bit_32x8_q8_K(
    n: c_int,
    s: *mut f32,
    bs: usize,
    vx: *const u8,
    vy: *const u8,
    nr: c_int,
    nc: c_int,
) {
    let nb = (n as usize) / 256;
    let nr = nr as usize;
    let nc = nc as usize;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_3Bitx32, (nc / 32) * nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8Kx4, (nr / 4) * nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() && std::is_x86_feature_detected!("f16c") && ternario_core::has_fma()
    {
        gemm_tq2_3bit_32x8_q8_k_avx2(nb, s, bs, x, y, nr, nc);
        return;
    }

    for tg in 0..(nr / 4) {
        let y_grp = &y[tg * nb..(tg + 1) * nb];
        for (tile_idx, r_tile) in (0..nc).step_by(32).enumerate() {
            let mut sumf = [[0.0f32; 32]; 4];
            for b in 0..nb {
                let by = &y_grp[b];
                let bx = &x[tile_idx * nb + b];
                let mut yt = [[0i8; 256]; 4];
                for k in 0..32usize {
                    let src = by.qs.as_ptr().add(k * 32);
                    let off = k * 8;
                    for tok in 0..4 {
                        core::ptr::copy_nonoverlapping(
                            src.add(tok * 8),
                            yt[tok].as_mut_ptr().add(off),
                            8,
                        );
                    }
                }
                for r in 0..32 {
                    let xd = fp16_to_fp32(bx.d[r]);
                    let mut sumi = [0i32; 4];
                    for g in 0..16usize {
                        let p24 = (bx.qs[g][r] as u32)
                            | ((bx.qs[g][32 + r] as u32) << 8)
                            | ((bx.qs[g][64 + r] as u32) << 16);
                        for p in 0..8usize {
                            let code = ((p24 >> (p * 3)) & 0x07) as u8;
                            let (t0, t1) = ternario_core::decode_pair_3bit_single(code);
                            for tok in 0..4 {
                                sumi[tok] += (t0 as i32) * (yt[tok][g * 16 + p * 2] as i32)
                                    + (t1 as i32) * (yt[tok][g * 16 + p * 2 + 1] as i32);
                            }
                        }
                    }
                    for tok in 0..4 {
                        sumf[tok][r] += (sumi[tok] as f32) * (by.d[tok] * xd);
                    }
                }
            }
            for tok in 0..4 {
                let out_ptr = s.add((tg * 4 + tok) * bs + r_tile);
                for r in 0..32 {
                    *out_ptr.add(r) = sumf[tok][r];
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,f16c,fma")]
unsafe fn gemm_tq2_3bit_32x8_q8_k_avx2(
    nb: usize,
    s: *mut f32,
    bs: usize,
    x: &[BlockTq2_3Bitx32],
    y: &[BlockQ8Kx4],
    nr: usize,
    nc: usize,
) {
    use core::arch::x86_64::*;

    let m07 = _mm256_set1_epi8(0x07);
    let m03 = _mm256_set1_epi8(0x03);
    let m04 = _mm256_set1_epi8(0x04);
    let m01 = _mm256_set1_epi8(0x01);
    let m06 = _mm256_set1_epi8(0x06);

    // LUTs para decodificar cada código 0..7 directamente a (t0 + 1) y (t1 + 1) ∈ {0, 1, 2} (u8)
    // 0:(0,0)->(1,1), 1:(0,+1)->(1,2), 2:(0,-1)->(1,0), 3:(+1,0)->(2,1),
    // 4:(-1,0)->(0,1), 5:(-1,+1)->(0,2), 6:(-1,-1)->(0,0), 7:(+1,-1)->(2,0)
    let lut_u0_128 = _mm_setr_epi8(1, 1, 1, 2, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0);
    let lut_u1_128 = _mm_setr_epi8(1, 2, 0, 1, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
    let lut_u0 = _mm256_broadcastsi128_si256(lut_u0_128);
    let lut_u1 = _mm256_broadcastsi128_si256(lut_u1_128);

    // En stack: por cada bloque `b` en `0..nb` y cada token `0..4`, guardamos los 128 pares `[x0, x1]`
    // empaquetados como `i16` (`128 * 4 * 2 = 1024 bytes` por bloque) + `sum_y` (`[i32; 4]`).
    std::thread_local! {
        static TL_GEMM_Y: core::cell::RefCell<(Vec<[i16; 128]>, Vec<[i32; 4]>)> =
            const { core::cell::RefCell::new((Vec::new(), Vec::new())) };
    }

    TL_GEMM_Y.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (ref mut y_pairs, ref mut y_sums) = *guard;
        if y_pairs.len() < 4 * nb {
            y_pairs.resize(4 * nb, [0i16; 128]);
            y_sums.resize(nb, [0i32; 4]);
        }

        for tg in 0..(nr / 4) {
            let y_grp = &y[tg * nb..(tg + 1) * nb];

            for (b, by) in y_grp.iter().enumerate() {
                let yp = by.qs.as_ptr();
                let mut sums = [0i32; 4];
                for k in 0..32usize {
                    let src = yp.add(k * 32);
                    for tok in 0..4usize {
                        let tok_src = src.add(tok * 8);
                        let dst = y_pairs[tok * nb + b].as_mut_ptr().add(k * 4);
                        for p in 0..4usize {
                            let x0 = *tok_src.add(p * 2);
                            let x1 = *tok_src.add(p * 2 + 1);
                            sums[tok] += (x0 as i32) + (x1 as i32);
                            *dst.add(p) = ((x0 as u8 as u16) | ((x1 as u8 as u16) << 8)) as i16;
                        }
                    }
                }
                y_sums[b] = sums;
            }

            for (tile_idx, r_tile) in (0..nc).step_by(32).enumerate() {
                let mut sumf0 = [_mm256_setzero_ps(); 4];
                let mut sumf1 = [_mm256_setzero_ps(); 4];
                let mut sumf2 = [_mm256_setzero_ps(); 4];
                let mut sumf3 = [_mm256_setzero_ps(); 4];

                for b in 0..nb {
                    let by = &y_grp[b];
                    let bx = &x[tile_idx * nb + b];
                    let bias = y_sums[b];

                    let mut acc_b0 = [_mm256_setzero_si256(); 4];
                    let mut acc_b1 = [_mm256_setzero_si256(); 4];
                    let mut acc_b2 = [_mm256_setzero_si256(); 4];
                    let mut acc_b3 = [_mm256_setzero_si256(); 4];

                    for g in 0..16usize {
                        let v0 = _mm256_loadu_si256(bx.qs[g].as_ptr() as *const __m256i);
                        let v1 = _mm256_loadu_si256(bx.qs[g].as_ptr().add(32) as *const __m256i);
                        let v2 = _mm256_loadu_si256(bx.qs[g].as_ptr().add(64) as *const __m256i);

                        let codes = [
                            _mm256_and_si256(v0, m07),
                            _mm256_and_si256(_mm256_srli_epi16(v0, 3), m07),
                            _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16(v0, 6), m03),
                                _mm256_and_si256(_mm256_slli_epi16(v1, 2), m04),
                            ),
                            _mm256_and_si256(_mm256_srli_epi16(v1, 1), m07),
                            _mm256_and_si256(_mm256_srli_epi16(v1, 4), m07),
                            _mm256_or_si256(
                                _mm256_and_si256(_mm256_srli_epi16(v1, 7), m01),
                                _mm256_and_si256(_mm256_slli_epi16(v2, 1), m06),
                            ),
                            _mm256_and_si256(_mm256_srli_epi16(v2, 2), m07),
                            _mm256_and_si256(_mm256_srli_epi16(v2, 5), m07),
                        ];

                        let mut acc16_lo = [_mm256_setzero_si256(); 4];
                        let mut acc16_hi = [_mm256_setzero_si256(); 4];

                        for p in 0..8usize {
                            let c = codes[p];
                            let u0 = _mm256_shuffle_epi8(lut_u0, c);
                            let u1 = _mm256_shuffle_epi8(lut_u1, c);
                            // `unpacklo/hi_epi8` intercala (u0, u1) por fila:
                            // u_lo = [r0..r7 (lane0), r16..r23 (lane1)]
                            // u_hi = [r8..r15 (lane0), r24..r31 (lane1)]
                            let u_lo = _mm256_unpacklo_epi8(u0, u1);
                            let u_hi = _mm256_unpackhi_epi8(u0, u1);
                            let pair_idx = g * 8 + p;

                            for tok in 0..4usize {
                                let x01 = _mm256_set1_epi16(
                                    *y_pairs[tok * nb + b].get_unchecked(pair_idx),
                                );
                                acc16_lo[tok] =
                                    _mm256_add_epi16(acc16_lo[tok], _mm256_maddubs_epi16(u_lo, x01));
                                acc16_hi[tok] =
                                    _mm256_add_epi16(acc16_hi[tok], _mm256_maddubs_epi16(u_hi, x01));
                            }
                        }

                        // Orden de filas en acc16_lo/hi:
                        // acc16_lo[0..127] = r0..r7, acc16_lo[128..255] = r16..r23
                        // acc16_hi[0..127] = r8..r15, acc16_hi[128..255] = r24..r31
                        for tok in 0..4usize {
                            acc_b0[tok] = _mm256_add_epi32(
                                acc_b0[tok],
                                _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_lo[tok])),
                            );
                            acc_b1[tok] = _mm256_add_epi32(
                                acc_b1[tok],
                                _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_hi[tok])),
                            );
                            acc_b2[tok] = _mm256_add_epi32(
                                acc_b2[tok],
                                _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_lo[tok], 1)),
                            );
                            acc_b3[tok] = _mm256_add_epi32(
                                acc_b3[tok],
                                _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_hi[tok], 1)),
                            );
                        }
                    }

                    let d_raw0 = _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr() as *const __m128i));
                    let d_raw1 =
                        _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(8) as *const __m128i));
                    let d_raw2 =
                        _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(16) as *const __m128i));
                    let d_raw3 =
                        _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(24) as *const __m128i));

                    for tok in 0..4usize {
                        let v_bias = _mm256_set1_epi32(bias[tok]);
                        let yd = _mm256_set1_ps(by.d[tok]);
                        sumf0[tok] = _mm256_fmadd_ps(
                            _mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b0[tok], v_bias)),
                            _mm256_mul_ps(d_raw0, yd),
                            sumf0[tok],
                        );
                        sumf1[tok] = _mm256_fmadd_ps(
                            _mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b1[tok], v_bias)),
                            _mm256_mul_ps(d_raw1, yd),
                            sumf1[tok],
                        );
                        sumf2[tok] = _mm256_fmadd_ps(
                            _mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b2[tok], v_bias)),
                            _mm256_mul_ps(d_raw2, yd),
                            sumf2[tok],
                        );
                        sumf3[tok] = _mm256_fmadd_ps(
                            _mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b3[tok], v_bias)),
                            _mm256_mul_ps(d_raw3, yd),
                            sumf3[tok],
                        );
                    }
                }

                for tok in 0..4usize {
                    let out_ptr = s.add((tg * 4 + tok) * bs + r_tile);
                    _mm256_storeu_ps(out_ptr, sumf0[tok]);
                    _mm256_storeu_ps(out_ptr.add(8), sumf1[tok]);
                    _mm256_storeu_ps(out_ptr.add(16), sumf2[tok]);
                    _mm256_storeu_ps(out_ptr.add(24), sumf3[tok]);
                }
            }
        }
    });
}

/// Reorganiza `nrows` filas (`nrows % 32 == 0`) de `block_tq2_0` a `BlockTq2_0x32` (100% lossless).
///
/// # Safety
/// `dst` y `src` deben tener espacio para `(nrows / 32) * nb * 2112` bytes.
#[no_mangle]
pub unsafe extern "C" fn ternario_repack_tq2_0_32x8(
    nrows: c_int,
    nb: c_int,
    dst: *mut u8,
    src: *const u8,
) {
    let nrows = nrows as usize;
    let nb = nb as usize;
    let src_b = core::slice::from_raw_parts(src as *const BlockTq2_0, nrows * nb);
    let dst_b = core::slice::from_raw_parts_mut(dst as *mut BlockTq2_0x32, (nrows / 32) * nb);

    for (tile_idx, r_tile) in (0..nrows).step_by(32).enumerate() {
        for b in 0..nb {
            let out = &mut dst_b[tile_idx * nb + b];
            for r in 0..32 {
                let bx = &src_b[(r_tile + r) * nb + b];
                out.d[r] = bx.d;
                for k in 0..64usize {
                    out.qs[k][r] = bx.qs[k];
                }
            }
        }
    }
}

/// GEMV `1 x nc` lossless sobre `BlockTq2_0x32` (`32 filas`, `2.06 bpw`) × 1 token `BlockQ8K`.
///
/// # Safety
/// `s`, `vx` y `vy` deben apuntar a buffers válidos según `n`, `nc` (múltiplo de 32) y `nr == 1`.
#[no_mangle]
pub unsafe extern "C" fn ternario_gemv_tq2_0_32x8_q8_K(
    n: c_int,
    s: *mut f32,
    _bs: usize,
    vx: *const u8,
    vy: *const u8,
    _nr: c_int,
    nc: c_int,
) {
    let nb = (n as usize) / 256;
    let nc = nc as usize;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_0x32, (nc / 32) * nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8K, nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() && std::is_x86_feature_detected!("f16c") && ternario_core::has_fma()
    {
        gemv_tq2_0_32x8_q8_k_avx2(nb, s, x, y, nc);
        return;
    }

    for (tile_idx, r_tile) in (0..nc).step_by(32).enumerate() {
        let mut sumf = [0.0f32; 32];
        for b in 0..nb {
            let by = &y[b];
            let bx = &x[tile_idx * nb + b];
            for r in 0..32 {
                let mut sumi = 0i32;
                for j in (0..64).step_by(32) {
                    for l in 0..4 {
                        for k in 0..32 {
                            let q = (((bx.qs[j + k][r] >> (l * 2)) & 3) as i32) - 1;
                            sumi += (by.qs[j * 4 + l * 32 + k] as i32) * q;
                        }
                    }
                }
                sumf[r] += (sumi as f32) * (by.d * fp16_to_fp32(bx.d[r]));
            }
        }
        let out_ptr = s.add(r_tile);
        for r in 0..32 {
            *out_ptr.add(r) = sumf[r];
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,f16c,fma")]
unsafe fn gemv_tq2_0_32x8_q8_k_avx2(
    nb: usize,
    s: *mut f32,
    x: &[BlockTq2_0x32],
    y: &[BlockQ8K],
    nc: usize,
) {
    use core::arch::x86_64::*;

    let m03 = _mm256_set1_epi8(0x03);

    std::thread_local! {
        static TL_2B_Y: core::cell::RefCell<(Vec<[i16; 128]>, Vec<i32>)> =
            const { core::cell::RefCell::new((Vec::new(), Vec::new())) };
    }

    TL_2B_Y.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (ref mut y_pairs, ref mut y_sums) = *guard;
        if y_pairs.len() < nb {
            y_pairs.resize(nb, [0i16; 128]);
            y_sums.resize(nb, 0i32);
        }

        // Empaquetamos `y` por pares `(y[e], y[e+1])` según el orden de `block_tq2_0`:
        // j in {0, 32}, l in 0..4, k in (0..32).step_by(2) -> 4 * 16 * 2 = 128 pares
        for (b, by) in y.iter().enumerate() {
            let mut sum_y = 0i32;
            let mut idx = 0usize;
            for j in (0..64).step_by(32) {
                for l in 0..4 {
                    for k in (0..32).step_by(2) {
                        let e0 = j * 4 + l * 32 + k;
                        let x0 = by.qs[e0];
                        let x1 = by.qs[e0 + 1];
                        sum_y += (x0 as i32) + (x1 as i32);
                        y_pairs[b][idx] = ((x0 as u8 as u16) | ((x1 as u8 as u16) << 8)) as i16;
                        idx += 1;
                    }
                }
            }
            y_sums[b] = sum_y;
        }

        for (tile_idx, r_tile) in (0..nc).step_by(32).enumerate() {
            let mut sumf0 = _mm256_setzero_ps();
            let mut sumf1 = _mm256_setzero_ps();
            let mut sumf2 = _mm256_setzero_ps();
            let mut sumf3 = _mm256_setzero_ps();

            for b in 0..nb {
                let by = &y[b];
                let bx = &x[tile_idx * nb + b];
                let bias = _mm256_set1_epi32(y_sums[b]);

                let mut acc_b0 = _mm256_setzero_si256();
                let mut acc_b1 = _mm256_setzero_si256();
                let mut acc_b2 = _mm256_setzero_si256();
                let mut acc_b3 = _mm256_setzero_si256();

                let mut pair_idx = 0usize;
                for j in (0..64).step_by(32) {
                    macro_rules! run_lane_gemv {
                        ($shift:expr) => {{
                            let mut acc16_lo = _mm256_setzero_si256();
                            let mut acc16_hi = _mm256_setzero_si256();

                            for k in (0..32).step_by(2) {
                                let q0 = _mm256_loadu_si256(bx.qs[j + k].as_ptr() as *const __m256i);
                                let q1 = _mm256_loadu_si256(bx.qs[j + k + 1].as_ptr() as *const __m256i);
                                let u0 = _mm256_and_si256(_mm256_srli_epi16(q0, $shift), m03);
                                let u1 = _mm256_and_si256(_mm256_srli_epi16(q1, $shift), m03);

                                let u_lo = _mm256_unpacklo_epi8(u0, u1);
                                let u_hi = _mm256_unpackhi_epi8(u0, u1);
                                let x01 = _mm256_set1_epi16(*y_pairs[b].get_unchecked(pair_idx));
                                pair_idx += 1;

                                acc16_lo = _mm256_add_epi16(acc16_lo, _mm256_maddubs_epi16(u_lo, x01));
                                acc16_hi = _mm256_add_epi16(acc16_hi, _mm256_maddubs_epi16(u_hi, x01));
                            }

                            acc_b0 = _mm256_add_epi32(
                                acc_b0,
                                _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_lo)),
                            );
                            acc_b1 = _mm256_add_epi32(
                                acc_b1,
                                _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_hi)),
                            );
                            acc_b2 = _mm256_add_epi32(
                                acc_b2,
                                _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_lo, 1)),
                            );
                            acc_b3 = _mm256_add_epi32(
                                acc_b3,
                                _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_hi, 1)),
                            );
                        }};
                    }
                    run_lane_gemv!(0);
                    run_lane_gemv!(2);
                    run_lane_gemv!(4);
                    run_lane_gemv!(6);
                }

                let yd = _mm256_set1_ps(by.d);
                let d0 = _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr() as *const __m128i)), yd);
                let d1 = _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(8) as *const __m128i)), yd);
                let d2 = _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(16) as *const __m128i)), yd);
                let d3 = _mm256_mul_ps(_mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(24) as *const __m128i)), yd);

                sumf0 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b0, bias)), d0, sumf0);
                sumf1 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b1, bias)), d1, sumf1);
                sumf2 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b2, bias)), d2, sumf2);
                sumf3 = _mm256_fmadd_ps(_mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b3, bias)), d3, sumf3);
            }

            let out_ptr = s.add(r_tile);
            _mm256_storeu_ps(out_ptr, sumf0);
            _mm256_storeu_ps(out_ptr.add(8), sumf1);
            _mm256_storeu_ps(out_ptr.add(16), sumf2);
            _mm256_storeu_ps(out_ptr.add(24), sumf3);
        }
    });
}

/// GEMM `nr x nc` lossless sobre `BlockTq2_0x32` (`32 filas`) × `nr` tokens en `BlockQ8Kx4`.
///
/// # Safety
/// `s`, `vx` y `vy` deben apuntar a buffers válidos según `n`, `bs` (en floats), `nr` y `nc`.
#[no_mangle]
pub unsafe extern "C" fn ternario_gemm_tq2_0_32x8_q8_K(
    n: c_int,
    s: *mut f32,
    bs: usize,
    vx: *const u8,
    vy: *const u8,
    nr: c_int,
    nc: c_int,
) {
    let nb = (n as usize) / 256;
    let nr = nr as usize;
    let nc = nc as usize;
    let x = core::slice::from_raw_parts(vx as *const BlockTq2_0x32, (nc / 32) * nb);
    let y = core::slice::from_raw_parts(vy as *const BlockQ8Kx4, (nr / 4) * nb);

    #[cfg(target_arch = "x86_64")]
    if ternario_core::has_avx2() && std::is_x86_feature_detected!("f16c") && ternario_core::has_fma()
    {
        gemm_tq2_0_32x8_q8_k_avx2(nb, s, bs, x, y, nr, nc);
        return;
    }

    for tg in 0..(nr / 4) {
        let y_grp = &y[tg * nb..(tg + 1) * nb];
        for (tile_idx, r_tile) in (0..nc).step_by(32).enumerate() {
            let mut sumf = [[0.0f32; 32]; 4];
            for b in 0..nb {
                let by = &y_grp[b];
                let bx = &x[tile_idx * nb + b];
                let mut yt = [[0i8; 256]; 4];
                for k in 0..32usize {
                    let src = by.qs.as_ptr().add(k * 32);
                    let off = k * 8;
                    for tok in 0..4 {
                        core::ptr::copy_nonoverlapping(src.add(tok * 8), yt[tok].as_mut_ptr().add(off), 8);
                    }
                }
                for r in 0..32 {
                    let xd = fp16_to_fp32(bx.d[r]);
                    let mut sumi = [0i32; 4];
                    for j in (0..64).step_by(32) {
                        for l in 0..4 {
                            for k in 0..32 {
                                let q = (((bx.qs[j + k][r] >> (l * 2)) & 3) as i32) - 1;
                                let e = j * 4 + l * 32 + k;
                                for tok in 0..4 {
                                    sumi[tok] += (yt[tok][e] as i32) * q;
                                }
                            }
                        }
                    }
                    for tok in 0..4 {
                        sumf[tok][r] += (sumi[tok] as f32) * (by.d[tok] * xd);
                    }
                }
            }
            for tok in 0..4 {
                let out_ptr = s.add((tg * 4 + tok) * bs + r_tile);
                for r in 0..32 {
                    *out_ptr.add(r) = sumf[tok][r];
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,f16c,fma")]
unsafe fn gemm_tq2_0_32x8_q8_k_avx2(
    nb: usize,
    s: *mut f32,
    bs: usize,
    x: &[BlockTq2_0x32],
    y: &[BlockQ8Kx4],
    nr: usize,
    nc: usize,
) {
    use core::arch::x86_64::*;

    let m03 = _mm256_set1_epi8(0x03);

    std::thread_local! {
        static TL_2B_GEMM: core::cell::RefCell<(Vec<[i16; 128]>, Vec<[i32; 4]>)> =
            const { core::cell::RefCell::new((Vec::new(), Vec::new())) };
    }

    TL_2B_GEMM.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (ref mut y_pairs, ref mut y_sums) = *guard;
        if y_pairs.len() < 4 * nb {
            y_pairs.resize(4 * nb, [0i16; 128]);
            y_sums.resize(nb, [0i32; 4]);
        }

        for tg in 0..(nr / 4) {
            let y_grp = &y[tg * nb..(tg + 1) * nb];

            for (b, by) in y_grp.iter().enumerate() {
                let yp = by.qs.as_ptr();
                let mut yt = [[0i8; 256]; 4];
                for k in 0..32usize {
                    let src = yp.add(k * 32);
                    let off = k * 8;
                    for tok in 0..4usize {
                        core::ptr::copy_nonoverlapping(src.add(tok * 8), yt[tok].as_mut_ptr().add(off), 8);
                    }
                }
                let mut sums = [0i32; 4];
                for tok in 0..4usize {
                    let mut idx = 0usize;
                    for j in (0..64).step_by(32) {
                        for l in 0..4 {
                            for k in (0..32).step_by(2) {
                                let e0 = j * 4 + l * 32 + k;
                                let x0 = yt[tok][e0];
                                let x1 = yt[tok][e0 + 1];
                                sums[tok] += (x0 as i32) + (x1 as i32);
                                y_pairs[tok * nb + b][idx] =
                                    ((x0 as u8 as u16) | ((x1 as u8 as u16) << 8)) as i16;
                                idx += 1;
                            }
                        }
                    }
                }
                y_sums[b] = sums;
            }

            for (tile_idx, r_tile) in (0..nc).step_by(32).enumerate() {
                let mut sumf0 = [_mm256_setzero_ps(); 4];
                let mut sumf1 = [_mm256_setzero_ps(); 4];
                let mut sumf2 = [_mm256_setzero_ps(); 4];
                let mut sumf3 = [_mm256_setzero_ps(); 4];

                for b in 0..nb {
                    let by = &y_grp[b];
                    let bx = &x[tile_idx * nb + b];
                    let bias = y_sums[b];

                    let mut acc_b0 = [_mm256_setzero_si256(); 4];
                    let mut acc_b1 = [_mm256_setzero_si256(); 4];
                    let mut acc_b2 = [_mm256_setzero_si256(); 4];
                    let mut acc_b3 = [_mm256_setzero_si256(); 4];

                    let mut pair_idx = 0usize;
                    for j in (0..64).step_by(32) {
                        macro_rules! run_lane_gemm {
                            ($shift:expr) => {{
                                let mut acc16_lo = [_mm256_setzero_si256(); 4];
                                let mut acc16_hi = [_mm256_setzero_si256(); 4];

                                for k in (0..32).step_by(2) {
                                    let q0 = _mm256_loadu_si256(bx.qs[j + k].as_ptr() as *const __m256i);
                                    let q1 = _mm256_loadu_si256(bx.qs[j + k + 1].as_ptr() as *const __m256i);
                                    let u0 = _mm256_and_si256(_mm256_srli_epi16(q0, $shift), m03);
                                    let u1 = _mm256_and_si256(_mm256_srli_epi16(q1, $shift), m03);

                                    let u_lo = _mm256_unpacklo_epi8(u0, u1);
                                    let u_hi = _mm256_unpackhi_epi8(u0, u1);

                                    for tok in 0..4usize {
                                        let x01 = _mm256_set1_epi16(
                                            *y_pairs[tok * nb + b].get_unchecked(pair_idx),
                                        );
                                        acc16_lo[tok] = _mm256_add_epi16(
                                            acc16_lo[tok],
                                            _mm256_maddubs_epi16(u_lo, x01),
                                        );
                                        acc16_hi[tok] = _mm256_add_epi16(
                                            acc16_hi[tok],
                                            _mm256_maddubs_epi16(u_hi, x01),
                                        );
                                    }
                                    pair_idx += 1;
                                }

                                for tok in 0..4usize {
                                    acc_b0[tok] = _mm256_add_epi32(
                                        acc_b0[tok],
                                        _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_lo[tok])),
                                    );
                                    acc_b1[tok] = _mm256_add_epi32(
                                        acc_b1[tok],
                                        _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_hi[tok])),
                                    );
                                    acc_b2[tok] = _mm256_add_epi32(
                                        acc_b2[tok],
                                        _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_lo[tok], 1)),
                                    );
                                    acc_b3[tok] = _mm256_add_epi32(
                                        acc_b3[tok],
                                        _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_hi[tok], 1)),
                                    );
                                }
                            }};
                        }
                        run_lane_gemm!(0);
                        run_lane_gemm!(2);
                        run_lane_gemm!(4);
                        run_lane_gemm!(6);
                    }

                    let d_raw0 = _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr() as *const __m128i));
                    let d_raw1 = _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(8) as *const __m128i));
                    let d_raw2 = _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(16) as *const __m128i));
                    let d_raw3 = _mm256_cvtph_ps(_mm_loadu_si128(bx.d.as_ptr().add(24) as *const __m128i));

                    for tok in 0..4usize {
                        let v_bias = _mm256_set1_epi32(bias[tok]);
                        let yd = _mm256_set1_ps(by.d[tok]);
                        sumf0[tok] = _mm256_fmadd_ps(
                            _mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b0[tok], v_bias)),
                            _mm256_mul_ps(d_raw0, yd),
                            sumf0[tok],
                        );
                        sumf1[tok] = _mm256_fmadd_ps(
                            _mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b1[tok], v_bias)),
                            _mm256_mul_ps(d_raw1, yd),
                            sumf1[tok],
                        );
                        sumf2[tok] = _mm256_fmadd_ps(
                            _mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b2[tok], v_bias)),
                            _mm256_mul_ps(d_raw2, yd),
                            sumf2[tok],
                        );
                        sumf3[tok] = _mm256_fmadd_ps(
                            _mm256_cvtepi32_ps(_mm256_sub_epi32(acc_b3[tok], v_bias)),
                            _mm256_mul_ps(d_raw3, yd),
                            sumf3[tok],
                        );
                    }
                }

                for tok in 0..4usize {
                    let out_ptr = s.add((tg * 4 + tok) * bs + r_tile);
                    _mm256_storeu_ps(out_ptr, sumf0[tok]);
                    _mm256_storeu_ps(out_ptr.add(8), sumf1[tok]);
                    _mm256_storeu_ps(out_ptr.add(16), sumf2[tok]);
                    _mm256_storeu_ps(out_ptr.add(24), sumf3[tok]);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tq2_0_avx2_matches_scalar_exact() {
        let x = [
            BlockTq2_0 {
                qs: [0x24; 64], // 00 (-1), 01 (0), 10 (+1), 00 (-1)
                d: 0x3C00,      // 1.0 in fp16
            },
            BlockTq2_0 {
                qs: [0x64; 64], // 00 (-1), 01 (0), 10 (+1), 01 (0)
                d: 0x3800,      // 0.5 in fp16
            },
        ];
        let mut y = [BlockQ8K {
            d: 0.25,
            qs: [0; 256],
            bsums: [0; 16],
        }; 2];
        for (i, v) in y[0].qs.iter_mut().enumerate() {
            *v = ((i as i32 % 127) - 63) as i8;
        }
        for (i, v) in y[1].qs.iter_mut().enumerate() {
            *v = (((i as i32 * 7) % 127) - 63) as i8;
        }

        let scalar = vec_dot_tq2_0_q8_k_scalar(&x, &y);
        let mut ffi_out = 0.0f32;
        unsafe {
            ternario_vec_dot_tq2_0_q8_K(
                512,
                &mut ffi_out,
                x.as_ptr() as *const u8,
                y.as_ptr() as *const u8,
            );
        }
        assert!((scalar - ffi_out).abs() < 1e-5, "scalar={} ffi={}", scalar, ffi_out);
    }

    #[test]
    fn tq2_0_8x8_repack_and_gemm_matches_scalar() {
        const NR: usize = 8;
        const NC: usize = 4;
        const NB: usize = 2; // n = 512
        let mut src = [BlockTq2_0 { qs: [0x24; 64], d: 0x3C00 }; NR * NB];
        for (i, b) in src.iter_mut().enumerate() {
            b.qs[0] = if i % 2 == 0 { 0x64 } else { 0x24 };
            b.d = if i % 3 == 0 { 0x3800 } else { 0x3C00 };
        }
        let mut repacked = [BlockTq2_0 { qs: [0; 64], d: 0 }; NR * NB];
        unsafe {
            ternario_repack_tq2_0_8x8(
                NR as c_int,
                NB as c_int,
                repacked.as_mut_ptr() as *mut u8,
                src.as_ptr() as *const u8,
            );
        }

        let mut y = [BlockQ8K {
            d: 0.25,
            qs: [0; 256],
            bsums: [0; 16],
        }; NC * NB];
        for (i, blk) in y.iter_mut().enumerate() {
            blk.d = 0.125 * ((i + 1) as f32);
            for (k, v) in blk.qs.iter_mut().enumerate() {
                *v = (((k * 5 + i) % 127) as i32 - 63) as i8;
            }
        }

        let mut out = [0.0f32; NR];
        unsafe {
            ternario_gemv_tq2_0_8x8_q8_K(
                (NB * 256) as c_int,
                out.as_mut_ptr(),
                NR,
                repacked.as_ptr() as *const u8,
                y.as_ptr() as *const u8,
                1,
                NR as c_int,
            );
        }

        for r in 0..NR {
            let ref_val = vec_dot_tq2_0_q8_k_scalar(
                &src[r * NB..(r + 1) * NB],
                &y[0..NB],
            );
            let got = out[r];
            assert!(
                (ref_val - got).abs() < 1e-3,
                "mismatch at r={}: ref={} got={}",
                r,
                ref_val,
                got
            );
        }
    }

    #[test]
    fn tq2_3bit_8x8_repack_and_gemv_matches_scalar() {
        const NR: usize = 8;
        const NB: usize = 2;
        // Sin pares (+1, +1): alternamos 0x24 (-1, 0, +1, -1) y 0x55 (0, 0, 0, 0)
        let mut qs_pat = [0x24u8; 64];
        for (k, v) in qs_pat.iter_mut().enumerate() {
            if k % 2 == 1 {
                *v = 0x55;
            }
        }
        let mut src = [BlockTq2_0 { qs: qs_pat, d: 0x3C00 }; NR * NB];
        for (i, b) in src.iter_mut().enumerate() {
            b.qs[0] = if i % 2 == 0 { 0x10 } else { 0x24 };
            b.d = if i % 3 == 0 { 0x3800 } else { 0x3C00 };
        }
        let mut repacked = [BlockTq2_3Bitx8 { d: [0; 8], qs: [[0; 24]; 16] }; (NR / 8) * NB];
        unsafe {
            ternario_repack_tq2_3bit_8x8(
                NR as c_int,
                NB as c_int,
                repacked.as_mut_ptr() as *mut u8,
                src.as_ptr() as *const u8,
            );
        }

        let mut y = [BlockQ8K {
            d: 0.25,
            qs: [0; 256],
            bsums: [0; 16],
        }; NB];
        for (i, blk) in y.iter_mut().enumerate() {
            blk.d = 0.125 * ((i + 1) as f32);
            for (k, v) in blk.qs.iter_mut().enumerate() {
                *v = (((k * 5 + i) % 127) as i32 - 63) as i8;
            }
        }

        let mut out = [0.0f32; NR];
        unsafe {
            ternario_gemv_tq2_3bit_8x8_q8_K(
                (NB * 256) as c_int,
                out.as_mut_ptr(),
                NR,
                repacked.as_ptr() as *const u8,
                y.as_ptr() as *const u8,
                1,
                NR as c_int,
            );
        }

        for r in 0..NR {
            let ref_val = vec_dot_tq2_0_q8_k_scalar(&src[r * NB..(r + 1) * NB], &y[0..NB]);
            let got = out[r];
            assert!(
                (ref_val - got).abs() < 1e-3,
                "3bit mismatch at r={}: ref={} got={}",
                r,
                ref_val,
                got
            );
        }
    }

    #[test]
    fn tq2_3bit_32x8_repack_and_gemv_matches_scalar() {
        const NR: usize = 32;
        const NB: usize = 2;
        let mut qs_pat = [0x24u8; 64];
        for (k, v) in qs_pat.iter_mut().enumerate() {
            if k % 2 == 1 {
                *v = 0x55;
            }
        }
        let mut src = [BlockTq2_0 { qs: qs_pat, d: 0x3C00 }; NR * NB];
        for (i, b) in src.iter_mut().enumerate() {
            b.qs[0] = if i % 2 == 0 { 0x10 } else { 0x24 };
            b.d = if i % 3 == 0 { 0x3800 } else { 0x3C00 };
        }
        let mut repacked = [BlockTq2_3Bitx32 { d: [0; 32], qs: [[0; 96]; 16] }; (NR / 32) * NB];
        unsafe {
            ternario_repack_tq2_3bit_32x8(
                NR as c_int,
                NB as c_int,
                repacked.as_mut_ptr() as *mut u8,
                src.as_ptr() as *const u8,
            );
        }

        let mut y = [BlockQ8K {
            d: 0.25,
            qs: [0; 256],
            bsums: [0; 16],
        }; NB];
        for (i, blk) in y.iter_mut().enumerate() {
            blk.d = 0.125 * ((i + 1) as f32);
            for (k, v) in blk.qs.iter_mut().enumerate() {
                *v = (((k * 5 + i) % 127) as i32 - 63) as i8;
            }
        }

        let mut out = [0.0f32; NR];
        unsafe {
            ternario_gemv_tq2_3bit_32x8_q8_K(
                (NB * 256) as c_int,
                out.as_mut_ptr(),
                NR,
                repacked.as_ptr() as *const u8,
                y.as_ptr() as *const u8,
                1,
                NR as c_int,
            );
        }

        for r in 0..NR {
            let ref_val = vec_dot_tq2_0_q8_k_scalar(&src[r * NB..(r + 1) * NB], &y[0..NB]);
            let got = out[r];
            assert!(
                (ref_val - got).abs() < 1e-3,
                "3bit x32 mismatch at r={}: ref={} got={}",
                r,
                ref_val,
                got
            );
        }
    }

    #[test]
    fn tq2_3bit_32x8_gemm_matches_scalar() {
        const NR: usize = 32;
        const NC: usize = 4;
        const NB: usize = 2;
        let mut qs_pat = [0x24u8; 64];
        for (k, v) in qs_pat.iter_mut().enumerate() {
            if k % 2 == 1 {
                *v = 0x55;
            }
        }
        let mut src = [BlockTq2_0 { qs: qs_pat, d: 0x3C00 }; NR * NB];
        for (i, b) in src.iter_mut().enumerate() {
            b.qs[0] = if i % 2 == 0 { 0x10 } else { 0x24 };
            b.d = if i % 3 == 0 { 0x3800 } else { 0x3C00 };
        }
        let mut repacked = [BlockTq2_3Bitx32 { d: [0; 32], qs: [[0; 96]; 16] }; (NR / 32) * NB];
        unsafe {
            ternario_repack_tq2_3bit_32x8(
                NR as c_int,
                NB as c_int,
                repacked.as_mut_ptr() as *mut u8,
                src.as_ptr() as *const u8,
            );
        }

        let mut y_plain = [BlockQ8K {
            d: 0.25,
            qs: [0; 256],
            bsums: [0; 16],
        }; NC * NB];
        let mut y_x4 = [BlockQ8Kx4 {
            d: [0.0; 4],
            qs: [0; 1024],
            bsums: [0; 64],
        }; NB];

        for b in 0..NB {
            for tok in 0..NC {
                let d = 0.125 * ((b + tok + 1) as f32);
                y_plain[tok * NB + b].d = d;
                y_x4[b].d[tok] = d;
                for k in 0..256 {
                    let v = (((k * 5 + b + tok * 3) % 127) as i32 - 63) as i8;
                    y_plain[tok * NB + b].qs[k] = v;
                }
            }
            for k in 0..32usize {
                for tok in 0..4usize {
                    for i in 0..8usize {
                        y_x4[b].qs[k * 32 + tok * 8 + i] = y_plain[tok * NB + b].qs[k * 8 + i];
                    }
                }
            }
        }

        let mut out = [0.0f32; NR * NC];
        unsafe {
            ternario_gemm_tq2_3bit_32x8_q8_K(
                (NB * 256) as c_int,
                out.as_mut_ptr(),
                NR,
                repacked.as_ptr() as *const u8,
                y_x4.as_ptr() as *const u8,
                NC as c_int,
                NR as c_int,
            );
        }

        for tok in 0..NC {
            for r in 0..NR {
                let ref_val = vec_dot_tq2_0_q8_k_scalar(
                    &src[r * NB..(r + 1) * NB],
                    &y_plain[tok * NB..(tok + 1) * NB],
                );
                let got = out[tok * NR + r];
                assert!(
                    (ref_val - got).abs() < 1e-2,
                    "gemm x32 mismatch at (tok={}, r={}): ref={} got={}",
                    tok,
                    r,
                    ref_val,
                    got
                );
            }
        }
    }

    #[test]
    fn tq2_0_32x8_gemv_and_gemm_matches_scalar() {
        const NR: usize = 32;
        const NC: usize = 4;
        const NB: usize = 2;
        let mut src = [BlockTq2_0 { qs: [0x24; 64], d: 0x3C00 }; NR * NB];
        for (i, b) in src.iter_mut().enumerate() {
            b.qs[0] = if i % 2 == 0 { 0x64 } else { 0x24 };
            b.qs[33] = if i % 3 == 0 { 0x10 } else { 0x64 };
            b.d = if i % 3 == 0 { 0x3800 } else { 0x3C00 };
        }
        let mut repacked = [BlockTq2_0x32 { d: [0; 32], qs: [[0; 32]; 64] }; (NR / 32) * NB];
        unsafe {
            ternario_repack_tq2_0_32x8(
                NR as c_int,
                NB as c_int,
                repacked.as_mut_ptr() as *mut u8,
                src.as_ptr() as *const u8,
            );
        }

        let mut y_plain = [BlockQ8K {
            d: 0.25,
            qs: [0; 256],
            bsums: [0; 16],
        }; NC * NB];
        let mut y_x4 = [BlockQ8Kx4 {
            d: [0.0; 4],
            qs: [0; 1024],
            bsums: [0; 64],
        }; NB];

        for b in 0..NB {
            for tok in 0..NC {
                let d = 0.125 * ((b + tok + 1) as f32);
                y_plain[tok * NB + b].d = d;
                y_x4[b].d[tok] = d;
                for k in 0..256 {
                    let v = (((k * 7 + b + tok * 3) % 127) as i32 - 63) as i8;
                    y_plain[tok * NB + b].qs[k] = v;
                }
            }
            for k in 0..32usize {
                for tok in 0..4usize {
                    for i in 0..8usize {
                        y_x4[b].qs[k * 32 + tok * 8 + i] = y_plain[tok * NB + b].qs[k * 8 + i];
                    }
                }
            }
        }

        let mut out_gemv = [0.0f32; NR];
        unsafe {
            ternario_gemv_tq2_0_32x8_q8_K(
                (NB * 256) as c_int,
                out_gemv.as_mut_ptr(),
                NR,
                repacked.as_ptr() as *const u8,
                y_plain.as_ptr() as *const u8,
                1,
                NR as c_int,
            );
        }
        for r in 0..NR {
            let ref_val = vec_dot_tq2_0_q8_k_scalar(&src[r * NB..(r + 1) * NB], &y_plain[0..NB]);
            assert!(
                (ref_val - out_gemv[r]).abs() < 1e-2,
                "2bit gemv x32 mismatch at r={}: ref={} got={}",
                r,
                ref_val,
                out_gemv[r]
            );
        }

        let mut out_gemm = [0.0f32; NR * NC];
        unsafe {
            ternario_gemm_tq2_0_32x8_q8_K(
                (NB * 256) as c_int,
                out_gemm.as_mut_ptr(),
                NR,
                repacked.as_ptr() as *const u8,
                y_x4.as_ptr() as *const u8,
                NC as c_int,
                NR as c_int,
            );
        }
        for tok in 0..NC {
            for r in 0..NR {
                let ref_val = vec_dot_tq2_0_q8_k_scalar(
                    &src[r * NB..(r + 1) * NB],
                    &y_plain[tok * NB..(tok + 1) * NB],
                );
                let got = out_gemm[tok * NR + r];
                assert!(
                    (ref_val - got).abs() < 1e-2,
                    "2bit gemm x32 mismatch at (tok={}, r={}): ref={} got={}",
                    tok,
                    r,
                    ref_val,
                    got
                );
            }
        }
    }
}
