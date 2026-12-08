// SPDX-License-Identifier: GPL-2.0
//! `ternram_ctl`: Módulo del Kernel de Linux en Rust con **gestor dinámico de pools de RAM ternaria**.
//!
//! A diferencia de `ternram` v0.2 (un único pool fijo de 64 MiB en `/dev/ternram`), este módulo expone
//! un único dispositivo de control **`/dev/ternram-ctl`** al que cualquier aplicación le pide por `ioctl`:
//!
//! - `TERN_CTL_CREATE`  → crea (o abre) el pool nombrado `"invest"` de N MiB, reservado con `vmalloc_user`.
//! - `TERN_CTL_OPEN`    → abre un pool existente por nombre (nunca lo crea).
//! - `TERN_CTL_DESTROY` → borra el pool (libera la RAM a Linux en cuanto se cierre el último descriptor).
//! - `TERN_CTL_LIST` / `TERN_CTL_STATS` / `TERN_CTL_POOL_INFO` → inspección.
//!
//! El flag `TERN_POOL_AUTO_FREE` libera el pool automáticamente cuando se cierra el último descriptor que
//! lo tiene abierto (incluso si la aplicación muere por un crash: el kernel cierra sus fds).
//! Sin ese flag el pool persiste entre reinicios de la aplicación (hot-reload en `0 ms`) hasta `DESTROY`.
//!
//! Cada descriptor abierto sobre `/dev/ternram-ctl` queda ligado a **un** pool (tras `CREATE`/`OPEN`) y
//! sobre ese descriptor funcionan las mismas operaciones de datos que `ternram` v0.2 (`mmap` Zero-Copy,
//! `LOAD_TRITS`, `SUM_KERNEL`, `DOT_KERNEL`, `GET_TRIT`, `CLEAR`, `GET_INFO`), con el pool dividido en
//! dos slots (`slot_bytes = size / 2`) para `DOT_KERNEL` y compatibilidad con `ternario-bench`.
//!
//! Seguridad de memoria: un `mmap` mantiene una referencia al `struct file`, así que el `release` de un
//! descriptor (y con él la liberación de su `Arc<Pool>`) solo ocurre cuando ya no queda ningún mapeo vivo.

use core::ffi::c_void;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use kernel::bindings;
use kernel::error::code;
use kernel::fs::File;
use kernel::miscdevice::{MiscDevice, MiscDeviceOptions, MiscDeviceRegistration};
use kernel::mm::virt::VmaNew;
use kernel::prelude::*;
use kernel::sync::{Arc, GlobalGuard, GlobalLockedBy};
use kernel::uaccess::{UserPtr, UserSlice};

module! {
    type: TernRamCtlModule,
    name: "ternram_ctl",
    authors: ["Robert"],
    description: "Gestor dinámico de pools de RAM ternaria (/dev/ternram-ctl): crea, abre y borra pools por ioctl",
    license: "GPL",
    params: {
        max_total_mb: u64 {
            default: 4096,
            description: "RAM total máxima (MiB) sumando todos los pools (default 4096 = 4 GiB)",
        },
        max_pool_mb: u64 {
            default: 2048,
            description: "Tamaño máximo (MiB) de un solo pool (default 2048 = 2 GiB)",
        },
        max_pools: u64 {
            default: 64,
            description: "Número máximo de pools simultáneos (1..=256, default 64)",
        },
    },
}

// ============================================================================
// Constantes e interfaz ABI ioctl (compartida con `ternram-client` y `ternario-bench`)
// ============================================================================

const PAGE_SIZE: usize = 4096;
const MIB: usize = 1024 * 1024;

/// Límites de seguridad (la RAM de `vmalloc_user` está fijada y no se swapea).
/// Se configuran al cargar el módulo (`options ternram_ctl max_total_mb=16384 ...` en
/// `/etc/modprobe.d/ternram-ctl.conf`) y valen por defecto 4 GiB en total / 2 GiB por pool / 64 pools.
/// `HARD_MAX_POOLS` es el techo absoluto de la tabla de pools (y del buffer de `LIST` del cliente).
const HARD_MAX_POOLS: usize = 256;

