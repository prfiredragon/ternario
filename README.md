# ternario-v2 — `ternram_ctl`: pools de RAM ternaria dinámicos (`/dev/ternram-ctl`)

> Copia experimental de `crates/ternario` (el original **no se toca**). Convive con `ternram` v0.2:
> distinto módulo (`ternram_ctl`), dispositivo (`/dev/ternram-ctl`) y paquete DKMS (`ternram-ctl 0.3.0`).

Un único dispositivo de control; cada app crea **su pool nombrado y del tamaño que necesite**, sin tocar
`modprobe.conf` ni recargar el módulo, y lo libera al terminar.

| ioctl | Qué hace |
|---|---|
| `TERN_CTL_CREATE` | Crea (o abre si existe) el pool `name` de `size_bytes` (redondeado a páginas). Liga el descriptor al pool. |
| `TERN_CTL_OPEN` | Abre un pool existente (nunca lo crea). |
| `TERN_CTL_DESTROY` | Borra el pool: el nombre queda libre ya y la RAM vuelve a Linux al cerrarse el último descriptor. Nombre vacío = pool ligado al fd. |
| `TERN_CTL_LIST` / `STATS` / `POOL_INFO` | Inspección de pools, cuotas y estado. |
| `GET_INFO`, `LOAD_TRITS`, `SUM_KERNEL`, `DOT_KERNEL`, `GET_TRIT`, `CLEAR`, `mmap` | Igual que `ternram` v0.2, pero sobre el pool ligado al descriptor (2 slots de `size/2`). |

**Flags:** `TERN_POOL_AUTO_FREE` libera el pool cuando se cierra el último descriptor (también si la app crashea,
porque el kernel cierra sus fds). `TERN_POOL_EXCL` hace que `CREATE` falle con `EEXIST` si el nombre ya existe.
Sin `AUTO_FREE` el pool **persiste** entre reinicios de la app (hot-reload en `0 ms`) hasta `DESTROY`
o hasta descargar el módulo.

**Seguridad:** nombres `[A-Za-z0-9._-]` (1..=31), máx. 64 pools, 2 GiB por pool y 4 GiB en total (constantes
`MAX_*` en `ternram_ctl.rs`). Un `mmap` retiene el `struct file`, así que la RAM nunca se libera mientras haya
un mapeo vivo (ni siquiera tras `DESTROY`).

```bash
sudo ./kernel/ternram/install.sh            # DKMS + udev (0600, tu usuario) + carga al arranque
cargo run -p ternram-client --bin ternramctl -- selftest
cargo run -p ternram-client --bin ternramctl -- create invest 64
cargo run -p ternram-client --bin ternramctl -- list
cargo run -p ternram-client --bin ternramctl -- destroy invest
sudo ./kernel/ternram/uninstall.sh
```

Desde Rust: `ternram_client::TernPool::create("invest", 64 << 20, FLAG_AUTO_FREE)?` → `as_mut_slice()` (Zero-Copy).

---

# Ternario: Benchmark de RAM Física (Binario vs Ternario) + Módulo de Kernel Linux en Rust

Experimento de ingeniería de sistemas y arquitectura de memoria diseñado en **Rust** para validar en hardware real (`x86_64` binario + DDR4) cuánto rendimiento y densidad de RAM se gana al representar datos en **lógica ternaria balanceada `{-1, 0, +1}`**, comparando:

1. **User-Space (Fase 1):** Binario nativo (`i8` con `AVX2`) frente a 4 esquemas ternarios, incluyendo el esquema propio **`3 bits → 2 trits`** (variante pura `1.50 b/trit` y variante exacta sin pérdida `~1.67 b/trit`).
2. **Kernel-Space (Fase 2):** Un módulo cargable del Kernel de Linux escrito en **Rust puro (`Rust-for-Linux`)** que crea `/dev/ternram`, reserva RAM física temporalmente vía `vmalloc_user` y expone tanto cómputo en **Ring 0 (`ioctl`)** como acceso directo **`mmap` Zero-Copy**.

---

## 1. Fundamento Matemático: `3 bits → 2 trits`

La entropía teórica de 1 trit es $\log_2(3) \approx 1.58496\text{ bits/trit}$.

* **3 bits** ofrecen $2^3 = 8$ combinaciones binarias (`000`–`111`).
* **2 trits** requieren $3^2 = 9$ combinaciones independientes.

Agrupando **64 pares (128 trits)** en bloques bit-sliced de 24 bytes (`Pair3BitBlock128 = [u64; 3]`, exactamente **`1.50 bits/trit`**), elegimos la tabla de verdad para que **codificar y decodificar 128 trits no use ramas ni tablas en memoria**, solo álgebra booleana sobre registros de 64 bits:

```rust
// Codificar 128 trits desde planos (t0_pos, t0_neg, t1_pos, t1_neg) en 4 instrucciones:
let c0 = t0_pos | t1_pos;
let c1 = t0_pos | t1_neg;
let c2 = t0_neg | (t0_pos & t1_neg);

// Decodificar 128 trits en 5 instrucciones lógicas:
let t0_pos = c1 & c0;
let t0_neg = c2 & !t0_pos;
let t1_pos = !c1 & c0;
let t1_neg = c1 & (!c0 | c2);
```

