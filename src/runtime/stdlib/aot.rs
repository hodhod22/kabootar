//! AOT emit fast paths — byte-exact Rust emitters for the hottest x64
//! machine ops, plus bulk helpers. The Kab-side dispatch in
//! lib/kab/aot/aot_fn_x64.kab calls `aot_emit_op` first and falls
//! through to the interpreted branch only when it returns Undefined.
//!
//! Every encoding below mirrors the Kab emit helpers byte-for-byte —
//! the pass-2 audit (emitted length vs declared op length) plus the
//! golden probe (native vs Kab bytes per op) keep them honest.

use crate::value::{Environment, Value};

fn num(v: &Value) -> i64 {
    match v {
        Value::Number(n) => *n,
        Value::Float(f) => *f as i64,
        _ => 0,
    }
}

fn name_of(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s.as_str()),
        _ => None,
    }
}

fn push_b(out: &mut Vec<Value>, bytes: &[u8]) {
    out.extend(bytes.iter().map(|&b| Value::Number(b as i64)));
}

/// x64PushSImm32 — low 32 bits of the signed value, little-endian
/// (Kab normalizes v<0 with +2^32 first; `as i32` is the same mask).
fn push_simm32(out: &mut Vec<Value>, v: i64) {
    push_b(out, &(v as i32).to_le_bytes());
}

/// x64PushU64 — signed i64 little-endian (Kab's %256 loop normalizes
/// negatives to the two's-complement bytes — same thing).
fn push_u64le(out: &mut Vec<Value>, v: i64) {
    push_b(out, &v.to_le_bytes());
}

