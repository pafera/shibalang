#!/usr/bin/env python3
"""Writes the types of rs_stripe_shared, rs_stripe_webhook and rs_stripe_types.

Use: python3 -I generate.py <dir of `cargo vendor`> <dir of the packages>
"""
import re,glob,sys
V=sys.argv[1].rstrip('/')+'/'
S=V+'async-stripe-shared/src/'
types={}  # name -> info
def strip_comments(s): return re.sub(r'(?m)^\s*//.*\n','',s)
for f in sorted(glob.glob(S+'**/*.rs',recursive=True)):
    s=strip_comments(open(f).read())
    for m in re.finditer(r'((?:#\[(?:[^\[\]]|\[[^\]]*\])*\]\s*)*)pub struct (\w+)\s*\{(\}|.*?\n\})',s,re.S):
        name,body=m.group(2),m.group(3)
        if name.endswith('Builder'): continue
        body=re.sub(r'#\[(?:[^\[\]]|\[(?:[^\[\]]|\[[^\]]*\])*\])*\]','',body)
        fields=[(a,' '.join(b.split()).rstrip(',')) for a,b in re.findall(r'pub (\w+):\s*((?:[^,<\n]|\n|<(?:[^<>]|<(?:[^<>]|<(?:[^<>]|<[^<>]*>)*>)*>)*>)+),?',body)]
        types[name]=dict(kind='struct',fields=fields,file=f)
    for m in re.finditer(r'impl\s+MapBuilder\s+for\s+(\w+)Builder\s*\{(.*?)fn take_out',s,re.S):
        name,body=m.group(1),m.group(2)
        if name not in types: continue
        keys=dict((fld,k) for k,fld in re.findall(r'"(\w+)" =>\s*\{?\s*Deserialize::begin\(&mut self\.(\w+)\)',body))
        d=re.search(r'fn deser_default\(\) -> Self \{\s*Self \{(.*?)\}\s*\}',body,re.S)
        defs={a:b.strip() for a,b in re.findall(r'(\w+):\s*(Some\(None\)|None|[\w:]+(?:\([^()]*\))?)',d.group(1))} if d else {}
        types[name]['keys']=keys; types[name]['defs']=defs
    for m in re.finditer(r'((?:#\[[^\n]*\]\s*)*)pub enum (\w+)\s*\{(.*?)\n\}',s,re.S):
        name,body=m.group(2),m.group(3)
        vs=re.findall(r'(?m)^\s{4}(\w+)(?:\(([^\n]*)\))?,',body)
        fs=re.search(r'impl\s+std::str::FromStr\s+for\s+%s\s*\{(.*?)\n\}'%name,s,re.S)
        obj=re.search(r'impl %s \{\s*fn construct\(key: &str, o: miniserde::json::Object\).*?\n    \}'%name,s,re.S)
        if fs:
            pairs=re.findall(r'"([^"]*)" =>\s*\{?\s*Ok\(\s*(\w+)\s*\)',fs.group(1))
            unknown='Unknown(v.to_owned())' in fs.group(1) or 'Unknown(' in body
            types[name]=dict(kind='str',pairs=pairs,unknown=unknown,variants=vs,file=f)
        elif obj:
            pairs=re.findall(r'"([^"]*)" => Self::(\w+)\(',obj.group(0))
            types[name]=dict(kind='obj',pairs=pairs,variants=vs,file=f,
                 unk=re.findall(r'_ => (?:\{)?\s*Self::(\w+)',obj.group(0)))
        else:
            types[name]=dict(kind='other',variants=vs,file=f)
    for n in re.findall(r'(?m)^stripe_types::def_id!\((\w+)\)',s):
        types[n]=dict(kind='id',file=f)
    for m in re.finditer(r'impl stripe_types::Object for (\w+) \{(.*?)\n\}',s,re.S):
        n,b=m.groups()
        if n in types:
            types[n]['idt']=re.search(r'type Id = ([^;]+);',b).group(1)
            types[n]['idbody']=b
def refs(t):
    return [x for x in re.findall(r'[\w]+',t)]
