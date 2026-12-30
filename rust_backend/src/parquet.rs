//! Reader for the flat Parquet files of the Arena data set (`hf_parquet.py`).
use serde_json::{Map, Number, Value};
use std::{collections::HashMap, io::Read};

const MAX_DECOMPRESSED: usize = 128 << 20;
const MAX_ROWS: usize = 1_000_000;
const MAX_COLLECTION: usize = 1_000_000;
const MAX_THRIFT_DEPTH: usize = 32;

/// Decompresses a raw Snappy block with an output cap to guard against corrupt inputs.
fn unsnappy(src: &[u8]) -> Result<Vec<u8>, String> {
    let mut pos = 0usize;
    let ulen = read_varint(src, &mut pos)?;
    let cap = (ulen as usize).min(src.len().saturating_mul(4)).min(MAX_DECOMPRESSED);
    let mut out = Vec::with_capacity(cap);
    while pos < src.len() {
        let tag = src[pos];
        pos += 1;
        let kind = tag & 0x03;
        if kind == 0 {
            let n = (tag >> 2) as usize;
            let ln = if n < 60 {
                n + 1
            } else {
                let nb = n - 59;
                if nb > 4 || pos.checked_add(nb).is_none_or(|e| e > src.len()) {
                    return Err("Snappy 字面量长度越界".into());
                }
                let mut v = 0usize;
                for i in 0..nb {
                    v |= (src[pos + i] as usize) << (i * 8);
                }
                pos += nb;
                v.checked_add(1).ok_or("Snappy 字面量长度溢出")?
            };
            let end = pos.checked_add(ln).filter(|&e| e <= src.len()).ok_or("Snappy 字面量数据截断")?;
            if out.len().saturating_add(ln) > MAX_DECOMPRESSED {
                return Err("Snappy 解压结果超出大小限制".into());
            }
            out.extend_from_slice(&src[pos..end]);
            pos = end;
        } else {
            let (ln, off) = match kind {
                1 => {
                    let b = *src.get(pos).ok_or("Snappy 拷贝偏移截断")? as usize;
                    pos += 1;
                    ((((tag >> 2) & 0x07) + 4) as usize, (((tag >> 5) as usize) << 8) | b)
                }
                2 => {
                    let end = pos.checked_add(2).filter(|&e| e <= src.len()).ok_or("Snappy 拷贝偏移截断")?;
                    let off = u16::from_le_bytes([src[pos], src[pos + 1]]) as usize;
                    pos = end;
                    (((tag >> 2) + 1) as usize, off)
                }
                _ => {
                    let end = pos.checked_add(4).filter(|&e| e <= src.len()).ok_or("Snappy 拷贝偏移截断")?;
                    let off = u32::from_le_bytes([src[pos], src[pos + 1], src[pos + 2], src[pos + 3]]) as usize;
                    pos = end;
                    (((tag >> 2) + 1) as usize, off)
                }
            };
            if off == 0 || off > out.len() {
                return Err(format!("非法 Snappy 回溯偏移: {off}"));
            }
            if out.len().saturating_add(ln) > MAX_DECOMPRESSED {
                return Err("Snappy 解压结果超出大小限制".into());
            }
            for _ in 0..ln {
                let b = out[out.len() - off];
                out.push(b);
            }
        }
    }
    Ok(out)
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let (mut res, mut shift) = (0u64, 0u32);
    loop {
        let b = *buf.get(*pos).ok_or("varint 截断")?;
        *pos += 1;
        if shift >= 64 {
            return Err("varint 溢出".into());
        }
        res |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(res);
        }
        shift += 7;
    }
}

fn zigzag(n: u64) -> i64 {
    ((n >> 1) as i64) ^ -((n & 1) as i64)
}

#[derive(Debug, PartialEq)]
enum ThriftVal {
    Bool(bool),
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<ThriftVal>),
    Struct(HashMap<i64, ThriftVal>),
    Skip,
}

impl ThriftVal {
    fn as_int(&self) -> Option<i64> {
        match self { Self::Int(n) => Some(*n), _ => None }
    }
    fn as_bool(&self) -> Option<bool> {
        match self { Self::Bool(b) => Some(*b), _ => None }
    }
    fn as_list(&self) -> Option<&[ThriftVal]> {
        match self { Self::List(l) => Some(l), _ => None }
    }
    fn as_struct(&self) -> Option<&HashMap<i64, ThriftVal>> {
        match self { Self::Struct(m) => Some(m), _ => None }
    }
    fn as_lossy_str(&self) -> Option<String> {
        match self { Self::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()), _ => None }
    }
}

fn decode_struct(buf: &[u8], pos: &mut usize, depth: usize) -> Result<HashMap<i64, ThriftVal>, String> {
    if depth > MAX_THRIFT_DEPTH {
        return Err("Thrift 嵌套层数过深".into());
    }
    let (mut out, mut fid) = (HashMap::new(), 0i64);
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        if b == 0 {
            break;
        }
        let (t, delta) = (b & 0x0F, (b >> 4) as i64);
        if delta != 0 {
            fid = fid.checked_add(delta).ok_or("Thrift field id 溢出")?;
        } else {
            let z = read_varint(buf, pos)?;
            fid = zigzag(z);
        }
        let val = decode_val(buf, pos, t, depth + 1)?;
        out.insert(fid, val);
    }
    Ok(out)
}