/// aot_emit_op(op, pos, aux) — emit one machine op's bytes.
/// `pos` is the op's absolute image offset (rel32 bases need it);
/// `aux` is the absolute jump/call target offset for branch ops.
/// Returns the byte array, or Undefined for ops outside the fast set —
/// the caller then runs the interpreted emit branch instead.
fn aot_emit_op_native(args: &[Value], _env: &mut Environment) -> Result<Value, String> {
    let op = match args.first().ok_or("aot_emit_op(op, pos, aux)")? {
        Value::Array(items) => items,
        _ => return Err("aot_emit_op first arg must be an op array".into()),
    };
    let pos = num(args.get(1).unwrap_or(&Value::Null));
    let aux = num(args.get(2).unwrap_or(&Value::Null));
    let Some(name) = op.first().and_then(name_of) else {
        return Ok(Value::Undefined);
    };
    let a1 = num(op.get(1).unwrap_or(&Value::Null));
    let mut out: Vec<Value> = Vec::with_capacity(16);
    match name {
        // 48 C7 C0 imm32; 50 — mov rax, sext imm32; push rax.
        "const" => {
            push_b(&mut out, &[72, 199, 192]);
            push_simm32(&mut out, a1);
            push_b(&mut out, &[80]);
        }
        // 48 8B 45 d8 / 48 8B 85 d32; 50 — load local.
        "load" => {
            let off = 8 * (a1 + 1);
            push_b(&mut out, &[72, 139]);
            if off <= 128 {
                push_b(&mut out, &[69, (256 - off) as u8]);
            } else {
                push_b(&mut out, &[133]);
                push_simm32(&mut out, -off);
            }
            push_b(&mut out, &[80]);
        }
        // 58; 48 89 45 d8 / 48 89 85 d32 — store local.
        "store" => {
            let off = 8 * (a1 + 1);
            push_b(&mut out, &[88, 72, 137]);
            if off <= 128 {
                push_b(&mut out, &[69, (256 - off) as u8]);
            } else {
                push_b(&mut out, &[133]);
                push_simm32(&mut out, -off);
            }
        }
        // 58; 48 01 45 d8 / 48 01 85 d32 — local += rhs.
        "acc_add" => {
            let aoff = 8 * (a1 + 1);
            push_b(&mut out, &[88, 72, 1]);
            if aoff <= 128 {
                push_b(&mut out, &[69, (256 - aoff) as u8]);
            } else {
                push_b(&mut out, &[133]);
                push_simm32(&mut out, -aoff);
            }
        }
        "add" => push_b(&mut out, &[89, 88, 72, 1, 200, 80]),
        "sub" => push_b(&mut out, &[89, 88, 72, 41, 200, 80]),
        "mul" => push_b(&mut out, &[89, 88, 72, 15, 175, 193, 80]),
        // pop rcx; pop rax; test rcx,rcx; jnz +2; ud2; cqo; idiv; push.
        "div" | "mod" => {
            push_b(
                &mut out,
                &[89, 88, 72, 133, 201, 117, 2, 15, 11, 72, 153, 72, 247, 249],
            );
            if name == "mod" {
                push_b(&mut out, &[72, 137, 208]);
            }
            push_b(&mut out, &[80]);
        }
        "neg" => push_b(&mut out, &[88, 72, 247, 216, 80]),
        "bit_not" => push_b(&mut out, &[88, 72, 247, 208, 80]),
        // pop rax; test rax,rax; setz al; movzx eax,al; push — 1 when 0.
        "not" => push_b(
            &mut out,
            &[88, 72, 133, 192, 15, 148, 192, 15, 182, 192, 80],
        ),
        // 58; 49 01 44 24 d8 / 49 01 84 24 d32 — globals[g] += rhs.
        "acc_add_g" => {
            let aoff = 8 * a1;
            push_b(&mut out, &[88, 73, 1]);
            if aoff + 8 <= 128 {
                push_b(&mut out, &[68, 36, aoff as u8]);
            } else {
                push_b(&mut out, &[132, 36]);
                push_simm32(&mut out, aoff);
            }
        }
        // 49 8B 44 24 d8 / 49 8B 84 24 d32; 50 — mov rax,[r12+off].
        "gload" => {
            let goff = 8 * a1;
            push_b(&mut out, &[73, 139]);
            if goff + 8 <= 128 {
                push_b(&mut out, &[68, 36, goff as u8]);
            } else {
                push_b(&mut out, &[132, 36]);
                push_simm32(&mut out, goff);
            }
            push_b(&mut out, &[80]);
        }
        // 58; 49 89 44 24 d8 / 49 89 84 24 d32 — mov [r12+off],rax.
        "gstore" => {
            let goff = 8 * a1;
            push_b(&mut out, &[88, 73, 137]);
            if goff + 8 <= 128 {
                push_b(&mut out, &[68, 36, goff as u8]);
            } else {
                push_b(&mut out, &[132, 36]);
                push_simm32(&mut out, goff);
            }
        }
        // pop rcx; pop rax; cmp rax,rcx; setCC al; movzx; push.
        "lt" | "le" | "gt" | "ge" | "eq" | "ne" => {
            let setcc = match name {
                "eq" => 148,
                "ne" => 149,
                "lt" => 156,
                "le" => 158,
                "gt" => 159,
                "ge" => 157,
                _ => 0,
            };
            push_b(
                &mut out,
                &[89, 88, 72, 57, 200, 15, setcc, 192, 15, 182, 192, 80],
            );
        }
        // E9 rel32 — rel = target - (pos + 5).
        "jmp" => {
            push_b(&mut out, &[233]);
            push_simm32(&mut out, aux - (pos + 5));
        }
        // pop rax; test rax,rax; 0F 84/85 rel32 — rel = target-(pos+10).
        "jz" | "jnz" => {
            push_b(&mut out, &[88, 72, 133, 192, 15]);
            push_b(&mut out, &[if name == "jz" { 132 } else { 133 }]);
            push_simm32(&mut out, aux - (pos + 10));
        }
        "pop" => push_b(&mut out, &[88]),
        // mov rax,[rsp]; push — dup top of stack.
        "dup" => push_b(&mut out, &[72, 139, 4, 36, 80]),
        // pop rax; pop rdx; push rax; push rdx — swap top two.
        "swap" => push_b(&mut out, &[88, 90, 80, 82]),
        "tag" => push_b(&mut out, &[88, 72, 209, 224, 80]),
        "untag" => push_b(&mut out, &[88, 72, 209, 248, 80]),
        // pop rax; test al,1; setz al; movzx; push — bit0==0 → smi.
        "is_smi" => push_b(
            &mut out,
            &[88, 168, 1, 15, 148, 192, 15, 182, 192, 80],
        ),
        // pop rax; test al,1; 0F 84/85 rel32 — rel = target-(pos+9).
        "jsmi" | "jnsmi" => {
            push_b(&mut out, &[88, 168, 1, 15]);
            push_b(&mut out, &[if name == "jsmi" { 132 } else { 133 }]);
            push_simm32(&mut out, aux - (pos + 9));
        }
        // mov rax, sext(v<<1); push — tagged small const.
        "tconst" => {
            push_b(&mut out, &[72, 199, 192]);
            push_simm32(&mut out, a1 * 2);
            push_b(&mut out, &[80]);
        }
        // movabs rax,(v<<1); push — tagged const beyond imm32 window.
        "tconst64" => {
            push_b(&mut out, &[72, 184]);
            push_u64le(&mut out, a1 * 2);
            push_b(&mut out, &[80]);
        }
        // mov rax, imm32((subtag<<3)|3); push — tagged immediate.
        "tnull" | "tundef" | "tfalse" | "ttrue" => {
            let sub = match name {
                "tundef" => 1,
                "tfalse" => 2,
                "ttrue" => 3,
                _ => 0,
            };
            push_b(&mut out, &[72, 199, 192]);
            push_simm32(&mut out, sub * 8 + 3);
            push_b(&mut out, &[80]);
        }
        // (a<<1)±(b<<1) = (a±b)<<1 — raw op IS the tagged op.
        "tadd" => push_b(&mut out, &[89, 88, 72, 1, 200, 80]),
        "tsub" => push_b(&mut out, &[89, 88, 72, 41, 200, 80]),
        "tneg" => push_b(&mut out, &[88, 72, 247, 216, 80]),
        // untag rhs then imul — (a<<1)*b = (a*b)<<1.
        "tmul" => push_b(&mut out, &[89, 72, 209, 249, 88, 72, 15, 175, 193, 80]),
        // detag both, idiv with zero-check, retag — tagged div/mod.
        "tdiv" | "tmod" => {
            push_b(
                &mut out,
                &[
                    89, 72, 209, 249, 88, 72, 209, 248, 72, 133, 201, 117, 2, 15, 11, 72, 153, 72,
                    247, 249,
                ],
            );
            if name == "tmod" {
                push_b(&mut out, &[72, 137, 208]);
            }
            push_b(&mut out, &[72, 209, 224, 80]);
        }
        // detag both, i32 and/or/xor, movsxd, retag.
        "tband" | "tbor" | "tbxor" => {
            push_b(&mut out, &[90, 88, 72, 209, 250, 72, 209, 248]);
            let op_b = match name {
                "tband" => 33,
                "tbor" => 9,
                _ => 49,
            };
            push_b(&mut out, &[op_b, 208, 72, 99, 192, 72, 209, 224, 80]);
        }
        // detag, not eax (i32), movsxd, retag.
        "tbnot" => push_b(
            &mut out,
            &[88, 72, 209, 248, 247, 208, 72, 99, 192, 72, 209, 224, 80],
        ),
        "trap" => push_b(&mut out, &[15, 11]),
        // pop rax; leave; pop r12; ret.
        "ret" => push_b(&mut out, &[88, 201, 65, 92, 195]),
        _ => return Ok(Value::Undefined),
    }
    Ok(Value::from_array(out))
}

