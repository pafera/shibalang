#!/usr/bin/env python3
"""Run the region probes. `run.py NAME=BIN[:MODE] ... [--rust] [--only GLOB] > RESULTS.tsv`

A BIN is a shibac; MODE is SHIBA_REGIONS for it. Each `fn` whose name matches
its directory's pattern is one program: the file's other lines, the probe
functions it calls, and itself. Verdicts: ok | region:CODES | other:CODES | crash.
A verdict counts the errors on the probe's own lines and its callees' lines.
"""
import concurrent.futures as cf, fnmatch, glob, json, os, re, shutil, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
PAT = {'adv': r'[rk]\d+', 'closure_results': r'[abcdfh]\d+', 'misc': r'(?:r|k|o|c|e|m|[abcd])\d*', 'open': None, 'gaps': r'[rk]\d+'}
SHIBA = {'E0802', 'E0803', 'E0804', 'E0805', 'E0810', 'E0747', 'E0748'}
RUST = {'E0597', 'E0499', 'E0502', 'E0503', 'E0505', 'E0506', 'E0515', 'E0521', 'E0716', 'E0310', 'E0311', 'E0373',
        'E0700', 'E0621', 'E0713', 'E0477', 'E0478', 'E0491', 'E0309', 'E0195', 'E0501', 'E0712', 'LIFETIME'}
# Programs whose label the name does not give.
SOUND = {'open/where_bound_ok', 'closure_results/c1:c10', 'closure_results/c1:c11', 'adv/q1:r7', 'adv/q2:r16'}


def programs():
    for d, pat in PAT.items():
        for f in sorted(glob.glob(f'{HERE}/{d}/*.shiba')):
            name = f'{d}/{os.path.basename(f)[:-6]}'
            text = open(f).read()
            if pat is None:
                kind = 'k' if name in SOUND else 'r'
                yield name, kind, text, 1
                continue
            text = re.sub(r'(?ms)^fn main\b.*', '', text).rstrip() + '\n'
            lines = text.split('\n')
            fns = {}
            for line in lines:
                m = re.match(r'fn (%s)\b' % pat, line)
                if m: fns[m.group(1)] = line
            base = [l for l in lines if l not in set(fns.values())] + ['fn main() {}']
            for fn, line in fns.items():
                need, work = [], [line]
                while work:
                    for o, l in fns.items():
                        if l not in need and l != line and re.search(r'\b%s\b(?!:)' % o, work[0]):
                            need.append(l); work.append(l)
                    work.pop(0)
                body = base + need + [line]
                key = f'{name}:{fn}'
                if d in ('adv', 'gaps'): kind = 'r' if fn[0] == 'r' and key not in SOUND else 'k'
                elif d == 'closure_results': kind = 'k' if key in SOUND else 'r'
                else: kind = 'r' if name == 'misc/n1' else 'k'
                yield key, kind, '\n'.join(body), 1


def shiba(binary, mode, text, first):
    d = tempfile.mkdtemp(prefix='probe')
    try:
        open(d + '/a.shiba', 'w').write(text)
        env = dict(os.environ, SHIBA_INCREMENTAL='0', SHIBA_IGNORE_PIN='1')
        env.pop('SHIBA_REGIONS', None)
        if mode: env['SHIBA_REGIONS'] = mode
        p = subprocess.run([binary, 'check', '--diag', 'json', d + '/a.shiba'], capture_output=True, text=True, env=env)
    finally:
        shutil.rmtree(d)
    if p.returncode not in (0, 1): return 'crash'
    codes = set()
    for x in p.stdout.split('\n'):
        if x.startswith('{'):
            x = json.loads(x)
            if x.get('severity') == 'error': codes.add(x['code'])
    return verdict(codes, SHIBA)


def verdict(codes, region):
    if not codes: return 'ok'
    other = codes - region
    return ('other:' if other else 'region:') + ','.join(sorted(codes))


IMPORTS = {'HashMap': 'std::collections::HashMap', 'HashSet': 'std::collections::HashSet', 'BTreeMap': 'std::collections::BTreeMap',
           'Rc': 'std::rc::Rc', 'RefCell': 'std::cell::RefCell', 'Cell': 'std::cell::Cell', 'Arc': 'std::sync::Arc',
           'Mutex': 'std::sync::Mutex', 'Display': 'std::fmt::Display', 'Debug': 'std::fmt::Debug', 'thread': 'std::thread',
           'VecDeque': 'std::collections::VecDeque', 'Cow': 'std::borrow::Cow'}


def close(t, i):
    """The index after the bracket that closes the one at `i`."""
    n = 0
    s = None
    while i < len(t):
        c = t[i]
        if s:
            if c == '\\': i += 1
            elif c == s: s = None
        elif c == '"': s = c
        elif c in '([{': n += 1
        elif c in ')]}':
            n -= 1
            if n == 0: return i + 1
        i += 1
    raise ValueError('unbalanced')


