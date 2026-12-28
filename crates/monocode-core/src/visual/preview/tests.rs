use super::*;
use std::fs;
use std::io::{Cursor, Write};

fn resolve(root: &Path, name: &str) -> Result<PathBuf, &'static str> {
    Scope::new(root, &Profile::default(), Arc::default()).resolve(name)
}

#[test]
fn only_regular_local_project_files_or_generated_images_resolve() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    fs::create_dir(&project).unwrap();
    let path = project.join("Türkçe model.blend");
    fs::write(&path, b"file").unwrap();
    let secret = tmp.path().join("private.png");
    fs::write(&secret, b"private").unwrap();
    assert_eq!(
        resolve(&project, "Türkçe model.blend").unwrap(),
        path.canonicalize().unwrap()
    );
    assert_eq!(
        resolve(&project, path.to_str().unwrap()).unwrap(),
        path.canonicalize().unwrap()
    );
    assert!(resolve(&project, "../private.png").is_err());
    assert!(resolve(&project, secret.to_str().unwrap()).is_err());
    assert!(resolve(&project, ".").is_err());
    assert!(resolve(Path::new("remote://server/project"), path.to_str().unwrap()).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, project.join("outside")).unwrap();
        assert!(resolve(&project, "outside").is_err());
    }
}

fn test_blend(wide: bool) -> Vec<u8> {
    let mut file = if wide {
        b"BLENDER17-01v0500".to_vec()
    } else {
        b"BLENDER-v403".to_vec()
    };
    for (tag, bytes) in [
        (b"REND", vec![1, 2, 3, 4]),
        (
            b"TEST",
            vec![1, 0, 0, 0, 2, 0, 0, 0, 255, 0, 0, 255, 0, 0, 255, 255],
        ),
    ] {
        file.extend(tag);
        if wide {
            file.extend([0; 12]);
            file.extend((bytes.len() as u64).to_le_bytes());
            file.extend([0; 8]);
        } else {
            file.extend((bytes.len() as u32).to_le_bytes());
            file.extend([0; 16]);
        }
        file.extend(bytes);
    }
    file
}

#[test]
fn blend_renders_actual_saved_pixels_in_screen_order_across_format_versions() {
    for wide in [false, true] {
        let file = test_blend(wide);
        let mut compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        compressed.write_all(&file).unwrap();
        let mut split = zstd::stream::encode_all(&file[..12], 1).unwrap();
        split.extend(zstd::stream::encode_all(&file[12..], 1).unwrap());
        for data in [file, compressed.finish().unwrap(), split] {
            let pixels = blend_thumbnail(Cursor::new(data)).unwrap().unwrap();
            assert_eq!(pixels.dimensions(), (1, 2));
            assert_eq!(pixels.get_pixel(0, 0).0, [0, 0, 255, 255]);
            assert_eq!(pixels.get_pixel(0, 1).0, [255, 0, 0, 255]);
        }
    }
}

#[test]
fn blend_missing_or_invalid_thumbnail_does_not_allocate_from_a_forged_length() {
    let mut file = test_blend(false);
    file[40..44].copy_from_slice(b"GLOB");
    assert!(blend_thumbnail(Cursor::new(&file)).unwrap().is_none());
    file[40..44].copy_from_slice(b"TEST");
    file[64..68].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(blend_thumbnail(Cursor::new(&file)).is_err());
    let mut wide = test_blend(true);
    wide[33..41].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(blend_thumbnail(Cursor::new(&wide)).is_err());
    for end in 0..file.len() {
        assert!(blend_thumbnail(Cursor::new(&file[..end])).is_err());
    }
}

#[test]
fn mesh_sources_preserve_faces_and_ignore_external_material_references() {
    let obj =
        b"mtllib /outside/foo.mtl\nv 20 0 0\nv 22 0 0\nv 22 2 0\nv 20 2 0\nf -4/1 -3/2 -2/3 -1/4\n";
    let (vertices, faces) = mesh(obj, "obj").unwrap();
    assert_eq!(faces, [[0, 1, 2], [0, 2, 3]]);
    assert_eq!(vertices[0][0], -vertices[1][0]);
    let stl=b"solid piece\nfacet normal 0 0 1\nouter loop\nvertex 0 0 1\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid piece\n";
    assert_eq!(mesh(stl, "stl").unwrap().1, [[0, 1, 2]]);
    let mut bin = vec![0u8; 134];
    bin[80] = 1;
    bin[96..100].copy_from_slice(&1f32.to_le_bytes());
    bin[112..116].copy_from_slice(&1f32.to_le_bytes());
    assert_eq!(mesh(&bin, "stl").unwrap().1, [[0, 1, 2]]);
    bin[100..104].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(mesh(&bin, "stl").is_none());
    assert!(mesh(b"v 0 0 0\nf 1 2 3", "obj").is_none());
    assert!(mesh(b"v 0 0 0\nv 1 1 1\nv 0 2 0\nf 0 1 2", "obj").is_none());
}

#[test]
fn only_the_exact_attachment_and_a_named_profiles_generated_images_are_authorized() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir(&root).unwrap();
    let image = tmp.path().join("uploaded.png");
    let other = tmp.path().join("neighbor.png");
    fs::write(&image, b"attached").unwrap();
    fs::write(&other, b"unrelated").unwrap();
    let account = Profile::new("work", tmp.path());
    let output = account.home(Kind::Codex).unwrap().join("generated_images");
    fs::create_dir_all(&output).unwrap();
    fs::write(output.join("sample.png"), b"png").unwrap();
    fs::write(output.join("model.txt"), b"txt").unwrap();
    let scope = Scope::new(&root, &account, vec![image.clone()].into());
    assert_eq!(
        scope.resolve(image.to_str().unwrap()).unwrap(),
        image.canonicalize().unwrap()
    );
    assert!(scope.resolve(other.to_str().unwrap()).is_err());
    assert!(scope
        .resolve(output.join("sample.png").to_str().unwrap())
        .is_ok());
    assert!(scope
        .resolve(output.join("model.txt").to_str().unwrap())
        .is_err());
    #[cfg(unix)]
    {
        let linked = tmp.path().join("linked.png");
        std::os::unix::fs::symlink(&other, &linked).unwrap();
        let scope = Scope::new(&root, &account, vec![linked.clone()].into());
        assert!(scope.resolve(linked.to_str().unwrap()).is_err());
    }
}

#[test]
fn credentials_stay_unavailable_even_in_a_home_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for name in [
        ".env",
        ".env.production",
        "id_rsa",
        "secret.key",
        "key.pem",
        "auth.json",
        "credentials.json",
    ] {
        fs::write(root.join(name), b"never render this").unwrap();
        assert!(resolve(root, name).is_err(), "{name}");
    }
    fs::write(root.join("slides.key"), b"PK\x03\x04").unwrap();
    assert!(resolve(root, "slides.key").is_ok());
}
