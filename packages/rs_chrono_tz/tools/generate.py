"""Write the zones of chrono-tz as shiba source: generate.py CRATE_DIR.

Reads src/prebuilt/timezones.rs of the crate, writes src/zones.txt, src/tz.shiba and
one module for each area. Run `shibac fmt` afterwards."""
import os, re, sys

if len(sys.argv) != 2:
    sys.exit(__doc__)
rust = open(sys.argv[1] + '/src/prebuilt/timezones.rs').read()
version = re.search(r'IANA_TZDB_VERSION: &str = "(\w+)"', open(sys.argv[1] + '/src/prebuilt/directory.rs').read())[1]
out = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'src')

SPAN = r'FixedTimespan \{\s*utc_offset: (-?\d+),\s*dst_offset: (-?\d+),\s*name: (?:None|Some\("([^"]*)"\)),?\s*\}'
spans = {}
body = rust[rust.index('impl TimeSpans for Tz'):]
for m in re.finditer(r'Tz::(\w+) => \{\s*const REST: [^=]*= &\[(.*?)\n                \];\s*FixedTimespanSet \{\s*first: ' + SPAN, body, re.S):
    first = tuple(part or '' for part in m.groups()[2:])
    rest = re.findall(r'\((-?\d+), ' + SPAN + r'\)', m[2])
    assert m[2].count('FixedTimespan {') == len(rest)
    spans[m[1]] = [first] + rest
texts = {v: n for n, v in re.findall(r'\("([^"]+)", Tz::(\w+)\)', rust)}
zones = re.findall(r'^    (\w+),$', rust[rust.index('pub enum Tz'):rust.index('static TIMEZONES')], re.M)
assert set(zones) == set(spans) == set(texts)


def variant(name):
    return ''.join(part[0].upper() + part[1:] for part in name.split('_') if part)


def constant(name):
    """As `shibac import` spells a constant."""
    if re.fullmatch(r'[A-Z][A-Z0-9_]*', name):
        return name
    new = ''
    for at, ch in enumerate(name):
        before, after = name[at - 1:at], name[at + 1:at + 2]
        if ch.isupper() and (before.islower() or before.isdigit() or before.isupper() and after.islower()):
            new += '_'
        new += ch.upper()
    return new


def line(zone):
    """The kinds of span, then the changes: the letter of a kind and the time since the
    change before, in quarters of an hour, or after `=` in seconds."""
    first, rest = spans[zone][0], spans[zone][1:]
    kinds = [first]
    for change in rest:
        if change[1:] not in kinds:
            kinds.append(change[1:])
    text, last = '', 0
    for change in rest:
        step = int(change[0]) - last
        last = int(change[0])
        text += chr(ord('a') + kinds.index(change[1:]))
        text += str(step // 900) if step % 900 == 0 else '=%d' % step
    return ' '.join(':'.join(kind) for kind in kinds) + '|' + text


lines = []
index = []
for zone in zones:
    text = line(zone)
    if text not in lines:
        lines.append(text)
    index.append(lines.index(text))
open(out + '/zones.txt', 'w').write('\n'.join(lines) + '\n')

with open(out + '/tz.shiba', 'w') as f:
    f.write('//! The list of zones; made by tools/generate.py.\n')
    f.write('/// The version of the time zone database the zones are from.\n')
    f.write('pub const IANA_TZDB_VERSION: &str = "%s"\n\n' % version)
    f.write('/// The time zones of the tz database.\n#[derive(Clone, Copy, PartialEq, Eq, Hash)]\npub enum Tz {\n')
    for zone in zones:
        f.write('    /// %s\n    %s\n' % (texts[zone], variant(zone)))
    f.write('}\n\n/// Every zone.\npub static TZ_VARIANTS: [Tz; %d] = [\n' % len(zones))
    f.write(''.join('    Tz::%s,\n' % variant(zone) for zone in zones) + ']\n\n')
    f.write('/// The names, in the same order, and the line of zones.txt with the changes.\n')
    f.write('pub(package) static NAMES: [(&str, u16); %d] = [\n' % len(zones))
    f.write(''.join('    ("%s", %d),\n' % (texts[z], i) for z, i in zip(zones, index)) + ']\n')

areas = {}
for zone in zones:
    *path, name = zone.split('__')
    areas.setdefault(tuple(path), []).append((name, zone))
print('top:', ' '.join('%s=%s' % (constant(n), variant(z)) for n, z in areas[()]))
top = ''.join('pub const %s: Tz = Tz::%s\n' % (constant(n), variant(z)) for n, z in areas.pop(()))
open(out + '/links.shiba', 'w').write('//! The zones with no area; made by tools/generate.py.\nuse pkg::Tz\n\n' + top)
for path in sorted(p for p in areas if len(p) == 1):
    with open('%s/%s.shiba' % (out, path[0].lower()), 'w') as f:
        f.write('//! The zones of `%s`; made by tools/generate.py.\nuse pkg::Tz\n\n' % path[0])
        for name, zone in areas[path]:
            f.write('pub const %s: Tz = Tz::%s\n' % (constant(name), variant(zone)))
        for inner in sorted(p for p in areas if len(p) == 2 and p[0] == path[0]):
            f.write('\n/// The zones of `%s`.\npub mod %s {\n    use pkg::Tz\n\n' % ('/'.join(inner), inner[1].lower()))
            for name, zone in areas[inner]:
                f.write('    pub const %s: Tz = Tz::%s\n' % (constant(name), variant(zone)))
            f.write('}\n')
