//! Just enough FlatBuffers for the SolarXR messages SnailXR speaks: a
//! forward builder (parents first, children after, so every `uoffset` points
//! forward as the format requires) and a bounds-checked reader that returns
//! `None` instead of panicking on malformed input.
//!
//! Format reminders: a buffer starts with the root table's `uoffset`; a table
//! starts with an `soffset` back to its vtable (`vtable = table - soffset`);
//! a vtable is `u16 size, u16 table size, u16 field offsets…` (0 = absent);
//! a union field takes two slots (`_type: u8`, then the value's `uoffset`).
//! Everything is little endian.

/// A value to write into a table slot.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    U8(u8),
    Bool(bool),
    U16(u16),
    #[cfg_attr(not(test), allow(dead_code))]
    U32(u32),
    F32(f32),
    /// A struct stored inline (`bytes`, aligned to `align`).
    Struct {
        bytes: Vec<u8>,
        align: usize,
    },
    /// Offset to a child object.
    Table(Table),
    TableVector(Vec<Table>),
    #[cfg_attr(not(test), allow(dead_code))]
    String(String),
}

impl Value {
    fn inline_size(&self) -> usize {
        match self {
            Self::U8(_) | Self::Bool(_) => 1,
            Self::U16(_) => 2,
            Self::U32(_) | Self::F32(_) => 4,
            Self::Struct { bytes, .. } => bytes.len(),
            Self::Table(_) | Self::TableVector(_) | Self::String(_) => 4,
        }
    }

    fn align(&self) -> usize {
        match self {
            Self::Struct { align, .. } => (*align).max(1),
            other => other.inline_size(),
        }
    }
}

/// A table under construction: `(slot, value)` pairs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    fields: Vec<(usize, Value)>,
}

