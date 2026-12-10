use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

use ternario_core::{
    decode_pair_3bit_single, Bitplane2BitBuffer, BitplaneBlock64, Pair3BitBlock128,
    Pair3BitRestrictedBuffer,
};
use ternram_client::{TernPool, CTL_PATH, FLAG_AUTO_FREE};

use crate::kernel_bench::KernelBaseline;
use crate::parallel::{
    dot_bitplane_raw, dot_pair3bit_raw, sum_bitplane_raw, sum_pair3bit_raw,
};
use crate::{format_gib_per_s, format_gtrits_per_s, format_mib, L3Evictor};

pub fn is_ctl_device_present() -> bool {
    Path::new(CTL_PATH).exists()
}

pub fn run_ctl_comparison(
    raw_a: &[i8],
    raw_b: &[i8],
    iters: usize,
    random_ops: usize,
    threads: usize,
    evictor: &mut L3Evictor,
    base: &KernelBaseline,
) {
    let n_trits = raw_a.len();
    let base_sum_gt = format_gtrits_per_s(n_trits, base.bin_sum_sec);
    let base_dot_gt = format_gtrits_per_s(n_trits, base.bin_dot_sec);

    let enc_bp_a = Bitplane2BitBuffer::encode(raw_a);
    let enc_bp_b = Bitplane2BitBuffer::encode(raw_b);
    let enc_p3_a = Pair3BitRestrictedBuffer::encode(raw_a);
    let enc_p3_b = Pair3BitRestrictedBuffer::encode(raw_b);

    let bp_bytes = enc_bp_a.blocks.len() * std::mem::size_of::<BitplaneBlock64>();
    let p3_bytes = enc_p3_a.blocks.len() * std::mem::size_of::<Pair3BitBlock128>();

    println!("\n==========================================================================================================");
    println!("  FASE 2: BENCHMARK KERNEL /dev/ternram-ctl (Pools Dinámicos + mmap Zero-Copy, {} hilos)", threads);
    println!("==========================================================================================================");
    println!(
        "  Baseline Binario (i8) : Suma {:.2} ms ({:.2} GT/s) | Dot A·B {:.2} ms ({:.2} GT/s) | Rand {:.2} ns",
        base.bin_sum_sec * 1000.0,
        base_sum_gt,
        base.bin_dot_sec * 1000.0,
        base_dot_gt,
        base.bin_rand_ns
    );
    println!("----------------------------------------------------------------------------------------------------------");
    println!(
        "{:<42} | {:>9} | {:>9} | {:>9} | {:>9} | {:>11}",
        "Modo / Pool /dev/ternram-ctl", "Suma GT/s", "vs Bin", "Dot GT/s", "vs Bin", "Rand Lat"
    );
    println!("-------------------------------------------+-----------+-----------+-----------+-----------+------------");

    // ------------------------------------------------------------------------
    // 1. 2-bit Bitplane en pools dinámicos de /dev/ternram-ctl
    // ------------------------------------------------------------------------
    {
        let t_alloc = Instant::now();
        let pool_a = match TernPool::create("bench_bp_a", bp_bytes as u64, FLAG_AUTO_FREE) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[Error] No se pudo crear pool en {}: {}", CTL_PATH, e);
                return;
            }
        };
        let pool_b = match TernPool::create("bench_bp_b", bp_bytes as u64, FLAG_AUTO_FREE) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[Error] No se pudo crear pool en {}: {}", CTL_PATH, e);
                return;
            }
        };
        let alloc_ms = t_alloc.elapsed().as_secs_f64() * 1000.0;

        let t_copy = Instant::now();
        unsafe {
            std::ptr::copy_nonoverlapping(
                enc_bp_a.blocks.as_ptr() as *const u8,
                pool_a.as_mut_ptr(),
                bp_bytes,
            );
            std::ptr::copy_nonoverlapping(
                enc_bp_b.blocks.as_ptr() as *const u8,
                pool_b.as_mut_ptr(),
                bp_bytes,
            );
        }
        let copy_ms = t_copy.elapsed().as_secs_f64() * 1000.0;
        println!(
            "  [Pool 2-bit ({:.1}+{:.1} MiB)]: create+mmap {:.2} ms | carga {:.2} ms ({:.2} GiB/s)",
            format_mib(bp_bytes),
            format_mib(bp_bytes),
            alloc_ms,
            copy_ms,
            format_gib_per_s(bp_bytes * 2, copy_ms / 1000.0)
        );

        let slice_a = unsafe {
            std::slice::from_raw_parts(
                pool_a.as_slice().as_ptr() as *const BitplaneBlock64,
                enc_bp_a.blocks.len(),
            )
        };
        let slice_b = unsafe {
            std::slice::from_raw_parts(
                pool_b.as_slice().as_ptr() as *const BitplaneBlock64,
                enc_bp_b.blocks.len(),
            )
        };

        let mut sum_samples = Vec::with_capacity(iters);
        let mut dot_samples = Vec::with_capacity(iters);
        for run in 0..=iters {
            evictor.flush_l3();
            let t0 = Instant::now();
            let s = sum_bitplane_raw(slice_a, threads);
            let dt = t0.elapsed();
            assert_eq!(black_box(s), base.ref_sum_exact);
            if run > 0 {
                sum_samples.push(dt);
            }
        }
        for run in 0..=iters {
            evictor.flush_l3();
            let t0 = Instant::now();
            let d = dot_bitplane_raw(slice_a, slice_b, threads);
            let dt = t0.elapsed();
            assert_eq!(black_box(d), base.ref_dot_exact);
            if run > 0 {
                dot_samples.push(dt);
            }
        }
        sum_samples.sort_unstable();
        dot_samples.sort_unstable();
        let sum_sec = sum_samples[sum_samples.len() / 2].as_secs_f64();
        let dot_sec = dot_samples[dot_samples.len() / 2].as_secs_f64();

        evictor.flush_l3();
        let mask = n_trits - 1;
        let mut state: usize = 0x5A5A_1234_9E37_79B9usize & mask;
        let mut chk = 0i64;
        let t_r = Instant::now();
        for _ in 0..random_ops {
            let blk = unsafe { *slice_a.get_unchecked(state >> 6) };
            let shift = state & 63;
            let t = (((blk.pos >> shift) & 1) as i8) - (((blk.neg >> shift) & 1) as i8);
            chk = chk.wrapping_add(t as i64);
            let delta = ((t + 2) as usize).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(delta | 1)
                & mask;
        }
        let rand_ns = t_r.elapsed().as_nanos() as f64 / (random_ops as f64);
        black_box((state, chk));

        let sum_gt = format_gtrits_per_s(n_trits, sum_sec);
        let dot_gt = format_gtrits_per_s(n_trits, dot_sec);
        println!(
            "{:<42} | {:>9.2} | {:>8.2}x | {:>9.2} | {:>8.2}x | {:>8.2} ns",
            "ternram-ctl 2-bit Bitplane [mmap]",
            sum_gt,
            sum_gt / base_sum_gt,
            dot_gt,
            dot_gt / base_dot_gt,
            rand_ns
        );
        println!(
            "   └─ Dot A·B: {:.2} ms | Bus DDR4 físico: {:.2} GiB/s",
            dot_sec * 1000.0,
            format_gib_per_s(bp_bytes * 2, dot_sec)
        );
    }

    // ------------------------------------------------------------------------
    // 2. 3-bit -> 2-trit Pura u64 en pools dinámicos de /dev/ternram-ctl
    // ------------------------------------------------------------------------
    {
        let t_alloc = Instant::now();
        let pool_a = match TernPool::create("bench_p3_a", p3_bytes as u64, FLAG_AUTO_FREE) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[Error] No se pudo crear pool en {}: {}", CTL_PATH, e);
                return;
            }
        };
        let pool_b = match TernPool::create("bench_p3_b", p3_bytes as u64, FLAG_AUTO_FREE) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[Error] No se pudo crear pool en {}: {}", CTL_PATH, e);
                return;
            }
        };
        let alloc_ms = t_alloc.elapsed().as_secs_f64() * 1000.0;

        let t_copy = Instant::now();
        unsafe {
            std::ptr::copy_nonoverlapping(
                enc_p3_a.blocks.as_ptr() as *const u8,
                pool_a.as_mut_ptr(),
                p3_bytes,
            );
            std::ptr::copy_nonoverlapping(
                enc_p3_b.blocks.as_ptr() as *const u8,
                pool_b.as_mut_ptr(),
                p3_bytes,
            );
        }
        let copy_ms = t_copy.elapsed().as_secs_f64() * 1000.0;
        println!(
            "  [Pool 3-bit->2-trit ({:.1}+{:.1} MiB)]: create+mmap {:.2} ms | carga {:.2} ms ({:.2} GiB/s)",
            format_mib(p3_bytes),
            format_mib(p3_bytes),
            alloc_ms,
            copy_ms,
            format_gib_per_s(p3_bytes * 2, copy_ms / 1000.0)
        );

        let slice_a = unsafe {
            std::slice::from_raw_parts(
                pool_a.as_slice().as_ptr() as *const Pair3BitBlock128,
                enc_p3_a.blocks.len(),
            )
        };
        let slice_b = unsafe {
            std::slice::from_raw_parts(
                pool_b.as_slice().as_ptr() as *const Pair3BitBlock128,
                enc_p3_b.blocks.len(),
            )
        };

        let mut sum_samples = Vec::with_capacity(iters);
        let mut dot_samples = Vec::with_capacity(iters);
        for run in 0..=iters {
            evictor.flush_l3();
            let t0 = Instant::now();
            let s = sum_pair3bit_raw(slice_a, threads);
            let dt = t0.elapsed();
            assert_eq!(black_box(s), base.ref_sum_3bit_pure);
            if run > 0 {
                sum_samples.push(dt);
            }
        }
        for run in 0..=iters {
            evictor.flush_l3();
            let t0 = Instant::now();
            let d = dot_pair3bit_raw(slice_a, slice_b, threads);
            let dt = t0.elapsed();
            assert_eq!(black_box(d), base.ref_dot_3bit_pure);
            if run > 0 {
                dot_samples.push(dt);
            }
        }
        sum_samples.sort_unstable();
        dot_samples.sort_unstable();
        let sum_sec = sum_samples[sum_samples.len() / 2].as_secs_f64();
        let dot_sec = dot_samples[dot_samples.len() / 2].as_secs_f64();

        evictor.flush_l3();
        let mask = n_trits - 1;
        let mut state: usize = 0x5A5A_1234_9E37_79B9usize & mask;
        let mut chk = 0i64;
        let t_r = Instant::now();
        for _ in 0..random_ops {
            let blk = unsafe { *slice_a.get_unchecked(state >> 7) };
            let pair = (state >> 1) & 63;
            let code = (((blk.c0 >> pair) & 1)
                | (((blk.c1 >> pair) & 1) << 1)
                | (((blk.c2 >> pair) & 1) << 2)) as u8;
            let (t0, t1) = decode_pair_3bit_single(code);
            let t = if (state & 1) == 0 { t0 } else { t1 };
            chk = chk.wrapping_add(t as i64);
            let delta = ((t + 2) as usize).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(delta | 1)
                & mask;
        }
        let rand_ns = t_r.elapsed().as_nanos() as f64 / (random_ops as f64);
        black_box((state, chk));

        let sum_gt = format_gtrits_per_s(n_trits, sum_sec);
        let dot_gt = format_gtrits_per_s(n_trits, dot_sec);
        println!(
            "{:<42} | {:>9.2} | {:>8.2}x | {:>9.2} | {:>8.2}x | {:>8.2} ns",
            "ternram-ctl 3-bit->2-trit Pura u64 [mmap]",
            sum_gt,
            sum_gt / base_sum_gt,
            dot_gt,
            dot_gt / base_dot_gt,
            rand_ns
        );
        println!(
            "   └─ Dot A·B: {:.2} ms | Bus DDR4 físico: {:.2} GiB/s",
            dot_sec * 1000.0,
            format_gib_per_s(p3_bytes * 2, dot_sec)
        );
    }

    println!("==========================================================================================================");
}
