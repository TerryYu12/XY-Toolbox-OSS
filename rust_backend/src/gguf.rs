//! The few header fields of a GGUF model that decide which prompt it needs and what the model page shows (`read_gguf_metadata`).
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::HashMap, fs::{self, File}, io::{self, BufReader, Read}, path::{Path, PathBuf}, sync::{LazyLock, Mutex}};

/// `version` is 0 for a file that is no GGUF model; `problem` then says why, otherwise what is damaged behind the start.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Header { pub name: String, pub architecture: String, pub thinks: bool, pub quant: String, pub version: u32, pub size: u64, pub problem: String }
impl Header {
    pub fn view(&self) -> Value {
        let mut v = json!({"valid_gguf": self.version > 0, "version": self.version, "architecture": self.architecture, "name": self.name, "file_type": self.quant, "has_think_template": self.thinks, "size_bytes": self.size});
        if !self.problem.is_empty() { v[if self.version > 0 { "parse_warning" } else { "error" }] = json!(self.problem); }
        v
    }
}
type Seen = HashMap<PathBuf, ((u64, u64), Header)>;
/// `general.file_type`
fn quant(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "F32", 1 => "F16", 2 => "Q4_0", 3 => "Q4_1", 7 => "Q8_0", 8 => "Q5_0", 9 => "Q5_1", 10 => "Q2_K", 11 => "Q3_K_S", 12 => "Q3_K_M", 13 => "Q3_K_L", 14 => "Q4_K_S", 15 => "Q4_K_M",
        16 => "Q5_K_S", 17 => "Q5_K_M", 18 => "Q6_K", 19 => "IQ2_XXS", 20 => "IQ2_XS", 21 => "Q2_K_S", 22 => "IQ3_XS", 23 => "IQ3_XXS", 24 => "IQ1_S", 25 => "IQ4_NL", 26 => "IQ3_S", 27 => "IQ3_M",
        28 => "IQ2_S", 29 => "IQ2_M", 30 => "IQ4_XS", 31 => "IQ1_M", 32 => "BF16", 36 => "TQ1_0", 37 => "TQ2_0", _ => return None,
    })
}
fn quant_in_name(name: &str) -> String {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(IQ[1-4]_[A-Z]+|TQ[12]_0|Q[2-8]_K_[SML]|Q[2-8]_[01K]|BF16|F16|F32)").unwrap());
    NAMES.find(name).map(|m| m.as_str().to_uppercase()).unwrap_or_default()
}

