//! Render-tree goldens from html2text 0.16.7 (stdout = fixtures/render.json). Run from this package.
//! `gen_tree corpus <dir>`: 2,000 rustdoc pages (seed 0x5EED) -> <dir>/index.tsv (path, hash).
//! `gen_tree dump <file>`: the sorted dump and hash of one file.
use gen::*;

const HAND: &[&str] = &[
    // Initial, doctype, quirks.
    "", " ", "\n x", "x", "<!-- a -->", "<!-- a --> <!-- b -->x", "<!DOCTYPE html>", "<!DOCTYPE html>x", "<!doctype HTML>x", "<!DOCTYPE>x", "<!DOCTYPE foo>x",
    "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01//EN\">x", "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\">x",
    "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"http://www.w3.org/TR/html4/loose.dtd\">x",
    "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"x\">x", "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Frameset//EN\">x",
    "<!DOCTYPE html PUBLIC \"-//W3O//DTD W3 HTML Strict 3.0//EN//\">x", "<!DOCTYPE html PUBLIC \"HTML\">x", "<!DOCTYPE html SYSTEM \"http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd\">x",
    "<!DOCTYPE html PUBLIC \"-//IETF//DTD HTML 2.0//EN\">x", "<!DOCTYPE html PUBLIC \"-//Netscape Comm. Corp.//DTD HTML//EN\">x", "<!DOCTYPE html PUBLIC \"-/W3C/DTD HTML 4.0 Transitional/EN\">x",
    "<!DOCTYPE html SYSTEM \"about:legacy-compat\">x", "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 3.2 Final//EN\"><table><p>", "<p><table>", "<!DOCTYPE html><p><table>",
    "<!DOCTYPE html PUBLIC>x", "<!DOCTYPE html \"x\">x", "<!DOCTYPE html><!DOCTYPE html>x", "x<!DOCTYPE html>", "<html><!DOCTYPE html>", "<!DOCTYPE html PUBLIC \"\" \"\">x",
    // Before html / before head.
    "<html>", "<html a=b>x", "<html><html c=d>", "</html>x", "</head>x", "</body>x", "</br>x", "</p>x", "</div>x", "<!--a--><html>", "  <html>  <head>  ", "<head>", "<head a=b>", "<html><head></head>",
    "<html><!--x--><head>", "<html> x", "<head><head>", "<html></x><head>", "<html></br>", "<html></p>",
    // In head.
    "<head><title>t</title></head>", "<head><title>a<b>c</b></title>", "<head><style>a<b></style>", "<head><script>a<b</script>x", "<head><script>a", "<head><title>a", "<head><style>",
    "<head><base><link><meta><basefont><bgsound>", "<head><meta charset=utf-8>x", "<head><meta http-equiv=Content-Type content=\"text/html; charset=latin1\">x", "<head><meta http-equiv=content-type content=x>y",
    "<head><noframes>a<b></noframes>", "<head><noscript><link></noscript>x", "<head><noscript>x</noscript>", "<head><noscript><p>a</noscript>", "<head><noscript><!--c--> <style>s</style></noscript>",
    "<head><noscript></br></noscript>", "<head><noscript><head>", "<head><noscript><noscript>", "<head><noscript></x>", "<head><noscript><html a=1>", "<head><noscript>",
    "<head></head><title>t</title>", "<head></head><meta>", "<head></head><script>x</script>", "<head></head><style></style>", "<head></head><template>t</template>", "<head></head><base>",
    "<head></head></template>", "<head></head><head>", "<head></head></x>", "<head></head> x", "<head></head><!--c-->", "<head></head><body>", "<head></head><frameset>", "<head></head></br>", "<head></head></body>",
    "<head></br>", "<head></body>", "<head></html>", "<head></x>", "<head><head>", "<head> <!--c--> x", "<head><template>a</template>", "<head></template>", "<head><template><template></template></template>",
    "<head><link></head>\n<body>", "<head>\n<link>\n</head>\n<body>\nx", "<head></head>\n\n<body></body>\n\n",
    // In body basics.
    "<body>x</body>", "<body><body a=b c=d>", "<body a=1><body a=2 b=3>", "<html a=1><html a=2 b=3>", "<body><html x=y>", "<template><body a=b>", "<template><html a=b>", "<div><body a=b>",
    "<p>a<p>b", "<p><div>x</div>", "<p><h1>x</h1>", "<h1><h2>x", "<h1>x</h2>y", "<h1><p>x</h1>", "<h3></h1>", "</h1>", "<p><pre>\nx</pre>", "<pre>\n\nx</pre>", "<pre>x</pre>", "<listing>\nx</listing>",
    "<pre>\r\nx</pre>", "<pre></pre>\nx", "<textarea>\nx</textarea>", "<textarea>\n\nx</textarea>", "<textarea></textarea>", "<p><plaintext>a</p><b>", "<plaintext>",
    "<ul><li>a<li>b</ul>", "<ul><li><ul><li>a</ul><li>b", "<li><div><li>", "<li><address><li>", "<li><p><li>", "<dl><dt>a<dd>b<dt>c</dl>", "<dd><div><dt>", "<li></li></li>", "</li>", "<ol><li></ol></li>",
    "<dt></dd>", "<li><span><li>", "<li><b><li>", "<div><li>a</div><li>b", "<ul><li><div></li>x", "<dl><dd></dt>x",
    "<button><button>", "<button><p>x</button>y", "<button><b>x<button>y", "</button>", "<p><button></p>", "<div><button></div>x",
    "<form><form>", "<form></form>x", "</form>", "<form><div></form>x", "<div><form></div><input>", "<form><input></form>", "<form id=f><input form=f><select><img>", "<template><form><form></template>",
    "<template></form>", "<template><form></form></template>", "<form><table><input>", "<form><p></form>x", "<form><b></form></b>",
    "<a><p><a>", "<a>1<a>2", "<a><div><a>", "<a href=a>1<b>2<a href=b>3", "<a><table><a>", "<a><td>", "<a><table><td><a>", "<a><svg><a>", "<a></a></a>",
    "<b>1<i>2</b>3</i>4", "<b><i></b></i>", "<b><p>1</b>2</p>", "<b><div>x</b>y</div>", "<p><b><i>x</p>y", "<b><table><td></b><i>", "<b>1</p>2", "<a><b></a></b>",
    "<b><b><b><b>x", "<b><b><b><b></b></b>y", "<b class=x><b class=x><b class=x><b class=x><p>y", "<b id=1><b id=2><b id=3><b id=4><p>y", "<b a=1 c=2><b c=2 a=1><b a=1 c=2><b c=2 a=1><p>y",
    "<b><i><u><s><em><strong><div>x</b>y", "<a><b><c><d><e><f><g><div>x</a>y", "<b><div><div><div><div><div>x</b>y", "<b>1<i>2<u>3<s>4<em>5<p>6</b>7",
    "<b><em><p><i><s><u>x</em>y", "<div><b><i><u></div>x", "<table><b><tr><td>x</b>y", "<b><table><b>", "<em><em><em><em><em>", "<font><font><font><font><p>",
    "<nobr>a<nobr>b", "<nobr><p><nobr>", "<nobr></nobr></nobr>", "<applet><b></applet>x", "<marquee><p></marquee>x", "<object><b></object></b>", "<b><object><b></b></object>x", "</applet>", "<object></x></object>",
    "<table><td><b>x</td></table>y", "<b><td>x", "<b><table><caption><i>x</caption>y", "<b><template><i></template>x",
    "<br>", "</br>", "<p></br>x", "<br/>x", "<area><embed><img><keygen><wbr>", "<img/>x", "<image src=x>", "<isindex>", "<isindex prompt=x action=y>", "<input>x", "<input type=hidden>",
    "<input type=HIDDEN>x", "<param><source><track>", "<hr>", "<p><hr>x", "<select><hr>", "<select><option><hr>", "<frameset><hr>", "<xmp>a<b></xmp>", "<p><xmp>x</xmp>", "<iframe>a<b></iframe>",
    "<noembed><b></noembed>", "<noscript><p>x</noscript>", "<noscript><b></noscript>", "<body><noscript><style>", "<noframes><p>", "<p>a</p>\n<p>b</p>\n",
    "<select><option>a<option>b</select>", "<select><optgroup><option>a</optgroup>", "<select><select>", "<select><input>", "<select><b>x</select>", "<select><div>x", "<option>a<option>b", "<optgroup><option>",
    "<select><option></option></select>", "<option></option>", "<select><option><p>x</option>", "<select><textarea>", "<select><keygen>", "<select></select></select>", "<select><svg>", "<select><table>",
    "<p><select>", "<select><option><optgroup>", "<option><b></option>", "<div><option><div></option>",
    "<ruby>a<rb>b<rt>c<rp>d<rtc>e</ruby>", "<ruby><rtc><rt><rb>", "<rb>x", "<rt>x", "<ruby><div><rt>", "<ruby><span><rp>",
    "<span>x</span>", "</span>x", "<x>a</x>", "<x><y></x></y>", "<div><x></div>", "<foo:bar>a</foo:bar>", "<a-b><c-d>", "</x>", "<div></x>", "<p></x>",
    "<menu><li>", "<p><menu>", "<details><summary>s</summary>x", "<dialog>x</dialog>", "<search>x</search>", "<main><p>x</main>", "<center><p></center>", "<p><dir>", "<address><p></address>",
    "<frameset>", "<body><frameset>", "<p>x<frameset>", "<div><frameset>", "<input type=hidden><frameset>", "<frameset><frame><frameset><frame></frameset></frameset>", "<frameset></frameset>x",
    "<frameset> x <frame>", "<frameset><!--c--></frameset><!--d-->", "<frameset></frameset></html> <!--e-->", "<frameset></frameset><noframes>n</noframes>", "<frameset></frameset></html><noframes>m",
    "<frameset><noframes>", "</frameset>", "<frameset></frameset></frameset>", "<frameset><body>", "<frameset></frameset><p>", "<frameset></frameset></html><p>",
    // After body.
    "<body></body><!--c-->", "<body></body>x", "<body></body> ", "<body></body></html>x", "<body></body></html> ", "<body></body></html><!--c-->", "<body></body></html><p>", "<body></body><html a=b>",
    "<body></body></body>", "x</html>y", "</body></html>\n<!--z-->", "<html></html> <!--a--> x",
    // Tables.
    "<table>x</table>", "<table> </table>", "<table> x </table>", "<table><tr>x<td>y", "<table><tr><td>a<td>b<tr><td>c</table>", "<table><td>a</td></tr></tbody></table>", "<table><tr><th>a</th></tr>",
    "<table><caption>c</caption><tr><td>x", "<table><caption><table>", "<table><caption></caption></caption>", "<table><caption><td>", "<table><caption></table>x", "<table><caption><p>a</table>",
    "<table><colgroup><col></colgroup><tr>", "<table><col><col>", "<table><colgroup>x", "<table><colgroup> <col> x", "<table><colgroup></col>", "<table><colgroup><template>", "<table><colgroup></colgroup></colgroup>",
    "<table><col><tr>", "<table><thead><tr><td>a<tbody><tr><td>b<tfoot><tr><td>c", "<table><tbody></tbody></tbody>", "<table><tbody></tfoot>", "<table><tbody><caption>", "<table><tr></tbody>x",
    "<table><tr></tr></tr>", "<table><tr></td>", "<table><tr><caption>", "<table><td></tr>x", "<table><td></table>x", "<table><td></body>", "<table><td></caption>", "<table><th></td>x", "<table><td><td>",
    "<table><td><caption>", "<table><table>", "<table></table></table>", "<table><p>x</table>", "<table><div>x", "<table><b>x", "<table><a>x<tr>y", "<table><tr><div>x", "<table><tbody><div>",
    "<table><input type=hidden><input>", "<table><input type=text>", "<table><form><input></form>", "<template><table><form>", "<form><table><form>", "<table><form><tr><td>",
    "<table><script>a</script><style>b</style>", "<table><template>t</template>", "<table></template>", "<table><!--c--><tr>", "<table><select><option>x</select>", "<table><tr><td><select><td>",
    "<table><svg><td>", "<table><math>", "<table>\0x", "<table><tr>\0", "<table>a\0b<tr>", "<table><td>\0", "<table> <tr> <td> x </td> </tr> </table>", "<table>\n<tr>\n<td>x</td>\n</tr>\n</table>",
    "<table><td>x</table>y</td>", "<table></body></caption></col></colgroup></html></tbody></td></tfoot></th></thead></tr>", "<table><frameset>", "<table><head>", "<table><body>", "<table><html a=b>",
    "<div><table><span>x</span></table></div>", "<p><table>x</table>", "<table><tr><td><table><tr><td>x</table>y", "<table><b><i>x<tr><td>y", "<table><tr><td><b>x</table>y", "<a><table>x</table>",
    "<table>x<!--c-->y", "<table>x<td>", "<table><caption>x</caption>y", "<table><thead>x", "<table><tr><td></tr><td>", "<table><tbody><td>", "<table><tbody><th>", "<table><tbody><col>",
    "<table><tr><col>", "<table><tr><tbody>", "<table><td><col>", "<table><td></tbody>", "<table><td><tr>", "<table></tbody><tr>", "</table>", "</td>", "</tr>", "</caption>", "</colgroup>",
    "<table><tr><td>a</td><tr>b", "<table><tfoot><tr><td></tfoot>x", "<table><thead></tr>", "<td>x", "<tr>x", "<caption>x", "<col>x", "<colgroup>x", "<tbody>x", "<th>x",
    // Templates.
    "<template>", "<template>x</template>", "<template><div>x</template>", "<template><tr><td>x", "<template><td>x", "<template><col>", "<template><caption>", "<template><tbody><tr>",
    "<template><template>x</template>y</template>", "<template></template></template>", "<template><frameset>", "<template><head>", "<template><body>", "<template><html>", "<template><title>t</title>",
    "<template><meta><link>", "<template><style>s</style>", "<template><script>x</script>", "<template><!--c-->", "<template> </template>", "<template>\0</template>", "<template><b>x</template>y",
    "<template><a><template><a>", "<template><p></template>x", "<template><li></template>", "<template><select><option>", "<template><svg><path>", "<template><math>", "<template></div>x",
    "<template><tr></template>x", "<template><td></template>", "<template><caption></template>x", "<template><col></template>", "<template><colgroup><col>", "<table><template><tr></template>",
    "<template><table><tr></template>", "<template></x></template>", "<template><x></x></template>", "<head><template></head>x", "<template><template><template>", "</template>x",
    "<template><frame>", "<template><input>", "<template><form>", "<template><td></td><tr>", "<template><tr></tr><td>", "<template><div></div><td>", "<template><col><div>",
    "<body><template>a</template>", "<html><template>", "<frameset><template>", "<template shadowrootmode=open>x</template>", "<div><template shadowrootmode=open><p>x</template></div>",
    "<template shadowrootmode=closed>", "<table><tr><template><td>", "<select><template><option>",
    // Foreign content.
    "<svg>", "<svg><path/></svg>x", "<svg><foreignObject><p>x</p></foreignObject></svg>", "<svg><foreignobject><div>", "<svg><desc><b>x", "<svg><title><i>x", "<svg><g><p>x", "<svg><g><b>x</b>",
    "<svg><clippath><lineargradient><textpath>", "<svg><altglyph><feblend><fefuncr><fespotlight><glyphref>", "<svg viewbox=\"0 0 1 1\" preserveaspectratio=x>", "<svg><path pathlength=1 keysplines=2>",
    "<svg xlink:href=a xml:lang=en xmlns=b xmlns:xlink=c>", "<svg xlink:title=t xlink:show=s xlink:actuate=a xlink:role=r xlink:arcrole=c xlink:type=y xml:space=p>", "<svg XLINK:HREF=a>",
    "<math definitionurl=x><mi definitionurl=y>", "<math xlink:href=a xml:lang=b>", "<svg definitionurl=x>", "<math viewbox=x>",
    "<math><mi>x</mi></math>", "<math><mi><b>x", "<math><mi><mglyph>", "<math><mi><malignmark>", "<math><mo><p>x", "<math><mn>1<mtext>t", "<math><ms><svg>", "<math><mi><svg><foreignObject><p>",
    "<math><annotation-xml><svg>", "<math><annotation-xml><p>x", "<math><annotation-xml encoding=text/html><p>x", "<math><annotation-xml encoding=TEXT/HTML><div>", "<math><annotation-xml encoding=application/xhtml+xml><b>",
    "<math><annotation-xml encoding=x><b>", "<math><annotation-xml encoding=text/html>x", "<math><annotation-xml><svg><b>", "<math><annotation-xml></annotation-xml>x",
    "<svg><b>x", "<svg><p>x", "<svg><div>", "<svg><br>", "<svg></br>", "<svg></p>", "<svg><font>x", "<svg><font color=red>x", "<svg><font face=a>", "<svg><font size=1>", "<svg><font id=x>",
    "<svg><table>", "<svg><span>", "<svg><sub><sup><var>", "<svg><h1>", "<svg><ul><li>", "<svg><pre>", "<svg><listing><menu><meta><nobr>", "<svg><body><head>", "<svg><center><dd><dl><dt><embed>",
    "<svg><g></g></svg>x", "<svg><g></svg>x", "<svg></g>x", "<svg><G></g>", "<svg><clipPath></CLIPPATH>", "<svg></x>", "<div><svg></div>x", "<p><svg></p>", "<svg><foreignObject></svg>x",
    "<svg><foreignObject><svg></foreignObject>", "<svg><desc></svg>", "<svg><![CDATA[x<y]]>", "<svg><![CDATA[a]]>b", "<math><![CDATA[x]]>", "<svg><foreignObject><![CDATA[x]]>", "<![CDATA[x]]>",
    "<svg>\0", "<svg>a\0b", "<math><mi>\0", "<svg><!--c-->", "<svg><script>a<b</script>", "<svg><style>a<b</style>", "<svg><title>a<b</title>", "<svg><textarea>x</textarea>",
    "<svg/>x", "<math/>x", "<svg><path/><path></path>", "<svg><circle/>x</svg>", "<math><mi/>x", "<svg><foreignObject/>x", "<table><svg><foreignObject><p>", "<table><tr><td><svg><desc><td>",
    "<svg><tr>", "<svg><td>", "<math><tr>", "<select><svg>", "<svg><select>", "<svg><template>", "<template><svg><b>", "<svg><a><b>", "<a><svg><a>x", "<b><svg></b>x", "<svg><frameset>",
    "<svg><html>", "<math><html a=b>", "<svg><input>", "<svg><img>", "<svg><image>", "<math><image>", "<svg><mi>", "<math><foreignObject><p>", "<math><desc><p>",
    "<svg><annotation-xml encoding=text/html><p>", "<math><svg><foreignObject><math><mi><svg><desc><p>x", "<svg><foreignObject><math><mi>x</mi></math></foreignObject></svg>",
    // NULs, CR, whitespace, misc.
    "\0", "a\0b", "<p>\0</p>", "<head>\0", "<html>\0", "\0<html>", "<title>\0</title>", "<textarea>\0</textarea>", "<pre>\0</pre>", "<script>\0</script>", "<frameset>\0", "<template>\0x",
    "a\rb\r\nc", "<p>\r</p>", "\r\n<html>\r\n<head>\r\n", "<pre>\r\r\nx</pre>", "\t\n\x0c\r <!--a-->", "\x0b<p>", " \x0bx", "\u{a0}x", "<table>\u{a0}</table>", "<table>\t\n\x0c </table>",
    "\u{feff}x", "\u{feff}\u{feff}x", "x\u{feff}y", "<script>x</script>\u{feff}y", "<head><meta charset=x>\u{feff}y", "<head><meta charset=x><meta charset=y>z", "<head><script></script>\u{feff}<p>",
    "&amp;&lt;", "<p>&amp</p>", "<a href=\"&amp;\">", "<title>&amp;</title>", "<textarea>&lt;</textarea>", "<style>&amp;</style>",
    "<p id=a id=b>", "<p ID=a>", "<p a b c>", "<p a='' b=\"\">", "<html a b>", "<P>X</P>", "<DIV><SPAN>", "<SVG><FOREIGNOBJECT><P>", "<MATH><MI>x", "<Svg ViewBox=1>",
    "<!-->", "<!--->x", "<?php x ?>y", "<!x>y", "</ x>y", "</>y", "<>", "a<b", "</x y=z>", "<p/>x", "<div/>x", "<span/>x", "<br/><hr/>", "<b/>x", "<html/>", "<body/>x",
];

