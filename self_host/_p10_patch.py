"""Binary patches: aotbuild_alloc.exe -> aotbuild_p10.exe (working self-build exe).

The image was built before several bugs were found; rebuilding costs ~15h,
so the fixes are applied in-place. code_off = file_off - 0x200 (.text rva 0x1000).

Patches:
 1. VirtualAlloc size  @file 0x206      : 0x20022c8 -> 0x80010000 (~2GB)
 2. bump lea disp      @file 0x2dd      : 0x22a0    -> 0x2002400 (above NABI slots)
 3. limit lea disp     @file 0x2ef      : 0x20022a0 -> 0x7FFFF000 (~2GB-4K; disp32
    is sign-extended, so 0x7fffffff is the hard max)
 4. stkimm lpOverlapped@6 tramp sites   : c7 44 24 20 00*4 -> 48 83 64 24 20 00 90 90
    (WriteFile's 5th stack arg must be a zeroed qword, not imm32-stored)
 5. four array_extend callv sites in aotExeEmitPeNabi -> call aotSeqCat
    (in-image concat wrapper; heap-tagged args only). Keep the trailing
    `50 push rax` at each merge — overwriting it was the p5 stale-stack bug.
    sites (code_off): 0x1ad8d0 0x1ae73f 0x1af5a5 0x1b040e  (alloc-exe = base+0x31)
    aotSeqCat code_off: 0x78adb8 (= 0x78ad87 + 0x31)
 6. aot_emit_op callv dispatch in aotFnEmitOps @code_off 0x45db12:
    host-only Rust native — always return tagged undefined (11) so the
    emit loop takes its interpreted fallback (byte-exact same output).
    Also make the callee tag-check at 0x45db0e unconditional (callee may
    arrive untagged) and jump the stub to the `50 push rax` merge @0x45db58.
"""
import sys
d=bytearray(open('aotbuild_alloc.exe','rb').read())
assert d[0x206]==0xba
d[0x207:0x20b]=(0x80010000).to_bytes(4,'little')          # 1
assert d[0x2d9:0x2dd]==bytes.fromhex('498d8424')
d[0x2dd:0x2e1]=(0x2002400).to_bytes(4,'little')           # 2
assert d[0x2eb:0x2ef]==bytes.fromhex('498d8424')
d[0x2ef:0x2f3]=(0x7FFFF000).to_bytes(4,'little')          # 3
pat=b'\xc7\x44\x24\x20\x00\x00\x00\x00'
i=cnt=0                                                  # 4
while True:
    j=d.find(pat,i)
    if j<0: break
    d[j:j+8]=b'\x48\x83\x64\x24\x20\x00\x90\x90'; cnt+=1; i=j+1
assert cnt==6
SH=0x31                                                  # 5
aotseq=0x78ad87+SH
for site in [0x1ad89f+SH,0x1ae70e+SH,0x1af574+SH,0x1b03dd+SH]:
    merge=site+72; fo=site+0x200
    assert d[fo]==0x0f and d[fo+1]==0x0b,(hex(site))
    p=b'\x48\x89\xd1\x4c\x89\xc2'                        # rcx=arg0cell rdx=a1 r8=a2
    p+=b'\xe8'+(aotseq-(site+len(p)+5)).to_bytes(4,'little',signed=True)
    p+=b'\xe9'+(merge-(site+len(p)+5)).to_bytes(4,'little',signed=True)
    p+=b'\x90'*(merge-site-len(p))
    assert len(p)==merge-site
    d[fo:fo+len(p)]=p
fo=0x45db0e+0x200                                        # 6
assert d[fo]==0x75 and d[fo+1]==0x02
d[fo]=0xeb
st=0x45db12+0x200; merge=0x45db58+0x200
p=b'\x48\xc7\xc0\x0b\x00\x00\x00'                        # mov rax,11
p+=b'\xe9'+(merge-(st+len(p)+5)).to_bytes(4,'little',signed=True)
p+=b'\x90'*(merge-st-len(p))
assert len(p)==merge-st==0x46
d[st:st+len(p)]=p
out=sys.argv[1] if len(sys.argv)>1 else 'aotbuild_p10.exe'
open(out,'wb').write(d)
print('wrote',out)