* **Variante Pura (`3a`, `1.500 b/trit`):** Satura el 9.º par `(+1, +1) → (+1, 0)`. Reduce **5.33x** la RAM frente a `i8`.
* **Variante Exacta Lossless (`3b`, `~1.674 b/trit`):** Desambigua el código `011` (`(+1, 0)` vs `(+1, +1)`) mediante un bitstream compacto de escape acelerado por hardware con **`BMI2` (`PEXT`/`PDEP`)** e índice `O(1)` por superbloque. Reduce **4.78x** la RAM sin perder un solo trit.

---

## 2. Estructura del Proyecto

```text
ternario/
├── Cargo.toml                  # Workspace Rust (LTO fat, opt-level 3)
├── .cargo/config.toml          # target-cpu=native (AVX2, BMI2, POPCNT)
├── crates/
│   ├── ternario-core/          # Librería #![no_std]: codificaciones, AVX2/BMI2 y tests
│   └── ternario-bench/         # Benchmark de RAM fría (barrido L3 64 MiB) + cliente /dev/ternram
└── kernel/
    └── ternram/                # Módulo del Kernel Linux en Rust puro (ternram.ko)
        ├── Kbuild              # Compilación Kbuild con +popcnt,+bmi2 (solo GPR, sin FPU)
        ├── Makefile
        └── ternram.rs          # Driver MiscDevice /dev/ternram (ioctl Ring 0 + mmap Zero-Copy)
```

---

## 3. Resultados Reales de Hardware

Medidos en **AMD Ryzen 5 5600X (Zen 3, 6C/12T, L3 32 MiB, Dual-Channel DDR4)** bajo **Arch Linux (`7.3.7-arch1-1`, `CONFIG_RUST=y`)**, con **268,435,456 trits por vector** (`256 MiB` en binario, `512 MiB` en producto punto `A·B`) y expulsión explícita de caché L3 (`64 MiB`) antes de cada iteración.

### Fase 1: User-Space (RAM fría)

| Esquema | RAM Física | Bits/Trit | Ahorro | Encode (`GT/s`) | Suma (`GT/s`) | Speedup Suma | Dot `A·B` (`GT/s`) | Speedup `A·B` | Latencia Rand |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **1. Binario Nativo (`i8` AVX2)** | `256.00 MiB` | `8.000` | `1.00x` | `14.66` | `26.97` | `1.00x` | `15.55` | `1.00x` | `19.19 ns` |
| **2. Ternario 2-bit Bitplane** | `64.00 MiB` | `2.000` | `4.00x` | `20.58` | `101.81` | `3.77x` | `68.17` | `4.39x` | `13.94 ns` |
| **3a. `3-bit → 2-trit` Pura (`u64`)** | **`48.00 MiB`** | **`1.500`** | **`5.33x`** | **`20.97`** | **`130.84`** | **`4.85x`** | **`76.62`** | **`4.93x`** | `15.33 ns` |
| **3b. `3-bit → 2-trit` Exacta (`u64`)** | `53.57 MiB` | `1.674` | `4.78x` | `17.14` | `125.58` | `4.66x` | `24.82` | `1.60x` | `17.64 ns` |
| **4. Packed Tryte (5-trit/byte)** | `51.20 MiB` | `1.600` | `5.00x` | `3.74` | `26.66` | `0.99x` | `5.80` | `0.37x` | `15.39 ns` |

### Fase 1 Multihilo: 12 hilos (`--size-mb 512 --mt`, `1 GiB` binario en `A+B`)

