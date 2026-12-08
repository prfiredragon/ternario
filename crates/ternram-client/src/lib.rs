//! Cliente de `/dev/ternram-ctl` (módulo `ternram_ctl` v0.3): pools de RAM ternaria dinámicos.
//!
//! ```no_run
//! use ternram_client::{TernPool, FLAG_AUTO_FREE};
//! // Crea (o abre) el pool "invest" de 64 MiB; se libera solo al cerrar la app (o si crashea).
//! let pool = TernPool::create("invest", 64 << 20, FLAG_AUTO_FREE).unwrap();
//! let mem: &mut [u8] = pool.as_mut_slice();
//! mem[0] = 1;
//! // pool.destroy() libera el nombre y la RAM de inmediato (en cuanto se cierra el último descriptor).
//! ```

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;

pub const CTL_PATH: &str = "/dev/ternram-ctl";
pub const NAME_MAX: usize = 32;

/// Libera el pool al cerrarse el último descriptor (incluso tras un crash del proceso).
pub const FLAG_AUTO_FREE: u64 = 1 << 0;
/// `create` falla con `EEXIST` si el nombre ya existe (por defecto lo abre).
pub const FLAG_EXCL: u64 = 1 << 1;

const fn ioc(dir: u32, nr: u32, size: usize) -> u64 {
    (((dir << 30) | ((size as u32) << 16) | (0x54 << 8) | nr) as u64) & 0xFFFF_FFFF
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct PoolReq {
    pub name: [u8; NAME_MAX],
    pub size_bytes: u64,
    pub flags: u64,
    pub handles: u64,
    pub created: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct PoolEntry {
    pub name: [u8; NAME_MAX],
    pub size_bytes: u64,
    pub handles: u64,
    pub flags: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct ListReq {
    user_ptr: u64,
    max_entries: u64,
    total: u64,
    written: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub total_bytes: u64,
    pub max_total_bytes: u64,
    pub max_pool_bytes: u64,
    pub pools: u64,
    pub max_pools: u64,
}

const IOCTL_CREATE: u64 = ioc(3, 0x10, std::mem::size_of::<PoolReq>());
const IOCTL_OPEN: u64 = ioc(3, 0x11, std::mem::size_of::<PoolReq>());
const IOCTL_DESTROY: u64 = ioc(3, 0x12, std::mem::size_of::<PoolReq>());
const IOCTL_LIST: u64 = ioc(3, 0x13, std::mem::size_of::<ListReq>());
const IOCTL_STATS: u64 = ioc(2, 0x14, std::mem::size_of::<Stats>());
const IOCTL_POOL_INFO: u64 = ioc(3, 0x15, std::mem::size_of::<PoolReq>());

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 1;

fn encode_name(name: &str) -> io::Result<[u8; NAME_MAX]> {
    let b = name.as_bytes();
    let valid = !b.is_empty()
        && b.len() < NAME_MAX
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "nombre de pool inválido (1..=31 caracteres de [A-Za-z0-9._-])",
        ));
    }
    let mut out = [0u8; NAME_MAX];
    out[..b.len()].copy_from_slice(b);
    Ok(out)
}

pub fn name_to_string(name: &[u8; NAME_MAX]) -> String {
    let len = name.iter().position(|&c| c == 0).unwrap_or(NAME_MAX);
    String::from_utf8_lossy(&name[..len]).into_owned()
}

fn open_ctl() -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(CTL_PATH).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("no se pudo abrir {CTL_PATH}: {e} (¿módulo ternram_ctl cargado?)"),
        )
    })
}