fn max_total_bytes() -> usize {
    (module_parameters::max_total_mb.value() as usize).saturating_mul(MIB)
}
fn max_pool_bytes() -> usize {
    (module_parameters::max_pool_mb.value() as usize).saturating_mul(MIB)
}
fn max_pools() -> usize {
    (module_parameters::max_pools.value() as usize).clamp(1, HARD_MAX_POOLS)
}

const TERN_NAME_MAX: usize = 32; // incluye NUL final

const MODE_BITPLANE_2BIT: u64 = 0;
const MODE_PAIR_3BIT_PURE: u64 = 1;

/// Libera el pool automáticamente al cerrarse el último descriptor que lo tiene abierto.
const TERN_POOL_AUTO_FREE: u64 = 1 << 0;
/// `CREATE` falla con `EEXIST` si el nombre ya existe (por defecto: lo abre).
const TERN_POOL_EXCL: u64 = 1 << 1;

const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | (0x54 << 8) | nr
}
const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

// Operaciones de datos (idénticas a `ternram` v0.2, mismos números ioctl)
const TERN_IOCTL_GET_INFO: u32 = 0x8020_5401;
const TERN_IOCTL_LOAD_TRITS: u32 = 0xC028_5402;
const TERN_IOCTL_SUM_KERNEL: u32 = 0x8018_5403;
const TERN_IOCTL_GET_TRIT: u32 = 0xC010_5404;
const TERN_IOCTL_DOT_KERNEL: u32 = 0x8018_5405;
const TERN_IOCTL_CLEAR: u32 = 0x0000_5406;

// Operaciones de control (gestión de pools)
const TERN_CTL_CREATE: u32 = ioc(IOC_READ | IOC_WRITE, 0x10, core::mem::size_of::<TernPoolReq>());
const TERN_CTL_OPEN: u32 = ioc(IOC_READ | IOC_WRITE, 0x11, core::mem::size_of::<TernPoolReq>());
const TERN_CTL_DESTROY: u32 = ioc(IOC_READ | IOC_WRITE, 0x12, core::mem::size_of::<TernPoolReq>());
const TERN_CTL_LIST: u32 = ioc(IOC_READ | IOC_WRITE, 0x13, core::mem::size_of::<TernListReq>());
const TERN_CTL_STATS: u32 = ioc(IOC_READ, 0x14, core::mem::size_of::<TernStats>());
const TERN_CTL_POOL_INFO: u32 = ioc(IOC_READ | IOC_WRITE, 0x15, core::mem::size_of::<TernPoolReq>());
#[allow(dead_code)]
const _UNUSED_NONE: u32 = IOC_NONE;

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

/// Petición/respuesta de `CREATE`, `OPEN`, `DESTROY` y `POOL_INFO` (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TernPoolReq {
    /// Nombre ASCII terminado en NUL (`[A-Za-z0-9._-]`, 1..=31 caracteres).
    name: [u8; TERN_NAME_MAX],
    /// Entrada: tamaño pedido en bytes (se redondea a páginas; `0` = solo abrir). Salida: tamaño real.
    size_bytes: u64,
    /// Entrada: `TERN_POOL_*`. Salida: flags reales del pool.
    flags: u64,
    /// Salida: descriptores que tienen el pool abierto ahora mismo.
    handles: u64,
    /// Salida: `1` si esta llamada creó el pool, `0` si ya existía.
    created: u64,
}

