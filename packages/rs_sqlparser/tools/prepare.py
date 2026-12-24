"""Prepare sqlparser's source for `shibac import`: no tests, three dialects,
macros expanded, `Visit` written out.

Usage: prepare.py CRATE_DIR NEW_DIR. After the import, each statement that is only a
`write_char` call was made a `let _ =`, and the licence headers were added."""
import re,os,shutil,sys
if len(sys.argv)!=3: sys.exit(__doc__)
src,dst=sys.argv[1:3]
if os.path.exists(dst): sys.exit(dst+' exists')
shutil.copytree(src,dst); R=dst+'/src/'
KEEP={'AnsiDialect','GenericDialect','PostgreSqlDialect'}
def skip(s,i):
    """Past the string, char or comment at i, or None."""
    if s.startswith('//',i):
        j=s.find('\n',i); return len(s) if j<0 else j
    if s.startswith('/*',i):
        d=1;i+=2
        while d:
            a=s.find('/*',i);b=s.find('*/',i)
            if 0<=a<b: d+=1;i=a+2
            else: d-=1;i=b+2
        return i
    m=re.compile(r'(?:b|c)?r(#*)"').match(s,i)
    if m and not (i and (s[i-1].isalnum() or s[i-1]=='_')): return s.index('"'+m[1],m.end())+1+len(m[1])
    if s[i]=='"':
        i+=1
        while s[i]!='"': i+=2 if s[i]=='\\' else 1
        return i+1
    if s[i]=="'":
        m=re.compile(r"'(\\u\{[^}]*\}|\\x..|\\.|[^\\'])'").match(s,i)
        if m: return m.end()
    return None
def close(s,i):
    """Past the bracket that closes the one at i."""
    d=0
    while True:
        j=skip(s,i)
        if j is not None: i=j; continue
        if s[i] in '([{': d+=1
        elif s[i] in ')]}':
            d-=1
            if d==0: return i+1
        i+=1
def item_end(s,i):
    """Past the item at i: its `;` or its `{}`; attributes and comments first."""
    m=re.compile(r"\s*(#\[[^\]]*\]\s*)*(pub(\([^)]*\))?\s+)?use\s").match(s,i)
    if m: return s.index(';',i)+1
    if s[:i].rsplit('\n',1)[-1].startswith('impl'): return close(s,s.index('\n{',i)+1) if 'where' in s[i:s.index('{',i)] else close(s,s.index('{',i))
    while True:
        j=skip(s,i)
        if j is not None: i=j; continue
        if s[i]=='#' and s[i+1]=='[': i=close(s,i+1); continue
        if s[i] in '([': i=close(s,i); continue
        if s[i]=='{':
            i=close(s,i); return i
        if s[i] in ';,': return i+1
        i+=1
def split(s,sep=','):
    out=[];a=i=0
    while i<len(s):
        j=skip(s,i)
        if j is not None: i=j; continue
        if s[i] in '([{': i=close(s,i); continue
        if s[i]=='<': # generics in types only
            d=0
            while True:
                if s[i]=='<': d+=1
                elif s[i]=='>' and s[i-1]!='-':
                    d-=1
                    if d==0: break
                i+=1
        if s[i]==sep: out.append(s[a:i]); a=i+1
        i+=1
    out.append(s[a:]); return [x for x in out if x.strip()]
def macro(s,name,f):
    out=[];i=0
    while i<len(s):
        j=skip(s,i)
        if j is not None: out.append(s[i:j]); i=j; continue
        if s.startswith(name+'!',i) and not (i and (s[i-1].isalnum() or s[i-1]=='_')):
            k=i+len(name)+1
            while s[k].isspace(): k+=1
            e=close(s,k); out.append(f(s[k+1:e-1])); i=e; continue
        out.append(s[i]); i+=1
    return ''.join(out)
def strip_noise(s):
    """Without comments (docs are in the crate) so that later steps are simple."""
    out=[];i=0
    while i<len(s):
        if s.startswith('//',i) or s.startswith('/*',i):
            j=skip(s,i); i=j; continue
        j=skip(s,i)
        if j is not None: out.append(s[i:j]); i=j; continue
        out.append(s[i]); i+=1
    return re.sub(r'\n[ \t]*(?=\n)','',''.join(out))
def cut(s,pat):
    while True:
        m=re.search(pat,s)
        if not m: return s
        s=s[:m.start()]+s[item_end(s,m.end()):]
