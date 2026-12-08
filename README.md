<<<<<<< HEAD
# ternario-v2 — `ternram_ctl`: pools de RAM ternaria dinámicos (`/dev/ternram-ctl`)

> Copia experimental de `crates/ternario` (el original **no se toca**). Convive con `ternram` v0.2 sin chocar:
> distinto módulo (`ternram_ctl`), dispositivo (`/dev/ternram-ctl`) y paquete DKMS (`ternram-ctl 0.3.0`).

## Qué aporta frente a `ternram` v0.2

| | `ternram` v0.2 (`crates/ternario`) | `ternram_ctl` v0.3 (`ternario-v2`) |
|---|---|---|
| Dispositivo | `/dev/ternram` | `/dev/ternram-ctl` |
| Pools | 1 fijo de 64 MiB, compilado en el código | **Los que haga falta, con nombre y tamaño pedidos por `ioctl`** |
| Reservar / liberar | Al cargar / descargar el módulo | **`CREATE` / `DESTROY` en caliente**, o `AUTO_FREE` al cerrar la app |
| Cambiar tamaños | Editar código y recompilar | **Parámetros del módulo** (`/etc/modprobe.d`), sin recompilar |
| Varios proyectos | No | Sí, cada app su pool aislado (`invest`, `vision`, `llm`…) |
| Cliente Rust | Código `extern "C"` suelto | Crate [`ternram-client`](crates/ternram-client) + CLI `ternramctl` |

Cada app abre `/dev/ternram-ctl`, pide "crea el pool `invest` de 64 MiB", lo mapea con `mmap` (Zero-Copy) y,
cuando termina, lo borra o deja que el kernel lo libere.

---

## 1. Ciclo de vida de un pool

```text
open("/dev/ternram-ctl")  ──►  fd sin pool
        │ ioctl CREATE {name, size, flags}   (o OPEN {name} si ya existe)
        ▼
fd ligado a UN pool  ──►  mmap(fd) = RAM física compartida y Zero-Copy
        │ ioctl LOAD_TRITS / DOT_KERNEL / SUM_KERNEL / GET_TRIT / CLEAR / GET_INFO
        ▼
 DESTROY {name}  → el nombre queda libre ya; la RAM vuelve a Linux al cerrarse el último fd
 close(fd)       → con AUTO_FREE y sin más fds, el pool se borra solo (también si la app crashea)
```

* **Un fd = un pool.** Para usar varios pools, abre varios fds. Un segundo `CREATE`/`OPEN` sobre el mismo fd devuelve `EBUSY`.
* **Compartir:** varios procesos pueden hacer `OPEN` del mismo nombre y ven la misma memoria (`handles` cuenta los fds abiertos).
* **Persistencia:** sin `AUTO_FREE` el pool **sigue vivo cuando la app se cierra** (hot-reload en `0 ms` al reiniciarla)
  hasta un `DESTROY` explícito o hasta descargar el módulo (que libera todo lo que quede).
* **Seguridad de memoria:** un `mmap` retiene el `struct file`, así que la RAM **nunca** se libera mientras exista un mapeo vivo,
  ni siquiera después de `DESTROY` (que solo libera el nombre y marca el pool para liberarse al cerrar el último fd).

### Flags de `CREATE`

| Flag | Valor | Efecto |
|---|---|---|
| `TERN_POOL_AUTO_FREE` | `1 << 0` | Libera el pool al cerrarse el último fd que lo tiene abierto (cierre normal o crash). |
| `TERN_POOL_EXCL` | `1 << 1` | `CREATE` falla con `EEXIST` si el nombre ya existe (por defecto lo abre). |

Si el pool ya existía y pides un `size_bytes` distinto (≠ 0), `CREATE` devuelve `EINVAL`. Con `size_bytes = 0` solo abre.

## 2. ABI de `ioctl` (tipo `'T'` = `0x54`)

**Control de pools** (nuevos):

