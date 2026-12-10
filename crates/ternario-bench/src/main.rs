mod ctl_bench;
mod gemv;
mod kernel_bench;
mod parallel;

use std::env;
use std::hint::black_box;
use std::io::{self, Write};
use std::thread;
use std::time::{Duration, Instant};

use ternario_core::{
    BinaryI8Buffer, Bitplane2BitBuffer, Packed5TritBuffer, Pair3BitLosslessBuffer,
    Pair3BitRestrictedBuffer, Rng64, TernaryStorage,
};

struct Config {
    size_mb: usize,
    iters: usize,
    random_ops: usize,
    threads: usize,
    kernel_only: bool,
    legacy_ternram: bool,
    gemv: bool,
    rows: usize,
    cols: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            size_mb: 256,
            iters: 7,
            random_ops: 5_000_000,
            threads: 1,
            kernel_only: false,
            legacy_ternram: false,
            gemv: false,
            rows: 65_536,
            cols: 4_096,
        }
    }
}

fn parse_args() -> Config {
    let mut cfg = Config::default();
    let avail = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let args: Vec<String> = env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--size-mb" if i + 1 < args.len() => {
                cfg.size_mb = args[i + 1].parse().unwrap_or(cfg.size_mb);
                i += 2;
            }
            "--iters" if i + 1 < args.len() => {
                cfg.iters = args[i + 1].parse().unwrap_or(cfg.iters).max(1);
                i += 2;
            }
            "--random-ops" if i + 1 < args.len() => {
                cfg.random_ops = args[i + 1].parse().unwrap_or(cfg.random_ops).max(10_000);
                i += 2;
            }
            "--threads" if i + 1 < args.len() => {
                let parsed: usize = args[i + 1].parse().unwrap_or(1);
                cfg.threads = if parsed == 0 { avail } else { parsed };
                i += 2;
            }
            "--mt" => {
                cfg.threads = avail;
                i += 1;
            }
            "--kernel-only" => {
                cfg.kernel_only = true;
                i += 1;
            }
            "--legacy-ternram" | "--legacy" => {
                cfg.legacy_ternram = true;
                i += 1;
            }
            "--gemv" => {
                cfg.gemv = true;
                i += 1;
            }
            "--rows" if i + 1 < args.len() => {
                cfg.rows = args[i + 1].parse().unwrap_or(cfg.rows);
                i += 2;
            }
            "--cols" if i + 1 < args.len() => {
                cfg.cols = args[i + 1].parse().unwrap_or(cfg.cols);
                i += 2;
            }
            _ => {
                i += 1;
            }
        }
    }
    cfg
}

/// Genera `n` trits balanceados `{-1, 0, +1}` con distribución uniforme (~1/3 cada estado)
/// de forma rápida para buffers de cientos de MiB.
fn generate_trits_fast(n: usize, seed: u64) -> Vec<i8> {
    const BLOCK_LEN: usize = 65_521; // Primo cercano a 64 Ki para evitar patrones periódicos alineados
    let mut pattern = Vec::with_capacity(BLOCK_LEN);
    let mut rng = Rng64::new(seed);
    for _ in 0..BLOCK_LEN {
        pattern.push(rng.next_trit());
    }

    let mut out = vec![0i8; n];
    let mut offset = 0usize;
    let mut flip = false;
    while offset < n {
        let take = (n - offset).min(BLOCK_LEN);
        let dst = &mut out[offset..offset + take];
        if !flip {
            dst.copy_from_slice(&pattern[..take]);
        } else {
            // Invertir signo en bloques alternos mantiene distribución exacta 1/3 y rompe repetición
            for (d, &p) in dst.iter_mut().zip(pattern[..take].iter()) {
                *d = -p;
            }
        }
        offset += take;
        flip = !flip;
    }
    out
}

/// Buffer de 64 MiB (2x la caché L3 de 32 MiB del Ryzen 5 5600X) para expulsar datos previos de L3
/// y garantizar que cada pasada cronometrada lea desde la RAM DDR4 física en frío.
pub(crate) struct L3Evictor {
    buf: Vec<u64>,
    salt: u64,
}