impl Table {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets slot `slot` (0-based field index; a union value is the slot after
    /// its type).
    #[must_use]
    pub fn with(mut self, slot: usize, value: Value) -> Self {
        self.fields.retain(|(s, _)| *s != slot);
        self.fields.push((slot, value));
        self
    }

    /// A union: type byte in `slot`, the value table in `slot + 1`.
    #[must_use]
    pub fn with_union(self, slot: usize, kind: u8, value: Table) -> Self {
        self.with(slot, Value::U8(kind))
            .with(slot + 1, Value::Table(value))
    }
}

/// Serialises `root` into a finished FlatBuffer.
pub fn finish(root: &Table) -> Vec<u8> {
    let mut out = vec![0_u8; 4];
    let root_pos = write_table(&mut out, root);
    patch_u32(&mut out, 0, root_pos as u32);
    out
}

fn pad_to(out: &mut Vec<u8>, align: usize) {
    while !out.len().is_multiple_of(align) {
        out.push(0);
    }
}

fn patch_u32(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// Writes vtable + table + children; returns the table position.
fn write_table(out: &mut Vec<u8>, table: &Table) -> usize {
    let slots = table.fields.iter().map(|(s, _)| s + 1).max().unwrap_or(0);
    // Inline layout: soffset (4), then fields largest-alignment first.
    let mut order: Vec<&(usize, Value)> = table.fields.iter().collect();
    order.sort_by_key(|(slot, value)| (std::cmp::Reverse(value.align()), *slot));
    let mut layout = Vec::with_capacity(order.len());
    let mut size = 4_usize;
    for (slot, value) in &order {
        let align = value.align();
        size = size.div_ceil(align) * align;
        layout.push((*slot, size));
        size += value.inline_size();
    }
    let table_size = size.div_ceil(4) * 4;

    // vtable right before the table.
    pad_to(out, 2);
    let vtable_len = 4 + 2 * slots;
    let mut vtable = vec![0_u8; vtable_len];
    vtable[0..2].copy_from_slice(&(vtable_len as u16).to_le_bytes());
    vtable[2..4].copy_from_slice(&(table_size as u16).to_le_bytes());
    for (slot, offset) in &layout {
        let at = 4 + 2 * slot;
        vtable[at..at + 2].copy_from_slice(&(*offset as u16).to_le_bytes());
    }
    // The table must start 8-aligned (structs/f32 inside stay aligned).
    let vtable_pos = loop {
        let candidate = out.len();
        if (candidate + vtable_len).is_multiple_of(8) {
            break candidate;
        }
        out.push(0);
    };
    out.extend_from_slice(&vtable);
    let table_pos = out.len();
    debug_assert_eq!(table_pos % 8, 0);
    out.resize(table_pos + table_size, 0);
    let soffset = (table_pos - vtable_pos) as i32;
    out[table_pos..table_pos + 4].copy_from_slice(&soffset.to_le_bytes());

    let mut children: Vec<(usize, &Value)> = Vec::new();
    for ((slot, offset), (_, value)) in layout.iter().zip(order.iter()) {
        let _ = slot;
        let at = table_pos + offset;
        match value {
            Value::U8(v) => out[at] = *v,
            Value::Bool(v) => out[at] = u8::from(*v),
            Value::U16(v) => out[at..at + 2].copy_from_slice(&v.to_le_bytes()),
            Value::U32(v) => out[at..at + 4].copy_from_slice(&v.to_le_bytes()),
            Value::F32(v) => out[at..at + 4].copy_from_slice(&v.to_le_bytes()),
            Value::Struct { bytes, .. } => out[at..at + bytes.len()].copy_from_slice(bytes),
            Value::Table(_) | Value::TableVector(_) | Value::String(_) => {
                children.push((at, value));
            }
        }
    }
    for (at, value) in children {
        let child = match value {
            Value::Table(t) => write_table(out, t),
            Value::TableVector(items) => write_table_vector(out, items),
            Value::String(text) => write_string(out, text),
            _ => unreachable!("only offsets are children"),
        };
        patch_u32(out, at, (child - at) as u32);
    }
    table_pos
}

fn write_table_vector(out: &mut Vec<u8>, items: &[Table]) -> usize {
    pad_to(out, 4);
    let pos = out.len();
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    let first = out.len();
    out.resize(first + 4 * items.len(), 0);
    for (index, item) in items.iter().enumerate() {
        let at = first + 4 * index;
        let child = write_table(out, item);
        patch_u32(out, at, (child - at) as u32);
    }
    pos
}

fn write_string(out: &mut Vec<u8>, text: &str) -> usize {
    pad_to(out, 4);
    let pos = out.len();
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    out.push(0);
    pos
}

// ------------------------------------------------------------------ reading

fn read_u16(buf: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        buf.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn read_u32(buf: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        buf.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// A table inside a received buffer.
#[derive(Clone, Copy, Debug)]
pub struct TableRef<'a> {
    buf: &'a [u8],
    pos: usize,
    vtable: usize,
    vtable_len: usize,
}

/// The root table of `buf`.
pub fn root(buf: &[u8]) -> Option<TableRef<'_>> {
    TableRef::at(buf, read_u32(buf, 0)? as usize)
}

impl<'a> TableRef<'a> {
    fn at(buf: &'a [u8], pos: usize) -> Option<Self> {
        let soffset = read_u32(buf, pos)? as i32;
        let vtable = usize::try_from(pos as i64 - i64::from(soffset)).ok()?;
        let vtable_len = usize::from(read_u16(buf, vtable)?);
        if vtable_len < 4 || vtable_len % 2 != 0 || vtable.checked_add(vtable_len)? > buf.len() {
            return None;
        }
        Some(Self {
            buf,
            pos,
            vtable,
            vtable_len,
        })
    }

    /// Absolute position of field `slot`, if present.
    fn field(&self, slot: usize) -> Option<usize> {
        let entry = 4 + 2 * slot;
        if entry + 2 > self.vtable_len {
            return None;
        }
        let offset = usize::from(read_u16(self.buf, self.vtable + entry)?);
        (offset != 0).then_some(self.pos + offset)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn has(&self, slot: usize) -> bool {
        self.field(slot).is_some()
    }

    pub fn u8(&self, slot: usize) -> Option<u8> {
        self.buf.get(self.field(slot)?).copied()
    }

    pub fn bool(&self, slot: usize) -> Option<bool> {
        self.u8(slot).map(|v| v != 0)
    }

    pub fn u16(&self, slot: usize) -> Option<u16> {
        read_u16(self.buf, self.field(slot)?)
    }

    pub fn i32(&self, slot: usize) -> Option<i32> {
        read_u32(self.buf, self.field(slot)?).map(|v| v as i32)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn u32(&self, slot: usize) -> Option<u32> {
        read_u32(self.buf, self.field(slot)?)
    }

    pub fn f32(&self, slot: usize) -> Option<f32> {
        read_u32(self.buf, self.field(slot)?).map(f32::from_bits)
    }

    /// Inline struct bytes of `len` bytes.
    pub fn struct_bytes(&self, slot: usize, len: usize) -> Option<&'a [u8]> {
        let at = self.field(slot)?;
        self.buf.get(at..at.checked_add(len)?)
    }

    fn follow(&self, slot: usize) -> Option<usize> {
        let at = self.field(slot)?;
        at.checked_add(read_u32(self.buf, at)? as usize)
    }

    pub fn table(&self, slot: usize) -> Option<TableRef<'a>> {
        TableRef::at(self.buf, self.follow(slot)?)
    }

    /// A vector of tables (an empty iterator when absent or malformed).
    pub fn tables(&self, slot: usize) -> impl Iterator<Item = TableRef<'a>> + 'a {
        let buf = self.buf;
        let (first, len) = self
            .follow(slot)
            .and_then(|pos| Some((pos + 4, read_u32(buf, pos)? as usize)))
            .filter(|(first, len)| {
                len.checked_mul(4)
                    .and_then(|bytes| first.checked_add(bytes))
                    .is_some_and(|end| end <= buf.len())
            })
            .unwrap_or((0, 0));
        (0..len).filter_map(move |index| {
            let at = first + 4 * index;
            TableRef::at(buf, at.checked_add(read_u32(buf, at)? as usize)?)
        })
    }

    pub fn string(&self, slot: usize) -> Option<&'a str> {
        let pos = self.follow(slot)?;
        let len = read_u32(self.buf, pos)? as usize;
        let bytes = self
            .buf
            .get(pos + 4..pos.checked_add(4)?.checked_add(len)?)?;
        std::str::from_utf8(bytes).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_tables_vectors_and_strings_round_trip() {
        let child = |n: u16| {
            Table::new()
                .with(0, Value::U16(n))
                .with(2, Value::Bool(true))
        };
        let root_table = Table::new()
            .with(0, Value::U8(7))
            .with(1, Value::F32(1.5))
            .with(
                2,
                Value::Struct {
                    bytes: 0xdead_beef_u32.to_le_bytes().to_vec(),
                    align: 4,
                },
            )
            .with(3, Value::TableVector(vec![child(1), child(2), child(3)]))
            .with(4, Value::String("SnailXR".into()))
            .with_union(5, 3, child(9));
        let buf = finish(&root_table);
        let r = root(&buf).unwrap();
        assert_eq!(r.u8(0), Some(7));
        assert_eq!(r.f32(1), Some(1.5));
        assert_eq!(
            r.struct_bytes(2, 4),
            Some(&0xdead_beef_u32.to_le_bytes()[..])
        );
        let items: Vec<u16> = r.tables(3).filter_map(|t| t.u16(0)).collect();
        assert_eq!(items, [1, 2, 3]);
        assert!(r.tables(3).all(|t| t.bool(2) == Some(true) && !t.has(1)));
        assert_eq!(r.string(4), Some("SnailXR"));
        assert_eq!(r.u8(5), Some(3));
        assert_eq!(r.table(6).and_then(|t| t.u16(0)), Some(9));
        assert_eq!(r.u8(9), None, "slot past the vtable");
        // Every table starts 8-aligned, every offset points forward.
        assert_eq!(read_u32(&buf, 0).unwrap() % 8, 0);
    }

    #[test]
    fn garbage_never_panics() {
        let buf = finish(
            &Table::new()
                .with(
                    0,
                    Value::TableVector(vec![Table::new().with(0, Value::U32(5))]),
                )
                .with(1, Value::String("x".into())),
        );
        for cut in 0..buf.len() {
            let short = &buf[..cut];
            if let Some(r) = root(short) {
                let _ = r.tables(0).filter_map(|t| t.u32(0)).count();
                let _ = r.string(1);
            }
        }
        let mut corrupt = buf.clone();
        for index in 0..corrupt.len() {
            corrupt[index] ^= 0xa5;
            if let Some(r) = root(&corrupt) {
                let _ = r.tables(0).filter_map(|t| t.u32(0)).count();
                let _ = r.string(1);
            }
            corrupt[index] ^= 0xa5;
        }
        assert!(root(&[]).is_none());
    }
}