def deps(n):
    t=types[n]
    if t['kind']=='struct':
        r=[x for _,ty in t['fields'] for x in refs(ty)]
    else:
        r=[x for _,ty in t.get('variants',[]) for x in refs(ty or '')]
    r+=refs(t.get('idt',''))
    return [x for x in r if x in types]
def closure(roots):
    seen=[]; q=list(roots); s=set()
    while q:
        n=q.pop(0)
        if n in s: continue
        if n not in types: print('missing',n,file=sys.stderr); continue
        s.add(n); seen.append(n); q+=deps(n)
    return seen
W=open(V+'async-stripe-webhook/src/generated/mod.rs').read()
body=W[W.index('pub(crate) fn from_raw_data'):W.index('pub(crate) fn from_json_value')]
events=[]
for m in re.finditer(r'((?:\s*#\[cfg[^\n]*\n)?)\s*if typ == "([^"]+)" \{\s*return parse_and_box\(data\)\.map\(Self::(\w+)\);',body):
    if not m.group(1).strip(): events.append((m.group(2),m.group(3)))
enumbody=W[W.index('pub enum EventObject {'):W.index('Unknown(miniserde::json::Value)')]
vty=dict(re.findall(r'(?m)^    (\w+)\(Box<([\w:]+)>\),',enumbody))
# polymorphic groups local to the webhook crate
for m in re.finditer(r'((?:#\[[^\n]*\]\n)*)pub enum (\w+) \{(.*?)\n\}',W,re.S):
    name,b=m.group(2),m.group(3)
    if name=='EventObject': continue
    c=re.search(r'impl %s \{\s*fn construct\(key: &str.*?\n    \}'%name,W,re.S)
    if c:
        types[name]=dict(kind='obj',pairs=re.findall(r'"([^"]*)" => Self::(\w+)\(',c.group(0)),
          variants=re.findall(r'(?m)^\s{4}(\w+)(?:\(([^\n]*)\))?,',b),unk=[],webhook=True,
          gated='feature' in m.group(1))

ROOTS=['CheckoutSession','Charge','Refund','Event','ApiErrors','Error','CheckoutSessionItem','EventType','ApiVersion','AccountId','ApplicationId']
P=sys.argv[2].rstrip('/')+'/'
HEAD='// Written by generate.py from async-stripe 1.0.0-rc.8. Do not edit.\n'
def ty(t):
    t=t.replace('stripe_types::','').replace('stripe_shared::','').replace('std::collections::','').replace('miniserde::json::','')
    return t.replace('smol_str::SmolStr','String')
def camel(v):
    return re.sub(r'_(\w)',lambda m:m.group(1).upper(),v.lstrip('_')) if '_' in v else v
def emit_str(n,t,out):
    vs=[v for v,_ in t['variants']]
    known=dict((v,s) for s,v in t['pairs'])
    rest=[v for v,a in t['variants'] if a=='String']
    assert len(rest)==1 and set(known)|set(rest)==set(vs),n
    rest=rest[0]
    pairs=[(s,'SelfKind' if v=='Self_' else camel(v)) for s,v in t['pairs']]
    names=dict((v,camel(v)) for v in vs)
    if len(set(names.values()))!=len(vs): names[rest]='Unrecognized'
    for v in names:
        if names[v]=='Self_': names[v]='SelfKind'
    vs=[names[v] for v in vs]; rest=names[rest]; known=dict((camel(v),s) for s,v in pairs)
    out.append(f'#[derive(Clone, PartialEq, Eq)]\npub enum {n} {{\n'+''.join(f'    {v}(String)\n' if v==rest else f'    {v}\n' for v in vs)+'}\n')
    out.append(f'impl {n} {{\n    pub fn as_str(&self) -> &str {{\n        match self {{\n'+''.join(f'            {n}::{v} => "{known[v]}"\n' for v in vs if v!=rest)+f'            {n}::{rest}(v) => v.as_str()\n        }}\n    }}\n}}\n')
    out.append(f'impl FromStr for {n} {{\n    type Err = Infallible\n\n    fn from_str(s: &str) -> Result<{n}, Infallible> {{\n        Ok(\n            match s {{\n'+''.join(f'                "{s}" => {n}::{v}\n' for s,v in pairs)+f'                other => {n}::{rest}(other.to_string())\n            }},\n        )\n    }}\n}}\n')
    out.append(f'impl Display for {n} {{\n    fn fmt(&self, f: &mut Formatter) {{\n        f.write_str(self.as_str())\n    }}\n}}\n')
    out.append(f'impl Debug for {n} {{\n    fn fmt(&self, f: &mut Formatter) {{\n        f.write_str(self.as_str())\n    }}\n}}\n')
    out.append(f'impl Read for {n} {{\n    fn read(v: &Value, m: &mut Mode) -> Option<{n}> {{\n        match v {{\n            Value::String(s) => {n}::from_str(s).ok()\n            _ => m.refuse()\n        }}\n    }}\n}}\n')
    # the request parameters
    if n=='CheckoutSessionMode':
        out.append(f'impl Serialize for {n} {{\n    fn to_json(&self) -> Value {{\n        self.as_str().to_json()\n    }}\n}}\n')
