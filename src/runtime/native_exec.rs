//! SH28 — real machine-code exec: AOT/JIT image bytes run on the actual CPU
//! via an anonymous RW mapping + `make_exec` + a direct call — NOT the
//! simulated guest MM (`os_mm_call` interprets template bytes; this runs the
//! bytes as real native code). This is the primitive the `exec-image` verb
//! and the `os_native_exec` Kab native sit on.

use std::io;

/// Page cap for exec payloads — small images stay a malformed-image guard,
/// but the synthesized AOT GC fn alone is ~5 KiB of x64, so one page is no
/// longer a valid ceiling; 1 MiB keeps the guard meaningful.
///
/// SH33: the linked self-host DAG lowers ~340k ops to ~3.4 MiB of x64 — real
/// capstone images legitimately exceed the smoke-test ceiling. 64 MiB keeps
/// the malformed-image guard without rejecting working images.
const MAX_EXEC_BYTES: usize = 64 * 1024 * 1024;

/// Data-payload cap — separate from code: the aot-tv1 heap lives in the
/// RW data mapping. The compiler image bakes hlimit at ng+2+16Mi qwords
/// (~128 MiB). 256 MiB keeps the malformed-image guard without rejecting
/// that mapping. Code stays at 64 MiB.
const MAX_EXEC_DATA: usize = 256 * 1024 * 1024;

/// Run `bytes` as a real `extern "C" fn() -> i64` on the host CPU. The byte
/// slice must be position-independent, preserve callee-saved registers, keep
/// the stack 16-byte aligned at its own calls, and end in `ret` (0xC3) — the
/// AOT emitters in lib/kab/aot guarantee that contract for their domain.
#[cfg(not(target_arch = "wasm32"))]
pub fn exec_bytes(bytes: &[u8]) -> Result<i64, String> {
    exec_bytes_arg(bytes, 0)
}

/// Run `bytes` as a real `extern "C" fn(i64) -> i64` on the host CPU — `arg`
/// crosses the ABI boundary in the platform's first-arg register (rcx on
/// win64, rdi on SysV). No-arg images simply ignore it, so `exec_bytes` is
/// `exec_bytes_arg(bytes, 0)`. Same byte contract as `exec_bytes`.
#[cfg(not(target_arch = "wasm32"))]
pub fn exec_bytes_arg(bytes: &[u8], arg: i64) -> Result<i64, String> {
    exec_bytes_data(bytes, arg, &[])
}

/// Run `bytes` as a real `extern "C" fn(i64, i64) -> i64` on the host CPU —
/// `arg` is the ABI first arg and, when `data` is non-empty, a separate RW
/// mapping holding `data` is allocated and its base pointer passed as the
/// ABI second arg (rdx on win64, rsi on SysV). This is the real-memory
/// sibling of the image's `data:`/`rodata:` sections: image-carried payloads
/// read through a live pointer, not baked immediates. Empty `data` passes 0.
#[cfg(not(target_arch = "wasm32"))]
pub fn exec_bytes_data(bytes: &[u8], arg: i64, data: &[u8]) -> Result<i64, String> {
    exec_bytes_data_sized(bytes, arg, data, data.len())
}

/// The first call with a given byte string creates the executable page.
/// A repeat call keeps that page. A fresh page on every measurement is
/// scanned by the OS and costs seconds before the image runs.
#[cfg(not(target_arch = "wasm32"))]
fn cached_exec_ptr(bytes: &[u8]) -> Result<*const u8, String> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    const MAX_PAGES: usize = 256;
    thread_local! {
        static PAGES: RefCell<HashMap<Vec<u8>, memmap2::Mmap>> =
            RefCell::new(HashMap::new());
    }
    PAGES.with(|pages| {
        let mut pages = pages.borrow_mut();
        if !pages.contains_key(bytes) {
            if pages.len() >= MAX_PAGES {
                // Drop every RX mapping — pointers are only borrowed for
                // the duration of one exec call, so a full reset is safe.
                pages.clear();
            }
            let mut code_mm = memmap2::MmapOptions::new()
                .len(bytes.len().max(1))
                .map_anon()
                .map_err(|e: io::Error| format!("native_exec: map: {e}"))?;
            code_mm[..].copy_from_slice(bytes);
            let code = code_mm
                .make_exec()
                .map_err(|e: io::Error| format!("native_exec: make_exec: {e}"))?;
            pages.insert(bytes.to_vec(), code);
        }
        Ok(pages.get(bytes).unwrap().as_ptr())
    })
}

