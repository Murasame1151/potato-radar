//! dicts keep their value, everything else (class instances such as CamouflageInfo) is parsed and dropped.
use anyhow::{bail, Context, Result};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Obj {
    Int(i64),
    Float(f64),
    /// str or unicode, as bytes.
    Bytes(Vec<u8>),
    /// list or tuple.
    Seq(Vec<Obj>),
    /// (key, value) as written: a key set twice is here twice.
    Dict(Vec<(Obj, Obj)>),
    Other,
}

/// Objects live in an arena so that a memoised list can still be appended to after it was stored.
enum Node {
    Leaf(Obj),
    Seq(Vec<usize>),
    /// key, value, key, value, ...
    Dict(Vec<usize>),
}

struct Vm<'a> {
    b: &'a [u8],
    nodes: Vec<Node>,
    stack: Vec<usize>,
    marks: Vec<usize>,
    memo: HashMap<u64, usize>,
}

impl<'a> Vm<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.b.len() < n {
            bail!("pickle 提前结束");
        }
        let (head, rest) = self.b.split_at(n);
        self.b = rest;
        Ok(head)
    }

    fn uint(&mut self, n: usize) -> Result<u64> {
        Ok(self.take(n)?.iter().rev().fold(0, |v, b| v << 8 | *b as u64))
    }

    fn line(&mut self) -> Result<&'a [u8]> {
        let n = self.b.iter().position(|b| *b == b'\n').context("pickle 提前结束")?;
        let line = &self.b[..n];
        self.b = &self.b[n + 1..];
        Ok(line)
    }

    fn push_node(&mut self, node: Node) {
        self.nodes.push(node);
        self.stack.push(self.nodes.len() - 1);
    }

    fn push(&mut self, obj: Obj) {
        self.push_node(Node::Leaf(obj));
    }

    /// The memo key after PUT / GET (`text`), BINPUT / BINGET (`small`) or LONG_BINPUT / LONG_BINGET.
    fn memo_key(&mut self, text: bool, small: bool) -> Result<u64> {
        Ok(if text { std::str::from_utf8(self.line()?)?.parse()? } else { self.uint(if small { 1 } else { 4 })? })
    }

    fn pop(&mut self) -> Result<usize> {
        self.stack.pop().context("pickle 栈空了")
    }

    fn pop_mark(&mut self) -> Result<Vec<usize>> {
        let at = self.marks.pop().context("pickle 缺 MARK")?;
        if at > self.stack.len() {
            bail!("pickle 栈乱了");
        }
        Ok(self.stack.split_off(at))
    }

    fn top(&self) -> Result<usize> {
        self.stack.last().copied().context("pickle 栈空了")
    }

    fn extend(&mut self, items: Vec<usize>) -> Result<()> {
        let top = self.top()?;
        if let Node::Seq(v) | Node::Dict(v) = &mut self.nodes[top] {
            v.extend(items);
        }
        Ok(())
    }

    fn long(&mut self, n: usize) -> Result<()> {
        let b = self.take(n)?;
        // little-endian two's complement; longer than 8 bytes cannot be an id or a health value
        let obj = if n > 8 { Obj::Other } else {
            let mut buf = [if b.last().is_some_and(|x| x & 0x80 != 0) { 0xff } else { 0 }; 8];
            buf[..n].copy_from_slice(b);
            Obj::Int(i64::from_le_bytes(buf))
        };
        self.push(obj);
        Ok(())
    }

    fn resolve(&self, at: usize, depth: usize) -> Obj {
        match &self.nodes[at] {
            Node::Leaf(o) => o.clone(),
            Node::Seq(_) | Node::Dict(_) if depth > 32 => Obj::Other, // a list that contains itself
            Node::Seq(v) => Obj::Seq(v.iter().map(|i| self.resolve(*i, depth + 1)).collect()),
            Node::Dict(v) => Obj::Dict(v.as_chunks::<2>().0.iter().map(|[k, v]| (self.resolve(*k, depth + 1), self.resolve(*v, depth + 1))).collect()),
        }
    }

    fn run(&mut self) -> Result<Obj> {
        loop {
            let op = self.take(1)?[0];
            match op {
                0x80 => drop(self.take(1)?),
                b'.' => {
                    let root = self.pop()?;
                    return Ok(self.resolve(root, 0));
                }
                b'(' => self.marks.push(self.stack.len()),
                b'0' => drop(self.pop()?),
                b'1' => drop(self.pop_mark()?),
                b'2' => self.stack.push(self.top()?),
                b'N' | 0x88 | 0x89 => self.push(Obj::Other),
                b'}' => self.push_node(Node::Dict(Vec::new())),
                b'I' | b'L' => {
                    let text = std::str::from_utf8(self.line()?)?.trim_end_matches('L');
                    // "I01" / "I00" are True / False
                    self.push(if op == b'I' && text.len() == 2 && text.starts_with('0') { Obj::Other } else { text.parse().map_or(Obj::Other, Obj::Int) });
                }
                b'J' => {
                    let v = self.uint(4)? as u32 as i32;
                    self.push(Obj::Int(v as i64));
                }
                b'K' | b'M' => {
                    let v = self.uint(if op == b'K' { 1 } else { 2 })?;
                    self.push(Obj::Int(v as i64));
                }
                0x8a | 0x8b => {
                    let n = self.uint(if op == 0x8a { 1 } else { 4 })? as usize;
                    self.long(n)?;
                }
                b'G' => {
                    let v = f64::from_be_bytes(self.take(8)?.try_into()?);
                    self.push(Obj::Float(v));
                }
                b'F' => {
                    let v = std::str::from_utf8(self.line()?)?.parse()?;
                    self.push(Obj::Float(v));
                }
                b'S' | b'V' => {
                    // text forms with escapes: no roster field read here is written this way
                    self.line()?;
                    self.push(Obj::Other);
                }
                b'T' | b'U' | b'X' | b'B' | b'C' => {
                    let n = self.uint(if matches!(op, b'U' | b'C') { 1 } else { 4 })? as usize;
                    let s = self.take(n)?.to_vec();
                    self.push(Obj::Bytes(s));
                }
                b']' | b')' => self.push_node(Node::Seq(Vec::new())),
                b'l' | b't' => {
                    let items = self.pop_mark()?;
                    self.push_node(Node::Seq(items));
                }
                0x85..=0x87 => {
                    let n = (op - 0x84) as usize;
                    if self.stack.len() < n {
                        bail!("pickle 栈空了");
                    }
                    let items = self.stack.split_off(self.stack.len() - n);
                    self.push_node(Node::Seq(items));
                }
                b'a' => {
                    let item = self.pop()?;
                    self.extend(vec![item])?;
                }
                // APPENDS / SETITEMS
                b'e' | b'u' => {
                    let items = self.pop_mark()?;
                    self.extend(items)?;
                }
                b'd' => {
                    let items = self.pop_mark()?;
                    self.push_node(Node::Dict(items));
                }
                b'o' => {
                    self.pop_mark()?;
                    self.push(Obj::Other);
                }
                b's' => {
                    let (value, key) = (self.pop()?, self.pop()?);
                    self.extend(vec![key, value])?;
                }
                b'c' => {
                    self.line()?;
                    self.line()?;
                    self.push(Obj::Other);
                }
                b'i' => {
                    self.line()?;
                    self.line()?;
                    self.pop_mark()?;
                    self.push(Obj::Other);
                }
                // REDUCE / NEWOBJ: callable and arguments become one opaque object
                b'R' | 0x81 => {
                    self.pop()?;
                    self.pop()?;
                    self.push(Obj::Other);
                }
                b'b' => drop(self.pop()?),
                b'p' | b'q' | b'r' => {
                    let key = self.memo_key(op == b'p', op == b'q')?;
                    self.memo.insert(key, self.top()?);
                }
                b'g' | b'h' | b'j' => {
                    let key = self.memo_key(op == b'g', op == b'h')?;
                    self.stack.push(*self.memo.get(&key).context("pickle 引用了没存过的对象")?);
                }
                _ => bail!("pickle 操作码 {op:#x} 不认识"),
            }
        }
    }
}