/// array_extend(arr, items) — append all elements of `items` to `arr`,
/// returning the (possibly new) array. Bulk equivalent of per-element
/// push: one interpreted call instead of items.len() VM ops.
fn array_extend_native(args: &[Value], _env: &mut Environment) -> Result<Value, String> {
    let dst = match args.first().ok_or("array_extend(arr, items)")? {
        Value::Array(items) => items,
        _ => return Err("array_extend() first argument must be an array".into()),
    };
    let src = match args.get(1).ok_or("array_extend(arr, items)")? {
        Value::Array(items) => items,
        _ => return Err("array_extend() second argument must be an array".into()),
    };
    let mut out = Vec::with_capacity(dst.len() + src.len());
    out.extend_from_slice(dst);
    out.extend_from_slice(src);
    Ok(Value::from_array(out))
}

/// aot_hex_encode(bytes) — lowercase hex of a byte array. The Kab-side
/// aotHexEncode ran a per-byte interpreted loop (~27M iterations on the
/// self-host image); this does the whole thing in one pass.
fn aot_hex_encode_native(args: &[Value], _env: &mut Environment) -> Result<Value, String> {
    let items = match args.first().ok_or("aot_hex_encode(bytes)")? {
        Value::Array(items) => items,
        _ => return Err("aot_hex_encode expects an array".into()),
    };
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(items.len() * 2);
    for v in items.iter() {
        match v {
            Value::Number(n) => {
                let b = *n as u8;
                s.push(HEX[(b >> 4) as usize] as char);
                s.push(HEX[(b & 15) as usize] as char);
            }
            _ => return Err("aot_hex_encode expects byte values".into()),
        }
    }
    Ok(Value::String(s))
}

/// aot_hex_decode(hex) — byte array from a hex string (either case).
/// Mirrors aot_hex_encode; the interpreted nibble loop is O(n) VM ops and
/// unusable on whole-image payloads.
fn aot_hex_decode_native(args: &[Value], _env: &mut Environment) -> Result<Value, String> {
    let s = match args.first().ok_or("aot_hex_decode(hex)")? {
        Value::String(s) => s.as_bytes(),
        _ => return Err("aot_hex_decode expects a string".into()),
    };
    if s.len() % 2 != 0 {
        return Err("aot_hex_decode: odd hex length".into());
    }
    let val = |c: u8| -> Result<u8, String> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err("aot_hex_decode: bad hex digit".into()),
        }
    };
    let mut out = Vec::with_capacity(s.len() / 2);
    let mut i = 0;
    while i + 1 < s.len() {
        out.push(Value::Number(
            (val(s[i])? * 16 + val(s[i + 1])?) as i64,
        ));
        i += 2;
    }
    Ok(Value::from_array(out))
}

// ===================== PE32+ NABI exe emit (native) =====================
// aot_pe_nabi_emit(code_hex, map_len) -> exe hex string.
// Byte-level port of the proven python/kab emit: the image data page is
// VirtualAlloc'd by the entry stub (anonymous RW — a SEC_IMAGE .data
// section faults in the try/catch throw path), 8 kernel32 imports incl.
// VirtualAlloc, real argv/env block in .idata, dynamic section layout.
// Runs entirely on Vec<u8>/hex — no Value-per-byte arrays, so the full
// ~26MB self-host image emits in one pass.

fn pe_u16(b: &mut Vec<u8>, v: u16) { b.extend_from_slice(&v.to_le_bytes()); }
fn pe_u32(b: &mut Vec<u8>, v: u32) { b.extend_from_slice(&v.to_le_bytes()); }
fn pe_u64(b: &mut Vec<u8>, v: u64) { b.extend_from_slice(&v.to_le_bytes()); }
fn pe_s32(b: &mut Vec<u8>, v: i64) { b.extend_from_slice(&(v as i32).to_le_bytes()); }
fn pe_pad(b: &mut Vec<u8>, n: usize) { b.resize(n, 0); }

/// lea reg,[rip+targ] — hi=0x48/0x4c, reg field (r10 via hi=0x4c,reg=2).
fn pe_lr(b: &mut Vec<u8>, hi: u8, reg: u8, targ: i64, end: i64) {
    b.push(hi);
    b.push(0x8d);
    b.push((reg % 8) * 8 + 5);
    pe_s32(b, targ - end);
}
/// lea reg,[rip+targ] with end computed from current position in `t`
/// (t's offset 0 sits at absolute RVA `base`).
fn pe_lr_here(b: &mut Vec<u8>, base: i64, hi: u8, reg: u8, targ: i64) {
    let end = base + b.len() as i64 + 7;
    pe_lr(b, hi, reg, targ, end);
}
fn pe_iat_call(b: &mut Vec<u8>, end: i64, iat: i64) {
    b.push(0xff);
    b.push(0x15);
    pe_s32(b, iat - end);
}
fn pe_iat_call_here(b: &mut Vec<u8>, base: i64, iat: i64) {
    let end = base + b.len() as i64 + 6;
    pe_iat_call(b, end, iat);
}
fn pe_iat_jmp(b: &mut Vec<u8>, end: i64, iat: i64) {
    b.push(0xff);
    b.push(0x25);
    pe_s32(b, iat - end);
}
fn pe_iat_jmp_here(b: &mut Vec<u8>, base: i64, iat: i64) {
    let end = base + b.len() as i64 + 6;
    pe_iat_jmp(b, end, iat);
}
/// C7 44 24 disp8 imm32 — mov dword [rsp+disp],imm
fn pe_stkimm(b: &mut Vec<u8>, disp: u8, imm: i64) {
    b.extend_from_slice(&[0xc7, 0x44, 0x24, disp]);
    pe_s32(b, imm);
}

