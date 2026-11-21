//! Checked-in table code for `../schema/wasm_ipc.fbs`.
//!
//! Written by hand in `flatc`-output style (one args struct and one builder
//! function per table; slot `4 + 2n` for the `n`th field, matching the
//! schema) because no `flatc` binary is available in this environment.
//! `tests/ipc_goldens.rs` pins the wire bytes so any drift between schema
//! and code fails loudly.
//!
//! Reads are fully safe: there is no `unsafe` in this crate. Decoding runs
//! a bounds-checked structural walk (`verify_envelope`) over the fixed slot
//! map first, and field accessors only run on verified buffers, falling
//! back to schema defaults on any anomaly (unreachable after verification,
//! but never a panic). This closes the old codec's failure modes by
//! construction: truncation and size lies are errors, and there is no
//! skip-validation sentinel.

use flatbuffers::{FlatBufferBuilder, TableFinishedWIPOffset, WIPOffset};

// ---------------------------------------------------------------------------
// Safe buffer primitives
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// Safe buffer primitives
/// ---------------------------------------------------------------------------
fn read_u16(buf: &[u8], pos: usize) -> Option<u16> {
    buf.get(pos..pos + 2)
        .and_then(|b| b.try_into().ok())
        .map(u16::from_le_bytes)
}

fn read_u32(buf: &[u8], pos: usize) -> Option<u32> {
    buf.get(pos..pos + 4)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes)
}

fn read_i64(buf: &[u8], pos: usize) -> Option<i64> {
    buf.get(pos..pos + 8)
        .and_then(|b| b.try_into().ok())
        .map(i64::from_le_bytes)
}

fn read_u64(buf: &[u8], pos: usize) -> Option<u64> {
    buf.get(pos..pos + 8)
        .and_then(|b| b.try_into().ok())
        .map(u64::from_le_bytes)
}

/// Read a `uoffset_t` at `pos` and resolve its absolute target.
fn read_uoffset(buf: &[u8], pos: usize) -> Option<usize> {
    let value = read_u32(buf, pos)? as usize;
    pos.checked_add(value)
}

/// Locate a table's vtable: returns `(vtable_loc, vtable_len)`.
fn table_vtable(buf: &[u8], loc: usize) -> Option<(usize, usize)> {
    let soffset = i64::from(
        buf.get(loc..loc + 4)
            .and_then(|b| b.try_into().ok())
            .map(i32::from_le_bytes)?,
    );
    let vtable = (loc as i64).checked_sub(soffset)? as usize;
    let vtable_len = read_u16(buf, vtable)? as usize;
    if vtable_len < 4 || vtable_len % 2 != 0 {
        return None;
    }
    vtable.checked_add(vtable_len)?;
    if vtable + vtable_len > buf.len() {
        return None;
    }
    Some((vtable, vtable_len))
}

/// Where a field slot resolved: absent, or present at a data position.
/// A third state (malformed buffer) is the outer `None`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Absent,
    At(usize),
}

/// Resolve a field slot to its data position: `None` (malformed), or
/// `Some(Slot::Absent | Slot::At(pos))`.
fn field_pos(buf: &[u8], loc: usize, vtable: usize, vtable_len: usize, slot: u16) -> Option<Slot> {
    let entry = slot as usize;
    if entry + 2 > vtable_len {
        return Some(Slot::Absent);
    }
    let voffset = read_u16(buf, vtable + entry)? as usize;
    if voffset == 0 {
        return Some(Slot::Absent);
    }
    Some(Slot::At(loc.checked_add(voffset)?))
}

// ---------------------------------------------------------------------------
// Schema description (mirrors wasm_ipc.fbs field order)
// ---------------------------------------------------------------------------

