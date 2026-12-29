//! Read Blender's own SDNA layout. Saved pointer values are opaque block keys.
//! A DATA key is only unique within its owning ID (especially in 5.x).
use std::collections::HashMap;

const MAX_BLOCKS: usize = 65_536;
const MAX_DNA: usize = 1024 * 1024;

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (data, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(data)
    }

    fn short(&mut self) -> Option<usize> {
        Some(usize::from(u16::from_le_bytes(
            self.take(2)?.try_into().ok()?,
        )))
    }

    fn word(&mut self) -> Option<usize> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize)
    }

    fn long(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn tag(&mut self, value: &[u8]) -> Option<()> {
        (self.take(value.len())? == value).then_some(())
    }

    fn strings(&mut self, tag: &[u8], limit: usize) -> Option<Vec<&'a str>> {
        self.tag(tag)?;
        let count = self.word()?;
        if count > limit {
            return None;
        }
        let mut names = Vec::with_capacity(count);
        for _ in 0..count {
            let len = self.0.iter().take(128).position(|&b| b == 0)?;
            let name = std::str::from_utf8(self.take(len)?).ok()?;
            self.take(1)?;
            names.push(name);
        }
        self.take(self.0.len() % 4)?;
        Some(names)
    }
}

struct Layout<'a> {
    name: &'a str,
    stride: usize,
    fields: HashMap<&'a str, Field<'a>>,
}

struct Field<'a> {
    ty: &'a str,
    offset: usize,
    size: usize,
}

fn schema(bytes: &[u8]) -> Option<Vec<Layout<'_>>> {
    if bytes.len() > MAX_DNA || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut src = Cursor(bytes);
    src.tag(b"SDNA")?;
    let names = src.strings(b"NAME", 16_384)?;
    let types = src.strings(b"TYPE", 4096)?;
    src.tag(b"TLEN")?;
    let sizes = (0..types.len())
        .map(|_| src.short())
        .collect::<Option<Vec<_>>>()?;
    src.take(src.0.len() % 4)?;
    src.tag(b"STRC")?;
    let count = src.word()?;
    if count > types.len() {
        return None;
    }
    let mut layouts = Vec::with_capacity(count);
    let mut remaining = 65_536usize;
    let mut indexed = std::collections::HashSet::new();
    for _ in 0..count {
        let ty = src.short()?;
        let name = *types.get(ty)?;
        let stride = sizes[ty];
        let num = src.short()?;
        remaining = remaining.checked_sub(num)?;
        // Only index members used by the preview. Index 0 is Blender's raw data marker.
        let used = matches!(
            name,
            "FileGlobal"
                | "Scene"
                | "ViewLayer"
                | "LayerCollection"
                | "Collection"
                | "CollectionObject"
                | "Base"
                | "Object"
                | "Mesh"
                | "ListBase"
                | "MVert"
                | "MLoop"
                | "MPoly"
                | "CustomData"
                | "CustomDataLayer"
                | "AttributeStorage"
                | "Attribute"
                | "AttributeArray"
                | "vec3f"
                | "MIntProperty"
        );
        let mut fields = HashMap::new();
        let mut offset = 0usize;
        for _ in 0..num {
            let field_ty = src.short()?;
            let decl = *names.get(src.short()?)?;
            let ty = *types.get(field_ty)?;
            if !used {
                continue;
            }
            // DNA includes explicit padding. A pointer has the file's pointer
            // width, regardless of the TLEN of the pointed-to structure.
            let mut size = if decl.starts_with('*') || decl.starts_with("(*") {
                8
            } else {
                sizes[field_ty]
            };
            for dim in decl.split('[').skip(1) {
                size = size.checked_mul(dim.strip_suffix(']')?.parse().ok()?)?;
            }
            if fields.insert(decl, Field { ty, offset, size }).is_some() {
                return None;
            }
            offset = offset.checked_add(size)?;
            if offset > stride {
                return None;
            }
        }
        if used && (stride == 0 || offset != stride || !indexed.insert(name)) {
            return None;
        }
        // Every list is read as a pair of 64-bit keys. Verify that layout once.
        if name == "ListBase"
            && (fields.get("*first")?.offset != 0
                || fields.get("*last")?.offset != 8
                || stride != 16)
        {
            return None;
        }
        layouts.push(Layout {
            name,
            stride,
            fields,
        });
    }
    (src.0.is_empty() && indexed.contains("ListBase")).then_some(layouts)
}

#[derive(Clone, Copy)]
struct Block<'a> {
    code: [u8; 4],
    index: usize,
    count: usize,
    data: &'a [u8],
}

pub(super) struct File<'a> {
    layouts: Vec<Layout<'a>>,
    global: Block<'a>,
    blocks: HashMap<(u64, u64), Block<'a>>,
}