fn decode_val(buf: &[u8], pos: &mut usize, t: u8, depth: usize) -> Result<ThriftVal, String> {
    if depth > MAX_THRIFT_DEPTH {
        return Err("Thrift 嵌套层数过深".into());
    }
    match t {
        1 | 2 => Ok(ThriftVal::Bool(t == 1)),
        3 => {
            let b = *buf.get(*pos).ok_or("Thrift i8 截断")?;
            *pos += 1;
            Ok(ThriftVal::Int(b as i8 as i64))
        }
        4 | 5 | 6 => Ok(ThriftVal::Int(zigzag(read_varint(buf, pos)?))),
        7 => {
            let end = pos.checked_add(8).filter(|&e| e <= buf.len()).ok_or("Thrift double 截断")?;
            *pos = end;
            Ok(ThriftVal::Skip)
        }
        8 => {
            let ln = read_varint(buf, pos)? as usize;
            let end = pos.checked_add(ln).filter(|&e| e <= buf.len()).ok_or("Thrift binary 截断")?;
            let data = buf[*pos..end].to_vec();
            *pos = end;
            Ok(ThriftVal::Bytes(data))
        }
        9 | 10 => {
            let hdr = *buf.get(*pos).ok_or("Thrift list 头截断")?;
            *pos += 1;
            let (mut sz, et) = ((hdr >> 4) as usize, hdr & 0x0F);
            if sz == 15 {
                sz = read_varint(buf, pos)? as usize;
            }
            if sz > MAX_COLLECTION {
                return Err("Thrift list 长度过大".into());
            }
            let mut arr = Vec::with_capacity(sz.min(1024));
            for _ in 0..sz {
                arr.push(decode_val(buf, pos, et, depth + 1)?);
            }
            Ok(ThriftVal::List(arr))
        }
        11 => {
            let hdr = *buf.get(*pos).ok_or("Thrift map 头截断")?;
            *pos += 1;
            if hdr == 0 {
                return Ok(ThriftVal::Skip);
            }
            *pos -= 1;
            let sz = read_varint(buf, pos)? as usize;
            if sz > MAX_COLLECTION {
                return Err("Thrift map 长度过大".into());
            }
            let kv = *buf.get(*pos).ok_or("Thrift map 类型字节截断")?;
            *pos += 1;
            let (kt, vt) = (kv >> 4, kv & 0x0F);
            for _ in 0..sz {
                let _ = decode_val(buf, pos, kt, depth + 1)?;
                let _ = decode_val(buf, pos, vt, depth + 1)?;
            }
            Ok(ThriftVal::Skip)
        }
        12 => Ok(ThriftVal::Struct(decode_struct(buf, pos, depth + 1)?)),
        _ => Err(format!("不支持的 Thrift Compact 类型: {t}")),
    }
}

fn read_limited(mut reader: impl Read) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    reader
        .by_ref()
        .take((MAX_DECOMPRESSED + 1) as u64)
        .read_to_end(&mut out)
        .map_err(|e| format!("解压失败: {e}"))?;
    if out.len() > MAX_DECOMPRESSED {
        return Err("解压结果超出大小限制".into());
    }
    Ok(out)
}

fn decompress(raw: &[u8], codec: i64) -> Result<Vec<u8>, String> {
    match codec {
        0 => {
            if raw.len() > MAX_DECOMPRESSED {
                return Err("未压缩页超出大小限制".into());
            }
            Ok(raw.to_vec())
        }
        1 => unsnappy(raw),
        2 => read_limited(flate2::read::GzDecoder::new(raw)),
        6 => {
            let dec = zstd::stream::read::Decoder::new(raw).map_err(|e| format!("zstd 初始化失败: {e}"))?;
            read_limited(dec)
        }
        _ => Err(format!("不支持的 Parquet 压缩格式: {codec}")),
    }
}

fn decode_rle_hybrid(buf: &[u8], bit_width: u32, num_vals: usize) -> Result<Vec<u32>, String> {
    if num_vals > MAX_ROWS {
        return Err("RLE 值数量超出限制".into());
    }
    if bit_width == 0 {
        return Ok(vec![0; num_vals]);
    }
    if bit_width > 32 {
        return Err(format!("非法 RLE 位宽: {bit_width}"));
    }
    let mut out = Vec::with_capacity(num_vals.min(4096));
    let mut pos = 0usize;
    let mask = if bit_width == 32 { u32::MAX as u64 } else { (1u64 << bit_width) - 1 };
    let bw = bit_width as usize;
    while out.len() < num_vals && pos < buf.len() {
        let hdr = read_varint(buf, &mut pos)? as usize;
        if hdr & 1 != 0 {
            let n_groups = hdr >> 1;
            let total_bits = n_groups
                .checked_mul(8)
                .and_then(|v| v.checked_mul(bw))
                .ok_or("RLE bit-packed 长度溢出")?;
            let n_bytes = total_bits.div_ceil(8);
            let chunk_end = pos.saturating_add(n_bytes).min(buf.len());
            let chunk = &buf[pos..chunk_end];
            pos = pos.saturating_add(n_bytes);
            let take = n_groups.saturating_mul(8).min(num_vals - out.len());
            for i in 0..take {
                let bit_pos = i * bw;
                let byte_idx = bit_pos / 8;
                let bit_off = bit_pos % 8;
                let need = (bit_off + bw).div_ceil(8);
                let mut acc = 0u64;
                for k in 0..need {
                    let b = chunk.get(byte_idx + k).copied().unwrap_or(0) as u64;
                    acc |= b << (k * 8);
                }
                out.push(((acc >> bit_off) & mask) as u32);
            }
        } else {
            let count = hdr >> 1;
            let n_bytes = bw.div_ceil(8);
            let chunk_end = pos.saturating_add(n_bytes).min(buf.len());
            let chunk = &buf[pos..chunk_end];
            pos = pos.saturating_add(n_bytes);
            let mut val = 0u32;
            for (k, &b) in chunk.iter().enumerate() {
                val |= (b as u32) << (k * 8);
            }
            let take = count.min(num_vals - out.len());
            out.extend(std::iter::repeat(val).take(take));
        }
    }
    Ok(out)
}