const CTX: &[&str] = &[
    "", "<!DOCTYPE html>", "<html>", "<head>", "<head><noscript>", "<head></head>", "<body>", "<table>", "<table>x", "<table><caption>", "<table><colgroup>", "<table><tbody>", "<table><tr>",
    "<table><td>", "<template>", "<template><tr>", "<body></body>", "<frameset>", "<frameset></frameset>", "<body></body></html>", "<frameset></frameset></html>", "<svg>", "<math>",
    "<svg><foreignObject>", "<math><mi>", "<math><annotation-xml encoding=text/html>", "<math><annotation-xml>", "<b>", "<a>", "<p>", "<select>", "<select><option>", "<ul><li>", "<dl><dt>",
    "<ruby>", "<button>", "<form>", "<pre>", "<title>", "<textarea>", "<b><p>", "<table><td><b>", "<object>",
];

const PROBE: &[&str] = &[
    "x", " ", " x", "\n", "\0", "<!--c-->", "<!DOCTYPE html>", "<html a=1>", "<head>", "</head>", "<body b=2>", "</body>", "</html>", "</br>", "<br>", "</p>", "<p>", "<div>", "</div>",
    "<b>", "</b>", "<a>", "</a>", "<table>", "</table>", "<tr>", "</tr>", "<td>", "</td>", "<th>", "<tbody>", "</tbody>", "<caption>", "</caption>", "<col>", "<colgroup>", "</colgroup>",
    "<template>", "</template>", "<frameset>", "</frameset>", "<frame>", "<noframes>", "<script>", "<style>", "<title>", "<meta charset=x>", "<link>", "<base>", "<input type=hidden>",
    "<input>", "<form>", "</form>", "<select>", "</select>", "<option>", "<optgroup>", "</option>", "<svg>", "<math>", "<li>", "<dd>", "<h1>", "</h2>", "<image>", "<hr>", "<plaintext>",
    "<noscript>", "</noscript>", "<xmp>", "<iframe>", "<nobr>", "<font color=r>", "<font>", "<mi>", "<foreignObject>", "</svg>", "<desc>", "<span>", "<rt>", "<rb>", "<marquee>", "</object>",
    "</x>", "<x>", "<textarea>", "<button>", "</button>", "<area>", "</li>", "</dd>", "<listing>", "<em>", "</em>",
];

