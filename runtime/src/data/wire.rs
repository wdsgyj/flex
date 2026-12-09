//! Checked wire interpretation. Validation allocates only its bounded call stack.
use super::{Error, FlexType, Limits, Result};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Node {
    pub ty: FlexType,
    pub at: usize,
    pub width: usize,
    pub len: usize,
    pub keys: usize,
    pub key_width: usize,
}

impl Node {
    fn scalar(ty: FlexType, at: usize, width: usize) -> Self {
        Self {
            ty,
            at,
            width,
            len: 0,
            keys: 0,
            key_width: 0,
        }
    }
}

pub(crate) fn width(n: usize) -> Result<usize> {
    if matches!(n, 1 | 2 | 4 | 8) {
        Ok(n)
    } else {
        Err(Error::InvalidData)
    }
}

pub(crate) fn range(bytes: &[u8], at: usize, len: usize) -> Result<&[u8]> {
    bytes
        .get(at..at.checked_add(len).ok_or(Error::InvalidData)?)
        .ok_or(Error::InvalidData)
}

pub(crate) fn uint(bytes: &[u8], at: usize, w: usize) -> Result<u64> {
    width(w)?;
    let mut b = [0; 8];
    b[..w].copy_from_slice(range(bytes, at, w)?);
    Ok(u64::from_le_bytes(b))
}

pub(crate) fn size(bytes: &[u8], at: usize, w: usize) -> Result<usize> {
    usize::try_from(uint(bytes, at, w)?).map_err(|_| Error::InvalidData)
}

pub(crate) fn int(bytes: &[u8], node: Node) -> Result<i64> {
    let n = uint(bytes, node.at, node.width)?;
    Ok(((n << (64 - node.width * 8)) as i64) >> (64 - node.width * 8))
}

pub(crate) fn float(bytes: &[u8], node: Node) -> Result<f64> {
    match node.width {
        4 => Ok(f32::from_bits(uint(bytes, node.at, 4)? as u32) as f64),
        8 => Ok(f64::from_bits(uint(bytes, node.at, 8)?)),
        _ => Err(Error::InvalidData),
    }
}

fn sub(a: usize, b: usize) -> Result<usize> {
    a.checked_sub(b).ok_or(Error::InvalidData)
}

fn mul(a: usize, b: usize) -> Result<usize> {
    a.checked_mul(b).ok_or(Error::InvalidData)
}

fn before(bytes: &[u8], at: usize, len: usize, ceiling: usize) -> Result<()> {
    let end = at.checked_add(len).ok_or(Error::InvalidData)?;
    if end > ceiling {
        return Err(Error::InvalidData);
    }
    range(bytes, at, len)?;
    Ok(())
}

pub(crate) fn key(bytes: &[u8], slot: usize, w: usize) -> Result<&[u8]> {
    let at = sub(slot, size(bytes, slot, w)?)?;
    let tail = bytes.get(at..slot).ok_or(Error::InvalidData)?;
    let len = tail
        .iter()
        .position(|&b| b == 0)
        .ok_or(Error::InvalidData)?;
    Ok(&tail[..len])
}

pub(crate) fn key_node(bytes: &[u8], map: Node, index: usize) -> Result<Node> {
    if index >= map.len {
        return Err(Error::IndexOutOfRange);
    }
    let slot = map.keys + index * map.key_width;
    let at = sub(slot, size(bytes, slot, map.key_width)?)?;
    Ok(Node {
        len: key(bytes, slot, map.key_width)?.len(),
        ..Node::scalar(FlexType::String, at, 1)
    })
}

