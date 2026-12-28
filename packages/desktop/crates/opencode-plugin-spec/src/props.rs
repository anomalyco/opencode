//! How the host reads a `ui.*` node's props table: by key, straight from the runtime's table,
//! with no intermediate value. The generated node tables use these types.

use std::fmt;
use std::sync::OnceLock;

/// What a prop holds, and so how the host reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropType {
    Number,
    /// A whole number.
    Integer,
    String,
    Bool,
    /// A semantic token name or a `ui.hex` color ([`crate::ColorSpec`]).
    Color,
    /// A number of points, or `"full"`.
    Size,
    /// A string, number or boolean the host hashes for a memo.
    MemoVersion,
    /// One of a contract enum's strings, by the enum's name.
    Enum(&'static str),
    /// A `view.Handler` value.
    Handler,
    /// A JavaScript function the host calls itself, such as `renderRow`.
    Function,
    /// One `ui.*` node.
    Node,
    /// An array of `ui.*` nodes.
    Nodes,
    /// A host object, by its contract type name, such as `PtySession`.
    Handle(&'static str),
    /// A record, by its contract type name.
    Record(&'static str),
    /// An array of the named type.
    List(&'static str),
    /// A string-keyed table.
    Map,
    Any,
}

/// One prop.
#[derive(Clone, Copy, Debug)]
pub struct PropSpec {
    name: &'static str,
    ty: PropType,
    required: bool,
}

impl PropSpec {
    pub const fn new(name: &'static str, ty: PropType, required: bool) -> Self {
        PropSpec { name, ty, required }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn ty(&self) -> PropType {
        self.ty
    }

    /// A node without it is an error; every other prop may be `null` or `undefined`.
    pub fn required(&self) -> bool {
        self.required
    }
}

/// Compact, relocation-free backing store for generated `UI_*_PROPS` tables.
/// Materializes `[PropSpec]` lazily on the first lookup hit or `all()`/`Debug` call.
pub(crate) struct PackedProps {
    pub(crate) pool: &'static str,
    pub(crate) prop_name_off: &'static [u16],
    pub(crate) prop_name_len: &'static [u8],
    pub(crate) prop_tag_req: &'static [u8],
    pub(crate) prop_ty_idx: &'static [u8],
    pub(crate) ty_off: &'static [u16],
    pub(crate) ty_len: &'static [u8],
    pub(crate) spec_name_off: &'static [u16],
    pub(crate) spec_name_len: &'static [u8],
    pub(crate) spec_base: &'static [u8],
    pub(crate) spec_start: &'static [u16],
    pub(crate) unpacked: OnceLock<Box<[PropSpec]>>,
}

impl PackedProps {
    fn str_at(&self, off: u16, len: u8) -> &'static str {
        let start = usize::from(off);
        self.pool.get(start..start + usize::from(len)).unwrap_or("")
    }

    fn name(&self, id: u8) -> &'static str {
        let cur = usize::from(id);
        match (self.spec_name_off.get(cur), self.spec_name_len.get(cur)) {
            (Some(&off), Some(&len)) => self.str_at(off, len),
            _ => "",
        }
    }

    fn find(&self, mut id: u8, key: &str) -> Option<usize> {
        let want = key.as_bytes();
        loop {
            let cur = usize::from(id);
            let start = usize::from(*self.spec_start.get(cur)?);
            let end = usize::from(*self.spec_start.get(cur + 1)?);
            let (Some(offs), Some(lens)) = (self.prop_name_off.get(start..end), self.prop_name_len.get(start..end)) else {
                return None;
            };
            for (rel, (&off, &len)) in offs.iter().zip(lens).enumerate() {
                let len = usize::from(len);
                let off = usize::from(off);
                if len == want.len() && self.pool.as_bytes().get(off..off + len) == Some(want) {
                    return Some(start + rel);
                }
            }
            let base = *self.spec_base.get(cur)?;
            if base == u8::MAX {
                return None;
            }
            id = base;
        }
    }

    fn decode_ty(&self, tag: u8, ty_idx: u8) -> PropType {
        let arg = || {
            let i = usize::from(ty_idx);
            match (self.ty_off.get(i), self.ty_len.get(i)) {
                (Some(&off), Some(&len)) => self.str_at(off, len),
                _ => "",
            }
        };
        match tag {
            0 => PropType::Number,
            1 => PropType::Integer,
            2 => PropType::String,
            3 => PropType::Bool,
            4 => PropType::Color,
            5 => PropType::Size,
            6 => PropType::MemoVersion,
            7 => PropType::Enum(arg()),
            8 => PropType::Handler,
            9 => PropType::Function,
            10 => PropType::Node,
            11 => PropType::Nodes,
            12 => PropType::Handle(arg()),
            13 => PropType::Record(arg()),
            14 => PropType::List(arg()),
            15 => PropType::Map,
            _ => PropType::Any,
        }
    }

    #[cold]
    #[inline(never)]
    fn init_unpacked(&self) -> Box<[PropSpec]> {
        self.prop_name_off
            .iter()
            .zip(self.prop_name_len)
            .zip(self.prop_tag_req)
            .zip(self.prop_ty_idx)
            .map(|(((&off, &len), &tag_req), &ty_idx)| {
                PropSpec::new(self.str_at(off, len), self.decode_ty(tag_req & 0x7f, ty_idx), tag_req & 0x80 != 0)
            })
            .collect()
    }

    fn all_unpacked(&'static self) -> &'static [PropSpec] {
        self.unpacked.get_or_init(|| self.init_unpacked())
    }

    fn get(&'static self, id: u8, key: &str) -> Option<&'static PropSpec> {
        let idx = self.find(id, key)?;
        self.all_unpacked().get(idx)
    }

    fn own(&'static self, id: u8) -> &'static [PropSpec] {
        let cur = usize::from(id);
        let (Some(&start), Some(&end)) = (self.spec_start.get(cur), self.spec_start.get(cur + 1)) else {
            return &[];
        };
        self.all_unpacked().get(usize::from(start)..usize::from(end)).unwrap_or(&[])
    }
}

#[derive(Clone, Copy)]
enum PropsRepr {
    Direct { name: &'static str, base: Option<&'static PropsSpec>, own: &'static [PropSpec] },
    Packed { table: &'static PackedProps, id: u8 },
}

/// A props type: its own props and the props type it extends.
pub struct PropsSpec {
    repr: PropsRepr,
}

impl PropsSpec {
    pub const fn new(name: &'static str, base: Option<&'static PropsSpec>, own: &'static [PropSpec]) -> Self {
        PropsSpec { repr: PropsRepr::Direct { name, base, own } }
    }

    pub(crate) const fn packed(table: &'static PackedProps, id: u8) -> Self {
        PropsSpec { repr: PropsRepr::Packed { table, id } }
    }

    /// The contract's name for it, such as `UiBoxProps`.
    pub fn name(&self) -> &'static str {
        match self.repr {
            PropsRepr::Direct { name, .. } => name,
            PropsRepr::Packed { table, id } => table.name(id),
        }
    }

    /// A prop by key. The host warns once per unknown key and ignores it.
    pub fn get(&self, key: &str) -> Option<&'static PropSpec> {
        match self.repr {
            PropsRepr::Direct { base, own, .. } => own.iter().find(|p| p.name == key).or_else(|| base.and_then(|b| b.get(key))),
            PropsRepr::Packed { table, id } => table.get(id, key),
        }
    }

    /// Every prop, the base type's first.
    pub fn all(&self) -> impl Iterator<Item = &'static PropSpec> {
        let mut chain: Vec<&'static [PropSpec]> = Vec::new();
        let mut next = self.repr;
        loop {
            match next {
                PropsRepr::Direct { base, own, .. } => {
                    chain.push(own);
                    let Some(b) = base else {
                        break;
                    };
                    next = b.repr;
                }
                PropsRepr::Packed { table, id } => {
                    push_packed_chain(table, id, &mut chain);
                    break;
                }
            }
        }
        chain.into_iter().rev().flat_map(<[PropSpec]>::iter)
    }
}

fn push_packed_chain(table: &'static PackedProps, mut id: u8, chain: &mut Vec<&'static [PropSpec]>) {
    loop {
        chain.push(table.own(id));
        let Some(&base) = table.spec_base.get(usize::from(id)) else {
            return;
        };
        if base == u8::MAX {
            return;
        }
        id = base;
    }
}

struct DebugPackedProps(&'static PackedProps, u8);

impl fmt::Debug for DebugPackedProps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (table, id) = (self.0, self.1);
        let base = table.spec_base.get(usize::from(id)).copied().filter(|&b| b != u8::MAX).map(|b| DebugPackedProps(table, b));
        f.debug_struct("PropsSpec").field("name", &table.name(id)).field("base", &base).field("own", &table.own(id)).finish()
    }
}

impl fmt::Debug for PropsSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.repr {
            PropsRepr::Direct { name, base, own } => {
                f.debug_struct("PropsSpec").field("name", &name).field("base", &base).field("own", &own).finish()
            }
            PropsRepr::Packed { table, id } => DebugPackedProps(table, id).fmt(f),
        }
    }
}