/// Host-print trampoline for the aot-tv1 `hcall` op: the image's last data
/// qword holds this function's address — the emitted `call qword [r12+off]`
/// lands here with (ptr, len) in the host ABI's first two arg registers.
/// Prints the byte slice plus a newline (the `println` contract) and returns
/// 0 in rax.
#[cfg(not(target_arch = "wasm32"))]
extern "C" fn kab_host_print(ptr: *const u8, len: usize) -> i64 {
    use std::io::Write;
    if ptr.is_null() && len > 0 {
        return -1;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let s = String::from_utf8_lossy(bytes);
    let out = io::stdout();
    let mut h = out.lock();
    let _ = h.write_all(s.as_bytes());
    let _ = h.write_all(b"\n");
    let _ = h.flush();
    0
}

/// Host read-file trampoline for the aot-tv1 `hcall` op, planted at
/// `map_len-24` (capability id 2). Args `(path_ptr, path_len, dst_ptr,
/// dst_cap)` in rcx/rdx/r8/r9. `dst==null` is a size probe → returns the
/// file length; otherwise copies into the image's buffer → bytes
/// written. Returns -1 on IO/UTF-8-path error, -2 when `cap` is too
/// small.
#[cfg(not(target_arch = "wasm32"))]
extern "C" fn kab_host_read_file(
    path: *const u8,
    path_len: usize,
    dst: *mut u8,
    cap: usize,
) -> i64 {
    if path.is_null() {
        return -1;
    }
    let pb = unsafe { std::slice::from_raw_parts(path, path_len) };
    let pstr = match std::str::from_utf8(pb) {
        Ok(s) => s,
        Err(_) => return -1,
    };
    let data = match std::fs::read(pstr) {
        Ok(d) => d,
        Err(_) => return -1,
    };
    if dst.is_null() {
        return data.len() as i64;
    }
    if data.len() > cap {
        return -2;
    }
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
    data.len() as i64
}

/// Host write-file trampoline, planted at `map_len-32` (capability id
/// 3). Args `(path_ptr, path_len, src_ptr, src_len)` → 0 on success,
/// -1 on IO/UTF-8-path error.
#[cfg(not(target_arch = "wasm32"))]
extern "C" fn kab_host_write_file(
    path: *const u8,
    path_len: usize,
    src: *const u8,
    len: usize,
) -> i64 {
    if path.is_null() || (src.is_null() && len > 0) {
        return -1;
    }
    let pb = unsafe { std::slice::from_raw_parts(path, path_len) };
    let pstr = match std::str::from_utf8(pb) {
        Ok(s) => s,
        Err(_) => return -1,
    };
    let bytes = unsafe { std::slice::from_raw_parts(src, len) };
    match std::fs::write(pstr, bytes) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Build the aot-tv1 argv block in a leaked anonymous mapping:
/// `[argc][argv0..][0][envp0..][0]` of raw pointers into one shared
/// NUL-terminated string pool. The image's `os_args`/`env_get` seqs walk
/// it via `xloadq`/`xloadb`. Layout mirrors the ELF `_start` stack so the
/// same block works for in-process exec and bare-metal images.
#[cfg(not(target_arch = "wasm32"))]
fn build_argv_block() -> Result<*mut u8, String> {
    let strs: Vec<String> = std::env::args().collect();
    let envs: Vec<String> = std::env::vars().map(|(k, v)| format!("{k}={v}")).collect();
    let pool_bytes: usize = strs.iter().chain(envs.iter()).map(|s| s.len() + 1).sum();
    let nq = 1 + strs.len() + 1 + envs.len() + 1;
    let mut m = memmap2::MmapOptions::new()
        .len(nq * 8 + pool_bytes)
        .map_anon()
        .map_err(|e| format!("native_exec: argv map: {e}"))?;
    let mut pool = nq * 8;
    let argc = (strs.len() as u64).to_le_bytes();
    m[0..8].copy_from_slice(&argc);
    for (i, s) in strs.iter().chain(envs.iter()).enumerate() {
        let idx = if i < strs.len() { 1 + i } else { 1 + strs.len() + 1 + (i - strs.len()) };
        let q = (m.as_ptr() as usize + pool).to_le_bytes();
        m[idx * 8..idx * 8 + 8].copy_from_slice(&q);
        m[pool..pool + s.len()].copy_from_slice(s.as_bytes());
        pool += s.len() + 1;
    }
    Ok(Box::leak(Box::new(m)).as_mut_ptr())
}

/// `exec_bytes_data` with an explicit data-mapping size: `data_len` may
/// exceed `data.len()` — the anonymous mapping is zero-filled past the
/// copied payload, which is how large mostly-zero data pages (aot-tv1
/// globals + bump heap) get mapped without materializing every byte.
///
/// aot-tv1 `hcall` convention: when the mapping is ≥8 bytes the LAST qword
/// is overwritten with the `kab_host_print` trampoline address. The image
/// reserves that qword (heap `limit` + 1) so `call [r12+off]` with
/// off = mapLen-8 reaches the host; images that never emit `hcall` are
/// unaffected (their heap bound sits below the reserved slot).
///
/// aot-tv1 argv convention: when the mapping is ≥16 bytes the SECOND-TO-LAST
/// qword (map_len-16) is overwritten with a pointer to a real argv block
/// ([argc][argv0..][0][envp0..][0]). Images that reserve that slot (first
/// qword past the heap bound) get real process argv via `os_args`; others
/// either leave it unreachable above the heap bound or fail the seq's
/// sanity check and see an empty argv.
/// AOT-9 diagnostics: a guest that hits `ud2` (halloc bound / trap op) or
/// a wild pointer crashes the host process with no hint of where. A first-
/// chance vectored exception handler (Windows) prints the guest RIP and,
/// for access violations, the faulting address — `rip - code_base` maps
/// straight into the emitted image's fn offsets. The handler always
/// continues the search so the process still crashes/behaves as before;
/// it only adds the diagnostic line.
#[cfg(windows)]
mod veh {
    use std::sync::atomic::{AtomicUsize, Ordering};
    pub static CODE_BASE: AtomicUsize = AtomicUsize::new(0);
    pub static CODE_LEN: AtomicUsize = AtomicUsize::new(0);
    pub static DATA_BASE: AtomicUsize = AtomicUsize::new(0);
    pub static DATA_LEN: AtomicUsize = AtomicUsize::new(0);
    static ONCE: std::sync::Once = std::sync::Once::new();
    static CRASHES: AtomicUsize = AtomicUsize::new(0);

    extern "system" {
        fn ExitProcess(code: u32) -> !;
    }

    type PVOID = *mut core::ffi::c_void;
    #[repr(C)]
    pub struct EXCEPTION_RECORD {
        pub exception_code: u32,
        pub exception_flags: u32,
        pub exception_record: *mut EXCEPTION_RECORD,
        pub exception_address: PVOID,
        pub number_parameters: u32,
        pub exception_information: [usize; 15],
    }
    /// x64 CONTEXT register block: Rax @0x78, Rcx @0x80, Rdx @0x88,
    /// Rbx @0x90, Rsp @0x98, Rbp @0xA0, Rsi @0xA8, Rdi @0xB0, R8..R15
    /// @0xB8..0xF0, Rip @0xF8.
    #[repr(C)]
    pub struct CONTEXT {
        _pad: [u8; 0x78],
        pub rax: usize,
        pub rcx: usize,
        pub rdx: usize,
        pub rbx: usize,
        pub rsp: usize,
        pub rbp: usize,
        pub rsi: usize,
        pub rdi: usize,
        pub r8: usize,
        pub r9: usize,
        pub r10: usize,
        pub r11: usize,
        pub r12: usize,
        pub r13: usize,
        pub r14: usize,
        pub r15: usize,
        pub rip: usize,
    }
    #[repr(C)]
    pub struct EXCEPTION_POINTERS {
        pub exception_record: *mut EXCEPTION_RECORD,
        pub context_record: *mut CONTEXT,
    }
    extern "system" {
        fn AddVectoredExceptionHandler(
            first: u32,
            handler: unsafe extern "system" fn(*mut EXCEPTION_POINTERS) -> i32,
        ) -> PVOID;
    }
    unsafe extern "system" fn handler(ptrs: *mut EXCEPTION_POINTERS) -> i32 {
        if ptrs.is_null() {
            return 0;
        }
        let er = unsafe { &*(*ptrs).exception_record };
        let ctx = unsafe { &*(*ptrs).context_record };
        let base = CODE_BASE.load(Ordering::SeqCst);
        let clen = CODE_LEN.load(Ordering::SeqCst);
        let dbase = DATA_BASE.load(Ordering::SeqCst);
        let dlen = DATA_LEN.load(Ordering::SeqCst);
        eprintln!(
            "[native_exec VEH] code={:#x} rip={:#x} rsp={:#x} rip-base={:#x}/{:#x} rip-r12={:#x}/{:#x} excaddr={:#x}",
            er.exception_code,
            ctx.rip,
            ctx.rsp,
            ctx.rip.wrapping_sub(base),
            clen,
            ctx.rip.wrapping_sub(dbase),
            dlen,
            er.exception_address as usize,
        );
        eprintln!(
            "[native_exec VEH] rax={:#x} rbx={:#x} rcx={:#x} rdx={:#x} rsi={:#x} rdi={:#x}",
            ctx.rax, ctx.rbx, ctx.rcx, ctx.rdx, ctx.rsi, ctx.rdi
        );
        eprintln!(
            "[native_exec VEH] rbp={:#x} r8={:#x} r9={:#x} r10={:#x} r11={:#x} r12={:#x}(d+{:#x}) r13={:#x} r14={:#x} r15={:#x}",
            ctx.rbp, ctx.r8, ctx.r9, ctx.r10, ctx.r11,
            ctx.r12, ctx.r12.wrapping_sub(dbase), ctx.r13, ctx.r14, ctx.r15
        );
        if er.number_parameters >= 2 {
            eprintln!(
                "[native_exec VEH] exinfo(op,addr)=({:#x},{:#x})",
                er.exception_information[0], er.exception_information[1]
            );
        }
        // AOT-9 diagnostics: for a call/jmp-to-0 crash the return address
        // the caller pushed sits at [rsp] — dump it so rip-base of the
        // *caller* can be recovered ([rsp]-base). Also [rbp+8] holds the
        // frame's return address for ret-to-0 crashes.
        let n = CRASHES.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            let sp = ctx.rsp as *const usize;
            if !sp.is_null() && ctx.rsp > 0x10000 {
                let mut i = 0usize;
                while i < 4 {
                    eprintln!(
                        "[native_exec VEH] [rsp+{:#x}]={:#x} (base+{:#x})",
                        i * 8,
                        unsafe { *sp.add(i) },
                        unsafe { *sp.add(i) }.wrapping_sub(base)
                    );
                    i += 1;
                }
            }
            let fp = ctx.rbp.wrapping_add(8) as *const usize;
            if ctx.rbp > 0x10000 {
                eprintln!(
                    "[native_exec VEH] [rbp+8]={:#x} (base+{:#x})",
                    unsafe { *fp },
                    unsafe { *fp }.wrapping_sub(base)
                );
            }
        }
        if n >= 6 {
            // A fault that resumes at the same bad rip re-faults forever;
            // the dump above already captured the first (real) crash.
            eprintln!("[native_exec VEH] {} crashes — halting", n + 1);
            unsafe { ExitProcess(er.exception_code) };
        }
        0 // EXCEPTION_CONTINUE_SEARCH
    }
    pub fn install() {
        ONCE.call_once(|| unsafe {
            AddVectoredExceptionHandler(1, handler);
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn exec_bytes_data_sized(
    bytes: &[u8],
    arg: i64,
    data: &[u8],
    data_len: usize,
) -> Result<i64, String> {
    if bytes.is_empty() || bytes.len() > MAX_EXEC_BYTES {
        return Err(format!("native_exec: bad length {}", bytes.len()));
    }
    let map_len = data_len.max(data.len());
    if map_len > MAX_EXEC_DATA {
        return Err(format!("native_exec: bad data length {}", map_len));
    }
    let code_ptr = cached_exec_ptr(bytes)?;
    #[cfg(windows)]
    {
        veh::install();
        veh::CODE_BASE.store(code_ptr as usize, std::sync::atomic::Ordering::SeqCst);
        veh::CODE_LEN.store(bytes.len(), std::sync::atomic::Ordering::SeqCst);
    }
    // Keep the data mapping alive across the call.
    let data_mm = if map_len == 0 {
        None
    } else {
        let mut m = memmap2::MmapOptions::new()
            .len(map_len)
            .map_anon()
            .map_err(|e: io::Error| format!("native_exec: data map: {e}"))?;
        m[..data.len()].copy_from_slice(data);
        if map_len >= 16 {
            let a = (build_argv_block()? as usize).to_le_bytes();
            m[map_len - 16..map_len - 8].copy_from_slice(&a);
        }
        if map_len >= 8 {
            let a = (kab_host_print as *const () as usize).to_le_bytes();
            m[map_len - 8..map_len].copy_from_slice(&a);
        }
        // Capability slots 2..3 (id counted from the mapping end; the
        // image reaches them via [r12+(hbound+5-1-id)*8]). map_len must
        // be (hbound+NABI)*8 for the slots to land where the image
        // expects — see aotNabiSlot in aot_fn_lower.kab.
        if map_len >= 24 {
            let a = (kab_host_read_file as *const () as usize).to_le_bytes();
            m[map_len - 24..map_len - 16].copy_from_slice(&a);
        }
        if map_len >= 32 {
            let a = (kab_host_write_file as *const () as usize).to_le_bytes();
            m[map_len - 32..map_len - 24].copy_from_slice(&a);
        }
        Some(m)
    };
    let data_ptr = data_mm.as_ref().map(|m| m.as_ptr() as i64).unwrap_or(0);
    #[cfg(windows)]
    {
        veh::DATA_BASE.store(data_ptr as usize, std::sync::atomic::Ordering::SeqCst);
        veh::DATA_LEN.store(map_len, std::sync::atomic::Ordering::SeqCst);
    }
    let f: unsafe extern "C" fn(i64, i64) -> i64 =
        unsafe { std::mem::transmute(code_ptr) };
    Ok(unsafe { f(arg, data_ptr) })
}

#[cfg(target_arch = "wasm32")]
pub fn exec_bytes_data(_bytes: &[u8], _arg: i64, _data: &[u8]) -> Result<i64, String> {
    Err("native_exec: not available on wasm32".into())
}

#[cfg(target_arch = "wasm32")]
pub fn exec_bytes(_bytes: &[u8]) -> Result<i64, String> {
    Err("native_exec: not available on wasm32".into())
}

/// Decode a lowercase hex string into bytes.
pub fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return Err("native_exec: odd hex length".into());
    }
    let val = |c: u8| -> Result<u8, String> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err(format!("native_exec: bad hex digit {}", c as char)),
        }
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i < b.len() {
        out.push((val(b[i])? << 4) | val(b[i + 1])?);
        i += 2;
    }
    Ok(out)
}

/// Extract the `|code:<arch>:<hex>|` payload from a `kabootar-native/1`
/// image; `arch` must match the host (`x64` on x86_64).
fn image_code_bytes(image: &str) -> Result<Vec<u8>, String> {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        return Err("native_exec: unsupported host arch".into());
    };
    let needle = format!("|code:{arch}:");
    let Some(at) = image.find(&needle) else {
        return Err(format!("native_exec: image lacks code:{arch}"));
    };
    let start = at + needle.len();
    let end = image[start..]
        .find('|')
        .map(|i| start + i)
        .unwrap_or(image.len());
    hex_decode(&image[start..end])
}

/// Parse `|<key>:<num>|` out of a `kabootar-native/1` image record.
fn image_field_num(image: &str, key: &str) -> Option<usize> {
    let needle = format!("|{key}:");
    let at = image.find(&needle)? + needle.len();
    let end = image[at..].find('|').map(|i| at + i).unwrap_or(image.len());
    image[at..end].parse().ok()
}

/// `|<key>:<word>|` string field from a `kabootar-native/1` image record.
fn image_field_str(image: &str, key: &str) -> Option<String> {
    let needle = format!("|{key}:");
    let at = image.find(&needle)? + needle.len();
    let end = image[at..].find('|').map(|i| at + i).unwrap_or(image.len());
    Some(image[at..end].to_string())
}

/// Host ABI tag for arg-taking entries: `win64` (first arg in rcx) on
/// Windows, `sysv` (first arg in rdi) everywhere else.
fn host_abi() -> &'static str {
    if cfg!(windows) {
        "win64"
    } else {
        "sysv"
    }
}