def variants(kind,body,named_prefix):
    pass
def fields(body,named):
    out=[]
    for n,f in enumerate(split(body)):
        with_=re.search(r'visit\(\s*with\s*=\s*"(\w+)"',f)
        f=re.sub(r'#\[(?:[^\[\]]|\[[^\]]*\])*\]','',f).strip()
        if named:
            m=re.match(r'(?:pub(?:\([^)]*\))?\s+)?((?:r#)?\w+)\s*:\s*(.*)',f,re.S); out.append((m[1],m[2].strip(),with_ and with_[1]))
        else: out.append((str(n),re.sub(r'^pub\s+','',f),with_ and with_[1]))
    return out
def hooks(w,arg): return ('visitor.pre_%s(%s)?;'%(w,arg),'visitor.post_%s(%s)?;'%(w,arg)) if w else ('','')
def visit_impl(attrs,kind,name,gen,body):
    w=re.search(r'visit\(\s*with\s*=\s*"(\w+)"',attrs); pre,post=hooks(w and w[1],'self'); L=[]
    call='crate::ast::Visit::visit(%s, visitor)?;'
    if kind=='struct':
        named=body.startswith('{')
        for f,ty,w in fields(body[1:-1],named) if body else []:
            if named and w and re.match(r'Option\s*<',ty):
                a,b=hooks(w,'value'); L.append('if let Some(value) = &self.%s { %s %s %s }'%(f,a,call%'value',b))
            else:
                a,b=hooks(w,'&self.'+f); L.append(a+call%('&self.'+f)+b)
    else:
        arms=[]
        for v in split(body[1:-1]):
            v=re.sub(r'^\s*(#\[(?:[^\[\]]|\[[^\]]*\])*\]\s*)+','',v).strip()
            m=re.match(r'(\w+)\s*(.*)',v,re.S); n,rest=m[1],m[2].strip()
            if rest.startswith('='): rest=''
            if not rest: arms.append('Self::%s => {}'%n); continue
            named=rest[0]=='{'; fs=fields(rest[1:close(rest,0)-1],named); inner=''
            for f,ty,w in fs:
                b=f if named else '_%s'%f; x,y=hooks(w,b); inner+=x+call%b+y
            names=', '.join(f if named else '_%s'%f for f,_,_ in fs)
            arms.append('Self::%s %s => { %s }'%(n,('{ %s }' if named else '(%s)')%names,inner))
        L.append('match self { %s }'%',\n'.join(arms))
    params=[re.match(r'\w+',p.strip())[0] for p in split(gen[1:-1])] if gen else []
    g1='<%s>'%', '.join(p.strip()+(' + ' if ':' in p else ': ')+'crate::ast::Visit' for p in split(gen[1:-1])) if gen else ''
    g2='<%s>'%', '.join(params) if gen else ''
    return '\nimpl%s crate::ast::Visit for %s%s {\nfn visit<V: crate::ast::Visitor>(&self, visitor: &mut V) -> core::ops::ControlFlow<V::Break> {\n%s\n%s\n%s\ncore::ops::ControlFlow::Continue(())\n}\n}\n'%(g1,name,g2,pre,'\n'.join(L),post)
V=re.compile(r'#\[cfg_attr\(\s*feature = "visitor",\s*derive\(Visit, VisitMut\)(,\s*visit\([^)]*\))?\s*\)\]')
count=0
def visits(s):
    global count
    out='';p=0
    for m in V.finditer(s):
        i=m.end(); attrs=m[1] or ''
        while True:
            while s[i].isspace(): i+=1
            if s[i]=='#': e=close(s,i+1); attrs+=s[i:e]; i=e
            else: break
        # attributes before the derive count too
        h=re.compile(r'pub\s+(struct|enum)\s+(\w+)\s*(<[^{(;]*>)?\s*').match(s,i)
        assert h,(s[i:i+80],)
        k=h.end(); body=s[k:close(s,k)] if s[k] in '{(' else ''
        end=item_end(s,i) if s[k]!='(' else s.index(';',k)+1
        out+=s[p:end]+visit_impl(attrs,h[1],h[2],h[3],body); p=end; count+=1
    return out+s[p:]
