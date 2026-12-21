//! The byte format: every value written in a fixed order, little-endian, lengths as u32. A struct is its fields one after
//! the other (`wire!`), so both sides have to list them in the same order; nothing else about it is shared.
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

pub trait Wire: Sized {
    fn put(&self, w: &mut Vec<u8>);
    fn take(r: &mut &[u8]) -> Option<Self>;
}

pub fn to_bytes<T: Wire + ?Sized>(v: &T) -> Vec<u8>
where
    T: Wire,
{
    let mut w = Vec::new();
    v.put(&mut w);
    w
}

/// None when the bytes are not one whole `T`.
pub fn from_bytes<T: Wire>(mut b: &[u8]) -> Option<T> {
    let v = T::take(&mut b)?;
    b.is_empty().then_some(v)
}

fn bytes<const N: usize>(r: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = r.split_at_checked(N)?;
    *r = rest;
    head.try_into().ok()
}

macro_rules! num {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            fn put(&self, w: &mut Vec<u8>) {
                w.extend_from_slice(&self.to_le_bytes());
            }
            fn take(r: &mut &[u8]) -> Option<Self> {
                Some(<$t>::from_le_bytes(bytes(r)?))
            }
        }
    )*};
}
num!(u8, u16, u32, u64, i32, i64, f32, f64);

impl Wire for usize {
    fn put(&self, w: &mut Vec<u8>) {
        (*self as u64).put(w)
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        usize::try_from(u64::take(r)?).ok()
    }
}

impl Wire for bool {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(*self as u8)
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        match u8::take(r)? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
}

impl Wire for () {
    fn put(&self, _: &mut Vec<u8>) {}
    fn take(_: &mut &[u8]) -> Option<Self> {
        Some(())
    }
}

fn len(n: usize, w: &mut Vec<u8>) {
    (n as u32).put(w)
}

fn take_len(r: &mut &[u8]) -> Option<usize> {
    let n = u32::take(r)? as usize;
    // every element takes at least a byte: a length beyond what is left is a broken buffer, not a huge allocation
    (n <= r.len()).then_some(n)
}

impl Wire for String {
    fn put(&self, w: &mut Vec<u8>) {
        len(self.len(), w);
        w.extend_from_slice(self.as_bytes());
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        let n = take_len(r)?;
        let (head, rest) = r.split_at_checked(n)?;
        *r = rest;
        String::from_utf8(head.to_vec()).ok()
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            None => w.push(0),
            Some(v) => {
                w.push(1);
                v.put(w);
            }
        }
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        match u8::take(r)? {
            0 => Some(None),
            1 => Some(Some(T::take(r)?)),
            _ => None,
        }
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, w: &mut Vec<u8>) {
        len(self.len(), w);
        for v in self {
            v.put(w);
        }
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        let n = take_len(r)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(T::take(r)?);
        }
        Some(out)
    }
}

impl<T: Wire> Wire for VecDeque<T> {
    fn put(&self, w: &mut Vec<u8>) {
        len(self.len(), w);
        for v in self {
            v.put(w);
        }
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        Vec::<T>::take(r).map(Into::into)
    }
}

impl<K: Wire + Ord, V: Wire> Wire for BTreeMap<K, V> {
    fn put(&self, w: &mut Vec<u8>) {
        len(self.len(), w);
        for (k, v) in self {
            k.put(w);
            v.put(w);
        }
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        Some(Vec::<(K, V)>::take(r)?.into_iter().collect())
    }
}

impl<T: Wire, const N: usize> Wire for [T; N] {
    fn put(&self, w: &mut Vec<u8>) {
        for v in self {
            v.put(w);
        }
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        let mut v = Vec::with_capacity(N);
        for _ in 0..N {
            v.push(T::take(r)?);
        }
        v.try_into().ok()
    }
}

macro_rules! tuple {
    ($($n:tt $t:ident),*) => {
        impl<$($t: Wire),*> Wire for ($($t,)*) {
            fn put(&self, w: &mut Vec<u8>) {
                $(self.$n.put(w);)*
            }
            fn take(r: &mut &[u8]) -> Option<Self> {
                Some(($($t::take(r)?,)*))
            }
        }
    };
}
tuple!(0 A, 1 B);
tuple!(0 A, 1 B, 2 C);
tuple!(0 A, 1 B, 2 C, 3 D);
tuple!(0 A, 1 B, 2 C, 3 D, 4 E);
tuple!(0 A, 1 B, 2 C, 3 D, 4 E, 5 F);
tuple!(0 A, 1 B, 2 C, 3 D, 4 E, 5 F, 6 G);

/// `Wire` for a struct, field by field in the order given (all of them; numbers for a tuple struct).
#[macro_export]
macro_rules! wire {
    ($t:ty { $($f:tt),* ; .. }) => {
        impl $crate::Wire for $t {
            fn put(&self, w: &mut $crate::WireVec<u8>) {
                $($crate::Wire::put(&self.$f, w);)*
            }
            fn take(r: &mut &[u8]) -> Option<Self> {
                Some(Self { $($f: $crate::Wire::take(r)?),*, ..Default::default() })
            }
        }
    };
    ($t:ty { $($f:tt),* $(,)? }) => {
        impl $crate::Wire for $t {
            fn put(&self, w: &mut $crate::WireVec<u8>) {
                $($crate::Wire::put(&self.$f, w);)*
            }
            fn take(r: &mut &[u8]) -> Option<Self> {
                Some(Self { $($f: $crate::Wire::take(r)?),* })
            }
        }
    };
}

#[cfg(feature = "host")]
mod std_maps {
    use super::*;
    use std::collections::HashMap;
    use std::hash::Hash;

    impl<K: Wire + Eq + Hash, V: Wire> Wire for HashMap<K, V> {
        fn put(&self, w: &mut Vec<u8>) {
            len(self.len(), w);
            for (k, v) in self {
                k.put(w);
                v.put(w);
            }
        }
        fn take(r: &mut &[u8]) -> Option<Self> {
            Some(Vec::<(K, V)>::take(r)?.into_iter().collect())
        }
    }
}
