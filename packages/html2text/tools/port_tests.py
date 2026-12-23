import glob, os, re, sys
OUT = sys.argv[1]  # usage: port_tests.py <out.shiba> [html2text-0.16.7 dir]
if len(sys.argv) > 2:
    CRATE = sys.argv[2]
else:
    CARGO_HOME = os.environ.get('CARGO_HOME') or os.path.expanduser('~/.cargo')
    CRATE = glob.glob(os.path.join(CARGO_HOME, 'registry/src/*/html2text-0.16.7'))[0]
src = open(os.path.join(CRATE, 'src/tests.rs')).read()

def lit_end(s, i):
    """If s[i:] starts a string literal return (end, kind, text) else None."""
    m = re.match(r'(b?r)(#*)"', s[i:])
    if m:
        h = m.group(2)
        start = i + m.end()
        end = s.index('"' + h, start)
        return end + 1 + len(h), 'raw', s[start:end], h, m.group(1).startswith('b')
    m = re.match(r'(b?)"', s[i:])
    if m:
        j = i + m.end()
        out = []
        while s[j] != '"':
            if s[j] == '\\':
                if s[j+1] == '\n':
                    j += 2
                    while s[j] in ' \t\n':
                        j += 1
                    continue
                out.append(s[j:j+2]); j += 2
                if s[j-1] == 'u':
                    k = s.index('}', j); out.append(s[j:k+1]); j = k+1
                elif s[j-1] == 'x':
                    out.append(s[j:j+2]); j += 2
            else:
                out.append(s[j]); j += 1
        return j + 1, 'str', ''.join(out), '', m.group(1) == 'b'
    return None

def tokens_skip(s, i):
    """advance one char or one literal"""
    l = lit_end(s, i)
    if l:
        return l[0]
    if s[i] == "'" and re.match(r"'(\\.|[^\\'])'", s[i:]):
        return i + re.match(r"'(\\.|[^\\'])'", s[i:]).end()
    return i + 1

def match_brace(s, i):
    d = 0
    while True:
        c = s[i]
        if c in '({[': d += 1
        elif c in ')}]':
            d -= 1
            if d == 0: return i
        i = tokens_skip(s, i)

def split_top(s, sep):
    parts, d, cur, i = [], 0, 0, 0
    while i < len(s):
        c = s[i]
        if c in '({[': d += 1
        elif c in ')}]': d -= 1
        elif c == sep and d == 0:
            parts.append(s[cur:i]); cur = i + 1
        i = tokens_skip(s, i)
    parts.append(s[cur:])
    return parts

def strip_comments(s):
    out, i = [], 0
    while i < len(s):
        if s.startswith('//', i):
            while i < len(s) and s[i] != '\n': i += 1
            continue
        j = tokens_skip(s, i)
        out.append(s[i:j]); i = j
    return ''.join(out)

# find the tests
end_main = src.index('#[cfg(feature = "css")]\nmod css_tests')
tests = []
for m in re.finditer(r'((?:#\[cfg\([^\n]*\)\]\n)?)#\[test\]\nfn (\w+)\(\) \{', src):
    if m.start() > end_main and m.group(2) != 'test_issue_252':
        continue
    b = m.end() - 1
    e = match_brace(src, b)
    tests.append((m.group(2), src[b+1:e]))


def conv_lit(l, as_bytes_ok=True):
    end, kind, text, h, isb = l
    if kind == 'raw':
        return 'r%s"%s"%s' % (h, text, h)
    return '"%s"' % text

