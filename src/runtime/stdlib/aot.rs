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
}
