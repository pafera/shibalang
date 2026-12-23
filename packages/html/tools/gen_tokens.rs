//! Token goldens from html5ever 0.38.0 (stdout = fixtures/tokens.json).
//! Each case: whole-input tokens in full, 1/3/7-byte chunkings as FNV-1a hashes
//! of the canonical token text.
use gen::*;

const STATES: [(&str, Option<&str>); 5] = [
    ("Data", None),
    ("Rcdata", Some("title")),
    ("Rawtext", Some("style")),
    ("ScriptData", Some("script")),
    ("Plaintext", None),
];

const EDGE: &[&str] = &[
    "", "a", "abc", "a b", "<", "<a", "<a>", "</a>", "</>", "</", "<>", "<!", "<?", "<?php x ?>", "<!>", "<!-->", "<!--->",
    "<!---->", "<!-- a -->", "<!-- a --!>", "<!-- a --!", "<!-- a -", "<!-- a --", "<!--a--b-->", "<!--a-->b", "<!--<!-->",
    "<!--<!--->", "<!--<!---->", "<!-- <!-- -->", "<!--<-->", "<!--<!-- --!>", "<!-- --!-->", "<!-- --!x-->", "<!-- \0 -->",
    "<!--\0", "<!---\0", "<!----!>", "<!----!", "<!--->x", "<!--a", "<!--a<", "<!--a<!", "<!--a<!-", "<!--a<!--",
    "<!-x>", "<!doctype", "<!doctype ", "<!doctype>", "<!DOCTYPE html>", "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\" \"http://www.w3.org/TR/html4/strict.dtd\">",
    "<!DOCTYPE html PUBLIC 'a' 'b'>", "<!DOCTYPE html SYSTEM \"x\">", "<!DOCTYPE html SYSTEM 'x'>", "<!DOCTYPE html PUBLIC>",
    "<!DOCTYPE html PUBLIC \"a\"", "<!DOCTYPE html PUBLIC\"a\">", "<!DOCTYPE html PUBLIC'a'>", "<!DOCTYPE html SYSTEM\"a\">",
    "<!DOCTYPE html PUBLIC \"a\"\"b\">", "<!DOCTYPE html PUBLIC \"a\"'b'>", "<!DOCTYPE html PUBLIC \"a\" x>", "<!DOCTYPE html PUBLIC x>",
    "<!DOCTYPE html SYSTEM \"a\" x>", "<!DOCTYPE html x>", "<!DOCTYPE html x y z>", "<!DOCTYPE html pub>", "<!DOCTYPE html publi>",
    "<!DOCTYPE html public \"a>", "<!DOCTYPE html system 'a>", "<!DOCTYPE >", "<!DOCTYPE\t>", "<!DOCTYPEhtml>", "<!DOCTYPE\0>", "<!DOCTYPE a\0b>",
    "<!DOCTYPE html PUBLIC \"\0\">", "<!DOCTYPE html PUBLIC \"a\" \"b\" c>", "<!DOCTYPE html \"a\">", "<!DOCTYPE html PUBLIC 'a'", "<!DOCTYPE html SYSTEM",
    "<!DOCTYPE html PUBLIC", "<!DOCTYPE html PUBLIC ", "<!DOCTYPE html PUBLIC \"", "<!DOCTYPE html PUBLIC \"a\" ", "<!DOCTYPE html PUBLIC \"a\" \"",
    "<!DOCTYPE  html  >", "<!DocType Html>", "<!DOCTYPE html >x", "<!DOCTYPE html\n>", "<!DOCTYPE html\r\n>", "<!DOCTYPE", "<!DOCTYPE h",
    "<![CDATA[x]]>", "<![CDATA[x]]", "<![CDATA[x]", "<![CDATA[x", "<![CDATA[", "<![CDATA[a\0b]]>", "<![CDATA[]]>", "<![CDATA[]]]>", "<![CDATA[]]]]>",
    "<![CDATA[a]b]]c]]>", "<![cdata[x]]>", "<![CDAT", "<![", "<!-", "<!d", "<!x>", "<!--x--", "<!-- x --!> y", "<!--x--!>",
    "<a href=x>", "<a href='x'>", "<a href=\"x\">", "<a href = x>", "<a href=>", "<a href>", "<a href", "<a href=", "<a href=\"", "<a href=\"x", "<a href='x", "<a href=x",
    "<a href=\"x\"y>", "<a href=\"x\"/>", "<a href=\"x\" y>", "<a href=\"x\"y=z>", "<a a=1 a=2>", "<a A=1 a=2>", "<a b a=1 b=2 a=3>", "<a a='1' A=\"2\">",
    "<a \"b\">", "<a 'b'>", "<a <b>", "<a =b>", "<a b=c=d>", "<a b=c\"d>", "<a b=c'd>", "<a b=c<d>", "<a b=c`d>", "<a b=\"c\" d=e>", "<a\tb\nc\rd\x0ce>",
    "<a/>", "<a />", "<a/ >", "<a/b>", "<a b/>", "<a b=c/>", "<a b='c'/>", "<a/", "<a /", "<a b /", "<a b= /", "<a b=/>", "<a b/ c>", "</a/>", "</a b>", "</a b=c>", "</a >",
    "<A>", "<aB>", "</A>", "<A B=C>", "<\0>", "<a\0>", "<a\0b>", "<a \0=1>", "<a b\0=1>", "<a b=\0>", "<a b='\0'>", "<a b=\"\0\">", "<a b=c\0d>", "<a \0>", "<a b \0>",
    "<1>", "</1>", "< a>", "</ a>", "<a<b>", "<a\"b>", "<é>", "<a é=é>", "<😀>", "<a b=😀>", "x😀y", "a<b", "a<", "a<1", "a</", "a</1", "a<!", "a<?x>y", "a</ x>y",
    "<br/>", "<br />", "<img src=x alt=y/>", "<p>a</p>", "<p>a<p>b", "<div><span>x</span></div>", "<a b=c d>", "<a b=c d=e>", "<a b='c'd>", "<a b='c'/d>",
    "a&b", "a&", "a&;", "a&#", "a&#;", "a&#x", "a&#x;", "a&#X41;", "a&#65;", "a&#65", "a&#x41", "a&#0;", "a&#x0;", "a&#x80;", "a&#128;", "a&#x81;", "a&#x9f;", "a&#xa0;",
    "a&#xD800;", "a&#xDFFF;", "a&#xdbff;", "a&#x110000;", "a&#x10FFFF;", "a&#xFFFFFFFF;", "a&#xFFFFFFFFF;", "a&#99999999999;", "a&#1114112;", "a&#1114111;",
    "a&#x1;", "a&#x8;", "a&#xB;", "a&#xD;", "a&#xE;", "a&#x1F;", "a&#x7F;", "a&#xFDD0;", "a&#xFDEF;", "a&#xFFFE;", "a&#xFFFF;", "a&#x1FFFE;", "a&#x10FFFE;", "a&#x0041;",
    "a&#xg;", "a&#g;", "a&#x41g;", "a&#65g", "a&#65 ", "a&#x41 ", "a&#x 41;", "a&# 65;", "a&#xx41;", "a&#-1;",
    "&amp;", "&amp", "&ampx", "&amp;x", "&AMP;", "&AMP", "&Amp;", "&notin;", "&notin", "&not", "&noti", "&notit;", "&not;", "&nota", "&not=", "&not1", "&notin=",
    "&lt", "&lt;", "&gt", "&gt;", "&quot", "&quot;", "&nbsp", "&nbsp;", "&copy", "&copy;", "&copyx", "&copy1", "&COPY", "&reg", "&shy", "&sup2", "&sup2;", "&sup3x", "&sup1;",
    "&aacute", "&Aacute", "&AElig", "&AElig;", "&aelig", "&szlig", "&frac12", "&frac12;", "&frac34", "&frac14x", "&ang", "&ang;", "&angst;", "&angmsd;", "&angmsda;",
    "&bne;", "&acE;", "&nvlt;", "&nvgt;", "&ThickSpace;", "&NotEqualTilde;", "&fjlig;", "&lvertneqq;", "&gvertneqq;", "&bnequiv;", "&varsubsetneqq;",
    "&xyz;", "&xyz", "&;", "&x;", "&a;", "&abc;", "&abcd", "&abcdefghijklmnopqrstuvwxyz;", "&#", "&##", "&#x#", "& ", "&\n", "&\r", "&\r\n", "&\0", "&<", "&&", "&&amp;",
    "&amp&amp", "&amp;&amp;", "&ltx", "&lt=", "&lt1", "&ltX", "&Lt;", "&Lt", "&LT", "&LT;", "&Gt;", "&GT", "&eacute;&eacute&eacutex", "&euro;", "&euro", "&hellip;", "&mdash;",
    "&zwj;", "&zwnj;", "&lrm;", "&rlm;", "&Dagger;", "&dagger;", "&fnof;", "&Omega;", "&image;", "&real;", "&weierp;", "&ne;", "&nex", "&n", "&no", "&not",
    "<a b=\"&amp;\">", "<a b=\"&amp\">", "<a b=\"&ampx\">", "<a b=\"&amp=\">", "<a b=\"&amp1\">", "<a b=\"&amp;x\">", "<a b=\"&not\">", "<a b=\"&not=\">", "<a b=\"&notin\">",
    "<a b=\"&notin;\">", "<a b=\"&notit;\">", "<a b=\"&copy\">", "<a b=\"&copy=1\">", "<a b=\"&copy-1\">", "<a b=\"&copyx\">", "<a b=\"&#65;\">", "<a b=\"&#65\">", "<a b=\"&#x41g\">",
    "<a b='&amp'>", "<a b='&lt=x'>", "<a b='&lt x'>", "<a b=&amp>", "<a b=&amp;>", "<a b=&ampx>", "<a b=&amp=>", "<a b=&not=x>", "<a b=&#65>", "<a b=&#65;>", "<a b=&>", "<a b=&;>",
    "<a b=\"&\">", "<a b=\"&", "<a b=\"&a", "<a b=\"&am", "<a b=\"&amp", "<a b=\"&#", "<a b=\"&#x", "<a b=\"&#x4", "<a b=&amp", "<a b=&#x4", "<a b='&xyz;'>", "<a b='&xyz'>", "<a b='&notxyz;'>",
    "<a b=\"&amp;&lt;&gt;\">", "<a b=\"x&amp;y\">", "<a b=\"x&y\">", "<a b=\"&\0\">", "<a b=\"&\r\n\">", "<a b=\"&#\r\n\">", "<a b='&notin\0'>",
    "a\rb", "a\r\nb", "a\n\rb", "a\r\rb", "a\r\r\nb", "\r", "\r\n", "\n", "\n\n", "\0", "\0\0", "a\0b", "\0a", "a\0", "\u{feff}a", "\u{feff}", "a\u{feff}b", "\u{feff}\u{feff}a",
    "<a\r>", "<a\r\n>", "<a b\r=c>", "<a b=c\r>", "<a b=\"c\rd\">", "<a b=\"c\r\nd\">", "<a b='\r'>", "<a b=\r\nc>", "<a b=\rc>", "<a b=\n>", "<!--a\rb-->", "<!--a\r\nb-->", "<!--\r-->", "<!--\r\n-->",
    "<!DOCTYPE\rhtml>", "<!DOCTYPE html PUBLIC \"a\rb\">", "<!x\ry>", "<![CDATA[a\rb]]>", "</a\r>", "<a/\r>", "&\r;", "&amp\r\n", "&#6\r5;", "&#x\r41;", "&#65\r\n", "&not\r=",
    "x\r\r\n\ny\n\r\n", "<p>\r\n\r\n</p>\r\n", "\r\n<a>\r\n", "a\n\n\nb", "<a>\n</a>\n", "<pre>\nx</pre>", "<textarea>\nx</textarea>",
    "<script>a</script>", "<script>a<b</script>", "<script></script>", "<script>", "<script>x", "<script>x<", "<script>x</", "<script>x</s", "<script>x</script", "<script>x</script ", "<script>x</script>y",
    "<script>x</scripty>", "<script>x</SCRIPT>", "<script>x</script >", "<script>x</script/>", "<script>x</script a=b>", "<script>x</script\n>", "<script>x</scrip>", "<script>x</script\0>",
    "<script><!--x--></script>", "<script><!--</script>", "<script><!--<script></script>-->", "<script><!--<script></script>--></script>", "<script><!--<script>x</script>y</script>",
    "<script><!-- <script> --></script>", "<script><!--<script >x</script >-->x</script>", "<script><!--<script/>x</script/>-->x</script>", "<script><!--<scripts>x</scripts>--></script>",
    "<script><!--<SCRIPT>x</SCRIPT>--></script>", "<script><!--<sCrIpT>x</ScRiPt>--></script>", "<script><!--<script", "<script><!--<script>", "<script><!--<script>x", "<script><!--<script>x<", "<script><!--<script>x</",
    "<script><!--<script>x</script", "<script><!--<script>x</script>", "<script><!--<script>x</script>y", "<script><!--<script>-</script>-->", "<script><!--<script>--></script>-->", "<script><!--<script>--!></script>-->",
    "<script><!----></script>", "<script><!---></script>", "<script><!--></script>", "<script><!-></script>", "<script><!></script>", "<script><!-", "<script><!--", "<script><!---", "<script><!----", "<script><!-->",
    "<script><!-- - -- --- --></script>", "<script><!--\0--></script>", "<script><!--a\0b--></script>", "<script><!--<\0--></script>", "<script><!--<a></script>", "<script><!--</a></script>", "<script><!--</script>x",
    "<script><!--<script>\0</script>-->x</script>", "<script><!--<script>-\0</script>-->", "<script><!--<script>--\0</script>-->", "<script><!--<script><</script>-->", "<script><!--<script>-<</script>-->",
    "<script><!--<script>--<</script>-->", "<script><!--<script>/</script>-->", "<script><!--<script>-/</script>-->", "<script><!--<script>a</scriptx>-->", "<script><!--<script>a</scrip></script>-->", "<script>a<!--b</script>",
    "<script>a<!-b</script>", "<script>a<!</script>", "<script>a<!x</script>", "<script>a<!--</script>b", "<script>a<!---</script>b", "<script>a<!----</script>b", "<script>a<!--->b</script>", "<script>a<!-->b</script>",
    "<script>&amp;</script>", "<script>\r\n</script>", "<script>\r</script>", "<script><!--\r\n--></script>", "<script><!--<script>\r\n</script>--></script>",
    "<style>a</style>", "<style>a<b</style>", "<style></style>", "<style>x</styl>", "<style>x</style", "<style>x</STYLE>", "<style>&amp;</style>", "<style>\0</style>", "<style>x</style >", "<style>x</style/>", "<style>x</style a>",
    "<title>a</title>", "<title>&amp;</title>", "<title>&amp</title>", "<title>a<b</title>", "<title>a</b></title>", "<title>a</titl>", "<title>a</title", "<title>\0</title>", "<title>x</TITLE>", "<title><!--x--></title>", "<title>a&lt;b</title>",
    "<textarea>a</textarea>", "<textarea>&amp;</textarea>", "<textarea>&#65;</textarea>", "<textarea></textarea x>", "<textarea>x</textarea", "<textarea>x</textareax>", "<textarea>\r\n</textarea>", "<textarea>&", "<textarea>&#", "<textarea>&#x4",
    "<xmp>a</xmp>", "<xmp>&amp;</xmp>", "<noembed>a</noembed>", "<noframes>a</noframes>", "<iframe>a</iframe>", "<noscript>a</noscript>", "<plaintext>a</b>c", "<plaintext>&amp;<a>\0\r\n",
    "<a><b></b></a>", "<a href=\"x\" title='y' class=z>text</a>", "<table><tr><td>x</td></tr></table>", "<p class=a id=b>c<br>d</p>", "<div\n  id=\"a\"\n  class=\"b\"\n>x</div>",
    "<ul><li>a<li>b</ul>", "<img src=\"a.png\" alt=\"&quot;x&quot;\">", "<a href=\"?a=1&b=2&amp;c=3&copy=4&not=5\">", "<a href=?a=1&b=2>", "text &amp; more &lt; text &gt; &#169; &copy &hearts;",
    "<!-- c --><!DOCTYPE html><html><head><title>t</title></head><body>b</body></html>", "<html lang=en><body onload=\"x()\">", "<svg><path d=\"M0 0\"/></svg>", "<math><mi>x</mi></math>",
    "<a b=c d=e f=g h=i j=k l=m n=o p=q r=s t=u v=w x=y z=A>", "<aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa>",
];

