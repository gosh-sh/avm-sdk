//! Bounded wallet-to-role gateway for fresh SDK 0.6.7 deployments.
//! Config: WCFG067\0 | count:u32 | (role_key:32, wallet_dapp:32, wallet_account:32)* | inner init.
//! The deploy's owner key is independent of the application's threshold roles.
//! Bindings are immutable; an internal caller must match BOTH address components.
use avm_contract_sdk::{AccountAddress, Caller, CanonicalMessage, Contract, MessageInput,
                       MessageOutput, StatePatch, StateUpdate};
use std::marker::PhantomData;

const CONFIG_MAGIC: &[u8;8] = b"WCFG067\0";
const STATE_MAGIC: &[u8;8] = b"WGST067\0";
pub const OWNER_KEY_OFFSET: u32 = 8;
const MAX_BINDINGS: usize = 64;
const ENTRY: usize = 96;
pub const HEADER: usize = 48 + MAX_BINDINGS * ENTRY;
const ERROR: u32 = 6700;
// Owner-only setup methods. An empty inner constructor creates a bootstrap
// account: it can deploy committed-code children in its own DApp and then
// initialize its application exactly once. No application call runs before it.
pub const INITIALIZE: u64 = 0x9d68_b584_1dd3_1ce4;
pub const DEPLOY_CHILD: u64 = 0x2468_48dd_6ed4_1aa6;
// Official wallet wire protocol, available ONLY on an uninitialized bootstrap
// account. Initializing the application permanently disables owner forwarding.
pub const SEND: u64 = 0x4378_f997_1132_d918;
pub const WALLET_CALLBACK: u64 = 0x9bb7_baa3_6154_de27;
pub const RECEIVE: u64 = 0x545c_8dab_459b_5349;
pub const REGISTER: u64 = 0x8e0a_bf48_6cd0_2db0;
/// A signature binds an identity to a wallet. Application membership and quorum
/// remain authoritative; identity registration never grants an application role.
pub trait WalletPolicy {
    const ENABLED:bool=false;
    fn has_role(_state:&[u8],_key:&[u8;32])->bool {false}
    fn transient(_method:u64)->bool {false}
}
pub struct FixedBindings;
impl WalletPolicy for FixedBindings {}
pub struct Gateway<C, const MAP_INTERNAL:bool=true,P=FixedBindings>(PhantomData<(C,P)>);