impl L3Evictor {
    fn new() -> Self {
        let words = (64 * 1024 * 1024) / std::mem::size_of::<u64>();
        let mut buf = vec![0u64; words];
        for (i, w) in buf.iter_mut().enumerate() {
            *w = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        Self { buf, salt: 1 }
    }

    pub(crate) fn flush_l3(&mut self) {
        self.salt = self.salt.wrapping_add(0x1234_5678_9ABC_DEF1);
        let mut acc = self.salt;
        // Saltos de 64 bytes (1 cache line = 8 u64) por todo el buffer de 64 MiB
        let mut i = 0;
        while i < self.buf.len() {
            let v = self.buf[i].wrapping_add(self.salt);
            self.buf[i] = v;
            acc ^= v;
            i += 8;
        }
        black_box(acc);
    }
}

#[derive(Clone, Copy)]
struct TimingStats {
    median: Duration,
}

fn measure_with_cold_l3<F: FnMut() -> i64>(
    evictor: &mut L3Evictor,
    iters: usize,
    mut f: F,
) -> (TimingStats, i64) {
    // Warmup de páginas / TLB
    evictor.flush_l3();
    let last_val = black_box(f());

    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        evictor.flush_l3();
        let t0 = Instant::now();
        let v = black_box(f());
        let dt = t0.elapsed();
        assert_eq!(v, last_val, "Resultado no determinista durante el benchmark");
        samples.push(dt);
    }
    samples.sort_unstable();
    let stats = TimingStats {
        median: samples[samples.len() / 2],
    };
    (stats, last_val)
}

/// Mide latencia real de acceso aleatorio en RAM mediante *pointer/index chasing* dependiente:
/// el índice siguiente depende del valor del trit leído en el paso anterior, impidiendo que la CPU
/// especule o paralelice múltiples accesos (mide latencia pura DRAM + decodificación).
fn bench_random_latency<S: TernaryStorage>(
    evictor: &mut L3Evictor,
    storage: &S,
    ops: usize,
) -> (f64, i64) {
    let len = storage.len_trits();
    assert!(len.is_power_of_two(), "len_trits debe ser potencia de 2 para máscara O(1)");
    let mask = len - 1;

    evictor.flush_l3();
    let mut state: usize = 0x5A5A_1234_9E37_79B9usize & mask;
    let mut checksum: i64 = 0;

    let t0 = Instant::now();
    for _ in 0..ops {
        let t = storage.get_trit(state);
        checksum = checksum.wrapping_add(t as i64);
        // Dependencia estricta de datos: `t` altera el siguiente salto en RAM
        let delta = ((t + 2) as usize).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(delta | 1)
            & mask;
    }
    let elapsed = t0.elapsed();
    black_box((state, checksum));
    let ns_per_op = elapsed.as_nanos() as f64 / (ops as f64);
    (ns_per_op, checksum)
}

struct BenchRow {
    name: &'static str,
    ram_bytes: usize,
    bits_per_trit: f64,
    encode_sec: f64,
    sum_sec: f64,
    sum_val: i64,
    dot_bytes_moved: usize,
    dot_sec: f64,
    dot_val: i64,
    rand_ns: f64,
}

pub(crate) fn format_mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

pub(crate) fn format_gib_per_s(bytes: usize, secs: f64) -> f64 {
    (bytes as f64 / (1024.0 * 1024.0 * 1024.0)) / secs
}

pub(crate) fn format_gtrits_per_s(trits: usize, secs: f64) -> f64 {
    (trits as f64 / 1e9) / secs
}

