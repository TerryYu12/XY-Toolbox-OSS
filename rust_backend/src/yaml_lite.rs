//! Minimal YAML 1.2 subset parser and dumper for Clash Verge configurations (`profiles.yaml`,
//! subscription YAMLs, `proxy-providers`, and `Merge.yaml`), without external YAML crates.

use serde_json::{Map, Number, Value};
use std::collections::HashMap;

#[derive(Clone)]
struct Line<'a> {
    lineno: usize,
    indent: usize,
    text: &'a str,
}

pub fn parse_yaml(input: &str) -> Result<Value, String> {
    let clean = input.strip_prefix('\u{feff}').unwrap_or(input).replace("\r\n", "\n");
    let raw_lines: Vec<&str> = clean.split('\n').collect();
    let mut lines = Vec::new();
    for (idx, raw) in raw_lines.iter().enumerate() {
        let lineno = idx + 1;
        let bytes = raw.as_bytes();
        let mut indent = 0usize;
        while indent < bytes.len() && bytes[indent] == b' ' {
            indent += 1;
        }
        if bytes.get(indent) == Some(&b'\t') {
            return Err(format!("YAML line {lineno}: tab indentation is not allowed"));
        }
        let rest = &raw[indent..];
        let trimmed = strip_comment(rest).trim_end();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
            continue;
        }
        lines.push(Line { lineno, indent, text: rest });
    }
    if lines.is_empty() {
        return Ok(Value::Null);
    }
    let mut p = Parser { lines, pos: 0, anchors: HashMap::new() };
    let val = p.parse_node(0)?;
    if p.pos < p.lines.len() {
        let cur = &p.lines[p.pos];
        return Err(format!("YAML line {}: unexpected trailing content", cur.lineno));
    }
    Ok(val)
}