struct Reader { file: BufReader<File>, v1: bool }
fn bad() -> io::Error { io::ErrorKind::InvalidData.into() }
impl Reader {
    fn u32(&mut self) -> io::Result<u32> { let mut b = [0; 4]; self.file.read_exact(&mut b)?; Ok(u32::from_le_bytes(b)) }
    fn long(&mut self) -> io::Result<u64> {
        if self.v1 { return Ok(self.u32()? as u64); }
        let mut b = [0; 8]; self.file.read_exact(&mut b)?; Ok(u64::from_le_bytes(b))
    }
    fn text(&mut self, limit: u64) -> io::Result<String> {
        let n = self.long()?;
        if n > limit { return Err(bad()); }
        let mut b = vec![0; n as usize]; self.file.read_exact(&mut b)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    fn skip(&mut self, n: u64) -> io::Result<()> { self.file.seek_relative(i64::try_from(n).map_err(|_| bad())?) }
    fn skip_value(&mut self, kind: u32, depth: u32) -> io::Result<()> {
        if depth > 4 { return Err(bad()); }
        if let Some(n) = size(kind) { return self.skip(n); }
        match kind {
            8 => { let n = self.long()?; if n > 1 << 26 { return Err(bad()); } self.skip(n) }
            9 => {
                let (kind, count) = (self.u32()?, self.long()?);
                if count > 10_000_000 { return Err(bad()); }
                if let Some(n) = size(kind) { return self.skip(count * n); }
                (0..count).try_for_each(|_| self.skip_value(kind, depth + 1))
            }
            _ => Err(bad()),
        }
    }
}
fn size(kind: u32) -> Option<u64> { match kind { 0 | 1 | 7 => Some(1), 2 | 3 => Some(2), 4..=6 => Some(4), 10..=12 => Some(8), _ => None } }

/// Fields found before a damaged entry are kept, as the settings page still offers such a file.
fn parse(path: &Path) -> Header {
    let mut h = Header { quant: quant_in_name(&path.file_name().unwrap_or_default().to_string_lossy()), size: fs::metadata(path).map_or(0, |m| m.len()), ..Header::default() };
    let read = (|| -> io::Result<()> {
        let mut r = Reader { file: BufReader::with_capacity(1 << 20, File::open(path)?), v1: false };
        let mut magic = [0; 4];
        if r.file.read_exact(&mut magic).is_err() || &magic != b"GGUF" { return Err(io::Error::other("不是有效的 GGUF 文件（魔数不匹配）")); }
        let version = r.u32()?;
        if !(1..=3).contains(&version) { return Err(io::Error::other(format!("不支持的 GGUF 版本: {version}"))); }
        r.v1 = version == 1;
        r.long()?;
        let entries = r.long()?;
        h.version = version;
        for _ in 0..entries.min(256) {
            let (key, kind) = (r.text(4096)?, r.u32()?);
            let template = key == "tokenizer.chat_template" || key.starts_with("tokenizer.chat_template.");
            match kind {
                8 if template => { let v = r.text(1 << 18)?.to_lowercase(); h.thinks |= v.contains("<think>") || v.contains("enable_thinking"); }
                8 if key == "general.name" => h.name = r.text(1 << 18)?.trim().into(),
                8 if key == "general.architecture" => h.architecture = r.text(1 << 18)?.trim().into(),
                4 | 5 if key == "general.file_type" => if let Some(q) = quant(r.u32()?) { h.quant = q.into(); },
                _ => r.skip_value(kind, 0)?,
            }
            if h.thinks && !(h.architecture.is_empty() || h.name.is_empty() || h.quant.is_empty()) { break; }
        }
        Ok(())
    })();
    if let Err(e) = read { h.problem = match e.kind() { io::ErrorKind::UnexpectedEof => "GGUF 文件不完整".into(), io::ErrorKind::InvalidData => "GGUF 文件已损坏".into(), _ => e.to_string() }; }
    h
}
pub fn header(path: &Path) -> Header {
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);
    let meta = match fs::metadata(path) { Ok(m) => m, Err(e) => return Header { problem: format!("无法访问文件: {e}"), ..Header::default() } };
    let stamp = (meta.len(), crate::py::mtime(&meta).to_bits());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, h)) = seen.get(path) { if *s == stamp { return h.clone(); } }
    let h = parse(path);
    seen.insert(path.into(), (stamp, h.clone()));
    h
}

#[test]
fn reads_what_is_there() {
    let text = |s: &str| [&(s.len() as u64).to_le_bytes()[..], s.as_bytes()].concat();
    let entry = |k: &str, kind: u32, v: Vec<u8>| [text(k), kind.to_le_bytes().to_vec(), v].concat();
    let list = [8u32.to_le_bytes().to_vec(), 2u64.to_le_bytes().to_vec(), text("a"), text("长")].concat();
    let body = [entry("general.architecture", 8, text(" qwen ")), entry("tokens", 9, list), entry("n", 4, vec![1, 0, 0, 0]), entry("tokenizer.chat_template", 8, text("x <THINK>")), entry("general.name", 8, text("N"))].concat();
    let path = std::env::temp_dir().join(format!("xy-gguf-{}.gguf", std::process::id()));
    let write = |count: u64, body: &[u8]| fs::write(&path, [b"GGUF".to_vec(), 3u32.to_le_bytes().to_vec(), 0u64.to_le_bytes().to_vec(), count.to_le_bytes().to_vec(), body.to_vec()].concat()).unwrap();
    write(5, &body);
    let h = parse(&path);
    assert_eq!((h.name.as_str(), h.architecture.as_str(), h.thinks, h.version, h.problem.as_str()), ("N", "qwen", true, 3, ""));
    write(5, &body[..body.len() - 3]);
    let h = parse(&path);
    assert_eq!((h.name.as_str(), h.architecture.as_str(), h.thinks, h.problem.is_empty()), ("", "qwen", true, false));
    assert!(h.view()["valid_gguf"] == true && h.view()["parse_warning"].is_string());
    write(1, &entry("general.file_type", 4, vec![15, 0, 0, 0]));
    assert_eq!(parse(&path).quant, "Q4_K_M");
    fs::write(&path, "nope").unwrap();
    assert!(parse(&path).version == 0 && parse(&path).view()["error"].is_string());
    let _ = fs::remove_file(path);
    assert_eq!(quant_in_name("Qwen3-4b-q4_k_m.gguf"), "Q4_K_M");
}
