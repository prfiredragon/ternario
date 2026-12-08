use std::hint::black_box;
use std::io::{self, Write};
use std::thread;
use std::time::{Duration, Instant};

use ternario_core::{encode_pair_3bit, Rng64};

use crate::{format_gib_per_s, format_mib, L3Evictor};

/// Construye las tablas LUT de 16 bytes (duplicadas en ambos carriles de 128 bits para `VPSHUFB`)
/// para cada par de activaciones `(x[2p], x[2p+1])`.
/// Como `x[k] ∈ [-63, +63]`, todas las combinaciones `±x0 ± x1` caben exactamente en `i8` (`[-126, +126]`).
fn build_pair_luts(x: &[i8]) -> Vec<[i8; 16]> {
    let n_pairs = x.len() / 2;
    let mut luts = Vec::with_capacity(n_pairs);
    for p in 0..n_pairs {
        let x0 = x[p * 2];
        let x1 = x[p * 2 + 1];
        // Mapeo exacto de los 8 códigos de 3 bits (000..111) de `encode_pair_3bit`:
        // 0:(0,0), 1:(0,+1), 2:(0,-1), 3:(+1,0), 4:(-1,0), 5:(-1,+1), 6:(-1,-1), 7:(+1,-1)
        let mut t = [0i8; 16];
        t[0] = 0;
        t[1] = x1;
        t[2] = -x1;
        t[3] = x0;
        t[4] = -x0;
        t[5] = -x0 + x1;
        t[6] = -x0 - x1;
        t[7] = x0 - x1;
        luts.push(t);
    }
    luts
}

/// Empaqueta la matriz `W` (`M × K`, con `M % 32 == 0` y `K % 16 == 0`) en tiles de
/// `32 filas × 8 pares (16 columnas)` = `96 bytes` (exactamente `1.50 bits/peso`),
/// listos para `VPSHUFB` en AVX2.
struct Gemv3BitMatrix {
    rows: usize,
    cols: usize,
    /// Layout: por cada tile de 32 filas, y por cada grupo de 8 pares (16 cols),
    /// 3 bloques contiguos de 32 bytes `[v0[32], v1[32], v2[32]]` = 96 bytes.
    data: Vec<u8>,
}

impl Gemv3BitMatrix {
    fn encode(w: &[i8], rows: usize, cols: usize) -> Self {
        assert_eq!(rows % 32, 0);
        assert_eq!(cols % 16, 0);
        assert_eq!(w.len(), rows * cols);

        let row_tiles = rows / 32;
        let col_groups = cols / 16; // cada grupo = 8 pares = 16 columnas
        let total_bytes = row_tiles * col_groups * 96;
        let mut data = vec![0u8; total_bytes];

        for rt in 0..row_tiles {
            for cg in 0..col_groups {
                let tile_off = (rt * col_groups + cg) * 96;
                let (v0, rest) = data[tile_off..tile_off + 96].split_at_mut(32);
                let (v1, v2) = rest.split_at_mut(32);

                for r_local in 0..32 {
                    let row_base = (rt * 32 + r_local) * cols + cg * 16;
                    let mut packed24 = 0u32;
                    for p in 0..8 {
                        let t0 = w[row_base + p * 2];
                        let t1 = w[row_base + p * 2 + 1];
                        let (code, _) = encode_pair_3bit(t0, t1);
                        packed24 |= (code as u32) << (p * 3);
                    }
                    v0[r_local] = (packed24 & 0xFF) as u8;
                    v1[r_local] = ((packed24 >> 8) & 0xFF) as u8;
                    v2[r_local] = ((packed24 >> 16) & 0xFF) as u8;
                }
            }
        }

        Self { rows, cols, data }
    }

    fn ram_bytes(&self) -> usize {
        self.data.len()
    }

    fn gemv(&self, x: &[i8], out: &mut [i32], threads: usize) {
        let luts = build_pair_luts(x);
        let row_tiles = self.rows / 32;
        let col_groups = self.cols / 16;
        let bytes_per_row_tile = col_groups * 96;
        let workers = threads.max(1).min(row_tiles);
        let tiles_per_worker = row_tiles.div_ceil(workers);

        thread::scope(|s| {
            let mut out_chunks = out.chunks_mut(tiles_per_worker * 32);
            let mut data_chunks = self.data.chunks(tiles_per_worker * bytes_per_row_tile);

            let first_out = out_chunks.next().unwrap();
            let first_data = data_chunks.next().unwrap();

            let mut handles = Vec::with_capacity(workers.saturating_sub(1));
            for (o_chunk, d_chunk) in out_chunks.zip(data_chunks) {
                let luts_ref = &luts;
                handles.push(s.spawn(move || {
                    gemv_3bit_worker(d_chunk, luts_ref, col_groups, o_chunk);
                }));
            }
            gemv_3bit_worker(first_data, &luts, col_groups, first_out);
            for h in handles {
                h.join().unwrap();
            }
        });
    }
}