fn strip_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut flow_depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_sq {
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_sq = false;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_dq = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'{' | b'[' => flow_depth += 1,
            b'}' | b']' => flow_depth = flow_depth.saturating_sub(1),
            b'#' => {
                if i == 0 || matches!(bytes[i - 1], b' ' | b'\t') || (flow_depth > 0 && matches!(bytes[i - 1], b',' | b'{' | b'[')) {
                    return &s[..i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    s
}

struct Parser<'a> {
    lines: Vec<Line<'a>>,
    pos: usize,
    anchors: HashMap<String, Value>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Line<'a>> {
        self.lines.get(self.pos)
    }

    fn parse_node(&mut self, min_indent: usize) -> Result<Value, String> {
        let Some(cur) = self.peek().cloned() else {
            return Ok(Value::Null);
        };
        if cur.indent < min_indent {
            return Ok(Value::Null);
        }
        let content = strip_comment(cur.text).trim_end();
        if content == "-" || content.starts_with("- ") || content.starts_with("-\t") {
            self.parse_seq(cur.indent)
        } else if content.starts_with('{') || content.starts_with('[') {
            self.parse_flow_multiline(cur.indent)
        } else if split_map_entry(content).is_some() {
            self.parse_map(cur.indent)
        } else {
            self.pos += 1;
            self.parse_inline_or_anchored(content, cur.lineno)
        }
    }

    fn parse_inline_or_anchored(&mut self, raw: &str, lineno: usize) -> Result<Value, String> {
        let s = raw.trim();
        if let Some((anchor, rest)) = split_anchor(s) {
            let val = if rest.is_empty() { Value::Null } else { self.parse_inline_or_anchored(rest, lineno)? };
            self.anchors.insert(anchor.to_owned(), val.clone());
            return Ok(val);
        }
        if let Some(alias) = s.strip_prefix('*') {
            let name = alias.trim();
            return self.anchors.get(name).cloned().ok_or_else(|| format!("YAML line {lineno}: unknown alias *{name}"));
        }
        if s.starts_with('{') || s.starts_with('[') {
            return parse_flow_value(s, lineno, &self.anchors);
        }
        parse_scalar(s, lineno)
    }

    fn parse_flow_multiline(&mut self, _indent: usize) -> Result<Value, String> {
        let start = self.pos;
        let first = &self.lines[start];
        let lineno = first.lineno;
        let mut combined = String::new();
        while self.pos < self.lines.len() {
            let piece = strip_comment(self.lines[self.pos].text).trim();
            if !combined.is_empty() {
                combined.push(' ');
            }
            combined.push_str(piece);
            self.pos += 1;
            if flow_balanced(&combined)? {
                return parse_flow_value(&combined, lineno, &self.anchors);
            }
        }
        Err(format!("YAML line {lineno}: unterminated flow collection"))
    }

    fn parse_seq(&mut self, seq_indent: usize) -> Result<Value, String> {
        let mut arr = Vec::new();
        while let Some(cur) = self.peek().cloned() {
            if cur.indent != seq_indent {
                break;
            }
            let content = strip_comment(cur.text).trim_end();
            let after_dash = if content == "-" {
                ""
            } else if let Some(rest) = content.strip_prefix("- ") {
                rest
            } else if let Some(rest) = content.strip_prefix("-\t") {
                rest
            } else {
                break;
            };
            let leading_ws = after_dash.len() - after_dash.trim_start().len();
            let trimmed_after = after_dash.trim_start();
            let item_anchor = split_anchor(trimmed_after).and_then(|(a, rest)| if rest.is_empty() { Some(a.to_owned()) } else { None });
            self.pos += 1;

            let val = if trimmed_after.is_empty() || item_anchor.is_some() {
                let child = if let Some(next) = self.peek() {
                    if next.indent > seq_indent {
                        self.parse_node(seq_indent + 1)?
                    } else {
                        Value::Null
                    }
                } else {
                    Value::Null
                };
                if let Some(a) = item_anchor {
                    self.anchors.insert(a, child.clone());
                }
                child
            } else if trimmed_after == "-" || trimmed_after.starts_with("- ") {
                // Nested compact sequence like `- - a`
                let nested_indent = seq_indent + 2 + leading_ws;
                let mut sub = Vec::new();
                let synthetic = Line { lineno: cur.lineno, indent: nested_indent, text: trimmed_after };
                let mut sub_parser = Parser {
                    lines: std::iter::once(synthetic).chain(self.lines[self.pos..].iter().cloned()).collect(),
                    pos: 0,
                    anchors: self.anchors.clone(),
                };
                let parsed = sub_parser.parse_seq(nested_indent)?;
                self.anchors = sub_parser.anchors;
                self.pos += sub_parser.pos.saturating_sub(1);
                if let Value::Array(v) = parsed { sub = v; }
                Value::Array(sub)
            } else if trimmed_after.starts_with('{') || trimmed_after.starts_with('[') {
                if flow_balanced(trimmed_after)? {
                    parse_flow_value(trimmed_after, cur.lineno, &self.anchors)?
                } else {
                    let mut combined = trimmed_after.to_owned();
                    while self.pos < self.lines.len() {
                        let piece = strip_comment(self.lines[self.pos].text).trim();
                        combined.push(' ');
                        combined.push_str(piece);
                        self.pos += 1;
                        if flow_balanced(&combined)? {
                            break;
                        }
                    }
                    if !flow_balanced(&combined)? {
                        return Err(format!("YAML line {}: unterminated flow collection", cur.lineno));
                    }
                    parse_flow_value(&combined, cur.lineno, &self.anchors)?
                }
            } else if split_map_entry(trimmed_after).is_some() {
                // Compact inline map in sequence: `- name: foo` followed by keys at col = seq_indent + 2 + leading_ws
                let map_indent = seq_indent + 2 + leading_ws;
                let (k, raw_v) = split_map_entry(trimmed_after).unwrap();
                let mut map = Map::new();
                let first_val = self.parse_map_value(raw_v, map_indent, cur.lineno)?;
                if k == "<<" {
                    merge_alias_into(&mut map, &first_val);
                } else {
                    map.insert(k, first_val);
                }
                while let Some(next) = self.peek().cloned() {
                    if next.indent != map_indent {
                        if next.indent > map_indent {
                            return Err(format!("YAML line {}: unexpected indentation in map", next.lineno));
                        }
                        break;
                    }
                    let nc = strip_comment(next.text).trim_end();
                    if nc == "-" || nc.starts_with("- ") {
                        break;
                    }
                    let Some((nk, nraw)) = split_map_entry(nc) else {
                        return Err(format!("YAML line {}: expected key: value in mapping", next.lineno));
                    };
                    self.pos += 1;
                    let nv = self.parse_map_value(nraw, map_indent, next.lineno)?;
                    if nk == "<<" {
                        merge_alias_into(&mut map, &nv);
                    } else {
                        map.insert(nk, nv);
                    }
                }
                Value::Object(map)
            } else if let Some(style) = trimmed_after.strip_prefix('|').or_else(|| trimmed_after.strip_prefix('>')) {
                self.parse_block_scalar(trimmed_after.starts_with('|'), style, seq_indent)?
            } else {
                self.parse_inline_or_anchored(trimmed_after, cur.lineno)?
            };
            arr.push(val);
        }
        Ok(Value::Array(arr))
    }

    fn parse_map(&mut self, map_indent: usize) -> Result<Value, String> {
        let mut map = Map::new();
        while let Some(cur) = self.peek().cloned() {
            if cur.indent < map_indent {
                break;
            }
            if cur.indent > map_indent {
                return Err(format!("YAML line {}: unexpected indentation", cur.lineno));
            }
            let content = strip_comment(cur.text).trim_end();
            if content == "-" || content.starts_with("- ") {
                break;
            }
            let Some((key, raw_val)) = split_map_entry(content) else {
                return Err(format!("YAML line {}: invalid mapping entry", cur.lineno));
            };
            self.pos += 1;
            let val = self.parse_map_value(raw_val, map_indent, cur.lineno)?;
            if key == "<<" {
                merge_alias_into(&mut map, &val);
            } else {
                map.insert(key, val);
            }
        }
        Ok(Value::Object(map))
    }

    fn parse_map_value(&mut self, raw_val: &str, key_indent: usize, lineno: usize) -> Result<Value, String> {
        let trimmed = raw_val.trim();
        let (anchor, rest) = match split_anchor(trimmed) {
            Some((a, r)) => (Some(a.to_owned()), r.trim()),
            None => (None, trimmed),
        };
        let val = if rest.is_empty() {
            if let Some(next) = self.peek().cloned() {
                let nc = strip_comment(next.text).trim_end();
                if next.indent > key_indent {
                    self.parse_node(key_indent + 1)?
                } else if next.indent == key_indent && (nc == "-" || nc.starts_with("- ")) {
                    self.parse_seq(key_indent)?
                } else {
                    Value::Null
                }
            } else {
                Value::Null
            }
        } else if rest.starts_with('|') || rest.starts_with('>') {
            self.parse_block_scalar(rest.starts_with('|'), &rest[1..], key_indent)?
        } else if rest.starts_with('{') || rest.starts_with('[') {
            if flow_balanced(rest)? {
                parse_flow_value(rest, lineno, &self.anchors)?
            } else {
                let mut combined = rest.to_owned();
                while self.pos < self.lines.len() {
                    let piece = strip_comment(self.lines[self.pos].text).trim();
                    combined.push(' ');
                    combined.push_str(piece);
                    self.pos += 1;
                    if flow_balanced(&combined)? {
                        break;
                    }
                }
                if !flow_balanced(&combined)? {
                    return Err(format!("YAML line {lineno}: unterminated flow value"));
                }
                parse_flow_value(&combined, lineno, &self.anchors)?
            }
        } else {
            self.parse_inline_or_anchored(rest, lineno)?
        };
        if let Some(a) = anchor {
            self.anchors.insert(a, val.clone());
        }
        Ok(val)
    }

    fn parse_block_scalar(&mut self, literal: bool, chomp: &str, parent_indent: usize) -> Result<Value, String> {
        let mut block_indent: Option<usize> = None;
        let mut collected = Vec::new();
        while let Some(cur) = self.peek().cloned() {
            if cur.indent <= parent_indent {
                break;
            }
            if block_indent.is_none() {
                block_indent = Some(cur.indent);
            }
            let base = block_indent.unwrap();
            let extra = cur.indent.saturating_sub(base);
            let line_txt = format!("{}{}", " ".repeat(extra), cur.text.trim_end());
            collected.push(line_txt);
            self.pos += 1;
        }
        let mut joined = if literal { collected.join("\n") } else { collected.join(" ") };
        if !chomp.trim().starts_with('-') && !joined.is_empty() {
            joined.push('\n');
        }
        Ok(Value::String(joined))
    }
}

fn merge_alias_into(map: &mut Map<String, Value>, val: &Value) {
    match val {
        Value::Object(src) => {
            for (k, v) in src {
                map.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Value::Object(src) = item {
                    for (k, v) in src {
                        map.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
        }
        _ => {}
    }
}

fn split_anchor(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix('&')?;
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    Some((&rest[..end], rest[end..].trim_start()))
}

fn split_map_entry(line: &str) -> Option<(String, &str)> {
    let b = line.as_bytes();
    if b.is_empty() {
        return None;
    }
    if b[0] == b'"' {
        let (key, next) = parse_double_quoted_prefix(line).ok()?;
        let after = line[next..].trim_start();
        let rest = after.strip_prefix(':')?;
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            return Some((key, rest.trim_start()));
        }
        return None;
    }
    if b[0] == b'\'' {
        let (key, next) = parse_single_quoted_prefix(line).ok()?;
        let after = line[next..].trim_start();
        let rest = after.strip_prefix(':')?;
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            return Some((key, rest.trim_start()));
        }
        return None;
    }
    if matches!(b[0], b'-' | b'{' | b'[' | b'*' | b'&') {
        return None;
    }
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b':' && (i + 1 == b.len() || matches!(b[i + 1], b' ' | b'\t')) {
            let raw_key = line[..i].trim_end();
            if raw_key.is_empty() {
                return None;
            }
            return Some((raw_key.to_owned(), line[i + 1..].trim_start()));
        }
        i += 1;
    }
    None
}

fn flow_balanced(s: &str) -> Result<bool, String> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut in_sq = false;
    let mut in_dq = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_sq {
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') { i += 2; continue; }
                in_sq = false;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if b == b'\\' { i += 2; continue; }
            if b == b'"' { in_dq = false; }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth < 0 {
                    return Err("YAML: unmatched closing brace or bracket".into());
                }
            }
            _ => {}
        }
        i += 1;
    }
    if in_sq || in_dq {
        return Ok(false);
    }
    Ok(depth == 0)
}