/// Entrada de `LIST` (56 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TernPoolEntry {
    name: [u8; TERN_NAME_MAX],
    size_bytes: u64,
    handles: u64,
    flags: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TernListReq {
    user_ptr: u64,
    max_entries: u64,
    /// Salida: total de pools existentes.
    total: u64,
    /// Salida: entradas escritas en `user_ptr`.
    written: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TernStats {
    total_bytes: u64,
    max_total_bytes: u64,
    max_pool_bytes: u64,
    pools: u64,
    max_pools: u64,
}

// El ABI debe coincidir byte a byte con `ternram-client` (verificado también en sus tests).
const _: () = assert!(core::mem::size_of::<TernPoolReq>() == 64);
const _: () = assert!(core::mem::size_of::<TernPoolEntry>() == 56);
const _: () = assert!(core::mem::size_of::<TernListReq>() == 32);
const _: () = assert!(core::mem::size_of::<TernStats>() == 40);
const _: () = assert!(TERN_CTL_CREATE == 0xC040_5410);
const _: () = assert!(TERN_CTL_LIST == 0xC020_5413);
const _: () = assert!(TERN_CTL_STATS == 0x8028_5414);

// ============================================================================
// Símbolos del Kernel Linux para vmalloc_user / remap_vmalloc_range / vfree
// ============================================================================

extern "C" {
    fn vmalloc_user_noprof(size: usize) -> *mut c_void;
    fn vfree(addr: *const c_void);
    fn remap_vmalloc_range(vma: *mut c_void, addr: *mut c_void, pgoff: usize) -> i32;
}

// ============================================================================
// Pools nombrados y registro global (protegido por un único Mutex del kernel)
// ============================================================================

/// RAM total reservada por todos los pools (cuota global, sin lock).
static TOTAL_BYTES: AtomicUsize = AtomicUsize::new(0);

struct Pool {
    name: [u8; TERN_NAME_MAX],
    ptr: *mut c_void,
    size: usize,
    slot_bytes: usize,
    flags: u64,
    /// Descriptores que tienen este pool abierto (se modifica con el registro bloqueado).
    handles: AtomicU64,
    destroyed: AtomicBool,
    active_mode: AtomicU64,
    active_trits: AtomicU64,
    active_used_bytes: AtomicU64,
}

// SAFETY: `ptr` es memoria `vmalloc_user` exclusiva del pool; el acceso concurrente de datos
// lo coordina user-space igual que en `ternram` v0.2 y los metadatos son atómicos.
unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

impl Pool {
    /// Reserva cuota global + `vmalloc_user` (cero-inicializada). `size` ya viene alineado a página.
    fn alloc(name: [u8; TERN_NAME_MAX], size: usize, flags: u64) -> Result<Pool> {
        let prev = TOTAL_BYTES.fetch_add(size, Ordering::AcqRel);
        if prev.saturating_add(size) > max_total_bytes() {
            TOTAL_BYTES.fetch_sub(size, Ordering::AcqRel);
            return Err(code::ENOSPC);
        }
        // SAFETY: `size` > 0 y múltiplo de página.
        let ptr = unsafe { vmalloc_user_noprof(size) };
        if ptr.is_null() {
            TOTAL_BYTES.fetch_sub(size, Ordering::AcqRel);
            return Err(code::ENOMEM);
        }
        Ok(Pool {
            name,
            ptr,
            size,
            slot_bytes: (size / 2) & !(PAGE_SIZE - 1),
            flags,
            handles: AtomicU64::new(0),
            destroyed: AtomicBool::new(false),
            active_mode: AtomicU64::new(MODE_PAIR_3BIT_PURE),
            active_trits: AtomicU64::new(0),
            active_used_bytes: AtomicU64::new(0),
        })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `ptr` vino de `vmalloc_user_noprof` y esta es la última referencia al pool.
            unsafe { vfree(self.ptr) };
            TOTAL_BYTES.fetch_sub(self.size, Ordering::AcqRel);
            pr_info!(
                "ternram_ctl: pool '{}' liberado ({} MiB devueltos a Linux)\n",
                name_str(&self.name),
                self.size / MIB
            );
        }
    }
}

struct Registry {
    pools: KVec<Arc<Pool>>,
}

kernel::sync::global_lock! {
    // SAFETY: Se inicializa en `TernRamCtlModule::init` antes del primer uso.
    unsafe(uninit) static TERN_REG: Mutex<Registry> = Registry { pools: KVec::new() };
}

fn name_str(name: &[u8; TERN_NAME_MAX]) -> &str {
    let len = name.iter().position(|&b| b == 0).unwrap_or(TERN_NAME_MAX);
    core::str::from_utf8(&name[..len]).unwrap_or("?")
}

/// Valida y normaliza un nombre de pool (ASCII `[A-Za-z0-9._-]`, 1..=31, resto en ceros).
fn parse_name(raw: &[u8; TERN_NAME_MAX]) -> Result<[u8; TERN_NAME_MAX]> {
    let len = raw
        .iter()
        .position(|&b| b == 0)
        .ok_or(code::EINVAL)?;
    if len == 0 {
        return Err(code::EINVAL);
    }
    let mut out = [0u8; TERN_NAME_MAX];
    for (i, &b) in raw[..len].iter().enumerate() {
        let ok = b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-';
        if !ok {
            return Err(code::EINVAL);
        }
        out[i] = b;
    }
    Ok(out)
}

