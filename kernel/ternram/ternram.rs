// SPDX-License-Identifier: GPL-2.0
//! `ternram`: Módulo del Kernel de Linux en Rust para reservar un bloque temporal
//! de RAM física (64 MiB) y operarlo en formato ternario (`/dev/ternram`).
//!
//! Soporta dos modos ternarios optimizados a 64 bits + SWAR + POPCNT/BMI2 en Ring 0:
//! - Modo 0: `Bitplane 2-bit` (`2.00 bits/trit`, 64 MiB = 268,435,456 trits)
//! - Modo 1: `Tu idea 3-bit -> 2-trit Pura u64` (`1.50 bits/trit`, 48 MiB = 268,435,456 trits)
//!
//! Expone interfaz `ioctl` (cómputo y traducción en Ring 0) y `mmap` (Zero-Copy hacia User-Space).

use core::ffi::c_void;
use core::pin::Pin;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use kernel::bindings;
use kernel::error::code;
use kernel::fs::File;
use kernel::miscdevice::{MiscDevice, MiscDeviceOptions, MiscDeviceRegistration};
use kernel::mm::virt::VmaNew;
use kernel::prelude::*;
use kernel::uaccess::{UserPtr, UserSlice};

module! {
    type: TernRamModule,
    name: "ternram",
    authors: ["Robert"],
    description: "RAM ternaria temporal en Kernel (/dev/ternram) optimizada con SWAR y POPCNT 64-bit",
    license: "GPL",
}

// ============================================================================
// Constantes e interfaz ABI ioctl (compartida con `ternario-bench`)
// ============================================================================

/// 256 MiB de RAM física reservada temporalmente vía `vmalloc_user`:
/// - Slot 0 (Vector A): [0 .. 128 MiB)
/// - Slot 1 (Vector B): [128 MiB .. 256 MiB)
/// Permite almacenar A y B de hasta 512 MiB binarios cada uno (1 GiB binario total)
/// en 192 MiB (`3-bit->2-trit`) o 256 MiB (`2-bit Bitplane`).
const SLOT_BYTES: usize = 128 * 1024 * 1024;
const POOL_BYTES: usize = SLOT_BYTES * 2;
const PAGE_SIZE: usize = 4096;

const MODE_BITPLANE_2BIT: u64 = 0;
const MODE_PAIR_3BIT_PURE: u64 = 1;