/// ---------------------------------------------------------------------------
/// Schema description (mirrors wasm_ipc.fbs field order)
/// ---------------------------------------------------------------------------
#[derive(Clone, Copy)]
enum FieldKind {
    I8,
    U32,
    I64,
    U64,
    Str,
    Bytes,
    Table(&'static TableSchema),
    StrVec,
    TableVec(&'static TableSchema),
}

#[derive(Clone, Copy)]
struct FieldSchema {
    slot: u16,
    kind: FieldKind,
}

#[derive(Clone, Copy)]
struct TableSchema {
    fields: &'static [FieldSchema],
}

const EXECUTE_REQUEST_SCHEMA: TableSchema = TableSchema {
    fields: &[
        FieldSchema {
            slot: 4,
            kind: FieldKind::I64,
        },
        FieldSchema {
            slot: 6,
            kind: FieldKind::Bytes,
        },
        FieldSchema {
            slot: 8,
            kind: FieldKind::U32,
        },
        FieldSchema {
            slot: 10,
            kind: FieldKind::U64,
        },
    ],
};

const EXECUTE_RESULT_SCHEMA: TableSchema = TableSchema {
    fields: &[
        FieldSchema {
            slot: 4,
            kind: FieldKind::I8,
        },
        FieldSchema {
            slot: 6,
            kind: FieldKind::Bytes,
        },
        FieldSchema {
            slot: 8,
            kind: FieldKind::StrVec,
        },
        FieldSchema {
            slot: 10,
            kind: FieldKind::U64,
        },
    ],
};

const CONTENT_NODE_SCHEMA: TableSchema = TableSchema {
    fields: &[
        FieldSchema {
            slot: 4,
            kind: FieldKind::I64,
        },
        FieldSchema {
            slot: 6,
            kind: FieldKind::StrVec,
        },
        FieldSchema {
            slot: 8,
            kind: FieldKind::Bytes,
        },
    ],
};

const WIRING_NODE_SCHEMA: TableSchema = TableSchema {
    fields: &[
        FieldSchema {
            slot: 4,
            kind: FieldKind::Str,
        },
        FieldSchema {
            slot: 6,
            kind: FieldKind::Bytes,
        },
        FieldSchema {
            slot: 8,
            kind: FieldKind::Bytes,
        },
    ],
};

const WIRING_EDGE_SCHEMA: TableSchema = TableSchema {
    fields: &[
        FieldSchema {
            slot: 4,
            kind: FieldKind::Str,
        },
        FieldSchema {
            slot: 6,
            kind: FieldKind::Str,
        },
    ],
};

const WIRING_SCHEMA: TableSchema = TableSchema {
    fields: &[
        FieldSchema {
            slot: 4,
            kind: FieldKind::U64,
        },
        FieldSchema {
            slot: 6,
            kind: FieldKind::TableVec(&WIRING_NODE_SCHEMA),
        },
        FieldSchema {
            slot: 8,
            kind: FieldKind::TableVec(&WIRING_EDGE_SCHEMA),
        },
    ],
};

const ENVELOPE_SCHEMA: TableSchema = TableSchema {
    fields: &[
        FieldSchema {
            slot: 4,
            kind: FieldKind::U32,
        },
        FieldSchema {
            slot: 6,
            kind: FieldKind::I8,
        },
        FieldSchema {
            slot: 8,
            kind: FieldKind::Table(&EXECUTE_REQUEST_SCHEMA),
        },
        FieldSchema {
            slot: 10,
            kind: FieldKind::Table(&EXECUTE_RESULT_SCHEMA),
        },
        FieldSchema {
            slot: 12,
            kind: FieldKind::Table(&CONTENT_NODE_SCHEMA),
        },
        FieldSchema {
            slot: 14,
            kind: FieldKind::Table(&WIRING_SCHEMA),
        },
    ],
};

/// Structural failure: the buffer is not a well-formed envelope of this
/// schema. Callers map this to their own error type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaViolation;

fn check_end(buf: &[u8], end: usize) -> Result<(), SchemaViolation> {
    if end <= buf.len() {
        Ok(())
    } else {
        Err(SchemaViolation)
    }
}

fn verify_string_at(buf: &[u8], target: usize) -> Result<(), SchemaViolation> {
    let len = read_u32(buf, target).ok_or(SchemaViolation)? as usize;
    let start = target.checked_add(4).ok_or(SchemaViolation)?;
    let end = start.checked_add(len).ok_or(SchemaViolation)?;
    check_end(buf, end)?;
    std::str::from_utf8(buf.get(start..end).ok_or(SchemaViolation)?)
        .map(|_| ())
        .map_err(|_| SchemaViolation)
}

fn verify_sized_at(buf: &[u8], target: usize) -> Result<usize, SchemaViolation> {
    let len = read_u32(buf, target).ok_or(SchemaViolation)? as usize;
    let start = target.checked_add(4).ok_or(SchemaViolation)?;
    let end = start.checked_add(len).ok_or(SchemaViolation)?;
    check_end(buf, end)?;
    Ok(end)
}

fn verify_field(buf: &[u8], pos: usize, kind: &FieldKind) -> Result<(), SchemaViolation> {
    match kind {
        FieldKind::I8 => check_end(buf, pos.checked_add(1).ok_or(SchemaViolation)?),
        FieldKind::U32 => check_end(buf, pos.checked_add(4).ok_or(SchemaViolation)?),
        FieldKind::I64 | FieldKind::U64 => {
            check_end(buf, pos.checked_add(8).ok_or(SchemaViolation)?)
        }
        FieldKind::Str => {
            let target = read_uoffset(buf, pos).ok_or(SchemaViolation)?;
            verify_string_at(buf, target)
        }
        FieldKind::Bytes => {
            let target = read_uoffset(buf, pos).ok_or(SchemaViolation)?;
            verify_sized_at(buf, target).map(|_| ())
        }
        FieldKind::Table(schema) => {
            let target = read_uoffset(buf, pos).ok_or(SchemaViolation)?;
            verify_table(buf, target, schema)
        }
        FieldKind::StrVec | FieldKind::TableVec(_) => {
            let target = read_uoffset(buf, pos).ok_or(SchemaViolation)?;
            let len = read_u32(buf, target).ok_or(SchemaViolation)? as usize;
            for i in 0..len {
                let offset = i
                    .checked_mul(4)
                    .and_then(|o| (target + 4).checked_add(o))
                    .ok_or(SchemaViolation)?;
                read_u32(buf, offset).ok_or(SchemaViolation)?;
                let elem = read_uoffset(buf, offset).ok_or(SchemaViolation)?;
                match kind {
                    FieldKind::StrVec => verify_string_at(buf, elem)?,
                    FieldKind::TableVec(schema) => verify_table(buf, elem, schema)?,
                    _ => return Err(SchemaViolation),
                }
            }
            Ok(())
        }
    }
}

fn verify_table(buf: &[u8], loc: usize, schema: &TableSchema) -> Result<(), SchemaViolation> {
    if loc.checked_add(4).ok_or(SchemaViolation)? > buf.len() {
        return Err(SchemaViolation);
    }
    let (vtable, vtable_len) = table_vtable(buf, loc).ok_or(SchemaViolation)?;
    for field in schema.fields {
        if let Slot::At(pos) =
            field_pos(buf, loc, vtable, vtable_len, field.slot).ok_or(SchemaViolation)?
        {
            verify_field(buf, pos, &field.kind)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Verified cursor: infallible typed reads over a verified buffer
// ---------------------------------------------------------------------------

/// A cursor into a verified buffer. Field reads fall back to schema
/// defaults on any anomaly; anomalies are unreachable after verification
/// but the fallback keeps every read total (never a panic, never `expect`).
#[derive(Clone, Copy)]
pub struct Cursor<'a> {
    buf: &'a [u8],
    loc: usize,
}

impl<'a> Cursor<'a> {
    fn field(&self, slot: u16) -> Option<usize> {
        let (vtable, vtable_len) = table_vtable(self.buf, self.loc)?;
        match field_pos(self.buf, self.loc, vtable, vtable_len, slot)? {
            Slot::Absent => None,
            Slot::At(pos) => Some(pos),
        }
    }

    fn scalar_u32(&self, slot: u16) -> u32 {
        self.field(slot)
            .and_then(|p| read_u32(self.buf, p))
            .unwrap_or(0)
    }

    fn scalar_i64(&self, slot: u16) -> i64 {
        self.field(slot)
            .and_then(|p| read_i64(self.buf, p))
            .unwrap_or(0)
    }

    fn scalar_u64(&self, slot: u16) -> u64 {
        self.field(slot)
            .and_then(|p| read_u64(self.buf, p))
            .unwrap_or(0)
    }

    fn scalar_i8(&self, slot: u16) -> i8 {
        self.field(slot)
            .and_then(|p| self.buf.get(p).copied())
            .unwrap_or(0) as i8
    }

    fn scalar_u8(&self, slot: u16) -> u8 {
        self.field(slot)
            .and_then(|p| self.buf.get(p).copied())
            .unwrap_or(0)
    }

    fn subtable(&self, slot: u16) -> Option<Cursor<'a>> {
        let pos = self.field(slot)?;
        let target = read_uoffset(self.buf, pos)?;
        Some(Cursor {
            buf: self.buf,
            loc: target,
        })
    }

    fn byte_vec(&self, slot: u16) -> Vec<u8> {
        let Some(pos) = self.field(slot) else {
            return Vec::new();
        };
        let Some(target) = read_uoffset(self.buf, pos) else {
            return Vec::new();
        };
        let Some(len) = read_u32(self.buf, target) else {
            return Vec::new();
        };
        let Some(start) = target.checked_add(4) else {
            return Vec::new();
        };
        let Some(end) = (len as usize).checked_add(start) else {
            return Vec::new();
        };
        self.buf.get(start..end).unwrap_or_default().to_vec()
    }

    fn single_str(&self, slot: u16) -> Option<&'a str> {
        let pos = self.field(slot)?;
        let target = read_uoffset(self.buf, pos)?;
        let len = read_u32(self.buf, target)? as usize;
        let start = target.checked_add(4)?;
        let end = start.checked_add(len)?;
        std::str::from_utf8(self.buf.get(start..end)?).ok()
    }

    fn str_vec(&self, slot: u16) -> Vec<String> {
        let Some(pos) = self.field(slot) else {
            return Vec::new();
        };
        let Some(target) = read_uoffset(self.buf, pos) else {
            return Vec::new();
        };
        let Some(len) = read_u32(self.buf, target) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in 0..len as usize {
            let Some(offset) = i.checked_mul(4).and_then(|o| (target + 4).checked_add(o)) else {
                break;
            };
            let (Some(elem), Some(n)) = (
                read_uoffset(self.buf, offset),
                read_uoffset(self.buf, offset).and_then(|t| read_u32(self.buf, t)),
            ) else {
                break;
            };
            let Some(start) = elem.checked_add(4) else {
                break;
            };
            let Some(end) = (n as usize).checked_add(start) else {
                break;
            };
            match self.buf.get(start..end) {
                Some(bytes) => match std::str::from_utf8(bytes) {
                    Ok(s) => out.push(s.to_string()),
                    Err(_) => break,
                },
                None => break,
            }
        }
        out
    }

    fn table_vec(&self, slot: u16) -> Vec<Cursor<'a>> {
        let Some(pos) = self.field(slot) else {
            return Vec::new();
        };
        let Some(target) = read_uoffset(self.buf, pos) else {
            return Vec::new();
        };
        let Some(len) = read_u32(self.buf, target) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in 0..len as usize {
            let Some(offset) = i.checked_mul(4).and_then(|o| (target + 4).checked_add(o)) else {
                break;
            };
            match read_uoffset(self.buf, offset) {
                Some(t) => out.push(Cursor {
                    buf: self.buf,
                    loc: t,
                }),
                None => break,
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Typed envelope views (verified buffers only)
// ---------------------------------------------------------------------------

/// Verified envelope root with typed accessors. Only constructible via
/// `open_envelope`, so every read below runs on a validated buffer.
#[derive(Clone, Copy)]
pub struct Envelope<'a> {
    cursor: Cursor<'a>,
}

impl<'a> Envelope<'a> {
    pub fn version(&self) -> u32 {
        self.cursor.scalar_u32(4)
    }
    pub fn kind(&self) -> u8 {
        self.cursor.scalar_u8(6)
    }
    pub fn request(&self) -> Option<ExecuteRequest<'a>> {
        self.cursor
            .subtable(8)
            .map(|cursor| ExecuteRequest { cursor })
    }
    pub fn result(&self) -> Option<ExecuteResult<'a>> {
        self.cursor
            .subtable(10)
            .map(|cursor| ExecuteResult { cursor })
    }
    pub fn node(&self) -> Option<ContentNode<'a>> {
        self.cursor
            .subtable(12)
            .map(|cursor| ContentNode { cursor })
    }
    pub fn wiring(&self) -> Option<Wiring<'a>> {
        self.cursor.subtable(14).map(|cursor| Wiring { cursor })
    }
}