const VOCAB: &[&str] = &[
    "<", ">", "/", "!", "--", "?", "=", "\"", "'", "&", "&amp;", "&amp", "&#", "&#x", "&#65;", "&#x41", "&not", "&notin;", "&copy", "&lt;", "x", "a", "b", " ", "  ", "\t", "\n", "\r", "\r\n", "\0", "é", "😀",
    "div", "script", "style", "title", "textarea", "a", "p", "br", "<div", "</div>", "<script>", "</script>", "<style>", "</style>", "<title>", "</title>", "<textarea>", "</textarea>", "<!--", "-->", "--!>", "<!--<script>",
    "<![CDATA[", "]]>", "]", "[", "<!DOCTYPE ", "doctype", "public", "system", "PUBLIC", "html", "-", "<a ", "href=", "class=\"x\"", "id='y'", "0", "1", "9", "\u{feff}", "\\", ";", "`", "<!", "<?", "</", "/>",
];

const TREE_VOCAB: &[&str] = &[
    "<b>", "</b>", "<i>", "</i>", "<a href=x>", "</a>", "<p>", "</p>", "<div>", "</div>", "<table>", "</table>", "<tr>", "</tr>", "<td>", "</td>", "<th>", "<tbody>", "</tbody>", "<thead>",
    "<tfoot>", "<caption>", "</caption>", "<col>", "<colgroup>", "<select>", "</select>", "<option>", "</option>", "<optgroup>", "<li>", "</li>", "<ul>", "</ul>", "<ol>", "<dl>", "<dd>", "<dt>",
    "<form>", "</form>", "<input>", "<input type=hidden>", "<button>", "</button>", "<template>", "</template>", "<svg>", "</svg>", "<math>", "</math>", "<mi>", "<mtext>", "<foreignObject>",
    "</foreignObject>", "<desc>", "<annotation-xml encoding=text/html>", "<annotation-xml>", "<path/>", "<g>", "</g>", "<frameset>", "<frame>", "</frameset>", "<noframes>", "<noscript>",
    "</noscript>", "<script>", "</script>", "<style>", "</style>", "<title>", "</title>", "<textarea>", "</textarea>", "<pre>", "</pre>", "<listing>", "<plaintext>", "<xmp>", "<iframe>",
    "<noembed>", "<head>", "</head>", "<body>", "</body>", "<html>", "</html>", "<!DOCTYPE html>", "<!-- c -->", "<br>", "</br>", "<hr>", "<img>", "<image>", "<isindex>", "<nobr>", "</nobr>",
    "<font color=red>", "<font>", "</font>", "<h1>", "</h1>", "<h2>", "</h3>", "<em>", "<strong>", "</em>", "<code>", "<s>", "<u>", "</u>", "<applet>", "</applet>", "<marquee>", "<object>",
    "</object>", "<ruby>", "<rb>", "<rt>", "<rp>", "<rtc>", "<span>", "</span>", "<meta charset=utf-8>", "<link>", "<base>", "<x>", "</x>", "<main>", "<center>", "<menu>", "<details>",
    "<summary>", "<dialog>", "<search>", "<address>", "<keygen>", "<wbr>", "<embed>", "<param>", "<source>", "<track>", "<area>", "<sub>", "<var>", "x", " ", "\n", "yz", "\0", "\r\n",
    "&amp;", "\u{feff}", "é", "<![CDATA[x]]>", "<b class=a>", "<a>", "<table border=1>", "<td colspan=2>", "<svg viewbox=0>", "<math definitionurl=u>", "<svg xlink:href=h>", "<p id=1>",
    "<body bgcolor=x>", "<html lang=en>",
];