fn main() {
    let cfg = parse_args();
    if cfg.gemv {
        gemv::run_gemv_benchmark(cfg.rows, cfg.cols, cfg.iters, cfg.threads);
        return;
    }
    // Redondeamos a potencia de 2 en número de trits (ej. 256 MiB -> 268,435,456 trits exactos)
    let target_bytes = cfg.size_mb * 1024 * 1024;
    let n_trits = target_bytes.next_power_of_two();

    println!("==========================================================================================");
    println!("  BENCHMARK DE RAM FÍSICA: BINARIO vs TERNARIO (User-Space Rust, Fase 1)");
    println!("==========================================================================================");
    println!(
        "  Trits por vector      : {} ({:.2} MTrits)",
        n_trits,
        n_trits as f64 / 1e6
    );
    println!(
        "  Baseline Binario (i8) : {:.2} MiB por vector ({:.2} MiB en Producto Punto A·B)",
        format_mib(n_trits),
        format_mib(n_trits * 2)
    );
    println!(
        "  Iteraciones medidas   : {} (con barrido previo de 64 MiB para vaciar caché L3 de 32 MiB)",
        cfg.iters
    );
    println!(
        "  Saltos aleatorios     : {} lecturas dependientes (pointer-chasing en RAM fría)",
        cfg.random_ops
    );
    println!(
        "  Hilos de cómputo      : {} (disponibles en CPU: {})",
        cfg.threads,
        thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
    );
    println!(
        "  Extensiones CPU (dyn) : AVX2={} | FMA={} | BMI2(PDEP/PEXT)={} | POPCNT={}",
        ternario_core::has_avx2(),
        ternario_core::has_fma(),
        ternario_core::has_bmi2(),
        ternario_core::has_popcnt(),
    );
    println!("------------------------------------------------------------------------------------------");
    println!("Generando vectores fuente A y B en RAM...");

    let gen_t0 = Instant::now();
    let raw_a = generate_trits_fast(n_trits, 0xA11C_E551_2026_0001);
    let raw_b = generate_trits_fast(n_trits, 0xB22D_F662_2026_0002);
    println!("Vectores generados en {:.2?}.\n", gen_t0.elapsed());

    let mut evictor = L3Evictor::new();
    let mut rows: Vec<BenchRow> = Vec::with_capacity(5);

    if cfg.kernel_only {
        if cfg.legacy_ternram && !kernel_bench::is_kernel_device_present() {
            eprintln!("Error: /dev/ternram (legacy) no está cargado. Ejecuta primero:");
            eprintln!("  sudo insmod kernel/ternram/ternram.ko");
            std::process::exit(1);
        }
        if !cfg.legacy_ternram && !ctl_bench::is_ctl_device_present() {
            eprintln!("Error: /dev/ternram-ctl no está cargado. Ejecuta primero:");
            eprintln!("  sudo kernel/ternram/install-ctl.sh");
            std::process::exit(1);
        }
        let bin_a = BinaryI8Buffer::encode(&raw_a);
        let bin_b = BinaryI8Buffer::encode(&raw_b);
        let (bin_sum_stats, ref_sum_exact) =
            measure_with_cold_l3(&mut evictor, cfg.iters, || parallel::sum_binary(&bin_a, cfg.threads));
        let (bin_dot_stats, ref_dot_exact) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::dot_binary(&bin_a, &bin_b, cfg.threads)
        });
        let (bin_rand_ns, _) = bench_random_latency(&mut evictor, &bin_a, cfg.random_ops);
        drop(bin_a);
        drop(bin_b);

        let p3_a = Pair3BitRestrictedBuffer::encode(&raw_a);
        let p3_b = Pair3BitRestrictedBuffer::encode(&raw_b);
        let ref_sum_3bit_pure = parallel::sum_pair3bit_pure(&p3_a, cfg.threads);
        let ref_dot_3bit_pure = parallel::dot_pair3bit_pure(&p3_a, &p3_b, cfg.threads);
        drop(p3_a);
        drop(p3_b);

        let base = kernel_bench::KernelBaseline {
            bin_sum_sec: bin_sum_stats.median.as_secs_f64(),
            bin_dot_sec: bin_dot_stats.median.as_secs_f64(),
            bin_rand_ns,
            ref_sum_exact,
            ref_dot_exact,
            ref_sum_3bit_pure,
            ref_dot_3bit_pure,
        };
        if cfg.legacy_ternram {
            kernel_bench::run_kernel_comparison(
                &raw_a,
                &raw_b,
                cfg.iters,
                cfg.random_ops,
                cfg.threads,
                &mut evictor,
                &base,
            );
        } else {
            ctl_bench::run_ctl_comparison(
                &raw_a,
                &raw_b,
                cfg.iters,
                cfg.random_ops,
                cfg.threads,
                &mut evictor,
                &base,
            );
        }
        return;
    }

    // ------------------------------------------------------------------------
    // 1. Binario Nativo (i8)
    // ------------------------------------------------------------------------
    {
        print!("[1/5] Probando Binario Nativo (i8)... ");
        let _ = io::stdout().flush();
        let mut buf_a = BinaryI8Buffer {
            data: Vec::with_capacity(n_trits),
        };
        let (enc_stats, _) = measure_with_cold_l3(&mut evictor, 3, || {
            buf_a.encode_into(&raw_a);
            buf_a.data.len() as i64
        });
        let buf_b = BinaryI8Buffer::encode(&raw_b);

        let (sum_stats, sum_val) =
            measure_with_cold_l3(&mut evictor, cfg.iters, || parallel::sum_binary(&buf_a, cfg.threads));
        let (dot_stats, dot_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::dot_binary(&buf_a, &buf_b, cfg.threads)
        });
        let (rand_ns, _) = bench_random_latency(&mut evictor, &buf_a, cfg.random_ops);

        rows.push(BenchRow {
            name: buf_a.name(),
            ram_bytes: buf_a.ram_bytes(),
            bits_per_trit: buf_a.bits_per_trit(),
            encode_sec: enc_stats.median.as_secs_f64(),
            sum_sec: sum_stats.median.as_secs_f64(),
            sum_val,
            dot_bytes_moved: buf_a.ram_bytes() + buf_b.ram_bytes(),
            dot_sec: dot_stats.median.as_secs_f64(),
            dot_val,
            rand_ns,
        });
        println!("OK");
    }

    // ------------------------------------------------------------------------
    // 2. Ternario 2-bit Bitplane
    // ------------------------------------------------------------------------
    {
        print!("[2/5] Probando Ternario 2-bit Bitplane... ");
        let mut buf_a = Bitplane2BitBuffer {
            blocks: Vec::with_capacity(n_trits.div_ceil(64)),
            n_trits: 0,
        };
        let (enc_stats, _) = measure_with_cold_l3(&mut evictor, 3, || {
            buf_a.encode_into(&raw_a);
            buf_a.blocks.len() as i64
        });
        let buf_b = Bitplane2BitBuffer::encode(&raw_b);

        let (sum_stats, sum_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::sum_bitplane(&buf_a, cfg.threads)
        });
        let (dot_stats, dot_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::dot_bitplane(&buf_a, &buf_b, cfg.threads)
        });
        let (rand_ns, _) = bench_random_latency(&mut evictor, &buf_a, cfg.random_ops);

        rows.push(BenchRow {
            name: buf_a.name(),
            ram_bytes: buf_a.ram_bytes(),
            bits_per_trit: buf_a.bits_per_trit(),
            encode_sec: enc_stats.median.as_secs_f64(),
            sum_sec: sum_stats.median.as_secs_f64(),
            sum_val,
            dot_bytes_moved: buf_a.ram_bytes() + buf_b.ram_bytes(),
            dot_sec: dot_stats.median.as_secs_f64(),
            dot_val,
            rand_ns,
        });
        println!("OK");
    }

    // ------------------------------------------------------------------------
    // 3a. Tu idea: 3-bit -> 2-trit Pura Restringida (1.50 bits/trit)
    // ------------------------------------------------------------------------
    {
        print!("[3/5] Probando Tu idea 3-bit->2-trit Pura (1.50 b/trit)... ");
        let mut buf_a = Pair3BitRestrictedBuffer {
            blocks: Vec::with_capacity(n_trits.div_ceil(64)),
            n_trits: 0,
        };
        let (enc_stats, _) = measure_with_cold_l3(&mut evictor, 3, || {
            buf_a.encode_into(&raw_a);
            buf_a.blocks.len() as i64
        });
        let buf_b = Pair3BitRestrictedBuffer::encode(&raw_b);

        let (sum_stats, sum_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::sum_pair3bit_pure(&buf_a, cfg.threads)
        });
        let (dot_stats, dot_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::dot_pair3bit_pure(&buf_a, &buf_b, cfg.threads)
        });
        let (rand_ns, _) = bench_random_latency(&mut evictor, &buf_a, cfg.random_ops);

        rows.push(BenchRow {
            name: buf_a.name(),
            ram_bytes: buf_a.ram_bytes(),
            bits_per_trit: buf_a.bits_per_trit(),
            encode_sec: enc_stats.median.as_secs_f64(),
            sum_sec: sum_stats.median.as_secs_f64(),
            sum_val,
            dot_bytes_moved: buf_a.ram_bytes() + buf_b.ram_bytes(),
            dot_sec: dot_stats.median.as_secs_f64(),
            dot_val,
            rand_ns,
        });
        println!("OK");
    }

    // ------------------------------------------------------------------------
    // 3b. Tu idea: 3-bit -> 2-trit Exacta Lossless (~1.74 bits/trit)
    // ------------------------------------------------------------------------
    {
        print!("[4/5] Probando Tu idea 3-bit->2-trit Exacta (Lossless + Escape)... ");
        let mut buf_a = Pair3BitLosslessBuffer {
            blocks: Vec::new(),
            escape_words: Vec::new(),
            superblock_offsets: Vec::new(),
            total_escape_bits: 0,
            n_trits: 0,
        };
        let (enc_stats, _) = measure_with_cold_l3(&mut evictor, 3, || {
            buf_a.encode_into(&raw_a);
            buf_a.blocks.len() as i64
        });
        let buf_b = Pair3BitLosslessBuffer::encode(&raw_b);

        let (sum_stats, sum_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::sum_pair3bit_lossless(&buf_a, cfg.threads)
        });
        let (dot_stats, dot_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::dot_pair3bit_lossless(&buf_a, &buf_b, cfg.threads)
        });
        let (rand_ns, _) = bench_random_latency(&mut evictor, &buf_a, cfg.random_ops);

        rows.push(BenchRow {
            name: buf_a.name(),
            ram_bytes: buf_a.ram_bytes(),
            bits_per_trit: buf_a.bits_per_trit(),
            encode_sec: enc_stats.median.as_secs_f64(),
            sum_sec: sum_stats.median.as_secs_f64(),
            sum_val,
            dot_bytes_moved: buf_a.ram_bytes() + buf_b.ram_bytes(),
            dot_sec: dot_stats.median.as_secs_f64(),
            dot_val,
            rand_ns,
        });
        println!("OK");
    }

    // ------------------------------------------------------------------------
    // 4. Packed Tryte 5-trit / byte (1.60 bits/trit)
    // ------------------------------------------------------------------------
    {
        print!("[5/5] Probando Packed Tryte 5-trit/byte (1.60 b/trit)... ");
        let mut buf_a = Packed5TritBuffer {
            bytes: Vec::with_capacity(n_trits.div_ceil(5)),
            n_trits: 0,
        };
        let (enc_stats, _) = measure_with_cold_l3(&mut evictor, 3, || {
            buf_a.encode_into(&raw_a);
            buf_a.bytes.len() as i64
        });
        let buf_b = Packed5TritBuffer::encode(&raw_b);

        let (sum_stats, sum_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::sum_packed5(&buf_a, cfg.threads)
        });
        let (dot_stats, dot_val) = measure_with_cold_l3(&mut evictor, cfg.iters, || {
            parallel::dot_packed5(&buf_a, &buf_b, cfg.threads)
        });
        let (rand_ns, _) = bench_random_latency(&mut evictor, &buf_a, cfg.random_ops);

        rows.push(BenchRow {
            name: buf_a.name(),
            ram_bytes: buf_a.ram_bytes(),
            bits_per_trit: buf_a.bits_per_trit(),
            encode_sec: enc_stats.median.as_secs_f64(),
            sum_sec: sum_stats.median.as_secs_f64(),
            sum_val,
            dot_bytes_moved: buf_a.ram_bytes() + buf_b.ram_bytes(),
            dot_sec: dot_stats.median.as_secs_f64(),
            dot_val,
            rand_ns,
        });
        println!("OK\n");
    }

    // Mantenemos raw_a y raw_b disponibles por si /dev/ternram está activo para Fase 2

    // Validación cruzada de exactitud entre todos los esquemas Lossless (índices 0, 1, 3, 4)
    let ref_sum = rows[0].sum_val;
    let ref_dot = rows[0].dot_val;
    for &idx in &[1usize, 3, 4] {
        assert_eq!(
            rows[idx].sum_val, ref_sum,
            "Discrepancia en suma para {}",
            rows[idx].name
        );
        assert_eq!(
            rows[idx].dot_val, ref_dot,
            "Discrepancia en producto punto para {}",
            rows[idx].name
        );
    }

    let base_ram = rows[0].ram_bytes as f64;
    let base_sum_gtrits = format_gtrits_per_s(n_trits, rows[0].sum_sec);
    let base_dot_gtrits = format_gtrits_per_s(n_trits, rows[0].dot_sec);

    println!("==========================================================================================");
    println!("  TABLA 1: DENSIDAD DE MEMORIA RAM Y VELOCIDAD DE CODIFICACIÓN");
    println!("==========================================================================================");
    println!(
        "{:<48} | {:>9} | {:>8} | {:>8} | {:>11}",
        "Esquema", "RAM (MiB)", "Bits/Trit", "Ahorro", "Encode GT/s"
    );
    println!("-------------------------------------------------+-----------+----------+----------+------------");
    for r in &rows {
        let saving = base_ram / (r.ram_bytes as f64);
        let enc_gt = format_gtrits_per_s(n_trits, r.encode_sec);
        println!(
            "{:<48} | {:>9.2} | {:>8.3} | {:>7.2}x | {:>11.3}",
            r.name,
            format_mib(r.ram_bytes),
            r.bits_per_trit,
            saving,
            enc_gt
        );
    }

    println!("\n==========================================================================================");
    println!("  TABLA 2: LECTURA SECUENCIAL + SUMA EN RAM FRÍA (Rompiendo el Memory Wall)");
    println!("==========================================================================================");
    println!(
        "{:<48} | {:>10} | {:>11} | {:>10} | {:>8}",
        "Esquema", "Tiempo(ms)", "GTrits/seg", "Bus GiB/s", "Speedup"
    );
    println!("-------------------------------------------------+------------+-------------+------------+---------");
    for r in &rows {
        let gt = format_gtrits_per_s(n_trits, r.sum_sec);
        let bus_gib = format_gib_per_s(r.ram_bytes, r.sum_sec);
        let speedup = gt / base_sum_gtrits;
        println!(
            "{:<48} | {:>10.2} | {:>11.2} | {:>10.2} | {:>7.2}x",
            r.name,
            r.sum_sec * 1000.0,
            gt,
            bus_gib,
            speedup
        );
    }

    println!("\n==========================================================================================");
    println!("  TABLA 3: PRODUCTO PUNTO TERNARIO A·B EN RAM FRÍA (Carga tipo IA / BitNet)");
    println!("==========================================================================================");
    println!(
        "{:<48} | {:>10} | {:>11} | {:>10} | {:>8}",
        "Esquema", "Tiempo(ms)", "GTrits/seg", "Bus GiB/s", "Speedup"
    );
    println!("-------------------------------------------------+------------+-------------+------------+---------");
    for r in &rows {
        let gt = format_gtrits_per_s(n_trits, r.dot_sec);
        let bus_gib = format_gib_per_s(r.dot_bytes_moved, r.dot_sec);
        let speedup = gt / base_dot_gtrits;
        println!(
            "{:<48} | {:>10.2} | {:>11.2} | {:>10.2} | {:>7.2}x",
            r.name,
            r.dot_sec * 1000.0,
            gt,
            bus_gib,
            speedup
        );
    }

    println!("\n==========================================================================================");
    println!("  TABLA 4: LATENCIA DE ACCESO ALEATORIO EN RAM FRÍA (Pointer-Chasing) Y VERIFICACIÓN");
    println!("==========================================================================================");
    println!(
        "{:<48} | {:>14} | {:>12} | {:>14}",
        "Esquema", "Latencia (ns)", "Suma Total", "Dot A·B"
    );
    println!("-------------------------------------------------+----------------+--------------+---------------");
    for r in &rows {
        println!(
            "{:<48} | {:>11.2} ns | {:>12} | {:>14}",
            r.name, r.rand_ns, r.sum_val, r.dot_val
        );
    }
    println!("==========================================================================================");
    println!("Verificación Lossless OK: Binario i8, 2-bit, 3-bit Exacto y 5-trit coinciden al 100%.");

    if ctl_bench::is_ctl_device_present() || (cfg.legacy_ternram && kernel_bench::is_kernel_device_present()) {
        let base = kernel_bench::KernelBaseline {
            bin_sum_sec: rows[0].sum_sec,
            bin_dot_sec: rows[0].dot_sec,
            bin_rand_ns: rows[0].rand_ns,
            ref_sum_exact: rows[0].sum_val,
            ref_dot_exact: rows[0].dot_val,
            ref_sum_3bit_pure: rows[2].sum_val,
            ref_dot_3bit_pure: rows[2].dot_val,
        };
        if ctl_bench::is_ctl_device_present() {
            ctl_bench::run_ctl_comparison(
                &raw_a,
                &raw_b,
                cfg.iters,
                cfg.random_ops,
                cfg.threads,
                &mut evictor,
                &base,
            );
        }
        if cfg.legacy_ternram && kernel_bench::is_kernel_device_present() {
            kernel_bench::run_kernel_comparison(
                &raw_a,
                &raw_b,
                cfg.iters,
                cfg.random_ops,
                cfg.threads,
                &mut evictor,
                &base,
            );
        }
    } else {
        println!("\n[Tip Fase 2] /dev/ternram-ctl no detectado. Para medir contra el módulo del Kernel:");
        println!("  sudo kernel/ternram/install-ctl.sh");
        println!("  cargo run --release -p ternario-bench -- --kernel-only --mt");
        println!("  (O usa --legacy-ternram para probar el módulo histórico /dev/ternram)");
    }
}