/// `|data_hex:<hex>|` payload — bytes the image carries for its writable
/// `data:` section; mapped RW and handed to the entry as the ABI second arg.
fn image_data_bytes(image: &str) -> Result<Vec<u8>, String> {
    let Some(s) = image_field_str(image, "data_hex") else {
        return Ok(Vec::new());
    };
    hex_decode(&s)
}

/// `kabootar exec-image` shared leg: validate a `kabootar-native/1` image,
/// pull its host-arch code section, run the bytes at `entry:` (0 for the
/// fused templates), and return rax — evidence that an image-carried
/// machine-code payload executes on the real CPU. `arg` is passed to the
/// entry as a real ABI first argument; the image's `abi:` field must be the
/// host ABI or `any` (arg reading is ABI-sensitive — refusing a mismatch is
/// more honest than reading the wrong register). A `data_hex` payload is
/// mapped RW and passed as the ABI second argument.
pub fn exec_image_text(image: &str, arg: i64) -> Result<i64, String> {
    if !image.starts_with("kabootar-native/1|") {
        return Err("native_exec: not a kabootar-native/1 image".into());
    }
    if let Some(abi) = image_field_str(image, "abi") {
        if abi != "any" && abi != host_abi() {
            return Err(format!("native_exec: abi {abi} != host {}", host_abi()));
        }
    }
    let bytes = image_code_bytes(image)?;
    let entry = image_field_num(image, "entry").unwrap_or(0);
    if entry >= bytes.len() {
        return Err(format!(
            "native_exec: entry {entry} past code len {}",
            bytes.len()
        ));
    }
    let data = image_data_bytes(image)?;
    exec_bytes_data(&bytes[entry..], arg, &data)
}

/// `kabootar exec-image <path>` leg: load an image from the host FS.
pub fn exec_image_file(path: &str, arg: i64) -> Result<i64, String> {
    let image = std::fs::read_to_string(path)
        .map_err(|e| format!("native_exec: read {path}: {e}"))?;
    exec_image_text(&image, arg)
}

/// `kabootar exec-image <arg>`: `<arg>` may be a path to an image on the
/// host FS, or the `kabootar-native/1|...` image text itself (argv-carried —
/// how the Kab VFS-only producer hands an image to a real child process).
/// `entry_arg` becomes the entry's real ABI first argument.
pub fn exec_image_arg(arg: &str, entry_arg: i64) -> Result<i64, String> {
    if arg.starts_with("kabootar-native/1|") {
        exec_image_text(arg, entry_arg)
    } else {
        exec_image_file(arg, entry_arg)
    }
}
