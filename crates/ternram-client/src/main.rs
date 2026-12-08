//! `ternramctl`: CLI para gestionar pools de `/dev/ternram-ctl`.
//!
//! ```text
//! ternramctl create <nombre> <MiB> [--auto-free] [--excl]
//! ternramctl list
//! ternramctl stats
//! ternramctl destroy <nombre>
//! ternramctl selftest      # crea un pool auto-free, escribe/lee, lo borra y verifica que no quede nada
//! ```

use ternram_client::{self as tc, TernPool};

fn mib(b: u64) -> String {
    format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0))
}

fn run() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("create") if args.len() >= 3 => {
            let name = &args[1];
            let size = args[2].parse::<u64>().map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "tamaño en MiB inválido")
            })? << 20;
            let mut flags = 0;
            if args.iter().any(|a| a == "--auto-free") {
                flags |= tc::FLAG_AUTO_FREE;
            }
            if args.iter().any(|a| a == "--excl") {
                flags |= tc::FLAG_EXCL;
            }
            let pool = TernPool::create(name, size, flags)?;
            println!(
                "pool '{}' {} ({}), flags={:#x}",
                pool.name(),
                if pool.was_created() { "creado" } else { "ya existía (abierto)" },
                mib(pool.len() as u64),
                pool.flags()
            );
            if flags & tc::FLAG_AUTO_FREE != 0 {
                println!("auto-free: se libera al terminar este comando (úsalo desde tu app para persistir mientras corre)");
            }
        }
        Some("list") => {
            let pools = tc::list()?;
            println!("{:<32} {:>12} {:>8} {:>6}", "NOMBRE", "TAMAÑO", "HANDLES", "FLAGS");
            for p in &pools {
                println!(
                    "{:<32} {:>12} {:>8} {:>#6x}",
                    tc::name_to_string(&p.name),
                    mib(p.size_bytes),
                    p.handles,
                    p.flags
                );
            }
            println!("{} pool(s)", pools.len());
        }
        Some("stats") => {
            let s = tc::stats()?;
            println!(
                "pools: {}/{} · RAM reservada: {} de {} (máx {} por pool)",
                s.pools,
                s.max_pools,
                mib(s.total_bytes),
                mib(s.max_total_bytes),
                mib(s.max_pool_bytes)
            );
        }
        Some("destroy") if args.len() >= 2 => {
            let r = tc::destroy(&args[1])?;
            println!(
                "pool '{}' borrado ({}); descriptores aún abiertos: {}",
                tc::name_to_string(&r.name),
                mib(r.size_bytes),
                r.handles
            );
        }
        Some("selftest") => selftest()?,
        _ => {
            eprintln!("uso: ternramctl create <nombre> <MiB> [--auto-free] [--excl] | list | stats | destroy <nombre> | selftest");
            std::process::exit(2);
        }
    }
    Ok(())
}

fn selftest() -> std::io::Result<()> {
    let before = tc::stats()?;
    println!("antes:   {} pools, {} reservados", before.pools, mib(before.total_bytes));

    // 1) create + mmap + escritura/lectura
    let pool = TernPool::create("selftest", 8 << 20, tc::FLAG_AUTO_FREE | tc::FLAG_EXCL)?;
    assert!(pool.was_created());
    pool.as_mut_slice()[0] = 0xAB;
    pool.as_mut_slice()[(8 << 20) - 1] = 0xCD;
    assert_eq!(pool.as_slice()[0], 0xAB);
    assert_eq!(pool.as_slice()[(8 << 20) - 1], 0xCD);
    println!("create+mmap OK ({} mapeados)", mib(pool.len() as u64));

    // 2) un segundo descriptor abre el mismo pool y ve los mismos datos (memoria compartida)
    let other = TernPool::open("selftest")?;
    assert_eq!(other.as_slice()[0], 0xAB);
    assert_eq!(pool.info()?.handles, 2);
    println!("open compartido OK (handles=2)");

    // 3) EXCL sobre un nombre existente debe fallar con EEXIST
    let err = TernPool::create("selftest", 8 << 20, tc::FLAG_EXCL).err().expect("debía fallar");
    assert_eq!(err.raw_os_error(), Some(17));
    println!("EXCL -> EEXIST OK");

    // 4) destroy libera el nombre de inmediato aunque `other` siga abierto
    pool.destroy()?;
    assert!(TernPool::open("selftest").is_err());
    assert!(other.as_slice()[0] == 0xAB, "el mapeo vivo sigue siendo válido tras destroy");
    println!("destroy OK (nombre libre, mapeo vivo intacto)");

    // 5) al soltar el último descriptor la RAM vuelve a Linux
    drop(other);
    let after = tc::stats()?;
    assert_eq!(after.total_bytes, before.total_bytes);
    assert_eq!(after.pools, before.pools);
    println!("después: {} pools, {} reservados  → RAM liberada OK", after.pools, mib(after.total_bytes));

    // 6) auto-free: sin destroy explícito, soltar el descriptor libera el pool
    {
        let p = TernPool::create("selftest-auto", 4 << 20, tc::FLAG_AUTO_FREE)?;
        assert_eq!(tc::stats()?.pools, before.pools + 1);
        drop(p);
    }
    let end = tc::stats()?;
    assert_eq!(end.pools, before.pools);
    assert_eq!(end.total_bytes, before.total_bytes);
    println!("auto-free OK (cerrar la app libera el pool)");
    println!("SELFTEST OK");
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