fn parse_flow_value(s: &str, lineno: usize, anchors: &HashMap<String, Value>) -> Result<Value, String> {
    let mut cur = FlowCursor { s: s.trim(), pos: 0, lineno, anchors };
    let val = cur.parse_val()?;
    cur.skip_ws();
    if cur.pos != cur.s.len() {
        return Err(format!("YAML line {lineno}: trailing characters in flow collection"));
    }
    Ok(val)
}

struct FlowCursor<'a> {
    s: &'a str,
    pos: usize,
    lineno: usize,
    anchors: &'a HashMap<String, Value>,
}

impl<'a> FlowCursor<'a> {
    fn rest(&self) -> &'a str { &self.s[self.pos..] }
    fn skip_ws(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }
    fn peek(&self) -> Option<u8> { self.s.as_bytes().get(self.pos).copied() }

    fn parse_val(&mut self) -> Result<Value, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_obj(),
            Some(b'[') => self.parse_arr(),
            Some(b'"') => {
                let (text, adv) = parse_double_quoted_prefix(self.rest()).map_err(|e| format!("YAML line {}: {e}", self.lineno))?;
                self.pos += adv;
                Ok(Value::String(text))
            }
            Some(b'\'') => {
                let (text, adv) = parse_single_quoted_prefix(self.rest()).map_err(|e| format!("YAML line {}: {e}", self.lineno))?;
                self.pos += adv;
                Ok(Value::String(text))
            }
            Some(_) => {
                let start = self.pos;
                let b = self.s.as_bytes();
                while self.pos < b.len() && !matches!(b[self.pos], b',' | b'}' | b']') {
                    self.pos += 1;
                }
                let raw = self.s[start..self.pos].trim();
                if let Some(alias) = raw.strip_prefix('*') {
                    return self.anchors.get(alias.trim()).cloned().ok_or_else(|| format!("YAML line {}: unknown alias *{alias}", self.lineno));
                }
                parse_scalar(raw, self.lineno)
            }
            None => Err(format!("YAML line {}: unexpected end of flow value", self.lineno)),
        }
    }

    fn parse_arr(&mut self) -> Result<Value, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(Value::Array(items));
            }
            items.push(self.parse_val()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => { self.pos += 1; return Ok(Value::Array(items)); }
                _ => return Err(format!("YAML line {}: expected ',' or ']' in flow sequence", self.lineno)),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<Value, String> {
        self.pos += 1; // '{'
        let mut map = Map::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(Value::Object(map));
            }
            let key = self.parse_flow_key()?;
            self.skip_ws();
            let val = if self.peek() == Some(b':') {
                self.pos += 1;
                self.skip_ws();
                if matches!(self.peek(), Some(b',' | b'}')) { Value::Null } else { self.parse_val()? }
            } else {
                Value::Null
            };
            if key == "<<" {
                merge_alias_into(&mut map, &val);
            } else {
                map.insert(key, val);
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => { self.pos += 1; return Ok(Value::Object(map)); }
                _ => return Err(format!("YAML line {}: expected ',' or '}}' in flow mapping", self.lineno)),
            }
        }
    }

    fn parse_flow_key(&mut self) -> Result<String, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let (k, adv) = parse_double_quoted_prefix(self.rest()).map_err(|e| format!("YAML line {}: {e}", self.lineno))?;
                self.pos += adv;
                Ok(k)
            }
            Some(b'\'') => {
                let (k, adv) = parse_single_quoted_prefix(self.rest()).map_err(|e| format!("YAML line {}: {e}", self.lineno))?;
                self.pos += adv;
                Ok(k)
            }
            _ => {
                let start = self.pos;
                let b = self.s.as_bytes();
                while self.pos < b.len() {
                    if b[self.pos] == b':' {
                        let next = b.get(self.pos + 1).copied();
                        if next.is_none() || matches!(next, Some(b' ' | b'\t' | b',' | b'}' | b'{' | b'[' | b'"' | b'\'')) {
                            break;
                        }
                    }
                    if matches!(b[self.pos], b',' | b'}') {
                        break;
                    }
                    self.pos += 1;
                }
                let k = self.s[start..self.pos].trim();
                if k.is_empty() {
                    return Err(format!("YAML line {}: empty key in flow mapping", self.lineno));
                }
                Ok(k.to_owned())
            }
        }
    }
}