const PE_LBODY: usize = 0;
const PE_LPROBE: usize = 1;
const PE_LREAD: usize = 2;
const PE_LEPI: usize = 3;
const PE_WBODY: usize = 4;
const PE_WOK: usize = 5;
const PE_WEPI: usize = 6;

fn pe_jmp32(t: &mut Vec<u8>, fix: &mut Vec<(usize, usize)>, dst: usize) {
    fix.push((t.len(), dst));
    t.extend_from_slice(&[0xe9, 0, 0, 0, 0]);
}
fn pe_jcc8(t: &mut Vec<u8>, fix: &mut Vec<(usize, usize, u8)>, op: u8, dst: usize) {
    fix.push((t.len(), dst, op));
    t.extend_from_slice(&[op, 0]);
}

/// rep-movsb path copy: rcx:rdx (ptr,len) → pathbuf + NUL. Preserves rsi/rdi.
fn pe_path_copy(t: &mut Vec<u8>, base: i64, pathbuf: i64) {
    t.extend_from_slice(&[0x56, 0x57, 0x48, 0x89, 0xce]); // push rsi,rdi; mov rsi,rcx
    pe_lr_here(t, base, 0x48, 7, pathbuf);               // lea rdi,[rip+pathbuf]
    t.extend_from_slice(&[0x48, 0x89, 0xd1, 0xf3, 0xa4, 0xc6, 0x07, 0x00, 0x5f, 0x5e]);
}

/// CreateFileA(pathbuf, access, 0, 0, creation, 0x80, 0) → rax
fn pe_create(t: &mut Vec<u8>, base: i64, iat_createf: i64, pathbuf: i64, access: i64, creation: i64) {
    pe_lr_here(t, base, 0x48, 1, pathbuf);  // lea rcx,[rip+pathbuf]
    t.push(0xba);
    pe_s32(t, access);                        // mov edx,access
    t.extend_from_slice(&[0x45, 0x33, 0xc0, 0x45, 0x33, 0xc9]); // xor r8d,r8d; xor r9d,r9d
    pe_stkimm(t, 32, creation);
    pe_stkimm(t, 40, 128);
    pe_stkimm(t, 48, 0);
    pe_iat_call_here(t, base, iat_createf);
}

