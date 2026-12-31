//! Whether an application manifest is one that Windows reads: with a broken one the program does
//! not start. What its elements say is not checked.

/// Deeper than any manifest is.
const DEEPEST: usize = 3000;

/// Checks the bytes of a file, whose error text goes on after "it" or the file's name.
pub(crate) fn check(bytes: &[u8]) -> Result<(), String> {
    // A name in it may be as long as the file.
    read(bytes).map_err(|why| match why.char_indices().nth(200) {
        Some((at, _)) => format!("{}...", &why[..at]),
        None => why,
    })
}

fn read(bytes: &[u8]) -> Result<(), String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "is not UTF-8 text")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let broken = |why: String| format!("is not whole XML: {why}");
    if text.contains('\0') {
        return Err(broken("it has a zero character".to_string()));
    }
    // Windows is not strict about this start, nor about other control characters.
    let text = text.trim_start_matches(is_space);
    let mut rest = text;
    if let Some(head) = text
        .strip_prefix("<?xml")
        .filter(|head| head.starts_with(is_space))
    {
        let (head, after) = head.split_once("?>").ok_or_else(|| broken(cut()))?;
        declaration(head)?;
        rest = after;
    }
    // The open elements, the root first.
    let mut open: Vec<&str> = Vec::new();
    let mut has_root = false;
    while let Some((before, tag)) = rest.split_once('<') {
        content(before, open.is_empty()).map_err(broken)?;
        if let Some(tag) = tag.strip_prefix("!--") {
            let (inside, after) = tag.split_once("-->").ok_or_else(|| broken(cut()))?;
            if inside.contains("--") || inside.ends_with('-') {
                return Err(broken("a comment has `--`".to_string()));
            }
            rest = after;
        } else if let Some(tag) = tag.strip_prefix("![CDATA[").filter(|_| !open.is_empty()) {
            rest = tag.split_once("]]>").ok_or_else(|| broken(cut()))?.1;
        } else if tag.starts_with('!') {
            return Err("has a `<!`, which Windows does not read".to_string());
        } else if let Some(tag) = tag.strip_prefix('?') {
            let (inside, after) = tag.split_once("?>").ok_or_else(|| broken(cut()))?;
            let name = inside.split(is_space).next().unwrap_or_default();
            if !is_name(name) || name.eq_ignore_ascii_case("xml") {
                return Err(broken(format!("`<?{name}` is not right there")));
            }
            rest = after;
        } else if let Some(tag) = tag.strip_prefix('/') {
            let (name, after) = tag.split_once('>').ok_or_else(|| broken(cut()))?;
            let name = name.trim_end_matches(is_space);
            if open.pop() != Some(name) {
                return Err(broken(format!("`</{name}>` closes nothing")));
            }
            rest = after;
        } else {
            let end = tag.find(|one| is_space(one) || matches!(one, '/' | '>'));
            let (name, after) = tag.split_at(end.ok_or_else(|| broken(cut()))?);
            let (attributes, after) = attributes(after).map_err(broken)?;
            let is_empty = after.starts_with('/');
            let after = after.strip_prefix('/').unwrap_or(after);
            rest = after
                .strip_prefix('>')
                .ok_or_else(|| broken(format!("`<{name}` has no right end")))?;
            if open.is_empty() {
                if has_root || !is_root(name, &attributes) {
                    return Err("is not an application manifest".to_string());
                }
                has_root = true;
            }
            if !is_name(name) {
                return Err(broken(format!("`{name}` is no name")));
            }
            if !is_empty {
                open.push(name);
            }
            if open.len() > DEEPEST {
                return Err(format!("has more than {DEEPEST} elements in each other"));
            }
        }
    }
    content(rest, open.is_empty()).map_err(broken)?;
    match open.last() {
        Some(name) => Err(broken(format!("`<{name}>` is not closed"))),
        None if has_root => Ok(()),
        None => Err("is not an application manifest".to_string()),
    }
}

fn cut() -> String {
    "it ends too early".to_string()
}

fn is_space(one: char) -> bool {
    matches!(one, ' ' | '\t' | '\r' | '\n')
}

/// Of an element or an attribute. Windows takes a prefix that nothing declares, and which other
/// letters it takes is not told here.
fn is_name(name: &str) -> bool {
    let is_letter = |one: char| one.is_ascii_alphabetic() || !one.is_ascii() || "_:".contains(one);
    name.starts_with(is_letter)
        && (name.chars()).all(|one| is_letter(one) || one.is_ascii_digit() || "-.".contains(one))
}