fn parse_double_quoted_prefix(s: &str) -> Result<(String, usize), &'static str> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return Err("expected double quote");
    }
    let mut out = String::new();
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            return Ok((out, i + 1));
        }
        if bytes[i] == b'\\' {
            i += 1;
            let Some(&esc) = bytes.get(i) else { return Err("unterminated escape"); };
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'0' => out.push('\0'),
                b' ' => out.push(' '),
                b'u' => {
                    let hex = s.get(i + 1..i + 5).ok_or("invalid unicode escape")?;
                    let code = u32::from_str_radix(hex, 16).map_err(|_| "invalid unicode escape")?;
                    let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
                    out.push(ch);
                    i += 4;
                }
                _ => return Err("unsupported escape sequence"),
            }
            i += 1;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Err("unterminated double-quoted string")
}

fn parse_single_quoted_prefix(s: &str) -> Result<(String, usize), &'static str> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'\'') {
        return Err("expected single quote");
    }
    let mut out = String::new();
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if bytes.get(i + 1) == Some(&b'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            return Ok((out, i + 1));
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Err("unterminated single-quoted string")
}

fn parse_scalar(raw: &str, lineno: usize) -> Result<Value, String> {
    let s = raw.trim();
    if s.is_empty() || matches!(s, "null" | "Null" | "NULL" | "~") {
        return Ok(Value::Null);
    }
    if s.starts_with('"') {
        let (text, adv) = parse_double_quoted_prefix(s).map_err(|e| format!("YAML line {lineno}: {e}"))?;
        if adv != s.len() {
            return Err(format!("YAML line {lineno}: trailing text after double-quoted scalar"));
        }
        return Ok(Value::String(text));
    }
    if s.starts_with('\'') {
        let (text, adv) = parse_single_quoted_prefix(s).map_err(|e| format!("YAML line {lineno}: {e}"))?;
        if adv != s.len() {
            return Err(format!("YAML line {lineno}: trailing text after single-quoted scalar"));
        }
        return Ok(Value::String(text));
    }
    if matches!(s, "true" | "True" | "TRUE") {
        return Ok(Value::Bool(true));
    }
    if matches!(s, "false" | "False" | "FALSE") {
        return Ok(Value::Bool(false));
    }
    if let Ok(n) = s.parse::<i64>() {
        return Ok(Value::Number(n.into()));
    }
    if !s.starts_with('0') || s.starts_with("0.") || s.starts_with("-0.") {
        if let Ok(f) = s.parse::<f64>() {
            if f.is_finite() {
                if let Some(n) = Number::from_f64(f) {
                    return Ok(Value::Number(n));
                }
            }
        }
    }
    Ok(Value::String(s.to_owned()))
}

