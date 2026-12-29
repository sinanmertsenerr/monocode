//! Static Blender meshes for the native orbit view. No Blender runtime,
//! paths, script evaluation, linked assets or dependency graph evaluation.
mod blocks;
mod geometry;
mod transform;

use blocks::{File, Record};
use std::{
    collections::HashSet,
    io::{BufRead, Read},
};

type Mesh = (Vec<[f32; 3]>, Vec<[usize; 3]>);
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FRAMES: usize = 1024;
const MAX_TRIANGLES: usize = 12_000;
const MAX_VERTICES: usize = 3 * MAX_TRIANGLES;

/// Read the saved view layer of a little-endian 64-bit Blender 2.80–5.x file.
/// Unsupported scenes return None so the caller can use the saved thumbnail.
/// Run on a background thread with a local reader, starting at byte zero.
pub fn blend_mesh(mut input: impl BufRead) -> Option<Mesh> {
    // Read across short buffers, including a one-byte BufReader. Bound both
    // sides of the decoder (empty compressed frames still cost work).
    let mut magic = [0; 4];
    input.read_exact(&mut magic).ok()?;
    let mut source = magic.as_slice().chain(input).take(MAX_BYTES);
    let mut data = Vec::new();
    for _ in 0..MAX_FRAMES {
        match magic {
            [0x1f, 0x8b, ..] => read(flate2::bufread::GzDecoder::new(&mut source), &mut data)?,
            [0x28, 0xb5, 0x2f, 0xfd] => {
                let mut decoder = zstd::stream::read::Decoder::with_buffer(&mut source)
                    .ok()?
                    .single_frame();
                decoder.window_log_max(25).ok()?;
                read(decoder, &mut data)?;
            }
            [b'B', b'L', b'E', b'N'] => read(&mut source, &mut data)?,
            _ => return None,
        }
        if source.fill_buf().ok()?.is_empty() {
            break;
        }
    }
    if source.limit() == 0 || !source.fill_buf().ok()?.is_empty() {
        return None;
    }
    let file = File::parse(&data)?;
    let mut mesh = (Vec::new(), Vec::new());
    for object in visible_meshes(&file)? {
        let world = transform::world(&file, object)?;
        geometry::append(&file, object.ptr("*data")?, &world, &mut mesh)?;
    }
    normalize(mesh)
}

fn read(input: impl Read, data: &mut Vec<u8>) -> Option<()> {
    input
        .take(MAX_BYTES - data.len() as u64)
        .read_to_end(data)
        .ok()?;
    (data.len() < MAX_BYTES as usize).then_some(())
}

// Follow only the active scene's lists. In particular, scanning ME/OB blocks
// would include orphan data, other scenes and hidden source collections.
fn visible_meshes<'a>(file: &'a File<'_>) -> Option<Vec<Record<'a>>> {
    let global = file.global()?;
    let scene = global.ptr("*curscene")?;
    let root = file.id(scene, b"SC\0\0", "Scene")?;
    let master = root.ptr("*master_collection")?;
    let active = global.ptr("*cur_view_layer")?;
    let mut remaining = 16_384usize;
    let mut list = |owner, links: (u64, u64), ty: &str| {
        let (mut addr, last) = links;
        let mut prev = 0;
        let mut items = Vec::new();
        while addr != 0 {
            // One shared budget covers cyclic or repeatedly referenced lists.
            remaining = remaining.checked_sub(1)?;
            let record = file.one(owner, addr, ty)?;
            if record.ptr("*prev")? != prev {
                return None;
            }
            items.push((addr, record));
            prev = addr;
            addr = record.ptr("*next")?;
        }
        (prev == last).then_some(items)
    };
    let layers = list(scene, root.list("view_layers")?, "ViewLayer")?;
    let layer = layers.iter().find(|(addr, _)| *addr == active)?.1;
    let mut pending = list(scene, layer.list("layer_collections")?, "LayerCollection")?;
    if pending.len() != 1 || pending[0].1.ptr("*collection")? != master {
        return None;
    }
    let mut visible = HashSet::new();
    while let Some((_, link)) = pending.pop() {
        // LAYER_COLLECTION_EXCLUDE and LAYER_COLLECTION_HIDE.
        if link.number("flag")? & ((1 << 4) | (1 << 7)) != 0 {
            continue;
        }
        let id = link.ptr("*collection")?;
        let (owner, collection) = if id == master {
            (scene, file.one(scene, id, "Collection")?)
        } else {
            (id, file.id(id, b"GR\0\0", "Collection")?)
        };
        if collection.number("flag")? & 1 != 0 {
            continue; // COLLECTION_HIDE_VIEWPORT
        }
        for (_, member) in list(owner, collection.list("gobject")?, "CollectionObject")? {
            visible.insert(member.ptr("*ob")?);
        }
        pending.extend(list(
            scene,
            link.list("layer_collections")?,
            "LayerCollection",
        )?);
    }

    let mut objects = Vec::new();
    for (_, base) in list(scene, layer.list("object_bases")?, "Base")? {
        let address = base.ptr("*object")?;
        if !visible.remove(&address) || base.number("flag")? & (1 << 8) != 0 {
            continue; // BASE_HIDDEN
        }
        let object = file.id(address, b"OB\0\0", "Object")?;
        if object.number("restrictflag")? & 1 != 0 {
            continue; // OB_HIDE_VIEWPORT
        }
        // An instancer's source mesh is not the scene it would generate.
        if object.number("transflag")? & ((1 << 4) | (1 << 8) | (1 << 9) | (1 << 11)) != 0 {
            return None;
        }
        match object.number("type")? {
            1 if objects.len() < 1024 && object.list("modifiers")? == (0, 0) => {
                objects.push(object);
            }
            // Empties, lights, cameras, speakers and light probes have no surface.
            0 | 10..=13 => {}
            _ => return None,
        }
    }
    if !visible.is_empty() {
        return None;
    }
    Some(objects)
}

fn normalize((mut points, mut faces): geometry::Geometry) -> Option<Mesh> {
    if faces.is_empty() {
        return None;
    }
    // Only triangles are rendered. Do not let loose vertices outside the
    // visible surface skew the bounding box, and keep the saved vertex order.
    let mut remap = vec![usize::MAX; points.len()];
    for &index in faces.iter().flatten() {
        *remap.get_mut(index)? = 0;
    }
    let mut used = 0;
    for (old, new) in remap.iter_mut().enumerate() {
        if *new != usize::MAX {
            points[used] = points[old];
            *new = used;
            used += 1;
        }
    }
    points.truncate(used);
    for index in faces.iter_mut().flatten() {
        *index = remap[*index];
    }
    let mut low = [f64::MAX; 3];
    let mut high = [f64::MIN; 3];
    for p in &points {
        for i in 0..3 {
            if !p[i].is_finite() || p[i].abs() > 1e12 {
                return None;
            }
            low[i] = low[i].min(p[i]);
            high[i] = high[i].max(p[i]);
        }
    }
    let span = (0..3).map(|i| high[i] - low[i]).fold(0., f64::max);
    if span <= f64::EPSILON {
        return None;
    }
    for p in &mut points {
        for i in 0..3 {
            p[i] = (2. * (p[i] - low[i]) - (high[i] - low[i])) / span;
        }
    }
    Some((
        points.into_iter().map(|p| p.map(|v| v as f32)).collect(),
        faces,
    ))
}

#[cfg(test)]
mod tests;
