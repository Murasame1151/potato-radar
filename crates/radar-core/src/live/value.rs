//! BigWorld property values and their wire format, mirroring replays_unpack's `data_types` byte for byte,
//! including where it raises on short data and where it silently reads less.
use super::defs::Type;
use anyhow::{bail, Result};

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
    /// STRING: the reference turns it into text when it is valid UTF-8 and keeps bytes otherwise.
    Str(Vec<u8>),
    /// A FIXED_DICT that allows None and is None.
    None,
    /// FIXED_DICT: its type index and one value per field, in field order.
    Dict(usize, Vec<Value>),
    /// ARRAY / TUPLE: the element type index and the elements.
    List(usize, Vec<Value>),
    /// VECTOR3: x, y (height), z.
    Vec3(f64, f64, f64),
    /// The other vectors and mailboxes: decoded only to get past them.
    Other,
}

impl Value {
    pub fn int(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn float(&self) -> Option<f64> {
        match self {
            Value::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn list(&self) -> Option<&[Value]> {
        match self {
            Value::List(_, v) => Some(v),
            _ => None,
        }
    }

    /// A FIXED_DICT's field by name.
    pub fn field<'a>(&'a self, types: &[Type], name: &str) -> Option<&'a Value> {
        let Value::Dict(ty, vals) = self else { return None };
        let Type::Dict { fields, .. } = &types[*ty] else { return None };
        fields.iter().position(|(n, _)| n == name).map(|i| &vals[i])
    }
}

/// Byte cursor. `take` fails on short data (struct.unpack), `take_lax` returns what is left (stream.read).
pub struct Cur<'a> {
    pub b: &'a [u8],
}

impl<'a> Cur<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.b.len() < n {
            bail!("数据不够：要 {n} 字节，只剩 {}", self.b.len());
        }
        Ok(self.take_lax(n))
    }

    pub fn take_lax(&mut self, n: usize) -> &'a [u8] {
        let (head, rest) = self.b.split_at(n.min(self.b.len()));
        self.b = rest;
        head
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn blob32(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        Ok(self.take_lax(n))
    }
}

/// One value of type `ty`. `header` is the method's VariableLengthHeaderSize (1 for properties).
pub fn decode(types: &[Type], ty: usize, c: &mut Cur, header: usize) -> Result<Value> {
    let int = |b: &[u8], signed: bool| {
        let mut buf = [if signed && b[b.len() - 1] & 0x80 != 0 { 0xff } else { 0 }; 8];
        buf[..b.len()].copy_from_slice(b);
        Value::Int(i64::from_le_bytes(buf))
    };
    Ok(match &types[ty] {
        Type::Int8 => int(c.take(1)?, true),
        Type::Int16 => int(c.take(2)?, true),
        Type::Int32 => int(c.take(4)?, true),
        Type::Int64 | Type::UInt64 => int(c.take(8)?, true), // u64 above i64::MAX wraps; nothing read here is that large
        Type::UInt8 => int(c.take(1)?, false),
        Type::UInt16 => int(c.take(2)?, false),
        Type::UInt32 => int(c.take(4)?, false),
        Type::Float32 => Value::Float(f32::from_le_bytes(c.take(4)?.try_into().unwrap()) as f64),
        Type::Float64 => Value::Float(f64::from_le_bytes(c.take(8)?.try_into().unwrap())),
        Type::Vector2 => c.take(8).map(|_| Value::Other)?,
        Type::Vector3 => {
            let b = c.take(12)?;
            let at = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as f64;
            Value::Vec3(at(0), at(4), at(8))
        }
        Type::Vector4 => c.take(16).map(|_| Value::Other)?,
        Type::Mailbox => c.take(6).map(|_| Value::Other)?,
        Type::Blob => {
            let mut n = c.u8()? as usize;
            if n == 0xff {
                let b = c.take(3)?;
                n = b[0] as usize | (b[1] as usize) << 8 | (b[2] as usize) << 16;
            }
            Value::Bytes(c.take(n)?.to_vec())
        }
        Type::String => {
            let mut n = c.u8()? as usize;
            if n == 0xff {
                n = u16::from_le_bytes(c.take(2)?.try_into().unwrap()) as usize;
                c.u8()?;
            }
            Value::Str(c.take_lax(n).to_vec())
        }
        Type::Python => {
            let n = c.u8()? as usize;
            Value::Bytes(c.take_lax(n).to_vec())
        }
        Type::Dict { allow_none, fields } => {
            if *allow_none {
                // 0 = None, 1 = present; any other byte belongs to the first field (the reference seeks back)
                match c.b.first() {
                    Some(0) => {
                        c.take_lax(1);
                        return Ok(Value::None);
                    }
                    Some(1) => drop(c.take_lax(1)),
                    _ => {}
                }
            }
            Value::Dict(ty, fields.iter().map(|(_, t)| decode(types, *t, c, header)).collect::<Result<_>>()?)
        }
        Type::Array { of, size } => {
            let n = match size {
                Some(n) => *n,
                None => c.u8()? as usize,
            };
            Value::List(*of, (0..n).map(|_| decode(types, *of, c, header)).collect::<Result<_>>()?)
        }
        Type::User { of } => {
            if types[*of] != Type::Blob {
                c.take_lax(header);
            }
            decode(types, *of, c, header)?
        }
    })
}