fn gemv_3bit_worker(data: &[u8], luts: &[[i8; 16]], col_groups: usize, out: &mut [i32]) {
<<<<<<< HEAD
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    unsafe {
        gemv_3bit_worker_avx2(data, luts, col_groups, out);
        return;
    }

    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    {
        let n_tiles = out.len() / 32;
        for t in 0..n_tiles {
            let out_tile = &mut out[t * 32..(t + 1) * 32];
            out_tile.fill(0);
            for cg in 0..col_groups {
                let off = (t * col_groups + cg) * 96;
                let v0 = &data[off..off + 32];
                let v1 = &data[off + 32..off + 64];
                let v2 = &data[off + 64..off + 96];
                for r in 0..32 {
                    let p24 = (v0[r] as u32) | ((v1[r] as u32) << 8) | ((v2[r] as u32) << 16);
                    let mut sum = 0i32;
                    for p in 0..8 {
                        let code = ((p24 >> (p * 3)) & 0x07) as usize;
                        sum += luts[cg * 8 + p][code] as i32;
                    }
                    out_tile[r] += sum;
                }
=======
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        unsafe { gemv_3bit_worker_avx2(data, luts, col_groups, out) };
        return;
    }

    let n_tiles = out.len() / 32;
    for t in 0..n_tiles {
        let out_tile = &mut out[t * 32..(t + 1) * 32];
        out_tile.fill(0);
        for cg in 0..col_groups {
            let off = (t * col_groups + cg) * 96;
            let v0 = &data[off..off + 32];
            let v1 = &data[off + 32..off + 64];
            let v2 = &data[off + 64..off + 96];
            for r in 0..32 {
                let p24 = (v0[r] as u32) | ((v1[r] as u32) << 8) | ((v2[r] as u32) << 16);
                let mut sum = 0i32;
                for p in 0..8 {
                    let code = ((p24 >> (p * 3)) & 0x07) as usize;
                    sum += luts[cg * 8 + p][code] as i32;
                }
                out_tile[r] += sum;
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
            }
        }
    }
}

<<<<<<< HEAD
#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
=======
#[cfg(target_arch = "x86_64")]
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
#[target_feature(enable = "avx2")]
unsafe fn gemv_3bit_worker_avx2(
    data: &[u8],
    luts: &[[i8; 16]],
    col_groups: usize,
    out: &mut [i32],
) {
    use core::arch::x86_64::*;

    let m07 = _mm256_set1_epi8(0x07);
    let m03 = _mm256_set1_epi8(0x03);
    let m04 = _mm256_set1_epi8(0x04);
    let m01 = _mm256_set1_epi8(0x01);
    let m06 = _mm256_set1_epi8(0x06);

    let n_tiles = out.len() / 32;
    let base_ptr = data.as_ptr();

    for t in 0..n_tiles {
        let mut acc32_0 = _mm256_setzero_si256(); // filas 0..7
        let mut acc32_1 = _mm256_setzero_si256(); // filas 8..15
        let mut acc32_2 = _mm256_setzero_si256(); // filas 16..23
        let mut acc32_3 = _mm256_setzero_si256(); // filas 24..31

        let mut acc16_lo = _mm256_setzero_si256(); // filas 0..15
        let mut acc16_hi = _mm256_setzero_si256(); // filas 16..31

        let tile_ptr = base_ptr.add(t * col_groups * 96);

        for cg in 0..col_groups {
            let grp_ptr = tile_ptr.add(cg * 96);
            let v0 = _mm256_loadu_si256(grp_ptr as *const __m256i);
            let v1 = _mm256_loadu_si256(grp_ptr.add(32) as *const __m256i);
            let v2 = _mm256_loadu_si256(grp_ptr.add(64) as *const __m256i);

            let c0 = _mm256_and_si256(v0, m07);
            let c1 = _mm256_and_si256(_mm256_srli_epi16(v0, 3), m07);
            let c2 = _mm256_or_si256(
                _mm256_and_si256(_mm256_srli_epi16(v0, 6), m03),
                _mm256_and_si256(_mm256_slli_epi16(v1, 2), m04),
            );
            let c3 = _mm256_and_si256(_mm256_srli_epi16(v1, 1), m07);
            let c4 = _mm256_and_si256(_mm256_srli_epi16(v1, 4), m07);
            let c5 = _mm256_or_si256(
                _mm256_and_si256(_mm256_srli_epi16(v1, 7), m01),
                _mm256_and_si256(_mm256_slli_epi16(v2, 1), m06),
            );
            let c6 = _mm256_and_si256(_mm256_srli_epi16(v2, 2), m07);
            let c7 = _mm256_and_si256(_mm256_srli_epi16(v2, 5), m07);

            let codes = [c0, c1, c2, c3, c4, c5, c6, c7];
            let lut_base = cg * 8;

            for p in 0..8 {
                let lut128 = _mm_loadu_si128(luts.get_unchecked(lut_base + p).as_ptr() as *const __m128i);
                let lut256 = _mm256_broadcastsi128_si256(lut128);
                let vals = _mm256_shuffle_epi8(lut256, codes[p]);

                let lo = _mm256_cvtepi8_epi16(_mm256_castsi256_si128(vals));
                let hi = _mm256_cvtepi8_epi16(_mm256_extracti128_si256(vals, 1));
                acc16_lo = _mm256_add_epi16(acc16_lo, lo);
                acc16_hi = _mm256_add_epi16(acc16_hi, hi);
            }

            // Cada 16 grupos (128 pares = 256 cols), vaciamos i16 -> i32 (máx 128*126 = 16128 < 32767)
            if (cg & 15) == 15 || cg + 1 == col_groups {
                acc32_0 = _mm256_add_epi32(
                    acc32_0,
                    _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_lo)),
                );
                acc32_1 = _mm256_add_epi32(
                    acc32_1,
                    _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_lo, 1)),
                );
                acc32_2 = _mm256_add_epi32(
                    acc32_2,
                    _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_hi)),
                );
                acc32_3 = _mm256_add_epi32(
                    acc32_3,
                    _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_hi, 1)),
                );
                acc16_lo = _mm256_setzero_si256();
                acc16_hi = _mm256_setzero_si256();
            }
        }

        let out_ptr = out.as_mut_ptr().add(t * 32) as *mut __m256i;
        _mm256_storeu_si256(out_ptr, acc32_0);
        _mm256_storeu_si256(out_ptr.add(1), acc32_1);
        _mm256_storeu_si256(out_ptr.add(2), acc32_2);
        _mm256_storeu_si256(out_ptr.add(3), acc32_3);
    }
}