// Edge-case prefixes that enter every tokenizer state; suffixes injected after them.
const ENTER: &[&str] = &[
    "a", "<", "<a", "</", "</a", "<a ", "<a b", "<a b ", "<a b=", "<a b=\"", "<a b='", "<a b=c", "<a b=\"c\"", "<a/", "<!", "<!-", "<!--", "<!---", "<!-- a", "<!-- a -", "<!-- a --",
    "<!-- a --!", "<!--<", "<!--<!", "<!--<!-", "<!--<!--", "<?", "<!x", "<!DOCTYPE", "<!DOCTYPE ", "<!DOCTYPE a", "<!DOCTYPE a ", "<!DOCTYPE a PUBLIC", "<!DOCTYPE a PUBLIC ", "<!DOCTYPE a PUBLIC \"",
    "<!DOCTYPE a PUBLIC \"b\"", "<!DOCTYPE a PUBLIC \"b\" ", "<!DOCTYPE a SYSTEM '", "<!DOCTYPE a x", "<![CDATA[", "<![CDATA[a", "<![CDATA[a]", "<![CDATA[a]]", "&", "&#", "&#x", "&#4", "&#x4", "&am", "&amp",
    "<a b=\"&", "<a b=\"&#", "<a b=\"&am", "<a b=c&", "<script>", "<script>x<", "<script>x</", "<script>x</s", "<script><!", "<script><!-", "<script><!--", "<script><!--<", "<script><!--<s", "<script><!--<script",
    "<script><!--<script>", "<script><!--<script>-", "<script><!--<script>--", "<script><!--<script><", "<script><!--<script></", "<script><!--<script></script", "<script><!--x-", "<script><!--x--", "<script><!--x<",
    "<script><!--x</", "<title>", "<title>&", "<title>x<", "<title>x</", "<title>x</t", "<style>x<", "<style>x</", "<plaintext>",
];

