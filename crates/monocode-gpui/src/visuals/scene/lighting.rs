//! Camera-space lighting shared with the vector fallback. The soft light
//! orbits the target with the viewer, at a fixed distance through zooms.
use super::{
    Camera, Geometry, Lens, SceneObject, ThemeColor, Vec3, add, dot, mul, rotate, sub, unit,
};

pub struct Studio {
    pub focal: f32,
    span: f32,
    key: Vec3,
}

impl Studio {
    pub(super) fn new(lens: &Lens, camera: &Camera) -> Self {
        let offset = sub(camera.eye, camera.target);
        let span = dot(offset, offset).sqrt() * lens.height / lens.focal;
        Self {
            focal: lens.focal,
            span,
            key: [
                -0.78 * span,
                1.05 * span,
                1.08 * span - lens.depth(camera.target),
            ],
        }
    }

    // Use one light value per planar surface when GPUI must paint paths.
    pub(super) fn vector_light(&self, model: &Model, normal: Vec3) -> f32 {
        let (matte, sheen) = self.light(model.center, normal);
        (matte + sheen).sqrt().min(1.)
    }

    #[inline]
    pub fn light(&self, point: Vec3, normal: Vec3) -> (f32, f32) {
        let to_key = sub(self.key, point);
        let distance_squared = dot(to_key, to_key);
        let key = mul(to_key, distance_squared.sqrt().max(0.00001).recip());
        let view = unit(mul(point, -1.));
        // A finite source, normalized at the target. Keep even very close
        // highlights and distant silhouettes within a readable range.
        let area = self.span * self.span;
        let falloff = (4.4 * area / (1.5 * area + distance_squared)).clamp(0.45, 1.35);
        // Round the diffuse terminator over the angular width of the key.
        let cosine = dot(normal, key);
        let direct = (cosine.max(0.) + 1.25 * (0.2 - cosine.abs()).max(0.).powi(2)) * falloff;
        let fill = dot(normal, [0.85, 0.38, -0.36]).max(0.);
        let matte = 0.26 + 0.09 * normal[1] + 0.84 * direct + 0.14 * fill;
        // A broad reflection of the key and a glancing reflection of the sky.
        let facing = dot(normal, view).clamp(0., 1.);
        let reflection = (2. * cosine * facing - dot(key, view)).max(0.);
        let sheen = (0.006 + 0.18 * reflection.powi(8)) * direct
            + (0.085 + 0.06 * normal[1]) * (1. - facing).powi(4);
        (matte, sheen)
    }
}

enum Shape {
    Flat,
    Box { inner: Vec3 },
    Sphere,
    Cylinder { rim: f32 },
    Cone,
}

/// One compact coordinate frame per visible object. The depth buffer supplies
/// the surface point, so normals stay continuous across clipped triangles.
pub struct Model {
    pub color: ThemeColor,
    shape: Shape,
    center: Vec3,
    axes: [Vec3; 3],
    inverse_scale: Vec3,
}

impl Model {
    pub(super) fn new(lens: &Lens, object: &SceneObject, studio: &Studio) -> Self {
        let shortest = object.scale.into_iter().fold(f32::INFINITY, f32::min);
        let radius = (studio.span * 0.006).min(shortest * 0.12);
        let shape = match object.geometry {
            Geometry::Box => {
                // Roll just the shading normal at an edge. Keep thin parts thin.
                Shape::Box {
                    inner: object.scale.map(|s| 0.5 * s - radius),
                }
            }
            Geometry::Sphere => Shape::Sphere,
            Geometry::Cylinder => Shape::Cylinder { rim: radius },
            Geometry::Cone => Shape::Cone,
            _ => Shape::Flat,
        };
        let axes = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        Self {
            color: object.color,
            shape,
            center: lens.direction(sub(object.position, lens.eye)),
            axes: axes.map(|a| lens.direction(rotate(a, object.rotation))),
            inverse_scale: object.scale.map(f32::recip),
        }
    }

    pub fn is_convex(&self) -> bool {
        !matches!(self.shape, Shape::Flat)
    }

    #[inline]
    pub fn normal(&self, point: Vec3, face: Vec3) -> Vec3 {
        let relative = sub(point, self.center);
        let [x, y, z] = self.axes.map(|axis| dot(axis, relative));
        let [sx, sy, sz] = self.inverse_scale;
        // Differentiate the implicit surface in local space and apply the
        // inverse transpose. An ellipsoid needs both factors of inverse scale.
        let gradient = match self.shape {
            Shape::Flat => return face,
            Shape::Box { inner } => {
                if (x.abs() <= inner[0]) as u8
                    + (y.abs() <= inner[1]) as u8
                    + (z.abs() <= inner[2]) as u8
                    >= 2
                {
                    return face;
                }
                let edge = |p: f32, limit: f32| (p.abs() - limit).max(0.).copysign(p);
                [edge(x, inner[0]), edge(y, inner[1]), edge(z, inner[2])]
            }
            Shape::Sphere => [x * sx * sx, y * sy * sy, z * sz * sz],
            Shape::Cylinder { rim } => {
                // Blend the radial and axial normals only at the cap's rim.
                let dx = x * sx * sx;
                let dz = z * sz * sz;
                let length = (dx * dx + dz * dz).sqrt();
                if dot(face, self.axes[1]).abs() > 0.99999 {
                    let gap = 0.25 - x * dx - z * dz;
                    if gap >= 2. * length * rim {
                        return face;
                    }
                    let side = 1. - gap / (2. * length * rim);
                    [dx * side, length.copysign(y), dz * side]
                } else {
                    let axial = (1. + (y.abs() - 0.5 / sy) / rim).max(0.);
                    [dx, (axial * length).copysign(y), dz]
                }
            }
            Shape::Cone => {
                if dot(face, self.axes[1]).abs() > 0.99999 {
                    return face;
                }
                [x * sx * sx, 0.25 * (0.5 - y * sy) * sy, z * sz * sz]
            }
        };
        let [a, b, c] = self.axes;
        let [dx, dy, dz] = gradient;
        let n = add(add(mul(a, dx), mul(b, dy)), mul(c, dz));
        let length = dot(n, n).sqrt();
        if length > 0. {
            mul(n, length.recip())
        } else {
            face
        }
    }
}

#[test]
fn equally_oriented_panels_get_less_key_light_with_distance() {
    let studio = Studio {
        span: 1.,
        key: [0.; 3],
        focal: 1.,
    };
    let panel = |z| studio.light([0., 0., z], [0., 0., 1.]).0;
    assert!(panel(-1.5) > panel(-2.5));
    assert!(panel(-0.01).is_finite() && panel(-10.) > 0.);
}