| ioctl | Número | Argumento | Qué hace |
|---|---|---|---|
| `TERN_CTL_CREATE` | `0xC040_5410` | `TernPoolReq` (64 B) | Crea u abre el pool y liga el fd. Devuelve tamaño real, flags, `handles` y `created`. |
| `TERN_CTL_OPEN` | `0xC040_5411` | `TernPoolReq` | Abre un pool existente (`ENOENT` si no existe). |
| `TERN_CTL_DESTROY` | `0xC040_5412` | `TernPoolReq` | Borra el pool por nombre; con nombre vacío, el pool ligado al fd (`ENXIO` si no hay). |
| `TERN_CTL_LIST` | `0xC020_5413` | `TernListReq` (32 B) + array de `TernPoolEntry` (56 B) | Lista los pools existentes (`total` y `written`). |
| `TERN_CTL_STATS` | `0x8028_5414` | `TernStats` (40 B) | RAM reservada, límites vigentes y número de pools. |
| `TERN_CTL_POOL_INFO` | `0xC040_5415` | `TernPoolReq` | Estado del pool ligado al fd (tamaño, flags, handles). |

**Operaciones de datos** (mismos números que `ternram` v0.2, ahora sobre el pool ligado al fd; sin pool devuelven `ENXIO`):
`GET_INFO` `0x8020_5401`, `LOAD_TRITS` `0xC028_5402`, `SUM_KERNEL` `0x8018_5403`, `GET_TRIT` `0xC010_5404`,
`DOT_KERNEL` `0x8018_5405`, `CLEAR` `0x0000_5406` y `mmap`. Cada pool se divide en 2 slots de `size / 2` (para `DOT_KERNEL` y `ternario-bench`).

`TernPoolReq`: `name[32]` (ASCII `[A-Za-z0-9._-]`, 1..=31 caracteres + NUL), `size_bytes`, `flags`, `handles` (salida), `created` (salida).

**Errores:** `EINVAL` (nombre/tamaño inválido), `EEXIST` (`EXCL`), `ENOENT` (`OPEN`/`DESTROY` sin pool), `EBUSY` (fd ya ligado),
`ENOSPC` (cuota global, máx. de pools o pool demasiado grande), `ENOMEM` (sin RAM), `ENXIO` (fd sin pool), `ENOTTY` (ioctl desconocido).

## 3. Límites configurables (parámetros del módulo)

La RAM de `vmalloc_user` queda **fijada** (no se swapea), por eso hay cuotas. Se fijan al cargar el módulo y no hace falta recompilar:

| Parámetro | Default | Qué limita |
|---|---|---|
| `max_total_mb` | `4096` (4 GiB) | RAM total sumando todos los pools |
| `max_pool_mb` | `2048` (2 GiB) | Un solo pool |
| `max_pools` | `64` | Pools simultáneos (techo duro: 256) |

`install.sh` crea `/etc/modprobe.d/ternram-ctl.conf` con los defaults y **no lo sobrescribe** si ya existe. Ejemplo para cargar un modelo de IA de 16 GiB:

```bash
# /etc/modprobe.d/ternram-ctl.conf
options ternram_ctl max_total_mb=20480 max_pool_mb=16384 max_pools=64

sudo modprobe -r ternram_ctl && sudo modprobe ternram_ctl      # aplicar (sin pools en uso: se pierden al recargar)
sudo modprobe ternram_ctl max_total_mb=20480 max_pool_mb=16384  # alternativa: probar sin tocar el archivo
cat /sys/module/ternram_ctl/parameters/max_total_mb           # valor vigente
ternramctl stats                                               # límites + RAM reservada
```

Subir el límite no reserva nada: la RAM solo se pide en `CREATE` y se devuelve con `DESTROY`/`AUTO_FREE`. Comprueba tener RAM libre antes de crear pools grandes.

## 4. Instalación y prueba

