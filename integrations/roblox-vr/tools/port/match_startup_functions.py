import sys, pathlib, importlib.util, json, re, collections
spec=importlib.util.spec_from_file_location("t", sys.argv[1]); t=importlib.util.module_from_spec(spec); sys.modules["t"]=t; spec.loader.exec_module(t)
import capstone
md=capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
def norm(code):
    out=[]
    for _,_,m,o in md.disasm_lite(code,0):
        if m=="int3": break
        o=re.sub(r"\[rip [+-] 0x[0-9a-f]+\]","[rip]",o)
        o=re.sub(r"0x[0-9a-f]{5,}","X",o)
        out.append(m+" "+o)
    return out
ref=json.load(open(sys.argv[4]))
p=ref["profile"]; a=ref["derivation_anchors"]
want={}
for b in p["bridge_entries"]: want["bridge:"+b["label"]]=int(b["rva"],16)
for k in ("arena_initializer","allocator_thread_initializer"): want[k]=int(p["data_seeds"][k],16)
want["registry_initializer"]=int(p["native_pre_jni_bootstrap"]["registry_initializer"],16)
for k in ("allocator_object_initializer_rva","empty_string_initializer_rva","jni_singleton_initializer_rva"): want[k]=int(a[k],16)
for k,v in a["constructor_rvas"].items(): want["ctor"+k]=int(v,16)
with t.ElfImage(pathlib.Path(sys.argv[2])) as R, t.ElfImage(pathlib.Path(sys.argv[3])) as C:
    rt=t.FunctionTable(R); ct=t.FunctionTable(C)
    def body(im,s,e): return im.bytes_at(im.rva_to_offset(s,e-s), e-s, "f")
    R_={}
    for k,v in want.items():
        s,e=rt.bounds(v); R_[k]=(v-s, e-s, norm(body(R,s,e)[v-s:][:1200]))
    text=C.text_section(); base=text.address
    starts=[]
    hdr=C.sections[".eh_frame_hdr"]
    import struct
    b=C.section_bytes(hdr); n=struct.unpack_from("<I",b,8)[0]
    starts=[hdr.address+struct.unpack_from("<i",b,12+8*i)[0] for i in range(n)]
    sizes={k:len(body_) for k,(_,_,body_) in R_.items()}
    best={k:[] for k in want}
    lens={k:v[1] for k,v in R_.items()}
    for i,s in enumerate(starts):
        e=starts[i+1] if i+1<len(starts) else base+text.size
        sz=e-s
        cands=[k for k in want if abs(sz-lens[k])<=max(16,lens[k]*0.08)]
        if not cands or s<base or e>base+text.size: continue
        seq=norm(body(C,s,e)[:1200])
        for k in cands:
            r=R_[k][2]
            # cheap prefilter on mnemonic multiset
            x=collections.Counter(q.split()[0] for q in r); y=collections.Counter(q.split()[0] for q in seq)
            if sum((x&y).values()) < 0.7*max(len(r),len(seq)): continue
            import difflib
            sc=difflib.SequenceMatcher(None,r,seq,autojunk=False).ratio()
            if sc>0.6: best[k].append((sc,s))
    for k,v in best.items():
        v.sort(reverse=True)
        print(f"{k:34s} ref={want[k]:#x} off={R_[k][0]} size={lens[k]:5d} ->", [(round(sc,3),hex(s)) for sc,s in v[:3]])