pub fn dump_yaml(val: &Value) -> String {
    let mut out = String::new();
    match val {
        Value::Object(m) if m.is_empty() => out.push_str("{}\n"),
        Value::Array(a) if a.is_empty() => out.push_str("[]\n"),
        _ => dump_node(val, 0, &mut out),
    }
    out
}

fn dump_node(val: &Value, indent: usize, out: &mut String) {
    let pad = " ".repeat(indent);
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                out.push_str(&pad);
                out.push_str(&format_scalar_str(k));
                match v {
                    Value::Object(sub) if !sub.is_empty() => {
                        out.push_str(":\n");
                        dump_node(v, indent + 2, out);
                    }
                    Value::Array(sub) if !sub.is_empty() => {
                        out.push_str(":\n");
                        dump_node(v, indent + 2, out);
                    }
                    Value::Object(_) => out.push_str(": {}\n"),
                    Value::Array(_) => out.push_str(": []\n"),
                    _ => {
                        out.push_str(": ");
                        out.push_str(&format_inline_scalar(v));
                        out.push('\n');
                    }
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                out.push_str(&pad);
                match item {
                    Value::Object(sub) if !sub.is_empty() => {
                        let mut first = true;
                        for (k, v) in sub {
                            if first {
                                out.push_str("- ");
                                first = false;
                            } else {
                                out.push_str(&pad);
                                out.push_str("  ");
                            }
                            out.push_str(&format_scalar_str(k));
                            match v {
                                Value::Object(m) if !m.is_empty() => {
                                    out.push_str(":\n");
                                    dump_node(v, indent + 4, out);
                                }
                                Value::Array(a) if !a.is_empty() => {
                                    out.push_str(":\n");
                                    dump_node(v, indent + 4, out);
                                }
                                Value::Object(_) => out.push_str(": {}\n"),
                                Value::Array(_) => out.push_str(": []\n"),
                                _ => {
                                    out.push_str(": ");
                                    out.push_str(&format_inline_scalar(v));
                                    out.push('\n');
                                }
                            }
                        }
                    }
                    Value::Array(sub) if !sub.is_empty() => {
                        out.push_str("-\n");
                        dump_node(item, indent + 2, out);
                    }
                    Value::Object(_) => out.push_str("- {}\n"),
                    Value::Array(_) => out.push_str("- []\n"),
                    _ => {
                        out.push_str("- ");
                        out.push_str(&format_inline_scalar(item));
                        out.push('\n');
                    }
                }
            }
        }
        _ => {
            out.push_str(&pad);
            out.push_str(&format_inline_scalar(val));
            out.push('\n');
        }
    }
}