/// Matriz `W` en formato `2-bit` (4 pesos/byte, 2 bits/peso) con layout tiled `32 filas × 4 cols`
/// para `VPSHUFB` (16 combinaciones por nibble de 2 pesos = 1 byte cada 2 pares = 4 pesos).
/// Aquí usamos 1 nibble (4 bits) = 2 pesos ternarios (`2 bits/peso`), 100% lossless!
struct Gemv2BitMatrix {
    rows: usize,
    cols: usize,
    /// Por cada tile de 32 filas y cada grupo de 2 pares (4 cols = 8 bits = 1 byte por fila),
    /// 32 bytes contiguos (nibble bajo = par 0, nibble alto = par 1).
    data: Vec<u8>,
}

fn build_2bit_pair_luts(x: &[i8]) -> Vec<[i8; 16]> {
    let n_pairs = x.len() / 2;
    let mut luts = Vec::with_capacity(n_pairs);
    // Cada peso usa 2 bits: 00 = 0, 01 = +1, 10 = -1 (11 = 0)
    const VAL: [i8; 4] = [0, 1, -1, 0];
    for p in 0..n_pairs {
        let x0 = x[p * 2];
        let x1 = x[p * 2 + 1];
        let mut t = [0i8; 16];
        for nibble in 0..16usize {
            let w0 = VAL[nibble & 3];
            let w1 = VAL[(nibble >> 2) & 3];
            t[nibble] = w0 * x0 + w1 * x1;
        }
        luts.push(t);
    }
    luts
}