fn address(bytes: &[u8]) -> Option<AccountAddress> {
    Some(AccountAddress { dapp_id: bytes.get(..32)?.try_into().ok()?,
                          account_id: bytes.get(32..64)?.try_into().ok()? })
}
fn count(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(offset..offset+4)?.try_into().ok()?) as usize)
}
fn valid_bindings(bytes: &[u8], n: usize) -> bool {
    if n == 0 || n > MAX_BINDINGS || bytes.len() != n * ENTRY { return false; }
    for (i, e) in bytes.chunks_exact(ENTRY).enumerate() {
        if e[..32] == [0;32] || e[32..64] == [0;32] || e[64..96] == [0;32] { return false; }
        for old in bytes[..i*ENTRY].chunks_exact(ENTRY) {
            if old[..32] == e[..32] || old[32..] == e[32..] { return false; }
        }
    }
    true
}
fn mapped_role(bindings: &[u8], source: AccountAddress) -> Option<[u8;32]> {
    bindings.chunks_exact(ENTRY).find_map(|e| {
        if address(&e[32..]) == Some(source) { e[..32].try_into().ok() } else { None }
    })
}
fn unwrap_state(state: &[u8]) -> Option<(&[u8], &[u8])> {
    if state.len() < HEADER || state.get(..8)? != STATE_MAGIC { return None; }
    let n=count(state,40)?;
    let len=count(state,44)?;
    if state.len()!=HEADER.checked_add(len)? || state[8..40] == [0;32] ||
       !(n==0 && len==0 || valid_bindings(state.get(48..48+n.checked_mul(ENTRY)?)?,n)) ||
       state.get(48+n*ENTRY..HEADER)?.iter().any(|x| *x!=0) { return None; }
    Some((&state[..HEADER], &state[HEADER..]))
}
fn wrap_output(mut output: MessageOutput, header: &[u8], old_len: usize) -> MessageOutput {
    if output.status_code != 0 { return output; }
    match output.state_update.take() {
        Some(StateUpdate::FullReplace(inner)) => {
            let Ok(len)=u32::try_from(inner.len()) else { return MessageOutput::failure(ERROR); };
            let mut state=header.to_vec(); state[44..48].copy_from_slice(&len.to_le_bytes());
            state.extend_from_slice(&inner); output.state_update=Some(StateUpdate::FullReplace(state));
        }
        Some(StateUpdate::DataPatchList(patches)) => {
            let mut new_len=old_len;
            for p in &patches {
                let Some(end)=(p.offset as usize).checked_add(p.old_len as usize) else { return MessageOutput::failure(ERROR); };
                if end>old_len { return MessageOutput::failure(ERROR); }
                let Some(len)=new_len.checked_sub(p.old_len as usize).and_then(|x|x.checked_add(p.new_bytes.len())) else { return MessageOutput::failure(ERROR); };
                new_len=len;
            }
            let Ok(len)=u32::try_from(new_len) else { return MessageOutput::failure(ERROR); };
            let mut shifted=Vec::with_capacity(patches.len()+1);
            if new_len!=old_len { shifted.push(StatePatch {offset:44,old_len:4,new_bytes:len.to_le_bytes().to_vec()}); }
            for p in patches {
                let Some(offset)=p.offset.checked_add(HEADER as u32) else { return MessageOutput::failure(ERROR); };
                shifted.push(StatePatch{offset,..p});
            }
            output.state_update=Some(StateUpdate::DataPatchList(shifted));
        }
        None => return MessageOutput::failure(ERROR),
    }
    output
}
impl<C:Contract,const MAP_INTERNAL:bool,P:WalletPolicy> Contract for Gateway<C,MAP_INTERNAL,P> {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let Ok(deploy)=input.deploy() else { return MessageOutput::failure(ERROR); };
        let encoded=deploy.init_data();
        let config=if encoded.get(..8)==Some(CONFIG_MAGIC) { encoded } else {
            let Some(n)=count(encoded,0) else { return MessageOutput::failure(ERROR); };
            let Some(bytes)=encoded.get(4..).filter(|b| b.len()==n) else { return MessageOutput::failure(ERROR); };
            bytes
        };
        if config.get(..8)!=Some(CONFIG_MAGIC) { return MessageOutput::failure(ERROR); }
        let Some(n)=count(config,8) else { return MessageOutput::failure(ERROR); };
        let Some(end)=n.checked_mul(ENTRY).and_then(|x|x.checked_add(12)) else { return MessageOutput::failure(ERROR); };
        let Some(bindings)=config.get(12..end) else { return MessageOutput::failure(ERROR); };
        if !(n==0 && end==config.len() || valid_bindings(bindings,n)) || deploy.owner_id()==[0;32] { return MessageOutput::failure(ERROR); }
        let caller=match input.caller {
            // A child is created only by its actual same-DApp parent, with
            // owner_id bound by the runtime to that parent's account ID.
            // First binding names the child's external setup owner. The
            // factory receives NO business role merely by creating a child.
            Caller::Internal(a) if a.dapp_id==input.destination.dapp_id && deploy.owner_id()==a.account_id && matches!(input.message,CanonicalMessage::Internal(_))=> {
                let Some(k)=bindings.get(..32).and_then(|b|b.try_into().ok()) else{return MessageOutput::failure(ERROR)};
                Caller::External(k)
            },
            Caller::Internal(_)=>return MessageOutput::failure(ERROR),
            c=>c,
        };
        // A root deploy may designate a different external owner_id, as the
        // official SDK does. Only that key can perform the second setup step.
        let owner=match (input.caller,caller) {
            (Caller::External(_),_)=>deploy.owner_id(),
            (_,Caller::External(k))=>k,
            _=>return MessageOutput::failure(ERROR)
        };
        let mut header=vec![0;HEADER];header[..8].copy_from_slice(STATE_MAGIC);
        header[8..40].copy_from_slice(&owner);header[40..44].copy_from_slice(&(n as u32).to_le_bytes());
        header[48..48+bindings.len()].copy_from_slice(bindings);
        if config[end..].is_empty() {
            if !input.state.is_empty() || !input.message.extra().is_empty() { return MessageOutput::failure(ERROR); }
            return MessageOutput::success(StateUpdate::FullReplace(header));
        }
        let body=input.message.body();
        let Some(start)=(config.as_ptr() as usize).checked_sub(body.as_ptr() as usize) else { return MessageOutput::failure(ERROR); };
        let Some(tail)=body.get(start+config.len()..) else { return MessageOutput::failure(ERROR); };
        let inner_config=&config[end..];
        let mut inner_body=body[..start].to_vec();
        inner_body[268..272].copy_from_slice(&(inner_config.len() as u32).to_le_bytes());
        inner_body.extend_from_slice(inner_config);inner_body.extend_from_slice(tail);
        let message=match input.message {
            CanonicalMessage::External(m)=>CanonicalMessage::External(avm_contract_sdk::ExternalMessage{body:&inner_body,..m}),
            CanonicalMessage::Internal(m)=>CanonicalMessage::Internal(avm_contract_sdk::InternalMessage{body:&inner_body,..m}),
        };
        wrap_output(C::init(MessageInput{message,caller,..input}),&header,0)
    }
    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        let Some((header,inner))=unwrap_state(input.state) else { return MessageOutput::failure(ERROR); };
        if inner.is_empty() { return setup::<C>(input,header); }
        if MAP_INTERNAL && P::ENABLED && input.message.method_id()==REGISTER {
            return register::<C,P>(input,header,inner);
        }
        let caller=if input.message.is_callback() { input.caller } else {
            match input.caller {
                Caller::External(k) if header[8..40]==k => Caller::External(k),
                Caller::Internal(a) if MAP_INTERNAL=> {
                    let n=count(header,40).unwrap();
                    let Some(k)=mapped_role(&header[48..48+n*ENTRY],a) else { return MessageOutput::failure(ERROR); };
                    Caller::External(k)
                }
                Caller::Internal(a)=>Caller::Internal(a),
                _=>return MessageOutput::failure(ERROR),
            }
        };
        wrap_output(C::process_message(MessageInput{state:inner,caller,..input}),header,inner.len())
    }
}