def emit_auto(n,out):
    # The compiler takes exponential time to find that these recursive types are `Send`.
    out.append(f'// Owned data only.\nunsafe impl Send for {n} {{}}\nunsafe impl Sync for {n} {{}}\n')
def emit_obj_enum(n,t,out,pre=''):
    emit_auto(n,out)
    vs=t['variants']
    out.append(f'#[derive(Debug, Clone)]\npub enum {n} {{\n'+''.join(f'    {v}({ty(a)})\n' for v,a in vs)+'}\n')
    arms=''.join(f'            "{k}" => Some({n}::{v}(Read::read(v, &mut Mode::loose())?))\n' for k,v in t['pairs'])
    out.append(f'impl Read for {n} {{\n    fn read(v: &Value, m: &mut Mode) -> Option<{n}> {{\n        let Value::Object(_) = v else {{\n            return m.refuse()\n        }}\n        match tag(v)? {{\n{arms}            _ => None\n        }}\n    }}\n}}\n')
def emit_struct(n,t,out):
    emit_auto(n,out)
    names=[f for f,_ in t['fields']]
    out.append(f'#[derive(Debug, Clone)]\npub struct {n} {{\n'+''.join(f'    pub {f}: {ty(x)}\n' for f,x in t['fields'])+'}\n')
    lets=''.join(f'        let {f} = field(o, "{t["keys"][f]}", m)\n' for f in names)
    reads=''.join(f'                {f}: {f}?,\n' for f in names)
    out.append(f'impl Read for {n} {{\n    fn read(v: &Value, m: &mut Mode) -> Option<{n}> {{\n        let Value::Object(o) = v else {{\n            return m.refuse()\n        }}\n{lets}        Some(\n            {n} {{\n{reads}            }},\n        )\n    }}\n}}\n')
def emit_json(n,out):
    out.append(f'impl Deserialize for {n} {{\n    fn from_json(value: &Value) -> Result<{n}, JsonError> {{\n        parsed(value)\n    }}\n}}\n')
def emit_object(n,t,out):
    if 'idt' not in t: return
    idt=ty(t['idt'])
    if t['kind']=='struct':
        ref,own='&self.id','self.id'
        if 'fn id(&self) -> &Self::Id { &self.id }' not in ' '.join(t['idbody'].split()):
            print('odd id',n,' '.join(t['idbody'].split()),file=sys.stderr)
    else:
        arms=lambda f:'match self {\n'+''.join(f'            {n}::{v}(v) => {f}\n' for v,_ in t['variants'])+'        }'
        ref,own=arms('&v.id.0'),arms('v.id.0')
    out.append(f'impl Object for {n} {{\n    type Id = {idt}\n\n    fn id(&self) -> &{idt} {{\n        {ref}\n    }}\n\n    fn into_id(self) -> {idt} {{\n        {own}\n    }}\n}}\n')
