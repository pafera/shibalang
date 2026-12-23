# Generates inputs.txt (deterministic). Oracle: oracle.rs (rustc) -> expected.txt.
import random, struct
from fractions import Fraction
random.seed(510)
out = []
def add(s):
    out.append(s)
def f64_of(bits): return struct.unpack('<d', struct.pack('<Q', bits))[0]
def f32_of(bits): return struct.unpack('<f', struct.pack('<I', bits))[0]
def dec(fr, digits):
    # decimal text of Fraction with `digits` significant digits (exact if terminates)
    from decimal import Decimal, getcontext
    getcontext().prec = digits + 5
    return str(Decimal(fr.numerator) / Decimal(fr.denominator))
from decimal import Decimal, getcontext
getcontext().prec = 1200
def exact(x):
    return Decimal(Fraction(x).numerator) / Decimal(Fraction(x).denominator)
def sci(d):
    s = format(d, 'e')
    return s
# simple
for s in ["0","-0","+0","0.0","1","1.5","-1.5","+1.5",".5","5.","-.5","+.5","1e0","1E0","1e+0","1e-0","1.6e-06","1.6e-6","0.1","0.2","0.3","1e23","8.41e21","9007199254740993","9007199254740992.5","123456789012345678901234567890","0.000001","1e-5","2.2250738585072014e-308","2.2250738585072011e-308","4.9406564584124654e-324","2.4703282292062327e-324","2.4703282292062328e-324","1.7976931348623157e308","1.7976931348623158e308","1.7976931348623159e308","1.797693134862315807e308","1e309","1e-400","-1e400","0e999999999999","0e-999999999999","1e99999999999999999999","1e-99999999999999999999","00001","0001.5000","1e0000000005"]: add(s)
# f32 limits and double-rounding cases
for s in ["3.4028235e38","3.4028236e38","3.40282357e38","3.4028235677973366e38","3.4028235677973362e38","1.17549435e-38","1.4e-45","7e-46","7.006492321624085e-46","7.006492321624087e-46","16777217","16777217.0000001","16777216.99999999","0.100000001490116119384765625","1.00000005960464477539062500001","1.000000059604644775390625","8388608.5","8388609.5","1.1754942e-38","1.1754943e-38","3.4028234663852886e38","3.4028235677973366e38","3.4028235677973363e38"]: add(s)
# invalid
for s in ["","+","-",".","e5","1e","1e+","1e-","1.e","1..5","1.5.5","--1","+-1","1 ","  1"," 1","\t1","1\t","0x10","0x1p3","1_000","1_0.5","1e1_0","inf","-inf","+inf","Inf","INF","iNf","infinity","Infinity","-INFINITY","+infinity","infin","infinit","infinityx","in","nan","NaN","NAN","-nan","+NaN","nan(1)","nan(0x1)","nanx","na","1f","1.5f32","1d","1,5","1e5.5","٣","1e๑","1٫5","++1","+.","-.e1","1e+-5",".e5","1.5e","e","E","+e5","d","0b1","0o7","1ee5","1e5e5","\uff11","１","Infinity ","-","nan "]: add(s)
# powers of ten and near-limit exponents
for e in range(-330, 311, 7): add("1e%d" % e)
for e in [308,309,-307,-308,-309,-323,-324,-325,-326,-340,400,-400,5000,-5000,100000,-100000]:
    add("1.7976931348623157e%d" % e); add("0.%de%d" % (4, e)); add("%d" % 1 + "e%d" % e)
