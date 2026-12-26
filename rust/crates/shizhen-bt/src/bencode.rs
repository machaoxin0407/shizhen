use std::collections::BTreeMap;

use shizhen_model::{EngineError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BVal {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<BVal>),
    Dict(BTreeMap<Vec<u8>, BVal>),
}

impl BVal {
    pub fn as_dict(&self) -> Option<&BTreeMap<Vec<u8>, BVal>> {
        match self {
            BVal::Dict(d) => Some(d),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[BVal]> {
        match self {
            BVal::List(l) => Some(l),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            BVal::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<String> {
        self.as_bytes()
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            BVal::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn get(&self, key: &[u8]) -> Option<&BVal> {
        self.as_dict()?.get(key)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            BVal::Int(n) => {
                out.push(b'i');
                out.extend_from_slice(n.to_string().as_bytes());
                out.push(b'e');
            }
            BVal::Bytes(b) => {
                out.extend_from_slice(b.len().to_string().as_bytes());
                out.push(b':');
                out.extend_from_slice(b);
            }
            BVal::List(list) => {
                out.push(b'l');
                for item in list {
                    item.encode_into(out);
                }
                out.push(b'e');
            }
            BVal::Dict(dict) => {
                out.push(b'd');
                for (k, v) in dict {
                    out.extend_from_slice(k.len().to_string().as_bytes());
                    out.push(b':');
                    out.extend_from_slice(k);
                    v.encode_into(out);
                }
                out.push(b'e');
            }
        }
    }
}

pub fn decode(data: &[u8]) -> Result<BVal> {
    let mut pos = 0usize;
    let val = parse_val(data, &mut pos, 0)?;
    Ok(val)
}

/// Decode a bencoded value at the start of `data` and return `(value, consumed_bytes)`.
pub fn decode_prefix(data: &[u8]) -> Result<(BVal, usize)> {
    let mut pos = 0usize;
    let val = parse_val(data, &mut pos, 0)?;
    Ok((val, pos))
}

/// Decode a top-level bencoded dictionary and ALSO return the exact raw byte slice
/// of its `info` value (preserving exact hash even if keys were unusual), or if `data`
/// is already a bare `info` dictionary (from BEP 9 `ut_metadata`), return `(val, data)`.
pub fn decode_with_raw_info(data: &[u8]) -> Result<(BVal, Vec<u8>)> {
    let mut pos = 0usize;
    if data.first() != Some(&b'd') {
        return Err(EngineError::msg("种子元数据不是有效的字典结构。"));
    }
    pos += 1;
    let mut map = BTreeMap::new();
    let mut info_slice: Option<Vec<u8>> = None;
    while pos < data.len() && data[pos] != b'e' {
        let key = parse_bytes(data, &mut pos)?;
        let val_start = pos;
        let val = parse_val(data, &mut pos, 1)?;
        let val_end = pos;
        if key == b"info" {
            info_slice = Some(data[val_start..val_end].to_vec());
        }
        map.insert(key, val);
    }
    if pos >= data.len() || data[pos] != b'e' {
        return Err(EngineError::msg("种子元数据不完整。"));
    }
    let dict = BVal::Dict(map);
    if let Some(raw_info) = info_slice {
        Ok((dict, raw_info))
    } else if dict.get(b"piece length").is_some() && dict.get(b"name").is_some() {
        // Bare info dictionary (e.g. from BEP 9 ut_metadata)
        let raw_info = data[..=pos].to_vec();
        let mut outer = BTreeMap::new();
        outer.insert(b"info".to_vec(), dict);
        Ok((BVal::Dict(outer), raw_info))
    } else {
        Err(EngineError::msg("种子文件缺少有效的 info 信息。"))
    }
}

fn parse_val(data: &[u8], pos: &mut usize, depth: usize) -> Result<BVal> {
    if depth > 64 {
        return Err(EngineError::msg("种子元数据嵌套过深。"));
    }
    let b = *data.get(*pos).ok_or_else(|| EngineError::msg("种子数据意外结束。"))?;
    match b {
        b'i' => {
            *pos += 1;
            let start = *pos;
            while *pos < data.len() && data[*pos] != b'e' {
                *pos += 1;
            }
            if *pos >= data.len() {
                return Err(EngineError::msg("种子整数缺少结束符。"));
            }
            let s = std::str::from_utf8(&data[start..*pos])
                .map_err(|_| EngineError::msg("种子整数格式无效。"))?;
            let n = s
                .parse::<i64>()
                .map_err(|_| EngineError::msg("种子整数格式无效。"))?;
            *pos += 1;
            Ok(BVal::Int(n))
        }
        b'l' => {
            *pos += 1;
            let mut list = Vec::new();
            while *pos < data.len() && data[*pos] != b'e' {
                list.push(parse_val(data, pos, depth + 1)?);
            }
            if *pos >= data.len() {
                return Err(EngineError::msg("种子列表缺少结束符。"));
            }
            *pos += 1;
            Ok(BVal::List(list))
        }
        b'd' => {
            *pos += 1;
            let mut map = BTreeMap::new();
            while *pos < data.len() && data[*pos] != b'e' {
                let k = parse_bytes(data, pos)?;
                let v = parse_val(data, pos, depth + 1)?;
                map.insert(k, v);
            }
            if *pos >= data.len() {
                return Err(EngineError::msg("种子字典缺少结束符。"));
            }
            *pos += 1;
            Ok(BVal::Dict(map))
        }
        b'0'..=b'9' => Ok(BVal::Bytes(parse_bytes(data, pos)?)),
        _ => Err(EngineError::msg("种子元数据包含非法字节。")),
    }
}

fn parse_bytes(data: &[u8], pos: &mut usize) -> Result<Vec<u8>> {
    let start = *pos;
    while *pos < data.len() && data[*pos].is_ascii_digit() {
        *pos += 1;
    }
    if *pos == start || *pos >= data.len() || data[*pos] != b':' {
        return Err(EngineError::msg("种子字节串长度格式无效。"));
    }
    let len_str = std::str::from_utf8(&data[start..*pos])
        .map_err(|_| EngineError::msg("种子字节串长度无效。"))?;
    let len: usize = len_str
        .parse()
        .map_err(|_| EngineError::msg("种子字节串长度无效。"))?;
    *pos += 1;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| EngineError::msg("种子字节串长度溢出。"))?;
    if end > data.len() {
        return Err(EngineError::msg("种子字节串超出文件边界。"));
    }
    let out = data[*pos..end].to_vec();
    *pos = end;
    Ok(out)
}
