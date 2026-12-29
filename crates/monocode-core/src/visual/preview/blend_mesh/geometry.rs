//! Mesh topology moved from MVert/MLoop/MPoly (2.8–3.x) to named
//! CustomData layers (4.x) and then to AttributeStorage (5.x).
use super::{
    blocks::{File, Record},
    transform::Transform,
    MAX_TRIANGLES, MAX_VERTICES,
};

type Point = [f64; 3];
pub(super) type Geometry = (Vec<Point>, Vec<[usize; 3]>);

struct Polygons {
    points: Vec<Point>,
    corners: Vec<usize>,
    offsets: Vec<usize>,
}

pub(super) fn append(
    file: &File<'_>,
    id: u64,
    world: &Transform,
    (vertices, triangles): &mut Geometry,
) -> Option<()> {
    let mesh = file.id(id, b"ME\0\0", "Mesh")?;
    let nv = mesh.number("totvert")?;
    let nf = mesh.number("totpoly")?;
    let nc = mesh.number("totloop")?;
    if mesh.ptr("*key")? != 0
        || mesh.ptr("*adt")? != 0
        || !(3..=MAX_VERTICES - vertices.len()).contains(&nv)
        || !(1..=MAX_TRIANGLES - triangles.len()).contains(&nf)
        || !(3 * nf..=MAX_TRIANGLES - triangles.len() + 2 * nf).contains(&nc)
    {
        return None;
    }
    let mut polygons = Polygons {
        points: Vec::with_capacity(nv),
        corners: Vec::with_capacity(nc),
        offsets: Vec::with_capacity(nf + 1),
    };
    // Old pointers can remain nonzero in files written after a version
    // migration. When offsets exist the named attributes are authoritative.
    if mesh.has("*poly_offset_indices") && mesh.ptr("*poly_offset_indices")? != 0 {
        let offsets = file.raw(id, mesh.ptr("*poly_offset_indices")?)?;
        polygons.offsets = integers(offsets, nf + 1)?;
        let storage = if mesh.has("attribute_storage") {
            Some(file.embedded(mesh, "attribute_storage", "AttributeStorage")?)
        } else {
            None
        };
        if let Some(attributes) = storage.filter(|r| r.number("dna_attributes_num") != Some(0)) {
            polygons.attributes(file, id, attributes, nv, nc)?;
        } else {
            polygons.custom_data(file, id, mesh, nv, nc)?;
        }
    } else {
        for vert in file.array(id, mesh.ptr("*mvert")?, "MVert", nv)? {
            if vert.number("flag")? & (1 << 4) != 0 {
                return None; // ME_HIDE
            }
            polygons.points.push(vert.floats("co[3]")?);
        }
        for corner in file.array(id, mesh.ptr("*mloop")?, "MLoop", nc)? {
            polygons.corners.push(corner.number("v")?);
        }
        polygons.offsets.push(0);
        for poly in file.array(id, mesh.ptr("*mpoly")?, "MPoly", nf)? {
            let start = poly.number("loopstart")?;
            if Some(&start) != polygons.offsets.last() || poly.number("flag")? & (1 << 4) != 0 {
                return None;
            }
            polygons
                .offsets
                .push(start.checked_add(poly.number("totloop")?)?);
        }
    }

    if polygons.points.len() != nv
        || polygons.corners.len() != nc
        || polygons.corners.iter().any(|&i| i >= nv)
        || polygons.offsets.first() != Some(&0)
        || polygons.offsets.last() != Some(&nc)
    {
        return None;
    }
    let base = vertices.len();
    let start = triangles.len();
    for bounds in polygons.offsets.windows(2) {
        let face = polygons.corners.get(bounds[0]..bounds[1])?;
        triangulate(&polygons.points, face, base, triangles)?;
    }
    if world.mirrored()? {
        for triangle in &mut triangles[start..] {
            triangle.swap(1, 2);
        }
    }
    vertices.extend(polygons.points.into_iter().map(|p| world.y_up(p)));
    Some(())
}

fn integers(bytes: &[u8], count: usize) -> Option<Vec<usize>> {
    if bytes.len() != count.checked_mul(4)? {
        return None;
    }
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&v| u32::from_le_bytes(v) as usize)
            .collect(),
    )
}

fn name(bytes: &[u8]) -> Option<&[u8]> {
    bytes.get(..bytes.iter().take(256).position(|&b| b == 0)?)
}

impl Polygons {
    fn custom_data(
        &mut self,
        file: &File<'_>,
        id: u64,
        mesh: Record<'_>,
        nv: usize,
        nc: usize,
    ) -> Option<()> {
        for domain in ["vdata", "ldata", "pdata"] {
            let data = file.embedded(mesh, domain, "CustomData")?;
            let count = data.number("totlayer")?;
            if count == 0 {
                continue;
            }
            if count > 256 || data.ptr("*external")? != 0 {
                return None;
            }
            for layer in file.array(id, data.ptr("*layers")?, "CustomDataLayer", count)? {
                let key = name(
                    layer
                        .bytes("name[68]")
                        .or_else(|| layer.bytes("name[64]"))?,
                )?;
                let address = layer.ptr("*data")?;
                match key {
                    b"position" => {
                        if domain != "vdata"
                            || layer.number("type")? != 48
                            || !self.points.is_empty()
                        {
                            return None;
                        }
                        for v in file.array(id, address, "vec3f", nv)? {
                            let [x] = v.floats("x")?;
                            let [y] = v.floats("y")?;
                            let [z] = v.floats("z")?;
                            self.points.push([x, y, z]);
                        }
                    }
                    b".corner_vert" => {
                        if domain != "ldata"
                            || layer.number("type")? != 11
                            || !self.corners.is_empty()
                        {
                            return None;
                        }
                        for v in file.array(id, address, "MIntProperty", nc)? {
                            self.corners.push(v.number("i")?);
                        }
                    }
                    b".hide_poly" | b".hide_vert" => return None,
                    _ => {}
                }
            }
        }
        Some(())
    }

