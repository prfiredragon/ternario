use std::ffi::c_void;
<<<<<<< HEAD
use std::hint::black_box;
=======
use std::fs::OpenOptions;
use std::hint::black_box;
use std::os::fd::AsRawFd;
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
use std::path::Path;
use std::time::{Duration, Instant};

use ternario_core::{decode_pair_3bit_single, BitplaneBlock64, Pair3BitBlock128};
<<<<<<< HEAD
use ternram_client::{TernPool, CTL_PATH, FLAG_AUTO_FREE, FLAG_EXCL};
=======
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897

use crate::parallel::{
    dot_bitplane_raw, dot_pair3bit_raw, sum_bitplane_raw, sum_pair3bit_raw,
};
use crate::{format_gib_per_s, format_gtrits_per_s, format_mib, L3Evictor};

<<<<<<< HEAD
const MODE_BITPLANE_2BIT: u64 = 0;
const MODE_PAIR_3BIT_PURE: u64 = 1;

=======
const DEV_PATH: &str = "/dev/ternram";

const MODE_BITPLANE_2BIT: u64 = 0;
const MODE_PAIR_3BIT_PURE: u64 = 1;

const TERN_IOCTL_GET_INFO: libc_ulong = 0x8020_5401;
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
const TERN_IOCTL_LOAD_TRITS: libc_ulong = 0xC028_5402;
const TERN_IOCTL_SUM_KERNEL: libc_ulong = 0x8018_5403;
const TERN_IOCTL_GET_TRIT: libc_ulong = 0xC010_5404;
const TERN_IOCTL_DOT_KERNEL: libc_ulong = 0x8018_5405;

<<<<<<< HEAD
=======
const PROT_READ: i32 = 0x1;
const PROT_WRITE: i32 = 0x2;
const MAP_SHARED: i32 = 0x01;
const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
#[allow(non_camel_case_types)]
type libc_ulong = u64;