/// Verify `buf` holds a well-formed envelope root table, then open it.
pub fn open_envelope(buf: &[u8]) -> Result<Envelope<'_>, SchemaViolation> {
    let loc = read_u32(buf, 0).ok_or(SchemaViolation)? as usize;
    verify_table(buf, loc, &ENVELOPE_SCHEMA)?;
    Ok(Envelope {
        cursor: Cursor { buf, loc },
    })
}

#[derive(Clone, Copy)]
pub struct ExecuteRequest<'a> {
    cursor: Cursor<'a>,
}

impl ExecuteRequest<'_> {
    pub fn target(&self) -> i64 {
        self.cursor.scalar_i64(4)
    }
    pub fn input(&self) -> Vec<u8> {
        self.cursor.byte_vec(6)
    }
    pub fn fuel(&self) -> u32 {
        self.cursor.scalar_u32(8)
    }
    pub fn deadline_ms(&self) -> u64 {
        self.cursor.scalar_u64(10)
    }
}

#[derive(Clone, Copy)]
pub struct ExecuteResult<'a> {
    cursor: Cursor<'a>,
}

impl ExecuteResult<'_> {
    pub fn status(&self) -> i8 {
        self.cursor.scalar_i8(4)
    }
    pub fn output(&self) -> Vec<u8> {
        self.cursor.byte_vec(6)
    }
    pub fn provides(&self) -> Vec<String> {
        self.cursor.str_vec(8)
    }
    pub fn consumed_fuel(&self) -> u64 {
        self.cursor.scalar_u64(10)
    }
}