/// `<?xml` has its parts in this order.
fn declaration(head: &str) -> Result<(), String> {
    let wrong = || "is not whole XML: its first line is not right".to_string();
    let (parts, rest) = attributes(head).map_err(|_| wrong())?;
    let mut parts = parts.into_iter().peekable();
    if !rest.is_empty() || parts.next() != Some(("version", "1.0")) {
        return Err(wrong());
    }
    if let Some((_, value)) = parts.next_if(|(key, _)| *key == "encoding") {
        if !value.eq_ignore_ascii_case("utf-8") {
            return Err(format!("is UTF-8 text that says it is `{value}`"));
        }
    }
    parts.next_if(|part| matches!(part, ("standalone", "yes" | "no")));
    parts.next().map_or(Ok(()), |_| Err(wrong()))
}

/// The text between two tags.
fn content(text: &str, is_outside: bool) -> Result<(), String> {
    if is_outside && !text.chars().all(is_space) {
        return Err("it has text outside its element".to_string());
    }
    if text.contains("]]>") {
        return Err("a text has `]]>`".to_string());
    }
    references(text)
}

/// Each `&` has to be a known name or a number.
fn references(text: &str) -> Result<(), String> {
    for part in text.split('&').skip(1) {
        let name = part.split_once(';').map_or("", |(name, _)| name);
        let number = |digits: &str, base| {
            let is_plain = digits.chars().all(|one| one.is_digit(base));
            let one = u32::from_str_radix(digits, base)
                .ok()
                .and_then(char::from_u32);
            is_plain && one.is_some_and(|one| one != '\0')
        };
        let is_right = match name.strip_prefix('#') {
            Some(digits) => match digits.strip_prefix('x') {
                Some(digits) => number(digits, 16),
                None => number(digits, 10),
            },
            None => matches!(name, "amp" | "lt" | "gt" | "quot" | "apos"),
        };
        if !is_right {
            return Err("an `&` is not written `&amp;`".to_string());
        }
    }
    Ok(())
}

/// `text` with what its numbers stand for: `asm&#46;v1` is `asm.v1`.
fn plain(text: &str) -> String {
    let mut parts = text.split('&');
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let (name, rest) = part.split_once(';').unwrap_or((part, ""));
        let digits = name.strip_prefix('#').unwrap_or_default();
        let number = match digits.strip_prefix('x') {
            Some(digits) => u32::from_str_radix(digits, 16),
            None => digits.parse(),
        };
        out.extend(number.ok().and_then(char::from_u32));
        out.push_str(rest);
    }
    out
}

type Attributes<'a> = Vec<(&'a str, &'a str)>;

/// The attributes at the start of `text`, each after a space, and what follows them.
fn attributes(text: &str) -> Result<(Attributes<'_>, &str), String> {
    let mut found: Attributes<'_> = Vec::new();
    let mut names = std::collections::HashSet::new();
    let mut rest = text;
    loop {
        let next = rest.trim_start_matches(is_space);
        if next.is_empty() || next.starts_with(['/', '>']) {
            return Ok((found, next));
        }
        let part = next.split_once('=').filter(|_| next.len() < rest.len());
        let (key, value) = part.ok_or("an attribute is not right")?;
        let key = key.trim_end_matches(is_space);
        let value = value.trim_start_matches(is_space);
        let quote = value.chars().next().filter(|one| matches!(one, '"' | '\''));
        let quote = quote.ok_or_else(|| format!("`{key}` has no value in quotes"))?;
        let (value, after) = value[1..].split_once(quote).ok_or_else(cut)?;
        if value.contains('<') {
            return Err(format!("`{key}` has a `<`"));
        }
        references(value)?;
        if !is_name(key) || !names.insert(key) {
            return Err(format!("the attribute `{key}` is not right or there twice"));
        }
        found.push((key, value));
        rest = after;
    }
}

/// Windows takes these three versions of the namespace.
fn is_root(name: &str, attributes: &[(&str, &str)]) -> bool {
    let value = |wanted: &str| {
        let found = attributes.iter().find(|(key, _)| *key == wanted);
        found.map(|(_, value)| *value)
    };
    let (key, local) = match name.split_once(':') {
        Some((prefix, local)) => (format!("xmlns:{prefix}"), local),
        None => ("xmlns".to_string(), name),
    };
    let space = value(&key).map(plain).unwrap_or_default();
    let space = space.strip_prefix("urn:schemas-microsoft-com:asm.");
    local == "assembly"
        && value("manifestVersion") == Some("1.0")
        && matches!(space, Some("v1" | "v2" | "v3"))
}