const BENCH: &[&str] = &["lipsum-zh.html", "lipsum.html", "medium-fragment.html", "small-fragment.html", "strong.html", "tiny-fragment.html"];

/// Inputs over 4 KiB: html2text reads 4,096-byte blocks; a BOM at a block start is dropped.
fn long_cases() -> Vec<String> {
    let mut v = vec![];
    for pad in [4093, 4094, 4095, 4096] {
        v.push(format!("{}\u{feff}b", "a".repeat(pad)));
        v.push(format!("<p>{}\u{feff}b", "a".repeat(pad - 3)));
    }
    v.push(format!("{}é\u{feff}b", "a".repeat(4095)));
    v.push(format!("{}😀\u{feff}b", "a".repeat(4094)));
    v.push(format!("<pre>{}\u{feff}\nb", "a".repeat(4091)));
    v.push(format!("{}\u{feff}{}\u{feff}c", "a".repeat(4096), "b".repeat(4093)));
    v.push(format!("<table>{}\u{feff}<tr>", " ".repeat(4089)));
    v.push(format!("{}éx\u{feff}b", "a".repeat(4095)));
    v.push(format!("{}€\u{feff}b", "a".repeat(4094)));
    v.push(format!("{}😀xy\u{feff}b", "a".repeat(4093)));
    v
}

/// Ill-formed UTF-8: each U+FFFD is its own feed (html2text's lossy decoder).
fn byte_cases() -> Vec<Vec<u8>> {
    let a = |n: usize| vec![b'a'; n];
    let cat = |parts: &[&[u8]]| parts.concat();
    let bom: &[u8] = &[0xEF, 0xBB, 0xBF];
    let mut v: Vec<Vec<u8>> = vec![
        cat(&[b"a", &[0xFF], bom, b"b"]),
        cat(&[&[0xC3], bom, b"x"]),
        cat(&[b"<p>", &[0xE2, 0x82], b"<b>"]),
        cat(&[&a(4095), &[0xE2, 0x82, 0xAC], bom, b"b"]),
        cat(&[&a(4095), &[0xE2, 0x41], bom, b"b"]),
        cat(&[&a(4096), &[0xBF], bom, b"b"]),
        cat(&[b"abc", &[0xE2, 0x82]]),
        cat(&[&a(4094), &[0xF0, 0x9F, 0x98, 0x80], b"x", bom, b"b"]),
        cat(&[&a(4095), &[0xF0, 0x9F, 0x98], bom]),
        cat(&[&a(4096), &[0x80, 0x80], bom, b"<p>"]),
        cat(&[&a(4095), &[0xED, 0xA0, 0x80], bom]),
        cat(&[b"<table>", &[0xFF], b"<tr>"]),
    ];
    let set: &[u8] = &[0x80, 0xBF, 0xC0, 0xC3, 0xE0, 0xE2, 0xED, 0xEF, 0xF0, 0xF4, 0xF5, 0xFF, 0xA0, 0x9F, 0x82, 0xBB, b'<', b'a', b'>', b'/', b'p'];
    let mut rng = Lcg(7);
    for _ in 0..200 {
        let n = 1 + rng.below(40);
        v.push((0..n).map(|_| set[rng.below(set.len())]).collect());
    }
    v
}