def to_rust(t):
    out, i = '', 0
    for m in iter(lambda: re.compile(r'\bfn\s*\(').search(t, i), None):
        end = close(t, m.end() - 1)
        rest = re.match(r'\s*(->\s*(?:[^{};()=]|\([^()]*\))+?)?\s*\{', t[end:])
        before = t[:m.start()].rstrip()
        is_type = re.search(r'(->|<|\bas|type \w+ =)$', before)
        out += t[i:m.start()]
        if rest and not is_type:
            args = to_rust(t[m.end():end - 1])
            out += '|' + args + '|' + (' ' + rest.group(1) + ' ' if rest.group(1) else ' ')
            i = end + rest.end() - 1
        else:
            out += 'fn(' ; i = m.end()
        continue
    return out + t[i:]


def rust_source(t):
    t = re.sub(r'(?m)^\s*//.*$', '', t)
    t = to_rust(t)
    t = re.sub(r'(?<![\w!.:])(println|print|format|panic|assert|assert_eq|eprintln)\(', r'\1!(', t)
    t = re.sub(r'(:|\+)\s*Static\b', r"\1 'static", t)
    # A trait's bodiless method, a `use`, and a top-level `static`/`const` need `;`.
    o, i = '', 0
    for m in re.finditer(r'(?m)^(?:pub )?trait [^{]*\{', t):
        end = close(t, m.end() - 1)
        body = t[m.end():end - 1]
        body = re.sub(r'((?:fn|type) [^{};]*?)(?=\s*(?:\n|$))', lambda x: x.group(1).rstrip() + ';', body.strip())
        o += t[i:m.end()] + ' ' + body + ' }'
        i = end
    t = o + t[i:]
    t = re.sub(r'(?m)^((?:use|static|const|type) .*[^;\n{])$', r'\1;', t)
    t = re.sub(r'(?m)^(struct \w+(?:<[^>]*>)?\s*(?:\([^;\n]*\))?)$', r'\1;', t)
    extra = ''.join(f'use {p};\n' for n, p in IMPORTS.items()
                    if re.search(r'(?<![\w:.])%s\b' % n, t) and not re.search(r'(?m)^use [^;]*\b%s\b' % n, t))
    return '#![allow(warnings)]\n' + extra + t


def rust(text):
    try: src = rust_source(text)
    except ValueError as e: return 'other:translate'
    d = tempfile.mkdtemp(prefix='probe')
    try:
        open(d + '/a.rs', 'w').write(src)
        p = subprocess.run(['rustc', '--edition', '2024', '--emit', 'metadata', '--error-format', 'json', '-o', d + '/a.meta', d + '/a.rs'],
                           capture_output=True, text=True)
    finally:
        shutil.rmtree(d)
    codes = set()
    for x in p.stderr.split('\n'):
        if x.startswith('{'):
            x = json.loads(x)
            if x['level'] != 'error' or x['message'].startswith('aborting'): continue
            m = x['message']
            life = re.search(r'lifetime may not live|not general enough|one type is more general|borrowed data escapes|lifetime `|outlive', m) \
                or 'one type is more general' in str(x.get('children')) or (x['code'] or {}).get('code') == 'E0308' and 'more general' in x['rendered']
            codes.add('LIFETIME' if life else x['code']['code'] if x['code'] else 'SYNTAX')
    return verdict(codes, RUST)


def main():
    cols, use_rust, only, gate = [], False, '*', False
    args = iter(sys.argv[1:])
    for a in args:
        if a == '--rust': use_rust = True
        elif a == '--gate': gate = True
        elif a == '--only': only = next(args)
        elif a == '--show-rust': k = next(args); print(rust_source([p for p in programs() if p[0] == k][0][2])); return
        else:
            n, b = a.split('=', 1)
            drive, b = os.path.splitdrive(b)  # `C:` on Windows is not a MODE
            b, _, mode = b.partition(':')
            b = drive + b
            cols.append((n, os.path.expanduser(b), mode))
    jobs = [p for p in programs() if fnmatch.fnmatch(p[0], only)]

    def one(p):
        key, kind, text, first = p
        row = [shiba(b, m, text, first) for _, b, m in cols]
        if use_rust: row.append(rust(text))
        return [key, {'r': 'unsound', 'k': 'sound'}[kind]] + row

    print('\t'.join(['program', 'label'] + [c[0] for c in cols] + (['rustc'] if use_rust else [])))
    with cf.ThreadPoolExecutor(5) as ex:
        for r in ex.map(one, jobs):
            # `--gate`: only the programs the last column disagrees on with the label.
            if not gate or (r[1] == 'sound') != (r[-1] == 'ok'): print('\t'.join(r), flush=True)


main()
