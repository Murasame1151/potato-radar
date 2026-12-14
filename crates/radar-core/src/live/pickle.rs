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
}