fn format_inline_scalar(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(true) => "true".into(),
        Value::Bool(false) => "false".into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format_scalar_str(s),
        Value::Array(a) => {
            let items: Vec<String> = a.iter().map(format_inline_scalar).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(m) => {
            let pairs: Vec<String> = m.iter().map(|(k, val)| format!("{}: {}", format_scalar_str(k), format_inline_scalar(val))).collect();
            format!("{{{}}}", pairs.join(", "))
        }
    }
}

fn needs_quotes(s: &str) -> bool {
    if s.is_empty() || s.trim() != s {
        return true;
    }
    if matches!(
        s.to_ascii_lowercase().as_str(),
        "null" | "~" | "true" | "false" | "yes" | "no" | "on" | "off" | "y" | "n"
    ) {
        return true;
    }
    if s.parse::<i64>().is_ok() || s.parse::<f64>().is_ok() {
        return true;
    }
    let first = s.chars().next().unwrap();
    if matches!(first, '-' | '?' | ':' | ',' | '[' | ']' | '{' | '}' | '#' | '&' | '*' | '!' | '|' | '>' | '\'' | '"' | '%' | '@' | '`') {
        return true;
    }
    s.contains('\n')
        || s.contains('\r')
        || s.contains('\t')
        || s.contains(": ")
        || s.ends_with(':')
        || s.contains(" #")
        || s.chars().any(|c| c.is_control() || matches!(c, '{' | '}' | '[' | ']' | ','))
}

