#!/usr/bin/env python3
"""Run the existing application journeys through SDK 0.6.7 wallets and children.
Only the local stand. Every effect comes from the actual deployment WASM.
No stand state/identity seed is exported. Old accounting oracles are retained.
"""
import argparse,importlib.util,inspect,json,os,subprocess,re,tempfile,secrets,hashlib,sys
from pathlib import Path
from public_hash import blake3
HEADER=6192
def le(x,n):return int(x).to_bytes(n,'little')
def ab(a):return bytes.fromhex(a.replace(':',''))
def cfg(bindings=()):return b'WCFG067\0'+le(len(bindings),4)+b''.join(bytes.fromhex(k)+ab(a) for k,a in bindings)
def child(parent,meta,salt,init,descriptor):
 salt=salt.encode();owner=ab(parent)[32:];ih=blake3(init)
 aid=blake3(b'AVM_ACCOUNT_ID'+le(0,2)+bytes.fromhex(meta['package_id'])+owner+le(len(salt),2)+salt+ih)
 address=parent.split(':')[0]+':'+aid.hex()
 body=bytearray(288);body[:4]=b'ACDP';body[8:40]=bytes.fromhex(meta['selected_code_id'])
 body[40:72]=bytes.fromhex(meta['package_id']);body[72:104]=bytes.fromhex(meta['code_hash'])
 body[104:136]=blake3(descriptor);body[136:168]=owner;body[168:200]=ih
 body[266:268]=le(len(salt),2);body[268:272]=le(len(init),4)
 return address,bytes(body)+salt+init