pub struct Bits<'a> {
    b: &'a [u8],
    /// Bits handed out so far.
    n: usize,
}

impl<'a> Bits<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, n: 0 }
    }

    pub fn get(&mut self, bits: u32) -> Result<usize> {
        let mut v = 0;
        for _ in 0..bits {
            let Some(byte) = self.b.get(self.n / 8) else { bail!("位流读完了") };
            v = v << 1 | (byte >> (7 - self.n % 8) & 1) as usize;
            self.n += 1;
        }
        Ok(v)
    }

    /// The whole bytes not touched yet.
    pub fn rest(&self) -> &'a [u8] {
        &self.b[self.n.div_ceil(8).min(self.b.len())..]
    }
}

/// Bits needed to index `len` items: ceil(log2(len)). The reference computes it in floating point; the
/// two agree for every length below 2^17 (checked), far above any property count or list length here.
pub fn bits_required(len: usize) -> u32 {
    if len < 2 { 0 } else { usize::BITS - (len - 1).leading_zeros() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_reader_and_widths() {
        assert_eq!([0, 1, 2, 3, 4, 5, 8, 9, 12, 256, 257].map(bits_required), [0, 0, 1, 2, 2, 3, 3, 4, 4, 8, 9]);
        let mut b = Bits::new(&[0b1011_0001, 0xff, 7]);
        assert_eq!((b.get(1).unwrap(), b.get(3).unwrap(), b.get(0).unwrap()), (1, 3, 0));
        assert_eq!(b.rest(), &[0xff, 7]);
        assert_eq!(b.get(6).unwrap(), 0b000111);
        assert_eq!(b.rest(), &[7]);
        assert!(b.get(15).is_err());
    }

    #[test]
    fn codecs() {
        let types = vec![
            Type::Int8,
            Type::Dict { allow_none: true, fields: vec![("a".into(), 0), ("b".into(), 3)] },
            Type::Array { of: 1, size: None },
            Type::String,
            Type::Blob,
        ];
        // array of 3 dicts: None, present, and one without the marker byte (first field is -2)
        let bytes = [3, 0, 1, 5, 1, b'x', 0xfe, 0];
        let mut c = Cur { b: &bytes };
        let v = decode(&types, 2, &mut c, 1).unwrap();
        let d = |a, b: &[u8]| Value::Dict(1, vec![Value::Int(a), Value::Str(b.to_vec())]);
        assert_eq!(v, Value::List(1, vec![Value::None, d(5, b"x"), d(-2, b"")]));
        assert!(c.b.is_empty());
        assert_eq!(v.list().unwrap()[1].field(&types, "a"), Some(&Value::Int(5)));
        // a blob longer than its data is an error; a string just ends
        assert!(decode(&types, 4, &mut Cur { b: &[4, 1, 2] }, 1).is_err());
        assert_eq!(decode(&types, 3, &mut Cur { b: &[4, b'h', b'i'] }, 1).unwrap(), Value::Str(b"hi".to_vec()));
    }
}
