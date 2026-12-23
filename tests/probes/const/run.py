#!/usr/bin/env python3
"""Constants, lengths and const arguments against recorded rustc verdicts.

    python3 run.py SHIBAC [--bless] [--only TEXT]

Each corpus.jsonl row is a program, what rustc 1.95 (edition 2024) said (`ok`
or its code) and, for `ok`, its output. The three counts may only fall:
`invalid_accepted` (rustc rejects, shibac runs it), `valid_rejected`, `wrong`
(both run it, output or exit differ; also a crash, a kill or a timeout).
"""
import concurrent.futures as cf, json, os, signal, subprocess, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
only = args[args.index('--only') + 1] if '--only' in args else ''
shibac = os.path.abspath(args[0])
rows = [json.loads(l) for l in open(HERE + '/corpus.jsonl')]
rows = [r for r in rows if only in r['name']]


def guarded(cmd, mb=3000, sec=60):
    with tempfile.TemporaryFile('w+') as out, tempfile.TemporaryFile('w+') as err:
        p = subprocess.Popen(cmd, start_new_session=True, stdout=out, stderr=err,
                             env=dict(os.environ, SHIBA_DAEMON='0', SHIBA_INCREMENTAL='0'))
        end = time.time() + sec
        while p.poll() is None:
            ps = subprocess.run(['ps', '-axo', 'pgid=,rss='], capture_output=True, text=True).stdout
            used = sum(int(l.split()[1]) for l in ps.splitlines() if l.split()[0] == str(p.pid))
            if used > mb * 1024 or time.time() > end:
                os.killpg(p.pid, signal.SIGKILL)
                p.wait()
                return 137, '', ''
            time.sleep(0.05)
        out.seek(0)
        err.seek(0)
        return p.returncode, out.read(), err.read()


def one(row):
    with tempfile.TemporaryDirectory() as d:
        path = d + '/x.shiba'
        open(path, 'w').write(row['shiba'])
        code, text, err = guarded([shibac, 'check', path])
        if code not in (0, 1) or 'internal compiler error' in text + err:
            return 'wrong'
        if code == 1:
            return 'valid_rejected' if row['rust'] == 'ok' else None
        if row['rust'] != 'ok':
            return 'invalid_accepted'
        code, text, _ = guarded([shibac, 'run', path])
        return None if code == row['exit'] and row['out'].strip() == text.strip() else 'wrong'


counts = dict(rows=len(rows), invalid_accepted=0, valid_rejected=0, wrong=0)
with cf.ThreadPoolExecutor(8) as pool:
    for row, kind in zip(rows, pool.map(one, rows)):
        if kind:
            counts[kind] += 1
            print(f"{kind}\t{row['name']}\trustc {row['rust']}")
text = ''.join(f'{k}={v}\n' for k, v in counts.items())
print(text, end='')
ratchet = HERE + '/ratchet.txt'
if '--bless' in args:
    open(ratchet, 'w').write(text)
elif not only:
    was = dict(l.strip().split('=') for l in open(ratchet))
    bad = counts['rows'] < int(was['rows']) or any(counts[k] > int(was[k]) for k in list(counts)[1:])
    sys.exit(bad)