pub fn loads(data: &[u8]) -> Result<Obj> {
    Vm { b: data, nodes: Vec::new(), stack: Vec::new(), marks: Vec::new(), memo: HashMap::new() }.run()
}

pub fn blob(data: &[u8]) -> Result<Obj> {
    if data.first() == Some(&0x78) {
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(data), &mut raw).context("msgpack 解压失败")?;
        let mut c = &raw[..];
        return unpack(&mut c, 0);
    }
    loads(data)
}

/// One msgpack value, as `loads` keeps a pickled one: bools, nil and ext types become `Other`.
fn unpack(c: &mut &[u8], depth: usize) -> Result<Obj> {
    fn take<'a>(c: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
        if c.len() < n {
            bail!("msgpack 提前结束");
        }
        let (head, rest) = c.split_at(n);
        *c = rest;
        Ok(head)
    }
    let uint = |c: &mut &[u8], n: usize| -> Result<u64> { Ok(take(c, n)?.iter().fold(0, |v, b| v << 8 | *b as u64)) };
    if depth > 32 {
        bail!("msgpack 嵌套太深");
    }
    let op = take(c, 1)?[0];
    let seq = |c: &mut &[u8], n: u64| (0..n).map(|_| unpack(c, depth + 1)).collect::<Result<Vec<_>>>().map(Obj::Seq);
    let map = |c: &mut &[u8], n: u64| (0..n).map(|_| Ok((unpack(c, depth + 1)?, unpack(c, depth + 1)?))).collect::<Result<Vec<_>>>().map(Obj::Dict);
    let bytes = |c: &mut &[u8], n: u64| take(c, n as usize).map(|b| Obj::Bytes(b.to_vec()));
    let skip = |c: &mut &[u8], n: u64| take(c, n as usize + 1).map(|_| Obj::Other); // ext: its type byte, then the data
    Ok(match op {
        0x00..=0x7f => Obj::Int(op as i64),
        0xe0..=0xff => Obj::Int(op as i8 as i64),
        0x80..=0x8f => map(c, (op & 0x0f) as u64)?,
        0x90..=0x9f => seq(c, (op & 0x0f) as u64)?,
        0xa0..=0xbf => bytes(c, (op & 0x1f) as u64)?,
        0xc0 | 0xc2 | 0xc3 => Obj::Other,
        0xc4 | 0xd9 => { let n = uint(c, 1)?; bytes(c, n)? },
        0xc5 | 0xda => { let n = uint(c, 2)?; bytes(c, n)? },
        0xc6 | 0xdb => { let n = uint(c, 4)?; bytes(c, n)? },
        0xc7 => { let n = uint(c, 1)?; skip(c, n)? },
        0xc8 => { let n = uint(c, 2)?; skip(c, n)? },
        0xc9 => { let n = uint(c, 4)?; skip(c, n)? },
        0xca => Obj::Float(f32::from_bits(uint(c, 4)? as u32) as f64),
        0xcb => Obj::Float(f64::from_bits(uint(c, 8)?)),
        0xcc => Obj::Int(uint(c, 1)? as i64),
        0xcd => Obj::Int(uint(c, 2)? as i64),
        0xce => Obj::Int(uint(c, 4)? as i64),
        // above i64 cannot be an id or a health value
        0xcf => i64::try_from(uint(c, 8)?).map_or(Obj::Other, Obj::Int),
        0xd0 => Obj::Int(uint(c, 1)? as u8 as i8 as i64),
        0xd1 => Obj::Int(uint(c, 2)? as u16 as i16 as i64),
        0xd2 => Obj::Int(uint(c, 4)? as u32 as i32 as i64),
        0xd3 => Obj::Int(uint(c, 8)? as i64),
        0xd4 => skip(c, 1)?,
        0xd5 => skip(c, 2)?,
        0xd6 => skip(c, 4)?,
        0xd7 => skip(c, 8)?,
        0xd8 => skip(c, 16)?,
        0xdc => { let n = uint(c, 2)?; seq(c, n)? },
        0xdd => { let n = uint(c, 4)?; seq(c, n)? },
        0xde => { let n = uint(c, 2)?; map(c, n)? },
        0xdf => { let n = uint(c, 4)?; map(c, n)? },
        0xc1 => bail!("msgpack 类型 0xc1 不存在"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roster_shaped_pickle() {
        // protocol 2 (short strings; the repeated tuple comes from the memo, the lists are memoised while
        let data = b"\x80\x02]q\x00(]q\x01(K\x00J\x01\x94\x35\x77\x86q\x02K\x01\x88\x86q\x03K\x02U\x02abq\x04\x86q\x05K\x03}q\x06U\x01kq\x07G?\xf8\x00\x00\x00\x00\x00\x00s\x86q\x08h\x02e]q\te.";
        let pair = |k, v| Obj::Seq(vec![Obj::Int(k), v]);
        let first = Obj::Seq(vec![pair(0, Obj::Int(2000000001)), pair(1, Obj::Other), pair(2, Obj::Bytes(b"ab".to_vec())), pair(3, Obj::Dict(vec![(Obj::Bytes(b"k".to_vec()), Obj::Float(1.5))])), pair(0, Obj::Int(2000000001))]);
        assert_eq!(loads(data).unwrap(), Obj::Seq(vec![first, Obj::Seq(vec![])]));
        // LONG1 (ids above 2^31), negative BININT, unknown opcode
        assert_eq!(loads(b"\x80\x02\x8a\x05\xd0\x37\xdf\xf2\x00.").unwrap(), Obj::Int(4074715088));
        assert_eq!(loads(b"\x80\x02J\xff\xff\xff\xff.").unwrap(), Obj::Int(-1));
        assert!(loads(b"\x80\x02\x95.").is_err());
    }

    #[test]
    fn lesta_msgpack_under_zlib() {
        use std::io::Write;
        // [[[0, 79351523], [1, True], [8, "CRATE"], [38, ext 3], [42, -1], [9, {"k": 1.5}]]] as Lesta's roster has it
        let packed = b"\x91\x96\x92\x00\xce\x04\xba\xce\xe3\x92\x01\xc3\x92\x08\xa5CRATE\x92\x26\xd4\x03\x07\x92\x2a\xff\x92\x09\x81\xa1k\xcb\x3f\xf8\x00\x00\x00\x00\x00\x00";
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(packed).unwrap();
        let pair = |k, v| Obj::Seq(vec![Obj::Int(k), v]);
        let row = vec![pair(0, Obj::Int(79351523)), pair(1, Obj::Other), pair(8, Obj::Bytes(b"CRATE".to_vec())), pair(38, Obj::Other), pair(42, Obj::Int(-1)), pair(9, Obj::Dict(vec![(Obj::Bytes(b"k".to_vec()), Obj::Float(1.5))]))];
        assert_eq!(blob(&z.finish().unwrap()).unwrap(), Obj::Seq(vec![Obj::Seq(row)]));
        // WG's pickle still goes to `loads`
        assert_eq!(blob(b"\x80\x02J\xff\xff\xff\xff.").unwrap(), Obj::Int(-1));
    }
}