extern "C" {
    fn ioctl(fd: i32, request: libc_ulong, ...) -> i32;
<<<<<<< HEAD
=======
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct TernInfo {
    pool_bytes: u64,
    active_mode: u64,
    n_trits: u64,
    used_bytes: u64,
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct TernLoadReq {
    user_ptr: u64,
    n_trits: u64,
    mode: u64,
    slot: u64,
    kernel_ns: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct TernSumRes {
    sum: i64,
    kernel_ns: u64,
    n_trits: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct TernGetReq {
    idx: u64,
    value: i64,
}

pub struct KernelBaseline {
    pub bin_sum_sec: f64,
    pub bin_dot_sec: f64,
    pub bin_rand_ns: f64,
    pub ref_sum_exact: i64,
    pub ref_dot_exact: i64,
    pub ref_sum_3bit_pure: i64,
    pub ref_dot_3bit_pure: i64,
}

pub fn is_kernel_device_present() -> bool {
<<<<<<< HEAD
    Path::new(CTL_PATH).exists()
=======
    Path::new(DEV_PATH).exists()
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
}

pub fn run_kernel_comparison(
    raw_a: &[i8],
    raw_b: &[i8],
    iters: usize,
    random_ops: usize,
    threads: usize,
    evictor: &mut L3Evictor,
    base: &KernelBaseline,
) {
<<<<<<< HEAD
    let n_trits = raw_a.len();
    let slot_needed = (n_trits.div_ceil(64) * std::mem::size_of::<BitplaneBlock64>()).div_ceil(4096) * 4096;
    let requested_bytes = (slot_needed * 2).max(8192);
    let pool_name = format!("bench-{}", std::process::id());

    let pool = match TernPool::create(&pool_name, requested_bytes as u64, FLAG_AUTO_FREE | FLAG_EXCL) {
        Ok(p) => p,
        Err(e) => {
            eprintln!(
                "\n[Aviso] No se pudo crear el pool '{}' ({:.2} MiB) en {}: {}",
                pool_name,
                format_mib(requested_bytes),
                CTL_PATH,
                e
=======
    let file = match OpenOptions::new().read(true).write(true).open(DEV_PATH) {
        Ok(f) => f,
        Err(e) => {
            eprintln!(
                "\n[Aviso] {} existe pero no se pudo abrir ({}). Ejecuta `sudo chmod 666 {}` o corre con `sudo`.",
                DEV_PATH, e, DEV_PATH
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
            );
            return;
        }
    };
<<<<<<< HEAD
    let fd = pool.as_raw_fd();
    let pool_bytes = pool.len();
    let slot_bytes = (pool_bytes / 2) & !4095;
    let mapped_ptr = pool.as_mut_ptr() as *const c_void;
    let mapped_b_ptr = unsafe { (mapped_ptr as *const u8).add(slot_bytes) as *const c_void };

=======
    let fd = file.as_raw_fd();

    let mut info = TernInfo::default();
    let ret = unsafe { ioctl(fd, TERN_IOCTL_GET_INFO, &mut info as *mut TernInfo) };
    if ret < 0 {
        eprintln!(
            "Error en ioctl(TERN_IOCTL_GET_INFO): {}",
            std::io::Error::last_os_error()
        );
        return;
    }

    let pool_bytes = info.pool_bytes as usize;
    let slot_bytes = pool_bytes / 2;
    let mapped_ptr = unsafe {
        mmap(
            std::ptr::null_mut(),
            pool_bytes,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd,
            0,
        )
    };
    if mapped_ptr == MAP_FAILED {
        eprintln!(
            "Error en mmap({}): {}",
            DEV_PATH,
            std::io::Error::last_os_error()
        );
        return;
    }
    let mapped_b_ptr = unsafe { (mapped_ptr as *const u8).add(slot_bytes) as *const c_void };

    let n_trits = raw_a.len();
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    let base_sum_gt = format_gtrits_per_s(n_trits, base.bin_sum_sec);
    let base_dot_gt = format_gtrits_per_s(n_trits, base.bin_dot_sec);

    println!("\n==========================================================================================================");
<<<<<<< HEAD
    println!("  FASE 2: COMPARATIVA KERNEL {} (pool '{}' · Ring 0 ioctl vs mmap Zero-Copy)", CTL_PATH, pool_name);
    println!("==========================================================================================================");
    println!(
        "  Pool creado en Kernel    : '{}' · {:.2} MiB físicos (Slot A: {:.0} MiB + Slot B: {:.0} MiB)",
        pool_name,
=======
    println!("  FASE 2: COMPARATIVA KERNEL /dev/ternram (Suma + Producto Punto A·B en Ring 0 ioctl vs mmap Zero-Copy)");
    println!("==========================================================================================================");
    println!(
        "  Pool reservado en Kernel : {:.2} MiB físicos (Slot A: {:.0} MiB + Slot B: {:.0} MiB)",
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
        format_mib(pool_bytes),
        format_mib(slot_bytes),
        format_mib(slot_bytes)
    );
    println!(
        "  Baseline Binario (i8)    : Suma {:.2} ms ({:.2} GT/s) | Dot A·B {:.2} ms ({:.2} GT/s) | Rand {:.2} ns",
        base.bin_sum_sec * 1000.0,
        base_sum_gt,
        base.bin_dot_sec * 1000.0,
        base_dot_gt,
        base.bin_rand_ns
    );
    println!("----------------------------------------------------------------------------------------------------------");
    println!(
        "{:<42} | {:>9} | {:>9} | {:>9} | {:>9} | {:>11}",
        "Modo / Canal de Acceso", "Suma GT/s", "vs Bin", "Dot GT/s", "vs Bin", "Rand Lat"
    );
    println!("-------------------------------------------+-----------+-----------+-----------+-----------+------------");

    for &(mode, label, expected_sum, expected_dot, used_bytes_one) in &[
        (
            MODE_BITPLANE_2BIT,
            "Kernel 2-bit Bitplane",
            base.ref_sum_exact,
            base.ref_dot_exact,
            n_trits.div_ceil(64) * std::mem::size_of::<BitplaneBlock64>(),
        ),
        (
            MODE_PAIR_3BIT_PURE,
            "Kernel 3-bit->2-trit Pura u64",
            base.ref_sum_3bit_pure,
            base.ref_dot_3bit_pure,
            n_trits.div_ceil(128) * std::mem::size_of::<Pair3BitBlock128>(),
        ),
    ] {
        // 1. Cargar Vector A (slot 0) y Vector B (slot 1) dentro del Kernel
        let mut req_a = TernLoadReq {
            user_ptr: raw_a.as_ptr() as u64,
            n_trits: n_trits as u64,
            mode,
            slot: 0,
            kernel_ns: 0,
        };
        let mut req_b = TernLoadReq {
            user_ptr: raw_b.as_ptr() as u64,
            n_trits: n_trits as u64,
            mode,
            slot: 1,
            kernel_ns: 0,
        };
        let t_load = Instant::now();
        let rc_a = unsafe { ioctl(fd, TERN_IOCTL_LOAD_TRITS, &mut req_a as *mut TernLoadReq) };
        let rc_b = unsafe { ioctl(fd, TERN_IOCTL_LOAD_TRITS, &mut req_b as *mut TernLoadReq) };
        let load_wall = t_load.elapsed();
        if rc_a < 0 || rc_b < 0 {
            eprintln!(
                "Error cargando modo {} ({:.2} MiB/vector > {:.2} MiB/slot): {}",
                mode,
                format_mib(used_bytes_one),
                format_mib(slot_bytes),
                std::io::Error::last_os_error()
            );
            continue;
        }
        println!(
            "  [Carga Ring 0 A+B -> {} ({:.1}+{:.1} MiB)]: {:.2} ms total | {:.2} GiB/s bin->tern",
            label,
            format_mib(used_bytes_one),
            format_mib(used_bytes_one),
            load_wall.as_secs_f64() * 1000.0,
            format_gib_per_s(n_trits * 2, load_wall.as_secs_f64())
        );

        // 2. Medir Suma y Dot A·B en Ring 0 (ioctl)
        let mut sum_wall = Vec::with_capacity(iters);
        let mut dot_wall = Vec::with_capacity(iters);
        let mut dot_r0 = Vec::with_capacity(iters);

        for run in 0..=iters {
            evictor.flush_l3();
            let mut res = TernSumRes::default();
            let t0 = Instant::now();
            let rc = unsafe { ioctl(fd, TERN_IOCTL_SUM_KERNEL, &mut res as *mut TernSumRes) };
            let dt = t0.elapsed();
            assert_eq!(rc, 0);
            assert_eq!(res.sum, expected_sum, "Suma Ring 0 no coincide");
            if run > 0 {
                sum_wall.push(dt);
            }
        }

        for run in 0..=iters {
            evictor.flush_l3();
            let mut res = TernSumRes::default();
            let t0 = Instant::now();
            let rc = unsafe { ioctl(fd, TERN_IOCTL_DOT_KERNEL, &mut res as *mut TernSumRes) };
            let dt = t0.elapsed();
            assert_eq!(rc, 0);
            assert_eq!(res.sum, expected_dot, "Dot A·B Ring 0 no coincide");
            if run > 0 {
                dot_wall.push(dt);
                dot_r0.push(Duration::from_nanos(res.kernel_ns));
            }
        }

        sum_wall.sort_unstable();
        dot_wall.sort_unstable();
        dot_r0.sort_unstable();
        let ioctl_sum_sec = sum_wall[sum_wall.len() / 2].as_secs_f64();
        let ioctl_dot_sec = dot_wall[dot_wall.len() / 2].as_secs_f64();
        let ioctl_dot_r0_sec = dot_r0[dot_r0.len() / 2].as_secs_f64();

        // Latencia aleatoria vía ioctl (200k saltos)
        let ioctl_rand_ops = random_ops.min(200_000);
        let mask = n_trits - 1;
        evictor.flush_l3();
        let mut state: usize = 0x5A5A_1234_9E37_79B9usize & mask;
        let mut chk = 0i64;
        let t_r = Instant::now();
        for _ in 0..ioctl_rand_ops {
            let mut greq = TernGetReq {
                idx: state as u64,
                value: 0,
            };
            let rc = unsafe { ioctl(fd, TERN_IOCTL_GET_TRIT, &mut greq as *mut TernGetReq) };
            debug_assert_eq!(rc, 0);
            let t = greq.value as i8;
            chk = chk.wrapping_add(t as i64);
            let delta = ((t + 2) as usize).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(delta | 1)
                & mask;
        }
        let ioctl_rand_ns = t_r.elapsed().as_nanos() as f64 / (ioctl_rand_ops as f64);
        black_box((state, chk));

        let ioctl_sum_gt = format_gtrits_per_s(n_trits, ioctl_sum_sec);
        let ioctl_dot_gt = format_gtrits_per_s(n_trits, ioctl_dot_sec);
        let ioctl_dot_bus = format_gib_per_s(used_bytes_one * 2, ioctl_dot_r0_sec);

        println!(
            "{:<42} | {:>9.2} | {:>8.2}x | {:>9.2} | {:>8.2}x | {:>8.1} ns",
            format!("{} [ioctl Ring 0]", label),
            ioctl_sum_gt,
            ioctl_sum_gt / base_sum_gt,
            ioctl_dot_gt,
            ioctl_dot_gt / base_dot_gt,
            ioctl_rand_ns
        );
        println!(
            "   └─ Dot A·B en Ring 0: {:.2} ms | Bus DDR4 físico: {:.2} GiB/s",
            ioctl_dot_r0_sec * 1000.0,
            ioctl_dot_bus
        );

        // 3. Medir Suma, Dot A·B y Latencia Aleatoria vía mmap Zero-Copy
        let mut mmap_sum_samples = Vec::with_capacity(iters);
        let mut mmap_dot_samples = Vec::with_capacity(iters);

        for run in 0..=iters {
            evictor.flush_l3();
            let t0 = Instant::now();
            let acc = unsafe { sum_mmap_slice(mapped_ptr, mode, n_trits, threads) };
            let dt = t0.elapsed();
            assert_eq!(black_box(acc), expected_sum, "Suma vía mmap no coincide");
            if run > 0 {
                mmap_sum_samples.push(dt);
            }
        }

        for run in 0..=iters {
            evictor.flush_l3();
            let t0 = Instant::now();
            let acc = unsafe { dot_mmap_slices(mapped_ptr, mapped_b_ptr, mode, n_trits, threads) };
            let dt = t0.elapsed();
            assert_eq!(black_box(acc), expected_dot, "Dot A·B vía mmap no coincide");
            if run > 0 {
                mmap_dot_samples.push(dt);
            }
        }

        mmap_sum_samples.sort_unstable();
        mmap_dot_samples.sort_unstable();
        let mmap_sum_sec = mmap_sum_samples[mmap_sum_samples.len() / 2].as_secs_f64();
        let mmap_dot_sec = mmap_dot_samples[mmap_dot_samples.len() / 2].as_secs_f64();

        evictor.flush_l3();
        let mmap_rand_ns = unsafe { rand_mmap_latency(mapped_ptr, mode, n_trits, random_ops) };

        let mmap_sum_gt = format_gtrits_per_s(n_trits, mmap_sum_sec);
        let mmap_dot_gt = format_gtrits_per_s(n_trits, mmap_dot_sec);
        let mmap_dot_bus = format_gib_per_s(used_bytes_one * 2, mmap_dot_sec);

        println!(
            "{:<42} | {:>9.2} | {:>8.2}x | {:>9.2} | {:>8.2}x | {:>8.2} ns",
            format!("{} [mmap Zero-Copy]", label),
            mmap_sum_gt,
            mmap_sum_gt / base_sum_gt,
            mmap_dot_gt,
            mmap_dot_gt / base_dot_gt,
            mmap_rand_ns
        );
        println!(
            "   └─ Dot A·B vía mmap: {:.2} ms | Bus DDR4 físico: {:.2} GiB/s",
            mmap_dot_sec * 1000.0,
            mmap_dot_bus
        );
    }

    println!("==========================================================================================================");
<<<<<<< HEAD
    match pool.destroy() {
        Ok(req) => println!(
            "  Pool '{}' eliminado ({:.2} MiB devueltos a Linux).",
            ternram_client::name_to_string(&req.name),
            format_mib(req.size_bytes as usize)
        ),
        Err(e) => eprintln!("  [Aviso] Error eliminando pool '{}': {}", pool_name, e),
=======
    unsafe {
        munmap(mapped_ptr, pool_bytes);
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
    }
}

unsafe fn sum_mmap_slice(ptr: *const c_void, mode: u64, n_trits: usize, threads: usize) -> i64 {
    match mode {
        MODE_BITPLANE_2BIT => {
            let slice =
                std::slice::from_raw_parts(ptr as *const BitplaneBlock64, n_trits.div_ceil(64));
            sum_bitplane_raw(slice, threads)
        }
        MODE_PAIR_3BIT_PURE => {
            let slice =
                std::slice::from_raw_parts(ptr as *const Pair3BitBlock128, n_trits.div_ceil(128));
            sum_pair3bit_raw(slice, threads)
        }
        _ => 0,
    }
}

unsafe fn dot_mmap_slices(
    ptr_a: *const c_void,
    ptr_b: *const c_void,
    mode: u64,
    n_trits: usize,
    threads: usize,
) -> i64 {
    match mode {
        MODE_BITPLANE_2BIT => {
            let n = n_trits.div_ceil(64);
            let sa = std::slice::from_raw_parts(ptr_a as *const BitplaneBlock64, n);
            let sb = std::slice::from_raw_parts(ptr_b as *const BitplaneBlock64, n);
            dot_bitplane_raw(sa, sb, threads)
        }
        MODE_PAIR_3BIT_PURE => {
            let n = n_trits.div_ceil(128);
            let sa = std::slice::from_raw_parts(ptr_a as *const Pair3BitBlock128, n);
            let sb = std::slice::from_raw_parts(ptr_b as *const Pair3BitBlock128, n);
            dot_pair3bit_raw(sa, sb, threads)
        }
        _ => 0,
    }
}

unsafe fn rand_mmap_latency(
    ptr: *const c_void,
    mode: u64,
    n_trits: usize,
    random_ops: usize,
) -> f64 {
    let mask = n_trits - 1;
    let mut m_state: usize = 0x5A5A_1234_9E37_79B9usize & mask;
    let mut m_chk = 0i64;
    let t_mr = Instant::now();
    match mode {
        MODE_BITPLANE_2BIT => {
            let slice =
                std::slice::from_raw_parts(ptr as *const BitplaneBlock64, n_trits.div_ceil(64));
            for _ in 0..random_ops {
                let blk = *slice.get_unchecked(m_state >> 6);
                let shift = m_state & 63;
                let t = (((blk.pos >> shift) & 1) as i8) - (((blk.neg >> shift) & 1) as i8);
                m_chk = m_chk.wrapping_add(t as i64);
                let delta = ((t + 2) as usize).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                m_state = m_state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(delta | 1)
                    & mask;
            }
        }
        MODE_PAIR_3BIT_PURE => {
            let slice =
                std::slice::from_raw_parts(ptr as *const Pair3BitBlock128, n_trits.div_ceil(128));
            for _ in 0..random_ops {
                let blk = *slice.get_unchecked(m_state >> 7);
                let pair = (m_state >> 1) & 63;
                let code = (((blk.c0 >> pair) & 1)
                    | (((blk.c1 >> pair) & 1) << 1)
                    | (((blk.c2 >> pair) & 1) << 2)) as u8;
                let (t0, t1) = decode_pair_3bit_single(code);
                let t = if (m_state & 1) == 0 { t0 } else { t1 };
                m_chk = m_chk.wrapping_add(t as i64);
                let delta = ((t + 2) as usize).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                m_state = m_state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(delta | 1)
                    & mask;
            }
        }
        _ => {}
    }
    let dt = t_mr.elapsed();
    black_box((m_state, m_chk));
    dt.as_nanos() as f64 / (random_ops as f64)
}