impl<'a> File<'a> {
    pub(super) fn parse(bytes: &'a [u8]) -> Option<Self> {
        let mut src = Cursor(bytes);
        src.tag(b"BLENDER")?;
        let wide = src.0.starts_with(b"17-01v");
        src.tag(if wide { b"17-01v" } else { b"-v" })?;
        let version = src.take(if wide { 4 } else { 3 })?;
        if !version.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let version = std::str::from_utf8(version).ok()?.parse::<u16>().ok()?;
        if !(280..600).contains(&version) || (wide && version < 500) {
            return None;
        }

        let mut global = None;
        let mut dna = None;
        let mut blocks = HashMap::new();
        let mut owner = None;
        for _ in 0..MAX_BLOCKS {
            let code = src.take(4)?.try_into().ok()?;
            let word = src.word()?;
            let address = src.long()?;
            let (index, len, count) = if wide {
                (
                    word,
                    usize::try_from(src.long()?).ok()?,
                    usize::try_from(src.long()?).ok()?,
                )
            } else {
                (src.word()?, word, src.word()?)
            };
            let block = Block {
                code,
                index,
                count,
                data: src.take(len)?,
            };
            if &code != b"DATA" {
                owner = None;
            }
            let scope = match &code {
                b"GLOB" if global.is_none() => {
                    global = Some(block);
                    continue;
                }
                b"DNA1" if dna.is_none() => {
                    dna = Some(block.data);
                    continue;
                }
                b"GLOB" | b"DNA1" => return None,
                b"ENDB" => {
                    if !src.0.is_empty() || len != 0 || count != 0 {
                        return None;
                    }
                    return Some(Self {
                        layouts: schema(dna?)?,
                        global: global?,
                        blocks,
                    });
                }
                b"SC\0\0" | b"ME\0\0" | b"GR\0\0" => {
                    owner = Some(address);
                    0
                }
                b"OB\0\0" => 0,
                b"DATA" => match owner {
                    Some(id) => id,
                    None => continue,
                },
                _ => continue,
            };
            if address == 0 || blocks.insert((scope, address), block).is_some() {
                return None;
            }
        }
        None
    }

    fn records<'b>(
        &'b self,
        block: Block<'b>,
        ty: &str,
        count: usize,
    ) -> Option<impl Iterator<Item = Record<'b>> + 'b> {
        let layout = self.layouts.get(block.index)?;
        if block.index == 0
            || layout.name != ty
            || layout.stride == 0
            || block.count != count
            || block.data.len() != layout.stride.checked_mul(count)?
        {
            return None;
        }
        Some(
            block
                .data
                .chunks_exact(layout.stride)
                .map(move |data| Record { layout, data }),
        )
    }

    pub(super) fn global(&self) -> Option<Record<'_>> {
        self.records(self.global, "FileGlobal", 1)?.next()
    }

    pub(super) fn id(&self, address: u64, code: &[u8; 4], ty: &str) -> Option<Record<'_>> {
        let block = self.blocks.get(&(0, address))?;
        if &block.code != code {
            return None;
        }
        self.records(*block, ty, 1)?.next()
    }

    pub(super) fn array(
        &self,
        owner: u64,
        address: u64,
        ty: &str,
        count: usize,
    ) -> Option<impl Iterator<Item = Record<'_>>> {
        if owner == 0 {
            return None;
        }
        self.records(*self.blocks.get(&(owner, address))?, ty, count)
    }

    pub(super) fn one(&self, owner: u64, address: u64, ty: &str) -> Option<Record<'_>> {
        self.array(owner, address, ty, 1)?.next()
    }

    pub(super) fn raw(&self, owner: u64, address: u64) -> Option<&[u8]> {
        let block = self.blocks.get(&(owner, address))?;
        (owner != 0 && block.index == 0 && block.count == 1).then_some(block.data)
    }

    pub(super) fn embedded<'b>(
        &'b self,
        parent: Record<'b>,
        name: &str,
        ty: &str,
    ) -> Option<Record<'b>> {
        let data = parent.typed(name, ty)?;
        let layout = self.layouts.iter().find(|layout| layout.name == ty)?;
        (layout.stride == data.len()).then_some(Record { layout, data })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Record<'a> {
    layout: &'a Layout<'a>,
    data: &'a [u8],
}

impl<'a> Record<'a> {
    pub(super) fn has(self, name: &str) -> bool {
        self.layout.fields.contains_key(name)
    }

    pub(super) fn bytes(self, name: &str) -> Option<&'a [u8]> {
        let field = self.layout.fields.get(name)?;
        self.data.get(field.offset..field.offset + field.size)
    }

    fn typed(self, name: &str, ty: &str) -> Option<&'a [u8]> {
        (self.layout.fields.get(name)?.ty == ty).then_some(())?;
        self.bytes(name)
    }

    pub(super) fn ptr(self, name: &str) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(name)?.try_into().ok()?))
    }

    pub(super) fn number(self, name: &str) -> Option<usize> {
        let field = self.layout.fields.get(name)?;
        let b = self.data.get(field.offset..field.offset + field.size)?;
        match (field.ty, field.size) {
            ("char" | "uchar" | "int8_t" | "uint8_t", 1) => Some(usize::from(b[0])),
            ("short" | "ushort" | "int16_t" | "uint16_t", 2) => {
                Some(usize::from(u16::from_le_bytes(b.try_into().ok()?)))
            }
            ("int" | "uint" | "int32_t" | "uint32_t", 4) => {
                Some(u32::from_le_bytes(b.try_into().ok()?) as usize)
            }
            ("int64_t" | "uint64_t", 8) => {
                usize::try_from(u64::from_le_bytes(b.try_into().ok()?)).ok()
            }
            _ => None,
        }
    }

    pub(super) fn floats<const N: usize>(self, name: &str) -> Option<[f64; N]> {
        let bytes = self.typed(name, "float")?;
        if bytes.len() != 4 * N {
            return None;
        }
        let mut result = [0.; N];
        for (value, b) in result.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *value = f64::from(f32::from_le_bytes(*b));
        }
        result.iter().all(|x| x.is_finite()).then_some(result)
    }

    pub(super) fn list(self, name: &str) -> Option<(u64, u64)> {
        let mut list = Cursor(self.typed(name, "ListBase")?);
        let pair = (list.long()?, list.long()?);
        list.0.is_empty().then_some(pair)
    }
}