const TERN_IOCTL_GET_INFO: u32 = 0x8020_5401;
const TERN_IOCTL_LOAD_TRITS: u32 = 0xC028_5402;
const TERN_IOCTL_SUM_KERNEL: u32 = 0x8018_5403;
const TERN_IOCTL_GET_TRIT: u32 = 0xC010_5404;
const TERN_IOCTL_DOT_KERNEL: u32 = 0x8018_5405;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TernInfo {
    pool_bytes: u64,
    active_mode: u64,
    n_trits: u64,
    used_bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TernLoadReq {
    user_ptr: u64,
    n_trits: u64,
    mode: u64,
    slot: u64,
    kernel_ns: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TernSumRes {
    sum: i64,
    kernel_ns: u64,
    n_trits: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TernGetReq {
    idx: u64,
    value: i64,
}

// ============================================================================
// Símbolos del Kernel Linux para vmalloc_user / remap_vmalloc_range / vfree
// ============================================================================

extern "C" {
    fn vmalloc_user_noprof(size: usize) -> *mut c_void;
    fn vfree(addr: *const c_void);
    fn remap_vmalloc_range(vma: *mut c_void, addr: *mut c_void, pgoff: usize) -> i32;
}

// ============================================================================
// Estado global del pool de RAM ternaria (ciclo de vida atado al módulo)
// ============================================================================

static POOL_PTR: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
static ACTIVE_MODE: AtomicU64 = AtomicU64::new(MODE_PAIR_3BIT_PURE);
static ACTIVE_TRITS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_USED_BYTES: AtomicU64 = AtomicU64::new(0);

// ============================================================================
// Núcleo ternario `#![no_std]` de 64 bits + SWAR puro entero (100% Ring-0 safe)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
struct BitplaneBlock64 {
    pos: u64,
    neg: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Pair3BitBlock128 {
    c0: u64,
    c1: u64,
    c2: u64,
}

impl Pair3BitBlock128 {
    #[inline(always)]
    const fn encode_from_bitplanes(t0_pos: u64, t0_neg: u64, t1_pos: u64, t1_neg: u64) -> Self {
        Self {
            c0: t0_pos | t1_pos,
            c1: t0_pos | t1_neg,
            c2: t0_neg | (t0_pos & t1_neg),
        }
    }

    #[inline(always)]
    const fn decode_bitplanes(self) -> (u64, u64, u64, u64) {
        let t0_pos = self.c1 & self.c0;
        let t0_neg = self.c2 & !t0_pos;
        let t1_pos = !self.c1 & self.c0;
        let t1_neg = self.c1 & (!self.c0 | self.c2);
        (t0_pos, t0_neg, t1_pos, t1_neg)
    }
}

#[inline(always)]
const fn decode_pair_3bit_single(code: u8) -> (i8, i8) {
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

/// Extrae `(pos_mask, neg_mask)` de 64 bytes `i8` (`-1, 0, +1`) en registros enteros `u64` (SWAR)
/// sin usar registros FPU/SIMD, 100% seguro dentro de Ring 0.
#[inline(always)]
fn extract_bitplane64_swar(chunk64: &[u8]) -> (u64, u64) {
    const MAGIC_GATHER: u64 = 0x0102_0408_1020_4080;
    let mut pos = 0u64;
    let mut neg = 0u64;
    let ptr = chunk64.as_ptr() as *const u64;

    let mut i = 0usize;
    while i < 8 {
        // SAFETY: `chunk64.len() == 64`, lectura unaligned de 8 bytes.
        let w = unsafe { ptr.add(i).read_unaligned() };
        let neg_msb = w & 0x8080_8080_8080_8080;
        let neg_lsb = neg_msb >> 7;
        let pos_lsb = (w & 0x0101_0101_0101_0101) & !neg_lsb;

        let p8 = pos_lsb.wrapping_mul(MAGIC_GATHER) >> 56;
        let n8 = neg_lsb.wrapping_mul(MAGIC_GATHER) >> 56;

        let shift = i * 8;
        pos |= p8 << shift;
        neg |= n8 << shift;
        i += 1;
    }
    (pos, neg)
}

#[inline(always)]
fn pext_u64_kernel(src: u64, mask: u64) -> u64 {
    #[cfg(all(target_arch = "x86_64", target_feature = "bmi2"))]
    unsafe {
        core::arch::x86_64::_pext_u64(src, mask)
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "bmi2")))]
    {
        let mut m = mask;
        let mut res = 0u64;
        let mut out_bit = 1u64;
        while m != 0 {
            let lowest = m & m.wrapping_neg();
            if (src & lowest) != 0 {
                res |= out_bit;
            }
            out_bit <<= 1;
            m ^= lowest;
        }
        res
    }
}

// ============================================================================
// Helpers seguros para leer/escribir structs `#[repr(C)]` con UserSlice
// ============================================================================

fn read_user_struct<T: Copy>(arg: usize) -> Result<T> {
    let size = core::mem::size_of::<T>();
    let mut tmp = core::mem::MaybeUninit::<T>::zeroed();
    // SAFETY: `tmp` tiene tamaño exacto `size` y está inicializado en ceros.
    let dst = unsafe { core::slice::from_raw_parts_mut(tmp.as_mut_ptr() as *mut u8, size) };
    let mut reader = UserSlice::new(UserPtr::from_addr(arg), size).reader();
    reader.read_slice(dst)?;
    // SAFETY: `T` es `#[repr(C)] + Copy` con solo enteros primitivos.
    Ok(unsafe { tmp.assume_init() })
}

fn write_user_struct<T: Copy>(arg: usize, val: &T) -> Result {
    let size = core::mem::size_of::<T>();
    // SAFETY: `val` es `#[repr(C)] + Copy` sin padding no inicializado.
    let src = unsafe { core::slice::from_raw_parts((val as *const T) as *const u8, size) };
    let mut writer = UserSlice::new(UserPtr::from_addr(arg), size).writer();
    writer.write_slice(src)?;
    Ok(())
}

// ============================================================================
// Operaciones del dispositivo `/dev/ternram` en Ring 0
// ============================================================================

fn handle_load_trits(req: &mut TernLoadReq) -> Result {
    let pool = POOL_PTR.load(Ordering::Acquire);
    if pool.is_null() {
        return Err(code::ENOMEM);
    }

    if req.slot > 1 {
        return Err(code::EINVAL);
    }

    let n_trits = req.n_trits as usize;
    if n_trits == 0 {
        return Err(code::EINVAL);
    }

    let required_bytes = match req.mode {
        MODE_BITPLANE_2BIT => n_trits.div_ceil(64) * core::mem::size_of::<BitplaneBlock64>(),
        MODE_PAIR_3BIT_PURE => n_trits.div_ceil(128) * core::mem::size_of::<Pair3BitBlock128>(),
        _ => return Err(code::EINVAL),
    };

    if required_bytes > SLOT_BYTES {
        return Err(code::ENOSPC);
    }

    // SAFETY: `req.slot` es 0 o 1 y `SLOT_BYTES * 2 == POOL_BYTES`.
    let slot_base = unsafe { (pool as *mut u8).add((req.slot as usize) * SLOT_BYTES) as *mut c_void };

    // Buffer intermedio de 64 KiB (múltiplo de 128 trits) para copiar desde User-Space
    const CHUNK_TRITS: usize = 65_536;
    let mut scratch = KVec::<u8>::with_capacity(CHUNK_TRITS, GFP_KERNEL)?;
    scratch.resize(CHUNK_TRITS, 0, GFP_KERNEL)?;

    let t0 = unsafe { bindings::ktime_get() };

    let mut reader = UserSlice::new(UserPtr::from_addr(req.user_ptr as usize), n_trits).reader();
    let mut remaining = n_trits;
    let mut blk_out_idx = 0usize;

    while remaining > 0 {
        let take = remaining.min(CHUNK_TRITS);
        reader.read_slice(&mut scratch[..take])?;

        match req.mode {
            MODE_BITPLANE_2BIT => {
                let dst_ptr = slot_base as *mut BitplaneBlock64;
                for chunk in scratch[..take].chunks(64) {
                    let (pos, neg) = if chunk.len() == 64 {
                        extract_bitplane64_swar(chunk)
                    } else {
                        let mut tmp = [0u8; 64];
                        tmp[..chunk.len()].copy_from_slice(chunk);
                        extract_bitplane64_swar(&tmp)
                    };
                    // SAFETY: `blk_out_idx` está dentro de `required_bytes <= SLOT_BYTES`.
                    unsafe {
                        dst_ptr.add(blk_out_idx).write(BitplaneBlock64 { pos, neg });
                    }
                    blk_out_idx += 1;
                }
            }
            MODE_PAIR_3BIT_PURE => {
                const EVEN: u64 = 0x5555_5555_5555_5555;
                const ODD: u64 = 0xAAAA_AAAA_AAAA_AAAA;
                let dst_ptr = slot_base as *mut Pair3BitBlock128;
                for chunk in scratch[..take].chunks(128) {
                    let (pos_lo, neg_lo, pos_hi, neg_hi) = if chunk.len() == 128 {
                        let (pl, nl) = extract_bitplane64_swar(&chunk[..64]);
                        let (ph, nh) = extract_bitplane64_swar(&chunk[64..128]);
                        (pl, nl, ph, nh)
                    } else {
                        let mut tmp = [0u8; 128];
                        tmp[..chunk.len()].copy_from_slice(chunk);
                        let (pl, nl) = extract_bitplane64_swar(&tmp[..64]);
                        let (ph, nh) = extract_bitplane64_swar(&tmp[64..128]);
                        (pl, nl, ph, nh)
                    };

                    let t0_pos =
                        pext_u64_kernel(pos_lo, EVEN) | (pext_u64_kernel(pos_hi, EVEN) << 32);
                    let t1_pos =
                        pext_u64_kernel(pos_lo, ODD) | (pext_u64_kernel(pos_hi, ODD) << 32);
                    let t0_neg =
                        pext_u64_kernel(neg_lo, EVEN) | (pext_u64_kernel(neg_hi, EVEN) << 32);
                    let t1_neg =
                        pext_u64_kernel(neg_lo, ODD) | (pext_u64_kernel(neg_hi, ODD) << 32);

                    let blk =
                        Pair3BitBlock128::encode_from_bitplanes(t0_pos, t0_neg, t1_pos, t1_neg);
                    // SAFETY: `blk_out_idx` está dentro de `required_bytes <= POOL_BYTES`.
                    unsafe {
                        dst_ptr.add(blk_out_idx).write(blk);
                    }
                    blk_out_idx += 1;
                }
            }
            _ => return Err(code::EINVAL),
        }

        remaining -= take;
    }

    let t1 = unsafe { bindings::ktime_get() };
    req.kernel_ns = (t1 - t0).max(0) as u64;

    ACTIVE_MODE.store(req.mode, Ordering::Release);
    ACTIVE_TRITS.store(n_trits as u64, Ordering::Release);
    ACTIVE_USED_BYTES.store(required_bytes as u64, Ordering::Release);

    Ok(())
}

fn handle_sum_kernel() -> Result<TernSumRes> {
    let pool = POOL_PTR.load(Ordering::Acquire);
    if pool.is_null() {
        return Err(code::ENOMEM);
    }

    let mode = ACTIVE_MODE.load(Ordering::Acquire);
    let n_trits = ACTIVE_TRITS.load(Ordering::Acquire) as usize;

    let t0 = unsafe { bindings::ktime_get() };
    let mut acc0 = 0i64;
    let mut acc1 = 0i64;

    match mode {
        MODE_BITPLANE_2BIT => {
            let n_blocks = n_trits.div_ceil(64);
            // SAFETY: `pool` contiene al menos `n_blocks` bloques `BitplaneBlock64` inicializados.
            let slice =
                unsafe { core::slice::from_raw_parts(pool as *const BitplaneBlock64, n_blocks) };
            let chunks = slice.chunks_exact(2);
            let rem = chunks.remainder();
            for c in chunks {
                acc0 += (c[0].pos.count_ones() as i64) - (c[0].neg.count_ones() as i64);
                acc1 += (c[1].pos.count_ones() as i64) - (c[1].neg.count_ones() as i64);
            }
            for blk in rem {
                acc0 += (blk.pos.count_ones() as i64) - (blk.neg.count_ones() as i64);
            }
        }
        MODE_PAIR_3BIT_PURE => {
            let n_blocks = n_trits.div_ceil(128);
            // SAFETY: `pool` contiene al menos `n_blocks` bloques `Pair3BitBlock128` inicializados.
            let slice =
                unsafe { core::slice::from_raw_parts(pool as *const Pair3BitBlock128, n_blocks) };
            let chunks = slice.chunks_exact(2);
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
        }
        _ => return Err(code::EINVAL),
    }

    let t1 = unsafe { bindings::ktime_get() };

    Ok(TernSumRes {
        sum: acc0 + acc1,
        kernel_ns: (t1 - t0).max(0) as u64,
        n_trits: n_trits as u64,
    })
}

fn handle_dot_kernel() -> Result<TernSumRes> {
    let pool = POOL_PTR.load(Ordering::Acquire);
    if pool.is_null() {
        return Err(code::ENOMEM);
    }

    let mode = ACTIVE_MODE.load(Ordering::Acquire);
    let n_trits = ACTIVE_TRITS.load(Ordering::Acquire) as usize;
    let slot_b_ptr = unsafe { (pool as *const u8).add(SLOT_BYTES) as *const c_void };

    let t0 = unsafe { bindings::ktime_get() };
    let mut acc0 = 0i64;
    let mut acc1 = 0i64;

    match mode {
        MODE_BITPLANE_2BIT => {
            let n_blocks = n_trits.div_ceil(64);
            let sa =
                unsafe { core::slice::from_raw_parts(pool as *const BitplaneBlock64, n_blocks) };
            let sb = unsafe {
                core::slice::from_raw_parts(slot_b_ptr as *const BitplaneBlock64, n_blocks)
            };
            let mut i = 0usize;
            while i + 2 <= n_blocks {
                let (a0, b0) = (sa[i], sb[i]);
                let (a1, b1) = (sa[i + 1], sb[i + 1]);
                let p0 = (a0.pos & b0.pos) | (a0.neg & b0.neg);
                let n0 = (a0.pos & b0.neg) | (a0.neg & b0.pos);
                let p1 = (a1.pos & b1.pos) | (a1.neg & b1.neg);
                let n1 = (a1.pos & b1.neg) | (a1.neg & b1.pos);
                acc0 += (p0.count_ones() as i64) - (n0.count_ones() as i64);
                acc1 += (p1.count_ones() as i64) - (n1.count_ones() as i64);
                i += 2;
            }
            while i < n_blocks {
                let (a, b) = (sa[i], sb[i]);
                let p = (a.pos & b.pos) | (a.neg & b.neg);
                let n = (a.pos & b.neg) | (a.neg & b.pos);
                acc0 += (p.count_ones() as i64) - (n.count_ones() as i64);
                i += 1;
            }
        }
        MODE_PAIR_3BIT_PURE => {
            let n_blocks = n_trits.div_ceil(128);
            let sa =
                unsafe { core::slice::from_raw_parts(pool as *const Pair3BitBlock128, n_blocks) };
            let sb = unsafe {
                core::slice::from_raw_parts(slot_b_ptr as *const Pair3BitBlock128, n_blocks)
            };
            let mut i = 0usize;
            while i + 2 <= n_blocks {
                let (a0, b0) = (sa[i], sb[i]);
                let (a1, b1) = (sa[i + 1], sb[i + 1]);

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
            while i < n_blocks {
                let (a, b) = (sa[i], sb[i]);
                let (ap0, an0, ap1, an1) = a.decode_bitplanes();
                let (bp0, bn0, bp1, bn1) = b.decode_bitplanes();
                let pos = ((ap0 & bp0) | (an0 & bn0)).count_ones()
                    + ((ap1 & bp1) | (an1 & bn1)).count_ones();
                let neg = ((ap0 & bn0) | (an0 & bp0)).count_ones()
                    + ((ap1 & bn1) | (an1 & bp1)).count_ones();
                acc0 += (pos as i64) - (neg as i64);
                i += 1;
            }
        }
        _ => return Err(code::EINVAL),
    }

    let t1 = unsafe { bindings::ktime_get() };

    Ok(TernSumRes {
        sum: acc0 + acc1,
        kernel_ns: (t1 - t0).max(0) as u64,
        n_trits: n_trits as u64,
    })
}

fn handle_get_trit(req: &mut TernGetReq) -> Result {
    let pool = POOL_PTR.load(Ordering::Acquire);
    if pool.is_null() {
        return Err(code::ENOMEM);
    }

    let n_trits = ACTIVE_TRITS.load(Ordering::Acquire);
    if req.idx >= n_trits {
        return Err(code::EINVAL);
    }

    let idx = req.idx as usize;
    let mode = ACTIVE_MODE.load(Ordering::Acquire);
    let val: i8 = match mode {
        MODE_BITPLANE_2BIT => {
            // SAFETY: `idx < n_trits`, por lo que `idx >> 6` está dentro del rango válido.
            let blk = unsafe { *(pool as *const BitplaneBlock64).add(idx >> 6) };
            let shift = idx & 63;
            let p = ((blk.pos >> shift) & 1) as i8;
            let n = ((blk.neg >> shift) & 1) as i8;
            p - n
        }
        MODE_PAIR_3BIT_PURE => {
            // SAFETY: `idx < n_trits`, por lo que `idx >> 7` está dentro del rango válido.
            let blk = unsafe { *(pool as *const Pair3BitBlock128).add(idx >> 7) };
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
        _ => return Err(code::EINVAL),
    };

    req.value = val as i64;
    Ok(())
}

// ============================================================================
// MiscDevice `/dev/ternram` (`open`, `ioctl`, `mmap`)
// ============================================================================

struct TernRamDevice;

#[vtable]
impl MiscDevice for TernRamDevice {
    type Ptr = KBox<Self>;

    fn open(_file: &File, _misc: &MiscDeviceRegistration<Self>) -> Result<Self::Ptr> {
        Ok(KBox::new(TernRamDevice, GFP_KERNEL)?)
    }

    fn ioctl(_me: &Self, _file: &File, cmd: u32, arg: usize) -> Result<isize> {
        match cmd {
            TERN_IOCTL_GET_INFO => {
                let info = TernInfo {
                    pool_bytes: POOL_BYTES as u64,
                    active_mode: ACTIVE_MODE.load(Ordering::Acquire),
                    n_trits: ACTIVE_TRITS.load(Ordering::Acquire),
                    used_bytes: ACTIVE_USED_BYTES.load(Ordering::Acquire),
                };
                write_user_struct(arg, &info)?;
                Ok(0)
            }
            TERN_IOCTL_LOAD_TRITS => {
                let mut req: TernLoadReq = read_user_struct(arg)?;
                handle_load_trits(&mut req)?;
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            TERN_IOCTL_SUM_KERNEL => {
                let res = handle_sum_kernel()?;
                write_user_struct(arg, &res)?;
                Ok(0)
            }
            TERN_IOCTL_GET_TRIT => {
                let mut req: TernGetReq = read_user_struct(arg)?;
                handle_get_trit(&mut req)?;
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            TERN_IOCTL_DOT_KERNEL => {
                let res = handle_dot_kernel()?;
                write_user_struct(arg, &res)?;
                Ok(0)
            }
            _ => Err(code::ENOTTY),
        }
    }

    fn mmap(_me: &Self, _file: &File, vma: &VmaNew) -> Result {
        let pool = POOL_PTR.load(Ordering::Acquire);
        if pool.is_null() {
            return Err(code::ENOMEM);
        }

        let raw_vma = vma.as_ptr();
        // SAFETY: `raw_vma` es un puntero válido provisto por el subsistema `mm` durante `mmap`.
        let pgoff = unsafe { (*raw_vma).vm_pgoff } as usize;
        let vma_len = vma.end().saturating_sub(vma.start());
        let byte_off = pgoff.checked_mul(PAGE_SIZE).ok_or(code::EINVAL)?;

        if vma_len == 0 || byte_off.checked_add(vma_len).map_or(true, |end| end > POOL_BYTES) {
            return Err(code::EINVAL);
        }

        // SAFETY: `pool` fue reservado con `vmalloc_user_noprof(POOL_BYTES)` y `byte_off + vma_len <= POOL_BYTES`.
        let ret = unsafe { remap_vmalloc_range(raw_vma as *mut c_void, pool, pgoff) };
        if ret != 0 {
            return Err(Error::from_errno(ret));
        }

        Ok(())
    }
}

// ============================================================================
// Ciclo de vida del módulo: reserva 64 MiB al cargar y los libera al descargar
// ============================================================================

struct PoolGuard;

impl Drop for PoolGuard {
    fn drop(&mut self) {
        let ptr = POOL_PTR.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if !ptr.is_null() {
            unsafe { vfree(ptr) };
            pr_info!(
                "ternram: {} MiB de RAM ternaria liberados y devueltos a Linux\n",
                POOL_BYTES / (1024 * 1024)
            );
        }
    }
}

struct TernRamModule {
    _reg: Pin<KBox<MiscDeviceRegistration<TernRamDevice>>>,
    _pool_guard: PoolGuard,
}

impl kernel::Module for TernRamModule {
    fn init(_module: &'static ThisModule) -> Result<Self> {
        let ptr = unsafe { vmalloc_user_noprof(POOL_BYTES) };
        if ptr.is_null() {
            return Err(code::ENOMEM);
        }
        POOL_PTR.store(ptr, Ordering::Release);

        let opts = MiscDeviceOptions {
            name: c"ternram",
        };
        let reg = match KBox::pin_init(MiscDeviceRegistration::register(opts), GFP_KERNEL) {
            Ok(r) => r,
            Err(e) => {
                let p = POOL_PTR.swap(core::ptr::null_mut(), Ordering::AcqRel);
                if !p.is_null() {
                    unsafe { vfree(p) };
                }
                return Err(e);
            }
        };

        pr_info!(
            "ternram: /dev/ternram listo ({} MiB de RAM física reservados, SWAR+POPCNT64)\n",
            POOL_BYTES / (1024 * 1024)
        );

        Ok(Self {
            _reg: reg,
            _pool_guard: PoolGuard,
        })
    }
}