impl Gemv2BitMatrix {
    fn encode(w: &[i8], rows: usize, cols: usize) -> Self {
        assert_eq!(rows % 32, 0);
        assert_eq!(cols % 4, 0);
        let row_tiles = rows / 32;
        let col_groups = cols / 4; // 4 cols = 2 pares = 1 byte por fila
        let mut data = vec![0u8; row_tiles * col_groups * 32];

        #[inline(always)]
        fn enc2(v: i8) -> u8 {
            if v > 0 {
                1
            } else if v < 0 {
                2
            } else {
                0
            }
        }

        for rt in 0..row_tiles {
            for cg in 0..col_groups {
                let off = (rt * col_groups + cg) * 32;
                for r_local in 0..32 {
                    let base = (rt * 32 + r_local) * cols + cg * 4;
                    let n0 = enc2(w[base]) | (enc2(w[base + 1]) << 2);
                    let n1 = enc2(w[base + 2]) | (enc2(w[base + 3]) << 2);
                    data[off + r_local] = n0 | (n1 << 4);
                }
            }
        }
        Self { rows, cols, data }
    }

    fn ram_bytes(&self) -> usize {
        self.data.len()
    }

    fn gemv(&self, x: &[i8], out: &mut [i32], threads: usize) {
        let luts = build_2bit_pair_luts(x);
        let row_tiles = self.rows / 32;
        let col_groups = self.cols / 4;
        let bytes_per_row_tile = col_groups * 32;
        let workers = threads.max(1).min(row_tiles);
        let tiles_per_worker = row_tiles.div_ceil(workers);

        thread::scope(|s| {
            let mut out_chunks = out.chunks_mut(tiles_per_worker * 32);
            let mut data_chunks = self.data.chunks(tiles_per_worker * bytes_per_row_tile);

            let first_out = out_chunks.next().unwrap();
            let first_data = data_chunks.next().unwrap();

            let mut handles = Vec::with_capacity(workers.saturating_sub(1));
            for (o_chunk, d_chunk) in out_chunks.zip(data_chunks) {
                let luts_ref = &luts;
                handles.push(s.spawn(move || {
                    gemv_2bit_worker(d_chunk, luts_ref, col_groups, o_chunk);
                }));
            }
            gemv_2bit_worker(first_data, &luts, col_groups, first_out);
            for h in handles {
                h.join().unwrap();
            }
        });
    }
}

fn gemv_2bit_worker(data: &[u8], luts: &[[i8; 16]], col_groups: usize, out: &mut [i32]) {
<<<<<<< HEAD
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    unsafe {
        gemv_2bit_worker_avx2(data, luts, col_groups, out);
        return;
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    {
        let n_tiles = out.len() / 32;
        for t in 0..n_tiles {
            let out_tile = &mut out[t * 32..(t + 1) * 32];
            out_tile.fill(0);
            for cg in 0..col_groups {
                let off = (t * col_groups + cg) * 32;
                for r in 0..32 {
                    let b = data[off + r];
                    let s0 = luts[cg * 2][(b & 0x0F) as usize] as i32;
                    let s1 = luts[cg * 2 + 1][((b >> 4) & 0x0F) as usize] as i32;
                    out_tile[r] += s0 + s1;
                }
=======
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        unsafe { gemv_2bit_worker_avx2(data, luts, col_groups, out) };
        return;
    }

    let n_tiles = out.len() / 32;
    for t in 0..n_tiles {
        let out_tile = &mut out[t * 32..(t + 1) * 32];
        out_tile.fill(0);
        for cg in 0..col_groups {
            let off = (t * col_groups + cg) * 32;
            for r in 0..32 {
                let b = data[off + r];
                let s0 = luts[cg * 2][(b & 0x0F) as usize] as i32;
                let s1 = luts[cg * 2 + 1][((b >> 4) & 0x0F) as usize] as i32;
                out_tile[r] += s0 + s1;
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
            }
        }
    }
}

<<<<<<< HEAD
#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
=======
#[cfg(target_arch = "x86_64")]
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
#[target_feature(enable = "avx2")]
unsafe fn gemv_2bit_worker_avx2(
    data: &[u8],
    luts: &[[i8; 16]],
    col_groups: usize,
    out: &mut [i32],
) {
    use core::arch::x86_64::*;

    let m0f = _mm256_set1_epi8(0x0F);
    let n_tiles = out.len() / 32;
    let base_ptr = data.as_ptr();

    for t in 0..n_tiles {
        let mut acc32_0 = _mm256_setzero_si256();
        let mut acc32_1 = _mm256_setzero_si256();
        let mut acc32_2 = _mm256_setzero_si256();
        let mut acc32_3 = _mm256_setzero_si256();

        let mut acc16_lo = _mm256_setzero_si256();
        let mut acc16_hi = _mm256_setzero_si256();

        let tile_ptr = base_ptr.add(t * col_groups * 32);

        for cg in 0..col_groups {
            let b = _mm256_loadu_si256(tile_ptr.add(cg * 32) as *const __m256i);
            let n0 = _mm256_and_si256(b, m0f);
            let n1 = _mm256_and_si256(_mm256_srli_epi16(b, 4), m0f);

            let lut0 = _mm256_broadcastsi128_si256(_mm_loadu_si128(
                luts.get_unchecked(cg * 2).as_ptr() as *const __m128i,
            ));
            let lut1 = _mm256_broadcastsi128_si256(_mm_loadu_si128(
                luts.get_unchecked(cg * 2 + 1).as_ptr() as *const __m128i,
            ));

            let v0 = _mm256_shuffle_epi8(lut0, n0);
            let v1 = _mm256_shuffle_epi8(lut1, n1);

            acc16_lo = _mm256_add_epi16(acc16_lo, _mm256_cvtepi8_epi16(_mm256_castsi256_si128(v0)));
            acc16_hi =
                _mm256_add_epi16(acc16_hi, _mm256_cvtepi8_epi16(_mm256_extracti128_si256(v0, 1)));
            acc16_lo = _mm256_add_epi16(acc16_lo, _mm256_cvtepi8_epi16(_mm256_castsi256_si128(v1)));
            acc16_hi =
                _mm256_add_epi16(acc16_hi, _mm256_cvtepi8_epi16(_mm256_extracti128_si256(v1, 1)));

            if (cg & 63) == 63 || cg + 1 == col_groups {
                acc32_0 = _mm256_add_epi32(
                    acc32_0,
                    _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_lo)),
                );
                acc32_1 = _mm256_add_epi32(
                    acc32_1,
                    _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_lo, 1)),
                );
                acc32_2 = _mm256_add_epi32(
                    acc32_2,
                    _mm256_cvtepi16_epi32(_mm256_castsi256_si128(acc16_hi)),
                );
                acc32_3 = _mm256_add_epi32(
                    acc32_3,
                    _mm256_cvtepi16_epi32(_mm256_extracti128_si256(acc16_hi, 1)),
                );
                acc16_lo = _mm256_setzero_si256();
                acc16_hi = _mm256_setzero_si256();
            }
        }

        let out_ptr = out.as_mut_ptr().add(t * 32) as *mut __m256i;
        _mm256_storeu_si256(out_ptr, acc32_0);
        _mm256_storeu_si256(out_ptr.add(1), acc32_1);
        _mm256_storeu_si256(out_ptr.add(2), acc32_2);
        _mm256_storeu_si256(out_ptr.add(3), acc32_3);
    }
}