snow=strip_noise(open(R+'dialect/snowflake.rs').read())
stage='\n'.join(snow[i:close(snow,snow.index('{',i))] for i in (snow.index('pub fn parse_%s('%n) for n in ('stage_name_identifier','snowflake_stage_name')))
for d in os.listdir(R+'dialect'):
    if d not in('ansi.rs','generic.rs','postgresql.rs','mod.rs'): os.remove(R+'dialect/'+d)
for f in ('test_utils.rs',): os.remove(R+f)
for base,_,fs in os.walk(R):
    for f in fs:
        p=os.path.join(base,f); rel=p[len(R):]; s=open(p).read()
        s=strip_noise(s)
        s=cut(s,r'#\[cfg\(test\)\]')
        s=cut(s,r'#\[cfg\(not\(feature = "std"\)\)\]')
        for x in ('serde','bigdecimal','derive-dialect','json_example'): s=cut(s,r'#\[cfg\(feature = "%s"\)\]'%x)
        s=re.sub(r'#\[cfg\((not\(feature = "(bigdecimal|derive-dialect)"\)|feature = "(std|visitor)")\)\]\s*','',s)
        def is_(b,obj):
            a=re.sub(r'\s+',' ',b).strip(); who,tys=a.split(' is ')
            ts=[t.strip().rstrip(',') for t in tys.split('|')]; ts=[t for t in ts if t in KEEP]
            return '('+(' || '.join('%s%s.is::<%s>()'%(who,obj,t) for t in ts) or 'false')+')'
        if rel=='dialect/mod.rs':
            s=re.sub(r'#\[macro_export\]\s*(?=macro_rules!)','',s)
            s=cut(s,r'(?=macro_rules! dialect_)'); s=cut(s,r'(?=pub use test_utils)')
            s='\n'.join(l for l in s.split('\n') if not re.match(r'\s*(pub )?(mod|use) (self::)?(bigquery|clickhouse|databricks|duckdb|hive|mssql|mysql|oracle|redshift|snowflake|spark|sqlite|teradata)\b',l))
        s=macro(s,'dialect_of',lambda b:is_(b,'.dialect')); s=macro(s,'dialect_is',lambda b:is_(b,''))
        s=macro(s,'debug',lambda b:'{}')
        s=re.sub(r'use log::debug;\n','',s)
        if rel.startswith('parser/'):
            s=cut(s,r'(?=macro_rules! parser_err)'); s=s.replace('use crate::parser_err;','')
            s=macro(s,'parser_err',lambda b:(lambda a:'crate::parser::parser_error(%s, %s)'%(a[0].strip(),re.sub(r'peek_token_ref\(\)$','peek_token_ref()',a[1].strip())))(split(b)))
        if rel=='keywords.rs':
            m=re.search(r'define_keywords!\(',s); e=close(s,m.end()-1); ks=[]
            for k in split(s[m.end():e-1]):
                k=re.sub(r'\s+','',k); n,_,t=k.partition('='); ks.append((n,t or '"%s"'%n))
            s=s[:m.start()]+s[e:].lstrip(';'); s=cut(s,r'(?=macro_rules! kw_def)'); s=cut(s,r'(?=macro_rules! define_keywords)')
            s+='\n#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]\npub enum Keyword {\nNoKeyword,\n'+''.join(n+',\n' for n,_ in ks)+'}\n'
            s+='pub const ALL_KEYWORDS_INDEX: &[Keyword] = &[\n'+''.join('Keyword::%s,\n'%n for n,_ in ks)+'];\n'
            s+='pub const ALL_KEYWORDS: &[&str] = &[\n'+''.join(t+',\n' for _,t in ks)+'];\n'
            s+='impl crate::ast::Visit for Keyword {\nfn visit<V: crate::ast::Visitor>(&self, _visitor: &mut V) -> core::ops::ControlFlow<V::Break> {\ncore::ops::ControlFlow::Continue(())\n}\n}\n'
            s+='impl core::fmt::Display for Keyword {\nfn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {\nlet at = *self as usize;\nf.write_str(if at == 0 { "NoKeyword" } else { ALL_KEYWORDS[at - 1] })\n}\n}\n'
        if rel=='ast/visitor.rs':
            s=cut(s,r'(?=macro_rules! visit_noop)'); s=cut(s,r'(?=visit_noop!\()')
            s+=''.join('\nimpl Visit for %s {\nfn visit<V: Visitor>(&self, _visitor: &mut V) -> ControlFlow<V::Break> {\nControlFlow::Continue(())\n}\n}\n'%t for t in 'u8 u16 u32 u64 i8 i16 i32 i64 char bool String'.split())
        s=re.sub(r'#\[cfg_attr\(\s*feature = "(serde|recursive-protection|json_example)",(?:[^\[\]]|\[[^\]]*\])*?\)\]\s*','',s)
        for d in 'BigQuery ClickHouse Databricks DuckDb Hive MsSql MySql Oracle Redshift RedshiftSql Snowflake Spark SparkSql SQLite Teradata'.split(): s=re.sub(r'(?<=[{,\s])%sDialect,\s*|,\s*%sDialect(?=\s*\})'%(d,d),'',s) if rel!='dialect/mod.rs' else s
        s=re.sub(r'\n[^\n]*=> Some\(Box::new\((?!Ansi|Generic|Postgre)\w+( \{\})?\)\),','',s); s=re.sub(r'\s*dialect::HiveDialect,','',s)
        # Shiba forms of what has no direct translation.
        s=s.replace('f.write_fmt(format_args!(','f.write_fmt(FORMAT_ARGS(').replace('format_args!','format!').replace('FORMAT_ARGS(','format_args!(')
        while 'f.write_fmt(format_args!(' in s:
            a=s.index('f.write_fmt(format_args!('); k=a+len('f.write_fmt(format_args!'); e=close(s,k)
            s=s[:a]+'write!(f, '+s[k+1:e]+s[s.index(')',e)+1:]
        def one(a,b):
            nonlocal_s[0]=nonlocal_s[0].replace(a,b,1) if a in nonlocal_s[0] else sys.exit(rel+': '+a)
        nonlocal_s=[s]
        if rel=='parser/mod.rs':
            one('pub struct Parser<','fn parser_error<T>(message: impl fmt::Display, at: impl fmt::Display) -> Result<T, ParserError> {\nErr(ParserError::ParserError(format!("{message}{at}")))\n}\npub struct Parser<')
        if rel=='parser/mod.rs':
            one('match <[MatchRecognizePattern; 1]>::try_from(patterns) {\n            Ok([pattern]) => Ok(pattern),\n            Err(patterns) => Ok(MatchRecognizePattern::Concat(patterns)),\n        }','if patterns.len() == 1 {\n            return Ok(patterns.remove(0));\n        }\n        Ok(MatchRecognizePattern::Concat(patterns))')
        if rel=='parser/mod.rs':
            t=nonlocal_s[0]+'\n'+stage.replace('pub fn','fn')+'\n'
            t=t.replace('ParserError::TokenizerError(s) => s,\n                ParserError::ParserError(s) => s,','ParserError::TokenizerError(s) => s.as_str(),\n                ParserError::ParserError(s) => s.as_str(),')
            t,n=re.subn(r"as \{\}: \{e\}\{loc\}\",\s*core::any::type_name::<T>\(\)",'as a number: {e}{loc}"',t); assert n==1
            nonlocal_s[0]=t
        if rel=='tokenizer.rs':
            t=nonlocal_s[0]; t=t.replace('use core::num::NonZeroU8;','').replace('Many(NonZeroU8)','Many(u8)')
            t,n=re.subn(r'let Some\(num_quote_chars\) = NonZeroU8::new\(3\) else \{[^}]*\};','let num_quote_chars = 3u8;',t); assert n==1
            t=t.replace('num_quote_chars.get()','num_quote_chars').replace('count.get()','count'); nonlocal_s[0]=t
        if rel=='display_utils.rs':
            one('write!(Indent(f), "{:#}", self.0)','let _ = write!(Indent(f), "{:#}", self.0);\n Ok(())')
        if rel=='dialect/mod.rs':
            nonlocal_s[0]=re.sub(r'\bp!\((\w+)\)',r'self.prec_value(Precedence::\1)',cut(nonlocal_s[0],r'(?=macro_rules! p )'))
        if rel=='ast/mod.rs':
            one('pub use visitor::*;','pub use visitor::*;\npub use crate::ast::helpers::attached_token::AttachedToken;'); one('attached_token::AttachedToken,','')
            nonlocal_s[0]=cut(cut(nonlocal_s[0],r'impl<T> core::iter::FusedIterator'),r'impl<T> core::iter::ExactSizeIterator')
            one('Many(<Vec<T> as IntoIterator>::IntoIter)','Many(std::vec::IntoIter<T>)')
        if rel=='ast/comments.rs': nonlocal_s[0]=cut(nonlocal_s[0],r'impl From<Comments>')
        if rel=='ast/value.rs':
            one('#[derive(Debug, Clone, Eq)]','#[derive(Debug, Clone)]'); one('impl PartialEq for ValueWithSpan','impl Eq for ValueWithSpan {}\nimpl PartialEq for ValueWithSpan')
        if rel=='dialect/mod.rs':
            one('use core::any::{Any, TypeId};',''); one('Debug + Any','Debug'); one('fn dialect(&self) -> TypeId {\n        self.type_id()\n    }','fn kind(&self) -> DialectKind {\n        DialectKind::Other\n    }')
            nonlocal_s[0]=cut(nonlocal_s[0],r'impl dyn Dialect')
            nonlocal_s[0]+='\n#[derive(Debug, Clone, Copy, PartialEq, Eq)]\npub enum DialectKind {\nAnsi,\nGeneric,\nPostgreSql,\nOther,\n}\n'
        if rel.startswith('dialect/') and rel!='dialect/mod.rs':
            n={'ansi':'Ansi','generic':'Generic','postgresql':'PostgreSql'}[rel[8:-3]]
            one('impl Dialect for %sDialect {'%n,'impl Dialect for %sDialect {\nfn kind(&self) -> crate::dialect::DialectKind {\ncrate::dialect::DialectKind::%s\n}\n'%(n,n))
        if rel=='tokenizer.rs':
            one('fn from((line, column): (u64, u64)) -> Self {\n        Self { line, column }','fn from(at: (u64, u64)) -> Self {\n        Self { line: at.0, column: at.1 }')
            one("struct Unescape<'a: 'b, 'b> {\n    chars: &'b mut State<'a>,\n}\nimpl<'a: 'b, 'b> Unescape<'a, 'b> {\n    fn new(chars: &'b mut State<'a>) -> Self {\n        Self { chars }\n    }\n    fn unescape(mut self) -> Option<String> {","struct Unescape;\nimpl Unescape {\n    fn unescape(chars: &mut State<'_>) -> Option<String> {")
            one('Unescape::new(chars).unescape()','Unescape::unescape(chars)')
            t=nonlocal_s[0]; i=t.index('impl Unescape {'); j=close(t,i+len('impl Unescape ')); b=t[i:j]
            b=b.replace('&mut self',"chars: &mut State<'_>").replace('self.chars','chars')
            b=re.sub(r'self\.(\w+)((?:::<\w+>)?)\(\)',r'Self::\1\2(chars)',b); b=re.sub(r'self\.(\w+)\(',r'Self::\1(chars, ',b)
            nonlocal_s[0]=t[:i]+b+t[j:]
        s=nonlocal_s[0]
        s=re.sub(r'\.is::<(\w+)Dialect>\(\)',r'.kind() == crate::dialect::DialectKind::\1',s)
        s=re.sub(r'\balloc::','std::',s); s=re.sub(r'\bsqlparser::','crate::',s)
        s=s.replace('crate::dialect::parse_snowflake_stage_name(','crate::parser::parse_snowflake_stage_name(')
        s=visits(s)
        s=re.sub(r'#\[cfg_attr\(\s*feature = "visitor",(?:[^\[\]]|\[[^\]]*\])*?\)\]\s*','',s)
        s=re.sub(r'#\[cfg_attr\(\s*docsrs(?:[^\[\]]|\[[^\]]*\])*?\)\]\s*','',s)
        s=re.sub(r'use sqlparser_derive::[^;]*;|use serde::[^;]*;|use recursive::[^;]*;|use bigdecimal::[^;]*;|extern crate \w+( as \w+)?;|#!\[[^\n]*\]|#\[macro_use\]|pub mod test_utils;|#\[doc\(hidden\)\]','',s)
        if rel=='ast/mod.rs': s=re.sub(r'pub use visitor::\*;|pub use visitor::\{[^}]*\};','pub use visitor::*;',s)
        open(p,'w').write(s)
print(count,'Visit impls')
t=open(dst+'/Cargo.toml').read(); i=t.index('[features]'); open(dst+'/Cargo.toml','w').write(t[:i]+'[features]\n\n[lib]\nname = "sqlparser"\npath = "src/lib.rs"\n')