/// The 4 NABI trampolines. Returns (bytes, entry RVAs [texit,tprint,tread,twrite]).
fn pe_tramps(tramp_rva: i64, pathbuf: i64, iats: &[i64; 8]) -> (Vec<u8>, Vec<i64>) {
    let iat_exit = iats[0];
    let iat_getstd = iats[1];
    let iat_writef = iats[2];
    let iat_createf = iats[3];
    let iat_getsize = iats[4];
    let iat_readf = iats[5];
    let iat_closeh = iats[6];
    let mut t: Vec<u8> = Vec::with_capacity(512);
    let mut tr: Vec<i64> = Vec::with_capacity(4);
    let mut fix: Vec<(usize, usize)> = Vec::new();
    let mut j8: Vec<(usize, usize, u8)> = Vec::new();
    let mut lab = [0i64; 7];

    // texit: jmp [IAT ExitProcess] — rcx already holds the code
    tr.push(tramp_rva + t.len() as i64);
    pe_iat_jmp_here(&mut t, tramp_rva, iat_exit);
    // tprint(ptr,len): WriteFile(stdout,ptr,len)+WriteFile(stdout,"\n",1) → 0
    tr.push(tramp_rva + t.len() as i64);
    t.extend_from_slice(&[
        0x48, 0x83, 0xec, 0x48,       // sub rsp,0x48
        0x48, 0x89, 0x4c, 0x24, 0x30, // mov [rsp+0x30],rcx
        0x48, 0x89, 0x54, 0x24, 0x38, // mov [rsp+0x38],rdx
        0x48, 0xc7, 0xc1, 0xf5, 0xff, 0xff, 0xff, // mov ecx,-11
    ]);
    pe_iat_call_here(&mut t, tramp_rva, iat_getstd);
    t.extend_from_slice(&[
        0x48, 0x89, 0xc1,                   // mov rcx,rax (handle)
        0x48, 0x89, 0x44, 0x24, 0x40,       // mov [rsp+0x40],rax
        0x48, 0x8b, 0x54, 0x24, 0x30,       // mov rdx,[rsp+0x30] (buf)
        0x4c, 0x8b, 0x44, 0x24, 0x38,       // mov r8,[rsp+0x38]  (len)
        0x4c, 0x8d, 0x4c, 0x24, 0x28,       // lea r9,[rsp+0x28]  (&written)
    ]);
    pe_stkimm(&mut t, 32, 0);
    pe_iat_call_here(&mut t, tramp_rva, iat_writef);
    t.extend_from_slice(&[
        0x48, 0x8b, 0x4c, 0x24, 0x40,       // mov rcx,[rsp+0x40]
        0xc6, 0x44, 0x24, 0x30, 0x0a,       // mov byte[rsp+0x30],0x0a
        0x48, 0x8d, 0x54, 0x24, 0x30,       // lea rdx,[rsp+0x30]
        0x41, 0xb8, 0x01, 0x00, 0x00, 0x00, // mov r8d,1
        0x4c, 0x8d, 0x4c, 0x24, 0x28,       // lea r9,[rsp+0x28]
    ]);
    pe_stkimm(&mut t, 32, 0);
    pe_iat_call_here(&mut t, tramp_rva, iat_writef);
    t.extend_from_slice(&[0x31, 0xc0, 0x48, 0x83, 0xc4, 0x48, 0xc3]); // xor eax; add rsp,0x48; ret
    // tread(path,plen,dst,cap): -1 err | dst=0 → size | size>cap → -2
    tr.push(tramp_rva + t.len() as i64);
    pe_path_copy(&mut t, tramp_rva, pathbuf);
    t.extend_from_slice(&[0x48, 0x83, 0xec, 0x58]); // sub rsp,0x58
    t.extend_from_slice(&[
        0x4c, 0x89, 0x44, 0x24, 0x40, // mov [rsp+0x40],r8 (dst)
        0x4c, 0x89, 0x4c, 0x24, 0x48, // mov [rsp+0x48],r9 (cap)
    ]);
    pe_create(&mut t, tramp_rva, iat_createf, pathbuf, 0x80000000, 3);
    t.extend_from_slice(&[
        0x48, 0x89, 0x44, 0x24, 0x50, // mov [rsp+0x50],rax (h)
        0x48, 0x83, 0xf8, 0xff,       // cmp rax,-1
    ]);
    pe_jcc8(&mut t, &mut j8, 0x75, PE_LBODY); // jnz -> file ok
    t.extend_from_slice(&[0x48, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff]); // mov rax,-1
    pe_jmp32(&mut t, &mut fix, PE_LEPI);
    lab[PE_LBODY] = t.len() as i64;
    t.extend_from_slice(&[
        0x48, 0x8b, 0x4c, 0x24, 0x50, // mov rcx,[rsp+0x50] (h)
        0x31, 0xd2,                   // xor edx,edx
    ]);
    pe_iat_call_here(&mut t, tramp_rva, iat_getsize); // GetFileSize → rax=size
    t.extend_from_slice(&[
        0x48, 0x89, 0x44, 0x24, 0x38, // mov [rsp+0x38],rax (size)
        0x48, 0x83, 0x7c, 0x24, 0x40, 0x00, // cmp qword[rsp+0x40],0 (dst)
    ]);
    pe_jcc8(&mut t, &mut j8, 0x75, PE_LPROBE); // dst!=0 -> cap check
    // dst==0 probe: close, return size
    t.extend_from_slice(&[0x48, 0x8b, 0x4c, 0x24, 0x50]); // mov rcx,[rsp+0x50]
    pe_iat_call_here(&mut t, tramp_rva, iat_closeh);
    t.extend_from_slice(&[0x48, 0x8b, 0x44, 0x24, 0x38]); // mov rax,[rsp+0x38]
    pe_jmp32(&mut t, &mut fix, PE_LEPI);
    lab[PE_LPROBE] = t.len() as i64;
    t.extend_from_slice(&[
        0x48, 0x8b, 0x44, 0x24, 0x38, // mov rax,[rsp+0x38] (size)
        0x48, 0x3b, 0x44, 0x24, 0x48, // cmp rax,[rsp+0x48] (cap)
    ]);
    pe_jcc8(&mut t, &mut j8, 0x76, PE_LREAD); // size<=cap -> read
    // too big: close, return -2
    t.extend_from_slice(&[0x48, 0x8b, 0x4c, 0x24, 0x50]);
    pe_iat_call_here(&mut t, tramp_rva, iat_closeh);
    t.extend_from_slice(&[0x48, 0xc7, 0xc0, 0xfe, 0xff, 0xff, 0xff]); // mov rax,-2
    pe_jmp32(&mut t, &mut fix, PE_LEPI);
    lab[PE_LREAD] = t.len() as i64;
    t.extend_from_slice(&[
        0x48, 0x8b, 0x4c, 0x24, 0x50, // mov rcx,[rsp+0x50] (h)
        0x48, 0x8b, 0x54, 0x24, 0x40, // mov rdx,[rsp+0x40] (dst)
        0x4c, 0x8b, 0x44, 0x24, 0x38, // mov r8,[rsp+0x38]  (size)
        0x4c, 0x8d, 0x4c, 0x24, 0x30, // lea r9,[rsp+0x30] (&nread)
    ]);
    pe_stkimm(&mut t, 32, 0);
    pe_iat_call_here(&mut t, tramp_rva, iat_readf); // ReadFile(h,dst,size,&n,0)
    t.extend_from_slice(&[0x48, 0x8b, 0x4c, 0x24, 0x50]); // mov rcx,[rsp+0x50]
    pe_iat_call_here(&mut t, tramp_rva, iat_closeh);
    t.extend_from_slice(&[0x48, 0x8b, 0x44, 0x24, 0x30]); // mov rax,[rsp+0x30] (nread)
    lab[PE_LEPI] = t.len() as i64;
    t.extend_from_slice(&[0x48, 0x83, 0xc4, 0x58, 0xc3]); // add rsp,0x58; ret
    // twrite(path,plen,src,len): 0 ok | -1 err
    tr.push(tramp_rva + t.len() as i64);
    pe_path_copy(&mut t, tramp_rva, pathbuf);
    t.extend_from_slice(&[0x48, 0x83, 0xec, 0x58]); // sub rsp,0x58
    t.extend_from_slice(&[
        0x4c, 0x89, 0x44, 0x24, 0x40, // mov [rsp+0x40],r8 (src)
        0x4c, 0x89, 0x4c, 0x24, 0x48, // mov [rsp+0x48],r9 (len)
    ]);
    pe_create(&mut t, tramp_rva, iat_createf, pathbuf, 0x40000000, 2);
    t.extend_from_slice(&[
        0x48, 0x89, 0x44, 0x24, 0x50, // mov [rsp+0x50],rax (h)
        0x48, 0x83, 0xf8, 0xff,       // cmp rax,-1
    ]);
    pe_jcc8(&mut t, &mut j8, 0x75, PE_WBODY);
    t.extend_from_slice(&[0x48, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff]); // mov rax,-1
    pe_jmp32(&mut t, &mut fix, PE_WEPI);
    lab[PE_WBODY] = t.len() as i64;
    t.extend_from_slice(&[
        0x48, 0x8b, 0x4c, 0x24, 0x50, // mov rcx,[rsp+0x50] (h)
        0x48, 0x8b, 0x54, 0x24, 0x40, // mov rdx,[rsp+0x40] (src)
        0x4c, 0x8b, 0x44, 0x24, 0x48, // mov r8,[rsp+0x48]  (len)
        0x4c, 0x8d, 0x4c, 0x24, 0x38, // lea r9,[rsp+0x38] (&written)
    ]);
    pe_stkimm(&mut t, 32, 0);
    pe_iat_call_here(&mut t, tramp_rva, iat_writef);
    t.extend_from_slice(&[
        0x89, 0x44, 0x24, 0x38,       // mov [rsp+0x38],eax (BOOL)
        0x48, 0x8b, 0x4c, 0x24, 0x50, // mov rcx,[rsp+0x50]
    ]);
    pe_iat_call_here(&mut t, tramp_rva, iat_closeh);
    t.extend_from_slice(&[0x48, 0x83, 0x7c, 0x24, 0x38, 0x00]); // cmp qword[rsp+0x38],0
    pe_jcc8(&mut t, &mut j8, 0x75, PE_WOK);
    t.extend_from_slice(&[0x48, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff]); // mov rax,-1
    pe_jmp32(&mut t, &mut fix, PE_WEPI);
    lab[PE_WOK] = t.len() as i64;
    t.extend_from_slice(&[0x31, 0xc0]); // xor eax
    lab[PE_WEPI] = t.len() as i64;
    t.extend_from_slice(&[0x48, 0x83, 0xc4, 0x58, 0xc3]); // add rsp,0x58; ret
    // resolve fixups
    for &(pos, dst) in &fix {
        let rel = lab[dst] - (pos as i64 + 5);
        t[pos + 1..pos + 5].copy_from_slice(&(rel as i32).to_le_bytes());
    }
    for &(pos, dst, _op) in &j8 {
        let rel = lab[dst] - (pos as i64 + 2);
        t[pos + 1] = (rel & 0xff) as u8;
    }
    (t, tr)
}