fn f64_to_value(v: f64) -> Value {
    Number::from_f64(v).map_or(Value::Null, Value::Number)
}

fn decode_plain(buf: &[u8], ptype: i64, count: usize) -> Result<Vec<Value>, String> {
    if count > MAX_ROWS {
        return Err("PLAIN 值数量超出限制".into());
    }
    let mut vals = Vec::with_capacity(count.min(4096));
    let mut pos = 0usize;
    match ptype {
        6 => {
            for _ in 0..count {
                let len_end = pos.checked_add(4).filter(|&e| e <= buf.len()).ok_or("BYTE_ARRAY 长度截断")?;
                let ln = u32::from_le_bytes(buf[pos..len_end].try_into().unwrap()) as usize;
                pos = len_end;
                let str_end = pos.checked_add(ln).filter(|&e| e <= buf.len()).ok_or("BYTE_ARRAY 内容越界")?;
                vals.push(Value::String(String::from_utf8_lossy(&buf[pos..str_end]).into_owned()));
                pos = str_end;
            }
        }
        5 => {
            let need = count.checked_mul(8).filter(|&n| n <= buf.len()).ok_or("DOUBLE 数据截断")?;
            for chunk in buf[..need].chunks_exact(8) {
                vals.push(f64_to_value(f64::from_le_bytes(chunk.try_into().unwrap())));
            }
        }
        4 => {
            let need = count.checked_mul(4).filter(|&n| n <= buf.len()).ok_or("FLOAT 数据截断")?;
            for chunk in buf[..need].chunks_exact(4) {
                vals.push(f64_to_value(f32::from_le_bytes(chunk.try_into().unwrap()) as f64));
            }
        }
        2 => {
            let need = count.checked_mul(8).filter(|&n| n <= buf.len()).ok_or("INT64 数据截断")?;
            for chunk in buf[..need].chunks_exact(8) {
                vals.push(Value::from(i64::from_le_bytes(chunk.try_into().unwrap())));
            }
        }
        1 => {
            let need = count.checked_mul(4).filter(|&n| n <= buf.len()).ok_or("INT32 数据截断")?;
            for chunk in buf[..need].chunks_exact(4) {
                vals.push(Value::from(i32::from_le_bytes(chunk.try_into().unwrap())));
            }
        }
        0 => {
            let need = count.div_ceil(8);
            if need > buf.len() {
                return Err("BOOLEAN 数据截断".into());
            }
            for i in 0..count {
                vals.push(Value::Bool(((buf[i >> 3] >> (i & 7)) & 1) != 0));
            }
        }
        _ => return Err(format!("不支持的 Parquet 物理类型: {ptype}")),
    }
    Ok(vals)
}

fn non_neg_usize(v: i64, label: &str) -> Result<usize, String> {
    usize::try_from(v).map_err(|_| format!("Parquet {label} 为负数: {v}"))
}

fn lookup_dict(dict: Option<&[Value]>, idxs: &[u32]) -> Result<Vec<Value>, String> {
    let dict = dict.ok_or("缺少字典页")?;
    let mut out = Vec::with_capacity(idxs.len());
    for &i in idxs {
        let val = dict.get(i as usize).ok_or_else(|| format!("字典下标越界: {i}"))?;
        out.push(val.clone());
    }
    Ok(out)
}

fn extend_with_defs(col_vals: &mut Vec<Value>, defs: Option<&[u32]>, max_def: u32, non_null: Vec<Value>) -> Result<(), String> {
    match defs {
        None => col_vals.extend(non_null),
        Some(defs) => {
            let mut it = non_null.into_iter();
            for &d in defs {
                if d == max_def {
                    col_vals.push(it.next().ok_or("非空值数量少于定义层级")?);
                } else {
                    col_vals.push(Value::Null);
                }
            }
        }
    }
    Ok(())
}