impl<C:Contract+avm_contract_sdk::BatchContract,P:WalletPolicy> avm_contract_sdk::BatchContract for Gateway<C,false,P> {
    fn process_batch(input:avm_contract_sdk::BatchInput<'_>)->avm_contract_sdk::BatchOutput {
        use avm_contract_sdk::BatchOutput;
        let failed=||BatchOutput {state_update:StateUpdate::FullReplace(input.state.to_vec()),
            status_codes:vec![ERROR;input.messages().len()],outbound_intents:vec![],event_intents:vec![]};
        let Some((header,inner))=unwrap_state(input.state) else { return failed(); };
        if inner.is_empty() { return failed(); }
        let mut inner_input=input;inner_input.state=inner;
        let mut output=C::process_batch(inner_input);
        let translated=wrap_output(MessageOutput::success(output.state_update),header,inner.len());
        let Some(update)=translated.state_update else { return failed(); };
        output.state_update=update;output
    }
}

fn materialize(old:&[u8],update:&StateUpdate)->Option<Vec<u8>> {
    match update {
        StateUpdate::FullReplace(b)=>Some(b.clone()),
        StateUpdate::DataPatchList(patches)=> {
            let mut out=Vec::new();let mut end=0;
            for p in patches {let start=p.offset as usize;let tail=start.checked_add(p.old_len as usize)?;
                if start<end || tail>old.len(){return None}out.extend_from_slice(&old[end..start]);out.extend_from_slice(&p.new_bytes);end=tail;}
            out.extend_from_slice(&old[end..]);Some(out)
        }
    }
}
fn register<C:Contract,P:WalletPolicy>(input:MessageInput<'_>,header:&[u8],inner:&[u8])->MessageOutput {
    let (Caller::Internal(source),CanonicalMessage::Internal(m))=(input.caller,input.message) else{return MessageOutput::failure(ERROR)};
    if m.is_callback(){return MessageOutput::failure(ERROR)}
    let Some(n)=count(m.body,0) else{return MessageOutput::failure(ERROR)};
    let Some(args)=m.body.get(4..).filter(|b|b.len()==n && n>=108 && n<=60_000) else{return MessageOutput::failure(ERROR)};
    let key:[u8;32]=args[..32].try_into().unwrap();let expiry=u32::from_le_bytes(args[32..36].try_into().unwrap());
    let signature:[u8;64]=args[36..100].try_into().unwrap();let method=u64::from_le_bytes(args[100..108].try_into().unwrap());
    if key==[0;32] || expiry<input.context.block_time || expiry>input.context.block_time.saturating_add(3600) ||
       matches!(method,INITIALIZE|DEPLOY_CHILD|REGISTER|SEND|WALLET_CALLBACK|RECEIVE){return MessageOutput::failure(ERROR)}
    // Immutable delegation scoped to BOTH full addresses and this code selection.
    let mut signed=b"AVM_WALLET_ROLE_DELEGATION_V1\0".to_vec();
    signed.extend(input.destination.dapp_id);signed.extend(input.destination.account_id);
    signed.extend(source.dapp_id);signed.extend(source.account_id);signed.extend(input.selected_code_id);
    signed.extend(key);signed.extend_from_slice(&args[32..36]);signed.extend_from_slice(&args[100..]);
    if !avm_contract_sdk::crypto::ed25519_verify(&key,&signature,&signed){return MessageOutput::failure(ERROR)}
    let existing=count(header,40).unwrap();
    for e in header[48..48+existing*ENTRY].chunks_exact(ENTRY) {
        if e[..32]==key && address(&e[32..])!=Some(source) || e[..32]!=key && address(&e[32..])==Some(source) {return MessageOutput::failure(ERROR)}
    }
    let result=if method==0 {
        if !input.message.extra().is_empty() || args.len()!=108 || !P::has_role(inner,&key){return MessageOutput::failure(ERROR)}
        MessageOutput::success(StateUpdate::FullReplace(inner.to_vec()))
    }else{
        let message=CanonicalMessage::Internal(avm_contract_sdk::InternalMessage{method_id:method,body:&args[108..],..m});
        C::process_message(MessageInput{caller:Caller::External(key),state:inner,message,..input})
    };
    if result.status_code!=0{return result}
    let Some(new)=result.state_update.as_ref().and_then(|u|materialize(inner,u)) else{return MessageOutput::failure(ERROR)};
    let persist=P::has_role(&new,&key);
    if !persist && !P::transient(method){return MessageOutput::failure(ERROR)}
    let mut next=header.to_vec();
    if persist && mapped_role(&header[48..48+existing*ENTRY],source).is_none() {
        let mut rows:Vec<Vec<u8>>=header[48..48+existing*ENTRY].chunks_exact(ENTRY).map(|e|e.to_vec()).collect();
        // Reclaim identities removed by application governance, never live ones.
        if rows.len()==MAX_BINDINGS {rows.retain(|e|P::has_role(&new,e[..32].try_into().unwrap()));}
        if rows.len()==MAX_BINDINGS{return MessageOutput::failure(ERROR)}
        let mut entry=key.to_vec();entry.extend(source.dapp_id);entry.extend(source.account_id);rows.push(entry);
        next[40..44].copy_from_slice(&(rows.len() as u32).to_le_bytes());next[48..].fill(0);
        for (i,e) in rows.iter().enumerate(){next[48+i*ENTRY..48+(i+1)*ENTRY].copy_from_slice(e)}
    }
    wrap_output(result,&next,inner.len())
}

