"""One-time conversion of the pinned reference graph, never run by Cargo."""
from pathlib import Path
import hashlib
import numpy as np
import onnx
import onnxruntime as ort
from onnx import numpy_helper as nh, helper

import sys
root=Path.cwd()
path=Path(sys.argv[1])
assert hashlib.sha256(path.read_bytes()).hexdigest()=='0b399f8a58dc4d70d8cd97541f5c39869406145193b957d00a03b66070944928'
model=onnx.load(path)
nodes=model.graph.node
init={w.name:nh.to_array(w) for w in model.graph.initializer}
names=[s for n in nodes for s in n.output if s]
for name in names:
 if name not in ['spec_e','state_out']:
  model.graph.output.append(onnx.ValueInfoProto(name=name))
opts=ort.SessionOptions()
opts.intra_op_num_threads=1
opts.graph_optimization_level=ort.GraphOptimizationLevel.ORT_DISABLE_ALL
sess=ort.InferenceSession(model.SerializeToString(),opts)
meta=sess.get_modelmeta().custom_metadata_map
st=np.zeros(56436,'f')
for key,start in [('erb',0),('spec',481)]:
 a=np.fromstring(meta[key+'_norm_init'],sep=',')
 st[start:start+len(a)]=a
inputs={'spec':np.ones((1,1,481,2),'f'),'state_in':st}
vals=init|inputs|dict(zip(names,sess.run(names,inputs)))
def attr(n):return {a.name:helper.get_attribute_value(a) for a in n.attribute}

# Specialize shape operations into index maps. Only materialize non-contiguous
# operands, and only emit paths needed for recurrent state and the mask.
import struct
out=root/'src/b4'
weights=[]
ops=[]
offset=0
idx={}
def alloc(shape):
 global offset
 size=int(np.prod(shape))
 r=np.arange(offset,offset+size,dtype='u4').reshape(shape)
 offset+=size
 return r
def weight(v):
 start=len(weights)
 weights.extend(np.asarray(v,'f').ravel())
 return start
def emit(code,*args):
 assert len(args)<=11
 ops.append(struct.pack('<12I',code,*args,*([0]*(11-len(args)))))
def contiguous(a):
 flat=a.ravel()
 if np.all(np.diff(flat)==1):return int(flat[0])
 b=alloc(a.shape)
 emit(1,b.flat[0],a.size,weight(flat.view('f')))
 return int(b.flat[0])
def matrix(w):
 # K x N, pack columns in groups of 32 for four YMM accumulators.
 k,n=w.shape
 if n%32==0:w=w.reshape(k,-1,32).transpose(1,0,2)
 return weight(w)
weight(st)
for name,x in inputs.items():idx[name]=alloc(x.shape)
for i,n in enumerate(nodes):
 if 950<=i<=990 and i!=988 or i==992:continue
 op=n.op_type
 ins=n.input
 key=n.output[0]
 shape=vals[key].shape
 size=vals[key].size
 at=attr(n)
 if op in ('Shape','Constant','ConstantOfShape') or not any(j in idx for j in ins):continue
 x=idx[ins[0]] if ins[0] in idx else None
 if op in ['Squeeze','Unsqueeze','Reshape','Flatten']:idx[key]=x.reshape(shape);continue
 if op=='Transpose':idx[key]=x.transpose(at['perm']);continue
 if op=='Slice':
  sl=[slice(None)]*x.ndim
  steps=vals[ins[4]] if len(ins)>4 else np.ones_like(vals[ins[1]])
  for a,b,axis,step in zip(*(vals[j] for j in ins[1:4]),steps):sl[axis]=slice(a,b,step)
  idx[key]=x[tuple(sl)];continue
 if op=='Gather':idx[key]=np.take(x,vals[ins[1]],axis=at['axis']);continue
 if op=='Concat':idx[key]=np.concatenate([idx[j] for j in ins],axis=at['axis']);continue
 if op=='Pad':idx[key]=np.pad(x,[(0,0)]*3+[(0,1)],mode='reflect');continue
 if op=='Split':
  axis=at['axis']
  idx.update(zip(n.output,np.split(x,np.cumsum(vals[ins[1]])[:-1],axis)))
  continue
 # Static operands of elementwise ops are copied once on initialization.
 if op in ['Add','Sub','Mul','Div']:
  for j in ins:
   if j not in idx:
    idx[j]=alloc(vals[j].shape)
    emit(2,idx[j].flat[0],idx[j].size,weight(vals[j]))
  x=idx[ins[0]]
  if x.size<size:
   assert op=='Add'
   x,y=idx[ins[1]],x
  else:y=idx[ins[1]]
  if y.size not in (1,size) and y.shape[-1]==1:y=np.broadcast_to(y,shape)
  b=contiguous(y)
 a=contiguous(x)
 idx[key]=alloc(shape)
 dest=idx[key].flat[0]
 if op in ['Add','Sub','Mul','Div']:emit(3+['Add','Sub','Mul','Div'].index(op),dest,size,a,b,y.size)
 elif op in ['Pow','Sqrt','Log','Relu','Sigmoid','Tanh','ReduceSum']:
  if op=='Pow':assert vals[ins[1]]==2
  emit(7+['Pow','Sqrt','Log','Relu','Sigmoid','Tanh','ReduceSum'].index(op),dest,size,a)
 elif op in ['Gemm','MatMul']:
  mat=vals[ins[1]]
  if op=='Gemm':
   assert at['transB']==1
   mat=mat.T
  bias=vals[ins[2]] if len(ins)>2 else np.zeros(mat.shape[1])
  emit(14,dest,size,a,matrix(mat),weight(bias),*mat.shape)
 elif op=='LayerNormalization':
  emit(15,dest,size,a,weight(vals[ins[1]]),weight(vals[ins[2]]))
 elif op=='GRU':
  assert at['linear_before_reset']==1 and not vals[ins[-1]].any()
  emit(16,dest,size,a,*[matrix(vals[j][d].T) for d in range(2) for j in ins[1:3]],weight(vals[ins[3]]))
 elif op=='Conv':
  w=vals[ins[1]]
  assert x.shape[0]==shape[0]==shape[2]==1 and at['dilations']==[1,1]
  bias=vals[ins[2]] if len(ins)>2 else np.zeros(w.shape[0])
  emit(17,dest,size,a,weight(w),weight(bias),x.shape[3],shape[3],w.shape[1]*w.shape[2],w.shape[3],at['strides'][1],at['group'])
 else:raise ValueError((i,op))
last=[contiguous(idx[j]) for j in ('state_out','/model/mask/Unsqueeze_output_0')]
with (out/'focused.bin').open('wb') as f:
 f.write(struct.pack('<4I',offset,*last,len(ops)))
 f.write(b''.join(ops))
 f.write(np.asarray(weights,'<f').tobytes())
print(offset,last,len(ops),len(weights))