#[derive(Clone, Copy)]
pub struct ContentNode<'a> {
    cursor: Cursor<'a>,
}

impl ContentNode<'_> {
    pub fn id(&self) -> i64 {
        self.cursor.scalar_i64(4)
    }
    pub fn lod(&self) -> Vec<String> {
        self.cursor.str_vec(6)
    }
    pub fn meta(&self) -> Vec<u8> {
        self.cursor.byte_vec(8)
    }
}

#[derive(Clone, Copy)]
pub struct WiringNode<'a> {
    cursor: Cursor<'a>,
}

impl WiringNode<'_> {
    pub fn name(&self) -> Option<&str> {
        self.cursor.single_str(4)
    }
    pub fn plugin_hash(&self) -> Vec<u8> {
        self.cursor.byte_vec(6)
    }
    pub fn bytes(&self) -> Vec<u8> {
        self.cursor.byte_vec(8)
    }
}

#[derive(Clone, Copy)]
pub struct WiringEdge<'a> {
    cursor: Cursor<'a>,
}

impl WiringEdge<'_> {
    pub fn from(&self) -> Option<&str> {
        self.cursor.single_str(4)
    }
    pub fn to(&self) -> Option<&str> {
        self.cursor.single_str(6)
    }
}

#[derive(Clone, Copy)]
pub struct Wiring<'a> {
    cursor: Cursor<'a>,
}