// All offsets are backward and the entire referenced object must precede its
// reference slot. Empty containers may point at the slot itself. Consequently
// cycles and references into an enclosing container are impossible.
pub(crate) fn decode(bytes: &[u8], slot: usize, parent: usize, packed: u8) -> Result<Node> {
    width(parent)?;
    range(bytes, slot, parent)?;
    let w = 1usize << (packed & 3);
    let ty = packed >> 2;
    if matches!(ty, 0 | 1 | 2 | 3 | 26) {
        if w != parent {
            return Err(Error::InvalidData);
        }
        let t = match ty {
            0 => FlexType::Null,
            1 => FlexType::Int64,
            3 => FlexType::Float64,
            26 => FlexType::Bool,
            _ => return Err(Error::UnsupportedType),
        };
        if t == FlexType::Float64 && !matches!(w, 4 | 8) {
            return Err(Error::InvalidData);
        }
        if t == FlexType::Bool && uint(bytes, slot, w)? > 1 {
            return Err(Error::InvalidData);
        }
        if t == FlexType::Null && uint(bytes, slot, w)? != 0 {
            return Err(Error::InvalidData);
        }
        return Ok(Node::scalar(t, slot, w));
    }
    let at = sub(slot, size(bytes, slot, parent)?)?;
    match ty {
        6 | 8 => {
            before(bytes, at, w, slot)?;
            if ty == 8 && !matches!(w, 4 | 8) {
                return Err(Error::InvalidData);
            }
            Ok(Node::scalar(
                if ty == 6 {
                    FlexType::Int64
                } else {
                    FlexType::Float64
                },
                at,
                w,
            ))
        }
        5 | 25 => {
            let len = size(bytes, sub(at, w)?, w)?;
            before(
                bytes,
                at,
                len.checked_add(usize::from(ty == 5))
                    .ok_or(Error::InvalidData)?,
                slot,
            )?;
            if ty == 5 && bytes[at + len] != 0 {
                return Err(Error::InvalidData);
            }
            Ok(Node {
                len,
                ..Node::scalar(
                    if ty == 5 {
                        FlexType::String
                    } else {
                        FlexType::Bytes
                    },
                    at,
                    w,
                )
            })
        }
        9 | 10 | 11 | 13 | 16 | 18 | 19 | 21 | 22 | 24 => {
            let fixed = match ty {
                16 | 18 => Some(2),
                19 | 21 => Some(3),
                22 | 24 => Some(4),
                _ => None,
            };
            let len = if let Some(n) = fixed {
                n
            } else {
                size(bytes, sub(at, w)?, w)?
            };
            let payload = mul(len, w)?
                .checked_add(if matches!(ty, 9 | 10) { len } else { 0 })
                .ok_or(Error::InvalidData)?;
            before(bytes, at, payload, slot)?;
            let t = match ty {
                9 => FlexType::Map,
                10 => FlexType::List,
                11 | 16 | 19 | 22 => FlexType::Int64List,
                _ => FlexType::Float64List,
            };
            if t == FlexType::Float64List && !matches!(w, 4 | 8) {
                return Err(Error::InvalidData);
            }
            let mut n = Node {
                len,
                ..Node::scalar(t, at, w)
            };
            if ty == 9 {
                let key_slot = sub(at, 3 * w)?;
                n.key_width = width(size(bytes, key_slot + w, w)?)?;
                n.keys = sub(key_slot, size(bytes, key_slot, w)?)?;
                if size(bytes, sub(n.keys, n.key_width)?, n.key_width)? != len {
                    return Err(Error::InvalidData);
                }
                before(bytes, n.keys, mul(len, n.key_width)?, key_slot)?;
            }
            Ok(n)
        }
        2 | 4 | 7 | 12 | 14 | 15 | 17 | 20 | 23 | 36 => Err(Error::UnsupportedType),
        _ => Err(Error::InvalidData),
    }
}

pub(crate) fn child(bytes: &[u8], node: Node, index: usize) -> Result<Node> {
    if index >= node.len {
        return Err(Error::IndexOutOfRange);
    }
    let at = node.at + index * node.width;
    match node.ty {
        FlexType::Map | FlexType::List => decode(
            bytes,
            at,
            node.width,
            bytes[node.at + node.len * node.width + index],
        ),
        FlexType::Int64List => Ok(Node::scalar(FlexType::Int64, at, node.width)),
        FlexType::Float64List => Ok(Node::scalar(FlexType::Float64, at, node.width)),
        _ => Err(Error::TypeMismatch),
    }
}

