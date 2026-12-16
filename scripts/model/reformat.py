import struct,bisect
import sys,hashlib
from pathlib import Path
data=Path(sys.argv[1]).read_bytes()
if hashlib.sha256(data).hexdigest()!="191dafcd95121e40d377cfb49484b29e59fb990ad66e0d17227d803b29b85030":
 raise SystemExit("Unexpected model")
size,st,mask,num=struct.unpack_from("<4I",data)
ops=list(struct.iter_unpack("<12I",data[16:16+num*48]))
w=memoryview(data)[16+num*48:].cast("I")
starts={v[4] for v in ops if v[0]==14 and v[7]%32==0}
for v in ops:
 if v[0]==16:starts.update(v[i] for i in (4,5,6,7))
starts=sorted(starts)
arr=bytearray()
prev=0
offsets=[0]
for index in starts:
 arr.extend(w[prev:index].tobytes())
 pos=4+num*12+len(arr)//4
 arr.extend(bytes(4*((-pos)%16)))
 offsets.append(len(arr)//4-index)
 prev=index
arr.extend(w[prev:].tobytes())
ops2=[]
for v in ops:
 v=list(v)
 for i in {1:[3],2:[3],14:[4,5],15:[4,5],16:[4,5,6,7,8],17:[4,5]}.get(v[0],[]):
  v[i]+=offsets[bisect.bisect_right(starts,v[i])]
 ops2.append(v)
open(sys.argv[2],'xb').write(struct.pack('<4I',size,st,mask,num)+b''.join(struct.pack('<12I',*v) for v in ops2)+arr)
print(len(arr)-4*len(w))
