use super::*;
use std::io::{BufReader, Write};

// A small independent file writer. Only the named fields below exist, in
// deliberately different positions from Blender's compiled C structures.
const TYPES: &[(&str, u16, &str)] = &[
    ("raw_data", 0, ""),
    ("FileGlobal", 16, "Scene *curscene ViewLayer *cur_view_layer"),
    ("Scene", 24, "Collection *master_collection ListBase view_layers"),
    ("ListBase", 16, "void *first void *last"),
    ("ViewLayer", 48, "ViewLayer *next ViewLayer *prev ListBase object_bases ListBase layer_collections"),
    ("Base", 32, "Base *next Base *prev Object *object int flag int _pad"),
    ("LayerCollection", 48, "LayerCollection *next LayerCollection *prev Collection *collection int flag int _pad ListBase layer_collections"),
    ("Collection", 24, "ListBase gobject int flag int _pad"),
    ("CollectionObject", 24, "CollectionObject *next CollectionObject *prev Object *ob"),
    ("Object", 280, "void *data Object *parent void *adt void *rigidbody_object ListBase modifiers ListBase constraints short type short restrictflag short transflag short rotmode float loc[3] float dloc[3] float size[3] float dscale[3] float rot[3] float drot[3] int partype int _pad float parentinv[4][4] float quat[4] float dquat[4] float rotAxis[3] float drotAxis[3] float rotAngle float drotAngle"),
    ("Mesh", 152, "void *key void *adt int totvert int totpoly int totloop int _pad MVert *mvert MLoop *mloop MPoly *mpoly int *poly_offset_indices CustomData vdata CustomData ldata CustomData pdata AttributeStorage attribute_storage"),
    ("MVert", 16, "int flag float co[3]"),
    ("MLoop", 8, "int e int v"),
    ("MPoly", 12, "int flag int loopstart int totloop"),
    ("CustomData", 24, "CustomDataLayer *layers void *external int totlayer int _pad"),
    ("CustomDataLayer", 80, "char name[68] int type void *data"),
    ("vec3f", 12, "float x float y float z"),
    ("MIntProperty", 4, "int i"),
    ("AttributeStorage", 16, "Attribute *dna_attributes int dna_attributes_num int _pad"),
    ("Attribute", 24, "char *name short data_type char domain char storage_type int _pad void *data"),
    ("AttributeArray", 24, "void *data void *sharing_info int64_t size"),
    ("short", 2, ""),
    ("int", 4, ""),
    ("int64_t", 8, ""),
    ("float", 4, ""),
    ("char", 1, ""),
    ("void", 0, ""),
];

fn index(ty: &str) -> u16 {
    TYPES.iter().position(|t| t.0 == ty).unwrap() as u16
}