fn round_up_pages(size: u64) -> Result<usize> {
    let size = usize::try_from(size).map_err(|_| code::EINVAL)?;
    let rounded = size
        .checked_add(PAGE_SIZE - 1)
        .ok_or(code::EINVAL)?
        & !(PAGE_SIZE - 1);
    Ok(rounded)
}

fn lookup(guard: &GlobalGuard<TERN_REG>, name: &[u8; TERN_NAME_MAX]) -> Option<Arc<Pool>> {
    guard.pools.iter().find(|p| &p.name == name).cloned()
}

fn fill_req(req: &mut TernPoolReq, pool: &Pool, created: bool) {
    req.name = pool.name;
    req.size_bytes = pool.size as u64;
    req.flags = pool.flags;
    req.handles = pool.handles.load(Ordering::Acquire);
    req.created = created as u64;
}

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
// Operaciones de datos sobre un pool (Ring 0)
// ============================================================================

fn handle_load_trits(p: &Pool, req: &mut TernLoadReq) -> Result {
    let pool = p.ptr;
    let slot_bytes = p.slot_bytes;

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

    if required_bytes > slot_bytes {
        return Err(code::ENOSPC);
    }

    // SAFETY: `req.slot` es 0 o 1 y `slot_bytes * 2 <= p.size`.
    let slot_base = unsafe { (pool as *mut u8).add((req.slot as usize) * slot_bytes) as *mut c_void };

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
                    // SAFETY: `blk_out_idx` está dentro de `required_bytes <= slot_bytes`.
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
                    // SAFETY: `blk_out_idx` está dentro de `required_bytes <= slot_bytes`.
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

    p.active_mode.store(req.mode, Ordering::Release);
    p.active_trits.store(n_trits as u64, Ordering::Release);
    p.active_used_bytes
        .store(required_bytes as u64, Ordering::Release);

    Ok(())
}

