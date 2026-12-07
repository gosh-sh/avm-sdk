"""Public-data BLAKE3, based on the pinned SDK factory-child-provenance example.
Multi-chunk outputs are cross-checked against actual AVM WASM code hashes.
"""
IV=[0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19]
P=[2,6,3,10,7,0,4,13,1,11,12,5,9,14,15,8]
def r(x,n):return ((x>>n)|(x<<(32-n)))&0xffffffff
def compress(cv,m,length,flags,counter=0):
 v=cv[:]+IV[:4]+[counter&0xffffffff,counter>>32,length,flags]
 def g(a,b,c,d,x,y):
  v[a]=(v[a]+v[b]+x)&0xffffffff;v[d]=r(v[d]^v[a],16)
  v[c]=(v[c]+v[d])&0xffffffff;v[b]=r(v[b]^v[c],12)
  v[a]=(v[a]+v[b]+y)&0xffffffff;v[d]=r(v[d]^v[a],8)
  v[c]=(v[c]+v[d])&0xffffffff;v[b]=r(v[b]^v[c],7)
 for _ in range(7):
  g(0,4,8,12,m[0],m[1]);g(1,5,9,13,m[2],m[3]);g(2,6,10,14,m[4],m[5]);g(3,7,11,15,m[6],m[7])
  g(0,5,10,15,m[8],m[9]);g(1,6,11,12,m[10],m[11]);g(2,7,8,13,m[12],m[13]);g(3,4,9,14,m[14],m[15])
  m=[m[i] for i in P]
 return [v[i]^v[i+8] for i in range(8)]+[v[i+8]^cv[i] for i in range(8)]
def chunk_output(data,counter):
 n=max(1,(len(data)+63)//64);cv=IV[:]
 for i in range(n):
  block=data[i*64:(i+1)*64];padded=block.ljust(64,b'\0')
  m=[int.from_bytes(padded[j:j+4],'little') for j in range(0,64,4)]
  flags=(1 if i==0 else 0)|(2 if i==n-1 else 0)
  if i==n-1:return cv,m,len(block),flags,counter
  cv=compress(cv,m,len(block),flags,counter)[:8]
def chaining(output):
 cv,m,length,flags,counter=output
 return compress(cv,m,length,flags,counter)[:8]
def parent(left,right):return IV[:],left+right,64,4,0
def blake3(data):
 count=max(1,(len(data)+1023)//1024);stack=[]
 for i in range(count-1):
  cv=chaining(chunk_output(data[i*1024:(i+1)*1024],i));total=i+1
  while total%2==0:cv=chaining(parent(stack.pop(),cv));total//=2
  stack.append(cv)
 output=chunk_output(data[(count-1)*1024:],count-1)
 while stack:output=parent(stack.pop(),chaining(output))
 cv,m,length,flags,_=output;out=compress(cv,m,length,flags|8,0)
 return b''.join(x.to_bytes(4,'little') for x in out[:8])
def method(name):return int.from_bytes(blake3(name.encode())[:8],'little')
if __name__=='__main__':
 assert blake3(b'').hex()=='af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262'
 assert blake3(b'abc').hex()=='6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85'
 assert method('wallet.send')==0x4378f9971132d918
 for n in ['wallet.gateway.initialize','wallet.gateway.deploy_child']:print(n,hex(method(n)))