def unescape(text):
    out = bytearray(); i = 0
    while i < len(text):
        c = text[i]
        if c == '\\':
            d = text[i+1]
            if d == 'n': out += b'\n'; i += 2
            elif d == 't': out += b'\t'; i += 2
            elif d == 'r': out += b'\r'; i += 2
            elif d == '0': out += b'\0'; i += 2
            elif d == '\\': out += b'\\'; i += 2
            elif d == '"': out += b'"'; i += 2
            elif d == "'": out += b"'"; i += 2
            elif d == 'x': out.append(int(text[i+2:i+4], 16)); i += 4
            elif d == 'u':
                k = text.index('}', i); out += chr(int(text[i+3:k], 16)).encode('utf-8'); i = k + 1
            else: raise Exception('esc ' + d)
        else:
            out += c.encode('utf-8'); i += 1
    return out.decode('utf-8')

def esc(s):
    o = []
    for ch in s:
        if ch == '\n': o.append('\\n')
        elif ch == '\t': o.append('\\t')
        elif ch == '\r': o.append('\\r')
        elif ch == '"': o.append('\\"')
        elif ch == '\\': o.append('\\\\')
        elif ch == '\0': o.append('\\0')
        elif ord(ch) < 32 or ord(ch) >= 127: o.append('\\u{%x}' % ord(ch))
        else: o.append(ch)
    return '"' + ''.join(o) + '"'

def conv_expr(e):
    e = e.strip()
    if e.startswith('&'): e = e[1:]
    if e.endswith('[..]'): e = e[:-4]
    e = re.sub(r'\s*\.as_bytes\(\)$', '', e)
    l = lit_end(e, 0)
    if l and l[0] == len(e):
        if l[1] == 'str':
            return esc(unescape(l[2]))
        return conv_lit(l)
    return None

def conv_closure(c):
    c = c.strip()
    m = re.match(r'\|(\w+)\|\s*(.*)$', c, re.S)
    if not m: return None
    v, body = m.group(1), m.group(2).strip()
    if body.startswith('{'):
        body = body[1:-1].strip()
    body = body.replace('config::ImageRenderMode', 'ImageRenderMode')
    return 'fn(%s: Config<PlainDecorator>) -> Config<PlainDecorator> { %s }' % (v, body)

out = []
manual = []
for name, body in tests:
    body = strip_comments(body)
    stmts = [x.strip() for x in split_top(body.strip(), ';') if x.strip()]
    res = []
    ok = True
    for st in stmts:
        ml = re.match(r'let (\w+)(?:: &\[u8\])? = (.*)$', st, re.S)
        if ml and conv_expr(ml.group(2)) is not None:
            res.append('let %s = %s' % (ml.group(1), conv_expr(ml.group(2)))); continue
        m = re.match(r'(test_html\w*)\((.*)\)$', st, re.S)
        if not m:
            ok = False; break
        fn = m.group(1)
        args = split_top(m.group(2), ',')
        if args and not args[-1].strip(): args.pop()
        args = [a.strip() for a in args]
        conv = []
        for k, a in enumerate(args):
            ce = conv_expr(a)
            if ce is not None: conv.append(ce); continue
            if re.fullmatch(r'\d+', a): conv.append(a); continue
            if a.startswith('Error::'): conv.append(a); continue
            if a.startswith('|'):
                cc = conv_closure(a)
                if cc is None: ok = False; break
                conv.append(cc); continue
            ma = re.fullmatch(r'&?(\w+)(?:\.as_bytes\(\))?', a)
            if ma and ma.group(1) not in ('TrivialDecorator',):
                conv.append(ma.group(1)); continue
            if a in ('TrivialDecorator::new()', 'PlainDecorator::new()'):
                conv.append(a); continue
            ok = False; break
        if not ok: break
        if fn == 'test_html_conf_dec':
            dec = args[0].split('::')[0]
            conv = [c.replace('Config<PlainDecorator>', 'Config<%s>' % dec) for c in conv]
        res.append('%s(%s)' % (fn, ', '.join(conv)))
    if ok:
        out.append((name, res))
    else:
        manual.append(name)



# MULTILINE_CELLS const
mc = re.search(r'const MULTILINE_CELLS: &\[u8\] = (b"[^;]*");', src, re.S)
mcl = conv_expr(mc.group(1))