fn handle_sum_kernel(p: &Pool) -> Result<TernSumRes> {
    let pool = p.ptr;

    let mode = p.active_mode.load(Ordering::Acquire);
    let n_trits = p.active_trits.load(Ordering::Acquire) as usize;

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

fn handle_dot_kernel(p: &Pool) -> Result<TernSumRes> {
    let pool = p.ptr;

    let mode = p.active_mode.load(Ordering::Acquire);
    let n_trits = p.active_trits.load(Ordering::Acquire) as usize;
    let slot_b_ptr = unsafe { (pool as *const u8).add(p.slot_bytes) as *const c_void };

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

fn handle_get_trit(p: &Pool, req: &mut TernGetReq) -> Result {
    let pool = p.ptr;

    let n_trits = p.active_trits.load(Ordering::Acquire);
    if req.idx >= n_trits {
        return Err(code::EINVAL);
    }

    let idx = req.idx as usize;
    let mode = p.active_mode.load(Ordering::Acquire);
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
// Operaciones de control: CREATE / OPEN / DESTROY / LIST / STATS
// ============================================================================

/// Descriptor abierto sobre `/dev/ternram-ctl`: queda ligado a un único pool tras `CREATE`/`OPEN`.
struct TernRamCtl {
    bound: GlobalLockedBy<Option<Arc<Pool>>, TERN_REG>,
}

/// Liga este descriptor a un pool que ya existe en el registro.
fn bind_existing(
    me: &TernRamCtl,
    guard: &mut GlobalGuard<TERN_REG>,
    pool: Arc<Pool>,
    req: &mut TernPoolReq,
    excl: bool,
) -> Result {
    if excl {
        return Err(code::EEXIST);
    }
    if req.size_bytes != 0 && round_up_pages(req.size_bytes)? != pool.size {
        // Se pidió un tamaño distinto al del pool ya existente.
        return Err(code::EINVAL);
    }
    pool.handles.fetch_add(1, Ordering::AcqRel);
    *me.bound.as_mut(guard) = Some(pool.clone());
    fill_req(req, &pool, false);
    Ok(())
}

fn ctl_create(me: &TernRamCtl, req: &mut TernPoolReq) -> Result {
    let name = parse_name(&req.name)?;
    let excl = req.flags & TERN_POOL_EXCL != 0;
    let want_flags = req.flags & TERN_POOL_AUTO_FREE;

    {
        let mut guard = TERN_REG.lock();
        if me.bound.as_ref(&guard).is_some() {
            return Err(code::EBUSY);
        }
        if let Some(existing) = lookup(&guard, &name) {
            return bind_existing(me, &mut guard, existing, req, excl);
        }
    }

    // No existe: reservar fuera del lock (vmalloc puede dormir bastante con pools grandes).
    if req.size_bytes == 0 {
        return Err(code::EINVAL);
    }
    let size = round_up_pages(req.size_bytes)?;
    if size < 2 * PAGE_SIZE || size > max_pool_bytes() {
        return Err(code::EINVAL);
    }
    let new_pool = Arc::new(Pool::alloc(name, size, want_flags)?, GFP_KERNEL)?;

    let mut guard = TERN_REG.lock();
    if me.bound.as_ref(&guard).is_some() {
        return Err(code::EBUSY); // `new_pool` se libera sola
    }
    if let Some(existing) = lookup(&guard, &name) {
        // Otro proceso lo creó mientras reservábamos: descartar el nuestro y abrir el existente.
        drop(new_pool);
        return bind_existing(me, &mut guard, existing, req, excl);
    }
    if guard.pools.len() >= max_pools() {
        return Err(code::ENOSPC);
    }
    guard.pools.push(new_pool.clone(), GFP_KERNEL)?;
    new_pool.handles.store(1, Ordering::Release);
    *me.bound.as_mut(&mut guard) = Some(new_pool.clone());
    fill_req(req, &new_pool, true);
    let auto_note = if (want_flags & TERN_POOL_AUTO_FREE) != 0 {
        ", auto-free"
    } else {
        ""
    };
    pr_info!(
        "ternram_ctl: pool '{}' creado ({} MiB{})\n",
        name_str(&name),
        size / MIB,
        auto_note
    );
    Ok(())
}

fn ctl_open(me: &TernRamCtl, req: &mut TernPoolReq) -> Result {
    let name = parse_name(&req.name)?;
    let mut guard = TERN_REG.lock();
    if me.bound.as_ref(&guard).is_some() {
        return Err(code::EBUSY);
    }
    let pool = lookup(&guard, &name).ok_or(code::ENOENT)?;
    bind_existing(me, &mut guard, pool, req, false)
}

/// Borra el pool: libera el nombre de inmediato y la RAM en cuanto se cierre el último descriptor.
/// Con `name` vacío borra el pool al que está ligado este descriptor.
fn ctl_destroy(me: &TernRamCtl, req: &mut TernPoolReq) -> Result {
    // Declarado antes del guard para que el Arc se suelte *después* de liberar el lock.
    let mut removed: Option<Arc<Pool>> = None;
    let mut guard = TERN_REG.lock();

    let target: Arc<Pool> = if req.name[0] == 0 {
        me.bound.as_ref(&guard).clone().ok_or(code::ENXIO)?
    } else {
        let name = parse_name(&req.name)?;
        lookup(&guard, &name).ok_or(code::ENOENT)?
    };

    let idx = guard
        .pools
        .iter()
        .position(|p| p.ptr == target.ptr)
        .ok_or(code::ENOENT)?;
    removed = guard.pools.remove(idx).ok().or(removed);
    target.destroyed.store(true, Ordering::Release);
    fill_req(req, &target, false);
    drop(removed);
    pr_info!(
        "ternram_ctl: pool '{}' borrado ({} descriptor(es) aún abiertos; RAM libre al cerrarlos)\n",
        name_str(&target.name),
        target.handles.load(Ordering::Acquire)
    );
    Ok(())
}

fn ctl_list(req: &mut TernListReq) -> Result {
    let mut entries: KVec<TernPoolEntry> = KVec::new();
    let total;
    {
        let guard = TERN_REG.lock();
        total = guard.pools.len();
        let take = total.min(req.max_entries as usize).min(HARD_MAX_POOLS);
        for p in guard.pools.iter().take(take) {
            entries.push(
                TernPoolEntry {
                    name: p.name,
                    size_bytes: p.size as u64,
                    handles: p.handles.load(Ordering::Acquire),
                    flags: p.flags,
                },
                GFP_KERNEL,
            )?;
        }
    }

    if !entries.is_empty() {
        let entry_size = core::mem::size_of::<TernPoolEntry>();
        let mut writer =
            UserSlice::new(UserPtr::from_addr(req.user_ptr as usize), entries.len() * entry_size)
                .writer();
        for e in entries.iter() {
            // SAFETY: `TernPoolEntry` es `#[repr(C)] + Copy` sin padding (32 + 8 + 8 + 8 bytes).
            let bytes =
                unsafe { core::slice::from_raw_parts((e as *const TernPoolEntry) as *const u8, entry_size) };
            writer.write_slice(bytes)?;
        }
    }
    req.total = total as u64;
    req.written = entries.len() as u64;
    Ok(())
}

fn ctl_stats() -> TernStats {
    let guard = TERN_REG.lock();
    TernStats {
        total_bytes: TOTAL_BYTES.load(Ordering::Acquire) as u64,
        max_total_bytes: max_total_bytes() as u64,
        max_pool_bytes: max_pool_bytes() as u64,
        pools: guard.pools.len() as u64,
        max_pools: max_pools() as u64,
    }
}

fn bound_pool(me: &TernRamCtl) -> Result<Arc<Pool>> {
    let guard = TERN_REG.lock();
    me.bound.as_ref(&guard).clone().ok_or(code::ENXIO)
}

// ============================================================================
// MiscDevice `/dev/ternram-ctl` (`open`, `ioctl`, `mmap`, `release` vía Drop)
// ============================================================================

impl Drop for TernRamCtl {
    /// Se ejecuta al cerrarse el descriptor (incluso si el proceso muere) y cuando ya no hay mmaps vivos.
    fn drop(&mut self) {
        // Declarados antes del guard: se sueltan después de liberar el lock.
        let mut removed: Option<Arc<Pool>> = None;
        let mut guard = TERN_REG.lock();
        let Some(pool) = self.bound.as_mut(&mut guard).take() else {
            return;
        };
        let left = pool.handles.fetch_sub(1, Ordering::AcqRel).saturating_sub(1);
        if left == 0
            && pool.flags & TERN_POOL_AUTO_FREE != 0
            && !pool.destroyed.load(Ordering::Acquire)
        {
            if let Some(idx) = guard.pools.iter().position(|p| p.ptr == pool.ptr) {
                removed = guard.pools.remove(idx).ok();
                pool.destroyed.store(true, Ordering::Release);
            }
        }
        drop(guard);
        drop(removed);
        drop(pool); // si era la última referencia, `Pool::drop` hace vfree
    }
}

#[vtable]
impl MiscDevice for TernRamCtl {
    type Ptr = KBox<Self>;

    fn open(_file: &File, _misc: &MiscDeviceRegistration<Self>) -> Result<Self::Ptr> {
        Ok(KBox::new(
            TernRamCtl {
                bound: GlobalLockedBy::new(None),
            },
            GFP_KERNEL,
        )?)
    }

    fn ioctl(me: &Self, _file: &File, cmd: u32, arg: usize) -> Result<isize> {
        match cmd {
            // ---- control de pools ----
            TERN_CTL_CREATE => {
                let mut req: TernPoolReq = read_user_struct(arg)?;
                ctl_create(me, &mut req)?;
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            TERN_CTL_OPEN => {
                let mut req: TernPoolReq = read_user_struct(arg)?;
                ctl_open(me, &mut req)?;
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            TERN_CTL_DESTROY => {
                let mut req: TernPoolReq = read_user_struct(arg)?;
                ctl_destroy(me, &mut req)?;
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            TERN_CTL_LIST => {
                let mut req: TernListReq = read_user_struct(arg)?;
                ctl_list(&mut req)?;
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            TERN_CTL_STATS => {
                write_user_struct(arg, &ctl_stats())?;
                Ok(0)
            }
            TERN_CTL_POOL_INFO => {
                let mut req: TernPoolReq = read_user_struct(arg)?;
                let pool = bound_pool(me)?;
                fill_req(&mut req, &pool, false);
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            // ---- operaciones de datos sobre el pool ligado a este descriptor ----
            TERN_IOCTL_GET_INFO => {
                let pool = bound_pool(me)?;
                let info = TernInfo {
                    pool_bytes: pool.size as u64,
                    active_mode: pool.active_mode.load(Ordering::Acquire),
                    n_trits: pool.active_trits.load(Ordering::Acquire),
                    used_bytes: pool.active_used_bytes.load(Ordering::Acquire),
                };
                write_user_struct(arg, &info)?;
                Ok(0)
            }
            TERN_IOCTL_LOAD_TRITS => {
                let pool = bound_pool(me)?;
                let mut req: TernLoadReq = read_user_struct(arg)?;
                handle_load_trits(&pool, &mut req)?;
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            TERN_IOCTL_SUM_KERNEL => {
                let pool = bound_pool(me)?;
                let res = handle_sum_kernel(&pool)?;
                write_user_struct(arg, &res)?;
                Ok(0)
            }
            TERN_IOCTL_GET_TRIT => {
                let pool = bound_pool(me)?;
                let mut req: TernGetReq = read_user_struct(arg)?;
                handle_get_trit(&pool, &mut req)?;
                write_user_struct(arg, &req)?;
                Ok(0)
            }
            TERN_IOCTL_DOT_KERNEL => {
                let pool = bound_pool(me)?;
                let res = handle_dot_kernel(&pool)?;
                write_user_struct(arg, &res)?;
                Ok(0)
            }
            TERN_IOCTL_CLEAR => {
                let pool = bound_pool(me)?;
                // SAFETY: `pool.ptr` apunta a `pool.size` bytes válidos reservados por `vmalloc_user_noprof`.
                unsafe { core::ptr::write_bytes(pool.ptr as *mut u8, 0, pool.size) };
                pool.active_trits.store(0, Ordering::Release);
                pool.active_used_bytes.store(0, Ordering::Release);
                Ok(0)
            }
            _ => Err(code::ENOTTY),
        }
    }

    fn mmap(me: &Self, _file: &File, vma: &VmaNew) -> Result {
        let pool = bound_pool(me)?;

        let raw_vma = vma.as_ptr();
        // SAFETY: `raw_vma` es un puntero válido provisto por el subsistema `mm` durante `mmap`.
        let pgoff = unsafe { (*raw_vma).vm_pgoff } as usize;
        let vma_len = vma.end().saturating_sub(vma.start());
        let byte_off = pgoff.checked_mul(PAGE_SIZE).ok_or(code::EINVAL)?;

        if vma_len == 0 || byte_off.checked_add(vma_len).map_or(true, |end| end > pool.size) {
            return Err(code::EINVAL);
        }

        // SAFETY: `pool.ptr` fue reservado con `vmalloc_user_noprof(pool.size)` y `byte_off + vma_len <= pool.size`.
        // El mapeo retiene una referencia al `struct file`, por lo que este `Arc<Pool>` (en `me.bound`)
        // sigue vivo hasta el munmap + close final.
        let ret = unsafe { remap_vmalloc_range(raw_vma as *mut c_void, pool.ptr, pgoff) };
        if ret != 0 {
            return Err(Error::from_errno(ret));
        }

        Ok(())
    }
}

// ============================================================================
// Ciclo de vida del módulo: al descargarse libera cualquier pool que siga persistiendo
// ============================================================================

struct RegistryGuard;

impl Drop for RegistryGuard {
    fn drop(&mut self) {
        let mut guard = TERN_REG.lock();
        guard.pools.clear();
    }
}

struct TernRamCtlModule {
    _reg: Pin<KBox<MiscDeviceRegistration<TernRamCtl>>>,
    // Se declara después de `_reg`: primero se desregistra el dispositivo, luego se vacía el registro.
    _registry_guard: RegistryGuard,
}

impl kernel::Module for TernRamCtlModule {
    fn init(_module: &'static ThisModule) -> Result<Self> {
        // SAFETY: Se llama exactamente una vez, antes de cualquier otro uso de `TERN_REG`.
        unsafe { TERN_REG.init() };

        let opts = MiscDeviceOptions {
            name: c"ternram-ctl",
        };
        let reg = KBox::pin_init(MiscDeviceRegistration::register(opts), GFP_KERNEL)?;

        pr_info!(
            "ternram_ctl: /dev/ternram-ctl listo (pools dinámicos; máx {} pools, {} MiB por pool, {} MiB en total)\n",
            max_pools(),
            max_pool_bytes() / MIB,
            max_total_bytes() / MIB
        );

        Ok(Self {
            _reg: reg,
            _registry_guard: RegistryGuard,
        })
    }
}