pub(crate) fn root(bytes: &[u8]) -> Result<Node> {
    let end = bytes.len();
    if end < 3 {
        return Err(Error::InvalidData);
    }
    let w = width(bytes[end - 1] as usize)?;
    decode(bytes, sub(end - 2, w)?, w, bytes[end - 2])
}

pub(crate) struct Budget {
    pub remaining: usize,
}

impl Budget {
    pub fn charge(&mut self, n: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(n)
            .ok_or(Error::ResourceExhausted)?;
        Ok(())
    }
}

pub(crate) fn validate(bytes: &[u8], limits: Limits) -> Result<Node> {
    let limits = limits.check()?;
    if bytes.len() > limits.max_bytes {
        return Err(Error::ResourceExhausted);
    }
    let n = root(bytes)?;
    let mut budget = Budget {
        remaining: limits.max_work,
    };
    let mut frames: Vec<(Node, usize, usize)> = Vec::new();
    let mut next = Some((n, 0));
    while let Some((node, depth)) = next.take() {
        validate_node(bytes, node, depth, limits, &mut budget)?;
        if matches!(node.ty, FlexType::Map | FlexType::List) && node.len != 0 {
            frames
                .try_reserve(1)
                .map_err(|_| Error::ResourceExhausted)?;
            frames.push((node, depth, 1));
            next = Some((child(bytes, node, 0)?, depth + 1));
        } else {
            while let Some((parent, depth, index)) = frames.pop() {
                if index < parent.len {
                    frames.push((parent, depth, index + 1));
                    next = Some((child(bytes, parent, index)?, depth + 1));
                    break;
                }
            }
        }
    }
    Ok(n)
}