```bash
cd crates/ternario-v2
sudo ./kernel/ternram/install.sh            # DKMS + udev (0600, tu usuario) + modprobe.conf + carga al arrancar
cargo run --release -p ternram-client --bin ternramctl -- selftest   # debe terminar en "SELFTEST OK"
sudo ./kernel/ternram/uninstall.sh          # quita módulo, DKMS, udev y modprobe.conf (RAM liberada)
```

Tras actualizar kernel, DKMS recompila el módulo automáticamente. Diagnóstico: `sudo dmesg | grep ternram_ctl`
(registra cada pool creado/borrado/liberado).

### CLI `ternramctl`

```bash
ternramctl create <nombre> <MiB> [--auto-free] [--excl]   # crea/abre un pool (la CLI lo suelta al terminar)
ternramctl list                                            # nombre, tamaño, handles, flags
ternramctl stats                                           # pools, RAM reservada y límites vigentes
ternramctl destroy <nombre>                                # borra el pool
ternramctl selftest                                        # create+mmap+open compartido+EXCL+destroy+auto-free
```

> Un pool creado sin `--auto-free` aparece en `list` con `HANDLES 0` cuando la CLI termina: sigue reservado hasta `destroy`.

## 5. Usarlo desde Rust (`ternram-client`)

```rust
use ternram_client::{TernPool, FLAG_AUTO_FREE};

// Crea (o abre) el pool "invest" de 64 MiB; se libera solo al cerrar la app, incluso si crashea.
let pool = TernPool::create("invest", 64 << 20, FLAG_AUTO_FREE)?;
let mem: &mut [u8] = pool.as_mut_slice();      // Zero-Copy sobre RAM física del kernel
mem[0] = 1;

let other = TernPool::open("invest")?;          // otro proceso/fd ve la misma memoria
println!("{} handles", pool.info()?.handles);

pool.destroy()?;                                // libera el nombre ya; la RAM vuelve a Linux al cerrar el último fd
// ternram_client::list()? · ternram_client::stats()? · ternram_client::destroy("invest")?
```

`TernPool` desmapea (`munmap`) al soltarse (`Drop`). Los tests del crate verifican que tamaños de estructuras y números de `ioctl`
coinciden con el kernel (el módulo lo comprueba además con `const assert!` al compilar).

---

=======
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
# Ternario: Benchmark de RAM Física (Binario vs Ternario) + Módulo de Kernel Linux en Rust

Experimento de ingeniería de sistemas y arquitectura de memoria diseñado en **Rust** para validar en hardware real (`x86_64` binario + DDR4) cuánto rendimiento y densidad de RAM se gana al representar datos en **lógica ternaria balanceada `{-1, 0, +1}`**, comparando:

1. **User-Space (Fase 1):** Binario nativo (`i8` con `AVX2`) frente a 4 esquemas ternarios, incluyendo el esquema propio **`3 bits → 2 trits`** (variante pura `1.50 b/trit` y variante exacta sin pérdida `~1.67 b/trit`).
<<<<<<< HEAD
2. **Kernel-Space (Fase 2):** Un módulo cargable del Kernel de Linux escrito en **Rust puro (`Rust-for-Linux`)** que crea `/dev/ternram-ctl`, gestiona pools nombrados de RAM física vía `vmalloc_user` y expone tanto cómputo en **Ring 0 (`ioctl`)** como acceso directo **`mmap` Zero-Copy**.

---
=======
2. **Kernel-Space (Fase 2):** Un módulo cargable del Kernel de Linux escrito en **Rust puro (`Rust-for-Linux`)** que crea `/dev/ternram`, reserva RAM física temporalmente vía `vmalloc_user` y expone tanto cómputo en **Ring 0 (`ioctl`)** como acceso directo **`mmap` Zero-Copy**.