fn dna() -> Vec<u8> {
    let mut names = Vec::new();
    let structs: Vec<_> = TYPES.iter().take_while(|t| t.0 != "short").collect();
    let mut records = (structs.len() as u32).to_le_bytes().to_vec();
    for &(ty, _, fields) in structs {
        let fields = fields.split_whitespace().collect::<Vec<_>>();
        records.extend(index(ty).to_le_bytes());
        records.extend(((fields.len() / 2) as u16).to_le_bytes());
        for field in fields.as_chunks::<2>().0 {
            records.extend(index(field[0]).to_le_bytes());
            records.extend((names.len() as u16).to_le_bytes());
            names.push(field[1]);
        }
    }
    let mut out = b"SDNA".to_vec();
    for (tag, strings) in [
        (b"NAME", names),
        (b"TYPE", TYPES.iter().map(|t| t.0).collect()),
    ] {
        out.extend(tag);
        out.extend((strings.len() as u32).to_le_bytes());
        for s in strings {
            out.extend(s.as_bytes());
            out.push(0);
        }
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out.extend(b"TLEN");
    for t in TYPES {
        out.extend(t.1.to_le_bytes());
    }
    out.resize(out.len().next_multiple_of(4), 0);
    out.extend(b"STRC");
    out.extend(records);
    out
}

fn words(values: &[u64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn fixture(version: u16, mut edit: impl FnMut(u64, &mut [u8])) -> Vec<u8> {
    let wide = version >= 500;
    let mut file = if wide {
        b"BLENDER17-01v0500".to_vec()
    } else {
        format!("BLENDER-v{version}").into_bytes()
    };
    let mut block = |code: &[u8; 4], address, ty: &str, count: u32, mut data: Vec<u8>| {
        edit(address, &mut data);
        let index = u32::from(index(ty));
        file.extend(code);
        if wide {
            file.extend(index.to_le_bytes());
            file.extend(words(&[address, data.len() as u64, u64::from(count)]));
        } else {
            file.extend((data.len() as u32).to_le_bytes());
            file.extend(address.to_le_bytes());
            file.extend(index.to_le_bytes());
            file.extend(count.to_le_bytes());
        }
        file.extend(data);
    };
    block(b"GLOB", 1, "FileGlobal", 1, words(&[2, 3]));
    block(b"SC\0\0", 2, "Scene", 1, words(&[6, 3, 3]));
    block(b"DATA", 3, "ViewLayer", 1, words(&[0, 0, 4, 14, 5, 5]));
    block(b"DATA", 4, "Base", 1, words(&[14, 0, 8, 214]));
    block(b"DATA", 14, "Base", 1, words(&[0, 4, 18, 214]));
    block(b"DATA", 5, "LayerCollection", 1, words(&[0, 0, 6, 0, 0, 0]));
    block(b"DATA", 6, "Collection", 1, words(&[7, 17, 32]));
    block(b"DATA", 7, "CollectionObject", 1, words(&[17, 0, 8]));
    block(b"DATA", 17, "CollectionObject", 1, words(&[0, 7, 18]));
    for (address, x, hide) in [(8, 4f32, 0u16), (18, 8., 1), (28, 100., 0)] {
        let mut object = words(&[9, 0, 0, 0, 0, 0, 0, 0]);
        object.extend([1, hide, 0, 1].into_iter().flat_map(u16::to_le_bytes));
        object.extend(
            [
                x, 0., 0., 0., 0., 0., 1., 1., 1., 1., 1., 1., 0., 0., 0., 0., 0., 0.,
            ]
            .into_iter()
            .flat_map(f32::to_le_bytes),
        );
        object.resize(280, 0);
        // Identity parent inverse, unit quaternions, Z rotation axes.
        for offset in [152, 172, 192, 212, 216, 232, 256, 268] {
            object[offset..offset + 4].copy_from_slice(&1f32.to_le_bytes());
        }
        block(b"OB\0\0", address, "Object", 1, object);
    }
    let mut mesh = words(&[
        0,
        0,
        4 | (1 << 32),
        4,
        10,
        11,
        12,
        if version < 400 { 0 } else { 12 },
    ]);
    mesh.extend(words(&[
        20,
        0,
        1,
        21,
        0,
        1,
        0,
        0,
        0,
        22,
        if wide { 2 } else { 0 },
    ]));
    block(b"ME\0\0", 9, "Mesh", 1, mesh);
    let mut vertices = Vec::new();
    let mut corners = Vec::new();
    for (i, v) in [[0., 0., 0.], [2., 0., 0.], [2., 1., 1.], [0., 1., 1.]]
        .into_iter()
        .enumerate()
    {
        if version < 400 {
            vertices.extend(0i32.to_le_bytes());
            corners.extend(99i32.to_le_bytes());
        }
        vertices.extend(v.into_iter().flat_map(f32::to_le_bytes));
        corners.extend((i as u32).to_le_bytes());
    }
    if version < 400 {
        block(b"DATA", 10, "MVert", 4, vertices);
        block(b"DATA", 11, "MLoop", 4, corners);
        block(
            b"DATA",
            12,
            "MPoly",
            1,
            [0i32, 0, 4]
                .into_iter()
                .flat_map(i32::to_le_bytes)
                .collect(),
        );
    } else {
        block(b"DATA", 12, "raw_data", 1, words(&[4 << 32]));
        if wide {
            block(b"DATA", 10, "raw_data", 1, vertices);
            block(b"DATA", 11, "raw_data", 1, corners);
            block(
                b"DATA",
                22,
                "Attribute",
                2,
                words(&[23, 7, 25, 24, 3 | (3 << 16), 26]),
            );
            block(b"DATA", 23, "raw_data", 1, b"position\0".to_vec());
            block(b"DATA", 24, "raw_data", 1, b".corner_vert\0".to_vec());
            block(b"DATA", 25, "AttributeArray", 1, words(&[10, 0, 4]));
            block(b"DATA", 26, "AttributeArray", 1, words(&[11, 0, 4]));
        } else {
            block(b"DATA", 10, "vec3f", 4, vertices);
            block(b"DATA", 11, "MIntProperty", 4, corners);
            for (id, key, ty, ptr) in [(20, "position", 48u32, 10u64), (21, ".corner_vert", 11, 11)]
            {
                let mut data = key.as_bytes().to_vec();
                data.resize(68, 0);
                data.extend(ty.to_le_bytes());
                data.extend(ptr.to_le_bytes());
                block(b"DATA", id, "CustomDataLayer", 1, data);
            }
        }
    }
    block(b"DNA1", 30, "raw_data", 1, dna());
    block(b"ENDB", 0, "raw_data", 0, vec![]);
    file
}

#[test]
fn reads_legacy_layers_and_attributes_in_all_containers() {
    for version in [293, 405, 500] {
        let raw = fixture(version, |_, _| {});
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(&raw).unwrap();
        let mut zstd = zstd::stream::encode_all(&raw[..13], 1).unwrap();
        zstd.extend(zstd::stream::encode_all(&raw[13..], 1).unwrap());
        for data in [raw, gzip.finish().unwrap(), zstd] {
            let (v, f) = blend_mesh(BufReader::with_capacity(1, data.as_slice())).unwrap();
            assert_eq!(
                v,
                [
                    [-1., -0.5, 0.5],
                    [1., -0.5, 0.5],
                    [1., 0.5, -0.5],
                    [-1., 0.5, -0.5]
                ]
            );
            assert_eq!(f, [[0, 1, 2], [0, 2, 3]]);
            assert!(blend_mesh(&data[..data.len() - 1]).is_none());
        }
    }
}

#[test]
fn shared_mesh_uses_both_visible_transforms_but_not_the_orphan() {
    let data = fixture(500, |id, b| {
        if id == 18 {
            b[66] = 0;
            b[96..100].copy_from_slice(&2f32.to_le_bytes());
        }
    });
    let (v, f) = blend_mesh(data.as_slice()).unwrap();
    assert_eq!(v.len(), 8);
    assert_eq!(f, [[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]]);
    assert_eq!([v[0][0], v[1][0], v[4][0], v[5][0]], [-1., -0.5, 0., 1.]);
}

#[test]
fn hidden_or_unevaluated_geometry_is_never_shown() {
    for (address, offset, value) in [
        (4, 25, 1),
        (5, 24, 16),
        (5, 24, 128),
        (6, 16, 33),
        (8, 66, 1),
        (8, 32, 1),
        (8, 48, 1),
        (8, 16, 1),
        (8, 69, 1),
        (9, 0, 1),
    ] {
        let data = fixture(405, |id, b| {
            if id == address {
                b[offset] = value
            }
        });
        assert!(blend_mesh(data.as_slice()).is_none(), "{address}/{offset}");
    }
}

#[test]
fn rejects_out_of_bounds_counts_addresses_offsets_indices_and_non_finite_points() {
    for (version, address, offset, value) in [
        (293, 9, 16, 36_001),
        (405, 9, 20, 12_001),
        (500, 9, 24, u32::MAX),
        (293, 12, 4, 1),
        (405, 12, 4, 5),
        (500, 12, 0, 1),
        (293, 11, 4, 4),
        (405, 11, 4, 4),
        (500, 11, 4, u32::MAX),
        (293, 10, 4, f32::NAN.to_bits()),
        (405, 10, 0, f32::INFINITY.to_bits()),
        (500, 10, 8, f32::NAN.to_bits()),
        (500, 25, 16, u32::MAX),
        (500, 26, 0, 99),
        (405, 20, 68, 11),
        (500, 22, 8, 3),
        (293, 30, 8, u32::MAX),
        (500, 4, 0, 4),
        (405, 1, 8, 99),
        (500, 8, 8, 8),
    ] {
        let data = fixture(version, |id, b| {
            if id == address {
                b[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
        });
        assert!(
            blend_mesh(data.as_slice()).is_none(),
            "{version}/{address}/{offset}"
        );
    }
}

#[test]
fn truncated_and_oversized_block_headers_fall_back() {
    for version in [293, 405, 500] {
        let mut raw = fixture(version, |_, _| {});
        for end in (0..raw.len()).step_by(7) {
            assert!(blend_mesh(&raw[..end]).is_none());
        }
        if version == 500 {
            raw[33..41].fill(255);
        } else {
            raw[16..20].fill(255);
        }
        assert!(blend_mesh(raw.as_slice()).is_none());
    }
}

#[test]
fn limits_empty_compressed_frames_even_when_the_output_is_small() {
    let scene = fixture(500, |_, _| {});
    let mut frames = zstd::stream::encode_all(&b""[..], 1).unwrap().repeat(1024);
    frames.extend(zstd::stream::encode_all(scene.as_slice(), 1).unwrap());
    assert!(blend_mesh(frames.as_slice()).is_none());
}

#[test]
fn mirrored_scale_keeps_the_front_face_and_singular_scale_is_rejected() {
    let scaled = |scale: f32| {
        fixture(500, |id, b| {
            if id == 8 {
                b[96..100].copy_from_slice(&scale.to_le_bytes());
            }
        })
    };
    let (v, f) = blend_mesh(scaled(-1.).as_slice()).unwrap();
    assert_eq!(v[0], [1., -0.5, 0.5]);
    assert_eq!(f[0], [0, 2, 1]);
    assert!(blend_mesh(scaled(0.).as_slice()).is_none());
}

#[test]
fn ignores_loose_vertices_when_framing_the_surface() {
    let scene = fixture(405, |id, b| match id {
        9 => b[24] = 3,
        10 => b[36..40].copy_from_slice(&1e8f32.to_le_bytes()),
        12 => b[4] = 3,
        _ => (),
    });
    // The DATA block still contains four corners. Never silently trim a
    // mismatched block to fit the counts in the mesh.
    assert!(blend_mesh(scene.as_slice()).is_none());
    let scene = (
        vec![[0., 0., 0.], [1e8, 0., 0.], [2., 0., 0.], [0., 1., 0.]],
        vec![[0, 2, 3]],
    );
    let (v, f) = normalize(scene).unwrap();
    assert_eq!(v, [[-1., -0.5, 0.], [1., -0.5, 0.], [-1., 0.5, 0.]]);
    assert_eq!(f, [[0, 1, 2]]);
}

#[test]
fn missing_visible_geometry_falls_back_instead_of_returning_part_of_the_scene() {
    let scene = fixture(405, |id, b| {
        if id == 18 {
            b[64] = 4; // Visible text object, which requires Blender's font geometry.
            b[66] = 0;
        }
    });
    assert!(blend_mesh(scene.as_slice()).is_none());
}

#[test]
fn hidden_legacy_geometry_is_not_exposed() {
    for id in [10, 12] {
        let file = fixture(293, |block, b| {
            if id == block {
                b[0] = 16
            }
        });
        assert!(blend_mesh(file.as_slice()).is_none());
    }
}

#[test]
fn rotation_channels_and_delta_rotate_into_y_up_space() {
    for mode in [0u16, 1, 6, u16::MAX] {
        let data = fixture(500, |id, b| {
            if id != 8 {
                return;
            }
            b[70..72].copy_from_slice(&mode.to_le_bytes());
            let angle = std::f32::consts::FRAC_PI_2.to_le_bytes();
            match mode {
                0 => b[228..232].copy_from_slice(&1f32.to_le_bytes()), // quat = (1, 0, 0, 1)
                1 => b[128..132].copy_from_slice(&angle),
                6 => b[140..144].copy_from_slice(&angle), // delta
                _ => b[272..276].copy_from_slice(&angle),
            }
        });
        let (v, _) = blend_mesh(data.as_slice()).unwrap();
        let expected = [
            [0.5, -0.5, 1.],
            [0.5, -0.5, -1.],
            [-0.5, 0.5, -1.],
            [-0.5, 0.5, 1.],
        ];
        for (actual, target) in v.iter().flatten().zip(expected.iter().flatten()) {
            assert!((actual - target).abs() < 1e-6, "{mode}: {v:?}");
        }
    }
}

#[test]
fn applies_object_parent_inverse_before_parent_scale() {
    let data = fixture(405, |id, b| match id {
        8 => {
            b[8] = 28;
            b[200..204].copy_from_slice(&(-4f32).to_le_bytes());
        }
        18 => b[66] = 0,
        28 => {
            b[64] = 0;
            b[72..76].fill(0);
            b[96..100].copy_from_slice(&2f32.to_le_bytes());
        }
        _ => (),
    });
    let (v, _) = blend_mesh(data.as_slice()).unwrap();
    assert_eq!([v[0][0], v[1][0], v[4][0], v[5][0]], [-1., -0.2, 0.6, 1.]);
}

#[test]
fn data_addresses_are_local_to_their_mesh() {
    let mut data = fixture(500, |id, b| {
        if id == 18 {
            b[0] = 19;
            b[66] = 0;
        }
    });
    let start = data.windows(4).position(|tag| tag == b"ME\0\0").unwrap();
    let end = data.windows(4).position(|tag| tag == b"DNA1").unwrap();
    let mut second = data[start..end].to_vec();
    second[8] = 19;
    // A second ID can reuse all names, AttributeArray and DATA addresses.
    // Narrow this mesh, leaving the original positions untouched.
    let start_vertices = 32 + 152 + 32 + 8 + 32;
    for offset in [12, 24] {
        let pos = start_vertices + offset;
        second[pos..pos + 4].copy_from_slice(&1f32.to_le_bytes());
    }
    data.splice(end..end, second);
    let (v, _) = blend_mesh(data.as_slice()).unwrap();
    assert_eq!([v[0][0], v[1][0], v[4][0], v[5][0]], [-1., -0.2, 0.6, 1.]);
}

#[test]
fn invalid_sdna_field_types_or_list_layout_are_not_guessed() {
    for (old, new) in [
        (b"int\0int64_t\0".as_slice(), b"bad\0int64_t\0".as_slice()),
        (b"*first\0", b"*other\0"),
    ] {
        let mut bytes = fixture(500, |_, _| {});
        let offset = bytes
            .windows(old.len())
            .position(|part| part == old)
            .unwrap();
        bytes[offset..offset + old.len()].copy_from_slice(new);
        assert!(blend_mesh(bytes.as_slice()).is_none());
    }
}