def emit_id(n,out):
    out.append(f"""#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct {n}(pub(package) String)
impl {n} {{
    pub fn as_str(&self) -> &str {{
        &self.0
    }}

    pub fn into_inner(self) -> String {{
        self.0
    }}
}}
impl Serialize for {n} {{
    fn to_json(&self) -> Value {{
        Value::String(self.0.clone())
    }}
}}
impl Cursor for {n} {{
    fn cursor(&self) -> Option<&str> {{
        Some(&self.0)
    }}
}}
impl Display for {n} {{
    fn fmt(&self, f: &mut Formatter) {{
        f.pad(&self.0)
    }}
}}
impl Deref for {n} {{
    type Target = str

    fn deref(&self) -> &str {{
        &self.0
    }}
}}
impl AsRef<str> for {n} {{
    fn as_ref(&self) -> &str {{
        &self.0
    }}
}}
impl FromStr for {n} {{
    type Err = Infallible

    fn from_str(s: &str) -> Result<{n}, Infallible> {{
        Ok({n}(s.to_string()))
    }}
}}
impl From<String> for {n} {{
    fn from(text: String) -> {n} {{
        {n}(text)
    }}
}}
impl<'a> From<&'a str> for {n} {{
    fn from(text: &'a str) -> {n} {{
        {n}(text.to_string())
    }}
}}
impl<'a> From<&'a {n}> for {n} {{
    fn from(id: &'a {n}) -> {n} {{
        id.clone()
    }}
}}
impl PartialEq<str> for {n} {{
    fn eq(&self, other: &str) -> bool {{
        &self.0 == other
    }}
}}
impl PartialEq<String> for {n} {{
    fn eq(&self, other: &String) -> bool {{
        self.0 == *other
    }}
}}
impl Read for {n} {{
    fn read(v: &Value, m: &mut Mode) -> Option<{n}> {{
        Some({n}(Read::read(v, m)?))
    }}
}}
""")
ev=[vty[v].split('::')[-1] for _,v in events]
for n in [n for n in ev if n in types and types[n].get('webhook')]: pass
local=[n for n in types if types[n].get('webhook') and n in ev]
c=[n for n in closure(ROOTS+[n for n in ev if n not in local]+[a.split('::')[-1] for n in local for _,a in types[n]['variants']])]
ids=[];enums=[];objs=[]
for n in sorted(c):
    t=types[n]
    if t['kind']=='id': emit_id(n,ids)
    elif t['kind']=='str': emit_str(n,t,enums)
    elif t['kind']=='obj':
        emit_obj_enum(n,t,objs); emit_object(n,t,objs)
        if 'idt' in t: emit_json(n,objs)
    else:
        emit_struct(n,t,objs); emit_object(n,t,objs)
        if 'idt' in t or n in ('ApiErrors','Error','Event'): emit_json(n,objs)
def write(path,uses,items):
    text=''.join(items)
    lines=[u for u in uses if re.search(r'\b%s\b'%u.split('::')[-1],text)]
    open(path,'w').write(HEAD+''.join(f'use {u}\n' for u in lines)+'\n'+text)
T='rs_stripe_types::'
base=['std::collections::HashMap','std::convert::AsRef','std::convert::Infallible','std::fmt::Debug','std::fmt::Display','std::fmt::Formatter','std::json::Deserialize','std::json::JsonError','std::json::Serialize','std::json::Value','std::ops::Deref','std::str::FromStr',
 T+'Currency',T+'Cursor',T+'Expandable',T+'List',T+'Mode',T+'Object',T+'Read',T+'Timestamp',T+'field',T+'parsed',T+'tag']
for n in c:
    for _,x in types[n].get('fields',[]):
        for r in re.findall(r'[\w:]+',ty(x)):
            assert r in types or r in ('String','i64','u64','u32','u8','f64','bool','Option','Vec','Box','HashMap','Expandable','List','Timestamp','Currency','Value'),(n,r)