/// Decodes a flat Parquet byte stream into a list of row objects preserving column order.
pub fn read(raw: &[u8]) -> Result<Vec<Value>, String> {
    if raw.len() < 12 || &raw[..4] != b"PAR1" || &raw[raw.len() - 4..] != b"PAR1" {
        return Err("不是合法的 Parquet 文件".into());
    }
    let flen = u32::from_le_bytes(raw[raw.len() - 8..raw.len() - 4].try_into().unwrap()) as usize;
    let footer_end = raw.len() - 8;
    let footer_start = footer_end
        .checked_sub(flen)
        .filter(|&s| s >= 4)
        .ok_or("Parquet footer 长度非法")?;
    let mut fpos = 0usize;
    let meta = decode_struct(&raw[footer_start..footer_end], &mut fpos, 0)?;

    let mut col_rep = HashMap::<String, i64>::new();
    if let Some(schema) = meta.get(&2).and_then(ThriftVal::as_list) {
        for elem in schema.iter().skip(1) {
            if let Some(m) = elem.as_struct() {
                if let Some(name) = m.get(&4).and_then(ThriftVal::as_lossy_str).filter(|s| !s.is_empty()) {
                    col_rep.insert(name, m.get(&3).and_then(ThriftVal::as_int).unwrap_or(1));
                }
            }
        }
    }

    let mut rows = Vec::new();
    let row_groups = meta.get(&4).and_then(ThriftVal::as_list).unwrap_or(&[]);
    for rg_val in row_groups {
        let Some(rg) = rg_val.as_struct() else { continue };
        let rg_rows = non_neg_usize(rg.get(&3).and_then(ThriftVal::as_int).unwrap_or(0), "row_group rows")?;
        if rg_rows == 0 {
            continue;
        }
        if rows.len().saturating_add(rg_rows) > MAX_ROWS {
            return Err("Parquet 总行数超出限制".into());
        }

        // Preserve column insertion order while overwriting duplicate names in place like Python dict.
        let mut cols_data: Vec<(String, Vec<Value>)> = Vec::new();
        let cols = rg.get(&1).and_then(ThriftVal::as_list).unwrap_or(&[]);
        for col_val in cols {
            let Some(col) = col_val.as_struct() else { continue };
            let cm = col.get(&3).and_then(ThriftVal::as_struct).ok_or("Parquet 列缺少 metadata")?;
            let cname = cm
                .get(&3)
                .and_then(ThriftVal::as_list)
                .and_then(|p| p.last())
                .and_then(ThriftVal::as_lossy_str)
                .unwrap_or_default();
            let ptype = cm.get(&1).and_then(ThriftVal::as_int).ok_or("Parquet 列缺少物理类型")?;
            let codec = cm.get(&4).and_then(ThriftVal::as_int).ok_or("Parquet 列缺少压缩类型")?;
            let total_csize = non_neg_usize(cm.get(&7).and_then(ThriftVal::as_int).ok_or("Parquet 列缺少压缩大小")?, "total_csize")?;
            let data_off = non_neg_usize(cm.get(&9).and_then(ThriftVal::as_int).ok_or("Parquet 列缺少数据偏移")?, "data_off")?;
            let dict_off = cm.get(&11).and_then(ThriftVal::as_int).filter(|&d| d >= 0).map(|d| d as usize);
            let start = dict_off.map_or(data_off, |d| d.min(data_off));
            let end = start
                .checked_add(total_csize)
                .filter(|&e| e <= footer_start)
                .ok_or("Parquet 列数据范围越界")?;

            let mut pos = start;
            let mut dictionary: Option<Vec<Value>> = None;
            let mut col_vals = Vec::with_capacity(rg_rows.min(4096));
            let max_def = if col_rep.get(&cname).copied().unwrap_or(1) == 1 { 1u32 } else { 0u32 };

            while pos < end && col_vals.len() < rg_rows {
                let ph = decode_struct(&raw[..end], &mut pos, 0)?;
                let pt = ph.get(&1).and_then(ThriftVal::as_int).ok_or("Parquet 页头缺少类型")?;
                let c_sz = non_neg_usize(ph.get(&3).and_then(ThriftVal::as_int).ok_or("Parquet 页头缺少压缩大小")?, "page c_sz")?;
                let page_end = pos.checked_add(c_sz).filter(|&e| e <= end).ok_or("Parquet 页数据越界")?;

                if pt == 3 {
                    let dph2 = ph.get(&8).and_then(ThriftVal::as_struct).ok_or("Parquet DataPageV2 缺少页头")?;
                    let n_vals = non_neg_usize(dph2.get(&1).and_then(ThriftVal::as_int).ok_or("DataPageV2 缺少 num_values")?, "n_vals")?;
                    let n_nulls = non_neg_usize(dph2.get(&2).and_then(ThriftVal::as_int).ok_or("DataPageV2 缺少 num_nulls")?, "n_nulls")?;
                    let enc = dph2.get(&4).and_then(ThriftVal::as_int).ok_or("DataPageV2 缺少编码")?;
                    let def_len = non_neg_usize(dph2.get(&5).and_then(ThriftVal::as_int).ok_or("DataPageV2 缺少 def_len")?, "def_len")?;
                    let rep_len = non_neg_usize(dph2.get(&6).and_then(ThriftVal::as_int).ok_or("DataPageV2 缺少 rep_len")?, "rep_len")?;
                    let is_comp = dph2.get(&7).and_then(ThriftVal::as_bool).unwrap_or(true);

                    let levels_len = rep_len.checked_add(def_len).filter(|&l| l <= c_sz).ok_or("DataPageV2 层级长度越界")?;
                    let levels = &raw[pos..pos + levels_len];
                    let body_raw = &raw[pos + levels_len..page_end];
                    let body = if is_comp { decompress(body_raw, codec)? } else { body_raw.to_vec() };
                    pos = page_end;

                    let defs = if max_def > 0 { Some(decode_rle_hybrid(&levels[rep_len..], 1, n_vals)?) } else { None };
                    let n_non_null = n_vals.checked_sub(n_nulls).ok_or("DataPageV2 空值数大于总数")?;
                    let non_null = if enc == 2 || enc == 8 {
                        if n_non_null == 0 {
                            Vec::new()
                        } else {
                            let bw = *body.first().ok_or("DataPageV2 缺少字典位宽")? as u32;
                            let idxs = decode_rle_hybrid(&body[1..], bw, n_non_null)?;
                            lookup_dict(dictionary.as_deref(), &idxs)?
                        }
                    } else {
                        decode_plain(&body, ptype, n_non_null)?
                    };
                    extend_with_defs(&mut col_vals, defs.as_deref(), max_def, non_null)?;
                    continue;
                }

                let page_bytes = decompress(&raw[pos..page_end], codec)?;
                pos = page_end;
                if pt == 2 {
                    let dph = ph.get(&7).and_then(ThriftVal::as_struct).ok_or("Parquet 字典页缺少页头")?;
                    let n = non_neg_usize(dph.get(&1).and_then(ThriftVal::as_int).ok_or("字典页缺少 num_values")?, "dict n")?;
                    dictionary = Some(decode_plain(&page_bytes, ptype, n)?);
                } else if pt == 0 {
                    let dph = ph.get(&5).and_then(ThriftVal::as_struct).ok_or("Parquet DataPage 缺少页头")?;
                    let n_vals = non_neg_usize(dph.get(&1).and_then(ThriftVal::as_int).ok_or("DataPage 缺少 num_values")?, "n_vals")?;
                    let enc = dph.get(&2).and_then(ThriftVal::as_int).ok_or("DataPage 缺少编码")?;
                    let mut p = 0usize;
                    let (defs, n_non_null) = if max_def > 0 {
                        let len_end = p.checked_add(4).filter(|&e| e <= page_bytes.len()).ok_or("DataPage def_len 截断")?;
                        let def_len = u32::from_le_bytes(page_bytes[p..len_end].try_into().unwrap()) as usize;
                        p = len_end;
                        let def_end = p.checked_add(def_len).filter(|&e| e <= page_bytes.len()).ok_or("DataPage def 数据越界")?;
                        let defs = decode_rle_hybrid(&page_bytes[p..def_end], 1, n_vals)?;
                        p = def_end;
                        let count = defs.iter().filter(|&&d| d == max_def).count();
                        (Some(defs), count)
                    } else {
                        (None, n_vals)
                    };
                    let non_null = if enc == 2 || enc == 8 {
                        if n_non_null == 0 {
                            Vec::new()
                        } else {
                            let bw = *page_bytes.get(p).ok_or("DataPage 缺少字典位宽")? as u32;
                            p += 1;
                            let idxs = decode_rle_hybrid(&page_bytes[p..], bw, n_non_null)?;
                            lookup_dict(dictionary.as_deref(), &idxs)?
                        }
                    } else {
                        decode_plain(&page_bytes[p..], ptype, n_non_null)?
                    };
                    extend_with_defs(&mut col_vals, defs.as_deref(), max_def, non_null)?;
                }
            }

            if let Some(existing) = cols_data.iter_mut().find(|(k, _)| *k == cname) {
                existing.1 = col_vals;
            } else {
                cols_data.push((cname, col_vals));
            }
        }

        for i in 0..rg_rows {
            let mut row = Map::with_capacity(cols_data.len());
            for (k, vals) in &cols_data {
                row.insert(k.clone(), vals.get(i).cloned().unwrap_or(Value::Null));
            }
            rows.push(Value::Object(row));
        }
    }

    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use serde_json::json;
    use std::io::Write;

    fn varint(mut n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let b = (n & 0x7F) as u8;
            n >>= 7;
            if n != 0 {
                out.push(b | 0x80);
            } else {
                out.push(b);
                return out;
            }
        }
    }

    fn zigzag_u(n: i64) -> u64 {
        ((n << 1) ^ (n >> 63)) as u64
    }

    enum EncVal {
        Int(i64),
        Bool,
        Bytes(Vec<u8>),
        List(u8, Vec<EncVal>),
        Struct(Vec<(i64, u8, EncVal)>),
    }

    fn encode_struct(fields: &[(i64, u8, EncVal)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut last = 0i64;
        for (fid, tid, val) in fields {
            let delta = *fid - last;
            if (1..=15).contains(&delta) {
                out.push(((delta as u8) << 4) | tid);
            } else {
                out.push(*tid);
                out.extend(varint(zigzag_u(*fid)));
            }
            last = *fid;
            encode_val(&mut out, *tid, val);
        }
        out.push(0);
        out
    }

    fn encode_val(out: &mut Vec<u8>, tid: u8, val: &EncVal) {
        match (tid, val) {
            (1 | 2, EncVal::Bool) => {}
            (4 | 5 | 6, EncVal::Int(n)) => out.extend(varint(zigzag_u(*n))),
            (8, EncVal::Bytes(b)) => {
                out.extend(varint(b.len() as u64));
                out.extend(b);
            }
            (9, EncVal::List(et, items)) => {
                if items.len() < 15 {
                    out.push(((items.len() as u8) << 4) | et);
                } else {
                    out.push((15 << 4) | et);
                    out.extend(varint(items.len() as u64));
                }
                for item in items {
                    encode_val(out, *et, item);
                }
            }
            (12, EncVal::Struct(s)) => out.extend(encode_struct(s)),
            _ => unreachable!(),
        }
    }

    fn build_minimal_parquet(names: &[&str], scores: &[f64], codec: i64) -> Vec<u8> {
        let n = names.len() as i64;
        let mut c1_plain = Vec::new();
        for s in names {
            c1_plain.extend((s.len() as u32).to_le_bytes());
            c1_plain.extend(s.as_bytes());
        }
        let mut c2_plain = Vec::new();
        for &v in scores {
            c2_plain.extend(v.to_le_bytes());
        }
        let compress = |raw: &[u8]| -> Vec<u8> {
            match codec {
                0 => raw.to_vec(),
                2 => {
                    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                    e.write_all(raw).unwrap();
                    e.finish().unwrap()
                }
                6 => zstd::stream::encode_all(raw, 1).unwrap(),
                _ => unreachable!(),
            }
        };
        let (c1_body, c2_body) = (compress(&c1_plain), compress(&c2_plain));
        let ph1 = encode_struct(&[
            (1, 5, EncVal::Int(0)),
            (2, 5, EncVal::Int(c1_plain.len() as i64)),
            (3, 5, EncVal::Int(c1_body.len() as i64)),
            (5, 12, EncVal::Struct(vec![(1, 5, EncVal::Int(n)), (2, 5, EncVal::Int(0)), (3, 5, EncVal::Int(0)), (4, 5, EncVal::Int(0))])),
        ]);
        let ph2 = encode_struct(&[
            (1, 5, EncVal::Int(0)),
            (2, 5, EncVal::Int(c2_plain.len() as i64)),
            (3, 5, EncVal::Int(c2_body.len() as i64)),
            (5, 12, EncVal::Struct(vec![(1, 5, EncVal::Int(n)), (2, 5, EncVal::Int(0)), (3, 5, EncVal::Int(0)), (4, 5, EncVal::Int(0))])),
        ]);
        let off1 = 4i64;
        let mut c1_chunk = ph1;
        c1_chunk.extend(&c1_body);
        let off2 = off1 + c1_chunk.len() as i64;
        let mut c2_chunk = ph2;
        c2_chunk.extend(&c2_body);
        let cm = |ptype: i64, name: &[u8], chunk_len: usize, off: i64| {
            vec![
                (1, 5, EncVal::Int(ptype)),
                (2, 9, EncVal::List(5, vec![EncVal::Int(0)])),
                (3, 9, EncVal::List(8, vec![EncVal::Bytes(name.to_vec())])),
                (4, 5, EncVal::Int(codec)),
                (5, 6, EncVal::Int(n)),
                (6, 6, EncVal::Int(chunk_len as i64)),
                (7, 6, EncVal::Int(chunk_len as i64)),
                (9, 6, EncVal::Int(off)),
            ]
        };
        let rg = vec![
            (1, 9, EncVal::List(12, vec![
                EncVal::Struct(vec![(2, 6, EncVal::Int(0)), (3, 12, EncVal::Struct(cm(6, b"model_name", c1_chunk.len(), off1)))]),
                EncVal::Struct(vec![(2, 6, EncVal::Int(0)), (3, 12, EncVal::Struct(cm(5, b"score", c2_chunk.len(), off2)))]),
            ])),
            (2, 6, EncVal::Int((c1_chunk.len() + c2_chunk.len()) as i64)),
            (3, 6, EncVal::Int(n)),
        ];
        let schema = vec![
            EncVal::Struct(vec![(4, 8, EncVal::Bytes(b"schema".to_vec())), (5, 5, EncVal::Int(2))]),
            EncVal::Struct(vec![(1, 5, EncVal::Int(6)), (3, 5, EncVal::Int(0)), (4, 8, EncVal::Bytes(b"model_name".to_vec()))]),
            EncVal::Struct(vec![(1, 5, EncVal::Int(5)), (3, 5, EncVal::Int(0)), (4, 8, EncVal::Bytes(b"score".to_vec()))]),
        ];
        let footer = encode_struct(&[
            (1, 5, EncVal::Int(1)),
            (2, 9, EncVal::List(12, schema)),
            (3, 6, EncVal::Int(n)),
            (4, 9, EncVal::List(12, vec![EncVal::Struct(rg)])),
        ]);
        let mut out = b"PAR1".to_vec();
        out.extend(&c1_chunk);
        out.extend(&c2_chunk);
        out.extend(&footer);
        out.extend((footer.len() as u32).to_le_bytes());
        out.extend(b"PAR1");
        out
    }

    #[test]
    fn whole_parquet_reader_and_codecs() {
        // Synthetic sample from test_hf_parquet_native.py
        let raw = base64::engine::general_purpose::STANDARD
            .decode("UEFSMRUAFTIVMiwVBBUAFQAVAAAACQAAAOagt+acrOeUsggAAABTYW1wbGUgQhUAFSAVICwVBBUAFQAVAAAAAAAAAAAA8j8AAAAAAAAAgBUCGTxIBnNjaGVtYRUEABUMJQAYCm1vZGVsX25hbWUAFQolABgFc2NvcmUAFgQZHBksJgAcFQwZFQAZGAptb2RlbF9uYW1lFQAWBBZUFlQmCAAAJgAcFQoZFQAZGAVzY29yZRUAFgQWQhZCJlwAABaWARYEAAB2AAAAUEFSMQ==")
            .unwrap();
        let rows = read(&raw).unwrap();
        assert_eq!(rows, vec![json!({"model_name": "样本甲", "score": 1.125}), json!({"model_name": "Sample B", "score": -0.0})]);
        assert!(rows[1]["score"].as_f64().unwrap().is_sign_negative());

        for codec in [0, 2, 6] {
            let pq = build_minimal_parquet(&["GLM-5.4 (Max)", "Claude Fable 5.2"], &[1488.5, 1520.0], codec);
            let rows = read(&pq).unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["model_name"], "GLM-5.4 (Max)");
            assert_eq!(rows[1]["score"], 1520.0);
        }
    }

    #[test]
    fn snappy_literals_overlap_and_invalid() {
        let compressed = [5u8, 4 << 2, b'h', b'e', b'l', b'l', b'o'];
        assert_eq!(unsnappy(&compressed).unwrap(), b"hello");

        for size in [1usize, 11, 60, 61, 140, 512, 8192] {
            let value = vec![b'a'; size];
            let n = size - 1;
            let mut raw = varint(size as u64);
            if size <= 60 {
                raw.push((n as u8) << 2);
            } else {
                let len_bytes = n.to_le_bytes();
                let nb = len_bytes.iter().rposition(|&b| b != 0).map_or(1, |i| i + 1);
                raw.push(((59 + nb) as u8) << 2);
                raw.extend(&len_bytes[..nb]);
            }
            raw.extend(&value);
            assert_eq!(unsnappy(&raw).unwrap(), value);
        }
        for (tag, width) in [(1u8, 1usize), ((3 << 2) | 2, 2), ((3 << 2) | 3, 4)] {
            let mut raw = vec![5, 0, b'a', tag, 1];
            raw.resize(raw.len() + width - 1, 0);
            assert_eq!(unsnappy(&raw).unwrap(), b"aaaaa");
        }
        assert_eq!(unsnappy(b"\x40\x00a").unwrap(), b"a");
        assert!(unsnappy(b"\x04\x01\x00").is_err());
        assert!(unsnappy(b"").is_err());
    }

    #[test]
    fn hybrid_rle_plain_and_compact() {
        // Bit-packed + RLE across widths 1..=32
        let mut seed = 792u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed >> 32
        };
        for width in 1..=32u32 {
            let mask = if width == 32 { u32::MAX as u64 } else { (1u64 << width) - 1 };
            let vals: Vec<u32> = (0..16).map(|_| (next() & mask) as u32).collect();
            let run = (next() & mask) as u32;
            let mut packed = vec![0u8; 2 * width as usize];
            for (i, &v) in vals.iter().enumerate() {
                let bit = i * width as usize;
                for b in 0..width as usize {
                    if ((v as u64) >> b) & 1 != 0 {
                        packed[(bit + b) / 8] |= 1 << ((bit + b) % 8);
                    }
                }
            }
            let mut raw = vec![0x05];
            raw.extend(&packed);
            raw.push(0x10);
            let n_bytes = (width as usize).div_ceil(8);
            raw.extend(&run.to_le_bytes()[..n_bytes]);
            for count in [1, 7, 8, 12, 20] {
                let mut want = vals.clone();
                want.extend(std::iter::repeat(run).take(8));
                want.truncate(count);
                assert_eq!(decode_rle_hybrid(&raw, width, count).unwrap(), want);
            }
        }
        assert_eq!(decode_rle_hybrid(b"", 0, 3).unwrap(), vec![0, 0, 0]);
        assert_eq!(decode_rle_hybrid(b"\x10\xff", 2, 4).unwrap(), vec![255, 255, 255, 255]);

        // PLAIN types
        let mut i32_raw = Vec::new();
        for v in [i32::MIN, 0, i32::MAX] { i32_raw.extend(v.to_le_bytes()); }
        assert_eq!(decode_plain(&i32_raw, 1, 3).unwrap(), vec![json!(i32::MIN), json!(0), json!(i32::MAX)]);
        let mut i64_raw = Vec::new();
        for v in [i64::MIN, 0, i64::MAX] { i64_raw.extend(v.to_le_bytes()); }
        assert_eq!(decode_plain(&i64_raw, 2, 3).unwrap(), vec![json!(i64::MIN), json!(0), json!(i64::MAX)]);
        assert_eq!(decode_plain(b"\x5a\xff", 0, 9).unwrap(), vec![json!(false), json!(true), json!(false), json!(true), json!(true), json!(false), json!(true), json!(false), json!(true)]);
        let mut invalid_utf8 = 2u32.to_le_bytes().to_vec();
        invalid_utf8.extend([0xff, 0x00]);
        assert_eq!(decode_plain(&invalid_utf8, 6, 1).unwrap(), vec![json!("\u{fffd}\0")]);
        assert!(decode_plain(b"\x09\x00\x00\x00two", 6, 1).is_err());

        // Compact struct with nested list and no terminator
        let nested = [0x19, 0x2C, 0x18, 1, b'a', 0, 0x18, 1, b'b', 0, 0x15, 5, 0];
        let mut pos = 0;
        let obj = decode_struct(&nested, &mut pos, 0).unwrap();
        assert_eq!(pos, nested.len());
        assert_eq!(obj[&2].as_int(), Some(-3));
        let mut pos2 = 0;
        let obj2 = decode_struct(b"\x15\x02", &mut pos2, 0).unwrap();
        assert_eq!(obj2[&1].as_int(), Some(1));
    }

    #[test]
    fn dictionary_nullable_v2_and_corrupt_files() {
        // Optional column using Dictionary + DataPageV2 (uncompressed) with a null in the middle.
        let mut dict_plain = Vec::new();
        for s in ["alpha", "beta"] {
            dict_plain.extend((s.len() as u32).to_le_bytes());
            dict_plain.extend(s.as_bytes());
        }
        let dict_hdr = encode_struct(&[
            (1, 5, EncVal::Int(2)),
            (2, 5, EncVal::Int(dict_plain.len() as i64)),
            (3, 5, EncVal::Int(dict_plain.len() as i64)),
            (7, 12, EncVal::Struct(vec![(1, 5, EncVal::Int(2)), (2, 5, EncVal::Int(0))])),
        ]);
        // defs: [1, 0, 1] -> bit-packed 1 group (hdr = 3), byte = 0b101 = 5
        let defs = [3u8, 0b101];
        // indices: bit_width=1, bit-packed [0, 1] -> hdr=3, byte=0b10 = 2
        let body = [1u8, 3, 0b10];
        let v2_hdr = encode_struct(&[
            (1, 5, EncVal::Int(3)),
            (2, 5, EncVal::Int((defs.len() + body.len()) as i64)),
            (3, 5, EncVal::Int((defs.len() + body.len()) as i64)),
            (8, 12, EncVal::Struct(vec![
                (1, 5, EncVal::Int(3)),
                (2, 5, EncVal::Int(1)),
                (3, 5, EncVal::Int(3)),
                (4, 5, EncVal::Int(8)),
                (5, 5, EncVal::Int(defs.len() as i64)),
                (6, 5, EncVal::Int(0)),
                (7, 2, EncVal::Bool),
            ])),
        ]);
        let dict_off = 4i64;
        let data_off = dict_off + (dict_hdr.len() + dict_plain.len()) as i64;
        let mut chunk = Vec::new();
        chunk.extend(&dict_hdr);
        chunk.extend(&dict_plain);
        chunk.extend(&v2_hdr);
        chunk.extend(&defs);
        chunk.extend(&body);
        let cm = vec![
            (1, 5, EncVal::Int(6)),
            (2, 9, EncVal::List(5, vec![EncVal::Int(8)])),
            (3, 9, EncVal::List(8, vec![EncVal::Bytes(b"label".to_vec())])),
            (4, 5, EncVal::Int(0)),
            (5, 6, EncVal::Int(3)),
            (6, 6, EncVal::Int(chunk.len() as i64)),
            (7, 6, EncVal::Int(chunk.len() as i64)),
            (9, 6, EncVal::Int(data_off)),
            (11, 6, EncVal::Int(dict_off)),
        ];
        let rg = vec![
            (1, 9, EncVal::List(12, vec![EncVal::Struct(vec![(2, 6, EncVal::Int(0)), (3, 12, EncVal::Struct(cm))])])),
            (2, 6, EncVal::Int(chunk.len() as i64)),
            (3, 6, EncVal::Int(3)),
        ];
        let schema = vec![
            EncVal::Struct(vec![(4, 8, EncVal::Bytes(b"schema".to_vec())), (5, 5, EncVal::Int(1))]),
            EncVal::Struct(vec![(1, 5, EncVal::Int(6)), (3, 5, EncVal::Int(1)), (4, 8, EncVal::Bytes(b"label".to_vec()))]),
        ];
        let footer = encode_struct(&[(1, 5, EncVal::Int(1)), (2, 9, EncVal::List(12, schema)), (3, 6, EncVal::Int(3)), (4, 9, EncVal::List(12, vec![EncVal::Struct(rg)]))]);
        let mut raw = b"PAR1".to_vec();
        raw.extend(&chunk);
        raw.extend(&footer);
        raw.extend((footer.len() as u32).to_le_bytes());
        raw.extend(b"PAR1");
        assert_eq!(read(&raw).unwrap(), vec![json!({"label": "alpha"}), json!({"label": null}), json!({"label": "beta"})]);

        // Corrupt / hostile files must return Err, never panic
        for bad in [&b""[..], b"PAR1", b"PAR1\x00\x00\x00\x00PAR2", b"PAR1\xff\xff\xff\x7fPAR1"] {
            assert!(read(bad).is_err());
        }
        assert!(lookup_dict(Some(&[json!("a")]), &[5]).is_err());
        assert!(lookup_dict(None, &[0]).is_err());
    }
}