impl Wiring<'_> {
    pub fn generation(&self) -> u64 {
        self.cursor.scalar_u64(4)
    }
    pub fn nodes(&self) -> Vec<WiringNode<'_>> {
        self.cursor
            .table_vec(6)
            .into_iter()
            .map(|cursor| WiringNode { cursor })
            .collect()
    }
    pub fn edges(&self) -> Vec<WiringEdge<'_>> {
        self.cursor
            .table_vec(8)
            .into_iter()
            .map(|cursor| WiringEdge { cursor })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Builders (safe FlatBufferBuilder API)
// ---------------------------------------------------------------------------

pub type TableRef = WIPOffset<TableFinishedWIPOffset>;

/// Erase a typed offset to the untyped table/vector/string reference used
/// by the builder args below. Value-preserving: only the phantom marker
/// changes.
pub fn untyped<T>(offset: WIPOffset<T>) -> TableRef {
    WIPOffset::new(offset.value())
}

pub struct ExecuteRequestArgs {
    pub target: i64,
    pub input: Option<TableRef>,
    pub fuel: u32,
    pub deadline_ms: u64,
}

pub fn create_execute_request<'b, 'f: 'b>(
    fbb: &'b mut FlatBufferBuilder<'f>,
    args: &ExecuteRequestArgs,
) -> TableRef {
    let start = fbb.start_table();
    fbb.push_slot::<i64>(4, args.target, 0);
    if let Some(x) = args.input {
        fbb.push_slot_always(6, x);
    }
    fbb.push_slot::<u32>(8, args.fuel, 0);
    fbb.push_slot::<u64>(10, args.deadline_ms, 0);
    fbb.end_table(start)
}