---
Dejo este codigo para ayudar con futuros projectos. el .ko del kernel no es requerido.
---
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897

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
<<<<<<< HEAD
ternario-v2/
=======
ternario/
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
├── Cargo.toml                  # Workspace Rust (LTO fat, opt-level 3)
├── .cargo/config.toml          # target-cpu=native (AVX2, BMI2, POPCNT)
├── crates/
│   ├── ternario-core/          # Librería #![no_std]: codificaciones, AVX2/BMI2 y tests
<<<<<<< HEAD
│   ├── ternario-bench/         # Benchmark de RAM fría (barrido L3 64 MiB) + cliente dinámico /dev/ternram-ctl (crea y destruye su pool)
│   └── ternram-client/         # Cliente de /dev/ternram-ctl: TernPool (create/open/destroy/list/stats) + CLI ternramctl
└── kernel/
    └── ternram/                # Módulo del Kernel Linux en Rust puro (ternram_ctl.ko, v0.3)
        ├── Kbuild              # Compilación Kbuild con +popcnt,+bmi2 (solo GPR, sin FPU)
        ├── Makefile
        ├── dkms.conf           # Paquete DKMS ternram-ctl 0.3.0
        ├── install.sh / uninstall.sh   # DKMS + udev (0600) + /etc/modprobe.d/ternram-ctl.conf
        └── ternram_ctl.rs      # Driver MiscDevice /dev/ternram-ctl (pools dinámicos + ioctl Ring 0 + mmap Zero-Copy)
=======
│   └── ternario-bench/         # Benchmark de RAM fría (barrido L3 64 MiB) + cliente /dev/ternram
└── kernel/
    └── ternram/                # Módulo del Kernel Linux en Rust puro (ternram.ko)
        ├── Kbuild              # Compilación Kbuild con +popcnt,+bmi2 (solo GPR, sin FPU)
        ├── Makefile
        └── ternram.rs          # Driver MiscDevice /dev/ternram (ioctl Ring 0 + mmap Zero-Copy)
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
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

<<<<<<< HEAD
### Fase 2: Módulo del Kernel `/dev/ternram-ctl` (pool dinámico `128 MiB`, 12 hilos)

Medido con `--kernel-only --mt --iters 5` (**268.44 MTrits por vector**, `512 MiB` binarios en `A+B`; `ternario-bench` crea un pool temporal `bench-<pid>` de **`128.00 MiB`** vía `ternram-client`, ejecuta las pruebas y lo destruye al terminar):

| Modo / Canal | RAM Física (`A+B`) | Carga Ring 0 (`bin→tern`) | Suma (`GT/s`) | Dot `A·B` (`GT/s`) | Speedup `A·B` | Bus DDR4 (`Dot`) | Latencia Rand |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Baseline Binario (`i8` AVX2, 12h)** | `512 MiB` | — | `34.15` (`7.86 ms`) | `17.05` (`15.74 ms`) | `1.00x` | — | `14.20 ns` |
| **Kernel `2-bit` (`ioctl` Ring 0, 1h)** | `128 MiB` | `86.38 ms` (`5.79 GiB/s`) | `101.05` (`2.96x`) | `42.17` (`6.36 ms`) | `2.47x` | `19.65 GiB/s` | `324.0 ns` |
| **Kernel `2-bit` (`mmap` Zero-Copy, 12h)** | `128 MiB` | — | `140.90` (`4.13x`) | `66.86` (`4.01 ms`) | `3.92x` | `31.14 GiB/s` | **`22.10 ns`** |
| **Kernel `3-bit → 2-trit` (`ioctl` Ring 0, 1h)** | **`96 MiB`** | `96.88 ms` (`5.16 GiB/s`) | `116.42` (`3.41x`) | `46.74` (`5.74 ms`) | `2.74x` | `16.33 GiB/s` | `310.9 ns` |
| **Kernel `3-bit → 2-trit` (`mmap` Zero-Copy, 12h)** | **`96 MiB`** | — | **`212.59` (`6.22x`)** | **`93.49` (`2.87 ms`)** | **`5.48x`** | **`32.65 GiB/s`** | `22.36 ns` |

### Fase 3: Inferencia LLM (`GEMV: y = W · x`) con `VPSHUFB` AVX2 (`--gemv --mt --rows 65536 --cols 4096`)
=======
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
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897

