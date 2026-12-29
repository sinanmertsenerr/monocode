//! Blender 4.x removed the saved object-to-world matrix. Reconstruct it from
//! the static transform channels, including deltas and object parenting.
use super::blocks::{File, Record};

type Point = [f64; 3];

// Three basis columns and a translation in Blender's Z-up coordinates.
pub(super) struct Transform([Point; 4]);

impl Transform {
    fn apply(&self, point: Point, translate: bool) -> Point {
        let [x, y, z, t] = self.0;
        std::array::from_fn(|i| {
            point[0] * x[i] + point[1] * y[i] + point[2] * z[i] + if translate { t[i] } else { 0. }
        })
    }

    fn then(self, outer: Self) -> Self {
        Self(std::array::from_fn(|i| outer.apply(self.0[i], i == 3)))
    }

    pub(super) fn y_up(&self, point: Point) -> Point {
        let [x, y, z] = self.apply(point, true);
        [x, z, -y]
    }

    pub(super) fn mirrored(&self) -> Option<bool> {
        let [a, b, c, _] = self.0;
        let determinant = a[0] * (b[1] * c[2] - b[2] * c[1])
            + a[1] * (b[2] * c[0] - b[0] * c[2])
            + a[2] * (b[0] * c[1] - b[1] * c[0]);
        (determinant.is_finite() && determinant != 0.).then_some(determinant < 0.)
    }
}

pub(super) fn world<'a>(file: &'a File<'_>, mut object: Record<'a>) -> Option<Transform> {
    let mut result = local(object)?;
    for _ in 0..32 {
        let parent = object.ptr("*parent")?;
        if parent == 0 {
            return Some(result);
        }
        if object.number("partype")? != 0 {
            return None; // Bone, path and vertex parenting require evaluation.
        }
        let m = object.floats::<16>("parentinv[4][4]")?;
        if [m[3], m[7], m[11], m[15]] != [0., 0., 0., 1.] {
            return None;
        }
        let inverse = Transform(std::array::from_fn(|c| {
            [m[c * 4], m[c * 4 + 1], m[c * 4 + 2]]
        }));
        object = file.id(parent, b"OB\0\0", "Object")?;
        if !matches!(object.number("type")?, 0 | 1) {
            return None;
        }
        result = result.then(inverse).then(local(object)?);
    }
    None
}

fn local(object: Record<'_>) -> Option<Transform> {
    if object.ptr("*adt")? != 0
        || object.ptr("*rigidbody_object")? != 0
        || object.list("constraints")? != (0, 0)
    {
        return None;
    }
    let loc = object.floats::<3>("loc[3]")?;
    let delta = object.floats::<3>("dloc[3]")?;
    let scale = object.floats::<3>("size[3]")?;
    let factor = object.floats::<3>("dscale[3]")?;
    let mut columns = [[0.; 3]; 4];
    for i in 0..3 {
        columns[i][i] = scale[i] * factor[i];
        columns[3][i] = loc[i] + delta[i];
    }
    let mode = object.number("rotmode")?;
    for delta in [false, true] {
        let field = |normal, offset| if delta { offset } else { normal };
        let quaternion = match mode {
            0 => object.floats(field("quat[4]", "dquat[4]"))?,
            1..=6 => {
                let angles = object.floats::<3>(field("rot[3]", "drot[3]"))?;
                let orders = [
                    [0, 1, 2],
                    [0, 2, 1],
                    [1, 0, 2],
                    [1, 2, 0],
                    [2, 0, 1],
                    [2, 1, 0],
                ];
                for axis in orders[mode - 1] {
                    let (i, j) = ((axis + 1) % 3, (axis + 2) % 3);
                    let (s, c) = angles[axis].sin_cos();
                    for v in &mut columns[..3] {
                        (v[i], v[j]) = (c * v[i] - s * v[j], s * v[i] + c * v[j]);
                    }
                }
                continue;
            }
            65535 => {
                // ROT_MODE_AXISANGLE is a signed short (-1).
                let [angle] = object.floats(field("rotAngle", "drotAngle"))?;
                if angle == 0. {
                    continue;
                }
                let [x, y, z] = object.floats(field("rotAxis[3]", "drotAxis[3]"))?;
                let (s, c) = (angle / 2.).sin_cos();
                let length = (x * x + y * y + z * z).sqrt();
                if length == 0. {
                    return None;
                }
                [c, s * x / length, s * y / length, s * z / length]
            }
            _ => return None,
        };
        let length = quaternion.iter().map(|v| v * v).sum::<f64>().sqrt();
        if length == 0. {
            return None;
        }
        let [w, x, y, z] = quaternion.map(|v| v / length);
        for v in &mut columns[..3] {
            let [a, b, c] = *v;
            let u = 2. * (y * c - z * b);
            let t = 2. * (z * a - x * c);
            let r = 2. * (x * b - y * a);
            *v = [
                a + w * u + y * r - z * t,
                b + w * t + z * u - x * r,
                c + w * r + x * t - y * u,
            ];
        }
    }
    Some(Transform(columns))
}