fn setup<C:Contract>(input:MessageInput<'_>,header:&[u8])->MessageOutput {
    if matches!(input.caller,Caller::Internal(_)) && !input.message.is_callback() && input.message.method_id()==RECEIVE && input.message.body().is_empty() {
        return MessageOutput::success(StateUpdate::FullReplace(input.state.to_vec()));
    }
    if input.message.is_callback() {
        let CanonicalMessage::Internal(m)=input.message else{return MessageOutput::failure(ERROR)};
        let Some(cause)=m.callback else{return MessageOutput::failure(ERROR)};
        if m.method_id!=WALLET_CALLBACK || cause.cause_address!=input.destination || cause.cause_msg_hash==[0;32] {return MessageOutput::failure(ERROR)}
        let Ok(fields_binary)=avm_contract_sdk::encode_event_fields(&[
            avm_contract_sdk::EventField{name:"extra".into(),value:avm_contract_sdk::EventValue::Data(m.extra.canonical_bytes().to_vec())},
            avm_contract_sdk::EventField{name:"status_code".into(),value:avm_contract_sdk::EventValue::U64(cause.status_code.into())},
        ]) else{return MessageOutput::failure(ERROR)};
        let mut out=MessageOutput::success(StateUpdate::FullReplace(input.state.to_vec()));
        out.event_intents.push(avm_contract_sdk::EventIntent{input_index:0,kind:avm_contract_sdk::EventKind::External,
            event_class:WALLET_CALLBACK,event_name:"wallet.callback".into(),topics:vec![cause.cause_msg_hash.to_vec()],fields_binary});
        return out;
    }
    let Caller::External(k)=input.caller else { return MessageOutput::failure(ERROR); };
    if header[8..40]!=k || !input.message.extra().is_empty() || input.message.is_callback() { return MessageOutput::failure(ERROR); }
    let body=input.message.body();
    let Some(len)=count(body,0) else { return MessageOutput::failure(ERROR); };
    let Some(args)=body.get(4..).filter(|b| b.len()==len && b.len()<=60_000) else { return MessageOutput::failure(ERROR); };
    match input.message.method_id() {
        SEND=> {
            if args.len()<90 || args[88]>1 { return MessageOutput::failure(ERROR); }
            let n=args[89] as usize;let end=90+n*20;
            let Some(entries)=args.get(90..end) else {return MessageOutput::failure(ERROR)};
            let Some(destination)=args.get(..64).and_then(address) else{return MessageOutput::failure(ERROR)};
            let mut extra=Vec::with_capacity(n);
            for e in entries.chunks_exact(20) {
                let id=u32::from_le_bytes(e[..4].try_into().unwrap());
                if extra.last().is_some_and(|p:&avm_contract_sdk::CurrencyAmount|p.currency_id>=id) {return MessageOutput::failure(ERROR)}
                extra.push(avm_contract_sdk::CurrencyAmount{currency_id:id,amount:u128::from_le_bytes(e[4..].try_into().unwrap())});
            }
            let mut out=MessageOutput::success(StateUpdate::FullReplace(input.state.to_vec()));
            out.outbound_intents.push(avm_contract_sdk::OutboundIntent{input_index:0,destination,
                method_id:u64::from_le_bytes(args[64..72].try_into().unwrap()),
                fuel_fee_shells:u128::from_le_bytes(args[72..88].try_into().unwrap()),extra,body:args[end..].to_vec()});
            if args[88]==1 {out.callback_intents.push(avm_contract_sdk::CallbackIntent{outbound_index:0,handler_method_id:WALLET_CALLBACK});}
            out
        },
        INITIALIZE=> {
            // A zero-binding bootstrap is explicitly a wallet/factory only.
            if count(header,40)==Some(0) { return MessageOutput::failure(ERROR); }
            let CanonicalMessage::External(m)=input.message else { return MessageOutput::failure(ERROR); };
            let mut deploy=vec![0;288];deploy[..4].copy_from_slice(b"ACDP");
            deploy[8..40].copy_from_slice(&input.selected_code_id);
            deploy[136..168].copy_from_slice(&k);
            deploy[268..272].copy_from_slice(&(args.len() as u32).to_le_bytes());
            deploy.extend_from_slice(args);
            let message=CanonicalMessage::External(avm_contract_sdk::ExternalMessage{flags:m.flags|2,body:&deploy,..m});
            let result=C::init(MessageInput{state:&[],message,..input});
            if matches!(&result.state_update,Some(StateUpdate::FullReplace(b)) if b.is_empty()) { return MessageOutput::failure(ERROR); }
            wrap_output(result,header,0)
        },
        DEPLOY_CHILD=> {
            // destination 64 | committed ACDP envelope. Runtime verifies package,
            // selection, init hash and derived address. No module publication.
            let Some(destination)=args.get(..64).and_then(address) else { return MessageOutput::failure(ERROR); };
            let Some(envelope)=args.get(64..) else { return MessageOutput::failure(ERROR); };
            if destination.dapp_id!=input.destination.dapp_id || destination==input.destination ||
               envelope.len()<288 || envelope.get(..4)!=Some(b"ACDP") ||
               envelope[136..168]!=input.destination.account_id ||
               envelope[272..284].iter().any(|b|*b!=0) { return MessageOutput::failure(ERROR); }
            let mut out=MessageOutput::success(StateUpdate::FullReplace(input.state.to_vec()));
            out.outbound_intents.push(avm_contract_sdk::OutboundIntent{input_index:0,destination,
                fuel_fee_shells:100_000,extra:vec![],method_id:0,body:envelope.to_vec()});
            out
        },
        _=>MessageOutput::failure(ERROR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn binding()->Vec<u8>{let mut b=vec![1;32];b.extend([2;32]);b.extend([3;32]);b}
    #[test] fn full_wallet_identity(){let b=binding();assert!(valid_bindings(&b,1));assert_eq!(mapped_role(&b,AccountAddress{dapp_id:[2;32],account_id:[3;32]}),Some([1;32]));assert_eq!(mapped_role(&b,AccountAddress{dapp_id:[4;32],account_id:[3;32]}),None);assert_eq!(mapped_role(&b,AccountAddress{dapp_id:[2;32],account_id:[4;32]}),None);}
    #[test] fn reject_duplicate_key_or_wallet(){let mut b=binding();b.extend(binding());assert!(!valid_bindings(&b,2));b[96]=9;assert!(!valid_bindings(&b,2));}
    #[test] fn reject_zero_and_capacity(){assert!(!valid_bindings(&[0;96],1));assert!(!valid_bindings(&[],0));assert!(!valid_bindings(&vec![1;65*96],65));}
    #[test] fn preserve_owner_and_bindings_on_full_update(){let mut h=vec![7;HEADER];let out=wrap_output(MessageOutput::success(StateUpdate::FullReplace(vec![9;4])),&h,0);if let Some(StateUpdate::FullReplace(s))=out.state_update{h[44..48].copy_from_slice(&4u32.to_le_bytes());assert_eq!(&s[..HEADER],h);assert_eq!(&s[HEADER..],&[9;4]);}else{panic!()}}
    #[test] fn failed_business_call_does_not_write_gateway(){let out=wrap_output(MessageOutput::failure(123),&vec![7;HEADER],10);assert_eq!(out.status_code,123);assert!(out.state_update.is_none());}
    #[test] fn patch_offset_cannot_modify_control_header(){let out=wrap_output(MessageOutput::success(StateUpdate::DataPatchList(vec![StatePatch{offset:0,old_len:1,new_bytes:vec![9]}])),&vec![7;HEADER],4);if let Some(StateUpdate::DataPatchList(p))=out.state_update{assert_eq!(p[0].offset,HEADER as u32);}else{panic!()}}

    struct Dummy;
    impl Contract for Dummy {
        fn init(i:MessageInput<'_>)->MessageOutput {
            if i.caller!=Caller::External([1;32]) { return MessageOutput::failure(99); }
            MessageOutput::success(StateUpdate::FullReplace(i.deploy().unwrap().init_data().to_vec()))
        }
        fn process_message(_:MessageInput<'_>)->MessageOutput { MessageOutput::failure(98) }
    }
    fn wire(state:&[u8],actor:[u8;32],method:u64,body:&[u8],deploy:bool)->Vec<u8> {
        let mut msg=vec![0;192];msg[0]=1;msg[1]=if deploy{3}else{1};
        msg[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());msg[8..16].copy_from_slice(&method.to_le_bytes());
        msg[16..32].copy_from_slice(&1u128.to_le_bytes());msg[32..40].copy_from_slice(&1u64.to_le_bytes());
        msg[40..44].copy_from_slice(&1u32.to_le_bytes());msg[44..48].copy_from_slice(&1000u32.to_le_bytes());
        msg[48..80].copy_from_slice(&[11;32]);msg[80..112].copy_from_slice(&[22;32]);
        msg[112..144].copy_from_slice(&actor);msg[144..146].copy_from_slice(&64u16.to_le_bytes());
        msg.extend(body);msg.extend([0;64]);
        let mut b=b"ACMI".to_vec();b.extend(1u64.to_le_bytes());b.extend(1u32.to_le_bytes());b.extend(1u32.to_le_bytes());b.extend([0;32]);
        b.push(1);b.extend([0;7]);b.extend([0;64]);b.extend(actor);b.extend([11;32]);b.extend([22;32]);b.extend([3;32]);b.extend([0;8]);
        b.extend(0u16.to_le_bytes());b.extend((state.len() as u32).to_le_bytes());b.extend(state);
        b.extend((msg.len() as u32).to_le_bytes());b.extend(msg);b.extend(4u32.to_le_bytes());b.extend([0;4]);b
    }
    fn bootstrap()->Vec<u8>{
        let mut cfg=CONFIG_MAGIC.to_vec();cfg.extend(1u32.to_le_bytes());cfg.extend(binding());
        let mut d=vec![0;288];d[..4].copy_from_slice(b"ACDP");d[136..168].copy_from_slice(&[1;32]);d[268..272].copy_from_slice(&(cfg.len() as u32).to_le_bytes());d.extend(cfg);
        let b=wire(&[],[1;32],0,&d,true);let out=Gateway::<Dummy>::init(avm_contract_sdk::decode_message_input(&b).unwrap());
        assert_eq!(out.status_code,0);
        if let Some(StateUpdate::FullReplace(s))=out.state_update{s}else{panic!()}
    }
    fn call(state:&[u8],actor:[u8;32],method:u64,args:&[u8])->MessageOutput {
        let mut body=(args.len() as u32).to_le_bytes().to_vec();body.extend(args);
        let b=wire(state,actor,method,&body,false);Gateway::<Dummy>::process_message(avm_contract_sdk::decode_message_input(&b).unwrap())
    }
    #[test] fn bootstrap_blocks_application_and_foreign_setup(){let s=bootstrap();assert_eq!(s.len(),HEADER);assert_eq!(call(&s,[1;32],123,&[]).status_code,ERROR);assert_eq!(call(&s,[9;32],INITIALIZE,&[7;4]).status_code,ERROR);}
    #[test] fn initialize_exactly_once_preserves_owner_and_bindings(){let s=bootstrap();let o=call(&s,[1;32],INITIALIZE,&[7;4]);assert_eq!(o.status_code,0);let Some(StateUpdate::FullReplace(next))=o.state_update else{panic!()};assert_eq!(&next[..44],&s[..44]);assert_eq!(&next[HEADER..],&[7;4]);assert_eq!(call(&next,[1;32],INITIALIZE,&[7;4]).status_code,98);}
    #[test] fn child_setup_rejects_other_dapp_and_inline_publication(){
        let s=bootstrap();let mut a=vec![11;32];a.extend([33;32]);let mut e=vec![0;288];e[..4].copy_from_slice(b"ACDP");e[136..168].copy_from_slice(&[22;32]);a.extend(e);
        assert_eq!(call(&s,[1;32],DEPLOY_CHILD,&a).outbound_intents.len(),1);
        a[0]=12;assert_eq!(call(&s,[1;32],DEPLOY_CHILD,&a).status_code,ERROR);a[0]=11;
        a[64+272]=1;assert_eq!(call(&s,[1;32],DEPLOY_CHILD,&a).status_code,ERROR);
    }
}