def run(sdk,root,main,output,proof_mode=False,scenario=None,council_stress=False):
 cache=Path('/root/h2so4-sdk067-build-20261130/sdk')
 if cache.exists():
  for rel in ('bin/avm-local-stand','profiles/wasmtime-release-profile.v1'):
   assert hashlib.sha256((sdk/rel).read_bytes()).digest()==hashlib.sha256((cache/rel).read_bytes()).digest()
  sdk=cache
 spec=importlib.util.spec_from_file_location('original_journey',root/'scripts/e2e.py');m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)
 Base=m.Stand
 stress_members=[hashlib.sha256(f'maximum-council-member-{i}'.encode()).hexdigest() for i in range(3)]
 stress_vendors=[hashlib.sha256(f'maximum-council-vendor-{i}'.encode()).hexdigest() for i in range(7)]
 if council_stress:
  assert main=='council' and scenario=='capacity_e2e'
  original_configuration=m.configuration;original_proposal=m.proposal;proposal_number=[0]
  def maximum_configuration(keys,*args,**kwargs):return original_configuration([*keys,*stress_members],*args,**kwargs)
  def maximum_proposal(vendor,*args,**kwargs):
   n=proposal_number[0];proposal_number[0]+=1
   return original_proposal(vendor if n==0 or n>7 else stress_vendors[n-1],*args,**kwargs)
  m.configuration=maximum_configuration;m.proposal=maximum_proposal
 instances=[]
 proof_home=None;proof_key=None;proof_pub=None;other_key=None;other_pub=None
 if proof_mode:
  assert main=='escrow','identity delegation stress journey currently uses Bounty'
  proof_home=tempfile.TemporaryDirectory(prefix='avm-private-proof-')
  def keypair(name):
   path=Path(proof_home.name)/name;path.write_bytes(bytes.fromhex('302e020100300506032b657004220420')+secrets.token_bytes(32));path.chmod(0o600)
   public=subprocess.check_output(['openssl','pkey','-inform','DER','-in',str(path),'-pubout','-outform','DER'])
   assert public[:12]==bytes.fromhex('302a300506032b6570032100')
   return path,public[12:]
  proof_key,proof_pub=keypair('worker.der');other_key,other_pub=keypair('nonmember.der')
  original_config=m.config
  m.config=lambda owner,worker,refund,pay:original_config(owner,proof_pub.hex(),refund,pay)
 class Routed(Base):
  def __init__(self,*args):
   super().__init__(*args);self.identities={};self.wallets={};self.apps={};self.templates={};self.peaks={};self.seq=0;self.artifact_hashes={}
   self.work=self.state.parent;self.trace=self.work/'execution.tsv';self.memory=self.work/'memory.json'
   self.raw_log=[]
   instances.append(self)
  def raw(self,action,**options):
   self.trace.unlink(missing_ok=True);self.memory.unlink(missing_ok=True)
   argv=[self.binary,action,'--state',str(self.state),'--wasmtime-profile',self.profile]
   for k,v in options.items():argv+=['--'+k.replace('_','-')]+([] if v is True else [str(v)])
   env=os.environ|{'AVM_COMBINED_EXECUTION_PATH':str(self.trace),'AVM_MEMORY_REPORT':str(self.memory)}
   p=subprocess.run(argv,capture_output=True,text=True,env=env)
   try:r=json.loads(p.stdout)
   except ValueError:raise RuntimeError((action,p.stdout,p.stderr))
   self.last_trace=[]
   self.last_memory=[]
   if self.trace.exists():
    self.last_trace=[dict(x.split('=',1) for x in line.split('\t')) for line in self.trace.read_text().splitlines()]
   if self.memory.exists():
    measured=json.loads(self.memory.read_text());assert measured['complete'],measured
    self.last_memory=measured['runs']
    for row in measured['runs']:self.peaks[row['code_hash']]=max(self.peaks.get(row['code_hash'],0),row['peak_bytes'])
   if hasattr(self,'events_seen'):
    for event in r.get('events',[]):
     for name in getattr(m,'EVENTS',[]):
      if name.encode() in bytes.fromhex(event):self.events_seen.add(name)
   trace_summary=[]
   for row in self.last_trace:
    out=bytes.fromhex(row.get('output',''));inp=bytes.fromhex(row.get('input',''))
    trace_summary.append({'entrypoint':row.get('entrypoint'),'destination_hex':inp[156:220].hex(),'contract_status':int.from_bytes(out[4:8],'little') if out[:4]==b'ACMO' else None,'fuel_used':row.get('fuel_used'),'vm_status':row.get('status_code')})
   self.raw_log.append({'operation':action,'options':{k:str(v) for k,v in options.items()},'exit_code':p.returncode,'result':r,'guest_trace':trace_summary,'memory_runs':self.last_memory})
   return r
  def stamps(self):
   return dict(block_time=self.time,created_at=self.time,expire_at=self.time+3600,fuel_fee_shells=100000)
  def account_state(self,address):
   return bytes.fromhex(self.command('inspect',account=address)['raw_state'])
  def command(self,action,**options):
   r=self.raw(action,**options)
   if action=='init':self.identities=r['identities']
   if action=='inspect' and options.get('account') in self.apps and 'raw_state' in r:
    data=bytes.fromhex(r['raw_state']);assert data[:8]==b'WGST067\0';r=dict(r,raw_state=data[HEADER:].hex())
   self.log=self.raw_log
   return r
  def template(self,name):
   if name in self.templates:return self.templates[name]
   a=root/'contracts'/name/'target/avm'
   self.artifact_hashes[name]={p:hashlib.sha256((a/p).read_bytes()).hexdigest() for p in ('contract.wasm','contract.acab','contract.descriptor')}
   assert b'wallet.gateway.initialize' in (a/'contract.acab').read_bytes(),(name,'gateway ABI missing')
   args=dict(wasm=a/'contract.wasm',acab=a/'contract.acab',descriptor=a/'contract.descriptor',salt_hex=('publish-'+name).encode().hex(),owner_id=self.identities['developer'],init_json=json.dumps('0x'+cfg().hex()),**self.stamps())
   q=self.raw('deploy',quote_address=True,**args);assert q.get('quoted'),q
   self.raw('fund-user',address=q['address'],shells=1000000000)
   r=self.raw('deploy',**args);assert r.get('status')=='ok',r
   meta={k:q[k] for k in ('package_id','selected_code_id')}
   assert len(self.last_memory)==1,self.last_memory
   meta['code_hash']=self.last_memory[0]['code_hash']
   assert blake3((a/'contract.wasm').read_bytes()).hex()==meta['code_hash'],'public-data BLAKE3 differs from AVM code hash'
   self.templates[name]=meta
   if name==main:self.factory=q['address']
   return meta
  def routes(self):
   if self.wallets:return
   meta=self.template(main)
   for role,key in self.identities.items():
    if role not in ('developer','package_owner','user'):continue
    identity=role.replace('_','-')
    options=dict(package_id=meta['package_id'],selected_code_id=meta['selected_code_id'],salt_hex=('wallet-'+identity).encode().hex(),owner_id=key,init_json=json.dumps('0x'+cfg().hex()),**self.stamps())
    q=self.raw('deploy',quote_address=True,**options);assert q.get('quoted'),q
    self.raw('fund-user',address=q['address'],shells=2000000000,extra_currencies='0:1000000000,1:1000000000,7:1000000000,9:1000000000')
    r=self.raw('deploy',**options);assert r.get('status')=='ok',r
    self.wallets[identity]=q['address']
  def direct(self,address,method,args,identity):
   value=args if isinstance(args,int) else ('0x'+args.hex() if args or method=='wallet.gateway.initialize' else None)
   return self.raw('call',address=address,method=method,identity=identity,args_json=json.dumps(value),**self.stamps())
  def deploy(self,contract,salt,init=None):
   self.routes();meta=self.template(contract);data=b'' if init is None else init
   default=inspect.signature(Base.call).parameters['identity'].default
   owner_role='developer' # The original receiver fixtures record the deployer.
   if contract==main and data:
    offset=24 if main=='council' else 30 if main=='treasury' else 0
    pk=data[offset:offset+32].hex()
    owner_role=next(k.replace('_','-') for k,v in self.identities.items() if v==pk)
   order=[owner_role]+[k for k in self.wallets if k!=owner_role]
   bindings=[(self.identities[k.replace('-','_')],self.wallets[k]) for k in order]
   if council_stress and contract==main:
    for i,k in enumerate([*stress_members,*stress_vendors]):
     bindings.append((k,hashlib.sha256(f'maximum-role-dapp-{i}'.encode()).hexdigest()+':'+hashlib.sha256(f'maximum-role-wallet-{i}'.encode()).hexdigest()))
   if proof_mode and contract==main:
    bindings=bindings[:1]
    for i in range(63):
     bindings.append((hashlib.sha256(f'unassigned-role-{i}'.encode()).hexdigest(),hashlib.sha256(f'other-dapp-{i}'.encode()).hexdigest()+':'+hashlib.sha256(f'other-account-{i}'.encode()).hexdigest()))
   init_cfg=cfg(bindings)
   a=root/'contracts'/contract/'target/avm'
   dest,envelope=child(self.factory,meta,salt,init_cfg,(a/'contract.descriptor').read_bytes())
   self.raw('fund-user',address=dest,shells=1000000000)
   r=self.direct(self.factory,'wallet.gateway.deploy_child',ab(dest)+envelope,'developer');assert r.get('status')=='ok',r
   r=self.raw('inspect',account=dest);assert bytes.fromhex(r['raw_state'])[:8]==b'WGST067\0',r
   r=self.direct(dest,'wallet.gateway.initialize',data,owner_role);assert r.get('status')=='ok',r
   self.apps[dest]={'owner':owner_role,'contract':contract}
   r=self.command('inspect',account=dest);assert bytes.fromhex(r['raw_state']),r
   if proof_mode and contract==main:self.check_delegation(dest)
   self.log=self.raw_log;return dest
  def check_delegation(self,dest):
   wallet=self.wallets['user'];selected=bytes.fromhex(self.templates[main]['selected_code_id']);expiry=self.time+60
   before=bytes.fromhex(self.raw('inspect',account=dest)['raw_state']);assert int.from_bytes(before[40:44],'little')==64
   cases=[]
   def attempt(label,key,pub,deadline=expiry,wrong_source=False,action=0,expected=6700):
    source=ab(wallet)
    if wrong_source:source=bytes([source[0]^1])+source[1:]
    signed=b'AVM_WALLET_ROLE_DELEGATION_V1\0'+ab(dest)+source+selected+pub+le(deadline,4)+le(action,8)
    msg=Path(proof_home.name)/'public-message.bin';sig=Path(proof_home.name)/'public-signature.bin';msg.write_bytes(signed)
    subprocess.run(['openssl','pkeyutl','-sign','-inkey',str(key),'-keyform','DER','-rawin','-in',str(msg),'-out',str(sig)],check=True,capture_output=True)
    proof=pub+le(deadline,4)+sig.read_bytes()+le(action,8)
    payload=ab(dest)+le(0x8e0abf486cd02db0,8)+le(100000,16)+bytes([1,0])+le(len(proof),4)+proof
    result=self.direct(wallet,'wallet.send',payload,'user')
    row=next(x for x in self.last_trace if x.get('entrypoint')=='process_message' and bytes.fromhex(x['input'])[156:220]==ab(dest))
    out=bytes.fromhex(row['output']);actual=int.from_bytes(out[4:8],'little');assert out[:4]==b'ACMO' and actual==expected,(label,actual,expected,result)
    cases.append({'case':label,'actual_status':actual,'expected_status':expected})
   attempt('valid signature for nonmember does not grant application role',other_key,other_pub)
   attempt('signature for another DApp is rejected',proof_key,proof_pub,wrong_source=True)
   attempt('expired delegation is rejected',proof_key,proof_pub,deadline=self.time-1)
   attempt('delegation cannot initialize or alter controller',proof_key,proof_pub,action=0x9d68b5841dd31ce4)
   attempt('member delegates exact full wallet identity',proof_key,proof_pub,expected=0)
   after=bytes.fromhex(self.raw('inspect',account=dest)['raw_state']);assert int.from_bytes(after[40:44],'little')==2
   assert before[HEADER:]==after[HEADER:],'identity registration changed business accounting'
   attempt('same delegation is idempotent',proof_key,proof_pub,expected=0)
   again=bytes.fromhex(self.raw('inspect',account=dest)['raw_state']);assert again==after
   self.raw_log.append({'operation':'signed-wallet-delegation-stress','result':{'status':'PASS','initial_bindings':64,'final_active_bindings':2,'business_state_unchanged':True,'public_member_key':proof_pub.hex(),'cases':cases}})
  def call(self,*args,**kw):
   bound=inspect.signature(Base.call).bind(self,*args,**kw);bound.apply_defaults();v=bound.arguments
   address=v['address'];method=v['method'];body=v.get('body',b'');role=v.get('identity','developer')
   value=v.get('value',0);extra=v.get('extra','');expected=v.get('expected_status',v.get('expected',0))
   coins={int(k):int(n) for k,n in (s.split(':') for s in extra.split(',') if s)}
   if value:coins[0 if main in ('council','hub') else 1]=value
   self.time+=1
   if self.apps[address]['owner']==role and not coins:
    r=self.direct(address,method,body,role)
   else:
    # Canonical ID is read from the generated ACAB, never guessed.
    abi=(root/'contracts'/self.apps[address]['contract']/'target/avm/contract.acab').read_bytes();name=method.encode()
    positions=[i for i in range(16,len(abi)) if abi[i:i+len(name)]==name and int.from_bytes(abi[i-2:i],'little')==len(name)]
    assert len(positions)==1,(method,positions)
    mid=int.from_bytes(abi[positions[0]-16:positions[0]-8],'little')
    encoded_body=le(body,8) if isinstance(body,int) else body
    payload=ab(address)+le(mid,8)+le(100000,16)+bytes([1,len(coins)])+b''.join(le(k,4)+le(n,16) for k,n in sorted(coins.items()))+encoded_body
    r=self.direct(self.wallets[role],'wallet.send',payload,role)
   executions=self.last_trace[:]
   execution=next((x for x in executions if x.get('entrypoint')=='process_message' and bytes.fromhex(x['input'])[156:220]==ab(address)),None)
   assert execution is not None,{'method':method,'status':r.get('status'),'vm_status':r.get('status_code'),'detail':r.get('detail')}
   raw=bytes.fromhex(execution['output']);actual=int.from_bytes(raw[4:8],'little')
   assert raw[:4]==b'ACMO' and actual==expected,(method,actual,expected)
   final=self.command('inspect',account=address)
   result=dict(r,status='ok',raw_executor_output=raw.hex(),raw_state=final['raw_state'])
   self.log=self.raw_log
   return result
 m.Stand=Routed
 # Existing tests own the accounting expectations, failure/refund and retry paths.
 if scenario:
  assert scenario in ('capacity_e2e','churn_e2e')
  sys.modules['e2e']=m
  sys.path.insert(0,str(root/'scripts'))
  spec=importlib.util.spec_from_file_location('capacity_oracle',root/'scripts'/f'{scenario}.py');oracle=importlib.util.module_from_spec(spec);spec.loader.exec_module(oracle)
  oracle.run(sdk,output)
 else:m.run(sdk,output)
 row=json.loads(output.read_text());row['sdk_release']='avm-dev-9771f1638e96-sdk-6adc85f1ff37';row['execution']='actual local-stand WASM; not Shellnet'
 row['measured_memory_peaks_by_code']={k:v for instance in instances for k,v in instance.peaks.items()}
 row['tested_artifact_sha256']={k:v for instance in instances for k,v in instance.artifact_hashes.items()}
 if council_stress:row['maximum_configuration_fixture']={'members':5,'distinct_vendors':8,'full_wallet_bindings':13,'synthetic_unexecuted_bindings':10,'note':'Only the original three stand signing identities execute; additional configured roles test maximum decoding/validation work and do not claim independent signed actions.'}
 output.write_text(json.dumps(row,indent=2,default=str)+'\n')
 if proof_home is not None:proof_home.cleanup()
if __name__=='__main__':
 p=argparse.ArgumentParser();p.add_argument('--sdk',type=Path,required=True);p.add_argument('--project',type=Path,required=True);p.add_argument('--main',required=True);p.add_argument('--output',type=Path,required=True);p.add_argument('--identity-proof',action='store_true');p.add_argument('--scenario',choices=['capacity_e2e','churn_e2e']);p.add_argument('--maximum-council',action='store_true');a=p.parse_args()
 run(a.sdk.resolve(),a.project.resolve(),a.main,a.output.resolve(),a.identity_proof,a.scenario,a.maximum_council)