fn format_scalar_str(s: &str) -> String {
    if !needs_quotes(s) {
        return s.to_owned();
    }
    if !s.chars().any(|c| c.is_control()) {
        return format!("'{}'", s.replace('\'', "''"));
    }
    serde_json::to_string(s).unwrap_or_else(|_| format!("'{}'", s.replace('\'', "''")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_clash_verge_profiles_and_flow_proxies() {
        let yaml = "\u{feff}---
# Clash Verge profiles
current: local_main
items:
  - uid: remote_1
    type: remote
    name: 主订阅 # keep inline comment check: #ok
    file: remote_1.yaml
    url: https://sub.example.com/api/v1/client/subscribe?token=abc#tag
  - uid: local_main
    type: local
    name: 安全节点配置
    file: local_main.yaml
proxies:
  - {name: \"🇭🇰 HK-01\", type: vless, server: hk.example.com, port: 443, tls: true, servername: sni.example.com, ws-opts: {path: \"/ws\", headers: {Host: \"cdn.example.com\"}}}
  - name: 🇯🇵 JP-01
    type: ss
    server: 1.2.3.4
    port: 8388
    cipher: aes-256-gcm
    password: 'p''w:1'
    udp: true
proxy-groups:
- name: 日本节点
  type: select
  proxies:
    - 🇯🇵 JP-01
    - DIRECT
rules:
  - MATCH,日本节点
";
        let v = parse_yaml(yaml).unwrap();
        assert_eq!(v["current"], "local_main");
        assert_eq!(v["items"][0]["url"], "https://sub.example.com/api/v1/client/subscribe?token=abc#tag");
        assert_eq!(v["proxies"][0]["ws-opts"]["headers"]["Host"], "cdn.example.com");
        assert_eq!(v["proxies"][1]["password"], "p'w:1");
        assert_eq!(v["proxy-groups"][0]["proxies"], json!(["🇯🇵 JP-01", "DIRECT"]));

        let dumped = dump_yaml(&v);
        let roundtrip = parse_yaml(&dumped).unwrap();
        assert_eq!(roundtrip, v);
    }

    #[test]
    fn handles_anchors_and_rejects_bad_yaml() {
        let y = "base: &b\n  type: select\n  url: http://www.gstatic.com/generate_204\nproxy-groups:\n  - name: G1\n    <<: *b\n    proxies: [A, B]\n";
        let v = parse_yaml(y).unwrap();
        assert_eq!(v["proxy-groups"][0]["type"], "select");
        assert_eq!(v["proxy-groups"][0]["proxies"], json!(["A", "B"]));

        assert!(parse_yaml("a: \"unterminated").is_err());
        assert!(parse_yaml("a: [1, 2").is_err());
        assert!(parse_yaml("\ta: 1").is_err());
    }
}