fn validate_node(
    bytes: &[u8],
    n: Node,
    depth: usize,
    limits: Limits,
    budget: &mut Budget,
) -> Result<()> {
    budget.charge(n.width.max(1))?;
    match n.ty {
        FlexType::String => {
            budget.charge(n.len)?;
            std::str::from_utf8(range(bytes, n.at, n.len)?).map_err(|_| Error::InvalidString)?;
        }
        FlexType::Bytes => budget.charge(n.len)?,
        FlexType::Map | FlexType::List | FlexType::Int64List | FlexType::Float64List => {
            if depth >= limits.max_depth || n.len > limits.max_elements {
                return Err(Error::ResourceExhausted);
            }
            // Charge the whole table before visiting anything. This bounds the
            // work for repeated aliases as well as million-element empty lists.
            budget.charge(mul(n.len, n.width + 1)?)?;
            if n.ty == FlexType::Map {
                let mut previous: Option<&[u8]> = None;
                for i in 0..n.len {
                    let slot = n.keys + i * n.key_width;
                    let at = sub(slot, size(bytes, slot, n.key_width)?)?;
                    // Scan only what the remaining budget permits.
                    let available = sub(slot, at)?;
                    let scan = available.min(budget.remaining.saturating_add(1));
                    let tail = range(bytes, at, scan)?;
                    let len = match tail.iter().position(|&b| b == 0) {
                        Some(n) => n,
                        None if scan < available => return Err(Error::ResourceExhausted),
                        None => return Err(Error::InvalidData),
                    };
                    budget.charge(len + 1)?;
                    let key = &tail[..len];
                    std::str::from_utf8(key).map_err(|_| Error::InvalidString)?;
                    if let Some(prev) = previous {
                        budget.charge(prev.len().min(key.len()) + 1)?;
                        match prev.cmp(key) {
                            std::cmp::Ordering::Equal => return Err(Error::DuplicateKey),
                            std::cmp::Ordering::Greater => return Err(Error::InvalidData),
                            _ => (),
                        }
                    }
                    previous = Some(key);
                }
            }
        }
        _ => (),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rejects(bytes: &[u8], expected: Error) {
        match validate(bytes, Limits::default()) {
            Err(e) => assert_eq!(e, expected),
            Ok(_) => panic!("accepted malformed wire"),
        }
    }

    fn write(bytes: &mut [u8], slot: usize, w: usize, value: usize) {
        bytes[slot..slot + w].copy_from_slice(&(value as u64).to_le_bytes()[..w]);
    }

    #[test]
    fn malformed_offsets_widths_scalars_keys_and_strings() {
        for b in [
            &[][..],
            &[0],
            &[0, 0],
            &[0, 0, 3],
            &[0, 0, 8],
            &[0, 1, 1],
            &[1, 0, 1],
            &[2, 104, 1],
            &[0, 12, 1],
            &[0, 40, 1],
        ] {
            rejects(b, Error::InvalidData);
        }
        let m = super::super::build_map(Limits::default(), |m| {
            m.put_string("a", "hello")?;
            m.put_int64("b", 9)
        })
        .unwrap();
        let original = m.wire_bytes();
        let n = root(original).unwrap();
        let a = key_node(original, n, 0).unwrap();
        let b = key_node(original, n, 1).unwrap();
        let mutate = |f: &dyn Fn(&mut [u8]), e| {
            let mut bytes = original.to_vec();
            f(&mut bytes);
            rejects(&bytes, e);
        };
        // Duplicate key reference and lexicographically reversed keys.
        mutate(
            &|bytes| {
                write(
                    bytes,
                    n.keys + n.key_width,
                    n.key_width,
                    n.keys + n.key_width - a.at,
                )
            },
            Error::DuplicateKey,
        );
        mutate(
            &|bytes| {
                write(bytes, n.keys, n.key_width, n.keys - b.at);
                write(
                    bytes,
                    n.keys + n.key_width,
                    n.key_width,
                    n.keys + n.key_width - a.at,
                );
            },
            Error::InvalidData,
        );
        mutate(&|bytes| bytes[a.at] = 255, Error::InvalidString);
        mutate(
            &|bytes| write(bytes, n.at - 2 * n.width, n.width, 3),
            Error::InvalidData,
        );
        mutate(
            &|bytes| write(bytes, n.keys - n.key_width, n.key_width, 1),
            Error::InvalidData,
        );
        let text = child(original, n, 0).unwrap();
        assert_eq!(text.ty, FlexType::String);
        mutate(&|bytes| bytes[text.at + text.len] = 1, Error::InvalidData);
        mutate(&|bytes| bytes[text.at] = 255, Error::InvalidString);
        mutate(
            &|bytes| write(bytes, text.at - text.width, text.width, 255),
            Error::InvalidData,
        );
        mutate(&|bytes| write(bytes, n.at, n.width, 0), Error::InvalidData);
        // An offset wider than the entire message, and self-referencing vector.
        rejects(
            &[255, 255, 255, 255, 255, 255, 255, 255, 42, 8],
            Error::InvalidData,
        );
        rejects(&[1, 0, 40, 2, 40, 1], Error::InvalidData);
    }

    #[test]
    fn repeated_alias_amplification_spends_validation_budget() {
        // Each vector points twice to the previous vector: linear buffer,
        // exponential logical traversal. An ordinary visited set would miss
        // this workload; every access path must instead spend budget.
        let mut bytes = vec![1, 7, 4];
        let mut at = 1;
        let mut packed = 40u8;
        for _ in 0..30 {
            while bytes.len() % 4 != 0 {
                bytes.push(0);
            }
            bytes.extend_from_slice(&2u32.to_le_bytes());
            let next = bytes.len();
            for _ in 0..2 {
                let offset = (bytes.len() - at) as u32;
                bytes.extend_from_slice(&offset.to_le_bytes());
            }
            bytes.extend_from_slice(&[packed, packed]);
            at = next;
            packed = 42;
        }
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
        let offset = (bytes.len() - at) as u32;
        bytes.extend_from_slice(&offset.to_le_bytes());
        bytes.extend_from_slice(&[packed, 4]);
        let limits = Limits {
            max_work: 4096,
            ..Limits::default()
        };
        assert!(matches!(
            validate(&bytes, limits),
            Err(Error::ResourceExhausted)
        ));
    }
}