pub struct ExecuteResultArgs {
    pub status: i8,
    pub output: Option<TableRef>,
    pub provides: Option<TableRef>,
    pub consumed_fuel: u64,
}

pub fn create_execute_result<'b, 'f: 'b>(
    fbb: &'b mut FlatBufferBuilder<'f>,
    args: &ExecuteResultArgs,
) -> TableRef {
    let start = fbb.start_table();
    fbb.push_slot::<i8>(4, args.status, 0);
    if let Some(x) = args.output {
        fbb.push_slot_always(6, x);
    }
    if let Some(x) = args.provides {
        fbb.push_slot_always(8, x);
    }
    fbb.push_slot::<u64>(10, args.consumed_fuel, 0);
    fbb.end_table(start)
}

pub struct ContentNodeArgs {
    pub id: i64,
    pub lod: Option<TableRef>,
    pub meta: Option<TableRef>,
}

pub fn create_content_node<'b, 'f: 'b>(
    fbb: &'b mut FlatBufferBuilder<'f>,
    args: &ContentNodeArgs,
) -> TableRef {
    let start = fbb.start_table();
    fbb.push_slot::<i64>(4, args.id, 0);
    if let Some(x) = args.lod {
        fbb.push_slot_always(6, x);
    }
    if let Some(x) = args.meta {
        fbb.push_slot_always(8, x);
    }
    fbb.end_table(start)
}

pub struct WiringNodeArgs {
    pub name: Option<TableRef>,
    pub plugin_hash: Option<TableRef>,
    pub bytes: Option<TableRef>,
}

pub fn create_wiring_node<'b, 'f: 'b>(
    fbb: &'b mut FlatBufferBuilder<'f>,
    args: &WiringNodeArgs,
) -> TableRef {
    let start = fbb.start_table();
    if let Some(x) = args.name {
        fbb.push_slot_always(4, x);
    }
    if let Some(x) = args.plugin_hash {
        fbb.push_slot_always(6, x);
    }
    if let Some(x) = args.bytes {
        fbb.push_slot_always(8, x);
    }
    fbb.end_table(start)
}

pub struct WiringEdgeArgs {
    pub from: Option<TableRef>,
    pub to: Option<TableRef>,
}

pub fn create_wiring_edge<'b, 'f: 'b>(
    fbb: &'b mut FlatBufferBuilder<'f>,
    args: &WiringEdgeArgs,
) -> TableRef {
    let start = fbb.start_table();
    if let Some(x) = args.from {
        fbb.push_slot_always(4, x);
    }
    if let Some(x) = args.to {
        fbb.push_slot_always(6, x);
    }
    fbb.end_table(start)
}

pub struct WiringArgs {
    pub generation: u64,
    pub nodes: Option<TableRef>,
    pub edges: Option<TableRef>,
}

pub fn create_wiring<'b, 'f: 'b>(
    fbb: &'b mut FlatBufferBuilder<'f>,
    args: &WiringArgs,
) -> TableRef {
    let start = fbb.start_table();
    fbb.push_slot::<u64>(4, args.generation, 0);
    if let Some(x) = args.nodes {
        fbb.push_slot_always(6, x);
    }
    if let Some(x) = args.edges {
        fbb.push_slot_always(8, x);
    }
    fbb.end_table(start)
}

pub struct EnvelopeArgs {
    pub version: u32,
    pub kind: u8,
    pub request: Option<TableRef>,
    pub result: Option<TableRef>,
    pub node: Option<TableRef>,
    pub wiring: Option<TableRef>,
}

pub fn create_envelope<'b, 'f: 'b>(
    fbb: &'b mut FlatBufferBuilder<'f>,
    args: &EnvelopeArgs,
) -> TableRef {
    let start = fbb.start_table();
    fbb.push_slot::<u32>(4, args.version, 0);
    fbb.push_slot::<u8>(6, args.kind, 0);
    if let Some(x) = args.request {
        fbb.push_slot_always(8, x);
    }
    if let Some(x) = args.result {
        fbb.push_slot_always(10, x);
    }
    if let Some(x) = args.node {
        fbb.push_slot_always(12, x);
    }
    if let Some(x) = args.wiring {
        fbb.push_slot_always(14, x);
    }
    fbb.end_table(start)
}