/// Render-specific hand cases: lists, tables, images, svg, fragments, whitespace, debug escapes.
const EXTRA: &[&str] = &[
    "<p>x</p>", "<div>x</div>", "<div></div>", "<p></p>", "<span></span>", "<span>a</span>", "<div><div></div></div>", "<ul></ul>", "<ul> </ul>", "<ul><li>a<li>b</ul>", "<ul>x<li>a</ul>",
    "<ol><li>a<li>b</ol>", "<ol start=5><li>a<li>b</ol>", "<ol start=-3><li>a<li>b<li>c</ol>", "<ol start=x><li>a</ol>", "<ol start=\"\"><li>a</ol>", "<ol start=+7><li>a</ol>", "<ol start=99999999999999999999><li>a</ol>",
    "<ol start=9223372036854775807><li>a<li>b</ol>", "<ol start=-9223372036854775808><li>a</ol>", "<ol> x <li>a</li> y </ol>", "<ol>x</ol>", "<ol></ol>", "<ol><ul><li>a</ul></ol>", "<ol start=1 start=2><li>a</ol>",
    "<dl><dt>a<dd>b<dt>c<dd>d</dl>", "<dl> x <dt>a</dt> y <dd>b</dd></dl>", "<dl>x</dl>", "<dl></dl>", "<dt>a</dt>", "<dd>a</dd>", "<dl><dd><dl><dt>x</dl></dl>", "<blockquote>q</blockquote>", "<blockquote></blockquote>", "<blockquote><p>a<p>b</blockquote>",
    "<pre>a\n  b</pre>", "<pre></pre>", "<pre><b>x</b></pre>", "<pre><pre>x</pre></pre>", "<div><pre>x</pre></div>", "<h1>a</h1><h2>b</h2><h3>c</h3><h4>d</h4><h5>e</h5><h6>f</h6>", "<h1></h1>", "<h2><a href=x>y</a></h2>",
    "a<br>b", "<br>", "<br><br>", "<br/>x<br />", "<hr>", "a<hr>b", "<wbr>", "a<wbr>b", "<p>a<wbr>b</p>",
    "<img src=a.png>", "<img src=a.png alt=A>", "<img alt=A>", "<img src=\"\" alt=A>", "<img src=a alt=\"\">", "<img alt=A src=a>", "<img src=a alt=A title=T>", "<img src='a b' alt='x \"y\"'>", "<p><img src=a></p>", "<a href=l><img src=a alt=pic></a>",
    "<svg></svg>", "<svg><title>T</title></svg>", "<svg><title>T</title><title>U</title></svg>", "<svg> <title>T</title></svg>", "<svg><g></g><title>T</title></svg>", "<svg><title></title></svg>", "<svg><title>a<b>c</b>d</title></svg>",
    "<svg><a href=x>t</a></svg>", "<svg><p>x</p></svg>", "<svg><desc>d</desc><title>T</title></svg>", "<svg id=s><title>T</title></svg>", "<math><mi>x</mi></math>", "<svg><foreignObject><p>x</p></foreignObject></svg>", "<svg><em>x</em></svg>",
    "<a href=x>t</a>", "<a href=x></a>", "<a href=x> </a>", "<a href=x><b></b></a>", "<a href=x><img></a>", "<a href=x><br></a>", "<a href=x><span></span></a>", "<a href=x><span> </span></a>", "<a>t</a>", "<a></a>", "<a name=n>t</a>", "<a name=n href=x>t</a>", "<a href=x name=n id=i>t</a>",
    "<a id=i name=n>t</a>", "<a href=\"\">t</a>", "<a href=\"a b\">t</a>", "<a href=x><table><tr><td>c</table></a>", "<a href=1>a</a><a href=1>b</a>", "<a href=x>a<a href=y>b</a>c</a>", "<a href=\"#f\">x</a><p id=f>y</p>",
    "<p id=a>t</p>", "<div id=a>t</div>", "<div id=a></div>", "<span id=a></span>", "<span id=a>x</span>", "<em id=a>x</em>", "<b id=a>x</b>", "<img id=a src=x>", "<br id=a>", "<hr id=a>", "<script id=a>x</script>", "<style id=a></style>", "<head id=a></head>", "<ul id=a><li id=b>x</ul>", "<ol id=a><li>x</ol>",
    "<h1 id=a>x</h1>", "<pre id=a>x</pre>", "<table id=a><tr><td id=b>x</table>", "<table id=a></table>", "<tr id=a></tr>", "<table><tr id=a></tr></table>", "<table><tbody id=a></tbody></table>", "<table><tr id=a><td>x</table>", "<table><thead id=a><tr><td>x</table>",
    "<dl id=a><dt id=b>x<dd id=c>y</dl>", "<blockquote id=a>x</blockquote>", "<li id=a>x</li>", "<sup id=a>x</sup>", "<del id=a>x</del>", "<code id=a>x</code>", "<body id=a>x</body>", "<html id=a>x</html>", "<x id=a>y</x>", "<x id=a></x>", "<wbr id=a>", "<div id=\"\">x</div>", "<p id=a id=b>x</p>",
    "<em>a</em>", "<i>a</i>", "<ins>a</ins>", "<strong>a</strong>", "<b>a</b>", "<s>a</s>", "<del>a</del>", "<code>a</code>", "<sup>a</sup>", "<em></em>", "<em> </em>", "<b></b>", "<code></code>", "<dt></dt>", "<dl><dt></dt></dl>", "<code><b>x</b></code>", "<em><em>x</em></em>", "<dl><dt><em>x</em></dt></dl>",
    "<p>a <em>b</em> c</p>", "<strike>x</strike>", "<u>x</u>", "<mark>x</mark>", "<small>x</small>", "<kbd>x</kbd>", "<cite>x</cite>", "<abbr title=t>x</abbr>", "<center>x</center>", "<font color=red>x</font>", "<nav>n</nav>", "<section><article>a</article></section>",
    "<table><tr><td>a<td>b</table>", "<table><tr><td>a<td>b<tr><td>c<td>d</table>", "<table><tr><th>h<tr><td>d</table>", "<table><thead><tr><th>h</thead><tbody><tr><td>d</tbody><tfoot><tr><td>f</tfoot></table>", "<table><caption>c</caption><tr><td>x</table>", "<table></table>", "<table><tr></tr></table>",
    "<table><tr><td></table>", "<table><tr><td> </table>", "<table><tbody></tbody></table>", "<table><thead></thead><tbody></tbody></table>", "<table><colgroup><col></colgroup><tr><td>x</table>", "<table> x <tr><td>y</table>", "<table><tr> x <td>y</table>",
    "<table><tr><td colspan=2>a<tr><td>b<td>c</table>", "<table><tr><td colspan=0>a<tr><td>b<td>c<td>d</table>", "<table><tr><td colspan=0>a<td colspan=0>b<tr><td>c<td>d<td>e</table>", "<table><tr><td colspan=3>a<tr><td colspan=0>b</table>", "<table><tr><td colspan=x>a<td colspan=\"\">b</table>", "<table><tr><td colspan=-1>a</table>",
    "<table><tr><td colspan=+2>a<tr><td>b<td>c</table>", "<table><tr><td colspan=1000000000>a<tr><td>b<td colspan=1000>c</table>", "<table><tr><td>x<td colspan=1000>a<td>y<tr><td colspan=1000>b<td>z<td>w</table>", "<table><tr><td colspan=18446744073709551615>a</table>", "<table><tr><td colspan=18446744073709551616>a</table>",
    "<table><tr><td rowspan=2>a<td>b<tr><td>c</table>", "<table><tr><td rowspan=2>a<td rowspan=3>b<td>c<tr><td>d<tr><td>e</table>", "<table><tr><td rowspan=2 colspan=2>a<td>b<tr><td>c<tr><td>d<td>e<td>f</table>", "<table><tr><td>a<td rowspan=2>b<tr><td>c</table>", "<table><tr><td rowspan=0>a<tr><td>b</table>", "<table><tr><td rowspan=5>a</table>",
    "<table><tr><td rowspan=2>a<tr></tr><tr><td>c</table>", "<table><tr><td rowspan=1000000>a<tr><td>b</table>", "<table><tr><td rowspan=x>a</table>", "<table><tr><td rowspan=2>a<td rowspan=2>b<tr><td>c</table>", "<table><tr><td>1<td rowspan=2>2<td>3<tr><td>4<td>5</table>",
    "<table><tr><td colspan=2 rowspan=2>a<tr></tr><tr><td>b</table>", "<table><tr><td rowspan=3>a<td>b<tr><td>c<tr><td>d</table><table><tr><td rowspan=2>x<tr><td>y</table>", "<table><tr><td><table><tr><td>in</table></table>", "<table><tr><td><ul><li>a</ul><td><p>b</p></table>", "<table><tr><td><table><tr><td><table><tr><td>deep</table></table></table>",
    "<table><tr><td id=a>x<td id=b>y</table>", "<table><tr><td><a href=x>l</a></table>", "<table><tr><td><img src=a alt=b></table>", "<table><tr><td><br></table>", "<table><tr><td><pre>p</pre></table>", "<table><tr><td>a</td></tr><tr><td>b</td></tr></table>", "<div><table><tr><td>x</table></div>", "<table><tr><td>x</table>y", "x<table><tr><td>y</table>",
    "<table><tr><td>a<td>b</table><table><tr><td>c</table>", "<table><tr><th colspan=2>h<tr><td>a<td>b</table>", "<table><thead><tr><th>1<th>2</thead><tbody><tr><td>3<td>4</tbody></table>", "<table><tbody><tr><td>a</tbody><tbody><tr><td>b<td>c</tbody></table>", "<table><tr><td></td><td></td></tr></table>",
    "<table><tr><td> </td><td> a </td></tr></table>", "<table><tr><td>\u{a0}</table>", "<table><tr><td>a\n\nb</table>", "<table><tr><td><div>a</div><div>b</div></table>", "<table><tr><td colspan=2>a<td>b<tr><td>c<td colspan=2>d</table>",
    "<template>t</template>", "<template><p>t</p></template>", "<div><template>t</template>x</div>", "<template id=a>t</template>", "<head><title>t</title></head><body>b</body>", "<title>t</title>b", "<html><head><meta charset=utf-8><link rel=x><style>s</style><script>j</script></head><body><p>x</p></body></html>",
    "<!DOCTYPE html><html><body>d</body></html>", "<!-- c -->x<!-- d -->", "<?pi x?>y", "<![CDATA[x]]>y", "<!DOCTYPE html>", "<!-- only -->", "<script>a</script>", "<style>a</style>", "<head></head>", "<body></body>", "<html></html>", "<link>", "<meta>",
    "a  b", " a ", "a\tb\nc", "a&nbsp;b", "&nbsp;", "\u{a0}a\u{a0}", "a\u{200b}b", "a&nbsp;&nbsp;b", "\u{2003}a\u{2003}b\u{3000}", "a\u{85}b", "a\u{2028}b\u{2029}c", "\u{1680}a\u{202f}b\u{205f}c", "a\u{feff}b",
    "日本語のテキスト", "ｆｕｌｌｗｉｄｔｈ", "e\u{301}x", "\u{301}", "a\u{200d}b", "👨\u{200d}👩\u{200d}👧", "🇯🇵🇺🇸", "x\u{e000}y", "x\u{fffd}y", "x\u{ad}y", "x\u{7f}y", "x\u{1}y", "x\u{378}y", "x\u{2060}y", "x\u{200e}y", "x\u{fff9}y", "x\u{10ffff}y", "x\u{e0001}y", "x\u{1d173}y", "\u{3}\u{8}\u{b}\u{c}\u{e}\u{1f}",
    "q\"q'q\\q", "a&amp;b&lt;c&gt;", "&quot;x&quot;", "&#0;&#128;&#x80;&#xD800;&#x10FFFF;", "tab\there", "back\\slash", "<p>\u{301}", "<img src=\"\u{301}\" alt=\"\u{e000}\">", "<a href=\"\u{7f}x\">t</a>", "<p id=\"\u{301}\">x</p>",
    "<p>a</p>\n<p>b</p>\n<p>c</p>", "<ul>\n<li>a</li>\n<li>b\n<ul><li>c</li></ul></li>\n</ul>", "<ul><li><ul><li><ul><li>x</ul></ul></ul>", "<ol><li><ol><li>x</ol></ol>", "<blockquote><blockquote>x</blockquote></blockquote>", "<ul><li><p>a</p><p>b</p></li></ul>", "<ul><li><pre>x\ny</pre></li></ul>",
    "<div><div><div><p>x</p></div></div></div>", "<span><span><span>x</span></span></span>", "<div><span> </span></div>", "<p> <span> </span> </p>", "<div> </div>", "<div>\n</div>", "<p>\n</p>", "<ul> <li> </li> </ul>", "<blockquote> </blockquote>",
    "<x-y>a</x-y>", "<unknown>a<b>b</b></unknown>", "<font><font>x</font></font>", "<form><input><select><option>a</select><textarea>t</textarea><button>b</button></form>", "<iframe>x</iframe>", "<object>o</object>", "<noscript>n</noscript>", "<canvas>c</canvas>", "<video><source src=a></video>",
    "<frameset><frame></frameset>", "<noframes>n</noframes>", "<marquee>m</marquee>", "<details><summary>s</summary>d</details>", "<figure><img src=a><figcaption>c</figcaption></figure>", "<menu><li>a</menu>", "<dir><li>a</dir>", "<listing>l</listing>", "<xmp>x</xmp>", "<plaintext>p", "<textarea>a<b>c</textarea>",
    "<ruby>漢<rt>kan</rt></ruby>", "<address>a</address>", "<main>m</main>", "<p>a<sub>b</sub>c<sup>d</sup>e</p>", "<math><mfrac><mi>a</mi><mi>b</mi></mfrac></math>",
];