/// Baseline INT8 estándar (`W: [i8]`, `x: [i8]`, `y: [i32]`) acelerado con AVX2 `_mm256_madd_epi16`.
fn gemv_int8(w: &[i8], x: &[i8], rows: usize, cols: usize, out: &mut [i32], threads: usize) {
    let workers = threads.max(1).min(rows);
    let rows_per_worker = rows.div_ceil(workers);
    thread::scope(|s| {
        let mut out_chunks = out.chunks_mut(rows_per_worker);
        let mut w_chunks = w.chunks(rows_per_worker * cols);
        let first_out = out_chunks.next().unwrap();
        let first_w = w_chunks.next().unwrap();
        let mut handles = Vec::with_capacity(workers.saturating_sub(1));
        for (oc, wc) in out_chunks.zip(w_chunks) {
            handles.push(s.spawn(move || gemv_int8_worker(wc, x, cols, oc)));
        }
        gemv_int8_worker(first_w, x, cols, first_out);
        for h in handles {
            h.join().unwrap();
        }
    });
}

fn gemv_int8_worker(w: &[i8], x: &[i8], cols: usize, out: &mut [i32]) {
<<<<<<< HEAD
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    unsafe {
        gemv_int8_worker_avx2(w, x, cols, out);
        return;
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    {
        for (r, slot) in out.iter_mut().enumerate() {
            let row = &w[r * cols..(r + 1) * cols];
            let mut s = 0i32;
            for (&a, &b) in row.iter().zip(x.iter()) {
                s += (a as i32) * (b as i32);
            }
            *slot = s;
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
=======
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        unsafe { gemv_int8_worker_avx2(w, x, cols, out) };
        return;
    }

    for (r, slot) in out.iter_mut().enumerate() {
        let row = &w[r * cols..(r + 1) * cols];
        let mut s = 0i32;
        for (&a, &b) in row.iter().zip(x.iter()) {
            s += (a as i32) * (b as i32);
        }
        *slot = s;
    }
}

#[cfg(target_arch = "x86_64")]
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
#[target_feature(enable = "avx2")]
unsafe fn gemv_int8_worker_avx2(w: &[i8], x: &[i8], cols: usize, out: &mut [i32]) {
    use core::arch::x86_64::*;
    let x_ptr = x.as_ptr();
    let chunks = cols / 16;

    for r in 0..out.len() {
        let row_ptr = w.as_ptr().add(r * cols);
        let mut acc0 = _mm256_setzero_si256();
        let mut acc1 = _mm256_setzero_si256();
        let mut c = 0usize;
        while c + 2 <= chunks {
            let w0 = _mm256_cvtepi8_epi16(_mm_loadu_si128(row_ptr.add(c * 16) as *const __m128i));
            let x0 = _mm256_cvtepi8_epi16(_mm_loadu_si128(x_ptr.add(c * 16) as *const __m128i));
            let w1 = _mm256_cvtepi8_epi16(_mm_loadu_si128(
                row_ptr.add((c + 1) * 16) as *const __m128i,
            ));
            let x1 =
                _mm256_cvtepi8_epi16(_mm_loadu_si128(x_ptr.add((c + 1) * 16) as *const __m128i));
            acc0 = _mm256_add_epi32(acc0, _mm256_madd_epi16(w0, x0));
            acc1 = _mm256_add_epi32(acc1, _mm256_madd_epi16(w1, x1));
            c += 2;
        }
        let sum = _mm256_add_epi32(acc0, acc1);
        let mut lanes = [0i32; 8];
        _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, sum);
        *out.get_unchecked_mut(r) = lanes.iter().sum();
    }
}

/// Baseline FP32 estándar (`W: [f32]`, `x: [f32]`, `y: [f32]`) acelerado con AVX2 FMA.
fn gemv_fp32(w: &[f32], x: &[f32], rows: usize, cols: usize, out: &mut [f32], threads: usize) {
    let workers = threads.max(1).min(rows);
    let rows_per_worker = rows.div_ceil(workers);
    thread::scope(|s| {
        let mut out_chunks = out.chunks_mut(rows_per_worker);
        let mut w_chunks = w.chunks(rows_per_worker * cols);
        let first_out = out_chunks.next().unwrap();
        let first_w = w_chunks.next().unwrap();
        let mut handles = Vec::with_capacity(workers.saturating_sub(1));
        for (oc, wc) in out_chunks.zip(w_chunks) {
            handles.push(s.spawn(move || gemv_fp32_worker(wc, x, cols, oc)));
        }
        gemv_fp32_worker(first_w, x, cols, first_out);
        for h in handles {
            h.join().unwrap();
        }
    });
}

fn gemv_fp32_worker(w: &[f32], x: &[f32], cols: usize, out: &mut [f32]) {
<<<<<<< HEAD
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"))]
    unsafe {
        gemv_fp32_worker_avx2_fma(w, x, cols, out);
        return;
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma")))]
    {
        for (r, slot) in out.iter_mut().enumerate() {
            let row = &w[r * cols..(r + 1) * cols];
            let mut s = 0.0f32;
            for (&a, &b) in row.iter().zip(x.iter()) {
                s += a * b;
            }
            *slot = s;
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"))]
=======
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
        unsafe { gemv_fp32_worker_avx2_fma(w, x, cols, out) };
        return;
    }

    for (r, slot) in out.iter_mut().enumerate() {
        let row = &w[r * cols..(r + 1) * cols];
        let mut s = 0.0f32;
        for (&a, &b) in row.iter().zip(x.iter()) {
            s += a * b;
        }
        *slot = s;
    }
}

#[cfg(target_arch = "x86_64")]
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
#[target_feature(enable = "avx2,fma")]
unsafe fn gemv_fp32_worker_avx2_fma(w: &[f32], x: &[f32], cols: usize, out: &mut [f32]) {
    use core::arch::x86_64::*;
    let x_ptr = x.as_ptr();
    let chunks = cols / 8;

    for r in 0..out.len() {
        let row_ptr = w.as_ptr().add(r * cols);
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        let mut c = 0usize;
        while c + 2 <= chunks {
            let w0 = _mm256_loadu_ps(row_ptr.add(c * 8));
            let x0 = _mm256_loadu_ps(x_ptr.add(c * 8));
            let w1 = _mm256_loadu_ps(row_ptr.add((c + 1) * 8));
            let x1 = _mm256_loadu_ps(x_ptr.add((c + 1) * 8));
            acc0 = _mm256_fmadd_ps(w0, x0, acc0);
            acc1 = _mm256_fmadd_ps(w1, x1, acc1);
            c += 2;
        }
        let sum = _mm256_add_ps(acc0, acc1);
        let mut lanes = [0.0f32; 8];
        _mm256_storeu_ps(lanes.as_mut_ptr(), sum);
        *out.get_unchecked_mut(r) = lanes.iter().sum();
    }
}

fn measure_gemv<F: FnMut()>(evictor: &mut L3Evictor, iters: usize, mut f: F) -> Duration {
    evictor.flush_l3();
    f();
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        evictor.flush_l3();
        let t0 = Instant::now();
        f();
        samples.push(t0.elapsed());
    }
    samples.sort_unstable();
    samples[samples.len() / 2]
}

pub fn run_gemv_benchmark(rows: usize, cols: usize, iters: usize, threads: usize) {
    assert_eq!(rows % 32, 0, "rows debe ser múltiplo de 32");
    assert_eq!(cols % 16, 0, "cols debe ser múltiplo de 16");
    let total_weights = rows * cols;
    // En GEMV, 1 peso = 1 MAC = 2 operaciones (1 mul + 1 add)
    let total_ops = (total_weights as f64) * 2.0;

    println!("===================================================================================================");
    println!("  BENCHMARK DE INFERENCIA LLM (GEMV: y = W · x) — FP32 / INT8 vs TERNARIO VPSHUFB (AVX2)");
    println!("===================================================================================================");
    println!(
        "  Matriz de pesos W     : {} × {} = {:.2} M parámetros ({:.2} MiB en FP32, {:.2} MiB en INT8)",
        rows,
        cols,
        total_weights as f64 / 1e6,
        format_mib(total_weights * 4),
        format_mib(total_weights)
    );
    println!(
        "  Vector activaciones x : {} valores i8 ∈ [-63, +63] ({:.1} KiB, residente en L1d)",
        cols,
        cols as f64 / 1024.0
    );
    println!(
        "  Hilos activos         : {} | Iteraciones: {} (L3 barrida antes de cada pasada)",
        threads, iters
    );
    println!("---------------------------------------------------------------------------------------------------");
    print!("Generando matriz de pesos ternarios y activaciones... ");
    let _ = io::stdout().flush();

    let mut rng = Rng64::new(0x1337_C0DE_2026);
    let x_i8: Vec<i8> = (0..cols)
        .map(|_| ((rng.next_u64() % 127) as i8) - 63)
        .collect();
    let x_f32: Vec<f32> = x_i8.iter().map(|&v| v as f32).collect();

    // Generación rápida de pesos ternarios W (múltiplo primo para evitar patrones periódicos)
    const PAT: usize = 65_521;
    let pat: Vec<i8> = (0..PAT).map(|_| rng.next_trit()).collect();
    let mut w_i8 = vec![0i8; total_weights];
    let mut off = 0usize;
    let mut flip = false;
    while off < total_weights {
        let take = (total_weights - off).min(PAT);
        if !flip {
            w_i8[off..off + take].copy_from_slice(&pat[..take]);
        } else {
            for (d, &p) in w_i8[off..off + take].iter_mut().zip(pat[..take].iter()) {
                *d = -p;
            }
        }
        off += take;
        flip = !flip;
    }
    println!("OK");

    let mut evictor = L3Evictor::new();

    // 1. Baseline FP32 (AVX2 + FMA)
    print!("[1/4] Midiendo FP32 (AVX2 + FMA)... ");
    let _ = io::stdout().flush();
    let w_f32: Vec<f32> = w_i8.iter().map(|&v| v as f32).collect();
    let mut y_f32 = vec![0.0f32; rows];
    let t_fp32 = measure_gemv(&mut evictor, iters, || {
        gemv_fp32(&w_f32, &x_f32, rows, cols, &mut y_f32, threads);
        black_box(&y_f32);
    });
    drop(w_f32);
    println!("OK");

    // 2. Baseline INT8 (AVX2 VPMADDWD)
    print!("[2/4] Midiendo INT8 (AVX2 VPMADDWD)... ");
    let _ = io::stdout().flush();
    let mut y_i8 = vec![0i32; rows];
    let t_i8 = measure_gemv(&mut evictor, iters, || {
        gemv_int8(&w_i8, &x_i8, rows, cols, &mut y_i8, threads);
        black_box(&y_i8);
    });
    println!("OK");

    // Verificar FP32 == INT8 exacto
    for r in 0..rows {
        assert_eq!(y_f32[r] as i32, y_i8[r], "Discrepancia FP32 vs INT8 en fila {}", r);
    }

    // 3. Ternario 2-bit Lossless (VPSHUFB)
    print!("[3/4] Midiendo Ternario 2-bit Exacto (VPSHUFB AVX2)... ");
    let _ = io::stdout().flush();
    let m_2bit = Gemv2BitMatrix::encode(&w_i8, rows, cols);
    let mut y_2bit = vec![0i32; rows];
    let t_2bit = measure_gemv(&mut evictor, iters, || {
        m_2bit.gemv(&x_i8, &mut y_2bit, threads);
        black_box(&y_2bit);
    });
    assert_eq!(y_2bit, y_i8, "Discrepancia Ternario 2-bit vs INT8");
    println!("OK");

    // 4. Tu idea 3-bit -> 2-trit Pura (1.50 b/peso, VPSHUFB AVX2)
    print!("[4/4] Midiendo Tu idea 3-bit->2-trit (1.50 b/peso, VPSHUFB AVX2)... ");
    let _ = io::stdout().flush();
    let m_3bit = Gemv3BitMatrix::encode(&w_i8, rows, cols);
    let mut y_3bit = vec![0i32; rows];
    let t_3bit = measure_gemv(&mut evictor, iters, || {
        m_3bit.gemv(&x_i8, &mut y_3bit, threads);
        black_box(&y_3bit);
    });
    // Verificar exactitud de 3-bit contra referencia con pares (+1, +1) saturados a (+1, 0)
    for r in 0..rows.min(64) {
        let mut expected = 0i32;
        let row = &w_i8[r * cols..(r + 1) * cols];
        for p in 0..(cols / 2) {
            let t0 = row[p * 2];
            let mut t1 = row[p * 2 + 1];
            if t0 == 1 && t1 == 1 {
                t1 = 0;
            }
            expected += (t0 as i32) * (x_i8[p * 2] as i32) + (t1 as i32) * (x_i8[p * 2 + 1] as i32);
        }
        assert_eq!(
            y_3bit[r], expected,
            "Discrepancia 3-bit VPSHUFB en fila {}",
            r
        );
    }
    println!("OK\n");

    let s_fp32 = t_fp32.as_secs_f64();
    let s_i8 = t_i8.as_secs_f64();
    let s_2bit = t_2bit.as_secs_f64();
    let s_3bit = t_3bit.as_secs_f64();

    // Equivalente en tokens/s proyectado para un modelo completo de 3B parámetros (3,000M pesos)
    let scale_3b = 3_000_000_000.0 / (total_weights as f64);

    println!("===================================================================================================");
    println!("  RESULTADOS GEMV DE INFERENCIA ({} × {} = {:.1}M pesos, {} hilos)", rows, cols, total_weights as f64 / 1e6, threads);
    println!("===================================================================================================");
    println!(
        "{:<40} | {:>9} | {:>9} | {:>9} | {:>9} | {:>8} | {:>10}",
        "Formato de Pesos W", "RAM (MiB)", "Tiempo", "GOPS/s", "Bus GiB/s", "vs FP32", "Est. 3B tok/s"
    );
    println!("-----------------------------------------+-----------+-----------+-----------+-----------+----------+--------------");

    for &(name, ram_b, sec) in &[
        ("1. FP32 Nativo (AVX2+FMA, 32 b/w)", total_weights * 4, s_fp32),
        ("2. INT8 Cuantizado (AVX2, 8 b/w)", total_weights, s_i8),
        ("3. Ternario 2-bit Exacto (VPSHUFB)", m_2bit.ram_bytes(), s_2bit),
        ("4. Tu idea 3-bit->2-trit (VPSHUFB 1.5b)", m_3bit.ram_bytes(), s_3bit),
    ] {
        let gops = (total_ops / 1e9) / sec;
        let bus = format_gib_per_s(ram_b, sec);
        let speedup = s_fp32 / sec;
        let tok_s_3b = 1.0 / (sec * scale_3b);
        println!(
            "{:<40} | {:>9.2} | {:>6.2} ms | {:>9.2} | {:>9.2} | {:>7.2}x | {:>9.1} t/s",
            name,
            format_mib(ram_b),
            sec * 1000.0,
            gops,
            bus,
            speedup,
            tok_s_3b
        );
    }
    println!("===================================================================================================");
    println!("Verificación numérica OK: FP32 == INT8 == Ternario 2-bit exacto; 3-bit VPSHUFB exacto.");
}