fn pe_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 15) as usize] as char);
    }
    s
}

/// Emit a standalone PE32+ exe wrapping an AOT image: entry stub
/// VirtualAlloc's the image data page (map_len bytes RW), plants the 5
/// NABI tail slots (print/argv/read/write/exit trampolines), calls the
/// image entry (arg=0, rdx=data base), ExitProcess(eax). `code_hex` is
/// the image's emitted code; `map_len` the data-page size in bytes.
fn pe_nabi_emit_pe(code: &[u8], map_len: i64) -> Result<Vec<u8>, String> {
    if map_len < 40 {
        return Err("aot_pe_nabi_emit: map_len too small".into());
    }
    if code.is_empty() {
        return Err("aot_pe_nabi_emit: empty code".into());
    }

    let text_rva: i64 = 4096;
    let stub_len: i64 = 124;
    let iat_base_off: i64 = 112;
    let names_off: i64 = 184;

    // pass 1: measure trampoline length (all fields fixed-width → layout-independent)
    let mut iats_d = [0i64; 8];
    for i in 0..8 {
        iats_d[i] = 8192 + iat_base_off + 8 * i as i64;
    }
    let (t1, _tr1) = pe_tramps(text_rva + stub_len + code.len() as i64, 12288 + 64, &iats_d);
    let tramp_len = t1.len() as i64;

    let text_len = stub_len + code.len() as i64 + tramp_len;
    let text_raw = ((text_len + 511) / 512) * 512;
    let text_pages = ((text_len + 4095) / 4096) * 4096;
    let idata_rva = text_rva + text_pages;
    let data_rva = idata_rva + 4096;
    let idata_file = 512 + text_raw;
    let tramp_rva = text_rva + stub_len + code.len() as i64;
    let pathbuf = data_rva + 64;
    let saved_va = data_rva;
    let argvblk = idata_rva + 430;
    let mut iats = [0i64; 8];
    for i in 0..8 {
        iats[i] = idata_rva + iat_base_off + 8 * i as i64;
    }
    let iat_exit = iats[0];
    let iat_valloc = iats[7];
    // pass 2: real layout
    let (tramps, tr) = pe_tramps(tramp_rva, pathbuf, &iats);
    debug_assert_eq!(tramps.len() as i64, tramp_len);

    let data_len: i64 = 4096;
    let size_image = ((data_rva + data_len + 4095) / 4096) * 4096;
    let size_uninit = ((data_len + 4095) / 4096) * 4096;

    // ---- headers (512 bytes) ----
    let mut h: Vec<u8> = Vec::with_capacity(512);
    h.extend_from_slice(b"MZ");
    h.resize(60, 0);
    pe_u32(&mut h, 128);
    h.resize(128, 0);
    h.extend_from_slice(b"PE\0\0");
    pe_u16(&mut h, 0x8664);
    pe_u16(&mut h, 3);
    pe_u32(&mut h, 0);
    pe_u32(&mut h, 0);
    pe_u32(&mut h, 0);
    pe_u16(&mut h, 240);
    pe_u16(&mut h, 34);
    // optional header PE32+
    pe_u16(&mut h, 0x20b);
    pe_u16(&mut h, 0);
    pe_u32(&mut h, text_raw as u32);            // SizeOfCode
    pe_u32(&mut h, 512);                        // SizeOfInitializedData
    pe_u32(&mut h, size_uninit as u32);         // SizeOfUninitializedData
    pe_u32(&mut h, text_rva as u32);            // AddressOfEntryPoint
    pe_u32(&mut h, text_rva as u32);            // BaseOfCode
    pe_u64(&mut h, 0x140000000);                // ImageBase
    pe_u32(&mut h, 4096);                       // SectionAlignment
    pe_u32(&mut h, 512);                        // FileAlignment
    h.extend_from_slice(&[6, 0, 0, 0, 0, 0, 0, 0, 6, 0, 0, 0]); // OS/img/subsys versions
    pe_u32(&mut h, 0);                          // Win32VersionValue
    pe_u32(&mut h, size_image as u32);          // SizeOfImage
    pe_u32(&mut h, 512);                        // SizeOfHeaders
    pe_u32(&mut h, 0);                          // CheckSum
    pe_u16(&mut h, 3);                          // Subsystem = console
    pe_u16(&mut h, 0);                          // DllCharacteristics
    pe_u64(&mut h, 0x100000);                   // StackReserve
    pe_u64(&mut h, 4096);                       // StackCommit
    pe_u64(&mut h, 0x100000);                   // HeapReserve
    pe_u64(&mut h, 4096);                       // HeapCommit
    pe_u32(&mut h, 0);                          // LoaderFlags
    pe_u32(&mut h, 16);                         // NumberOfRvaAndSizes
    pe_u32(&mut h, 0);                          // export dir
    pe_u32(&mut h, 0);
    pe_u32(&mut h, idata_rva as u32);           // import dir RVA
    pe_u32(&mut h, 256);                        // import dir size
    h.resize(h.len() + 112, 0);                 // remaining 14 dirs
    // section headers
    let sect = |b: &mut Vec<u8>, name: &[u8; 8], vsize: i64, va: i64, rawsz: i64, rawptr: i64, chars: u32| {
        b.extend_from_slice(name);
        pe_u32(b, vsize as u32);
        pe_u32(b, va as u32);
        pe_u32(b, rawsz as u32);
        pe_u32(b, rawptr as u32);
        pe_u32(b, 0);
        pe_u32(b, 0);
        pe_u16(b, 0);
        pe_u16(b, 0);
        pe_u32(b, chars);
    };
    sect(&mut h, b".text\0\0\0", text_len, text_rva, text_raw, 512, 0x60000020);
    sect(&mut h, b".idata\0\0", 512, idata_rva, 512, idata_file, 0xC0000040);
    sect(&mut h, b".data\0\0\0", data_len, data_rva, 0, 0, 0xC0000040);
    pe_pad(&mut h, 512);

    // ---- stub (124 bytes) ----
    let mut s: Vec<u8> = Vec::with_capacity(stub_len as usize);
    let s_rva = text_rva;
    s.extend_from_slice(&[0x48, 0x83, 0xec, 0x28]); // sub rsp,0x28
    s.extend_from_slice(&[0x31, 0xc9]);             // xor ecx,ecx (lpAddress=NULL)
    s.push(0xba);                                   // mov edx,map_len
    pe_s32(&mut s, map_len);
    s.extend_from_slice(&[0x41, 0xb8, 0x00, 0x30, 0x00, 0x00]); // mov r8d,0x3000
    s.extend_from_slice(&[0x41, 0xb9, 0x04, 0x00, 0x00, 0x00]); // mov r9d,4
    pe_iat_call_here(&mut s, s_rva, iat_valloc);    // call [VirtualAlloc]
    // mov [rip+savedVA],rax — 48 89 05 disp32
    {
        let end = s_rva + s.len() as i64 + 7;
        s.extend_from_slice(&[0x48, 0x89, 0x05]);
        pe_s32(&mut s, saved_va - end);
    }
    s.extend_from_slice(&[0x48, 0x89, 0xc2]);       // mov rdx,rax (data base)
    let slot_off = map_len - 40;
    let slots = [tr[0], tr[3], tr[2], argvblk, tr[1]];
    for (i, &sl) in slots.iter().enumerate() {
        pe_lr_here(&mut s, s_rva, 0x4c, 2, sl);      // lea r10,[rip+slot]
        s.extend_from_slice(&[0x4c, 0x89, 0x92]);    // mov [rdx+off],r10
        pe_s32(&mut s, slot_off + 8 * i as i64);
    }
    s.extend_from_slice(&[0x31, 0xc9]);             // xor ecx,ecx (arg=0)
    s.push(0xe8);                                   // call code
    let call_end = s_rva + s.len() as i64 + 4;      // e8 counted; +4 for rel32
    pe_s32(&mut s, (text_rva + stub_len) - call_end);
    s.extend_from_slice(&[0x89, 0xc1]);             // mov ecx,eax
    pe_iat_call_here(&mut s, s_rva, iat_exit);      // call [ExitProcess]
    if s.len() as i64 != stub_len {
        return Err(format!("aot_pe_nabi_emit: stub len {} != {stub_len}", s.len()));
    }

    // ---- .idata (512 bytes) ----
    let names: [&str; 8] = [
        "ExitProcess", "GetStdHandle", "WriteFile", "CreateFileA",
        "GetFileSize", "ReadFile", "CloseHandle", "VirtualAlloc",
    ];
    let mut dll_off = names_off;
    for nm in names.iter() {
        dll_off += 2 + nm.len() as i64 + 1;
    }
    let mut ib: Vec<u8> = Vec::with_capacity(512);
    // import descriptor
    pe_u32(&mut ib, (idata_rva + 40) as u32);       // OriginalFirstThunk → ILT
    pe_u32(&mut ib, 0);
    pe_u32(&mut ib, 0);
    pe_u32(&mut ib, (idata_rva + dll_off) as u32);  // Name → dll
    pe_u32(&mut ib, iat_exit as u32);               // FirstThunk → IAT
    pe_pad(&mut ib, 40);
    // ILT + IAT: 8 hint/name RVAs + null each
    let hn_rva = idata_rva + names_off;
    let mut r = hn_rva;
    for nm in names.iter() {
        pe_u64(&mut ib, r as u64);
        r += 2 + nm.len() as i64 + 1;
    }
    pe_u64(&mut ib, 0);
    let mut r = hn_rva;
    for nm in names.iter() {
        pe_u64(&mut ib, r as u64);
        r += 2 + nm.len() as i64 + 1;
    }
    pe_u64(&mut ib, 0);
    // hint/name entries
    for nm in names.iter() {
        pe_u16(&mut ib, 0);
        ib.extend_from_slice(nm.as_bytes());
        ib.push(0);
    }
    ib.extend_from_slice(b"kernel32.dll\0");
    // argv/env block @+430: [argc][argv0][0][envp0][0] + string pool
    pe_pad(&mut ib, 430);
    let va0 = 0x140000000u64 + (idata_rva + 430) as u64 + 40;
    let va1 = va0 + 9; // "aot9iter\0" = 9 bytes
    pe_u64(&mut ib, 1);
    pe_u64(&mut ib, va0);
    pe_u64(&mut ib, 0);
    pe_u64(&mut ib, va1);
    pe_u64(&mut ib, 0);
    ib.extend_from_slice(b"aot9iter\0");
    ib.extend_from_slice(b"PATH=kab\0");
    pe_pad(&mut ib, 512);

    // ---- tail = tramps + zero pad to textRaw + idata ----
    let mut tail = tramps;
    tail.resize(tail.len() + (text_raw - text_len) as usize, 0);
    tail.extend_from_slice(&ib);

    // ---- assemble: head(512) + stub + code + tail ----
    let mut out: Vec<u8> = Vec::with_capacity(idata_file as usize + 512);
    out.extend_from_slice(&h);
    out.extend_from_slice(&s);
    out.extend_from_slice(code);
    out.extend_from_slice(&tail);
    debug_assert_eq!(out.len() as i64, idata_file + 512);
    Ok(out)
}