fn run_trivial(bytes: &[u8]) -> String {
    match std::panic::catch_unwind(|| html2text::parse(bytes)) {
        Ok(Ok(t)) => format!("{}", t),
        Ok(Err(e)) => format!("ERR {}", e),
        Err(_) => "PANIC".to_string(),
    }
}

fn run_plain(bytes: &[u8]) -> (String, String) {
    let r = std::panic::catch_unwind(|| {
        let cfg = html2text::config::plain();
        let dom = cfg.parse_html(bytes).unwrap();
        cfg.dom_to_render_tree(&dom).map(|t| format!("{}", t))
    });
    let tree = match r {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => format!("ERR {}", e),
        Err(_) => "PANIC".to_string(),
    };
    let est = match std::panic::catch_unwind(|| html2text::size_dump(bytes)) {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => format!("ERR {}", e),
        Err(_) => "PANIC".to_string(),
    };
    (tree, est)
}

/// Byte-string literals of every `fn` in html2text's tests.rs that css/css_ext do not gate.
fn crate_test_inputs() -> Vec<Vec<u8>> {
    let path = concat!(env!("HOME"), "/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/html2text-0.16.7/src/tests.rs");
    let src = std::fs::read_to_string(path).unwrap();
    let lines: Vec<&str> = src.lines().collect();
    let mut kept = String::new();
    let mut i = 0;
    let mut gated = false;
    while i < lines.len() {
        let l = lines[i];
        if l.starts_with("#[cfg(feature = \"css") {
            gated = true;
            i += 1;
            continue;
        }
        if l.starts_with("#[") {
            i += 1;
            continue;
        }
        let top = !l.is_empty() && !l.starts_with(' ') && !l.starts_with('}') && !l.starts_with("//");
        if top {
            // an item: runs to the first line that is exactly "}" (or ends here when it has no body)
            let mut j = i;
            if l.contains('{') && !l.trim_end().ends_with("};") {
                while j < lines.len() && lines[j] != "}" {
                    j += 1;
                }
            }
            if !gated {
                for k in i..=j.min(lines.len() - 1) {
                    kept.push_str(lines[k]);
                    kept.push('\n');
                }
            }
            gated = false;
            i = j + 1;
            continue;
        }
        i += 1;
    }
    scan_byte_literals(kept.as_bytes())
}