fn call<T>(fd: &File, req: u64, arg: &mut T) -> io::Result<()> {
    // SAFETY: `arg` es una struct `#[repr(C)]` del tamaño que codifica `req`.
    let rc = unsafe { ioctl(fd.as_raw_fd(), req, arg as *mut T) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Pool ternario nombrado, ligado a un descriptor de `/dev/ternram-ctl` y mapeado en memoria.
/// Al soltarse (`Drop`) se desmapea y se cierra el descriptor; con `FLAG_AUTO_FREE` el kernel libera la RAM.
pub struct TernPool {
    fd: File,
    ptr: *mut u8,
    len: usize,
    info: PoolReq,
}

// SAFETY: el mapeo es memoria compartida simple; la coordinación de escritores es responsabilidad del usuario.
unsafe impl Send for TernPool {}
unsafe impl Sync for TernPool {}

impl TernPool {
    /// Crea el pool `name` de `size_bytes` (o lo abre si ya existe, salvo `FLAG_EXCL`).
    pub fn create(name: &str, size_bytes: u64, flags: u64) -> io::Result<Self> {
        let fd = open_ctl()?;
        let mut req = PoolReq {
            name: encode_name(name)?,
            size_bytes,
            flags,
            ..Default::default()
        };
        call(&fd, IOCTL_CREATE, &mut req)?;
        Self::map(fd, req)
    }

    /// Abre un pool existente (nunca lo crea).
    pub fn open(name: &str) -> io::Result<Self> {
        let fd = open_ctl()?;
        let mut req = PoolReq {
            name: encode_name(name)?,
            ..Default::default()
        };
        call(&fd, IOCTL_OPEN, &mut req)?;
        Self::map(fd, req)
    }

    fn map(fd: File, info: PoolReq) -> io::Result<Self> {
        let len = info.size_bytes as usize;
        // SAFETY: el pool ya está ligado al descriptor y `len` es su tamaño real.
        let p = unsafe {
            mmap(std::ptr::null_mut(), len, PROT_READ | PROT_WRITE, MAP_SHARED, fd.as_raw_fd(), 0)
        };
        if p as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, ptr: p as *mut u8, len, info })
    }

    pub fn name(&self) -> String {
        name_to_string(&self.info.name)
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// `true` si esta llamada creó el pool (y no existía).
    pub fn was_created(&self) -> bool {
        self.info.created != 0
    }
    pub fn flags(&self) -> u64 {
        self.info.flags
    }
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: mapeo válido de `len` bytes mientras `self` viva.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
    #[allow(clippy::mut_from_ref)]
    pub fn as_mut_slice(&self) -> &mut [u8] {
        // SAFETY: mapeo `PROT_WRITE` de `len` bytes; el acceso concurrente lo coordina el usuario.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.ptr
    }
    pub fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }

    /// Estado actual del pool (descriptores abiertos, flags, tamaño).
    pub fn info(&self) -> io::Result<PoolReq> {
        let mut req = PoolReq::default();
        call(&self.fd, IOCTL_POOL_INFO, &mut req)?;
        Ok(req)
    }

    /// Borra el pool: libera el nombre ya y la RAM en cuanto se cierre el último descriptor
    /// (este objeto se consume y se desmapea ahora mismo).
    pub fn destroy(self) -> io::Result<PoolReq> {
        let mut req = PoolReq::default(); // nombre vacío = pool ligado a este descriptor
        call(&self.fd, IOCTL_DESTROY, &mut req)?;
        Ok(req)
    }
}

impl Drop for TernPool {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`len` provienen de un `mmap` exitoso y no se usan después.
        unsafe { munmap(self.ptr as *mut c_void, self.len) };
    }
}

/// Borra un pool por nombre sin abrirlo (libera la RAM cuando sus descriptores actuales se cierren).
pub fn destroy(name: &str) -> io::Result<PoolReq> {
    let fd = open_ctl()?;
    let mut req = PoolReq {
        name: encode_name(name)?,
        ..Default::default()
    };
    call(&fd, IOCTL_DESTROY, &mut req)?;
    Ok(req)
}

/// Lista los pools existentes.
pub fn list() -> io::Result<Vec<PoolEntry>> {
    let fd = open_ctl()?;
    let mut buf = vec![PoolEntry::default(); 256];
    let mut req = ListReq {
        user_ptr: buf.as_mut_ptr() as u64,
        max_entries: buf.len() as u64,
        ..Default::default()
    };
    call(&fd, IOCTL_LIST, &mut req)?;
    buf.truncate(req.written as usize);
    Ok(buf)
}

/// Cuotas y uso global de RAM de los pools.
pub fn stats() -> io::Result<Stats> {
    let fd = open_ctl()?;
    let mut st = Stats::default();
    call(&fd, IOCTL_STATS, &mut st)?;
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_sizes_and_ioctl_numbers_match_kernel() {
        assert_eq!(std::mem::size_of::<PoolReq>(), 64);
        assert_eq!(std::mem::size_of::<PoolEntry>(), 56);
        assert_eq!(std::mem::size_of::<ListReq>(), 32);
        assert_eq!(std::mem::size_of::<Stats>(), 40);
        assert_eq!(IOCTL_CREATE, 0xC040_5410);
        assert_eq!(IOCTL_OPEN, 0xC040_5411);
        assert_eq!(IOCTL_DESTROY, 0xC040_5412);
        assert_eq!(IOCTL_LIST, 0xC020_5413);
        assert_eq!(IOCTL_STATS, 0x8028_5414);
        assert_eq!(IOCTL_POOL_INFO, 0xC040_5415);
    }

    #[test]
    fn name_validation() {
        assert!(encode_name("invest").is_ok());
        assert!(encode_name("vision-2.v1_a").is_ok());
        assert!(encode_name("").is_err());
        assert!(encode_name("con espacio").is_err());
        assert!(encode_name(&"x".repeat(32)).is_err());
        assert!(encode_name(&"x".repeat(31)).is_ok());
    }
}