    fn attributes(
        &mut self,
        file: &File<'_>,
        id: u64,
        storage: Record<'_>,
        nv: usize,
        nc: usize,
    ) -> Option<()> {
        let count = storage.number("dna_attributes_num")?;
        if count > 256 {
            return None;
        }
        for attr in file.array(id, storage.ptr("*dna_attributes")?, "Attribute", count)? {
            let key = name(file.raw(id, attr.ptr("*name")?)?)?;
            // Blender AttrDomain::Point / Corner and AttrType::Float3 / Int32.
            let (domain, ty, len) = match key {
                b"position" if self.points.is_empty() => (0, 7, nv),
                b".corner_vert" if self.corners.is_empty() => (3, 3, nc),
                b"position" | b".corner_vert" | b".hide_poly" | b".hide_vert" => return None,
                _ => continue,
            };
            if attr.number("domain")? != domain
                || attr.number("data_type")? != ty
                || attr.number("storage_type")? != 0
            {
                return None;
            }
            let array = file.one(id, attr.ptr("*data")?, "AttributeArray")?;
            if array.number("size")? != len
                || (array.has("is_single") && array.number("is_single")? != 0)
            {
                return None;
            }
            let raw = file.raw(id, array.ptr("*data")?)?;
            if domain == 0 {
                if raw.len() != len * 12 {
                    return None;
                }
                for v in raw.as_chunks::<12>().0 {
                    let coords = v.as_chunks::<4>().0;
                    self.points.push(std::array::from_fn(|i| {
                        f64::from(f32::from_le_bytes(coords[i]))
                    }));
                }
            } else {
                self.corners = integers(raw, len)?;
            }
        }
        Some(())
    }
}

// Project along the dominant component of the polygon normal. A triangle
// fan can fill space outside a concave face, so clip only interior ears.
fn triangulate(
    points: &[Point],
    face: &[usize],
    base: usize,
    out: &mut Vec<[usize; 3]>,
) -> Option<()> {
    if !(3..=128).contains(&face.len()) {
        return None;
    }
    let mut normal = [0.; 3];
    for (i, &a) in face.iter().enumerate() {
        let b = face[(i + 1) % face.len()];
        if face[..i].contains(&a) {
            return None;
        }
        for (k, n) in normal.iter_mut().enumerate() {
            let (x, y) = ((k + 1) % 3, (k + 2) % 3);
            *n += (points[a][x] - points[b][x]) * (points[a][y] + points[b][y]);
        }
    }
    let axis = (0..3).max_by(|&a, &b| normal[a].abs().total_cmp(&normal[b].abs()))?;
    if !normal[axis].is_finite() || normal[axis] == 0. {
        return None;
    }
    let (x, y) = ((axis + 1) % 3, (axis + 2) % 3);
    let side = |a: usize, b: usize, c: usize| {
        let (a, b, c) = (points[a], points[b], points[c]);
        ((b[x] - a[x]) * (c[y] - a[y]) - (b[y] - a[y]) * (c[x] - a[x])) * normal[axis].signum()
    };
    let mut ring = face.to_vec();
    // Bound even adversarial polygons with no valid ear.
    let mut budget = face.len() * 4;
    while ring.len() > 3 {
        let n = ring.len();
        let mut clipped = false;
        for i in 0..n {
            budget = budget.checked_sub(1)?;
            let (a, b, c) = (ring[i], ring[(i + 1) % n], ring[(i + 2) % n]);
            if side(a, b, c) <= 0.
                || ring.iter().any(|&p| {
                    p != a
                        && p != b
                        && p != c
                        && side(a, b, p) >= 0.
                        && side(b, c, p) >= 0.
                        && side(c, a, p) >= 0.
                })
            {
                continue;
            }
            out.push([base + a, base + b, base + c]);
            ring.remove((i + 1) % n);
            clipped = true;
            break;
        }
        if !clipped {
            return None;
        }
    }
    if side(ring[0], ring[1], ring[2]) <= 0. {
        return None;
    }
    out.push([base + ring[0], base + ring[1], base + ring[2]]);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concave_face_uses_interior_diagonals_only() {
        let points = [
            [0., 0., 0.],
            [3., 0., 0.],
            [3., 3., 0.],
            [2., 1., 0.],
            [0., 3., 0.],
        ];
        let mut faces = Vec::new();
        triangulate(&points, &[0, 1, 2, 3, 4], 0, &mut faces).unwrap();
        assert_eq!(faces.len(), 3);
        assert!(!faces.iter().any(|t| t.contains(&0) && t.contains(&2)));
        let mut clockwise = Vec::new();
        triangulate(&points, &[4, 3, 2, 1, 0], 0, &mut clockwise).unwrap();
        assert_eq!(clockwise.len(), 3);
        assert!(!clockwise.iter().any(|t| t.contains(&0) && t.contains(&2)));
    }

    #[test]
    fn malformed_polygons_are_rejected() {
        let points = [
            [0., 3., 0.],
            [3., 1., 0.],
            [2., -3., 0.],
            [-2., -3., 0.],
            [-3., 1., 0.],
        ];
        for face in [[0, 2, 4, 1, 3], [0, 1, 2, 0, 4]] {
            assert!(triangulate(&points, &face, 0, &mut Vec::new()).is_none());
        }
    }
}