HEAD = """// ! Generated by tools/port_tests.py from html2text 0.16.7 `src/tests.rs`: every `#[test]` outside
// ! the css modules that does not use `RichDecorator`/`from_read_rich` (skipped: test_links_footnotes_rich,
// ! test_read_rich, test_read_rich_nodecorate, test_pre_rich: Rich; test_serialise_full: DOM serialisation, not
// ! ported), the plain calls converted mechanically and the others by hand (the appendix of the script).
use pkg::Config
use pkg::Elem
use pkg::Error
use pkg::ImageRenderMode
use pkg::Line
use pkg::Piece
use pkg::PlainDecorator
use pkg::TextDecorator
use pkg::TrivialDecorator
use pkg::config::plain
use pkg::config::with_decorator
use pkg::from_read
use pkg::from_read_with_decorator
use pkg::parse
use pkg::style::WhiteSpace

const MULTILINE_CELLS: &str = %s

fn assert_eq_str(a: &str, b: &str) {
    if a != b {
        println("<<<\\n{a}===\\n{b}>>>")
        panic("text differs")
    }
}

fn test_html(input: &str, expected: &str, width: usize) {
    let output = from_read(input.as_bytes(), width).unwrap()
    assert_eq_str(&output, expected)
}

fn test_html_conf<F>(input: &str, expected: &str, width: usize, conf: F) where F: Fn(Config<PlainDecorator>) -> Config<PlainDecorator> {
    let result = conf(plain()).string_from_read(input.as_bytes(), width).unwrap()
    assert_eq_str(&result, expected)
}

fn test_html_conf_dec<D, F>(decorator: D, input: &str, expected: &str, width: usize, conf: F) where D: TextDecorator, F: Fn(Config<D>) -> Config<D> {
    let result = conf(with_decorator(decorator)).string_from_read(input.as_bytes(), width).unwrap()
    assert_eq_str(&result, expected)
}

fn test_html_maxwrap(input: &str, expected: &str, width: usize, wrap_width: usize) {
    test_html_conf(
        input,
        expected,
        width,
        fn(conf: Config<PlainDecorator>) -> Config<PlainDecorator> { conf.max_wrap_width(wrap_width) },
    )
}

fn test_html_err_conf<F>(input: &str, expected: Error, width: usize, conf: F) where F: Fn(Config<PlainDecorator>) -> Config<PlainDecorator> {
    match conf(plain()).string_from_read(input.as_bytes(), width) {
        Err(e) => assert_eq(e, expected)
        Ok(text) => panic(&format("Expected error, got: [[{text}]]"))
    }
}

fn test_html_err(input: &str, expected: Error, width: usize) {
    test_html_err_conf(input, expected, width, fn(c: Config<PlainDecorator>) -> Config<PlainDecorator> { c })
}

fn test_html_decorator<D>(input: &str, expected: &str, width: usize, decorator: D) where D: TextDecorator {
    let output = from_read_with_decorator(input.as_bytes(), width, decorator).unwrap()
    assert_eq_str(&output, expected)
}

""" % mcl

def ind(stmt):
    return '    ' + stmt

parts = [HEAD]
auto_names = set()
for name, res in out:
    auto_names.add(name)
    parts.append('#[test]\nfn %s() {\n%s\n}\n' % (name, '\n'.join(ind(r) for r in res)))

APPX = open(__file__.replace('port_tests.py', 'port_tests_appendix.shiba')).read()
body93 = dict(tests)['test_issue_93_x']
arr = re.search(r'let data = \[(.*?)\];', body93, re.S).group(1)
APPX = APPX.replace('@@DATA93@@', ' '.join(arr.split()).rstrip(','))
parts.append(APPX)
open(OUT, 'w').write('\n'.join(parts))
print('auto', len(out), 'manual', manual, file=sys.stderr)
