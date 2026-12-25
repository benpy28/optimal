//! Reading literal JavaScript in WPT test pages: string literals, the
//! optional serialization argument, comments and inline scripts.

#![allow(dead_code)]

/// Reads the optional third argument of `test_valid_value`: a string
/// literal or an array of them. `Some(vec![])` when there is none.
pub fn serializations(r: &str) -> Option<Vec<String>> {
    let r = r.trim_start();
    if r.starts_with(')') {
        return Some(Vec::new());
    }
    let r = r.strip_prefix(',')?.trim_start();
    if let Some(mut list) = r.strip_prefix('[') {
        let mut out = Vec::new();
        loop {
            list = list.trim_start();
            if list.starts_with(']') {
                return Some(out);
            }
            let (v, rest) = js_string(list)?;
            out.push(v);
            list = rest.trim_start();
            list = list.strip_prefix(',').unwrap_or(list);
        }
    }
    let (v, rest) = js_string(r)?;
    let rest = rest.trim_start();
    (rest.starts_with(')') || rest.starts_with(',')).then(|| vec![v])
}

/// Reads a JavaScript string literal at the start of `s` ('...', "..." or
/// a `...` template without substitutions): its value and the rest.
pub fn js_string(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let quote = s.chars().next()?;
    if !matches!(quote, '"' | '\'' | '`') {
        return None;
    }
    let mut out = String::new();
    let mut chars = s[1..].char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            c if c == quote => return Some((out, &s[1 + i + 1..])),
            '$' if quote == '`' && s[1 + i + 1..].starts_with('{') => return None,
            '\\' => {
                let (_, e) = chars.next()?;
                match e {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'f' => out.push('\u{c}'),
                    'b' => out.push('\u{8}'),
                    'v' => out.push('\u{b}'),
                    '0' => out.push('\0'),
                    '\n' => {}
                    'u' => {
                        let rest = &s[1 + i + 2..];
                        let (hex, len) = if let Some(r) = rest.strip_prefix('{') {
                            let end = r.find('}')?;
                            (&r[..end], end + 2)
                        } else {
                            (rest.get(..4)?, 4)
                        };
                        let cp = u32::from_str_radix(hex, 16).ok()?;
                        out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                        for _ in 0..len {
                            chars.next();
                        }
                    }
                    'x' => {
                        let hex = s.get(1 + i + 2..1 + i + 4)?;
                        out.push(char::from_u32(u32::from_str_radix(hex, 16).ok()?)?);
                        chars.next();
                        chars.next();
                    }
                    e => out.push(e),
                }
            }
            c => out.push(c),
        }
    }
    None
}

/// Removes `/* */` comments and `//` line comments outside strings.
pub fn strip_comments(s: &str) -> String {
    let mut out = String::new();
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '/' && b.get(i + 1) == Some(&'*') {
            let mut j = i + 2;
            while j + 1 < b.len() && !(b[j] == '*' && b[j + 1] == '/') {
                j += 1;
            }
            i = j + 2;
            continue;
        }
        if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if matches!(c, '"' | '\'' | '`') {
            quote = Some(c);
        }
        out.push(c);
        i += 1;
    }
    out
}

/// The script text of an HTML test page.
pub fn scripts(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(at) = rest.find("<script") {
        let after = &rest[at..];
        let Some(open_end) = after.find('>') else {
            break;
        };
        let body = &after[open_end + 1..];
        let Some(end) = body.find("</script>") else {
            break;
        };
        if !after[..open_end].contains("src=") {
            out.push_str(&body[..end]);
            out.push('\n');
        }
        rest = &body[end..];
    }
    out
}