Matriz de pesos $W$ de **`65536 × 4096 = 268.44M` parámetros** × vector de activaciones $x \in [-63, +63]^{4096}$ (12 hilos, L3 barrida):

| Formato de Pesos $W$ | RAM (`MiB`) | Tiempo | `GOPS/s` | Bus DDR4 | vs `FP32` | Est. LLM 3B |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
<<<<<<< HEAD
| **1. `FP32` Nativo (`AVX2+FMA`, 32 b/w)** | `1024.00` | `27.11 ms` | `19.80` | `36.89 GiB/s` | `1.00x` | `3.3 tok/s` |
| **2. `INT8` Cuantizado (`AVX2`, 8 b/w)** | `256.00` | `7.10 ms` | `75.63` | `35.22 GiB/s` | `3.82x` | `12.6 tok/s` |
| **3. Ternario `2-bit` Exacto (`VPSHUFB`)** | `64.00` | `1.61 ms` | `333.74` | `38.85 GiB/s` | `16.85x` | `55.6 tok/s` |
| **4. `3-bit → 2-trit` (`VPSHUFB` 1.50 b/w)** | **`48.00`** | **`1.16 ms`** | **`461.72`** | **`40.31 GiB/s`** | **`23.32x`** | **`77.0 tok/s`** |
=======
| **1. `FP32` Nativo (`AVX2+FMA`, 32 b/w)** | `1024.00` | `32.31 ms` | `16.62` | `30.95 GiB/s` | `1.00x` | `2.8 tok/s` |
| **2. `INT8` Cuantizado (`AVX2`, 8 b/w)** | `256.00` | `8.60 ms` | `62.40` | `29.06 GiB/s` | `3.76x` | `10.4 tok/s` |
| **3. Ternario `2-bit` Exacto (`VPSHUFB`)** | `64.00` | `2.34 ms` | `229.08` | `26.67 GiB/s` | `13.79x` | `38.2 tok/s` |
| **4. `3-bit → 2-trit` (`VPSHUFB` 1.50 b/w)** | **`48.00`** | **`1.53 ms`** | **`351.35`** | **`30.68 GiB/s`** | **`21.14x`** | **`58.6 tok/s`** |
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897

---

## 4. Cómo Compilar y Ejecutar

<<<<<<< HEAD
### Tests y Benchmark User-Space (Fase 1 y GEMV)
=======
### Tests y Benchmark User-Space (Fase 1)
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
```bash
cargo test --release
cargo run --release -p ternario-bench -- --size-mb 256 --iters 7
# Para escalar a buffers de 512 MiB o 1 GiB y modo multihilo (--mt usa todos los hilos):
cargo run --release -p ternario-bench -- --size-mb 512 --mt
# Benchmark de inferencia LLM (GEMV y = W · x con VPSHUFB AVX2 en 12 hilos):
<<<<<<< HEAD
cargo run --release -p ternario-bench -- --gemv --mt --rows 65536 --cols 4096
```

### Benchmark contra `/dev/ternram-ctl` (Fase 2)
Requiere `linux-headers` con `CONFIG_RUST=y`, el mismo `rustc` del kernel (`/usr/bin/rustc` en Arch Linux) y el módulo `ternram_ctl` cargado:

```bash
# 1. Instalar / cargar el módulo DKMS (crea /dev/ternram-ctl con permisos 0600 para tu usuario)
sudo ./kernel/ternram/install.sh

# 2. Compilar y correr el benchmark (crea su pool temporal, mide Ring 0 + mmap y lo destruye al salir)
cargo build --release -p ternario-bench
./target/release/ternario-bench --kernel-only --mt --iters 5

# 3. Verificar que no quedó ningún pool reservado
./target/release/ternramctl list
./target/release/ternramctl stats
=======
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
>>>>>>> cf2cb0476cb9bb03653f46dc0bea1963a9e99897
```