write(P+'rs_stripe_shared/src/ids.shiba',base,ids)
write(P+'rs_stripe_shared/src/enums.shiba',base,enums)
write(P+'rs_stripe_shared/src/objects.shiba',base+['pkg::ids::'+n for n in sorted(c) if types[n]['kind']=='id']+['pkg::enums::'+n for n in sorted(c) if types[n]['kind']=='str'],objs)
# webhook
w=[]
for n in sorted(local): emit_obj_enum(n,types[n],w)
pairs=[(k,v,vty[v].split('::')[-1]) for k,v in events]
seen={}
for k,v,t in pairs: seen[v]=t
w.append('/// The object of an event, by the event\'s type.\n#[derive(Debug, Clone)]\npub enum EventObject {\n'+''.join(f'    {v}(Box<{t}>)\n' for v,t in seen.items())+'    Unknown(Value)\n}\n')
def fn(v): return 'e'+re.sub(r'(?<!^)([A-Z])',r'_\1',v).lower()
w.append('impl EventObject {\n    pub(package) fn from_raw_data(typ: &str, data: Value) -> Option<EventObject> {\n        match typ {\n'+''.join(f'            "{k}" => Some(EventObject::{v}(Read::read(&data, &mut Mode::loose())?))\n' for k,v,_ in pairs)+'            _ => Some(EventObject::Unknown(data))\n        }\n    }\n}\n')
write(P+'rs_stripe_webhook/src/objects.shiba',base+['rs_stripe_shared::'+t for t in sorted(set(t for _,_,t in pairs)|set(ty(a) for n in local for _,a in types[n]['variants'])) if t not in local],w)
# currency
C=open(V+'async-stripe-types/src/currency.rs').read()
cur=re.findall(r'"(\w+)" => Ok\(Currency::(\w+)\)',C)
o=['#[derive(Debug, Clone, PartialEq, Eq, Hash)]\npub enum Currency {\n'+''.join(f'    {v}\n' for _,v in cur)+'    Unknown(String)\n}\n']
o.append('impl Currency {\n    pub fn as_str(&self) -> &str {\n        match self {\n'+''.join(f'            Currency::{v} => "{s}"\n' for s,v in cur)+'            Currency::Unknown(v) => v.as_str()\n        }\n    }\n}\n')
o.append('impl Display for Currency {\n    fn fmt(&self, f: &mut Formatter<\'_>) -> std::fmt::Result {\n        write!(f, "{}", format("{self:?}").to_ascii_lowercase())\n    }\n}\n')
o.append('impl FromStr for Currency {\n    type Err = Infallible\n\n    fn from_str(s: &str) -> Result<Currency, Infallible> {\n        Ok(\n            match s {\n'+''.join(f'                "{s}" => Currency::{v}\n' for s,v in cur)+'                other => Currency::Unknown(other.to_string())\n            },\n        )\n    }\n}\n')
open(P+'rs_stripe_types/src/currency.shiba','w').write(HEAD+'use std::convert::Infallible\nuse std::fmt::{Display, Formatter}\nuse std::str::FromStr\n\n'+''.join(o))
# names for lib.shiba
names=sorted(c)
lib=HEAD.replace('//','//!',1)
print(len(c),len(events),local,file=sys.stderr)
# what `stripe_checkout` re-exports
M=open(V+'async-stripe-checkout/src/mod.rs').read()
out=set()
for mod in re.findall(r'pub use stripe_shared::(\w+)::\*;',M):
    out|={n for n in c if types[n].get('file','').endswith('/'+mod+'.rs')}
CREATE=['CreateCheckoutSession', 'CreateCheckoutSessionLineItems', 'CreateCheckoutSessionLineItemsAdjustableQuantity', 'CreateCheckoutSessionLineItemsPriceData', 'CreateCheckoutSessionLineItemsPriceDataRecurring', 'CreateCheckoutSessionLineItemsPriceDataRecurringInterval', 'CreateCheckoutSessionLineItemsPriceDataTaxBehavior', 'ExpireCheckoutSession', 'ListLineItemsCheckoutSession', 'ProductData', 'RetrieveCheckoutSession']
# A glob of a module does not carry such re-exports on, so they are written here.
open(P+'rs_stripe_checkout/src/lib.shiba','w').write(HEAD+'//! The Rust crate `async-stripe-checkout` 1.0.0-rc.8 with its feature\n//! `checkout_session`.\n'+''.join(f'pub use pkg::checkout_session::{n}\n' for n in CREATE)+''.join(f'pub use rs_stripe_shared::{n}\n' for n in sorted(out)))