const INJECT: &[&str] = &["\r", "\r\n", "\n", "\0", "\r\r", "\n\r", "\r\0", "\u{feff}", "é", ">", "/", "-", "x", " ", ";", "="];

const VOCAB: &[&str] = &[
    "<", ">", "/", "!", "--", "?", "=", "\"", "'", "&", "&amp;", "&amp", "&#", "&#x", "&#65;", "&#x41", "&not", "&notin;", "&copy", "&lt;", "x", "a", "b", " ", "  ", "\t", "\n", "\r", "\r\n", "\0", "é", "😀",
    "div", "script", "style", "title", "textarea", "a", "p", "br", "<div", "</div>", "<script>", "</script>", "<style>", "</style>", "<title>", "</title>", "<textarea>", "</textarea>", "<!--", "-->", "--!>", "<!--<script>",
    "<![CDATA[", "]]>", "]", "[", "<!DOCTYPE ", "doctype", "public", "system", "PUBLIC", "html", "-", "<a ", "href=", "class=\"x\"", "id='y'", "0", "1", "9", "\u{feff}", "\\", ";", "`", "<!", "<?", "</", "/>",
];

fn main() {
    let mut cases: Vec<(String, &str, Option<&str>, bool, bool)> = vec![]; // (input, state, last, cdata, full)
    // Extra random check (not the fixture): SEED=<n> NRAND=<n> writes only random cases.
    let seed: u64 = std::env::var("SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0x5EED);
    let nrand: usize = std::env::var("NRAND").ok().and_then(|s| s.parse().ok()).unwrap_or(2000);
    let only_random = std::env::var("SEED").is_ok();
    for e in if only_random { &EDGE[..0] } else { EDGE } {
        for (s, l) in STATES {
            cases.push((e.to_string(), s, l, false, true));
        }
        if e.contains("[CDATA[") || e.contains("[cdata[") {
            cases.push((e.to_string(), "Data", None, true, true));
        }
    }
    // Last-start-tag variants: appropriate vs. not.
    let tails: &[&str] = &["<a>x</a></b>", "x</title>y", "</style>", "x</script>", "</SCRIPT >", "</textarea/>", "</xmp x=y>"];
    for (i, e) in tails.iter().enumerate().filter(|_| !only_random) {
        for (s, l) in [("Rcdata", "title"), ("Rcdata", "textarea"), ("Rawtext", "style"), ("Rawtext", "xmp"), ("ScriptData", "script"), ("ScriptData", "a")] {
            cases.push((e.to_string(), s, Some(l), false, i % 2 == 0));
        }
    }
    for e in if only_random { &ENTER[..0] } else { ENTER } {
        for inj in INJECT {
            let s = format!("{e}{inj}");
            cases.push((s.clone(), "Data", None, false, true));
            cases.push((format!("{s}y>"), "Data", None, false, false));
        }
    }
    // Random tag soup.
    let mut rng = Lcg(seed);
    for _ in 0..nrand {
        let n = 1 + rng.below(60);
        let mut s = String::new();
        for _ in 0..n {
            let piece = VOCAB[rng.below(VOCAB.len())];
            if s.len() + piece.len() > 400 {
                break;
            }
            s.push_str(piece);
        }
        let (st, l) = if rng.below(4) == 0 { STATES[rng.below(5)] } else { STATES[0] };
        let cd = rng.below(4) == 0;
        cases.push((s, st, l, cd, true));
    }
    println!("[");
    let total = cases.len();
    for (i, (input, st, last, cd, _)) in cases.iter().enumerate() {
        let whole = run(input, 0, st, *last, *cd);
        let h = |n| fnv(&run(input, n, st, *last, *cd));
        let lastj = match last {
            Some(l) => esc(l),
            None => "null".into(),
        };
        println!(
            "{{\"in\":{},\"state\":\"{}\",\"last\":{},\"cdata\":{},\"toks\":{},\"h1\":\"{}\",\"h3\":\"{}\",\"h7\":\"{}\"}}{}",
            esc(input),
            st,
            lastj,
            cd,
            esc(&whole),
            h(1),
            h(3),
            h(7),
            if i + 1 < total { "," } else { "" }
        );
    }
    println!("]");
    eprintln!("{total} cases");
}