| Esquema (`536.87 MTrits/vector`) | RAM (`A+B`) | Suma (`GT/s`) | Speedup Suma | Dot `A·B` (`GT/s`) | Speedup `A·B` | Bus DDR4 (`Suma`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **1. Binario Nativo (`i8` AVX2)** | `1024 MiB` | `24.23` (`22.16 ms`) | `1.00x` | `12.90` (`41.63 ms`) | `1.00x` | `22.57 GiB/s` |
| **2. Ternario 2-bit Bitplane** | `256 MiB` | `121.50` (`4.42 ms`) | `5.01x` | `51.27` (`10.47 ms`) | `3.98x` | `28.29 GiB/s` |
| **3a. `3-bit → 2-trit` Pura (`u64`)** | **`192 MiB`** | **`174.59` (`3.08 ms`)** | **`7.21x`** | **`67.49` (`7.95 ms`)** | **`5.23x`** | **`30.49 GiB/s`** |
| **3b. `3-bit → 2-trit` Exacta (`u64`)** | `214 MiB` | **`150.52` (`3.57 ms`)** | **`6.21x`** | **`62.84` (`8.54 ms`)** | **`4.87x`** | `29.33 GiB/s` |
| **4. Packed Tryte (5-trit/byte)** | `205 MiB` | `118.45` (`4.53 ms`) | `4.89x` | `29.80` (`18.02 ms`) | `2.31x` | `22.06 GiB/s` |

### Fase 2: Módulo del Kernel `/dev/ternram` (`256 MiB` Dual-Slot A+B, `1 GiB` binario equivalente, 12 hilos)

Medido con `--kernel-only --size-mb 512 --iters 5 --mt` (**536.87 MTrits por vector**, `1024 MiB` binarios en `A+B` comprimidos en `256 MiB` (`2-bit`) o **`192 MiB`** (`3-bit → 2-trit`) dentro del Kernel):

| Modo / Canal | RAM Física (`A+B`) | Carga Ring 0 (`bin→tern`) | Suma (`GT/s`) | Dot `A·B` (`GT/s`) | Speedup `A·B` | Bus DDR4 (`Dot`) | Latencia Rand |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Baseline Binario (`i8` AVX2, 12h)** | `1024 MiB` | — | `24.38` | `14.56` (`36.88 ms`) | `1.00x` | `27.1 GiB/s` | `14.27 ns` |
| **Kernel `2-bit` (`ioctl` Ring 0, 1h)** | `256 MiB` | `174.5 ms` (`5.73 GiB/s`) | `95.39` (`3.91x`) | `46.21` (`11.61 ms`) | `3.17x` | `21.53 GiB/s` | `258.9 ns` |
| **Kernel `2-bit` (`mmap` Zero-Copy, 12h)** | `256 MiB` | — | `138.32` (`5.67x`) | `70.30` (`7.64 ms`) | `4.83x` | `32.73 GiB/s` | **`24.01 ns`** |
| **Kernel `3-bit → 2-trit` (`ioctl` Ring 0, 1h)** | **`192 MiB`** | `195.1 ms` (`5.13 GiB/s`) | `116.64` (`4.79x`) | `44.59` (`12.04 ms`) | `3.06x` | `15.58 GiB/s` | `248.0 ns` |
| **Kernel `3-bit → 2-trit` (`mmap` Zero-Copy, 12h)** | **`192 MiB`** | — | **`181.12` (`7.43x`)** | **`96.32` (`5.57 ms`)** | **`6.62x`** | **`33.64 GiB/s`** | `25.19 ns` |

### Fase 3: Inferencia LLM (`GEMV: y = W · x`) con `VPSHUFB` AVX2 (`--gemv --mt`)

Matriz de pesos $W$ de **`65536 × 4096 = 268.44M` parámetros** × vector de activaciones $x \in [-63, +63]^{4096}$ (12 hilos, L3 barrida):

| Formato de Pesos $W$ | RAM (`MiB`) | Tiempo | `GOPS/s` | Bus DDR4 | vs `FP32` | Est. LLM 3B |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **1. `FP32` Nativo (`AVX2+FMA`, 32 b/w)** | `1024.00` | `32.31 ms` | `16.62` | `30.95 GiB/s` | `1.00x` | `2.8 tok/s` |
| **2. `INT8` Cuantizado (`AVX2`, 8 b/w)** | `256.00` | `8.60 ms` | `62.40` | `29.06 GiB/s` | `3.76x` | `10.4 tok/s` |
| **3. Ternario `2-bit` Exacto (`VPSHUFB`)** | `64.00` | `2.34 ms` | `229.08` | `26.67 GiB/s` | `13.79x` | `38.2 tok/s` |
| **4. `3-bit → 2-trit` (`VPSHUFB` 1.50 b/w)** | **`48.00`** | **`1.53 ms`** | **`351.35`** | **`30.68 GiB/s`** | **`21.14x`** | **`58.6 tok/s`** |

---

## 4. Cómo Compilar y Ejecutar

### Tests y Benchmark User-Space (Fase 1)
```bash
cargo test --release
cargo run --release -p ternario-bench -- --size-mb 256 --iters 7
# Para escalar a buffers de 512 MiB o 1 GiB y modo multihilo (--mt usa todos los hilos):
cargo run --release -p ternario-bench -- --size-mb 512 --mt
# Benchmark de inferencia LLM (GEMV y = W · x con VPSHUFB AVX2 en 12 hilos):
cargo run --release -p ternario-bench -- --gemv --mt --iters 5
```

### Módulo del Kernel `/dev/ternram` (Fase 2)
Requiere `linux-headers` con `CONFIG_RUST=y` y el mismo `rustc` con el que se compiló el kernel (`/usr/bin/rustc` en Arch Linux):

```bash
# 1. Compilar el módulo ternram.ko
make -C kernel/ternram

# 2. Cargar temporalmente en el kernel y dar permisos al dispositivo
sudo insmod kernel/ternram/ternram.ko
sudo chmod 666 /dev/ternram
sudo dmesg | tail -n 3

# 3. Correr el benchmark contra /dev/ternram
./target/release/ternario-bench --kernel-only

# 4. Descargar el módulo y liberar toda la RAM reservada
sudo rmmod ternram
sudo dmesg | tail -n 3
```
