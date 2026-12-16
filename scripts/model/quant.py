import struct,hashlib,sys
from pathlib import Path
src=Path(sys.argv[1]).read_bytes()
assert hashlib.sha256(src).hexdigest()=='4ec36f318e282993b5d8373b5f25e6ecc19bb6a925ad32f5a83c88526b1e4626'
n=struct.unpack_from('<I',src,12)[0]
base=16+48*n
ops=list(struct.iter_unpack('<12I',src[16:base]))
raw=src[base:]
out=bytearray()
prev=0
edits=[]
for v in sorted((v for v in ops if v[0]==14 and v[6:8]==(256,768)),key=lambda v:v[4]):
 _,_,_,_,b,c,k,j,*_=v
 out+=raw[prev*4:b*4]
 mat=memoryview(raw)[b*4:(b+j*k)*4].cast('f')
 scales=[];packed=bytearray()
 for offset in range(0,j,64):
  cols=[mat[(offset+i)//32*32*k+i%32:][:k*32:32] for i in range(64)]
  scale=[max(map(abs,col))/127 or 1.0 for col in cols]
  scales.extend(scale)
  q=[bytes(round(a/s)&255 for a in col) for col,s in zip(cols,scale)]
  for t in range(0,k,4):
   for col in q:packed.extend(col[t:t+4])
 out.extend(struct.pack('<768f',*scales));out.extend(packed)
 prev=b+j*k
 edits.append((prev,prev-len(out)//4))
assert len(edits)==10
out.extend(raw[prev*4:])
code=bytearray(src[:16])
for v in ops:
 v=list(v)
 for i in {1:[3],2:[3],14:[4,5],15:[4,5],16:[4,5,6,7,8],17:[4,5]}.get(v[0],[]):
  v[i]-=max([0]+[diff for end,diff in edits if end<=v[i]])
 if v[0]==14 and v[6:8]==[256,768]:v[0]=19
 code+=struct.pack('<12I',*v)
Path('src/b4/focused.bin').write_bytes(code+out)
print(len(src),len(code+out))