# halfway cases for f64 (exact midpoints, +-1 in the last digit), normals and subnormals
mids = []
for bits in [1,2,3,0x000FFFFFFFFFFFFF,0x0010000000000000,0x0010000000000001,0x3FF0000000000000,0x3FF0000000000001,0x4340000000000000,0x7FEFFFFFFFFFFFFE,0x0008000000000000,0x0000000000000100,0x3CA0000000000000,0x433FFFFFFFFFFFFF]:
    a = f64_of(bits); b = f64_of(bits + 1)
    m = (Fraction(a) + Fraction(b)) / 2
    d = Decimal(m.numerator) / Decimal(m.denominator)
    t = format(d, 'e')
    add(t)
    mant, ex = t.split('e')
    digs = mant.replace('.', '').lstrip('-')
    for delta in (-1, 1):
        n = int(digs) + delta
        s2 = str(n)
        add(s2[0] + '.' + s2[1:] + 'e' + ex)
    add(t[:-1] + "1" if False else t)
    # padded with trailing zeros and one extra tail digit (tests sticky bit)
    add(mant + "0" * 40 + 'e' + ex)
    add(mant + "0" * 400 + "1e" + ex)
for bits in [0x0000000000000001, 0x000FFFFFFFFFFFFF, 0x7FEFFFFFFFFFFFFF, 0x3FF0000000000000, 0x0010000000000000]:
    add(sci(exact(f64_of(bits))))
# halfway for f32 (exact midpoints of f32 neighbours, as written decimals)
for bits in [1,2,0x007FFFFF,0x00800000,0x3F800000,0x3F800001,0x4B800000,0x7F7FFFFE,0x4B7FFFFF,0x33800000]:
    a = f32_of(bits); b = f32_of(bits + 1)
    m = (Fraction(a) + Fraction(b)) / 2
    d = Decimal(m.numerator) / Decimal(m.denominator)
    t = format(d, 'e'); add(t)
    mant, ex = t.split('e'); digs = mant.replace('.', '')
    for delta in (-1, 1):
        s2 = str(int(digs) + delta); add(s2[0] + '.' + s2[1:] + 'e' + ex)
    add(mant + "0" * 60 + "1e" + ex)
# long mantissas
for n in [19,20,21,25,40,100,400,800,1000]:
    for _ in range(3):
        digs = ''.join(random.choice('0123456789') for _ in range(n))
        e = random.randint(-340, 20)
        add(digs[0] + '.' + digs[1:] + 'e' + str(e))
        add('0.' + digs)
        add(digs)
add("1" + "0" * 400)
add("0." + "0" * 400 + "1")
add("0." + "0" * 330 + "123456789")
add("123456789" + "0" * 300)
add("9" * 400)
add("0." + "9" * 400)
add("2.2250738585072011360574097967091319759348195463516456480234261097248222220210769455165295239081350879141491589130396211068700864386945946455276572074078206217433799881410632673292535522868813721490129811224514518898490572223072852551331557550159143974763979834118019993239625482890171070818506906306666559949382757725720157630626906633326475653000092458883164330377797918696120494973903778297049050510806099407302629371289589500035837999672072543043602840788957717961509455167482434710307026091446215722898802581825451803257070188608721131280795122334262883686223215037756666225039825343359745688844239002654981983854879482922068947216898310996983658468464366188428400340010e-308")
# random doubles, shortest and 17 digit and 20 digit forms
for _ in range(80):
    bits = random.getrandbits(64) & 0x7FFFFFFFFFFFFFFF
    x = f64_of(bits)
    if x != x or x in (float('inf'),): continue
    add(repr(x)); add('%.17e' % x); add('%.20e' % x)
for _ in range(40):
    x = f32_of(random.getrandbits(32) & 0x7FFFFFFF)
    if x != x or x == float('inf'): continue
    add(repr(x)); add('%.9e' % x); add('%.25e' % x)
for _ in range(60):
    add("%d.%de%d" % (random.randint(0, 10**random.randint(1, 18)), random.randint(0, 10**random.randint(1, 18)), random.randint(-330, 310)))
# signs and forms
for s in ["1", "1.5", "1e5", ".5e-3", "5.e3", "0.0", "0e0", "inf", "nan", "infinity", "1e999"]:
    for sign in ["-", "+"]:
        add(sign + s)
seen = set(); res = []
for s in out:
    if s not in seen:
        seen.add(s); res.append(s)
open('inputs.txt', 'w', newline='\n').write('\n'.join(res) + '\n')
print(len(res))