fn scan_byte_literals(s: &[u8]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = vec![];
    let mut i = 0;
    while i < s.len() {
        let prev_ok = i == 0 || !(s[i - 1].is_ascii_alphanumeric() || s[i - 1] == b'_');
        if prev_ok && s[i] == b'b' {
            let mut j = i + 1;
            let raw = j < s.len() && s[j] == b'r';
            if raw {
                j += 1;
            }
            let mut hashes = 0;
            while raw && j < s.len() && s[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < s.len() && s[j] == b'"' {
                j += 1;
                let mut lit = vec![];
                if raw {
                    loop {
                        if s[j] == b'"' && s[j + 1..].iter().take(hashes).filter(|c| **c == b'#').count() == hashes {
                            j += 1 + hashes;
                            break;
                        }
                        lit.push(s[j]);
                        j += 1;
                    }
                } else {
                    loop {
                        match s[j] {
                            b'"' => {
                                j += 1;
                                break;
                            }
                            b'\\' => {
                                j += 1;
                                match s[j] {
                                    b'n' => lit.push(b'\n'),
                                    b't' => lit.push(b'\t'),
                                    b'r' => lit.push(b'\r'),
                                    b'0' => lit.push(0),
                                    b'\\' => lit.push(b'\\'),
                                    b'"' => lit.push(b'"'),
                                    b'\'' => lit.push(b'\''),
                                    b'x' => {
                                        let h = std::str::from_utf8(&s[j + 1..j + 3]).unwrap();
                                        lit.push(u8::from_str_radix(h, 16).unwrap());
                                        j += 2;
                                    }
                                    b'\n' => {
                                        while j + 1 < s.len() && s[j + 1].is_ascii_whitespace() {
                                            j += 1;
                                        }
                                    }
                                    c => panic!("escape {}", c as char),
                                }
                                j += 1;
                            }
                            c => {
                                lit.push(c);
                                j += 1;
                            }
                        }
                    }
                }
                if !out.contains(&lit) {
                    out.push(lit);
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn case_full(bytes: &[u8]) -> String {
    let t = run_trivial(bytes);
    let (p, e) = run_plain(bytes);
    format!("{{\"in\":{},\"tree\":{},\"plain\":{},\"est\":{}}}", esc(&String::from_utf8_lossy(bytes)), esc(&t), esc(&p), esc(&e))
}

fn case_hash(bytes: &[u8]) -> String {
    let t = run_trivial(bytes);
    let (p, e) = run_plain(bytes);
    format!("[\"{}\",\"{}\"]", fnv(&t), fnv(&format!("{p}\n--\n{e}")))
}

fn hash_list(list: &[Vec<u8>]) -> String {
    let v: Vec<String> = list.iter().map(|b| case_hash(b)).collect();
    format!("[{}]", v.join(",\n"))
}

fn strs(list: &[&str]) -> String {
    let v: Vec<String> = list.iter().map(|s| esc(s)).collect();
    format!("[{}]", v.join(","))
}

fn walk(d: &std::path::Path, out: &mut Vec<String>) {
    let mut es: Vec<_> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()).collect();
    es.sort();
    for p in es {
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|e| e == "html") {
            out.push(p.to_string_lossy().into_owned());
        }
    }
}

/// `corpus <dir>`: 2,000 rustdoc pages (seed 0x5EED) -> <dir>/index.tsv (path, trivial hash, plain+est hash).
fn corpus(outdir: &str) {
    let root = concat!(env!("HOME"), "/.rustup/toolchains/stable-aarch64-apple-darwin/share/doc/rust/html");
    let mut all = vec![];
    walk(std::path::Path::new(root), &mut all);
    let mut rng = Lcg(0x5EED);
    let mut idx = String::new();
    let n = all.len();
    for i in 0..2000 {
        let j = i + rng.below(n - i);
        all.swap(i, j);
        let bytes = std::fs::read(&all[i]).unwrap();
        let t = run_trivial(&bytes);
        let (p, e) = run_plain(&bytes);
        idx.push_str(&format!("{}\t{}\t{}\n", all[i], fnv(&t), fnv(&format!("{p}\n--\n{e}"))));
    }
    std::fs::write(format!("{outdir}/index.tsv"), idx).unwrap();
    eprintln!("{} files, 2000 sampled", n);
}

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "corpus" {
        return corpus(&args[2]);
    }
    if args.len() == 3 && args[1] == "show" {
        let b = std::fs::read(&args[2]).unwrap();
        print!("{}", run_trivial(&b));
        let (p, e) = run_plain(&b);
        print!("=== plain\n{p}=== est\n{e}");
        return;
    }
    // Full text (and plain tree, size estimates) for the hand cases, the second hand list and the crate's own tests.
    let mut full: Vec<Vec<u8>> = vec![];
    for s in EXTRA.iter().chain(HAND.iter()) {
        if !full.contains(&s.as_bytes().to_vec()) {
            full.push(s.as_bytes().to_vec());
        }
    }
    let crate_inputs = crate_test_inputs();
    eprintln!("{} crate test inputs", crate_inputs.len());
    let n_extra = full.len();
    for b in &crate_inputs {
        if !full.contains(b) {
            full.push(b.clone());
        }
    }
    eprintln!("{} full cases ({} hand/extra, {} from tests.rs)", full.len(), n_extra, full.len() - n_extra);
    let mut out = String::from("{\"full\":[\n");
    let parts: Vec<String> = full.iter().map(|b| case_full(b)).collect();
    out.push_str(&parts.join(",\n"));
    out.push_str("],\n\"long\":");
    let longs: Vec<Vec<u8>> = long_cases().into_iter().map(|s| s.into_bytes()).collect();
    let lin: Vec<String> = longs.iter().map(|b| esc(&String::from_utf8_lossy(b))).collect();
    out.push_str(&format!("{{\"in\":[{}],\"h\":{}}}", lin.join(",\n"), hash_list(&longs)));
    out.push_str(",\n\"bytes\":");
    let bc = byte_cases();
    let bin: Vec<String> = bc.iter().map(|b| format!("\"{}\"", hex(b))).collect();
    out.push_str(&format!("{{\"in\":[{}],\"h\":{}}}", bin.join(",\n"), hash_list(&bc)));
    out.push_str(",\n\"ctx\":");
    out.push_str(&strs(CTX));
    out.push_str(",\n\"probe\":");
    out.push_str(&strs(PROBE));
    let mut combo = vec![];
    for c in CTX {
        for p in PROBE {
            combo.push(format!("{c}{p}y").into_bytes());
        }
    }
    out.push_str(",\n\"combo\":");
    out.push_str(&hash_list(&combo));
    // The random tag soup of packages/html (same seed, same draws), then a tree-tag soup: inputs stored.
    let mut rng = Lcg(0x5EED);
    let mut soup = vec![];
    for _ in 0..2000 {
        let n = 1 + rng.below(60);
        let mut s = String::new();
        for _ in 0..n {
            let piece = VOCAB[rng.below(VOCAB.len())];
            if s.len() + piece.len() > 400 {
                break;
            }
            s.push_str(piece);
        }
        if rng.below(4) == 0 {
            rng.below(5);
        }
        rng.below(4);
        soup.push(s.into_bytes());
    }
    let mut rng = Lcg(0x5EED + 1);
    let mut soup2 = vec![];
    for _ in 0..3000 {
        let n = 1 + rng.below(80);
        let mut s = String::new();
        for _ in 0..n {
            let piece = TREE_VOCAB[rng.below(TREE_VOCAB.len())];
            if s.len() + piece.len() > 600 {
                break;
            }
            s.push_str(piece);
        }
        soup2.push(s.into_bytes());
    }
    soup.truncate(1000);
    soup2.truncate(1500);
    for (name, list) in [("soup_tok", &soup), ("soup_tree", &soup2)] {
        let ins: Vec<String> = list.iter().map(|b| esc(&String::from_utf8_lossy(b))).collect();
        out.push_str(&format!(",\n\"{name}\":{{\"in\":[{}],\"h\":{}}}", ins.join(",\n"), hash_list(list)));
    }
    // A render-tree soup of the elements this package reads: lists, tables with spans, frags, images.
    const RENDER_VOCAB: &[&str] = &[
        "<ul>", "</ul>", "<ol>", "<ol start=3>", "<ol start=-1>", "</ol>", "<li>", "</li>", "<dl>", "</dl>", "<dt>", "<dd>", "<blockquote>", "</blockquote>", "<pre>", "</pre>", "<h1>", "</h1>", "<h4>", "<p>", "</p>", "<div>", "</div>", "<span>", "</span>",
        "<table>", "</table>", "<thead>", "<tbody>", "<tfoot>", "<tr>", "</tr>", "<td>", "<th>", "<td colspan=2>", "<td colspan=0>", "<td rowspan=2>", "<td rowspan=3 colspan=2>", "<td colspan=1000000000>", "<caption>", "</td>", "</table>",
        "<a href=x>", "<a href=\"\">", "<a name=n>", "<a id=i href=y>", "</a>", "<em>", "</em>", "<strong>", "</strong>", "<b>", "</b>", "<i>", "<code>", "</code>", "<s>", "<sup>", "<br>", "<hr>", "<wbr>", "<img src=a>", "<img src=a alt=b>", "<img alt=b>",
        "<svg>", "<title>", "</title>", "</svg>", "<svg><title>T</title></svg>", "<p id=a>", "<div id=b>", "<template>", "</template>", "<script>s</script>", "<style>t</style>", "<head>", "<body>",
        "x", " ", "  ", "\n", "yz", "\u{a0}", "\u{200b}", "日本", "e\u{301}", "\"q\"", "<!--c-->",
    ];
    let mut rng = Lcg(0x5EED + 2);
    let mut soup3 = vec![];
    for _ in 0..3000 {
        let n = 1 + rng.below(80);
        let mut s = String::new();
        for _ in 0..n {
            let piece = RENDER_VOCAB[rng.below(RENDER_VOCAB.len())];
            if s.len() + piece.len() > 600 {
                break;
            }
            s.push_str(piece);
        }
        soup3.push(s.into_bytes());
    }
    soup3.truncate(2000);
    {
        let ins: Vec<String> = soup3.iter().map(|b| esc(&String::from_utf8_lossy(b))).collect();
        out.push_str(&format!(",\n\"soup_render\":{{\"in\":[{}],\"h\":{}}}", ins.join(",\n"), hash_list(&soup3)));
    }
    // Deep nesting (kept at a depth the crate's recursive Display survives): hashes only.
    let deep: Vec<(&str, &str, &str, usize)> = vec![
        ("<div>", "x", "", 1500),
        ("<ul><li>", "x", "", 600),
        ("<blockquote>", "x", "", 800),
        ("<table><tr><td>", "x", "", 250),
        ("<b>", "x", "", 1500),
        ("<a href=h>", "x", "", 1000),
        ("<span id=s>", "x", "", 500),
        ("<ol><li>", "x", "", 600),
        ("<dl><dd>", "x", "", 600),
        ("<pre>", "x", "", 1000),
        ("<em>", "x", "", 1000),
    ];
    let mut dp = vec![];
    for (unit, mid, tail, n) in &deep {
        let input = format!("{}{}{}", unit.repeat(*n), mid, tail).into_bytes();
        dp.push(format!("{{\"unit\":{},\"mid\":{},\"tail\":{},\"n\":{},\"h\":{}}}", esc(unit), esc(mid), esc(tail), n, case_hash(&input)));
    }
    out.push_str(",\n\"deep\":[");
    out.push_str(&dp.join(",\n"));
    out.push_str("]");
    let dir = "fixtures/bench/";
    let b: Vec<String> = BENCH
        .iter()
        .map(|n| {
            let bytes = std::fs::read(format!("{dir}{n}")).unwrap();
            format!("{{\"name\":\"{n}\",\"h\":{}}}", case_hash(&bytes))
        })
        .collect();
    out.push_str(",\n\"bench\":[");
    out.push_str(&b.join(",\n"));
    out.push_str("]}\n");
    print!("{out}");
}
