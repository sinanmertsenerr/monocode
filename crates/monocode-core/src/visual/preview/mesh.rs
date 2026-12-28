//! Geometry-only previews: never load an OBJ material, script or texture.
type Mesh = (Vec<[f32; 3]>, Vec<[usize; 3]>);
const MAX_TRIANGLES: usize = 12_000;
const MAX_VERTICES: usize = 3 * MAX_TRIANGLES;

/// Normalize the largest axis to two units so the same orbit camera can
/// show millimetre parts and architectural exports without clipping.
pub fn mesh(bytes: &[u8], extension: &str) -> Option<Mesh> {
    if bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    let (mut vertices, faces) = match extension {
        "obj" => obj(std::str::from_utf8(bytes).ok()?)?,
        "stl" => stl(bytes)?,
        _ => return None,
    };
    if faces.is_empty() {
        return None;
    }
    let mut low = [f32::MAX; 3];
    let mut high = [f32::MIN; 3];
    for p in &vertices {
        for a in 0..3 {
            if !p[a].is_finite() || p[a].abs() > 1e12 {
                return None;
            }
            low[a] = low[a].min(p[a]);
            high[a] = high[a].max(p[a]);
        }
    }
    let span = (0..3).map(|a| high[a] - low[a]).fold(0f32, f32::max);
    if span <= f32::EPSILON {
        return None;
    }
    for p in &mut vertices {
        for a in 0..3 {
            p[a] = 2. * (p[a] - low[a]) / span - (high[a] - low[a]) / span;
        }
    }
    Some((vertices, faces))
}

fn coordinate<'a>(mut values: impl Iterator<Item = &'a str>) -> Option<[f32; 3]> {
    Some([
        values.next()?.parse().ok()?,
        values.next()?.parse().ok()?,
        values.next()?.parse().ok()?,
    ])
}

fn obj(source: &str) -> Option<Mesh> {
    let mut points = vec![];
    let mut faces = vec![];
    for line in source.lines() {
        let mut words = line.split('#').next()?.split_ascii_whitespace();
        match words.next() {
            Some("v") => {
                if points.len() >= MAX_VERTICES {
                    return None;
                }
                points.push(coordinate(words)?);
            }
            Some("f") => {
                let index = |s: &str| {
                    let n = s.split('/').next()?.parse::<isize>().ok()?;
                    let id = if n < 0 {
                        points.len().checked_add_signed(n)?
                    } else {
                        (n as usize).checked_sub(1)?
                    };
                    (id < points.len()).then_some(id)
                };
                let first = index(words.next()?)?;
                let mut previous = index(words.next()?)?;
                for word in words {
                    if faces.len() >= MAX_TRIANGLES {
                        return None;
                    }
                    let next = index(word)?;
                    faces.push([first, previous, next]);
                    previous = next;
                }
            }
            _ => {}
        }
    }
    Some((points, faces))
}

fn stl(bytes: &[u8]) -> Option<Mesh> {
    let mut points = vec![];
    // A binary file can also start with "solid". Check the record length first.
    let count = bytes
        .get(80..84)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    if count.is_some_and(|n| n <= MAX_TRIANGLES && 84 + 50 * n == bytes.len()) {
        for face in bytes[84..].as_chunks::<50>().0 {
            for v in face[12..48].as_chunks::<12>().0 {
                points.push(std::array::from_fn(|i| {
                    f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap())
                }));
            }
        }
    } else {
        let source = std::str::from_utf8(bytes).ok()?;
        if !source.trim_start().starts_with("solid") {
            return None;
        }
        for line in source.lines() {
            let mut words = line.split_ascii_whitespace();
            if words.next() == Some("vertex") {
                if points.len() >= MAX_VERTICES {
                    return None;
                }
                points.push(coordinate(words)?);
            }
        }
    }
    if points.len() % 3 != 0 {
        return None;
    }
    let indices = (0..points.len())
        .step_by(3)
        .map(|i| [i, i + 1, i + 2])
        .collect();
    Some((points, indices))
}