fn aot_pe_nabi_emit_native(args: &[Value], _env: &mut Environment) -> Result<Value, String> {
    let code_hex = match args.first().ok_or("aot_pe_nabi_emit(code_hex, map_len)")? {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            // byte array convenience — same result, slower path
            let mut s = String::with_capacity(items.len() * 2);
            const HEX: &[u8; 16] = b"0123456789abcdef";
            for v in items.iter() {
                match v {
                    Value::Number(n) => {
                        let b = (*n as u8) as usize;
                        s.push(HEX[b >> 4] as char);
                        s.push(HEX[b & 15] as char);
                    }
                    _ => return Err("aot_pe_nabi_emit bytes must be numbers".into()),
                }
            }
            s
        }
        _ => return Err("aot_pe_nabi_emit expects hex string or byte array".into()),
    };
    let map_len = num(args.get(1).ok_or("aot_pe_nabi_emit(code_hex, map_len)")?);
    let code = crate::runtime::native_exec::hex_decode(&code_hex)?;
    let pe = pe_nabi_emit_pe(&code, map_len)?;
    Ok(Value::String(pe_hex(&pe)))
}

/// aot_pe_nabi_emit_file(path, map_len) -> hex string.
/// Reads the hex image straight through the VFS inside Rust — avoids
/// materializing the file as a Value::Array (OOM at multi-MB images).
fn aot_pe_nabi_emit_file_native(args: &[Value], env: &mut Environment) -> Result<Value, String> {
    let path = match args.first().ok_or("aot_pe_nabi_emit_file(path, map_len)")? {
        Value::String(s) => s.clone(),
        _ => return Err("aot_pe_nabi_emit_file expects path string".into()),
    };
    let map_len = num(args.get(1).ok_or("aot_pe_nabi_emit_file(path, map_len)")?);
    let text = crate::runtime::os::os_handle(env)?.read(&path)?;
    let code = crate::runtime::native_exec::hex_decode(text.trim())?;
    let pe = pe_nabi_emit_pe(&code, map_len)?;
    Ok(Value::String(pe_hex(&pe)))
}

pub fn register_aot(env: &mut Environment) {
    env.set(
        "aot_emit_op".to_string(),
        Value::NativeFunction(aot_emit_op_native),
    );
    env.set(
        "array_extend".to_string(),
        Value::NativeFunction(array_extend_native),
    );
    env.set(
        "aot_hex_encode".to_string(),
        Value::NativeFunction(aot_hex_encode_native),
    );
    env.set(
        "aot_hex_decode".to_string(),
        Value::NativeFunction(aot_hex_decode_native),
    );
    env.set(
        "aot_pe_nabi_emit".to_string(),
        Value::NativeFunction(aot_pe_nabi_emit_native),
    );
    env.set(
        "aot_pe_nabi_emit_file".to_string(),
        Value::NativeFunction(aot_pe_nabi_emit_file_native),
    );
}
