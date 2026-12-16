import struct,bisect
from pathlib import Path
src=Path("src/b4/focused.bin").read_bytes()
import hashlib
assert hashlib.sha256(src).hexdigest()=="63fb6c006d8c4a350368d69328017c72a2ca8c45fcc3833d3132fb63841a0f97"
size,st,mask,n=struct.unpack_from('<4I',src)
ops=[list(v) for v in struct.iter_unpack('<12I',src[16:16+48*n])]
w=bytearray(src[16+48*n:])
p=memoryview(w).cast('I')
starts=[v[1] for v in ops]
ends=[v[1]+v[2] for v in ops]
joined=set();last=list(range(n));deps=[]
for i,(op,d,num,a,b,c,h,j,k,l,s,g) in enumerate(ops):
 def track(u,length=1):
  ix=bisect.bisect_right(starts,u)-1
  if ix<0:
   assert u+length<=57398
   return
  assert ix<i
  if u+length>ends[ix]:
   joined.add(ix+1)
   track(ends[ix],u+length-ends[ix])
  last[ix]=max(last[ix],i)
  dep.add(ix)
 dep=set()
 if op==2:last[i]=n
 elif op==1:
  for val in p[a:a+num]:track(val)
 elif op in (14,19):track(a,num//j*h)
 elif op==16:track(a,num//2)
 elif op==17:track(a,h*k*g)
 elif op==13:track(a,num*2)
 else:
  track(a,num)
  if op in (3,4,5,6):track(b,c)
 if d in (st,mask):last[i]=n
 deps.append(dep)
live=[];new=[None]*n;extent=0
const=57398
for i,v in enumerate(ops):
 if v[0]==2:
  assert i not in joined and i+1 not in joined
  new[i]=const;const+=v[2]
for i,(op,d,num,*_) in enumerate(ops):
 if op==2 or i in joined:continue
 j=i+1
 while j in joined:j+=1
 num=ends[j-1]-d
 live=[z for z in live if z[2]>=i]
 pos=max([const]+[new[t]+ops[t][2] for z in deps[i:j] for t in z if t<i])
 for start,end,deadline in sorted(live):
  if pos+num<=start:break
  pos=max(pos,end)
 live.append((pos,pos+num,max(last[i:j])))
 for t in range(i,j):new[t]=pos+starts[t]-d
 extent=max(extent,pos+num)
print(size,extent)
def shift(v):
 i=bisect.bisect_right(starts,v)-1
 return v if i<0 else v+new[i]-starts[i]
original=memoryview(src)[16+n*48:].cast("I")
for i,v in enumerate(ops):
 op,d,num,a,b,c,*_=v
 v[1]=new[i]
 if op==1:
  for t in range(a,a+num):
   p[t]=shift(original[t])
   assert p[t]<v[1]
 elif op!=2:
  v[3]=shift(a)
  if op in (3,4,5,6):v[4]=shift(b)
Path("src/b4/focused.bin").write_bytes(struct.pack("<4I",extent,shift(st),shift(mask),n)+b"".join(struct.pack("<12I",*v) for v in ops)+w)
