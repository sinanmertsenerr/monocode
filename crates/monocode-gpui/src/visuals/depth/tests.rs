use super::super::scene::{Orbit, project};
use gpui::RenderImage;
use monocode_core::visual::{Camera, Geometry, SceneObject, ThemeColor};
use std::sync::Arc;

fn solid(geometry: Geometry) -> SceneObject {
    SceneObject {
        geometry,
        position: [0.; 3],
        rotation: [0.; 3],
        scale: [1.8; 3],
        color: ThemeColor::Warning,
    }
}

fn camera() -> Camera {
    Camera {
        eye: [0., 0., 3.],
        target: [0.; 3],
        fov: 36.,
    }
}

fn render(objects: &[SceneObject]) -> Arc<RenderImage> {
    project(objects, &camera(), Orbit::default(), 256., 256.)
        .raster([256.; 2], 1.)
        .unwrap()
}

fn at(image: &RenderImage, x: usize, y: usize) -> [u8; 4] {
    image.as_bytes(0).unwrap().as_chunks::<4>().0[y * 256 + x]
}

fn brightness(image: &RenderImage, x: usize, y: usize) -> u16 {
    let [b, g, r, a] = at(image, x, y);
    assert_eq!(a, 255);
    u16::from(b) + u16::from(g) + u16::from(r)
}

#[test]
fn curved_surfaces_change_gradually_inside_and_across_facets() {
    for geometry in [Geometry::Sphere, Geometry::Cylinder, Geometry::Cone] {
        let object = solid(geometry);
        let image = render(std::slice::from_ref(&object));
        let row: Vec<_> = (88..168).map(|x| brightness(&image, x, 128)).collect();
        let steps: Vec<_> = row.windows(2).map(|p| p[0].abs_diff(p[1])).collect();
        assert!(steps.iter().filter(|&&s| s > 0).count() > 20, "{object:?}");
        assert!(steps.iter().all(|&s| s < 16), "{object:?}: {steps:?}");
    }
}

#[test]
fn light_varies_across_a_panel_without_revealing_its_diagonal_or_winding() {
    let panel = |indices| {
        render(&[solid(Geometry::Mesh {
            vertices: vec![
                [-0.5, -0.5, 0.],
                [0.5, -0.5, 0.],
                [0.5, 0.5, 0.],
                [-0.5, 0.5, 0.],
            ],
            indices,
        })])
    };
    let a = panel(vec![[0, 1, 2], [0, 2, 3]]);
    let b = panel(vec![[0, 3, 1], [1, 3, 2]]);
    assert!(brightness(&a, 50, 50) > brightness(&a, 205, 205) + 15);
    for y in 20..236 {
        for x in 20..236 {
            assert!(brightness(&a, x, y).abs_diff(brightness(&b, x, y)) <= 3);
        }
    }
}

#[test]
fn contact_darkens_only_nearby_geometry_and_leaves_background_clear() {
    let panel = SceneObject {
        scale: [1.4, 1.4, 0.1],
        ..solid(Geometry::Box)
    };
    let block = |z| SceneObject {
        position: [0.2, 0., z],
        scale: [0.4, 0.6, 0.1],
        ..solid(Geometry::Box)
    };
    let alone = render(std::slice::from_ref(&panel));
    let touching = render(&[panel.clone(), block(0.1)]);
    let distant = render(&[panel, block(1.5)]);
    let baseline = brightness(&alone, 126, 128);
    assert!(brightness(&touching, 126, 128) + 10 < baseline);
    assert_eq!(brightness(&distant, 126, 128), baseline);
    assert_eq!(at(&touching, 15, 128), [0; 4]);
    assert_eq!(at(&touching, 128, 230), [0; 4]);
}

#[test]
fn a_small_sphere_keeps_its_poles_when_framed_close_up() {
    let object = SceneObject {
        scale: [0.06; 3],
        ..solid(Geometry::Sphere)
    };
    let close = Camera {
        eye: [0., 0., 0.1],
        ..camera()
    };
    let image = project(&[object], &close, Orbit::default(), 256., 256.)
        .raster([256.; 2], 1.)
        .unwrap();
    for y in 26..230 {
        assert_eq!(at(&image, 128, y)[3], 255, "row {y}");
    }
}

#[test]
fn raster_caps_rounded_pixel_count_and_defers_excessive_overdraw() {
    let panel = solid(Geometry::Box);
    let p = project(
        std::slice::from_ref(&panel),
        &camera(),
        Orbit::default(),
        980.,
        850.,
    );
    let image = p.raster([980., 850.], 2.).unwrap();
    assert!(image.as_bytes(0).unwrap().len() <= 4 * 1_048_576);
    let stacked = project(&vec![panel; 12], &camera(), Orbit::default(), 900., 900.);
    assert!(stacked.raster([900.; 2], 1.).is_none());
}

#[test]
fn strokes_and_faint_surfaces_keep_vector_compositing() {
    let line = solid(Geometry::Line {
        points: vec![[0.; 3], [1., 0., 0.]],
        width: 1.,
    });
    let faint = SceneObject {
        color: ThemeColor::Faint,
        ..solid(Geometry::Box)
    };
    for extra in [line, faint] {
        let p = project(
            &[solid(Geometry::Box), extra],
            &camera(),
            Orbit::default(),
            256.,
            256.,
        );
        assert!(!p.order.is_empty());
        assert!(p.raster([256.; 2], 1.).is_none());
    }
}

#[test]
fn oblique_silhouettes_have_partial_coverage_but_no_translucent_internal_seams() {
    let image = render(&[SceneObject {
        rotation: [0.25, 0.5, 0.18],
        scale: [1.1; 3],
        ..solid(Geometry::Box)
    }]);
    let mut partial = 0;
    for y in 1..255 {
        for x in 1..255 {
            let pixel = at(&image, x, y);
            if pixel[3] == 0 {
                assert_eq!(pixel, [0; 4]);
            } else if pixel[3] != 255 {
                partial += 1;
                assert!(
                    [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]
                        .iter()
                        .any(|&(i, j)| at(&image, i, j)[3] == 0)
                );
            }
        }
    }
    assert!(partial > 50);
}
